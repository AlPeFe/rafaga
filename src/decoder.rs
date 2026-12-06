use std::ffi::{CString, c_void};
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use egui::{Color32, ColorImage};
use exif::{In, Tag, Value};
use image::ImageFormat as ImgCrateFormat;

const RAF_MAGIC: &[u8; 16] = b"FUJIFILMCCD-RAW ";
const RAF_HEADER_MIN_LEN: usize = 0x5C;
const MAX_STANDARD_READ_BYTES: usize = 128 * 1024 * 1024;
const FALLBACK_SCAN_BYTES: usize = 16 * 1024 * 1024;
const EXIF_SNIFF_BYTES: usize = 128 * 1024;
const MAX_DECODE_PIXELS: usize = 120_000_000;
/// JPEGs larger than 4500px (e.g. 40 MP 7728x5152) use libjpeg-turbo's native DCT 1/2 scale
/// (~3864x2576 = 10 MP, sharper than 4K) for fit-to-screen and upgrade to 1:1 on zoom.
const FAST_JPEG_MAX_DIM: u32 = 4500;

type RafagaAllocPixelsFn = extern "C" fn(ctx: *mut c_void, num_pixels: usize) -> *mut u8;

#[repr(C)]
struct RafagaDecodeOut {
    out_width: u32,
    out_height: u32,
    orig_width: u32,
    orig_height: u32,
    error: i32,
}

unsafe extern "C" {
    fn rafaga_decode_jpeg(
        data: *const u8,
        len: usize,
        max_dim_hint: u32,
        alloc_fn: RafagaAllocPixelsFn,
        alloc_ctx: *mut c_void,
    ) -> RafagaDecodeOut;

    fn rafaga_decode_raw(
        path: *const std::ffi::c_char,
        quality_mode: i32,
        alloc_fn: RafagaAllocPixelsFn,
        alloc_ctx: *mut c_void,
    ) -> RafagaDecodeOut;
}

extern "C" fn alloc_color32_pixels(ctx: *mut c_void, num_pixels: usize) -> *mut u8 {
    if ctx.is_null() || num_pixels == 0 || num_pixels > MAX_DECODE_PIXELS {
        return std::ptr::null_mut();
    }
    let vec = unsafe { &mut *(ctx as *mut Vec<Color32>) };
    vec.clear();
    if vec.try_reserve_exact(num_pixels).is_err() {
        return std::ptr::null_mut();
    }
    vec.resize(num_pixels, Color32::BLACK);
    vec.as_mut_ptr() as *mut u8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Jpeg,
    Raf,
    Png,
    Webp,
}

impl ImageFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
            Some(Self::Jpeg)
        } else if ext.eq_ignore_ascii_case("raf") {
            Some(Self::Raf)
        } else if ext.eq_ignore_ascii_case("png") {
            Some(Self::Png)
        } else if ext.eq_ignore_ascii_case("webp") {
            Some(Self::Webp)
        } else {
            None
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Jpeg => "JPG",
            Self::Raf => "RAF",
            Self::Png => "PNG",
            Self::Webp => "WEBP",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecodeVariant {
    /// Fast default decode: native DCT 1/2 (~10 MP) for >4500px JPEGs, 1:1 for PNG/WebP/smaller JPEGs.
    Standard,
    /// Full 1:1 resolution JPEG decode (loaded automatically when zooming in on 40 MP JPEGs).
    JpegFull,
    /// Instant embedded Fujifilm JPEG preview inside a .RAF (has camera film sim).
    RafPreview,
    /// Fast real unbaked X-Trans RAW decode (~10 MP on 40 MP sensor, ~99 ms warm).
    RafRawFast,
    /// Full-resolution linear unbaked X-Trans RAW decode (40 MP, ~420 ms warm).
    RafRawFull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RafMode {
    RawFast,
    RawFull,
    PreviewOnly,
}

impl RafMode {
    pub fn next(self) -> Self {
        match self {
            Self::RawFast => Self::RawFull,
            Self::RawFull => Self::PreviewOnly,
            Self::PreviewOnly => Self::RawFast,
        }
    }

    pub fn target_variant(self) -> DecodeVariant {
        match self {
            Self::RawFast => DecodeVariant::RafRawFast,
            Self::RawFull => DecodeVariant::RafRawFull,
            Self::PreviewOnly => DecodeVariant::RafPreview,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::RawFast => "RAW real rápido (~10 MP, sin perfil Fuji)",
            Self::RawFull => "RAW real completo (resolución total)",
            Self::PreviewOnly => "Preview embebido (perfil Fuji)",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FujiRecipe {
    pub film_simulation: Option<String>,
    pub dynamic_range: Option<String>,
    pub white_balance: Option<String>,
    pub wb_shift: Option<String>,
    pub highlight_tone: Option<String>,
    pub shadow_tone: Option<String>,
    pub color: Option<String>,
    pub sharpness: Option<String>,
    pub noise_reduction: Option<String>,
    pub clarity: Option<String>,
    pub grain: Option<String>,
    pub color_chrome: Option<String>,
    pub color_chrome_blue: Option<String>,
    pub exposure_comp: Option<String>,
}

impl FujiRecipe {
    pub fn has_any(&self) -> bool {
        self.film_simulation.is_some()
            || self.dynamic_range.is_some()
            || self.white_balance.is_some()
            || self.highlight_tone.is_some()
            || self.shadow_tone.is_some()
            || self.color.is_some()
            || self.grain.is_some()
            || self.clarity.is_some()
    }

    pub fn short_badge(&self) -> &str {
        self.film_simulation.as_deref().unwrap_or("Fuji Recipe")
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExifSummary {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub focal_length: Option<String>,
    pub aperture: Option<String>,
    pub shutter: Option<String>,
    pub iso: Option<String>,
    pub date_taken: Option<String>,
    pub fuji_recipe: Option<FujiRecipe>,
}

impl ExifSummary {
    pub fn formatted_line(&self) -> String {
        let mut parts = Vec::with_capacity(6);
        if let Some(ref c) = self.camera {
            parts.push(c.clone());
        }
        if let Some(ref l) = self.lens {
            parts.push(l.clone());
        }
        if let Some(ref f) = self.focal_length {
            parts.push(f.clone());
        }
        if let Some(ref a) = self.aperture {
            parts.push(a.clone());
        }
        if let Some(ref s) = self.shutter {
            parts.push(s.clone());
        }
        if let Some(ref i) = self.iso {
            parts.push(i.clone());
        }
        parts.join("  ·  ")
    }
}

#[derive(Clone)]
pub struct DecodedImage {
    pub color_image: Arc<ColorImage>,
    /// Oriented original pixel width (e.g. 5152 for a portrait 40 MP photo).
    pub orig_width: usize,
    /// Oriented original pixel height (e.g. 7728 for a portrait 40 MP photo).
    pub orig_height: usize,
    /// Clockwise 90° steps from EXIF orientation (0..3), applied at 0 ms in GPU.
    pub exif_quarters: u8,
    /// True when a huge JPEG was decoded at DCT 1/2 scale and can upgrade to 1:1 on zoom.
    pub is_scaled_jpeg: bool,
    pub file_size: u64,
    pub decode_ms: f32,
    pub format: ImageFormat,
    pub variant: DecodeVariant,
    pub exif: ExifSummary,
}

impl DecodedImage {
    pub fn approx_bytes(&self) -> usize {
        self.color_image.pixels.len() * std::mem::size_of::<Color32>()
    }

    pub fn format_tag(&self) -> &'static str {
        match (self.format, self.variant) {
            (ImageFormat::Jpeg, DecodeVariant::JpegFull) => "JPG 1:1",
            (ImageFormat::Jpeg, _) => "JPG",
            (ImageFormat::Png, _) => "PNG",
            (ImageFormat::Webp, _) => "WEBP",
            (ImageFormat::Raf, DecodeVariant::RafPreview) => "RAF preview",
            (ImageFormat::Raf, DecodeVariant::RafRawFast) => "RAF RAW real",
            (ImageFormat::Raf, DecodeVariant::RafRawFull) => "RAF RAW 1:1",
            (ImageFormat::Raf, _) => "RAF",
        }
    }
}

/// Strictly read-only decode of JPEG, Fujifilm RAF (preview or real RAW), PNG, or WebP.
pub fn decode_file(
    path: &Path,
    variant: DecodeVariant,
    max_texture_dim: usize,
) -> Result<DecodedImage, String> {
    let t0 = Instant::now();
    let format = ImageFormat::from_path(path)
        .ok_or_else(|| format!("Formato no soportado: {}", path.display()))?;

    let mut file = File::open(path).map_err(|e| format!("No se pudo abrir el archivo: {e}"))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("No se pudo leer metadata: {e}"))?
        .len();

    match format {
        ImageFormat::Jpeg => {
            let max_hint = match variant {
                DecodeVariant::JpegFull => 0,
                _ => FAST_JPEG_MAX_DIM,
            };
            decode_jpeg_file(&mut file, file_size, variant, max_hint, max_texture_dim, t0)
        }
        ImageFormat::Png => decode_raster_file(
            &mut file,
            file_size,
            ImageFormat::Png,
            ImgCrateFormat::Png,
            max_texture_dim,
            t0,
        ),
        ImageFormat::Webp => decode_raster_file(
            &mut file,
            file_size,
            ImageFormat::Webp,
            ImgCrateFormat::WebP,
            max_texture_dim,
            t0,
        ),
        ImageFormat::Raf => match variant {
            DecodeVariant::RafRawFast => decode_raf_real_raw(
                path,
                &mut file,
                file_size,
                0,
                DecodeVariant::RafRawFast,
                max_texture_dim,
                t0,
            ),
            DecodeVariant::RafRawFull => decode_raf_real_raw(
                path,
                &mut file,
                file_size,
                1,
                DecodeVariant::RafRawFull,
                max_texture_dim,
                t0,
            ),
            DecodeVariant::RafPreview | DecodeVariant::Standard | DecodeVariant::JpegFull => {
                decode_raf_preview(&mut file, file_size, max_texture_dim, t0)
            }
        },
    }
}

fn decode_jpeg_file(
    file: &mut File,
    file_size: u64,
    variant: DecodeVariant,
    max_dim_hint: u32,
    max_texture_dim: usize,
    t0: Instant,
) -> Result<DecodedImage, String> {
    if file_size as usize > MAX_STANDARD_READ_BYTES {
        return Err("Archivo JPEG demasiado grande (>128 MB)".to_string());
    }
    let mut jpeg_bytes = Vec::with_capacity(file_size as usize);
    file.read_to_end(&mut jpeg_bytes)
        .map_err(|e| format!("Error leyendo JPEG: {e}"))?;

    decode_jpeg_bytes(
        jpeg_bytes,
        None,
        file_size,
        ImageFormat::Jpeg,
        variant,
        max_dim_hint,
        max_texture_dim,
        t0,
    )
}

fn decode_raf_preview(
    file: &mut File,
    file_size: u64,
    max_texture_dim: usize,
    t0: Instant,
) -> Result<DecodedImage, String> {
    let (jpeg_bytes, raf_camera) = extract_raf_jpeg(file, file_size)?;
    decode_jpeg_bytes(
        jpeg_bytes,
        raf_camera,
        file_size,
        ImageFormat::Raf,
        DecodeVariant::RafPreview,
        FAST_JPEG_MAX_DIM,
        max_texture_dim,
        t0,
    )
}

fn decode_jpeg_bytes(
    jpeg_bytes: Vec<u8>,
    raf_camera: Option<String>,
    file_size: u64,
    format: ImageFormat,
    variant: DecodeVariant,
    max_dim_hint: u32,
    max_texture_dim: usize,
    t0: Instant,
) -> Result<DecodedImage, String> {
    let (orientation, mut exif_summary) = parse_exif(&jpeg_bytes);
    if exif_summary.camera.is_none() {
        exif_summary.camera = raf_camera;
    }

    let mut pixels: Vec<Color32> = Vec::new();
    let effective_hint = if max_dim_hint > 0 {
        max_dim_hint.min(max_texture_dim.max(2048) as u32)
    } else {
        0
    };

    let out = unsafe {
        rafaga_decode_jpeg(
            jpeg_bytes.as_ptr(),
            jpeg_bytes.len(),
            effective_hint,
            alloc_color32_pixels,
            (&mut pixels as *mut Vec<Color32>).cast::<c_void>(),
        )
    };
    drop(jpeg_bytes);

    if out.error != 0 || pixels.is_empty() {
        return Err(format!("Error decodificando JPEG (código {})", out.error));
    }

    let mut width = out.out_width as usize;
    let mut height = out.out_height as usize;
    let raw_orig_w = out.orig_width as usize;
    let raw_orig_h = out.orig_height as usize;

    let is_scaled_jpeg =
        format == ImageFormat::Jpeg && (width < raw_orig_w || height < raw_orig_h);

    // Zero-cost GPU EXIF rotation for all standard camera orientations (1, 3, 6, 8).
    let exif_quarters = match orientation {
        1 => 0,
        6 => 1,
        3 => 2,
        8 => 3,
        other => {
            let (nw, nh, oriented) = apply_orientation_color32(&pixels, width, height, other);
            width = nw;
            height = nh;
            pixels = oriented;
            0
        }
    };

    let safe_max = max_texture_dim.max(2048);
    if width > safe_max || height > safe_max {
        let (dw, dh, downscaled) = downscale_color32(&pixels, width, height, safe_max);
        width = dw;
        height = dh;
        pixels = downscaled;
    }

    let (orig_width, orig_height) = if exif_quarters % 2 == 1 {
        (raw_orig_h, raw_orig_w)
    } else if matches!(orientation, 5 | 7) {
        (raw_orig_h, raw_orig_w)
    } else {
        (raw_orig_w, raw_orig_h)
    };

    let color_image = ColorImage {
        size: [width, height],
        pixels,
    };
    let decode_ms = t0.elapsed().as_secs_f32() * 1000.0;

    Ok(DecodedImage {
        color_image: Arc::new(color_image),
        orig_width,
        orig_height,
        exif_quarters,
        is_scaled_jpeg,
        file_size,
        decode_ms,
        format,
        variant,
        exif: exif_summary,
    })
}

fn decode_raf_real_raw(
    path: &Path,
    file: &mut File,
    file_size: u64,
    quality_mode: i32,
    variant: DecodeVariant,
    max_texture_dim: usize,
    t0: Instant,
) -> Result<DecodedImage, String> {
    let exif_summary = sniff_raf_exif(file, file_size);

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| "Ruta inválida para decodificador RAW".to_string())?;

    let mut pixels: Vec<Color32> = Vec::new();
    let out = unsafe {
        rafaga_decode_raw(
            c_path.as_ptr(),
            quality_mode,
            alloc_color32_pixels,
            (&mut pixels as *mut Vec<Color32>).cast::<c_void>(),
        )
    };
    if out.error != 0 || pixels.is_empty() {
        return Err(format!("libraw error {}", out.error));
    }

    let mut width = out.out_width as usize;
    let mut height = out.out_height as usize;
    let orig_width = width;
    let orig_height = height;

    let safe_max = max_texture_dim.max(2048);
    if width > safe_max || height > safe_max {
        let (dw, dh, downscaled) = downscale_color32(&pixels, width, height, safe_max);
        width = dw;
        height = dh;
        pixels = downscaled;
    }

    let color_image = ColorImage {
        size: [width, height],
        pixels,
    };
    let decode_ms = t0.elapsed().as_secs_f32() * 1000.0;

    Ok(DecodedImage {
        color_image: Arc::new(color_image),
        orig_width,
        orig_height,
        exif_quarters: 0, // libraw already applies RAW orientation
        is_scaled_jpeg: false,
        file_size,
        decode_ms,
        format: ImageFormat::Raf,
        variant,
        exif: exif_summary,
    })
}

fn decode_raster_file(
    file: &mut File,
    file_size: u64,
    format: ImageFormat,
    img_fmt: ImgCrateFormat,
    max_texture_dim: usize,
    t0: Instant,
) -> Result<DecodedImage, String> {
    if file_size as usize > MAX_STANDARD_READ_BYTES {
        return Err("Archivo demasiado grande (>128 MB)".to_string());
    }
    let mut bytes = Vec::with_capacity(file_size as usize);
    file.read_to_end(&mut bytes)
        .map_err(|e| format!("Error leyendo archivo: {e}"))?;

    let (orientation, exif_summary) = parse_exif(&bytes);

    let dyn_img = image::load_from_memory_with_format(&bytes, img_fmt)
        .map_err(|e| format!("Error decodificando {}: {e}", format.label()))?;
    drop(bytes);

    let rgba_img = dyn_img.into_rgba8();
    let mut width = rgba_img.width() as usize;
    let mut height = rgba_img.height() as usize;
    let raw = rgba_img.into_raw();

    // PNG/WebP can have real transparency, so premultiply properly via ColorImage::from_rgba_unmultiplied.
    let mut pixels = ColorImage::from_rgba_unmultiplied([width, height], &raw).pixels;
    drop(raw);

    let raw_orig_w = width;
    let raw_orig_h = height;

    let exif_quarters = match orientation {
        1 => 0,
        6 => 1,
        3 => 2,
        8 => 3,
        other => {
            let (nw, nh, oriented) = apply_orientation_color32(&pixels, width, height, other);
            width = nw;
            height = nh;
            pixels = oriented;
            0
        }
    };

    let safe_max = max_texture_dim.max(2048);
    if width > safe_max || height > safe_max {
        let (dw, dh, downscaled) = downscale_color32(&pixels, width, height, safe_max);
        width = dw;
        height = dh;
        pixels = downscaled;
    }

    let (orig_width, orig_height) = if exif_quarters % 2 == 1 || matches!(orientation, 5 | 7) {
        (raw_orig_h, raw_orig_w)
    } else {
        (raw_orig_w, raw_orig_h)
    };

    let color_image = ColorImage {
        size: [width, height],
        pixels,
    };
    let decode_ms = t0.elapsed().as_secs_f32() * 1000.0;

    Ok(DecodedImage {
        color_image: Arc::new(color_image),
        orig_width,
        orig_height,
        exif_quarters,
        is_scaled_jpeg: false,
        file_size,
        decode_ms,
        format,
        variant: DecodeVariant::Standard,
        exif: exif_summary,
    })
}

fn sniff_raf_exif(file: &mut File, file_size: u64) -> ExifSummary {
    if file_size < RAF_HEADER_MIN_LEN as u64 {
        return ExifSummary::default();
    }
    let mut header = [0u8; RAF_HEADER_MIN_LEN];
    if file.read_exact(&mut header).is_err() || &header[0..16] != RAF_MAGIC {
        return ExifSummary::default();
    }
    let camera = read_raf_camera(&header);
    let jpeg_offset =
        u32::from_be_bytes([header[0x54], header[0x55], header[0x56], header[0x57]]) as u64;
    let jpeg_len =
        u32::from_be_bytes([header[0x58], header[0x59], header[0x5A], header[0x5B]]) as u64;

    if jpeg_len >= 4
        && jpeg_offset
            .checked_add(jpeg_len)
            .is_some_and(|end| end <= file_size)
        && file.seek(SeekFrom::Start(jpeg_offset)).is_ok()
    {
        let sniff_len = (jpeg_len as usize).min(EXIF_SNIFF_BYTES);
        let mut buf = vec![0u8; sniff_len];
        if file.read_exact(&mut buf).is_ok() {
            let (_, mut summary) = parse_exif(&buf);
            if summary.camera.is_none() {
                summary.camera = camera;
            }
            return summary;
        }
    }

    ExifSummary {
        camera,
        ..Default::default()
    }
}

fn read_raf_camera(header: &[u8; RAF_HEADER_MIN_LEN]) -> Option<String> {
    let cam_raw = &header[0x1C..0x3C];
    let cam_end = cam_raw.iter().position(|&b| b == 0).unwrap_or(cam_raw.len());
    let camera_str = String::from_utf8_lossy(&cam_raw[..cam_end])
        .trim()
        .to_string();
    if camera_str.is_empty() {
        None
    } else {
        Some(camera_str)
    }
}

fn extract_raf_jpeg(file: &mut File, file_size: u64) -> Result<(Vec<u8>, Option<String>), String> {
    if file_size < RAF_HEADER_MIN_LEN as u64 {
        return Err("Archivo RAF demasiado pequeño o corrupto".to_string());
    }

    let mut header = [0u8; RAF_HEADER_MIN_LEN];
    file.read_exact(&mut header)
        .map_err(|e| format!("Error leyendo cabecera RAF: {e}"))?;

    if &header[0..16] != RAF_MAGIC {
        let jpeg = fallback_scan_jpeg(file, file_size)?;
        return Ok((jpeg, None));
    }

    let camera = read_raf_camera(&header);
    let jpeg_offset =
        u32::from_be_bytes([header[0x54], header[0x55], header[0x56], header[0x57]]) as u64;
    let jpeg_len =
        u32::from_be_bytes([header[0x58], header[0x59], header[0x5A], header[0x5B]]) as u64;

    let valid_bounds = jpeg_len >= 4
        && (jpeg_len as usize) <= MAX_STANDARD_READ_BYTES
        && jpeg_offset
            .checked_add(jpeg_len)
            .is_some_and(|end| end <= file_size);

    if valid_bounds {
        file.seek(SeekFrom::Start(jpeg_offset))
            .map_err(|e| format!("Error posicionando en JPEG embebido del RAF: {e}"))?;
        let mut buf = vec![0u8; jpeg_len as usize];
        file.read_exact(&mut buf)
            .map_err(|e| format!("Error leyendo JPEG embebido del RAF: {e}"))?;

        if buf.len() >= 2 && buf[0] == 0xFF && buf[1] == 0xD8 {
            return Ok((buf, camera));
        }
    }

    let jpeg = fallback_scan_jpeg(file, file_size)?;
    Ok((jpeg, camera))
}

fn fallback_scan_jpeg(file: &mut File, file_size: u64) -> Result<Vec<u8>, String> {
    let to_read = (file_size as usize).min(FALLBACK_SCAN_BYTES);
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("Error buscando inicio de RAF: {e}"))?;
    let mut buf = vec![0u8; to_read];
    file.read_exact(&mut buf)
        .map_err(|e| format!("Error leyendo RAF: {e}"))?;

    let start = buf
        .windows(3)
        .position(|w| w[0] == 0xFF && w[1] == 0xD8 && w[2] == 0xFF)
        .ok_or_else(|| {
            "No se encontró un preview JPEG embebido en este archivo RAF".to_string()
        })?;

    let slice = &buf[start..];
    if let Some(rel_end) = slice.windows(2).rposition(|w| w[0] == 0xFF && w[1] == 0xD9) {
        Ok(slice[..rel_end + 2].to_vec())
    } else {
        Ok(slice.to_vec())
    }
}

fn parse_exif(bytes: &[u8]) -> (u32, ExifSummary) {
    let mut summary = ExifSummary::default();
    let mut orientation = 1u32;

    let mut cursor = Cursor::new(bytes);
    let Ok(exif_data) = exif::Reader::new().read_from_container(&mut cursor) else {
        return (orientation, summary);
    };

    if let Some(field) = exif_data.get_field(Tag::Orientation, In::PRIMARY) {
        if let Some(v) = field.value.get_uint(0) {
            if (1..=8).contains(&v) {
                orientation = v;
            }
        }
    }

    if let Some(field) = exif_data.get_field(Tag::Model, In::PRIMARY) {
        let s = clean_exif_str(&field.display_value().to_string());
        if !s.is_empty() {
            summary.camera = Some(s);
        }
    }

    if let Some(field) = exif_data.get_field(Tag::LensModel, In::PRIMARY) {
        let s = clean_exif_str(&field.display_value().to_string());
        if !s.is_empty() {
            summary.lens = Some(s);
        }
    }

    if let Some(field) = exif_data.get_field(Tag::FocalLength, In::PRIMARY) {
        if let Value::Rational(ref v) = field.value {
            if let Some(r) = v.first() {
                if r.denom != 0 {
                    let mm = r.num as f64 / r.denom as f64;
                    summary.focal_length = if (mm - mm.round()).abs() < 0.05 {
                        Some(format!("{}mm", mm.round() as i64))
                    } else {
                        Some(format!("{mm:.1}mm"))
                    };
                }
            }
        }
    }

    if let Some(field) = exif_data.get_field(Tag::FNumber, In::PRIMARY) {
        if let Value::Rational(ref v) = field.value {
            if let Some(r) = v.first() {
                if r.denom != 0 {
                    let f = r.num as f64 / r.denom as f64;
                    summary.aperture = if (f - f.round()).abs() < 0.05 {
                        Some(format!("f/{:.0}", f))
                    } else {
                        Some(format!("f/{f:.1}"))
                    };
                }
            }
        }
    }

    if let Some(field) = exif_data.get_field(Tag::ExposureTime, In::PRIMARY) {
        if let Value::Rational(ref v) = field.value {
            if let Some(r) = v.first() {
                if r.denom != 0 && r.num != 0 {
                    let secs = r.num as f64 / r.denom as f64;
                    summary.shutter = if secs >= 1.0 {
                        if (secs - secs.round()).abs() < 0.05 {
                            Some(format!("{}s", secs.round() as i64))
                        } else {
                            Some(format!("{secs:.1}s"))
                        }
                    } else {
                        let inv = (1.0 / secs).round() as i64;
                        Some(format!("1/{inv}s"))
                    };
                }
            }
        }
    }

    if let Some(field) = exif_data.get_field(Tag::PhotographicSensitivity, In::PRIMARY) {
        if let Some(iso) = field.value.get_uint(0) {
            summary.iso = Some(format!("ISO {iso}"));
        }
    }

    if let Some(field) = exif_data.get_field(Tag::DateTimeOriginal, In::PRIMARY) {
        let s = clean_exif_str(&field.display_value().to_string());
        if !s.is_empty() {
            summary.date_taken = Some(s);
        }
    }

    let exposure_comp = exif_data
        .get_field(Tag::ExposureBiasValue, In::PRIMARY)
        .and_then(|field| match field.value {
            Value::SRational(ref v) => v.first().and_then(|r| {
                if r.denom == 0 {
                    None
                } else {
                    let ev = r.num as f64 / r.denom as f64;
                    if ev.abs() < 0.05 {
                        None
                    } else {
                        Some(format!("{ev:+.1} EV"))
                    }
                }
            }),
            _ => None,
        });

    if let Some(field) = exif_data.get_field(Tag::MakerNote, In::PRIMARY) {
        if let Value::Undefined(ref mn_bytes, _) = field.value {
            summary.fuji_recipe = parse_fuji_makernote(mn_bytes, exposure_comp);
        }
    }

    (orientation, summary)
}

/// Parses Fujifilm MakerNote IFD (`FUJIFILM` header) into a human-readable film simulation recipe.
fn parse_fuji_makernote(mn: &[u8], exposure_comp: Option<String>) -> Option<FujiRecipe> {
    if mn.len() < 16 || &mn[0..8] != b"FUJIFILM" {
        return None;
    }
    let ifd_off = u32::from_le_bytes([mn[8], mn[9], mn[10], mn[11]]) as usize;
    if ifd_off + 2 > mn.len() {
        return None;
    }
    let count = u16::from_le_bytes([mn[ifd_off], mn[ifd_off + 1]]) as usize;

    let mut recipe = FujiRecipe {
        exposure_comp,
        ..Default::default()
    };

    let mut wb_code: Option<u16> = None;
    let mut color_temp: Option<u16> = None;
    let mut dr_setting: Option<u16> = None;
    let mut dev_dr: Option<u16> = None;
    let mut grain_rough: Option<u16> = None;
    let mut grain_size: Option<u16> = None;
    let mut sat_raw: Option<u16> = None;

    let mut pos = ifd_off + 2;
    for _ in 0..count {
        if pos + 12 > mn.len() {
            break;
        }
        let tag = u16::from_le_bytes([mn[pos], mn[pos + 1]]);
        let typ = u16::from_le_bytes([mn[pos + 2], mn[pos + 3]]);
        let cnt = u32::from_le_bytes([mn[pos + 4], mn[pos + 5], mn[pos + 6], mn[pos + 7]]);
        let val_bytes = [mn[pos + 8], mn[pos + 9], mn[pos + 10], mn[pos + 11]];
        let val_u32 = u32::from_le_bytes(val_bytes);
        let val_u16 = u16::from_le_bytes([val_bytes[0], val_bytes[1]]);
        let val_i32 = i32::from_le_bytes(val_bytes);
        pos += 12;

        match tag {
            0x1001 if typ == 3 && cnt == 1 => {
                recipe.sharpness = decode_fuji_sharpness(val_u16).map(str::to_string);
            }
            0x1002 if typ == 3 && cnt == 1 => {
                wb_code = Some(val_u16);
            }
            0x1003 if typ == 3 && cnt == 1 => {
                sat_raw = Some(val_u16);
            }
            0x1005 if typ == 3 && cnt == 1 => {
                color_temp = Some(val_u16);
            }
            0x100A if typ == 9 && cnt == 2 => {
                let off = val_u32 as usize;
                if off + 8 <= mn.len() {
                    let r = i32::from_le_bytes([mn[off], mn[off + 1], mn[off + 2], mn[off + 3]]);
                    let b = i32::from_le_bytes([mn[off + 4], mn[off + 5], mn[off + 6], mn[off + 7]]);
                    let r_step = r / 20;
                    let b_step = b / 20;
                    if r_step != 0 || b_step != 0 {
                        recipe.wb_shift = Some(format!("R:{r_step:+} B:{b_step:+}"));
                    }
                }
            }
            0x100E if typ == 3 && cnt == 1 => {
                recipe.noise_reduction = decode_fuji_high_iso_nr(val_u16).map(str::to_string);
            }
            0x100F if typ == 9 && cnt == 1 => {
                let c = val_i32 / 1000;
                recipe.clarity = Some(format_signed_int(c));
            }
            0x1040 if typ == 9 && cnt == 1 => {
                recipe.shadow_tone = Some(format_fuji_tone(val_i32));
            }
            0x1041 if typ == 9 && cnt == 1 => {
                recipe.highlight_tone = Some(format_fuji_tone(val_i32));
            }
            0x1047 if (typ == 3 || typ == 9) && cnt == 1 => {
                let v = if typ == 3 { val_u16 } else { val_u32 as u16 };
                grain_rough = Some(v);
            }
            0x104C if (typ == 3 || typ == 9) && cnt == 1 => {
                let v = if typ == 3 { val_u16 } else { val_u32 as u16 };
                grain_size = Some(v);
            }
            0x1048 if (typ == 3 || typ == 9) && cnt == 1 => {
                let v = if typ == 3 { val_u16 } else { val_u32 as u16 };
                recipe.color_chrome = decode_fuji_strength(v).map(str::to_string);
            }
            0x104E if (typ == 3 || typ == 9) && cnt == 1 => {
                let v = if typ == 3 { val_u16 } else { val_u32 as u16 };
                recipe.color_chrome_blue = decode_fuji_strength(v).map(str::to_string);
            }
            0x1400 if typ == 3 && cnt == 1 => {
                dr_setting = Some(val_u16);
            }
            0x1401 if typ == 3 && cnt == 1 => {
                recipe.film_simulation = decode_fuji_film_mode(val_u16).map(str::to_string);
            }
            0x1403 if typ == 3 && cnt == 1 => {
                dev_dr = Some(val_u16);
            }
            _ => {}
        }
    }

    // Saturation tag also encodes Monochrome / Acros film simulations when FilmMode is absent.
    if let Some(sat) = sat_raw {
        if let Some(bw_sim) = decode_fuji_bw_simulation(sat) {
            if recipe.film_simulation.is_none() {
                recipe.film_simulation = Some(bw_sim.to_string());
            }
        } else if let Some(col) = decode_fuji_color(sat) {
            recipe.color = Some(col.to_string());
        }
    }

    if let Some(wb) = wb_code {
        let wb_name = if wb == 0x0FE0 {
            match color_temp {
                Some(k) if k > 0 => format!("{k}K"),
                _ => "Kelvin".to_string(),
            }
        } else {
            decode_fuji_wb(wb).to_string()
        };
        recipe.white_balance = Some(wb_name);
    }

    recipe.dynamic_range = match (dev_dr, dr_setting) {
        (Some(dr), _) if dr > 0 => Some(format!("DR{dr}")),
        (None, Some(1)) => Some("DR100".to_string()),
        (None, Some(3)) => Some("DR-Auto".to_string()),
        _ => None,
    };

    if let Some(rough) = grain_rough {
        recipe.grain = match rough {
            0 => Some("Off".to_string()),
            r => {
                let r_str = decode_fuji_strength(r).unwrap_or("On");
                let s_str = match grain_size {
                    Some(16) => Some("Small"),
                    Some(32) => Some("Large"),
                    _ => None,
                };
                Some(match s_str {
                    Some(sz) => format!("{r_str} · {sz}"),
                    None => r_str.to_string(),
                })
            }
        };
    }

    if recipe.has_any() {
        Some(recipe)
    } else {
        None
    }
}

fn decode_fuji_film_mode(v: u16) -> Option<&'static str> {
    match v {
        0x0000 => Some("Provia"),
        0x0100 => Some("Studio Portrait"),
        0x0110 => Some("Studio Portrait+"),
        0x0120 => Some("Astia"),
        0x0130 => Some("Studio Portrait Sharp"),
        0x0200 | 0x0400 => Some("Velvia"),
        0x0300 => Some("Studio Portrait Ex"),
        0x0500 => Some("Pro Neg. Std"),
        0x0501 => Some("Pro Neg. Hi"),
        0x0600 => Some("Classic Chrome"),
        0x0700 => Some("Eterna"),
        0x0800 => Some("Classic Negative"),
        0x0900 => Some("Bleach Bypass"),
        0x0A00 => Some("Nostalgic Neg"),
        0x0B00 => Some("Reala Ace"),
        _ => None,
    }
}

fn decode_fuji_bw_simulation(v: u16) -> Option<&'static str> {
    match v {
        0x0300 => Some("Monochrome"),
        0x0301 => Some("Monochrome + R"),
        0x0302 => Some("Monochrome + Ye"),
        0x0303 => Some("Monochrome + G"),
        0x0310 => Some("Sepia"),
        0x0500 => Some("Acros"),
        0x0501 => Some("Acros + R"),
        0x0502 => Some("Acros + Ye"),
        0x0503 => Some("Acros + G"),
        _ => None,
    }
}

fn decode_fuji_color(v: u16) -> Option<&'static str> {
    match v {
        0x0000 => Some("0"),
        0x0080 => Some("+1"),
        0x00C0 => Some("+2"),
        0x00E0 => Some("+3"),
        0x0100 => Some("+4"),
        0x0180 => Some("-1"),
        0x0200 => Some("-2"),
        0x04C0 => Some("-3"),
        0x04E0 => Some("-4"),
        _ => None,
    }
}

fn decode_fuji_sharpness(v: u16) -> Option<&'static str> {
    match v {
        0x0000 => Some("-4"),
        0x0001 => Some("-3"),
        0x0002 => Some("-2"),
        0x0082 => Some("-1"),
        0x0003 => Some("0"),
        0x0084 => Some("+1"),
        0x0004 => Some("+2"),
        0x0005 => Some("+3"),
        0x0006 => Some("+4"),
        _ => None,
    }
}

fn decode_fuji_high_iso_nr(v: u16) -> Option<&'static str> {
    match v {
        0x0000 => Some("0"),
        0x0180 => Some("+1"),
        0x0100 => Some("+2"),
        0x0300 => Some("+3"),
        0x0320 => Some("+4"),
        0x0280 => Some("-1"),
        0x0200 => Some("-2"),
        0x02C0 => Some("-3"),
        0x02E0 => Some("-4"),
        _ => None,
    }
}

fn decode_fuji_wb(v: u16) -> &'static str {
    match v {
        0x0000 => "Auto",
        0x0001 => "Auto (White Pri.)",
        0x0002 => "Auto (Ambience)",
        0x0100 => "Daylight",
        0x0200 => "Shade",
        0x0300 => "Fluorescent 1",
        0x0301 => "Fluorescent 2",
        0x0302 => "Fluorescent 3",
        0x0400 => "Incandescent",
        0x0500 => "Underwater",
        0x0F00 => "Custom 1",
        0x0F01 => "Custom 2",
        0x0F02 => "Custom 3",
        _ => "Auto",
    }
}

fn decode_fuji_strength(v: u16) -> Option<&'static str> {
    match v {
        0 => Some("Off"),
        32 => Some("Weak"),
        64 => Some("Strong"),
        _ => None,
    }
}

fn format_fuji_tone(raw: i32) -> String {
    let stops = -(raw as f32) / 16.0;
    if stops.abs() < 0.05 {
        "0".to_string()
    } else if (stops - stops.round()).abs() < 0.05 {
        format!("{:+.0}", stops.round())
    } else {
        format!("{stops:+.1}")
    }
}

fn format_signed_int(v: i32) -> String {
    if v == 0 {
        "0".to_string()
    } else {
        format!("{v:+}")
    }
}

fn clean_exif_str(raw: &str) -> String {
    raw.trim().trim_matches('"').trim().to_string()
}

fn apply_orientation_color32(
    src: &[Color32],
    w: usize,
    h: usize,
    orientation: u32,
) -> (usize, usize, Vec<Color32>) {
    let (dst_w, dst_h) = match orientation {
        5 | 6 | 7 | 8 => (h, w),
        _ => (w, h),
    };
    let mut dst = vec![Color32::BLACK; dst_w * dst_h];

    for y in 0..h {
        let src_row = y * w;
        for x in 0..w {
            let (dx, dy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                8 => (y, w - 1 - x),
                _ => (x, y),
            };
            dst[dy * dst_w + dx] = src[src_row + x];
        }
    }

    (dst_w, dst_h, dst)
}

fn downscale_color32(
    src: &[Color32],
    w: usize,
    h: usize,
    max_dim: usize,
) -> (usize, usize, Vec<Color32>) {
    let scale = (max_dim as f64 / w as f64).min(max_dim as f64 / h as f64);
    let dst_w = ((w as f64 * scale).round() as usize).max(1);
    let dst_h = ((h as f64 * scale).round() as usize).max(1);
    let mut dst = vec![Color32::BLACK; dst_w * dst_h];

    for dy in 0..dst_h {
        let sy = (((dy as f64 + 0.5) / scale).floor() as usize).min(h - 1);
        let src_row = sy * w;
        let dst_row = dy * dst_w;
        for dx in 0..dst_w {
            let sx = (((dx as f64 + 0.5) / scale).floor() as usize).min(w - 1);
            dst[dst_row + dx] = src[src_row + sx];
        }
    }

    (dst_w, dst_h, dst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const TINY_JPEG: &[u8] = &[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06,
        0x05, 0x08, 0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0A, 0x0C, 0x14, 0x0D, 0x0C, 0x0B, 0x0B,
        0x0C, 0x19, 0x12, 0x13, 0x0F, 0x14, 0x1D, 0x1A, 0x1F, 0x1E, 0x1D, 0x1A, 0x1C, 0x1C, 0x20,
        0x24, 0x2E, 0x27, 0x20, 0x22, 0x2C, 0x23, 0x1C, 0x1C, 0x28, 0x37, 0x29, 0x2C, 0x30, 0x31,
        0x34, 0x34, 0x34, 0x1F, 0x27, 0x39, 0x3D, 0x38, 0x32, 0x3C, 0x2E, 0x33, 0x34, 0x32, 0xFF,
        0xDB, 0x00, 0x43, 0x01, 0x09, 0x09, 0x09, 0x0C, 0x0B, 0x0C, 0x18, 0x0D, 0x0D, 0x18, 0x32,
        0x21, 0x1C, 0x21, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
        0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
        0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32,
        0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0x32, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x02,
        0x00, 0x02, 0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xFF, 0xC4, 0x00,
        0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
        0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05,
        0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
        0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08,
        0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A,
        0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56,
        0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75,
        0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93,
        0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9,
        0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6,
        0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
        0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7,
        0xF8, 0xF9, 0xFA, 0xFF, 0xC4, 0x00, 0x1F, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05,
        0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x11, 0x00, 0x02, 0x01, 0x02,
        0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00, 0x01, 0x02,
        0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22,
        0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15,
        0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
        0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47,
        0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66,
        0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84,
        0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A,
        0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7,
        0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4,
        0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA,
        0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01,
        0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00, 0x8E, 0x8A, 0x28, 0xAF, 0x9A, 0x3E, 0xC0,
        0xFF, 0xD9,
    ];

    #[test]
    fn orientation_90_cw_swaps_dims() {
        let src = vec![Color32::RED, Color32::GREEN];
        let (nw, nh, out) = apply_orientation_color32(&src, 2, 1, 6);
        assert_eq!((nw, nh), (1, 2));
        assert_eq!(out[0], Color32::RED);
        assert_eq!(out[1], Color32::GREEN);
    }

    #[test]
    fn decodes_synthetic_fuji_raf_preview_safely() {
        let dir = std::env::temp_dir().join("rafaga_test_raf_v3");
        let _ = std::fs::create_dir_all(&dir);
        let raf_path = dir.join("DSCF0001.RAF");

        let mut header = vec![0u8; 0x94];
        header[0..16].copy_from_slice(RAF_MAGIC);
        header[0x1C..0x24].copy_from_slice(b"X100VI\0\0");
        header[0x54..0x58].copy_from_slice(&0x94u32.to_be_bytes());
        header[0x58..0x5C].copy_from_slice(&(TINY_JPEG.len() as u32).to_be_bytes());

        {
            let mut f = File::create(&raf_path).unwrap();
            f.write_all(&header).unwrap();
            f.write_all(TINY_JPEG).unwrap();
            f.set_len(10 * 1024 * 1024).unwrap();
        }

        let decoded =
            decode_file(&raf_path, DecodeVariant::RafPreview, 8192).expect("RAF preview decodes");
        assert_eq!(decoded.orig_width, 2);
        assert_eq!(decoded.orig_height, 2);
        assert_eq!(decoded.format, ImageFormat::Raf);
        assert_eq!(decoded.variant, DecodeVariant::RafPreview);
        assert_eq!(decoded.exif.camera.as_deref(), Some("X100VI"));

        assert!(decode_file(&raf_path, DecodeVariant::RafRawFast, 8192).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_png_and_webp() {
        let dir = std::env::temp_dir().join("rafaga_test_png_webp_v3");
        let _ = std::fs::create_dir_all(&dir);

        let img = image::RgbaImage::from_pixel(4, 3, image::Rgba([40, 120, 220, 180]));
        let png_path = dir.join("sample.png");
        let webp_path = dir.join("sample.webp");
        img.save_with_format(&png_path, ImgCrateFormat::Png).unwrap();
        img.save_with_format(&webp_path, ImgCrateFormat::WebP).unwrap();

        let d_png = decode_file(&png_path, DecodeVariant::Standard, 8192).unwrap();
        assert_eq!((d_png.orig_width, d_png.orig_height), (4, 3));
        assert_eq!(d_png.format, ImageFormat::Png);

        let d_webp = decode_file(&webp_path, DecodeVariant::Standard, 8192).unwrap();
        assert_eq!((d_webp.orig_width, d_webp.orig_height), (4, 3));
        assert_eq!(d_webp.format, ImageFormat::Webp);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_jpeg_and_raf_never_crash() {
        let dir = std::env::temp_dir().join("rafaga_test_corrupt_v3");
        let _ = std::fs::create_dir_all(&dir);
        let raf_path = dir.join("BAD.RAF");
        let jpg_path = dir.join("BAD.JPG");

        let mut bad = vec![0u8; 0x80];
        bad[0..16].copy_from_slice(RAF_MAGIC);
        bad[0x54..0x58].copy_from_slice(&0x60u32.to_be_bytes());
        bad[0x58..0x5C].copy_from_slice(&u32::MAX.to_be_bytes());
        std::fs::write(&raf_path, &bad).unwrap();
        std::fs::write(&jpg_path, b"\xFF\xD8\xFF\xE0not a valid jpeg").unwrap();

        assert!(decode_file(&raf_path, DecodeVariant::RafPreview, 8192).is_err());
        assert!(decode_file(&raf_path, DecodeVariant::RafRawFast, 8192).is_err());
        assert!(decode_file(&jpg_path, DecodeVariant::Standard, 8192).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_fujifilm_makernote_recipe() {
        // Minimal valid FUJIFILM MakerNote IFD with FilmMode=Classic Negative (0x800),
        // HighlightTone=32 (-2), ShadowTone=-16 (+1), Color=0xE0 (+3), Clarity=-4000 (-4).
        let mut mn = Vec::new();
        mn.extend_from_slice(b"FUJIFILM");
        mn.extend_from_slice(&12u32.to_le_bytes()); // IFD offset
        mn.extend_from_slice(&5u16.to_le_bytes()); // 5 entries
        let entries: [(u16, u16, u32, [u8; 4]); 5] = [
            (0x1401, 3, 1, 0x0800u32.to_le_bytes()),
            (0x1041, 9, 1, 32i32.to_le_bytes()),
            (0x1040, 9, 1, (-16i32).to_le_bytes()),
            (0x1003, 3, 1, 0x00E0u32.to_le_bytes()),
            (0x100F, 9, 1, (-4000i32).to_le_bytes()),
        ];
        for (tag, typ, cnt, val) in entries {
            mn.extend_from_slice(&tag.to_le_bytes());
            mn.extend_from_slice(&typ.to_le_bytes());
            mn.extend_from_slice(&cnt.to_le_bytes());
            mn.extend_from_slice(&val);
        }

        let recipe = parse_fuji_makernote(&mn, Some("+0.3 EV".into())).expect("recipe parsed");
        assert_eq!(recipe.film_simulation.as_deref(), Some("Classic Negative"));
        assert_eq!(recipe.highlight_tone.as_deref(), Some("-2"));
        assert_eq!(recipe.shadow_tone.as_deref(), Some("+1"));
        assert_eq!(recipe.color.as_deref(), Some("+3"));
        assert_eq!(recipe.clarity.as_deref(), Some("-4"));
        assert_eq!(recipe.exposure_comp.as_deref(), Some("+0.3 EV"));
    }
}
