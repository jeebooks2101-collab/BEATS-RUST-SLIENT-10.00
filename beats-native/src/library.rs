//! In-memory music library scanner powered by `lofty` 0.26.0.
//! Stores scanned songs, albums, and artists in memory only (never written to `state.json`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, TagType};

use crate::covers::{
    fallback_index_for_album, resolve_and_cache_song_cover, CoverExtractStatus, DirImageCache,
};
use crate::text::decode_html_entities;

const MUSIC_EXTENSIONS: &[&str] = &["mp3", "flac", "m4a", "wav", "ogg", "opus"];
pub const MAX_UNREADABLE_PATHS_SHOWN: usize = 10;

/// Tag lookup priority order requested for Beats v4.1:
/// ID3v2 -> ID3v1 -> APE -> Vorbis Comments -> MP4 ilst (then any remaining tag, e.g. RIFF INFO).
const TAG_PRIORITY: &[TagType] = &[
    TagType::Id3v2,
    TagType::Id3v1,
    TagType::Ape,
    TagType::VorbisComments,
    TagType::Mp4Ilst,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongRecord {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: u64,
    pub has_real_cover: bool,
    pub cover_cache_key: String,
    pub fallback_index: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumGroup {
    pub title: String,
    pub artist: String,
    pub song_indices: Vec<usize>,
    pub has_real_cover: bool,
    pub cover_cache_key: String,
    pub fallback_index: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistGroup {
    pub name: String,
    pub song_indices: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGroup {
    pub name: String,
    pub rel_path: String,
    pub song_indices: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub song_indices: Vec<usize>,
    pub album_indices: Vec<usize>,
    pub artist_indices: Vec<usize>,
    pub folder_indices: Vec<usize>,
    pub recent_song_indices: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagReadOutcome {
    Ok,
    NoTag,
    EmptyTitle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagReadResult {
    pub song: SongRecord,
    pub outcome: TagReadOutcome,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Library {
    pub exists: bool,
    pub songs: Vec<SongRecord>,
    pub albums: Vec<AlbumGroup>,
    pub artists: Vec<ArtistGroup>,
    pub folders: Vec<FolderGroup>,
    /// Total supported audio files discovered during this scan.
    pub scanned_files: usize,
    /// Files that failed to open or parse (open/read error).
    pub unreadable_count: usize,
    /// Readable files that had zero embedded metadata tags.
    pub no_tag_count: usize,
    /// Readable files that had at least one tag, but no non-empty title field.
    pub empty_title_count: usize,
    /// First `MAX_UNREADABLE_PATHS_SHOWN` paths for files that failed to open/parse.
    pub unreadable_paths: Vec<String>,
    /// Songs using an extracted/cached embedded front cover.
    pub real_cover_count: usize,
    /// Songs falling back to one of the 7 embedded abstract covers.
    pub fallback_cover_count: usize,
    /// Embedded cover extraction/decode errors encountered during scan.
    pub cover_error_count: usize,
}

impl Library {
    /// Scans `root` recursively for supported audio files in deterministic sorted order,
    /// reads tags with `lofty` using explicit priority ordering, records diagnostic counts,
    /// skips unreadable files without crashing, sorts songs by title, and groups albums/artists.
    #[cfg(test)]
    pub fn scan(root: &Path) -> Self {
        Self::scan_with_covers(root, None)
    }

    pub fn scan_with_covers(root: &Path, cover_cache_dir: Option<&Path>) -> Self {
        if !root.exists() || !root.is_dir() {
            return Self::default();
        }

        let mut songs = Vec::new();
        let mut scanned_files = 0usize;
        let mut unreadable_count = 0usize;
        let mut no_tag_count = 0usize;
        let mut empty_title_count = 0usize;
        let mut unreadable_paths = Vec::new();
        let mut discovered_dirs: Vec<PathBuf> = Vec::new();
        let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];

        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };

            let mut dir_entries: Vec<(PathBuf, bool, bool)> = Vec::new();
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                dir_entries.push((entry.path(), file_type.is_dir(), file_type.is_file()));
            }
            // Deterministic traversal order so counts & sample paths never vary between runs.
            dir_entries.sort_by(|a, b| a.0.cmp(&b.0));

            for (path, is_dir, is_file) in dir_entries {
                if is_dir {
                    discovered_dirs.push(path.clone());
                    stack.push(path);
                } else if is_file && is_audio_file(&path) {
                    scanned_files += 1;
                    match read_song_tags_detailed(&path) {
                        Some(res) => {
                            match res.outcome {
                                TagReadOutcome::Ok => {}
                                TagReadOutcome::NoTag => no_tag_count += 1,
                                TagReadOutcome::EmptyTitle => empty_title_count += 1,
                            }
                            songs.push(res.song);
                        }
                        None => {
                            unreadable_count += 1;
                            if unreadable_paths.len() < MAX_UNREADABLE_PATHS_SHOWN {
                                unreadable_paths.push(path.to_string_lossy().into_owned());
                            }
                        }
                    }
                }
            }
        }

        let mut lib = Self::from_songs(true, songs, unreadable_count, unreadable_paths);
        lib.folders = build_folders(root, &discovered_dirs, &lib.songs);
        lib.scanned_files = scanned_files;
        lib.no_tag_count = no_tag_count;
        lib.empty_title_count = empty_title_count;

        // Resolve album art per song (using a single DirImageCache per scan so each folder is listed once).
        if let Some(cache_dir) = cover_cache_dir {
            let mut dir_cache = DirImageCache::new();
            let mut real_count = 0usize;
            let mut fallback_count = 0usize;
            let mut error_count = 0usize;

            for song in &mut lib.songs {
                let resolved = resolve_and_cache_song_cover(
                    &song.path,
                    Some(root),
                    cache_dir,
                    &mut dir_cache,
                );
                song.has_real_cover = resolved.has_real_cover;
                song.cover_cache_key = resolved.cache_key;
                if resolved.has_real_cover {
                    real_count += 1;
                } else {
                    fallback_count += 1;
                    if resolved.status == CoverExtractStatus::Error {
                        error_count += 1;
                    }
                }
            }

            // An AlbumGroup uses the first song in the group that has real art.
            for album in &mut lib.albums {
                let fb_idx = fallback_index_for_album(&album.title, &album.artist);
                album.fallback_index = fb_idx;
                if let Some(first_real) = album
                    .song_indices
                    .iter()
                    .map(|&i| &lib.songs[i])
                    .find(|s| s.has_real_cover)
                {
                    album.has_real_cover = true;
                    album.cover_cache_key = first_real.cover_cache_key.clone();
                } else {
                    album.has_real_cover = false;
                    album.cover_cache_key = String::new();
                }
            }

            lib.real_cover_count = real_count;
            lib.fallback_cover_count = fallback_count;
            lib.cover_error_count = error_count;
        } else {
            lib.fallback_cover_count = lib.songs.len();
        }

        lib
    }

    pub fn from_songs(
        exists: bool,
        mut songs: Vec<SongRecord>,
        unreadable_count: usize,
        unreadable_paths: Vec<String>,
    ) -> Self {
        songs.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.artist.to_lowercase().cmp(&b.artist.to_lowercase()))
                .then_with(|| a.path.cmp(&b.path))
        });

        let albums = group_albums(&songs);
        let artists = group_artists(&songs);
        let scanned_files = songs.len() + unreadable_count;

        Self {
            exists,
            songs,
            albums,
            artists,
            folders: Vec::new(),
            scanned_files,
            unreadable_count,
            no_tag_count: 0,
            empty_title_count: 0,
            unreadable_paths,
            real_cover_count: 0,
            fallback_cover_count: 0,
            cover_error_count: 0,
        }
    }

    /// Case-insensitive substring filter over title, artist, and album.
    /// Returns song indices into `self.songs`.
    pub fn search_indices(&self, query: &str) -> Vec<usize> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }

        self.songs
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.title.to_lowercase().contains(&needle)
                    || s.artist.to_lowercase().contains(&needle)
                    || s.album.to_lowercase().contains(&needle)
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Case-insensitive substring filter over album title and album artist.
    /// Returns indices into `self.albums`.
    pub fn search_album_indices(&self, query: &str) -> Vec<usize> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }

        self.albums
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                a.title.to_lowercase().contains(&needle)
                    || a.artist.to_lowercase().contains(&needle)
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Case-insensitive substring filter over artist name.
    /// Returns indices into `self.artists`.
    pub fn search_artist_indices(&self, query: &str) -> Vec<usize> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }

        self.artists
            .iter()
            .enumerate()
            .filter(|(_, a)| a.name.to_lowercase().contains(&needle))
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Case-insensitive substring filter over folder name (last path segment only).
    /// Excludes folders with no songs. Returns indices into `self.folders`.
    pub fn search_folder_indices(&self, query: &str) -> Vec<usize> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }

        self.folders
            .iter()
            .enumerate()
            .filter(|(_, f)| !f.song_indices.is_empty() && f.name.to_lowercase().contains(&needle))
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Case-insensitive substring filter over title, artist, and album, restricted to the
    /// provided recently played song indices (preserving their recency order).
    pub fn search_recent_indices(&self, query: &str, recent_song_indices: &[usize]) -> Vec<usize> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }

        recent_song_indices
            .iter()
            .copied()
            .filter(|&idx| {
                self.songs.get(idx).is_some_and(|s| {
                    s.title.to_lowercase().contains(&needle)
                        || s.artist.to_lowercase().contains(&needle)
                        || s.album.to_lowercase().contains(&needle)
                })
            })
            .collect()
    }

    /// Computes all five Search tab result lists in one call without touching disk.
    pub fn search_all(&self, query: &str, recent_song_indices: &[usize]) -> SearchResults {
        SearchResults {
            song_indices: self.search_indices(query),
            album_indices: self.search_album_indices(query),
            artist_indices: self.search_artist_indices(query),
            folder_indices: self.search_folder_indices(query),
            recent_song_indices: self.search_recent_indices(query, recent_song_indices),
        }
    }
}

/// Pure helper selecting the first non-empty trimmed value across `TAG_PRIORITY`
/// (`Id3v2 -> Id3v1 -> Ape -> VorbisComments -> Mp4Ilst -> other tags`).
pub fn pick_field_by_priority(
    candidates: &[(TagType, Option<String>)],
) -> Option<String> {
    for &wanted in TAG_PRIORITY {
        for (tag_type, value) in candidates {
            if *tag_type == wanted {
                if let Some(raw) = value {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        return Some(decode_html_entities(trimmed));
                    }
                }
            }
        }
    }

    // Fallback to any remaining tag type (e.g. RIFF INFO on WAV files).
    for (_, value) in candidates {
        if let Some(raw) = value {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(decode_html_entities(trimmed));
            }
        }
    }

    None
}

/// Reads title, artist, album, and duration from an audio file via `lofty`,
/// preserving Hindi/Unicode text and decoding HTML entities.
/// Returns `None` if the file cannot be opened/parsed (never panics).
pub fn read_song_tags_detailed(path: &Path) -> Option<TagReadResult> {
    let tagged_file = Probe::open(path).ok()?.read().ok()?;
    let duration_secs = tagged_file.properties().duration().as_secs();
    let tags = tagged_file.tags();

    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Title")
        .to_owned();

    let title_candidates: Vec<(TagType, Option<String>)> = tags
        .iter()
        .map(|t| (t.tag_type(), t.title().map(|s| s.into_owned())))
        .collect();
    let artist_candidates: Vec<(TagType, Option<String>)> = tags
        .iter()
        .map(|t| (t.tag_type(), t.artist().map(|s| s.into_owned())))
        .collect();
    let album_candidates: Vec<(TagType, Option<String>)> = tags
        .iter()
        .map(|t| (t.tag_type(), t.album().map(|s| s.into_owned())))
        .collect();

    let parsed_title = pick_field_by_priority(&title_candidates);
    let outcome = if tags.is_empty() {
        TagReadOutcome::NoTag
    } else if parsed_title.is_none() {
        TagReadOutcome::EmptyTitle
    } else {
        TagReadOutcome::Ok
    };

    let title = parsed_title.unwrap_or(fallback_title);
    let artist = pick_field_by_priority(&artist_candidates)
        .unwrap_or_else(|| "Unknown Artist".to_owned());
    let album = pick_field_by_priority(&album_candidates)
        .unwrap_or_else(|| "Unknown Album".to_owned());

    let fallback_index = fallback_index_for_album(&album, &artist);

    Some(TagReadResult {
        song: SongRecord {
            path: path.to_path_buf(),
            title,
            artist,
            album,
            duration_secs,
            has_real_cover: false,
            cover_cache_key: String::new(),
            fallback_index,
        },
        outcome,
    })
}

#[cfg(test)]
pub fn read_song_tags(path: &Path) -> Option<SongRecord> {
    read_song_tags_detailed(path).map(|r| r.song)
}

fn group_albums(songs: &[SongRecord]) -> Vec<AlbumGroup> {
    let mut map: BTreeMap<String, (String, Vec<usize>)> = BTreeMap::new();
    for (idx, song) in songs.iter().enumerate() {
        let key = song.album.to_lowercase();
        map.entry(key)
            .or_insert_with(|| (song.album.clone(), Vec::new()))
            .1
            .push(idx);
    }

    map.into_values()
        .map(|(title, song_indices)| {
            let first_artist = songs[song_indices[0]].artist.clone();
            let same_artist = song_indices
                .iter()
                .all(|&i| songs[i].artist.eq_ignore_ascii_case(&first_artist));
            let artist = if same_artist {
                first_artist
            } else {
                "Various Artists".to_owned()
            };
            let fallback_index = fallback_index_for_album(&title, &artist);
            AlbumGroup {
                title,
                artist,
                song_indices,
                has_real_cover: false,
                cover_cache_key: String::new(),
                fallback_index,
            }
        })
        .collect()
}

/// Computes a uniform grid column count from available viewport width.
pub fn compute_grid_columns(available_width_px: f32) -> usize {
    if available_width_px >= 1240.0 {
        5
    } else if available_width_px >= 960.0 {
        4
    } else if available_width_px >= 700.0 {
        3
    } else {
        2
    }
}

fn group_artists(songs: &[SongRecord]) -> Vec<ArtistGroup> {
    let mut map: BTreeMap<String, (String, Vec<usize>)> = BTreeMap::new();
    for (idx, song) in songs.iter().enumerate() {
        let key = song.artist.to_lowercase();
        map.entry(key)
            .or_insert_with(|| (song.artist.clone(), Vec::new()))
            .1
            .push(idx);
    }

    map.into_values()
        .map(|(name, song_indices)| ArtistGroup { name, song_indices })
        .collect()
}

/// Builds the in-memory recursive folder index from directories already visited during scan.
/// Songs are already sorted by title, so each folder's `song_indices` inherits title order.
/// Folders with zero readable songs (including nested subfolders) are omitted.
fn build_folders(root: &Path, discovered_dirs: &[PathBuf], songs: &[SongRecord]) -> Vec<FolderGroup> {
    let discovered_set: BTreeSet<&Path> = discovered_dirs.iter().map(PathBuf::as_path).collect();
    let mut by_dir: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();

    for (idx, song) in songs.iter().enumerate() {
        let mut cur = song.path.parent();
        while let Some(dir) = cur {
            if dir == root || !dir.starts_with(root) {
                break;
            }
            if discovered_set.contains(dir) {
                by_dir.entry(dir.to_path_buf()).or_default().push(idx);
            }
            cur = dir.parent();
        }
    }

    let mut folders: Vec<FolderGroup> = by_dir
        .into_iter()
        .filter_map(|(dir, song_indices)| {
            if song_indices.is_empty() {
                return None;
            }
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())?;
            let rel_path = dir
                .strip_prefix(root)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())?;
            Some(FolderGroup {
                name,
                rel_path,
                song_indices,
            })
        })
        .collect();

    folders.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.rel_path.to_lowercase().cmp(&b.rel_path.to_lowercase()))
    });
    folders
}

fn is_audio_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    MUSIC_EXTENSIONS
        .iter()
        .any(|supported| ext.eq_ignore_ascii_case(supported))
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
                "beats_lib_test_{}_{}_{}_{}",
                label,
                std::process::id(),
                nanos,
                seq
            ));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn info_subchunk(id: &[u8; 4], text: &str) -> Vec<u8> {
        let mut payload = text.as_bytes().to_vec();
        payload.push(0); // null-terminated C string
        let len = payload.len() as u32;
        if payload.len() % 2 == 1 {
            payload.push(0); // RIFF word alignment
        }
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(id);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&payload);
        out
    }

    fn build_wav(info_tags: Option<(&str, &str, &str)>) -> Vec<u8> {
        let sample_rate: u32 = 8000;
        let data_len: u32 = 8000; // 1 second of 8-bit mono silence
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");

        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes()); // PCM
        body.extend_from_slice(&1u16.to_le_bytes()); // mono
        body.extend_from_slice(&sample_rate.to_le_bytes());
        body.extend_from_slice(&sample_rate.to_le_bytes());
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&8u16.to_le_bytes());

        body.extend_from_slice(b"data");
        body.extend_from_slice(&data_len.to_le_bytes());
        body.resize(body.len() + data_len as usize, 128);

        if let Some((title, artist, album)) = info_tags {
            let mut list_body = b"INFO".to_vec();
            list_body.extend_from_slice(&info_subchunk(b"INAM", title));
            list_body.extend_from_slice(&info_subchunk(b"IART", artist));
            list_body.extend_from_slice(&info_subchunk(b"IPRD", album));
            body.extend_from_slice(b"LIST");
            body.extend_from_slice(&(list_body.len() as u32).to_le_bytes());
            body.extend_from_slice(&list_body);
        }

        let mut riff = Vec::with_capacity(8 + body.len());
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    #[test]
    fn tag_priority_picks_id3v2_over_lower_tags_and_decodes_unicode_and_entities() {
        let candidates = vec![
            (TagType::Id3v1, Some("Old ID3v1 Title".to_owned())),
            (TagType::Ape, Some("APE Title".to_owned())),
            (TagType::Id3v2, Some("Tum Ho &amp; More — तुम हो".to_owned())),
            (TagType::VorbisComments, Some("Vorbis Title".to_owned())),
        ];
        assert_eq!(
            pick_field_by_priority(&candidates).as_deref(),
            Some("Tum Ho & More — तुम हो")
        );

        let fallback = vec![
            (TagType::Id3v2, Some("   ".to_owned())),
            (TagType::Id3v1, Some("Valid ID3v1".to_owned())),
            (TagType::Ape, Some("APE Title".to_owned())),
        ];
        assert_eq!(
            pick_field_by_priority(&fallback).as_deref(),
            Some("Valid ID3v1")
        );

        let vorbis_vs_mp4 = vec![
            (TagType::Mp4Ilst, Some("MP4 Title".to_owned())),
            (TagType::VorbisComments, Some("Vorbis Wins".to_owned())),
        ];
        assert_eq!(
            pick_field_by_priority(&vorbis_vs_mp4).as_deref(),
            Some("Vorbis Wins")
        );

        let riff_only = vec![(TagType::RiffInfo, Some("WAV Info Title".to_owned()))];
        assert_eq!(
            pick_field_by_priority(&riff_only).as_deref(),
            Some("WAV Info Title")
        );
    }

    #[test]
    fn tag_reader_reads_tagged_wav_and_defaults_untagged_wav() {
        let dir = TempDir::new("tags");
        let tagged = dir.path.join("tagged.wav");
        let untagged = dir.path.join("my_plain_track.wav");

        fs::write(&tagged, build_wav(Some(("Tum Ho", "Mohit Chauhan", "Rockstar")))).unwrap();
        fs::write(&untagged, build_wav(None)).unwrap();

        let rec = read_song_tags(&tagged).expect("tagged wav should parse");
        assert_eq!(rec.title, "Tum Ho");
        assert_eq!(rec.artist, "Mohit Chauhan");
        assert_eq!(rec.album, "Rockstar");
        assert_eq!(rec.duration_secs, 1);

        let plain = read_song_tags_detailed(&untagged).expect("untagged wav should parse");
        assert_eq!(plain.song.title, "my_plain_track");
        assert_eq!(plain.song.artist, "Unknown Artist");
        assert_eq!(plain.song.album, "Unknown Album");
        assert_eq!(plain.outcome, TagReadOutcome::NoTag);
    }

    #[test]
    fn unreadable_file_is_skipped_and_counted_without_crashing() {
        let dir = TempDir::new("unreadable");
        let valid = dir.path.join("ok.wav");
        let untagged = dir.path.join("plain.wav");
        let broken = dir.path.join("corrupt.mp3");

        fs::write(&valid, build_wav(Some(("Good Song", "Artist A", "Album 1")))).unwrap();
        fs::write(&untagged, build_wav(None)).unwrap();
        fs::write(&broken, b"this is definitely not a valid audio file").unwrap();

        let lib = Library::scan(&dir.path);
        assert!(lib.exists);
        assert_eq!(lib.scanned_files, 3);
        assert_eq!(lib.songs.len(), 2);
        assert_eq!(lib.unreadable_count, 1);
        assert_eq!(lib.no_tag_count, 1);
        assert_eq!(lib.empty_title_count, 0);
        assert_eq!(lib.unreadable_paths.len(), 1);
        assert!(lib.unreadable_paths[0].ends_with("corrupt.mp3"));
    }

    #[test]
    fn search_matches_title_artist_and_album_case_insensitive() {
        let songs = vec![
            SongRecord {
                path: PathBuf::from("a.mp3"),
                title: "Kun Faaya Kun".to_owned(),
                artist: "A.R. Rahman".to_owned(),
                album: "Rockstar".to_owned(),
                duration_secs: 470,
                has_real_cover: false,
                cover_cache_key: "a".to_owned(),
                fallback_index: 0,
            },
            SongRecord {
                path: PathBuf::from("b.mp3"),
                title: "Blue Sky".to_owned(),
                artist: "Indie Band".to_owned(),
                album: "Morning Light".to_owned(),
                duration_secs: 200,
                has_real_cover: false,
                cover_cache_key: "b".to_owned(),
                fallback_index: 1,
            },
        ];
        let lib = Library::from_songs(true, songs, 0, Vec::new());

        assert_eq!(lib.search_indices("faaya"), vec![1]);
        assert_eq!(lib.search_indices("INDIE"), vec![0]);
        assert_eq!(lib.search_indices("rockstar"), vec![1]);
        assert!(lib.search_indices("nonexistent").is_empty());
    }

    #[test]
    fn scan_count_is_stable_and_handles_700_plus_rows() {
        let songs: Vec<SongRecord> = (0..750)
            .map(|i| SongRecord {
                path: PathBuf::from(format!("track_{i:04}.mp3")),
                title: format!("Song {i:04}"),
                artist: format!("Artist {}", i % 25),
                album: format!("Album {}", i % 50),
                duration_secs: 180,
                has_real_cover: false,
                cover_cache_key: format!("{i}"),
                fallback_index: (i % 7) as u8,
            })
            .collect();

        let lib_a = Library::from_songs(true, songs.clone(), 0, Vec::new());
        let lib_b = Library::from_songs(true, songs, 0, Vec::new());

        assert_eq!(lib_a.songs.len(), 750);
        assert_eq!(lib_a.albums.len(), 50);
        assert_eq!(lib_a.artists.len(), 25);
        assert_eq!(lib_a, lib_b);
    }

    #[test]
    fn grid_column_count_scales_with_width() {
        assert_eq!(compute_grid_columns(500.0), 2);
        assert_eq!(compute_grid_columns(760.0), 3);
        assert_eq!(compute_grid_columns(1024.0), 4);
        assert_eq!(compute_grid_columns(1400.0), 5);
    }

    #[test]
    fn two_unknown_album_songs_get_distinct_cover_keys() {
        let dir = TempDir::new("unknown_album_covers");
        let cache = TempDir::new("unknown_album_cache");
        let dir_a = dir.path.join("FolderA");
        let dir_b = dir.path.join("FolderB");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        fs::write(dir_a.join("first.wav"), build_wav(None)).unwrap();
        fs::write(dir_b.join("second.wav"), build_wav(None)).unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
            .save(dir_a.join("cover.png"))
            .unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 255, 255]))
            .save(dir_b.join("cover.png"))
            .unwrap();

        let lib = Library::scan_with_covers(&dir.path, Some(&cache.path));
        assert_eq!(lib.songs.len(), 2);
        assert_eq!(lib.songs[0].album, "Unknown Album");
        assert_eq!(lib.songs[1].album, "Unknown Album");
        assert!(lib.songs[0].has_real_cover);
        assert!(lib.songs[1].has_real_cover);
        assert_ne!(
            lib.songs[0].cover_cache_key, lib.songs[1].cover_cache_key,
            "two Unknown Album songs with different covers must not share a cache key"
        );
    }

    #[test]
    fn folder_index_finds_three_levels_deep_counts_recursively_and_skips_empty() {
        let dir = TempDir::new("folder_index");
        let l1 = dir.path.join("Soundtracks");
        let l2 = l1.join("Hindi");
        let l3 = l2.join("Dhurandhar");
        let empty = dir.path.join("EmptyFolder");
        fs::create_dir_all(&l3).unwrap();
        fs::create_dir_all(&empty).unwrap();

        fs::write(l1.join("top.wav"), build_wav(Some(("Zebra", "A1", "Alb1")))).unwrap();
        fs::write(l3.join("deep1.wav"), build_wav(Some(("Beta", "A2", "Alb2")))).unwrap();
        fs::write(l3.join("deep2.wav"), build_wav(Some(("Alpha", "A2", "Alb2")))).unwrap();

        let lib = Library::scan(&dir.path);

        assert!(
            lib.folders.iter().all(|f| f.name != "EmptyFolder"),
            "empty folders must not be listed"
        );

        let f_l1 = lib.folders.iter().find(|f| f.name == "Soundtracks").expect("level 1 folder");
        let f_l2 = lib.folders.iter().find(|f| f.name == "Hindi").expect("level 2 folder");
        let f_l3 = lib.folders.iter().find(|f| f.name == "Dhurandhar").expect("level 3 folder");

        assert_eq!(f_l1.song_indices.len(), 3);
        assert_eq!(f_l2.song_indices.len(), 2);
        assert_eq!(f_l3.song_indices.len(), 2);
        assert_eq!(f_l3.rel_path, Path::new("Soundtracks").join("Hindi").join("Dhurandhar").to_string_lossy());
        // Songs inside folder detail must be sorted by title.
        assert_eq!(lib.songs[f_l3.song_indices[0]].title, "Alpha");
        assert_eq!(lib.songs[f_l3.song_indices[1]].title, "Beta");
    }

    #[test]
    fn folder_search_matches_folder_name_case_insensitive_only() {
        let dir = TempDir::new("folder_search");
        let nested = dir.path.join("OuterParent").join("DhuraMix");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("song.wav"), build_wav(Some(("Track", "Artist", "Album")))).unwrap();

        let lib = Library::scan(&dir.path);
        let matches = lib.search_folder_indices("dhura");
        assert_eq!(matches.len(), 1);
        assert_eq!(lib.folders[matches[0]].name, "DhuraMix");

        // Searching parent name matches OuterParent, not the child DhuraMix.
        let parent_matches = lib.search_folder_indices("outerparent");
        assert_eq!(parent_matches.len(), 1);
        assert_eq!(lib.folders[parent_matches[0]].name, "OuterParent");
    }

    #[test]
    fn search_tab_counts_match_results_per_tab() {
        let dir = TempDir::new("search_tabs");
        let matching_dir = dir.path.join("Dhura Collection");
        let other_dir = dir.path.join("Chill");
        fs::create_dir_all(&matching_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();

        fs::write(
            matching_dir.join("a.wav"),
            build_wav(Some(("Dhura Title", "Shashwat", "Other Album"))),
        )
        .unwrap();
        fs::write(
            other_dir.join("b.wav"),
            build_wav(Some(("Plain", "Dhura Artist", "Dhurandhar OST"))),
        )
        .unwrap();
        fs::write(
            other_dir.join("c.wav"),
            build_wav(Some(("Quiet Night", "Nobody", "Sleep"))),
        )
        .unwrap();

        let lib = Library::scan(&dir.path);
        let recent_indices = vec![
            lib.songs.iter().position(|s| s.title == "Dhura Title").unwrap(),
            lib.songs.iter().position(|s| s.title == "Quiet Night").unwrap(),
        ];

        let res = lib.search_all("dhura", &recent_indices);
        assert_eq!(res.song_indices.len(), 2);
        assert_eq!(res.album_indices.len(), 1);
        assert_eq!(res.artist_indices.len(), 1);
        assert_eq!(res.folder_indices.len(), 1);
        assert_eq!(res.recent_song_indices.len(), 1);

        let empty = lib.search_all("zzzz_no_match", &recent_indices);
        assert_eq!(empty.song_indices.len(), 0);
        assert_eq!(empty.album_indices.len(), 0);
        assert_eq!(empty.artist_indices.len(), 0);
        assert_eq!(empty.folder_indices.len(), 0);
        assert_eq!(empty.recent_song_indices.len(), 0);
    }
}
