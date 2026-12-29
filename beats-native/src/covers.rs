//! Cover art extraction, disk thumbnail caching, deterministic fallback covers,
//! and dominant-colour computation for Match Album Art and Now Playing gradients.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use image::imageops::FilterType;
use image::{ImageFormat, RgbaImage};
use lofty::file::TaggedFileExt;
use lofty::picture::{Picture, PictureType};
use lofty::probe::Probe;

pub const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "gif"];

pub const THUMB_SIZE: u32 = 256;
pub const BLUR_BG_SIZE: u32 = 128;
/// Gaussian sigma at 128 px resolution (~40 px visual spread/diameter while preserving poster shapes).
pub const BLUR_SIGMA: f32 = 14.0;
pub const FALLBACK_COUNT: usize = 7;

const FALLBACK_BYTES: [&[u8]; FALLBACK_COUNT] = [
    include_bytes!("../assets/fallback_covers/cover_1.jpg"),
    include_bytes!("../assets/fallback_covers/cover_2.jpg"),
    include_bytes!("../assets/fallback_covers/cover_3.jpg"),
    include_bytes!("../assets/fallback_covers/cover_4.jpg"),
    include_bytes!("../assets/fallback_covers/cover_5.jpg"),
    include_bytes!("../assets/fallback_covers/cover_6.jpg"),
    include_bytes!("../assets/fallback_covers/cover_7.jpg"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoverPalette {
    pub accent_dark: Rgb,
    pub accent_light: Rgb,
    pub bg_dark_start: Rgb,
    pub bg_dark_end: Rgb,
    pub bg_light_start: Rgb,
    pub bg_light_end: Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverExtractStatus {
    Extracted,
    AlreadyCached,
    NoPicture,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCover {
    pub has_real_cover: bool,
    pub cache_key: String,
    pub status: CoverExtractStatus,
}

#[derive(Debug, Clone)]
struct DirImageEntry {
    path: PathBuf,
    stem_lower: String,
    size: u64,
    mtime_secs: u64,
}

/// Per-scan directory image listing cache so each folder is read at most once.
#[derive(Default)]
pub struct DirImageCache {
    dirs: HashMap<PathBuf, Vec<DirImageEntry>>,
}

impl DirImageCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn entries_for(&mut self, dir: &Path) -> &[DirImageEntry] {
        let key = dir.to_path_buf();
        if !self.dirs.contains_key(&key) {
            let mut list = Vec::new();
            if let Ok(read_dir) = fs::read_dir(dir) {
                for entry in read_dir.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if !ft.is_file() {
                        continue;
                    }
                    let path = entry.path();
                    if !is_supported_image(&path) {
                        continue;
                    }
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let stem_lower = stem.to_lowercase();
                    let meta = entry.metadata().ok();
                    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    let mtime_secs = meta
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    list.push(DirImageEntry {
                        path,
                        stem_lower,
                        size,
                        mtime_secs,
                    });
                }
            }
            // Deterministic order: largest first, then path.
            list.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
            self.dirs.insert(key.clone(), list);
        }
        self.dirs.get(&key).map(|v| v.as_slice()).unwrap_or(&[])
    }
}

fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            IMAGE_EXTENSIONS
                .iter()
                .any(|supported| ext.eq_ignore_ascii_case(supported))
        })
}

fn named_cover_rank(stem_lower: &str) -> Option<u8> {
    match stem_lower {
        "cover" => Some(0),
        "folder" => Some(1),
        "front" => Some(2),
        "album" => Some(3),
        _ if stem_lower.starts_with("albumart") => Some(4),
        _ => None,
    }
}

fn hash_bytes_key(bytes: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    "emb".hash(&mut hasher);
    bytes.hash(&mut hasher);
    format!("emb_{:016x}", hasher.finish())
}

fn hash_image_file_key(path: &Path, size: u64, mtime_secs: u64) -> String {
    let mut hasher = DefaultHasher::new();
    "img".hash(&mut hasher);
    path.to_string_lossy().to_lowercase().hash(&mut hasher);
    size.hash(&mut hasher);
    mtime_secs.hash(&mut hasher);
    format!("img_{:016x}", hasher.finish())
}

/// Orders picture candidates for decoding:
/// prefers `CoverFront`, then any other picture type, skipping `Icon` and `OtherIcon`.
pub fn order_picture_candidates<'a>(pictures: &[(&'a PictureType, &'a [u8])]) -> Vec<&'a [u8]> {
    let mut front = Vec::new();
    let mut others = Vec::new();
    for (pic_type, data) in pictures {
        match **pic_type {
            PictureType::Icon | PictureType::OtherIcon => continue,
            PictureType::CoverFront => front.push(*data),
            _ => others.push(*data),
        }
    }
    front.extend(others);
    front
}

fn order_lofty_pictures<'a>(pics: impl Iterator<Item = &'a Picture>) -> Vec<&'a [u8]> {
    let mut front = Vec::new();
    let mut others = Vec::new();
    for pic in pics {
        match pic.pic_type() {
            PictureType::Icon | PictureType::OtherIcon => continue,
            PictureType::CoverFront => front.push(pic.data()),
            _ => others.push(pic.data()),
        }
    }
    front.extend(others);
    front
}

/// Decoded 256x256 RGBA thumbnails and precomputed 128x128 blurred backgrounds
/// for the 7 embedded fallback covers.
pub struct FallbackCovers {
    rgba: Vec<Vec<u8>>,
    blurred_rgba: Vec<(Vec<u8>, u32, u32)>,
    palettes: Vec<CoverPalette>,
}

impl FallbackCovers {
    pub fn load_embedded() -> Self {
        let mut rgba = Vec::with_capacity(FALLBACK_COUNT);
        let mut blurred_rgba = Vec::with_capacity(FALLBACK_COUNT);
        let mut palettes = Vec::with_capacity(FALLBACK_COUNT);

        for bytes in FALLBACK_BYTES {
            let decoded = match image::load_from_memory(bytes) {
                Ok(img) => img
                    .resize_to_fill(THUMB_SIZE, THUMB_SIZE, FilterType::Triangle)
                    .to_rgba8(),
                Err(_) => RgbaImage::from_pixel(
                    THUMB_SIZE,
                    THUMB_SIZE,
                    image::Rgba([28, 42, 46, 255]),
                ),
            };
            let raw = decoded.into_raw();
            let blurred = blur_cover_rgba(&raw, THUMB_SIZE, THUMB_SIZE);
            let (bw, bh) = blurred.dimensions();
            blurred_rgba.push((blurred.into_raw(), bw, bh));
            palettes.push(extract_cover_palette(&raw));
            rgba.push(raw);
        }

        Self {
            rgba,
            blurred_rgba,
            palettes,
        }
    }

    pub fn rgba(&self, index: u8) -> &[u8] {
        let i = (index as usize) % self.rgba.len().max(1);
        self.rgba[i].as_slice()
    }

    pub fn blurred_rgba(&self, index: u8) -> (&[u8], u32, u32) {
        let i = (index as usize) % self.blurred_rgba.len().max(1);
        let (ref buf, w, h) = self.blurred_rgba[i];
        (buf.as_slice(), w, h)
    }

    pub fn palette(&self, index: u8) -> CoverPalette {
        let i = (index as usize) % self.palettes.len().max(1);
        self.palettes[i]
    }
}

/// Deterministic fallback index in `0..=6` using `std::collections::hash_map::DefaultHasher`.
pub fn fallback_index_for_album(album: &str, artist: &str) -> u8 {
    let key = format!(
        "{}\0{}",
        album.trim().to_lowercase(),
        artist.trim().to_lowercase()
    );
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    (hasher.finish() % (FALLBACK_COUNT as u64)) as u8
}

/// Deterministic hex cache filename key for an album + artist pair.
pub fn cover_cache_key(album: &str, artist: &str) -> String {
    let key = format!(
        "{}\0{}",
        album.trim().to_lowercase(),
        artist.trim().to_lowercase()
    );
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Returns `%APPDATA%\com.beats.player\covers-v2` on Windows (platform config dir elsewhere).
pub fn default_cache_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|base| base.join("com.beats.player").join("covers-v2"))
}

pub fn cache_png_path(cache_dir: &Path, key: &str) -> PathBuf {
    cache_dir.join(format!("{key}.png"))
}

pub fn cache_blur_png_path(cache_dir: &Path, key: &str) -> PathBuf {
    cache_dir.join(format!("{key}_blur.png"))
}

/// Resizes `src_rgba` to fit within `BLUR_BG_SIZE` while preserving its aspect ratio,
/// then applies a Gaussian blur (`BLUR_SIGMA`) suitable for full-screen upscaled Now Playing backgrounds.
pub fn blur_cover_rgba(src_rgba: &[u8], width: u32, height: u32) -> RgbaImage {
    let fallback = RgbaImage::from_pixel(
        BLUR_BG_SIZE,
        BLUR_BG_SIZE,
        image::Rgba([22, 30, 34, 255]),
    );
    if width == 0 || height == 0 {
        return fallback;
    }
    let Some(img) = RgbaImage::from_raw(width, height, src_rgba.to_vec()) else {
        return fallback;
    };
    let dynamic = image::DynamicImage::ImageRgba8(img);
    let small = dynamic
        .resize(BLUR_BG_SIZE, BLUR_BG_SIZE, FilterType::Triangle)
        .to_rgba8();
    image::imageops::blur(&small, BLUR_SIGMA)
}

/// Generates and caches `<key>_blur.png` atomically **once per album**.
/// If the blurred file already exists, returns its path without re-running Gaussian blur.
pub fn ensure_blurred_bg_cached(
    cache_dir: &Path,
    key: &str,
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
) -> Option<PathBuf> {
    let dest = cache_blur_png_path(cache_dir, key);
    if dest.is_file() {
        return Some(dest);
    }
    let blurred = blur_cover_rgba(src_rgba, src_w, src_h);
    fs::create_dir_all(cache_dir).ok()?;
    let tmp = cache_dir.join(format!("{key}_blur.png.tmp"));
    let write_ok = File::create(&tmp).ok().and_then(|file| {
        let mut writer = BufWriter::new(file);
        blurred.write_to(&mut writer, ImageFormat::Png).ok()
    });
    if write_ok.is_none() {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    if fs::rename(&tmp, &dest).is_err() {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    Some(dest)
}

/// Loads a cached blurred background PNG as `(rgba8_bytes, width, height)`.
pub fn load_blurred_bg_rgba(cache_dir: &Path, key: &str) -> Option<(Vec<u8>, u32, u32)> {
    let path = cache_blur_png_path(cache_dir, key);
    if !path.is_file() {
        return None;
    }
    let img = image::open(path).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((img.into_raw(), w, h))
}

fn write_png_atomic(cache_dir: &Path, filename: &str, rgba: &RgbaImage) -> bool {
    if fs::create_dir_all(cache_dir).is_err() {
        return false;
    }
    let dest = cache_dir.join(filename);
    let tmp = cache_dir.join(format!("{filename}.tmp"));
    let write_ok = File::create(&tmp).ok().and_then(|file| {
        let mut writer = BufWriter::new(file);
        rgba.write_to(&mut writer, ImageFormat::Png).ok()
    });
    if write_ok.is_none() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, &dest).is_err() {
        if dest.exists() {
            if let Ok(meta) = fs::metadata(&dest) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&dest, perms);
                }
            }
            if fs::remove_file(&dest).is_ok() && fs::rename(&tmp, &dest).is_ok() {
                return true;
            }
        }
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

fn cache_decoded_bytes(cache_dir: &Path, key: &str, raw_bytes: &[u8]) -> Option<CoverExtractStatus> {
    let dest = cache_png_path(cache_dir, key);
    if dest.is_file() {
        return Some(CoverExtractStatus::AlreadyCached);
    }
    let decoded = image::load_from_memory(raw_bytes).ok()?;
    let thumb = decoded
        .resize_to_fill(THUMB_SIZE, THUMB_SIZE, FilterType::Triangle)
        .to_rgba8();
    if write_png_atomic(cache_dir, &format!("{key}.png"), &thumb) {
        Some(CoverExtractStatus::Extracted)
    } else {
        None
    }
}

fn cache_image_entry(cache_dir: &Path, entry: &DirImageEntry) -> Option<ResolvedCover> {
    let key = hash_image_file_key(&entry.path, entry.size, entry.mtime_secs);
    let dest = cache_png_path(cache_dir, &key);
    if dest.is_file() {
        return Some(ResolvedCover {
            has_real_cover: true,
            cache_key: key,
            status: CoverExtractStatus::AlreadyCached,
        });
    }
    let bytes = fs::read(&entry.path).ok()?;
    let status = cache_decoded_bytes(cache_dir, &key, &bytes)?;
    Some(ResolvedCover {
        has_real_cover: true,
        cache_key: key,
        status,
    })
}

fn is_same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn is_within_root(dir: &Path, root: &Path) -> bool {
    if dir.starts_with(root) {
        return true;
    }
    match (fs::canonicalize(dir), fs::canonicalize(root)) {
        (Ok(cd), Ok(cr)) => cd.starts_with(cr),
        _ => false,
    }
}

/// Resolves and caches a song's album art following the v8.1.0 resolution order:
/// (a) embedded picture (`CoverFront` preferred, else any other picture except `Icon`/`OtherIcon`)
/// (b) same-folder image with the same file stem as the song
/// (c) same-folder named cover (`cover`, `folder`, `front`, `album`, `albumart*`), then any image (largest first)
/// (d) parent folders, nearest first, stopping at `music_root` (in `music_root` itself, named files only!)
/// (e) returns `has_real_cover: false` so the caller uses the 7 fallback covers.
///
/// For files outside the library pass `music_root = None`, which applies (a), (b), (c) only.
/// All errors are handled via `Result`/`Option` (safe under `panic = "abort"`).
pub fn resolve_and_cache_song_cover(
    audio_path: &Path,
    music_root: Option<&Path>,
    cache_dir: &Path,
    dir_cache: &mut DirImageCache,
) -> ResolvedCover {
    let mut saw_error = false;

    // (a) Embedded picture from audio tags.
    match Probe::open(audio_path).and_then(|p| p.read()) {
        Ok(tagged) => {
            let candidates = order_lofty_pictures(tagged.tags().iter().flat_map(|t| t.pictures()));
            for pic_bytes in candidates {
                let key = hash_bytes_key(pic_bytes);
                if let Some(status) = cache_decoded_bytes(cache_dir, &key, pic_bytes) {
                    return ResolvedCover {
                        has_real_cover: true,
                        cache_key: key,
                        status,
                    };
                } else {
                    saw_error = true;
                }
            }
        }
        Err(_) => {
            saw_error = true;
        }
    }

    let Some(song_dir) = audio_path.parent() else {
        return ResolvedCover {
            has_real_cover: false,
            cache_key: String::new(),
            status: if saw_error {
                CoverExtractStatus::Error
            } else {
                CoverExtractStatus::NoPicture
            },
        };
    };

    // (b) Same-folder image with the same file stem as the song.
    if let Some(song_stem) = audio_path.file_stem().and_then(|s| s.to_str()) {
        let stem_lower = song_stem.to_lowercase();
        let same_stem_matches: Vec<DirImageEntry> = dir_cache
            .entries_for(song_dir)
            .iter()
            .filter(|e| e.stem_lower == stem_lower)
            .cloned()
            .collect();
        for entry in &same_stem_matches {
            if let Some(resolved) = cache_image_entry(cache_dir, entry) {
                return resolved;
            }
            saw_error = true;
        }
    }

    // (c) Same folder + (d) parent folders up to music_root.
    let mut current_dir = song_dir.to_path_buf();
    let mut at_song_dir = true;
    loop {
        let at_music_root = music_root.is_some_and(|root| is_same_dir(&current_dir, root));
        if !at_song_dir {
            let Some(root) = music_root else {
                break;
            };
            if !is_within_root(&current_dir, root) {
                break;
            }
        }

        let entries: Vec<DirImageEntry> = dir_cache.entries_for(&current_dir).to_vec();

        // Named cover files first (`cover`, `folder`, `front`, `album`, `albumart*`), largest tie-break.
        let mut named: Vec<(u8, &DirImageEntry)> = entries
            .iter()
            .filter_map(|e| named_cover_rank(&e.stem_lower).map(|rank| (rank, e)))
            .collect();
        named.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.size.cmp(&a.1.size)));
        for (_, entry) in named {
            if let Some(resolved) = cache_image_entry(cache_dir, entry) {
                return resolved;
            }
            saw_error = true;
        }

        // In the music root itself accept ONLY named cover files (never "any image").
        if !at_music_root {
            for entry in &entries {
                if named_cover_rank(&entry.stem_lower).is_some() {
                    continue;
                }
                if let Some(resolved) = cache_image_entry(cache_dir, entry) {
                    return resolved;
                }
                saw_error = true;
            }
        }

        if at_music_root || music_root.is_none() {
            break;
        }
        let Some(parent) = current_dir.parent() else {
            break;
        };
        if parent == current_dir {
            break;
        }
        current_dir = parent.to_path_buf();
        at_song_dir = false;
    }

    ResolvedCover {
        has_real_cover: false,
        cache_key: String::new(),
        status: if saw_error {
            CoverExtractStatus::Error
        } else {
            CoverExtractStatus::NoPicture
        },
    }
}

/// Extracts the first decodable picture (`CoverFront` preferred, else other non-icon picture)
/// from `audio_path`, resizes to a 256x256 square PNG, and caches it atomically under `key`.
#[cfg(test)]
pub fn extract_and_cache_cover(
    audio_path: &Path,
    cache_dir: &Path,
    key: &str,
) -> CoverExtractStatus {
    let dest = cache_png_path(cache_dir, key);
    if dest.is_file() {
        return CoverExtractStatus::AlreadyCached;
    }

    let Ok(tagged) = Probe::open(audio_path).and_then(|p| p.read()) else {
        return CoverExtractStatus::Error;
    };

    let candidates = order_lofty_pictures(tagged.tags().iter().flat_map(|t| t.pictures()));
    if candidates.is_empty() {
        return CoverExtractStatus::NoPicture;
    }

    for pic_bytes in candidates {
        if let Some(status) = cache_decoded_bytes(cache_dir, key, pic_bytes) {
            return status;
        }
    }
    CoverExtractStatus::Error
}

/// Loads a cached 256x256 PNG thumbnail into raw RGBA8 bytes on demand.
pub fn load_cached_thumbnail_rgba(cache_dir: &Path, key: &str) -> Option<Vec<u8>> {
    let path = cache_png_path(cache_dir, key);
    if !path.is_file() {
        return None;
    }
    let img = image::open(path).ok()?;
    let rgba = if img.width() == THUMB_SIZE && img.height() == THUMB_SIZE {
        img.to_rgba8()
    } else {
        img.resize_to_fill(THUMB_SIZE, THUMB_SIZE, FilterType::Triangle)
            .to_rgba8()
    };
    Some(rgba.into_raw())
}

/// Small bounded on-demand cache of 256x256 Slint thumbnails (keeps RAM low).
pub struct ThumbnailMemoryCache {
    entries: HashMap<String, slint::Image>,
    order: Vec<String>,
    max_entries: usize,
}

impl ThumbnailMemoryCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
            max_entries: max_entries.max(8),
        }
    }

    pub fn get_or_load(&mut self, cache_dir: &Path, key: &str) -> Option<slint::Image> {
        if let Some(img) = self.entries.get(key) {
            return Some(img.clone());
        }
        let raw = load_cached_thumbnail_rgba(cache_dir, key)?;
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &raw,
            THUMB_SIZE,
            THUMB_SIZE,
        );
        let img = slint::Image::from_rgba8(buffer);
        if self.entries.len() >= self.max_entries {
            if let Some(oldest) = self.order.first().cloned() {
                self.order.remove(0);
                self.entries.remove(&oldest);
            }
        }
        self.order.push(key.to_owned());
        self.entries.insert(key.to_owned(), img.clone());
        Some(img)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

/// Small bounded memory cache of 128 px blurred Slint background images (one per album).
pub struct BlurredBgCache {
    entries: HashMap<String, slint::Image>,
    order: Vec<String>,
    max_entries: usize,
}

impl BlurredBgCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
            max_entries: max_entries.max(4),
        }
    }

    pub fn get_or_build(
        &mut self,
        cache_dir: &Path,
        key: &str,
        src_rgba: Option<&[u8]>,
    ) -> Option<slint::Image> {
        if let Some(img) = self.entries.get(key) {
            return Some(img.clone());
        }
        if !cache_blur_png_path(cache_dir, key).is_file() {
            if let Some(raw) = src_rgba {
                ensure_blurred_bg_cached(cache_dir, key, raw, THUMB_SIZE, THUMB_SIZE)?;
            } else {
                let loaded = load_cached_thumbnail_rgba(cache_dir, key)?;
                ensure_blurred_bg_cached(cache_dir, key, &loaded, THUMB_SIZE, THUMB_SIZE)?;
            }
        }
        let (raw, w, h) = load_blurred_bg_rgba(cache_dir, key)?;
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&raw, w, h);
        let img = slint::Image::from_rgba8(buffer);
        if self.entries.len() >= self.max_entries {
            if let Some(oldest) = self.order.first().cloned() {
                self.order.remove(0);
                self.entries.remove(&oldest);
            }
        }
        self.order.push(key.to_owned());
        self.entries.insert(key.to_owned(), img.clone());
        Some(img)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

/// Computes dominant vibrant accent & two-stop Now Playing background colours from 256x256 RGBA8 bytes.
/// Guarantees readability-safe lightness ranges:
///   - dark mode accent lightness in [0.58, 0.72]
///   - light mode accent lightness in [0.30, 0.44]
pub fn extract_cover_palette(rgba: &[u8]) -> CoverPalette {
    // Quantize saturated non-extreme pixels into a compact 12-hue bucket table.
    let mut hue_weight = [0.0f64; 12];
    let mut hue_r = [0.0f64; 12];
    let mut hue_g = [0.0f64; 12];
    let mut hue_b = [0.0f64; 12];
    let mut sum_r = 0.0f64;
    let mut sum_g = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut count = 0.0f64;

    // Sample every 4th pixel for speed on 256x256 thumbnails (16,384 samples max).
    for chunk in rgba.chunks_exact(16) {
        let r = chunk[0] as f64 / 255.0;
        let g = chunk[1] as f64 / 255.0;
        let b = chunk[2] as f64 / 255.0;
        sum_r += r;
        sum_g += g;
        sum_b += b;
        count += 1.0;

        let (h, s, l) = rgb_to_hsl(r, g, b);
        if s >= 0.16 && (0.10..=0.90).contains(&l) {
            let bucket = ((h / 30.0) as usize).min(11);
            let w = s * (1.0 - (l - 0.5).abs() * 1.1);
            hue_weight[bucket] += w;
            hue_r[bucket] += r * w;
            hue_g[bucket] += g * w;
            hue_b[bucket] += b * w;
        }
    }

    let primary_bucket = hue_weight
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .filter(|(_, w)| **w > 0.01)
        .map(|(i, _)| i);

    let (base_r, base_g, base_b) = match primary_bucket {
        Some(i) => (
            hue_r[i] / hue_weight[i],
            hue_g[i] / hue_weight[i],
            hue_b[i] / hue_weight[i],
        ),
        None if count > 0.0 => (sum_r / count, sum_g / count, sum_b / count),
        None => (0.23, 0.85, 0.76), // fallback teal
    };

    let (h, s, l) = rgb_to_hsl(base_r, base_g, base_b);
    let accent_sat = s.clamp(0.48, 0.88);
    let dark_accent_l = l.clamp(0.58, 0.72);
    let light_accent_l = l.clamp(0.30, 0.44);

    let secondary_bucket = hue_weight
        .iter()
        .enumerate()
        .filter(|(i, w)| Some(*i) != primary_bucket && **w > 0.01)
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, _)| i);

    let sec_h = match secondary_bucket {
        Some(i) => rgb_to_hsl(
            hue_r[i] / hue_weight[i],
            hue_g[i] / hue_weight[i],
            hue_b[i] / hue_weight[i],
        )
        .0,
        None => (h + 38.0) % 360.0,
    };

    let dark_bg_sat = s.clamp(0.28, 0.56);
    let light_bg_sat = s.clamp(0.20, 0.45);

    CoverPalette {
        accent_dark: hsl_to_rgb(h, accent_sat, dark_accent_l),
        accent_light: hsl_to_rgb(h, accent_sat, light_accent_l),
        bg_dark_start: hsl_to_rgb(h, dark_bg_sat, 0.16),
        bg_dark_end: hsl_to_rgb(sec_h, dark_bg_sat * 0.75, 0.07),
        bg_light_start: hsl_to_rgb(h, light_bg_sat, 0.88),
        bg_light_end: hsl_to_rgb(sec_h, light_bg_sat * 0.7, 0.96),
    }
}

pub fn rgb_lightness(c: Rgb) -> f64 {
    rgb_to_hsl(c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0).2
}

pub fn lighten_rgb(c: Rgb, delta: f64) -> Rgb {
    let (h, s, l) = rgb_to_hsl(c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0);
    hsl_to_rgb(h, s, (l + delta).clamp(0.0, 1.0))
}

fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;
    let l = (max_c + min_c) * 0.5;

    if delta <= 1e-6 {
        return (0.0, 0.0, l);
    }

    let s = if l > 0.5 {
        delta / (2.0 - max_c - min_c)
    } else {
        delta / (max_c + min_c)
    };

    let h = if (max_c - r).abs() <= 1e-6 {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if (max_c - g).abs() <= 1e-6 {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };

    (h, s, l)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> Rgb {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h_prime = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h_prime.rem_euclid(2.0) - 1.0).abs());

    let (r1, g1, b1) = match h_prime as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    Rgb {
        r: ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        g: ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        b: ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "beats_covers_test_{}_{}_{}_{}",
                label,
                std::process::id(),
                nanos,
                seq
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn fallback_pick_is_deterministic_and_in_range() {
        for (album, artist) in [
            ("Rockstar", "A.R. Rahman"),
            ("2 States", "Arijit Singh"),
            ("Unknown Album", "Unknown Artist"),
            ("धुरंधर", "Artist"),
            ("", ""),
        ] {
            let a = fallback_index_for_album(album, artist);
            let b = fallback_index_for_album(album, artist);
            assert_eq!(a, b);
            assert!(a < FALLBACK_COUNT as u8);
        }
    }

    #[test]
    fn embedded_fallback_covers_decode_to_256_px() {
        let covers = FallbackCovers::load_embedded();
        for i in 0..FALLBACK_COUNT as u8 {
            assert_eq!(
                covers.rgba(i).len(),
                (THUMB_SIZE * THUMB_SIZE * 4) as usize
            );
        }
    }

    #[test]
    fn dominant_colour_stays_within_readability_ranges() {
        let raw = vec![240u8, 80, 60, 255].repeat((THUMB_SIZE * THUMB_SIZE) as usize);
        let pal = extract_cover_palette(&raw);
        let dark_l = rgb_lightness(pal.accent_dark);
        let light_l = rgb_lightness(pal.accent_light);
        assert!(
            (0.55..=0.75).contains(&dark_l),
            "dark accent lightness out of range: {dark_l}"
        );
        assert!(
            (0.28..=0.48).contains(&light_l),
            "light accent lightness out of range: {light_l}"
        );
    }

    #[test]
    fn cached_cover_thumbnail_missing_audio_returns_error() {
        let dir = TempDir::new("missing_cover");
        let audio = dir.path.join("broken.mp3");
        fs::write(&audio, b"not audio").unwrap();
        let status = extract_and_cache_cover(&audio, &dir.path, "abc123");
        assert_eq!(status, CoverExtractStatus::Error);
    }

    #[test]
    fn load_cached_thumbnail_resizes_to_256_px() {
        let dir = TempDir::new("thumb_cache");
        let key = "test_key";
        let path = cache_png_path(&dir.path, key);
        let img = RgbaImage::from_pixel(32, 32, image::Rgba([20, 180, 160, 255]));
        img.save(&path).unwrap();

        let loaded = load_cached_thumbnail_rgba(&dir.path, key).expect("load cached png");
        assert_eq!(loaded.len(), (THUMB_SIZE * THUMB_SIZE * 4) as usize);
    }

    #[test]
    fn blur_function_preserves_aspect_ratio() {
        // Square 256x256 -> 128x128
        let sq = vec![180u8, 60, 90, 255].repeat((THUMB_SIZE * THUMB_SIZE) as usize);
        let sq_blur = blur_cover_rgba(&sq, THUMB_SIZE, THUMB_SIZE);
        assert_eq!(sq_blur.dimensions(), (BLUR_BG_SIZE, BLUR_BG_SIZE));

        // Rectangular 320x160 (2:1) -> 128x64 (2:1)
        let (rw, rh) = (320u32, 160u32);
        let rect = vec![60u8, 120, 220, 255].repeat((rw * rh) as usize);
        let rect_blur = blur_cover_rgba(&rect, rw, rh);
        let (bw, bh) = rect_blur.dimensions();
        let src_ratio = rw as f32 / rh as f32;
        let out_ratio = bw as f32 / bh as f32;
        assert!(
            (src_ratio - out_ratio).abs() < 0.05,
            "aspect ratio changed: {src_ratio} -> {out_ratio}"
        );
    }

    #[test]
    fn blur_cache_file_created_once_per_album() {
        let dir = TempDir::new("blur_cache_once");
        let key = "album_xyz";
        let src = vec![220u8, 100, 40, 255].repeat((THUMB_SIZE * THUMB_SIZE) as usize);

        let first = ensure_blurred_bg_cached(&dir.path, key, &src, THUMB_SIZE, THUMB_SIZE)
            .expect("first blur cache write");
        assert!(first.is_file());

        // Overwrite with sentinel bytes; second call must NOT regenerate or overwrite existing cache file.
        let sentinel = b"cached-sentinel";
        fs::write(&first, sentinel).unwrap();

        let second = ensure_blurred_bg_cached(&dir.path, key, &src, THUMB_SIZE, THUMB_SIZE)
            .expect("second blur cache lookup");
        assert_eq!(second, first);
        assert_eq!(fs::read(&second).unwrap(), sentinel);
    }

    #[test]
    fn gradient_background_colours_stay_in_readability_range() {
        let raw = vec![240u8, 190, 40, 255].repeat((THUMB_SIZE * THUMB_SIZE) as usize);
        let pal = extract_cover_palette(&raw);
        assert!(rgb_lightness(pal.bg_dark_start) <= 0.25);
        assert!(rgb_lightness(pal.bg_dark_end) <= 0.25);
        assert!(rgb_lightness(pal.bg_light_start) >= 0.80);
        assert!(rgb_lightness(pal.bg_light_end) >= 0.80);
    }

    fn write_tiny_png(path: &Path, r: u8, g: u8, b: u8) {
        let img = RgbaImage::from_pixel(4, 4, image::Rgba([r, g, b, 255]));
        img.save(path).expect("save tiny test png");
    }

    #[test]
    fn m4a_style_other_picture_type_is_accepted_and_icons_are_skipped() {
        let icon = b"icon-bytes".as_slice();
        let other_icon = b"other-icon-bytes".as_slice();
        let mp4_other = b"mp4-other-cover".as_slice();
        let front = b"cover-front".as_slice();

        let only_other = [
            (&PictureType::Icon, icon),
            (&PictureType::OtherIcon, other_icon),
            (&PictureType::Other, mp4_other),
        ];
        assert_eq!(order_picture_candidates(&only_other), vec![mp4_other]);

        let front_preferred = [
            (&PictureType::Other, mp4_other),
            (&PictureType::Icon, icon),
            (&PictureType::CoverFront, front),
        ];
        assert_eq!(
            order_picture_candidates(&front_preferred),
            vec![front, mp4_other]
        );
    }

    #[test]
    fn resolve_cover_prefers_same_stem_image_in_same_folder() {
        let dir = TempDir::new("same_stem");
        let cache = TempDir::new("same_stem_cache");
        let song = dir.path.join("MySong.mp3");
        fs::write(&song, b"not a real mp3").unwrap();
        write_tiny_png(&dir.path.join("cover.png"), 255, 0, 0);
        write_tiny_png(&dir.path.join("mysong.PNG"), 0, 200, 100);

        let mut dir_cache = DirImageCache::new();
        let resolved = resolve_and_cache_song_cover(&song, Some(&dir.path), &cache.path, &mut dir_cache);
        assert!(resolved.has_real_cover);
        let raw = load_cached_thumbnail_rgba(&cache.path, &resolved.cache_key).expect("cached thumb");
        // Green pixel proves same-stem image beat cover.png.
        assert!(raw[1] > raw[0], "expected green same-stem image, got {:?}", &raw[..4]);
    }

    #[test]
    fn resolve_cover_walks_nested_parents_and_stops_at_music_root() {
        let outer = TempDir::new("outer");
        let root = outer.path.join("Music");
        let artist_dir = root.join("Artist");
        let album_dir = artist_dir.join("Album");
        let cd_dir = album_dir.join("CD1");
        fs::create_dir_all(&cd_dir).unwrap();
        let cache = TempDir::new("nested_cache");

        // Random image outside music root must NEVER be picked.
        write_tiny_png(&outer.path.join("cover.png"), 255, 0, 0);
        // Random (non-named) image in music root must NEVER be picked.
        write_tiny_png(&root.join("vacation.png"), 200, 200, 0);
        // Named folder.png in artist_dir SHOULD be picked for CD1 song.
        let song_nested = cd_dir.join("track.mp3");
        fs::write(&song_nested, b"no tag").unwrap();
        write_tiny_png(&artist_dir.join("folder.png"), 20, 90, 240);

        let mut dir_cache = DirImageCache::new();
        let found = resolve_and_cache_song_cover(&song_nested, Some(&root), &cache.path, &mut dir_cache);
        assert!(found.has_real_cover);
        let raw = load_cached_thumbnail_rgba(&cache.path, &found.cache_key).unwrap();
        assert!(raw[2] > raw[0], "expected blue folder.png from parent");

        // A song directly inside Music/ with only vacation.png (unnamed) and outer/cover.png must get fallback.
        let loose_song = root.join("loose.mp3");
        fs::write(&loose_song, b"no tag").unwrap();
        let not_found = resolve_and_cache_song_cover(&loose_song, Some(&root), &cache.path, &mut dir_cache);
        assert!(!not_found.has_real_cover);

        // Adding a named cover.png inside Music/ DOES match loose.mp3.
        write_tiny_png(&root.join("cover.png"), 10, 220, 40);
        let mut fresh_cache = DirImageCache::new();
        let found_root = resolve_and_cache_song_cover(&loose_song, Some(&root), &cache.path, &mut fresh_cache);
        assert!(found_root.has_real_cover);
    }

    #[test]
    fn corrupt_image_does_not_panic_and_falls_through() {
        let dir = TempDir::new("corrupt_img");
        let cache = TempDir::new("corrupt_img_cache");
        let song = dir.path.join("broken.mp3");
        fs::write(&song, b"corrupt audio").unwrap();
        fs::write(dir.path.join("broken.png"), b"not a valid png").unwrap();
        write_tiny_png(&dir.path.join("cover.png"), 30, 160, 220);

        let mut dir_cache = DirImageCache::new();
        let resolved = resolve_and_cache_song_cover(&song, Some(&dir.path), &cache.path, &mut dir_cache);
        assert!(resolved.has_real_cover);
    }
}
