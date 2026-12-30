//! Safe offline song + matching `.lrc` renaming for inline edits in Now Playing.
//! Performs strict filename validation, pre-flight collision checks, case-only
//! rename support (for Windows NTFS), rollback if `.lrc` rename fails, and
//! best-effort embedded title tag updates via `lofty`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, Tag, TagType};

const MAX_SONG_NAME_LEN: usize = 200;
const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];
const STANDARD_TAG_TYPES: &[TagType] = &[
    TagType::Id3v2,
    TagType::Id3v1,
    TagType::Ape,
    TagType::VorbisComments,
    TagType::Mp4Ilst,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameOutcome {
    pub new_audio_path: PathBuf,
    pub new_lrc_path: Option<PathBuf>,
    pub new_title: String,
    pub lrc_renamed: bool,
    pub tag_warning: Option<String>,
}

/// Validates a user-entered song name for safe use as both a track title and a
/// cross-platform / Windows 11 filename stem.
pub fn validate_song_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Song name cannot be empty.".to_owned());
    }
    if trimmed.chars().count() > MAX_SONG_NAME_LEN {
        return Err(format!(
            "Song name is too long (maximum {MAX_SONG_NAME_LEN} characters)."
        ));
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Song name cannot be '.' or '..'.".to_owned());
    }
    if trimmed.ends_with('.') || trimmed.ends_with(' ') {
        return Err("Song name cannot end with a dot or space.".to_owned());
    }
    for ch in trimmed.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            return Err(
                "Song name cannot contain < > : \" / \\ | ? * or control characters.".to_owned(),
            );
        }
    }
    let upper = trimmed.to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or(upper.as_str());
    if RESERVED_WINDOWS_NAMES.contains(&base) {
        return Err(format!("'{trimmed}' is a reserved Windows file name."));
    }
    Ok(trimmed.to_owned())
}

pub fn is_same_path_case_insensitive(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

fn build_renamed_path(original: &Path, new_stem: &str, fallback_ext: &str) -> Result<PathBuf, String> {
    let parent = original
        .parent()
        .ok_or_else(|| "File has no parent folder.".to_owned())?;
    let ext = original
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or(fallback_ext);
    if ext.is_empty() {
        Ok(parent.join(new_stem))
    } else {
        Ok(parent.join(format!("{new_stem}.{ext}")))
    }
}

fn unique_temp_sibling(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    parent.join(format!(".beats-rename-{pid}-{nanos}.tmp"))
}

fn clear_readonly_if_needed(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

/// Renames `old_path` to `new_path` safely, including case-only renames on Windows NTFS
/// and clearing read-only attributes only if the first rename attempt is denied.
pub fn rename_file_safely(old_path: &Path, new_path: &Path) -> Result<(), String> {
    if old_path == new_path {
        return Ok(());
    }
    if !old_path.exists() {
        return Err(format!("Source file does not exist: {}", old_path.display()));
    }

    let case_only = is_same_path_case_insensitive(old_path, new_path);
    if case_only {
        let tmp = unique_temp_sibling(old_path);
        if let Err(err) = fs::rename(old_path, &tmp) {
            clear_readonly_if_needed(old_path);
            fs::rename(old_path, &tmp).map_err(|retry| format!("{retry} (original: {err})"))?;
        }
        if let Err(err) = fs::rename(&tmp, new_path) {
            let _ = fs::rename(&tmp, old_path);
            return Err(format!("Could not finalize rename: {err}"));
        }
        return Ok(());
    }

    match fs::rename(old_path, new_path) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            clear_readonly_if_needed(old_path);
            fs::rename(old_path, new_path).map_err(|_| first_err.to_string())
        }
    }
}

/// Best-effort embedded title tag update via `lofty`.
/// Never panics or aborts the rename if a container format does not support tag writes.
pub fn update_audio_title_tag(path: &Path, new_title: &str) -> Result<(), String> {
    let mut tagged_file = Probe::open(path)
        .map_err(|err| format!("Could not open audio file for tagging: {err}"))?
        .read()
        .map_err(|err| format!("Could not read audio tags: {err}"))?;

    if tagged_file.primary_tag_mut().is_none() {
        let tag_type = tagged_file.primary_tag_type();
        tagged_file.insert_tag(Tag::new(tag_type));
    }

    if let Some(tag) = tagged_file.primary_tag_mut() {
        tag.set_title(new_title.to_owned());
    } else if let Some(tag) = tagged_file.first_tag_mut() {
        tag.set_title(new_title.to_owned());
    } else {
        return Err("No writable metadata tag found.".to_owned());
    }

    // Keep secondary standard tags consistent when they already hold a title (e.g., ID3v1 + ID3v2).
    for &tag_type in STANDARD_TAG_TYPES {
        if let Some(tag) = tagged_file.tag_mut(tag_type) {
            let has_title = tag.title().is_some();
            if has_title {
                tag.set_title(new_title.to_owned());
            }
        }
    }

    tagged_file
        .save_to_path(path, WriteOptions::default())
        .map_err(|err| format!("Could not save updated title tag: {err}"))
}

/// Safely renames the audio file and its matching `.lrc` lyrics file (if present)
/// using the validated `new_name`. Rolls back the audio rename if renaming the `.lrc`
/// file fails so the song and lyrics remain paired.
pub fn rename_song_and_lyrics(
    old_audio: &Path,
    matched_lrc: Option<&Path>,
    new_name: &str,
) -> Result<RenameOutcome, String> {
    let clean_name = validate_song_name(new_name)?;
    if !old_audio.exists() {
        return Err("Audio file could not be found on disk.".to_owned());
    }

    let new_audio = build_renamed_path(old_audio, &clean_name, "")?;
    let audio_case_only = is_same_path_case_insensitive(old_audio, &new_audio);
    if !audio_case_only && new_audio.exists() {
        return Err(format!(
            "A song file named '{}' already exists in this folder.",
            new_audio
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| clean_name.clone())
        ));
    }

    let lrc_plan: Option<(PathBuf, PathBuf)> = match matched_lrc.filter(|p| p.exists()) {
        Some(old_lrc) => {
            let new_lrc = build_renamed_path(old_lrc, &clean_name, "lrc")?;
            let lrc_case_only = is_same_path_case_insensitive(old_lrc, &new_lrc);
            if !lrc_case_only && new_lrc.exists() {
                return Err(format!(
                    "A lyrics file named '{}' already exists in the lyrics folder.",
                    new_lrc
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| format!("{clean_name}.lrc"))
                ));
            }
            Some((old_lrc.to_path_buf(), new_lrc))
        }
        None => None,
    };

    let audio_changed = old_audio != new_audio;
    if audio_changed {
        rename_file_safely(old_audio, &new_audio)
            .map_err(|err| format!("Could not rename audio file: {err}"))?;
    }

    let mut lrc_renamed = false;
    let new_lrc_path = match lrc_plan {
        Some((old_lrc, new_lrc)) => {
            if old_lrc != new_lrc {
                if let Err(err) = rename_file_safely(&old_lrc, &new_lrc) {
                    if audio_changed {
                        let _ = rename_file_safely(&new_audio, old_audio);
                    }
                    return Err(format!("Could not rename matching lyrics file: {err}"));
                }
                lrc_renamed = true;
            }
            Some(new_lrc)
        }
        None => None,
    };

    let tag_warning = update_audio_title_tag(&new_audio, &clean_name).err();

    Ok(RenameOutcome {
        new_audio_path: new_audio,
        new_lrc_path,
        new_title: clean_name,
        lrc_renamed,
        tag_warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "beats_rename_test_{label}_{}_{}_{}",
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

    #[test]
    fn validate_song_name_accepts_unicode_and_rejects_invalid_windows_names() {
        assert_eq!(validate_song_name("  Shararat  ").unwrap(), "Shararat");
        assert_eq!(validate_song_name("गहरा हुआ").unwrap(), "गहरा हुआ");
        assert!(validate_song_name("").is_err());
        assert!(validate_song_name("   ").is_err());
        assert!(validate_song_name("bad:name").is_err());
        assert!(validate_song_name("bad/name").is_err());
        assert!(validate_song_name("bad*name").is_err());
        assert!(validate_song_name("trailing.").is_err());
        assert!(validate_song_name("CON").is_err());
        assert!(validate_song_name("nul.mp3").is_err());
        assert!(validate_song_name("..").is_err());
    }

    #[test]
    fn rename_song_and_matching_lrc_together() {
        let dir = TempDir::new("both");
        let music = dir.path.join("music");
        let lyrics = dir.path.join("lyrics");
        fs::create_dir_all(&music).unwrap();
        fs::create_dir_all(&lyrics).unwrap();

        let old_audio = music.join("Shararat - PagalNew.mp3");
        let old_lrc = lyrics.join("Shararat - PagalNew.lrc");
        fs::write(&old_audio, b"dummy audio bytes").unwrap();
        fs::write(&old_lrc, b"[00:01.00] hello").unwrap();

        let outcome = rename_song_and_lyrics(&old_audio, Some(&old_lrc), "Shararat")
            .expect("rename both");
        assert_eq!(outcome.new_title, "Shararat");
        assert_eq!(outcome.new_audio_path, music.join("Shararat.mp3"));
        assert_eq!(outcome.new_lrc_path, Some(lyrics.join("Shararat.lrc")));
        assert!(outcome.lrc_renamed);
        assert!(!old_audio.exists());
        assert!(!old_lrc.exists());
        assert!(outcome.new_audio_path.exists());
        assert!(lyrics.join("Shararat.lrc").exists());
    }

    #[test]
    fn rename_song_without_lrc_succeeds() {
        let dir = TempDir::new("audio_only");
        let old_audio = dir.path.join("Old Song.flac");
        fs::write(&old_audio, b"dummy").unwrap();

        let outcome = rename_song_and_lyrics(&old_audio, None, "New Song").expect("rename");
        assert_eq!(outcome.new_audio_path, dir.path.join("New Song.flac"));
        assert_eq!(outcome.new_lrc_path, None);
        assert!(!outcome.lrc_renamed);
        assert!(!old_audio.exists());
        assert!(outcome.new_audio_path.exists());
    }

    #[test]
    fn rename_collision_leaves_originals_untouched() {
        let dir = TempDir::new("collision");
        let music = dir.path.join("music");
        let lyrics = dir.path.join("lyrics");
        fs::create_dir_all(&music).unwrap();
        fs::create_dir_all(&lyrics).unwrap();

        let old_audio = music.join("SongA.mp3");
        let existing = music.join("SongB.mp3");
        let old_lrc = lyrics.join("SongA.lrc");
        fs::write(&old_audio, b"a").unwrap();
        fs::write(&existing, b"b").unwrap();
        fs::write(&old_lrc, b"[00:01.00] a").unwrap();

        assert!(rename_song_and_lyrics(&old_audio, Some(&old_lrc), "SongB").is_err());
        assert!(old_audio.exists());
        assert!(existing.exists());
        assert!(old_lrc.exists());

        // Also check .lrc collision prevents renaming the audio file.
        let existing_lrc = lyrics.join("SongC.lrc");
        fs::write(&existing_lrc, b"[00:01.00] c").unwrap();
        assert!(rename_song_and_lyrics(&old_audio, Some(&old_lrc), "SongC").is_err());
        assert!(old_audio.exists());
        assert!(!music.join("SongC.mp3").exists());
        assert!(old_lrc.exists());
        assert!(existing_lrc.exists());
    }

    #[test]
    fn case_only_rename_succeeds() {
        let dir = TempDir::new("case_only");
        let old_audio = dir.path.join("shararat.mp3");
        fs::write(&old_audio, b"data").unwrap();

        let outcome = rename_song_and_lyrics(&old_audio, None, "Shararat").expect("case rename");
        assert_eq!(outcome.new_audio_path, dir.path.join("Shararat.mp3"));
        assert!(outcome.new_audio_path.exists());
    }
}
