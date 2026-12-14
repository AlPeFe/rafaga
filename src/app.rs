use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use eframe::glow::HasContext;
use egui::{
    Align2, Area, Color32, CornerRadius, FontId, Id, Key, Margin, Order, Pos2, Rect, Sense, Stroke,
    TextureFilter, TextureHandle, TextureOptions, Vec2, ViewportCommand,
};

use crate::cache::{CacheKey, CacheResult, ImageCache};
use crate::decoder::{DecodeVariant, DecodedImage, ImageFormat, RafMode};
use crate::library::{PhotoLibrary, ViewMode};

const MAX_GPU_TEXTURES: usize = 4;
const BG_COLOR: Color32 = Color32::from_rgb(17, 18, 20);
const PILL_BG: Color32 = Color32::from_rgba_premultiplied(15, 16, 19, 220);
const ACCENT_JPG: Color32 = Color32::from_rgb(90, 190, 255);
const ACCENT_RAF: Color32 = Color32::from_rgb(255, 158, 72);
const ACCENT_PNG: Color32 = Color32::from_rgb(96, 224, 156);
const ACCENT_WEBP: Color32 = Color32::from_rgb(196, 146, 255);
const ACCENT_FUJI: Color32 = Color32::from_rgb(225, 72, 54);

struct GpuTexEntry {
    handle: TextureHandle,
    image: Arc<DecodedImage>,
    last_used: u64,
}

struct Toast {
    text: String,
    expires: Instant,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct UiVisibility {
    hud: bool,
    info: bool,
    legend: bool,
    recipe: bool,
}

impl UiVisibility {
    fn toggle_all(&mut self) {
        let show = !self.hud;
        self.hud = show;
        self.info = show;
        self.legend = show;
        if !show {
            self.recipe = false;
        }
    }
}

pub struct RafagaApp {
    library: PhotoLibrary,
    pending_scan: Option<mpsc::Receiver<PhotoLibrary>>,
    cache: ImageCache,
    gpu_textures: HashMap<CacheKey, GpuTexEntry>,
    gpu_tick: u64,
    active_displayed: Option<CacheKey>,
    focus_changed_at: Instant,
    want_full_jpeg: bool,

    // RAF decode preference (default: fast real unbaked RAW with instant progressive preview)
    raf_mode: RafMode,

    // View transform (read-only GPU view state)
    fit_to_window: bool,
    zoom_rel_fit: f32,
    pan: Vec2,
    /// Visual clockwise rotation in 90° steps (0, 1, 2, 3). Never modifies files.
    rotation_quarters: u8,

    // UI toggles (all hidden by default; H toggles the full HUD)
    ui_vis: UiVisibility,
    fullscreen: bool,
    toast: Option<Toast>,
    last_title: String,
}

impl RafagaApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_target: Option<PathBuf>) -> Self {
        let max_texture_dim = cc
            .gl
            .as_ref()
            .map(|gl| unsafe { gl.get_parameter_i32(eframe::glow::MAX_TEXTURE_SIZE) } as usize)
            .filter(|&d| d >= 2048)
            .unwrap_or(8192);

        let cache = ImageCache::new(max_texture_dim, Some(cc.egui_ctx.clone()));
        let raf_mode = RafMode::RawFast;

        // Start decoding the exact requested file immediately AND scan the folder on a background thread
        // so even a 10,000-file SD card never delays the first frame.
        let (library, pending_scan) = match initial_target {
            Some(ref target) if target.is_file() => {
                let canon = std::fs::canonicalize(target).unwrap_or_else(|_| target.clone());
                let primary = primary_requests_for(&canon, raf_mode);
                cache.request_focus(&primary, &[]);

                let single = PhotoLibrary::single_file(&canon);
                let scan_target = canon.clone();
                let repaint_ctx = cc.egui_ctx.clone();
                let (tx, rx) = mpsc::channel();
                let _ = thread::Builder::new()
                    .name("rafaga-scan".into())
                    .spawn(move || {
                        let full_lib = PhotoLibrary::open(&scan_target);
                        let _ = tx.send(full_lib);
                        repaint_ctx.request_repaint();
                    });
                (single, Some(rx))
            }
            Some(ref dir) => (PhotoLibrary::open(dir), None),
            None => (PhotoLibrary::empty(), None),
        };

        let mut app = Self {
            library,
            pending_scan,
            cache,
            gpu_textures: HashMap::new(),
            gpu_tick: 0,
            active_displayed: None,
            focus_changed_at: Instant::now(),
            want_full_jpeg: false,
            raf_mode,
            fit_to_window: true,
            zoom_rel_fit: 1.0,
            pan: Vec2::ZERO,
            rotation_quarters: 0,
            ui_vis: UiVisibility::default(),
            fullscreen: false,
            toast: None,
            last_title: String::new(),
        };
        if app.pending_scan.is_none() {
            app.schedule_current();
        }
        app
    }

    fn open_target(&mut self, path: &Path) {
        self.cache.clear();
        self.gpu_textures.clear();
        self.active_displayed = None;
        self.pending_scan = None;
        self.library = PhotoLibrary::open(path);
        self.reset_view();
        self.schedule_current();
    }

    fn schedule_current(&mut self) {
        self.focus_changed_at = Instant::now();
        self.want_full_jpeg = false;
        if let Some(current) = self.library.current_path().cloned() {
            let primary = primary_requests_for(&current, self.raf_mode);
            let prefetch = self.library.prefetch_requests();
            self.cache.request_focus(&primary, &prefetch);
        }
    }

    fn reset_view(&mut self) {
        self.fit_to_window = true;
        self.zoom_rel_fit = 1.0;
        self.pan = Vec2::ZERO;
        self.rotation_quarters = 0;
    }

    fn rotate_cw(&mut self) {
        self.rotation_quarters = (self.rotation_quarters + 1) % 4;
        self.pan = Vec2::ZERO;
    }

    fn rotate_ccw(&mut self) {
        self.rotation_quarters = (self.rotation_quarters + 3) % 4;
        self.pan = Vec2::ZERO;
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some(Toast {
            text: msg.into(),
            expires: Instant::now() + Duration::from_millis(1800),
        });
    }

    fn get_or_upload_texture(
        &mut self,
        ctx: &egui::Context,
        key: &CacheKey,
        decoded: Arc<DecodedImage>,
    ) -> TextureHandle {
        self.gpu_tick += 1;
        let tick = self.gpu_tick;

        if let Some(entry) = self.gpu_textures.get_mut(key) {
            entry.last_used = tick;
            return entry.handle.clone();
        }

        let options = TextureOptions {
            magnification: TextureFilter::Linear,
            minification: TextureFilter::Linear,
            mipmap_mode: Some(TextureFilter::Linear),
            ..Default::default()
        };
        let tex_name = format!("{}::{:?}", key.path.to_string_lossy(), key.variant);
        let handle = ctx.load_texture(tex_name, decoded.color_image.clone(), options);

        self.gpu_textures.insert(
            key.clone(),
            GpuTexEntry {
                handle: handle.clone(),
                image: decoded,
                last_used: tick,
            },
        );

        while self.gpu_textures.len() > MAX_GPU_TEXTURES {
            let victim = self
                .gpu_textures
                .iter()
                .filter(|(k, _)| *k != key)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = victim {
                self.gpu_textures.remove(&k);
            } else {
                break;
            }
        }

        handle
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context, viewport_size: Vec2) {
        let dropped: Option<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .find_map(|f| f.path.clone())
        });
        if let Some(path) = dropped {
            self.open_target(&path);
            self.show_toast(format!(
                "Abierto: {}",
                path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string())
            ));
        }

        let mut nav_delta: isize = 0;
        let mut go_first = false;
        let mut go_last = false;
        let mut toggle_pair = false;
        let mut cycle_raf_mode = false;
        let mut cycle_view_mode = false;
        let mut toggle_info = false;
        let mut toggle_hud = false;
        let mut toggle_recipe = false;
        let mut toggle_fullscreen = false;
        let mut zoom_fit = false;
        let mut zoom_100 = false;
        let mut zoom_step: f32 = 0.0;
        let mut rot_delta: i8 = 0;
        let mut quit = false;

        ctx.input(|i| {
            if i.key_pressed(Key::Escape) || i.key_pressed(Key::Q) {
                quit = true;
            }
            if i.key_pressed(Key::ArrowRight)
                || i.key_pressed(Key::Space)
                || i.key_pressed(Key::PageDown)
            {
                nav_delta += 1;
            }
            if i.key_pressed(Key::ArrowLeft)
                || i.key_pressed(Key::Backspace)
                || i.key_pressed(Key::PageUp)
            {
                nav_delta -= 1;
            }
            if i.key_pressed(Key::Home) {
                go_first = true;
            }
            if i.key_pressed(Key::End) {
                go_last = true;
            }
            if i.key_pressed(Key::R) {
                toggle_pair = true;
            }
            if i.key_pressed(Key::D) {
                cycle_raf_mode = true;
            }
            if i.key_pressed(Key::M) {
                cycle_view_mode = true;
            }
            if i.key_pressed(Key::I) {
                toggle_info = true;
            }
            if i.key_pressed(Key::P) {
                toggle_recipe = true;
            }
            if i.key_pressed(Key::H) || i.key_pressed(Key::Questionmark) {
                toggle_hud = true;
            }
            if i.key_pressed(Key::F11) {
                toggle_fullscreen = true;
            }
            if i.key_pressed(Key::Num0) || i.key_pressed(Key::F) {
                zoom_fit = true;
            }
            if i.key_pressed(Key::Num1) {
                zoom_100 = true;
            }
            if i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals) {
                zoom_step += 1.0;
            }
            if i.key_pressed(Key::Minus) {
                zoom_step -= 1.0;
            }
            if i.key_pressed(Key::OpenBracket) || i.key_pressed(Key::Comma) {
                rot_delta -= 1;
            }
            if i.key_pressed(Key::CloseBracket) || i.key_pressed(Key::Period) {
                rot_delta += 1;
            }
        });

        if quit {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        if nav_delta != 0 && self.library.step(nav_delta) {
            self.reset_view();
            self.schedule_current();
        } else if go_first && self.library.go_first() {
            self.reset_view();
            self.schedule_current();
        } else if go_last && self.library.go_last() {
            self.reset_view();
            self.schedule_current();
        }

        if toggle_pair {
            if let Some(new_fmt) = self.library.toggle_pair_format() {
                // Keep zoom & pan intact when comparing JPG <-> RAF!
                self.schedule_current();
                let label = match new_fmt {
                    ImageFormat::Jpeg => "Mostrando: JPG (perfil cámara)".to_string(),
                    ImageFormat::Raf => format!("Mostrando: RAF ({})", self.raf_mode.label()),
                    _ => format!("Mostrando: {}", new_fmt.label()),
                };
                self.show_toast(label);
            } else if self.library.current().is_some() {
                self.show_toast("Esta foto no tiene par JPG+RAF");
            }
        }

        if cycle_raf_mode {
            self.raf_mode = self.raf_mode.next();
            self.schedule_current();
            self.show_toast(format!("Modo RAF: {}", self.raf_mode.label()));
        }

        if cycle_view_mode {
            let mode = self.library.cycle_mode();
            self.reset_view();
            self.schedule_current();
            self.show_toast(format!("Carpeta: {}", mode.label()));
        }

        if toggle_info {
            self.ui_vis.info = !self.ui_vis.info;
        }
        if toggle_recipe {
            let has_recipe = self
                .current_displayed_image()
                .is_some_and(|img| img.exif.fuji_recipe.is_some());
            if has_recipe || self.ui_vis.recipe {
                self.ui_vis.recipe = !self.ui_vis.recipe;
            } else {
                self.show_toast("Sin receta Fujifilm en el EXIF");
            }
        }
        if toggle_hud {
            self.ui_vis.toggle_all();
        }
        if rot_delta > 0 {
            self.rotate_cw();
        } else if rot_delta < 0 {
            self.rotate_ccw();
        }
        if toggle_fullscreen {
            self.fullscreen = !self.fullscreen;
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
        }
        if zoom_fit {
            self.fit_to_window = true;
            self.zoom_rel_fit = 1.0;
            self.pan = Vec2::ZERO;
        }
        if zoom_100 {
            if let Some(img) = self.current_displayed_image() {
                let eff_dims = rotated_size(
                    Vec2::new(img.orig_width as f32, img.orig_height as f32),
                    self.rotation_quarters,
                );
                let fit_scale = compute_fit_scale(viewport_size, eff_dims);
                if fit_scale > 0.0 {
                    let ppp = ctx.pixels_per_point();
                    let target_scale = 1.0 / ppp;
                    self.fit_to_window = false;
                    self.zoom_rel_fit = (target_scale / fit_scale).clamp(0.1, 32.0);
                    self.pan = Vec2::ZERO;
                    if img.is_scaled_jpeg {
                        self.want_full_jpeg = true;
                        if let Some(p) = self.library.current_path().cloned() {
                            self.cache.request_upgrade(&p, DecodeVariant::JpegFull);
                        }
                    }
                }
            }
        }
        if zoom_step != 0.0 {
            let factor = if zoom_step > 0.0 { 1.25 } else { 1.0 / 1.25 };
            self.fit_to_window = false;
            self.zoom_rel_fit = (self.zoom_rel_fit * factor).clamp(0.1, 32.0);
        }
    }

    fn current_displayed_image(&self) -> Option<Arc<DecodedImage>> {
        let key = self.active_displayed.as_ref()?;
        self.gpu_textures.get(key).map(|e| Arc::clone(&e.image))
    }

    fn update_window_title(&mut self, ctx: &egui::Context) {
        let title = if let Some(path) = self.library.current_path() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string());
            format!(
                "rafaga — {} ({}/{})",
                name,
                self.library.index + 1,
                self.library.len()
            )
        } else {
            "rafaga".to_string()
        };

        if title != self.last_title {
            self.last_title = title.clone();
            ctx.send_viewport_cmd(ViewportCommand::Title(title));
        }
    }

    fn resolve_current_image(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
    ) -> (Option<String>, bool, bool) {
        let fmt = ImageFormat::from_path(path);
        match fmt {
            Some(ImageFormat::Raf) => {
                let desired = self.raf_mode.target_variant();
                let desired_key = CacheKey {
                    path: path.to_path_buf(),
                    variant: desired,
                };
                match self.cache.get(path, desired) {
                    Some(CacheResult::Ready(decoded)) => {
                        let _ = self.get_or_upload_texture(ctx, &desired_key, decoded);
                        self.active_displayed = Some(desired_key);
                        (None, false, false)
                    }
                    Some(CacheResult::Error(err)) => {
                        // Graceful fallback to embedded JPEG preview if real RAW failed.
                        if desired != DecodeVariant::RafPreview {
                            let prev_key = CacheKey {
                                path: path.to_path_buf(),
                                variant: DecodeVariant::RafPreview,
                            };
                            match self.cache.get(path, DecodeVariant::RafPreview) {
                                Some(CacheResult::Ready(decoded)) => {
                                    let _ = self.get_or_upload_texture(ctx, &prev_key, decoded);
                                    self.active_displayed = Some(prev_key);
                                    return (None, false, false);
                                }
                                Some(CacheResult::Error(_)) => {
                                    self.active_displayed = None;
                                    return (Some(err), false, false);
                                }
                                None => return (None, true, false),
                            }
                        }
                        self.active_displayed = None;
                        (Some(err), false, false)
                    }
                    None => {
                        // Progressive display: show embedded preview immediately while real RAW decodes!
                        if desired != DecodeVariant::RafPreview {
                            let prev_key = CacheKey {
                                path: path.to_path_buf(),
                                variant: DecodeVariant::RafPreview,
                            };
                            if let Some(CacheResult::Ready(decoded)) =
                                self.cache.get(path, DecodeVariant::RafPreview)
                            {
                                let _ = self.get_or_upload_texture(ctx, &prev_key, decoded);
                                self.active_displayed = Some(prev_key);
                                return (None, false, true);
                            }
                        }
                        (None, true, false)
                    }
                }
            }
            Some(ImageFormat::Jpeg) => {
                // If user zoomed into a 40 MP JPEG, prefer full 1:1 once decoded.
                if self.want_full_jpeg {
                    let full_key = CacheKey {
                        path: path.to_path_buf(),
                        variant: DecodeVariant::JpegFull,
                    };
                    if let Some(CacheResult::Ready(decoded)) =
                        self.cache.get(path, DecodeVariant::JpegFull)
                    {
                        let _ = self.get_or_upload_texture(ctx, &full_key, decoded);
                        self.active_displayed = Some(full_key);
                        return (None, false, false);
                    }
                }

                let key = CacheKey {
                    path: path.to_path_buf(),
                    variant: DecodeVariant::Standard,
                };
                match self.cache.get(path, DecodeVariant::Standard) {
                    Some(CacheResult::Ready(decoded)) => {
                        let _ = self.get_or_upload_texture(ctx, &key, decoded);
                        self.active_displayed = Some(key);
                        (None, false, false)
                    }
                    Some(CacheResult::Error(err)) => {
                        self.active_displayed = None;
                        (Some(err), false, false)
                    }
                    None => (None, true, false),
                }
            }
            _ => {
                let key = CacheKey {
                    path: path.to_path_buf(),
                    variant: DecodeVariant::Standard,
                };
                match self.cache.get(path, DecodeVariant::Standard) {
                    Some(CacheResult::Ready(decoded)) => {
                        let _ = self.get_or_upload_texture(ctx, &key, decoded);
                        self.active_displayed = Some(key);
                        (None, false, false)
                    }
                    Some(CacheResult::Error(err)) => {
                        self.active_displayed = None;
                        (Some(err), false, false)
                    }
                    None => (None, true, false),
                }
            }
        }
    }
}

fn primary_requests_for(path: &Path, raf_mode: RafMode) -> Vec<(PathBuf, DecodeVariant)> {
    match ImageFormat::from_path(path) {
        Some(ImageFormat::Raf) => {
            let target = raf_mode.target_variant();
            if target == DecodeVariant::RafPreview {
                vec![(path.to_path_buf(), DecodeVariant::RafPreview)]
            } else {
                // Worker 0 decodes instant preview while Worker 1 decodes real RAW simultaneously!
                vec![
                    (path.to_path_buf(), DecodeVariant::RafPreview),
                    (path.to_path_buf(), target),
                ]
            }
        }
        _ => vec![(path.to_path_buf(), DecodeVariant::Standard)],
    }
}

impl eframe::App for RafagaApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.cache.set_repaint_ctx(ctx.clone());

        // Merge background directory scan as soon as it completes (0-ms startup!).
        if let Some(ref rx) = self.pending_scan {
            if let Ok(full_lib) = rx.try_recv() {
                self.library = full_lib;
                self.pending_scan = None;
                self.schedule_current();
            }
        }

        self.update_window_title(ctx);

        let panel_frame = egui::Frame::NONE.fill(BG_COLOR);
        egui::CentralPanel::default()
            .frame(panel_frame)
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                self.handle_shortcuts(ctx, rect.size());

                let current_path = self.library.current_path().cloned();
                let (current_error, is_loading, upgrading_raw) = if let Some(ref path) = current_path
                {
                    self.resolve_current_image(ctx, path)
                } else {
                    self.active_displayed = None;
                    (None, false, false)
                };

                // Canvas interaction: drag to pan, double-click fullscreen, wheel zoom anchored to cursor.
                let response = ui.allocate_rect(rect, Sense::click_and_drag());

                if response.double_clicked() {
                    self.fullscreen = !self.fullscreen;
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
                }

                if response.dragged() {
                    self.fit_to_window = false;
                    self.pan += response.drag_delta();
                }

                let scroll_y = ctx.input(|i| i.raw_scroll_delta.y);
                if scroll_y.abs() > 0.1 && response.hovered() {
                    let zoom_factor = (1.0018_f32).powf(scroll_y * 3.0).clamp(0.5, 2.0);
                    let old_zoom = if self.fit_to_window {
                        1.0
                    } else {
                        self.zoom_rel_fit
                    };
                    let new_zoom = (old_zoom * zoom_factor).clamp(0.1, 32.0);
                    let ratio = new_zoom / old_zoom;

                    if let Some(pointer) = ctx.input(|i| i.pointer.hover_pos()) {
                        let center = rect.center();
                        let offset_from_center = pointer - center;
                        self.pan = offset_from_center + (self.pan - offset_from_center) * ratio;
                    }
                    self.fit_to_window = false;
                    self.zoom_rel_fit = new_zoom;
                }

                // Render image texture.
                let painter = ui.painter_at(rect);
                let mut shown_info: Option<(Arc<DecodedImage>, f32)> = None;

                if let Some(ref disp_key) = self.active_displayed {
                    if let Some(entry) = self.gpu_textures.get(disp_key) {
                        let total_quarters =
                            (entry.image.exif_quarters + self.rotation_quarters) % 4;
                        let tex_size = rotated_size(entry.handle.size_vec2(), total_quarters);
                        let fit_scale = compute_fit_scale(rect.size(), tex_size);
                        let rel_zoom = if self.fit_to_window {
                            1.0
                        } else {
                            self.zoom_rel_fit
                        };
                        let draw_size = tex_size * (fit_scale * rel_zoom);
                        let img_center = rect.center() + self.pan;
                        let img_rect = Rect::from_center_size(img_center, draw_size);

                        if matches!(entry.image.format, ImageFormat::Png | ImageFormat::Webp) {
                            draw_alpha_backdrop(&painter, img_rect.intersect(rect));
                        }

                        draw_rotated_texture(
                            &painter,
                            entry.handle.id(),
                            img_rect,
                            total_quarters,
                        );

                        let eff_orig_w = if self.rotation_quarters % 2 == 1 {
                            entry.image.orig_height
                        } else {
                            entry.image.orig_width
                        };
                        let actual_pct = (draw_size.x * ctx.pixels_per_point()
                            / eff_orig_w.max(1) as f32)
                            * 100.0;

                        // Automatically upgrade a DCT-1/2 40 MP JPEG to full 1:1 when zooming past 55%.
                        if entry.image.is_scaled_jpeg && actual_pct > 55.0 && !self.want_full_jpeg {
                            self.want_full_jpeg = true;
                            if let Some(ref p) = current_path {
                                self.cache.request_upgrade(p, DecodeVariant::JpegFull);
                            }
                        }

                        shown_info = Some((Arc::clone(&entry.image), actual_pct));
                    }
                } else if let Some(ref err) = current_error {
                    painter.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        format!("No se pudo mostrar esta imagen\n{err}"),
                        FontId::proportional(16.0),
                        Color32::from_rgb(240, 120, 120),
                    );
                } else if self.library.is_empty() {
                    painter.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "rafaga — Visor rápido JPG · Fujifilm RAF (RAW real) · PNG · WebP\n\nArrastra aquí una foto o carpeta, o ábrela desde el explorador de archivos.\nPulsa H para mostrar/ocultar la interfaz y atajos.",
                        FontId::proportional(16.0),
                        Color32::from_gray(170),
                    );
                }

                // Top-right progress badge when loading or progressively upgrading preview -> real RAW.
                if upgrading_raw {
                    draw_pill(
                        &painter,
                        Pos2::new(rect.right() - 14.0, rect.top() + 14.0),
                        Align2::RIGHT_TOP,
                        "Revelando RAW real...",
                        ACCENT_RAF,
                    );
                    ctx.request_repaint_after(Duration::from_millis(30));
                } else if is_loading && self.focus_changed_at.elapsed() > Duration::from_millis(70)
                {
                    draw_pill(
                        &painter,
                        Pos2::new(rect.right() - 14.0, rect.top() + 14.0),
                        Align2::RIGHT_TOP,
                        "Cargando...",
                        Color32::from_gray(220),
                    );
                    ctx.request_repaint_after(Duration::from_millis(30));
                }

                // Top-left interactive HUD: counter + clickable JPG/RAF pair pills + RAF mode + rotate + Fuji recipe.
                let mut switch_pair_to: Option<bool> = None;
                let mut click_cycle_raf = false;
                let mut click_rot_ccw = false;
                let mut click_rot_cw = false;
                let mut click_recipe = false;
                let current_recipe = shown_info
                    .as_ref()
                    .and_then(|(img, _)| img.exif.fuji_recipe.clone());

                if self.ui_vis.hud {
                    if let Some(entry) = self.library.current().cloned() {
                    let active_fmt = entry.active_format(self.library.prefer_raf);
                    let zoom_pct = if !self.fit_to_window {
                        shown_info.as_ref().map(|(_, p)| *p)
                    } else {
                        None
                    };
                    let shown_variant = shown_info.as_ref().map(|(img, _)| img.variant);

                    Area::new(Id::new("top_left_hud"))
                        .order(Order::Foreground)
                        .fixed_pos(Pos2::new(rect.left() + 14.0, rect.top() + 14.0))
                        .show(ctx, |ui| {
                            egui::Frame::NONE
                                .fill(PILL_BG)
                                .corner_radius(CornerRadius::same(8))
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    Color32::from_rgba_premultiplied(255, 255, 255, 24),
                                ))
                                .inner_margin(Margin::symmetric(10, 5))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{} / {}",
                                                self.library.index + 1,
                                                self.library.len()
                                            ))
                                            .size(13.0)
                                            .color(Color32::from_gray(215)),
                                        );

                                        if self.library.mode != ViewMode::Grouped {
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "· {}",
                                                    self.library.mode.label()
                                                ))
                                                .size(12.0)
                                                .color(Color32::from_gray(155)),
                                            );
                                        }

                                        if entry.has_pair() {
                                            let is_raf = active_fmt == Some(ImageFormat::Raf);
                                            if pill_button(ui, "JPG", !is_raf, ACCENT_JPG).clicked()
                                            {
                                                switch_pair_to = Some(false);
                                            }
                                            if pill_button(ui, "RAF", is_raf, ACCENT_RAF).clicked()
                                            {
                                                switch_pair_to = Some(true);
                                            }
                                        } else if let Some(fmt) = active_fmt {
                                            let col = format_color(fmt);
                                            ui.label(
                                                egui::RichText::new(fmt.label())
                                                    .size(13.0)
                                                    .strong()
                                                    .color(col),
                                            );
                                        }

                                        if active_fmt == Some(ImageFormat::Raf) {
                                            let stage = if upgrading_raw {
                                                "Preview → RAW"
                                            } else {
                                                match shown_variant {
                                                    Some(DecodeVariant::RafRawFast) => "RAW real",
                                                    Some(DecodeVariant::RafRawFull) => "RAW 1:1",
                                                    Some(DecodeVariant::RafPreview) => {
                                                        "Preview Fuji"
                                                    }
                                                    _ => match self.raf_mode {
                                                        RafMode::RawFast => "RAW real",
                                                        RafMode::RawFull => "RAW 1:1",
                                                        RafMode::PreviewOnly => "Preview Fuji",
                                                    },
                                                }
                                            };
                                            if pill_button(ui, stage, true, ACCENT_RAF)
                                                .on_hover_text("Tecla D: cambiar modo de revelado RAF")
                                                .clicked()
                                            {
                                                click_cycle_raf = true;
                                            }
                                        }

                                        if pill_button(ui, "↺", false, Color32::from_gray(220))
                                            .on_hover_text("Rotar 90° izq. ([ o ,)")
                                            .clicked()
                                        {
                                            click_rot_ccw = true;
                                        }
                                        if pill_button(ui, "↻", false, Color32::from_gray(220))
                                            .on_hover_text("Rotar 90° der. (] o .)")
                                            .clicked()
                                        {
                                            click_rot_cw = true;
                                        }
                                        if self.rotation_quarters != 0 {
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{}°",
                                                    self.rotation_quarters as u16 * 90
                                                ))
                                                .size(12.0)
                                                .color(Color32::from_gray(175)),
                                            );
                                        }

                                        if let Some(ref rec) = current_recipe {
                                            let label = format!("● {}", rec.short_badge());
                                            if pill_button(
                                                ui,
                                                &label,
                                                self.ui_vis.recipe,
                                                ACCENT_FUJI,
                                            )
                                            .on_hover_text("Receta Fujifilm (P)")
                                            .clicked()
                                            {
                                                click_recipe = true;
                                            }
                                        }

                                        if let Some(pct) = zoom_pct {
                                            ui.label(
                                                egui::RichText::new(format!("· {pct:.0}%"))
                                                    .size(13.0)
                                                    .color(Color32::from_gray(190)),
                                            );
                                        }
                                    });
                                });
                        });
                    }
                }

                if click_rot_ccw {
                    self.rotate_ccw();
                }
                if click_rot_cw {
                    self.rotate_cw();
                }
                if click_recipe {
                    self.ui_vis.recipe = !self.ui_vis.recipe;
                }

                // Sleek compact Fujifilm Recipe card (top-left below HUD bar). Toggle with P or pill click.
                if self.ui_vis.recipe {
                    if let Some(ref rec) = current_recipe {
                        let mut close_recipe = false;
                        let recipe_top = if self.ui_vis.hud { 50.0 } else { 14.0 };
                        Area::new(Id::new("fuji_recipe_card"))
                            .order(Order::Foreground)
                            .fixed_pos(Pos2::new(rect.left() + 14.0, rect.top() + recipe_top))
                            .show(ctx, |ui| {
                                let resp = egui::Frame::NONE
                                    .fill(Color32::from_rgba_premultiplied(15, 16, 19, 205))
                                    .corner_radius(CornerRadius::same(7))
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_premultiplied(225, 72, 54, 75),
                                    ))
                                    .inner_margin(Margin::symmetric(10, 7))
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 2.0);
                                        ui.spacing_mut().interact_size = Vec2::ZERO;

                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new("●")
                                                    .size(10.0)
                                                    .color(ACCENT_FUJI),
                                            );
                                            ui.label(
                                                egui::RichText::new(rec.short_badge())
                                                    .size(11.5)
                                                    .strong()
                                                    .color(Color32::from_rgb(244, 241, 234)),
                                            );
                                        });
                                        ui.add_space(3.0);

                                        let mut rows: Vec<(&str, String)> = Vec::new();
                                        if let Some(ref dr) = rec.dynamic_range {
                                            rows.push(("DR", dr.clone()));
                                        }
                                        if let Some(ref wb) = rec.white_balance {
                                            let full_wb = match rec.wb_shift {
                                                Some(ref sh) => format!("{wb} ({sh})"),
                                                None => wb.clone(),
                                            };
                                            rows.push(("WB", full_wb));
                                        } else if let Some(ref sh) = rec.wb_shift {
                                            rows.push(("WB Shift", sh.clone()));
                                        }
                                        match (&rec.highlight_tone, &rec.shadow_tone) {
                                            (Some(h), Some(s)) => {
                                                rows.push(("Tono", format!("H {h} · S {s}")));
                                            }
                                            (Some(h), None) => {
                                                rows.push(("Highlight", h.clone()));
                                            }
                                            (None, Some(s)) => {
                                                rows.push(("Shadow", s.clone()));
                                            }
                                            (None, None) => {}
                                        }
                                        if let Some(ref c) = rec.color {
                                            rows.push(("Color", c.clone()));
                                        }
                                        if let Some(ref s) = rec.sharpness {
                                            rows.push(("Nitidez", s.clone()));
                                        }
                                        if let Some(ref nr) = rec.noise_reduction {
                                            rows.push(("NR ISO", nr.clone()));
                                        }
                                        if let Some(ref cl) = rec.clarity {
                                            rows.push(("Claridad", cl.clone()));
                                        }
                                        if let Some(ref g) = rec.grain {
                                            rows.push(("Grano", g.clone()));
                                        }
                                        if let Some(ref cc) = rec.color_chrome {
                                            rows.push(("C. Chrome", cc.clone()));
                                        }
                                        if let Some(ref cb) = rec.color_chrome_blue {
                                            rows.push(("CC Blue", cb.clone()));
                                        }
                                        if let Some(ref ev) = rec.exposure_comp {
                                            rows.push(("Exp", ev.clone()));
                                        }

                                        for (label, val) in rows {
                                            ui.horizontal(|ui| {
                                                ui.add_sized(
                                                    [58.0, 13.0],
                                                    egui::Label::new(
                                                        egui::RichText::new(label)
                                                            .size(10.0)
                                                            .color(Color32::from_gray(145)),
                                                    ),
                                                );
                                                ui.label(
                                                    egui::RichText::new(val)
                                                        .size(10.0)
                                                        .color(Color32::from_gray(232)),
                                                );
                                            });
                                        }
                                    })
                                    .response
                                    .interact(Sense::click());
                                if resp.on_hover_text("Clic o P para cerrar").clicked() {
                                    close_recipe = true;
                                }
                            });
                        if close_recipe {
                            self.ui_vis.recipe = false;
                        }
                    }
                }

                if let Some(want_raf) = switch_pair_to {
                    if let Some(new_fmt) = self.library.set_prefer_raf(want_raf) {
                        self.schedule_current();
                        let label = match new_fmt {
                            ImageFormat::Jpeg => "Mostrando: JPG (perfil cámara)".to_string(),
                            ImageFormat::Raf => {
                                format!("Mostrando: RAF ({})", self.raf_mode.label())
                            }
                            _ => format!("Mostrando: {}", new_fmt.label()),
                        };
                        self.show_toast(label);
                    }
                }
                if click_cycle_raf {
                    self.raf_mode = self.raf_mode.next();
                    self.schedule_current();
                    self.show_toast(format!("Modo RAF: {}", self.raf_mode.label()));
                }

                // Bottom sleek EXIF & filename bar (toggle with I or H).
                if self.ui_vis.info {
                    if let (Some(path), Some((img, _))) = (&current_path, &shown_info) {
                        let fname = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let size_mb = img.file_size as f64 / (1024.0 * 1024.0);
                        let fmt_tag = img.format_tag();
                        let exif_line = img.exif.formatted_line();
                        let info_text = if exif_line.is_empty() {
                            format!(
                                "{fname}   ·   {}×{}   ·   {size_mb:.1} MB ({fmt_tag})   ·   {:.0} ms",
                                img.orig_width, img.orig_height, img.decode_ms
                            )
                        } else {
                            format!(
                                "{fname}   ·   {}×{}   ·   {size_mb:.1} MB ({fmt_tag})   ·   {exif_line}   ·   {:.0} ms",
                                img.orig_width, img.orig_height, img.decode_ms
                            )
                        };

                        draw_pill(
                            &painter,
                            Pos2::new(rect.center().x, rect.bottom() - 14.0),
                            Align2::CENTER_BOTTOM,
                            &info_text,
                            Color32::from_gray(230),
                        );
                    }
                }

                // Toast feedback.
                if let Some(ref toast) = self.toast {
                    if Instant::now() < toast.expires {
                        draw_pill(
                            &painter,
                            Pos2::new(rect.center().x, rect.top() + 18.0),
                            Align2::CENTER_TOP,
                            &toast.text,
                            Color32::WHITE,
                        );
                        ctx.request_repaint_after(Duration::from_millis(100));
                    } else {
                        self.toast = None;
                    }
                }

                // Ultra-compact minimalist shortcut whisper (bottom-right). Toggle all HUD with H or click.
                if self.ui_vis.legend {
                    let mut close_hud = false;
                    Area::new(Id::new("side_legend"))
                        .order(Order::Foreground)
                        .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-10.0, -44.0))
                        .show(ctx, |ui| {
                            let resp = egui::Frame::NONE
                                .fill(Color32::from_rgba_premultiplied(14, 15, 18, 145))
                                .corner_radius(CornerRadius::same(6))
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    Color32::from_rgba_premultiplied(255, 255, 255, 14),
                                ))
                                .inner_margin(Margin::symmetric(7, 5))
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 1.0);
                                    ui.spacing_mut().interact_size = Vec2::ZERO;
                                    let items = [
                                        ("←→", "Nav"),
                                        ("R", "JPG/RAF"),
                                        ("D", "RAW"),
                                        ("P", "Receta"),
                                        ("M", "Modo"),
                                        ("[]", "Rotar"),
                                        ("0/1", "Zoom"),
                                        ("I", "EXIF"),
                                        ("H", "HUD"),
                                    ];
                                    for (k, d) in items {
                                        ui.horizontal(|ui| {
                                            ui.add_sized(
                                                [24.0, 11.5],
                                                egui::Label::new(
                                                    egui::RichText::new(k)
                                                        .size(9.5)
                                                        .monospace()
                                                        .color(Color32::from_rgb(130, 190, 235)),
                                                ),
                                            );
                                            ui.label(
                                                egui::RichText::new(d)
                                                    .size(9.5)
                                                    .color(Color32::from_gray(155)),
                                            );
                                        });
                                    }
                                })
                                .response
                                .interact(Sense::click());
                            if resp.on_hover_text("Clic o H para ocultar todo").clicked() {
                                close_hud = true;
                            }
                        });
                    if close_hud {
                        self.ui_vis.toggle_all();
                    }
                }
            });
    }
}

fn rotated_size(size: Vec2, quarters: u8) -> Vec2 {
    if quarters % 2 == 1 {
        Vec2::new(size.y, size.x)
    } else {
        size
    }
}

fn rotation_uvs(quarters: u8) -> [Pos2; 4] {
    // Order: [Top-Left, Top-Right, Bottom-Right, Bottom-Left]
    match quarters % 4 {
        1 => [
            Pos2::new(0.0, 1.0),
            Pos2::new(0.0, 0.0),
            Pos2::new(1.0, 0.0),
            Pos2::new(1.0, 1.0),
        ],
        2 => [
            Pos2::new(1.0, 1.0),
            Pos2::new(0.0, 1.0),
            Pos2::new(0.0, 0.0),
            Pos2::new(1.0, 0.0),
        ],
        3 => [
            Pos2::new(1.0, 0.0),
            Pos2::new(1.0, 1.0),
            Pos2::new(0.0, 1.0),
            Pos2::new(0.0, 0.0),
        ],
        _ => [
            Pos2::new(0.0, 0.0),
            Pos2::new(1.0, 0.0),
            Pos2::new(1.0, 1.0),
            Pos2::new(0.0, 1.0),
        ],
    }
}

fn draw_rotated_texture(
    painter: &egui::Painter,
    tex_id: egui::TextureId,
    rect: Rect,
    quarters: u8,
) {
    let uvs = rotation_uvs(quarters);
    let mut mesh = egui::Mesh::with_texture(tex_id);
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    for (pos, uv) in corners.into_iter().zip(uvs) {
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv,
            color: Color32::WHITE,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

fn format_color(fmt: ImageFormat) -> Color32 {
    match fmt {
        ImageFormat::Jpeg => ACCENT_JPG,
        ImageFormat::Raf => ACCENT_RAF,
        ImageFormat::Png => ACCENT_PNG,
        ImageFormat::Webp => ACCENT_WEBP,
    }
}

fn pill_button(
    ui: &mut egui::Ui,
    text: &str,
    active: bool,
    accent: Color32,
) -> egui::Response {
    let fill = if active {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 44)
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active {
        accent
    } else {
        Color32::from_gray(145)
    };
    let stroke = if active {
        Stroke::new(1.0_f32, accent)
    } else {
        Stroke::new(1.0_f32, Color32::from_gray(65))
    };
    let btn = egui::Button::new(egui::RichText::new(text).size(12.5).strong().color(fg))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(5))
        .min_size(Vec2::new(0.0, 20.0));
    ui.add(btn)
}

fn draw_alpha_backdrop(painter: &egui::Painter, rect: Rect) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let c1 = Color32::from_rgb(28, 30, 34);
    let c2 = Color32::from_rgb(40, 43, 49);
    painter.rect_filled(rect, CornerRadius::ZERO, c1);
    let tile = 16.0_f32;
    let cols = (rect.width() / tile).ceil() as i32;
    let rows = (rect.height() / tile).ceil() as i32;
    // Cap tiles on extreme zoom-out to keep frame time tiny.
    if cols * rows > 12000 {
        return;
    }
    for r in 0..rows {
        for c in 0..cols {
            if (r + c) % 2 == 0 {
                continue;
            }
            let min = Pos2::new(rect.left() + c as f32 * tile, rect.top() + r as f32 * tile);
            let max = Pos2::new(
                (min.x + tile).min(rect.right()),
                (min.y + tile).min(rect.bottom()),
            );
            painter.rect_filled(Rect::from_min_max(min, max), CornerRadius::ZERO, c2);
        }
    }
}

fn compute_fit_scale(viewport: Vec2, img: Vec2) -> f32 {
    if img.x <= 0.0 || img.y <= 0.0 || viewport.x <= 0.0 || viewport.y <= 0.0 {
        return 1.0;
    }
    (viewport.x / img.x).min(viewport.y / img.y)
}

fn draw_pill(painter: &egui::Painter, anchor: Pos2, align: Align2, text: &str, color: Color32) {
    let font = FontId::proportional(13.5);
    let galley = painter.layout_no_wrap(text.to_string(), font, color);
    let pad = Vec2::new(12.0, 6.0);
    let box_size = galley.size() + pad * 2.0;
    let rect = align.anchor_size(anchor, box_size);
    painter.rect(
        rect,
        CornerRadius::same(8),
        PILL_BG,
        Stroke::new(1.0_f32, Color32::from_rgba_premultiplied(255, 255, 255, 22)),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + pad, galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_uvs_map_top_left_pixel_clockwise() {
        // Original top-left pixel is UV (0,0).
        // 0° -> screen TL (idx 0), 90° CW -> TR (idx 1), 180° -> BR (idx 2), 270° -> BL (idx 3)
        assert_eq!(rotation_uvs(0)[0], Pos2::new(0.0, 0.0));
        assert_eq!(rotation_uvs(1)[1], Pos2::new(0.0, 0.0));
        assert_eq!(rotation_uvs(2)[2], Pos2::new(0.0, 0.0));
        assert_eq!(rotation_uvs(3)[3], Pos2::new(0.0, 0.0));
    }

    #[test]
    fn ui_visibility_starts_completely_hidden_and_h_toggles_all() {
        let mut vis = UiVisibility::default();
        assert!(!vis.hud);
        assert!(!vis.info);
        assert!(!vis.legend);
        assert!(!vis.recipe);

        // First H press shows HUD, EXIF bar, and shortcut legend.
        vis.toggle_all();
        assert!(vis.hud);
        assert!(vis.info);
        assert!(vis.legend);
        assert!(!vis.recipe);

        // Opening recipe and pressing H hides everything again.
        vis.recipe = true;
        vis.toggle_all();
        assert!(!vis.hud);
        assert!(!vis.info);
        assert!(!vis.legend);
        assert!(!vis.recipe);
    }
}
