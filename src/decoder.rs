use std::ffi::CString;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use egui::ColorImage;
use exif::{In, Tag, Value};
use image::ImageFormat as ImgCrateFormat;
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

const RAF_MAGIC: &[u8; 16] = b"FUJIFILMCCD-RAW ";
const RAF_HEADER_MIN_LEN: usize = 0x5C;
/// Safety cap so a malformed file can never trigger an OOM allocation.
const MAX_STANDARD_READ_BYTES: usize = 128 * 1024 * 1024;
const FALLBACK_SCAN_BYTES: usize = 16 * 1024 * 1024;
const EXIF_SNIFF_BYTES: usize = 128 * 1024;

#[repr(C)]
struct RafRawResult {
    rgba: *mut u8,
    width: u32,
    height: u32,
    error: i32,
}

unsafe extern "C" {
    fn rafaga_decode_raw(path: *const std::ffi::c_char, quality_mode: i32) -> RafRawResult;
    fn rafaga_free_raw(res: RafRawResult);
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
    /// Standard decode for JPG, PNG, WebP.
    Standard,
    /// Instant embedded Fujifilm JPEG preview inside a .RAF (has camera film sim).
    RafPreview,
    /// Fast real unbaked X-Trans RAW decode (~10 MP on 40 MP sensor, ~100 ms warm).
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

#[derive(Debug, Clone, Default)]
pub struct ExifSummary {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub focal_length: Option<String>,
    pub aperture: Option<String>,
    pub shutter: Option<String>,
    pub iso: Option<String>,
    pub date_taken: Option<String>,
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
    pub orig_width: usize,
    pub orig_height: usize,
    pub file_size: u64,
    pub decode_ms: f32,
    pub format: ImageFormat,
    pub variant: DecodeVariant,
    pub exif: ExifSummary,
}

impl DecodedImage {
    pub fn approx_bytes(&self) -> usize {
        self.color_image.pixels.len() * std::mem::size_of::<egui::Color32>()
    }

    pub fn format_tag(&self) -> &'static str {
        match (self.format, self.variant) {
            (ImageFormat::Jpeg, _) => "JPG",
            (ImageFormat::Png, _) => "PNG",
            (ImageFormat::Webp, _) => "WEBP",
            (ImageFormat::Raf, DecodeVariant::RafPreview) => "RAF preview",
            (ImageFormat::Raf, DecodeVariant::RafRawFast) => "RAF RAW real",
            (ImageFormat::Raf, DecodeVariant::RafRawFull) => "RAF RAW 1:1",
            (ImageFormat::Raf, DecodeVariant::Standard) => "RAF",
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
            decode_jpeg_file(&mut file, file_size, max_texture_dim, t0)
        }
        ImageFormat::Png => {
            decode_raster_file(&mut file, file_size, ImageFormat::Png, ImgCrateFormat::Png, max_texture_dim, t0)
        }
        ImageFormat::Webp => {
            decode_raster_file(&mut file, file_size, ImageFormat::Webp, ImgCrateFormat::WebP, max_texture_dim, t0)
        }
        ImageFormat::Raf => match variant {
            DecodeVariant::RafRawFast => {
                decode_raf_real_raw(path, &mut file, file_size, 0, DecodeVariant::RafRawFast, max_texture_dim, t0)
            }
            DecodeVariant::RafRawFull => {
                decode_raf_real_raw(path, &mut file, file_size, 1, DecodeVariant::RafRawFull, max_texture_dim, t0)
            }
            DecodeVariant::RafPreview | DecodeVariant::Standard => {
                decode_raf_preview(&mut file, file_size, max_texture_dim, t0)
            }
        },
    }
}

fn decode_jpeg_file(
    file: &mut File,
    file_size: u64,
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
        DecodeVariant::Standard,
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
        max_texture_dim,
        t0,
    )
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
    // Quick read-only EXIF sniff from the first 128 KB of the embedded JPEG inside the RAF
    // (takes <1 ms and gives full camera/lens/ISO/aperture/shutter metadata).
    let exif_summary = sniff_raf_exif(file, file_size);

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| "Ruta inválida para decodificador RAW".to_string())?;

    let raw_res = unsafe { rafaga_decode_raw(c_path.as_ptr(), quality_mode) };
    let err_code = raw_res.error;
    if err_code != 0 || raw_res.rgba.is_null() {
        unsafe { rafaga_free_raw(raw_res) };
        return Err(format!("libraw error {err_code}"));
    }

    let mut width = raw_res.width as usize;
    let mut height = raw_res.height as usize;
    let Some(byte_len) = width.checked_mul(height).and_then(|n| n.checked_mul(4)) else {
        unsafe { rafaga_free_raw(raw_res) };
        return Err("Dimensiones RAW inválidas".to_string());
    };

    let mut rgba = unsafe { std::slice::from_raw_parts(raw_res.rgba, byte_len).to_vec() };
    unsafe { rafaga_free_raw(raw_res) };

    let orig_width = width;
    let orig_height = height;

    let safe_max = max_texture_dim.max(2048);
    if width > safe_max || height > safe_max {
        let (dw, dh, downscaled) = downscale_to_fit(&rgba, width, height, safe_max);
        width = dw;
        height = dh;
        rgba = downscaled;
    }

    let color_image = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
    let decode_ms = t0.elapsed().as_secs_f32() * 1000.0;

    Ok(DecodedImage {
        color_image: Arc::new(color_image),
        orig_width,
        orig_height,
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
    let mut rgba = rgba_img.into_raw();

    if orientation != 1 {
        let (new_w, new_h, oriented) = apply_orientation(&rgba, width, height, orientation);
        width = new_w;
        height = new_h;
        rgba = oriented;
    }

    let orig_width = width;
    let orig_height = height;

    let safe_max = max_texture_dim.max(2048);
    if width > safe_max || height > safe_max {
        let (dw, dh, downscaled) = downscale_to_fit(&rgba, width, height, safe_max);
        width = dw;
        height = dh;
        rgba = downscaled;
    }

    let color_image = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
    let decode_ms = t0.elapsed().as_secs_f32() * 1000.0;

    Ok(DecodedImage {
        color_image: Arc::new(color_image),
        orig_width,
        orig_height,
        file_size,
        decode_ms,
        format,
        variant: DecodeVariant::Standard,
        exif: exif_summary,
    })
}

fn decode_jpeg_bytes(
    jpeg_bytes: Vec<u8>,
    raf_camera: Option<String>,
    file_size: u64,
    format: ImageFormat,
    variant: DecodeVariant,
    max_texture_dim: usize,
    t0: Instant,
) -> Result<DecodedImage, String> {
    let (orientation, mut exif_summary) = parse_exif(&jpeg_bytes);
    if exif_summary.camera.is_none() {
        exif_summary.camera = raf_camera;
    }

    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(32768)
        .set_max_height(32768);
    let mut decoder = JpegDecoder::new_with_options(&jpeg_bytes, options);
    let mut rgba = decoder
        .decode()
        .map_err(|e| format!("Error decodificando imagen: {e:?}"))?;
    let info = decoder
        .info()
        .ok_or_else(|| "No se pudo obtener la resolución de la imagen".to_string())?;

    let mut width = info.width as usize;
    let mut height = info.height as usize;
    drop(decoder);
    drop(jpeg_bytes);

    let expected_len = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "Dimensiones inválidas".to_string())?;
    if rgba.len() < expected_len {
        return Err("Buffer RGBA incompleto".to_string());
    }
    rgba.truncate(expected_len);

    if orientation != 1 {
        let (new_w, new_h, oriented) = apply_orientation(&rgba, width, height, orientation);
        width = new_w;
        height = new_h;
        rgba = oriented;
    }

    let orig_width = width;
    let orig_height = height;

    let safe_max = max_texture_dim.max(2048);
    if width > safe_max || height > safe_max {
        let (dw, dh, downscaled) = downscale_to_fit(&rgba, width, height, safe_max);
        width = dw;
        height = dh;
        rgba = downscaled;
    }

    let color_image = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
    let decode_ms = t0.elapsed().as_secs_f32() * 1000.0;

    Ok(DecodedImage {
        color_image: Arc::new(color_image),
        orig_width,
        orig_height,
        file_size,
        decode_ms,
        format,
        variant,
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

/// Extracts ONLY the embedded JPEG preview from a Fujifilm RAF file via header seek.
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

    (orientation, summary)
}

fn clean_exif_str(raw: &str) -> String {
    raw.trim().trim_matches('"').trim().to_string()
}

fn apply_orientation(src: &[u8], w: usize, h: usize, orientation: u32) -> (usize, usize, Vec<u8>) {
    let (dst_w, dst_h) = match orientation {
        5 | 6 | 7 | 8 => (h, w),
        _ => (w, h),
    };
    let mut dst = vec![0u8; dst_w * dst_h * 4];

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
            let s = (src_row + x) * 4;
            let d = (dy * dst_w + dx) * 4;
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }

    (dst_w, dst_h, dst)
}

fn downscale_to_fit(src: &[u8], w: usize, h: usize, max_dim: usize) -> (usize, usize, Vec<u8>) {
    let scale = (max_dim as f64 / w as f64).min(max_dim as f64 / h as f64);
    let dst_w = ((w as f64 * scale).round() as usize).max(1);
    let dst_h = ((h as f64 * scale).round() as usize).max(1);
    let mut dst = vec![0u8; dst_w * dst_h * 4];

    for dy in 0..dst_h {
        let sy = ((dy as f64 + 0.5) / scale).floor() as usize;
        let sy = sy.min(h - 1);
        let src_row = sy * w;
        let dst_row = dy * dst_w;
        for dx in 0..dst_w {
            let sx = ((dx as f64 + 0.5) / scale).floor() as usize;
            let sx = sx.min(w - 1);
            let s = (src_row + sx) * 4;
            let d = (dst_row + dx) * 4;
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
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
        let src = vec![255, 0, 0, 255, 0, 255, 0, 255];
        let (nw, nh, out) = apply_orientation(&src, 2, 1, 6);
        assert_eq!((nw, nh), (1, 2));
        assert_eq!(&out[0..4], &[255, 0, 0, 255]);
        assert_eq!(&out[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn decodes_synthetic_fuji_raf_preview_safely() {
        let dir = std::env::temp_dir().join("rafaga_test_raf_v2");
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

        // Corrupt payload -> libraw returns clean Err without crashing.
        assert!(decode_file(&raf_path, DecodeVariant::RafRawFast, 8192).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_png_and_webp() {
        let dir = std::env::temp_dir().join("rafaga_test_png_webp");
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
    fn corrupt_raf_never_panics_or_ooms() {
        let dir = std::env::temp_dir().join("rafaga_test_corrupt_v2");
        let _ = std::fs::create_dir_all(&dir);
        let raf_path = dir.join("BAD.RAF");

        let mut bad = vec![0u8; 0x80];
        bad[0..16].copy_from_slice(RAF_MAGIC);
        bad[0x54..0x58].copy_from_slice(&0x60u32.to_be_bytes());
        bad[0x58..0x5C].copy_from_slice(&u32::MAX.to_be_bytes());
        std::fs::write(&raf_path, &bad).unwrap();

        assert!(decode_file(&raf_path, DecodeVariant::RafPreview, 8192).is_err());
        assert!(decode_file(&raf_path, DecodeVariant::RafRawFast, 8192).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
