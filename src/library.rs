use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::decoder::{DecodeVariant, ImageFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Grouped,
    All,
    JpgOnly,
    RafOnly,
}

impl ViewMode {
    pub fn next(self) -> Self {
        match self {
            Self::Grouped => Self::All,
            Self::All => Self::JpgOnly,
            Self::JpgOnly => Self::RafOnly,
            Self::RafOnly => Self::Grouped,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Grouped => "Agrupados (JPG+RAF)",
            Self::All => "Todos los archivos",
            Self::JpgOnly => "Solo JPG",
            Self::RafOnly => "Solo RAF",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PhotoEntry {
    pub stem: String,
    pub jpg: Option<PathBuf>,
    pub raf: Option<PathBuf>,
    /// Standalone non-JPG/RAF image (PNG or WebP).
    pub other: Option<(PathBuf, ImageFormat)>,
}

impl PhotoEntry {
    pub fn has_pair(&self) -> bool {
        self.jpg.is_some() && self.raf.is_some()
    }

    pub fn active_path(&self, prefer_raf: bool) -> Option<&PathBuf> {
        if let Some((ref p, _)) = self.other {
            return Some(p);
        }
        if prefer_raf {
            self.raf.as_ref().or(self.jpg.as_ref())
        } else {
            self.jpg.as_ref().or(self.raf.as_ref())
        }
    }

    pub fn alternate_path(&self, prefer_raf: bool) -> Option<&PathBuf> {
        if !self.has_pair() {
            return None;
        }
        if prefer_raf {
            self.jpg.as_ref()
        } else {
            self.raf.as_ref()
        }
    }

    pub fn active_format(&self, prefer_raf: bool) -> Option<ImageFormat> {
        if let Some((_, fmt)) = self.other {
            return Some(fmt);
        }
        self.active_path(prefer_raf)
            .and_then(|p| ImageFormat::from_path(p))
    }

    pub fn badge(&self) -> &'static str {
        if let Some((_, fmt)) = self.other {
            return fmt.label();
        }
        match (&self.jpg, &self.raf) {
            (Some(_), Some(_)) => "JPG+RAF",
            (Some(_), None) => "JPG",
            (None, Some(_)) => "RAF",
            (None, None) => "",
        }
    }

    fn contains_path(&self, target: &Path) -> bool {
        self.jpg.as_deref() == Some(target)
            || self.raf.as_deref() == Some(target)
            || self.other.as_ref().is_some_and(|(p, _)| p.as_path() == target)
    }
}

#[derive(Debug, Clone)]
struct RawFile {
    path: PathBuf,
    stem_lower: String,
    stem_display: String,
    file_name_lower: String,
    format: ImageFormat,
}

pub struct PhotoLibrary {
    all_files: Vec<RawFile>,
    pub entries: Vec<PhotoEntry>,
    pub index: usize,
    pub mode: ViewMode,
    pub prefer_raf: bool,
}

impl PhotoLibrary {
    pub fn empty() -> Self {
        Self {
            all_files: Vec::new(),
            entries: Vec::new(),
            index: 0,
            mode: ViewMode::Grouped,
            prefer_raf: false,
        }
    }

    /// Instant 1-entry library so the first image starts decoding immediately
    /// while the full folder scan runs on a background thread.
    pub fn single_file(target: &Path) -> Self {
        let canonical = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        let Some(fmt) = ImageFormat::from_path(&canonical) else {
            return Self::empty();
        };
        let Some(rf) = make_raw_file(canonical, fmt) else {
            return Self::empty();
        };
        let prefer_raf = fmt == ImageFormat::Raf;
        let entry = match fmt {
            ImageFormat::Jpeg => PhotoEntry {
                stem: rf.stem_display.clone(),
                jpg: Some(rf.path.clone()),
                raf: None,
                other: None,
            },
            ImageFormat::Raf => PhotoEntry {
                stem: rf.stem_display.clone(),
                jpg: None,
                raf: Some(rf.path.clone()),
                other: None,
            },
            ImageFormat::Png | ImageFormat::Webp => PhotoEntry {
                stem: rf.stem_display.clone(),
                jpg: None,
                raf: None,
                other: Some((rf.path.clone(), fmt)),
            },
        };
        Self {
            all_files: vec![rf],
            entries: vec![entry],
            index: 0,
            mode: ViewMode::Grouped,
            prefer_raf,
        }
    }

    pub fn open(target: &Path) -> Self {
        let canonical = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        let (dir, initial_file) = if canonical.is_dir() {
            (canonical, None)
        } else {
            let parent = canonical
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            (parent, Some(canonical))
        };

        let mut all_files = scan_directory(&dir);

        if let Some(ref init) = initial_file {
            if let Some(fmt) = ImageFormat::from_path(init) {
                if !all_files.iter().any(|f| &f.path == init) {
                    if let Some(rf) = make_raw_file(init.clone(), fmt) {
                        all_files.push(rf);
                        sort_raw_files(&mut all_files);
                    }
                }
            }
        }

        let prefer_raf = initial_file
            .as_deref()
            .and_then(ImageFormat::from_path)
            .is_some_and(|fmt| fmt == ImageFormat::Raf);

        let mut lib = Self {
            all_files,
            entries: Vec::new(),
            index: 0,
            mode: ViewMode::Grouped,
            prefer_raf,
        };
        lib.rebuild_entries(initial_file.as_deref());
        lib
    }

    pub fn current(&self) -> Option<&PhotoEntry> {
        self.entries.get(self.index)
    }

    pub fn current_path(&self) -> Option<&PathBuf> {
        self.current()?.active_path(self.prefer_raf)
    }

    pub fn current_alternate_path(&self) -> Option<&PathBuf> {
        self.current()?.alternate_path(self.prefer_raf)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn step(&mut self, delta: isize) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let len = self.entries.len() as isize;
        let next = (self.index as isize + delta).rem_euclid(len) as usize;
        if next != self.index {
            self.index = next;
            true
        } else {
            false
        }
    }

    pub fn go_first(&mut self) -> bool {
        if !self.entries.is_empty() && self.index != 0 {
            self.index = 0;
            true
        } else {
            false
        }
    }

    pub fn go_last(&mut self) -> bool {
        if !self.entries.is_empty() && self.index + 1 != self.entries.len() {
            self.index = self.entries.len() - 1;
            true
        } else {
            false
        }
    }

    pub fn set_prefer_raf(&mut self, want_raf: bool) -> Option<ImageFormat> {
        let entry = self.entries.get(self.index)?;
        if !entry.has_pair() {
            return None;
        }
        self.prefer_raf = want_raf;
        entry.active_format(self.prefer_raf)
    }

    pub fn toggle_pair_format(&mut self) -> Option<ImageFormat> {
        let entry = self.entries.get(self.index)?;
        if !entry.has_pair() {
            return None;
        }
        self.prefer_raf = !self.prefer_raf;
        entry.active_format(self.prefer_raf)
    }

    pub fn cycle_mode(&mut self) -> ViewMode {
        let anchor_path = self.current_path().cloned();
        let anchor_stem = self.current().map(|e| e.stem.to_lowercase());

        self.mode = self.mode.next();
        self.rebuild_entries(anchor_path.as_deref());

        if let Some(stem) = anchor_stem {
            if self
                .current()
                .is_none_or(|e| e.stem.to_lowercase() != stem)
            {
                if let Some(pos) = self
                    .entries
                    .iter()
                    .position(|e| e.stem.to_lowercase() == stem)
                {
                    self.index = pos;
                }
            }
        }

        self.mode
    }

    /// Builds lean prefetch requests around the current photo.
    /// Prefetches ONLY fast previews / DCT-1/2 JPEGs (never heavy 84 MB neighbor RAWs)
    /// to keep RAM, CPU, and SD card I/O super low while keeping ←/→ and R instant.
    pub fn prefetch_requests(&self) -> Vec<(PathBuf, DecodeVariant)> {
        let mut out = Vec::with_capacity(4);
        let len = self.entries.len();
        if len == 0 {
            return out;
        }

        // 1. Paired alternate of current photo (fast JPG or 5 MB RAF preview).
        if let Some(alt) = self.current_alternate_path() {
            let var = match ImageFormat::from_path(alt) {
                Some(ImageFormat::Raf) => DecodeVariant::RafPreview,
                _ => DecodeVariant::Standard,
            };
            push_unique(&mut out, alt.clone(), var);
        }

        // 2. Immediate neighbors (+1, -1): fast preview for RAFs, Standard for JPG/PNG/WebP.
        for offset in [1isize, -1] {
            if len <= 1 {
                break;
            }
            let idx = (self.index as isize + offset).rem_euclid(len as isize) as usize;
            if idx == self.index {
                continue;
            }
            if let Some(p) = self.entries[idx].active_path(self.prefer_raf) {
                let var = match ImageFormat::from_path(p) {
                    Some(ImageFormat::Raf) => DecodeVariant::RafPreview,
                    _ => DecodeVariant::Standard,
                };
                push_unique(&mut out, p.clone(), var);
            }
        }

        out
    }

    fn rebuild_entries(&mut self, focus_path: Option<&Path>) {
        self.entries = match self.mode {
            ViewMode::Grouped => build_grouped(&self.all_files),
            ViewMode::All => self
                .all_files
                .iter()
                .map(|f| match f.format {
                    ImageFormat::Jpeg => PhotoEntry {
                        stem: f.stem_display.clone(),
                        jpg: Some(f.path.clone()),
                        raf: None,
                        other: None,
                    },
                    ImageFormat::Raf => PhotoEntry {
                        stem: f.stem_display.clone(),
                        jpg: None,
                        raf: Some(f.path.clone()),
                        other: None,
                    },
                    ImageFormat::Png | ImageFormat::Webp => PhotoEntry {
                        stem: f.stem_display.clone(),
                        jpg: None,
                        raf: None,
                        other: Some((f.path.clone(), f.format)),
                    },
                })
                .collect(),
            ViewMode::JpgOnly => self
                .all_files
                .iter()
                .filter(|f| f.format == ImageFormat::Jpeg)
                .map(|f| PhotoEntry {
                    stem: f.stem_display.clone(),
                    jpg: Some(f.path.clone()),
                    raf: None,
                    other: None,
                })
                .collect(),
            ViewMode::RafOnly => self
                .all_files
                .iter()
                .filter(|f| f.format == ImageFormat::Raf)
                .map(|f| PhotoEntry {
                    stem: f.stem_display.clone(),
                    jpg: None,
                    raf: Some(f.path.clone()),
                    other: None,
                })
                .collect(),
        };

        self.index = 0;
        if let Some(target) = focus_path {
            if let Some(pos) = self.entries.iter().position(|e| e.contains_path(target)) {
                self.index = pos;
            }
        }
    }
}

fn push_unique(out: &mut Vec<(PathBuf, DecodeVariant)>, p: PathBuf, v: DecodeVariant) {
    if !out.iter().any(|(ep, ev)| ep == &p && *ev == v) {
        out.push((p, v));
    }
}

fn build_grouped(files: &[RawFile]) -> Vec<PhotoEntry> {
    let mut pairs: BTreeMap<String, PhotoEntry> = BTreeMap::new();
    let mut standalone: Vec<PhotoEntry> = Vec::new();

    for f in files {
        match f.format {
            ImageFormat::Jpeg => {
                let entry = pairs
                    .entry(f.stem_lower.clone())
                    .or_insert_with(|| PhotoEntry {
                        stem: f.stem_display.clone(),
                        jpg: None,
                        raf: None,
                        other: None,
                    });
                if entry.jpg.is_none() {
                    entry.jpg = Some(f.path.clone());
                } else {
                    standalone.push(PhotoEntry {
                        stem: f.stem_display.clone(),
                        jpg: Some(f.path.clone()),
                        raf: None,
                        other: None,
                    });
                }
            }
            ImageFormat::Raf => {
                let entry = pairs
                    .entry(f.stem_lower.clone())
                    .or_insert_with(|| PhotoEntry {
                        stem: f.stem_display.clone(),
                        jpg: None,
                        raf: None,
                        other: None,
                    });
                if entry.raf.is_none() {
                    entry.raf = Some(f.path.clone());
                } else {
                    standalone.push(PhotoEntry {
                        stem: f.stem_display.clone(),
                        jpg: None,
                        raf: Some(f.path.clone()),
                        other: None,
                    });
                }
            }
            ImageFormat::Png | ImageFormat::Webp => {
                standalone.push(PhotoEntry {
                    stem: f.stem_display.clone(),
                    jpg: None,
                    raf: None,
                    other: Some((f.path.clone(), f.format)),
                });
            }
        }
    }

    let mut entries: Vec<PhotoEntry> = pairs.into_values().collect();
    entries.extend(standalone);
    entries.sort_by(|a, b| {
        natural_cmp(&a.stem.to_lowercase(), &b.stem.to_lowercase()).then_with(|| {
            let fa = a.badge();
            let fb = b.badge();
            fa.cmp(fb)
        })
    });
    entries
}

fn scan_directory(dir: &Path) -> Vec<RawFile> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(fmt) = ImageFormat::from_path(&path) {
            if let Some(rf) = make_raw_file(path, fmt) {
                files.push(rf);
            }
        }
    }
    sort_raw_files(&mut files);
    files
}

fn make_raw_file(path: PathBuf, format: ImageFormat) -> Option<RawFile> {
    let stem_display = path.file_stem()?.to_string_lossy().to_string();
    let stem_lower = stem_display.to_lowercase();
    let file_name_lower = path.file_name()?.to_string_lossy().to_lowercase();
    Some(RawFile {
        path,
        stem_lower,
        stem_display,
        file_name_lower,
        format,
    })
}

fn sort_raw_files(files: &mut [RawFile]) {
    files.sort_by(|a, b| {
        natural_cmp(&a.stem_lower, &b.stem_lower)
            .then_with(|| natural_cmp(&a.file_name_lower, &b.file_name_lower))
    });
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.bytes().peekable();
    let mut ib = b.bytes().peekable();

    loop {
        match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na = Vec::new();
                while let Some(&c) = ia.peek() {
                    if c.is_ascii_digit() {
                        na.push(c);
                        ia.next();
                    } else {
                        break;
                    }
                }
                let mut nb = Vec::new();
                while let Some(&c) = ib.peek() {
                    if c.is_ascii_digit() {
                        nb.push(c);
                        ib.next();
                    } else {
                        break;
                    }
                }
                let sa = na.iter().position(|&c| c != b'0').unwrap_or(na.len());
                let sb = nb.iter().position(|&c| c != b'0').unwrap_or(nb.len());
                let ord = (na.len() - sa)
                    .cmp(&(nb.len() - sb))
                    .then_with(|| na[sa..].cmp(&nb[sb..]))
                    .then_with(|| na.len().cmp(&nb.len()));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(ca), Some(cb)) => {
                ia.next();
                ib.next();
                let ord = ca.cmp(&cb);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort_orders_numbers_correctly() {
        assert_eq!(natural_cmp("dscf2", "dscf10"), Ordering::Less);
        assert_eq!(natural_cmp("dscf0010", "dscf0002"), Ordering::Greater);
        assert_eq!(natural_cmp("img_1", "img_1"), Ordering::Equal);
    }

    #[test]
    fn pairs_jpg_raf_and_keeps_png_webp() {
        let dir = std::env::temp_dir().join("rafaga_test_lib_v2");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        for name in [
            "DSCF2.JPG",
            "DSCF2.RAF",
            "DSCF10.JPG",
            "DSCF11.RAF",
            "logo.png",
            "banner.webp",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }

        let mut lib = PhotoLibrary::open(&dir.join("DSCF2.RAF"));
        assert_eq!(lib.len(), 5);
        assert_eq!(lib.current().unwrap().stem, "DSCF2");
        assert!(lib.current().unwrap().has_pair());
        assert_eq!(
            lib.current_path().unwrap().file_name().unwrap(),
            "DSCF2.RAF"
        );

        assert_eq!(lib.toggle_pair_format(), Some(ImageFormat::Jpeg));
        assert_eq!(
            lib.current_path().unwrap().file_name().unwrap(),
            "DSCF2.JPG"
        );

        // When viewing JPG, prefetch must NOT ask for heavy RafRawFast
        let pref = lib.prefetch_requests();
        assert!(!pref.iter().any(|(_, v)| *v == DecodeVariant::RafRawFast));
        assert!(pref
            .iter()
            .any(|(p, v)| p.file_name().unwrap() == "DSCF2.RAF" && *v == DecodeVariant::RafPreview));

        assert_eq!(lib.cycle_mode(), ViewMode::All);
        assert_eq!(lib.len(), 6);
        assert_eq!(lib.cycle_mode(), ViewMode::JpgOnly);
        assert_eq!(lib.len(), 2);
        assert_eq!(lib.cycle_mode(), ViewMode::RafOnly);
        assert_eq!(lib.len(), 2);
        assert_eq!(lib.cycle_mode(), ViewMode::Grouped);
        assert_eq!(lib.len(), 5);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
