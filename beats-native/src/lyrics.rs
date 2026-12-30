//! Synced lyrics (`.lrc`) parsing, strict `<=` matching, validation,
//! atomic saving with `.bak` / `.bak.<timestamp>` backups, and safe `.lrc` import.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const VALID_METADATA_KEYS: &[&str] = &["id", "ar", "ti", "al", "by", "length", "offset"];

#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    pub time_secs: f64,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedLyrics {
    pub lines: Vec<LyricLine>,
    /// Offset in milliseconds from `[offset:+/-ms]`.
    pub offset_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricIssue {
    pub line_number: usize,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValidationReport {
    pub warnings: Vec<LyricIssue>,
    pub errors: Vec<LyricIssue>,
}

impl ValidationReport {
    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricMatch {
    pub song_index: usize,
    pub song_title: String,
    pub song_artist: String,
    pub lrc_path: PathBuf,
    pub lrc_file_name: String,
}

/// Formats seconds as `[mm:ss.xx]` for the lyrics editor's "Insert [mm:ss.xx]" button.
pub fn format_lrc_timestamp(secs: f64) -> String {
    let clamped = if secs.is_finite() && secs > 0.0 {
        secs
    } else {
        0.0
    };
    let total_hundredths = (clamped * 100.0).floor() as u64;
    let minutes = total_hundredths / 6000;
    let seconds = (total_hundredths % 6000) / 100;
    let hundredths = total_hundredths % 100;
    format!("[{minutes:02}:{seconds:02}.{hundredths:02}]")
}

/// Parses `.lrc` content supporting `[mm:ss.xx]`, `[mm:ss.xxx]`, `[mm:ss]`,
/// multiple timestamps per line, and `[offset:+/-ms]`.
/// Recognized metadata tags (`[id:]`, `[ar:]`, `[ti:]`, `[al:]`, `[by:]`, `[length:]`, `[offset:]`)
/// are accepted and excluded from lyric lines.
pub fn parse_lrc(raw: &str) -> ParsedLyrics {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines = Vec::new();
    let mut offset_ms = 0i64;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some((key, value)) = parse_metadata_tag(trimmed) {
            if key.eq_ignore_ascii_case("offset") {
                if let Ok(parsed) = value.trim().parse::<i64>() {
                    offset_ms = parsed;
                }
            }
            continue;
        }

        let (timestamps, remainder) = extract_leading_timestamps(trimmed);
        if timestamps.is_empty() {
            continue;
        }

        let text = remainder.trim().to_owned();
        for time_secs in timestamps {
            lines.push(LyricLine {
                time_secs,
                text: text.clone(),
            });
        }
    }

    lines.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
    ParsedLyrics { lines, offset_ms }
}

/// Strict `<=` sync rule: returns the index of the LAST lyric line whose effective time
/// (`line.time_secs + offset_ms / 1000.0`) is `<= position_secs`.
/// Never highlights a line before its timestamp.
pub fn active_line_index(lines: &[LyricLine], position_secs: f64, offset_ms: i64) -> Option<usize> {
    if lines.is_empty() || !position_secs.is_finite() {
        return None;
    }
    let offset_secs = (offset_ms as f64) / 1000.0;
    let eps = 1e-6;
    let mut active = None;
    for (idx, line) in lines.iter().enumerate() {
        if line.time_secs + offset_secs <= position_secs + eps {
            active = Some(idx);
        } else {
            break;
        }
    }
    active
}

/// Validates `.lrc` text for the lyrics editor and import flow.
/// - Errors (block save/import): empty text, or zero valid timestamp lines.
/// - Warnings (never block saving): non-empty lines that are neither timestamps nor known metadata tags.
pub fn validate_lrc_text(raw: &str) -> ValidationReport {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut report = ValidationReport::default();

    if content.trim().is_empty() {
        report.errors.push(LyricIssue {
            line_number: 1,
            message: "Lyrics text is empty.".to_owned(),
        });
        return report;
    }

    let mut timestamp_line_count = 0usize;
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some((key, value)) = parse_metadata_tag(trimmed) {
            if key.eq_ignore_ascii_case("offset") && value.trim().parse::<i64>().is_err() {
                report.warnings.push(LyricIssue {
                    line_number: line_no,
                    message: format!("Invalid [offset:{value}] value; ignored."),
                });
            }
            continue;
        }

        let (timestamps, _) = extract_leading_timestamps(trimmed);
        if timestamps.is_empty() {
            report.warnings.push(LyricIssue {
                line_number: line_no,
                message: "Line has no valid [mm:ss.xx] timestamp; kept as-is.".to_owned(),
            });
        } else {
            timestamp_line_count += 1;
        }
    }

    if timestamp_line_count == 0 {
        report.errors.push(LyricIssue {
            line_number: 1,
            message: "No valid timestamp line found (expected [mm:ss.xx] lyric text).".to_owned(),
        });
    }

    report
}

/// Indexes all `.lrc` files directly inside `lyrics_folder` (flat, case-insensitive stem key).
pub fn index_lyrics_folder(lyrics_folder: &Path) -> HashMap<String, PathBuf> {
    let mut index = HashMap::new();
    if !lyrics_folder.exists() || !lyrics_folder.is_dir() {
        return index;
    }
    let Ok(entries) = fs::read_dir(lyrics_folder) else {
        return index;
    };

    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lrc"))
        })
        .collect();
    files.sort();

    for path in files {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            let key = normalize_stem(stem);
            if !key.is_empty() {
                index.entry(key).or_insert(path);
            }
        }
    }
    index
}

/// Matches a single audio file path against the flat `.lrc` index by trimmed lowercase stem.
pub fn find_matching_lrc(song_path: &Path, lrc_index: &HashMap<String, PathBuf>) -> Option<PathBuf> {
    let stem = song_path.file_stem()?.to_str()?;
    let key = normalize_stem(stem);
    lrc_index.get(&key).cloned()
}

/// Target `.lrc` path inside `lyrics_folder` matching `song_path`'s stem.
pub fn target_lrc_path(lyrics_folder: &Path, song_path: &Path) -> PathBuf {
    let stem = song_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Song");
    lyrics_folder.join(format!("{stem}.lrc"))
}

/// Returns `Song.lrc.bak` if it doesn't exist yet, otherwise `Song.lrc.bak.<unix_timestamp>`
/// (adding a small counter suffix if called multiple times within the same second).
pub fn backup_path_for_lrc(target: &Path, timestamp_secs: u64) -> PathBuf {
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "song.lrc".to_owned());
    let first = target.with_file_name(format!("{file_name}.bak"));
    if !first.exists() {
        return first;
    }

    let stamped = target.with_file_name(format!("{file_name}.bak.{timestamp_secs}"));
    if !stamped.exists() {
        return stamped;
    }

    for n in 1..1000u32 {
        let candidate = target.with_file_name(format!("{file_name}.bak.{timestamp_secs}.{n}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    stamped
}

/// Saves UTF-8 `.lrc` content atomically:
/// 1. If `target` already exists, copies it to `Song.lrc.bak` (or `Song.lrc.bak.<timestamp>`).
/// 2. Writes new bytes to a temporary file and calls `sync_all()`.
/// 3. Renames the temporary file over `target`.
pub fn save_lrc_with_backup(target: &Path, content: &str) -> io::Result<Option<PathBuf>> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "Target .lrc path has no parent directory.")
    })?;
    if !parent.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Lyrics folder does not exist.",
        ));
    }

    let mut created_backup = None;
    if target.exists() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let bak = backup_path_for_lrc(target, now);
        fs::copy(target, &bak)?;
        created_backup = Some(bak);
    }

    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "song.lrc".to_owned());
    let tmp = parent.join(format!("{file_name}.tmp"));

    let write_res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    if let Err(first_err) = fs::rename(&tmp, target) {
        // On Windows, replacing an existing or read-only file can fail even after backup succeeded.
        if target.exists() && created_backup.is_some() {
            if let Ok(meta) = fs::metadata(target) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(target, perms);
                }
            }
            if fs::rename(&tmp, target).is_ok() {
                return Ok(created_backup);
            }
            if fs::remove_file(target).is_ok() && fs::rename(&tmp, target).is_ok() {
                return Ok(created_backup);
            }
            if let Some(ref bak) = created_backup {
                if !target.exists() {
                    let _ = fs::copy(bak, target);
                }
            }
        }
        let _ = fs::remove_file(&tmp);
        return Err(first_err);
    }
    Ok(created_backup)
}

/// Reads and validates an external `.lrc` file (UTF-8, at least one timestamp line)
/// and copies its content into `target` using the same backup + atomic save rules.
/// Never modifies, moves, or deletes `source`.
pub fn import_lrc_file(source: &Path, target: &Path) -> Result<(String, ValidationReport, Option<PathBuf>), String> {
    let text = fs::read_to_string(source)
        .map_err(|err| format!("Could not read .lrc file as UTF-8 text: {err}"))?;
    let report = validate_lrc_text(&text);
    if report.has_errors() {
        let first = report
            .errors
            .first()
            .map(|e| format!("Line {}: {}", e.line_number, e.message))
            .unwrap_or_else(|| "Invalid .lrc file.".to_owned());
        return Err(first);
    }
    let bak = save_lrc_with_backup(target, &text)
        .map_err(|err| format!("Could not save imported .lrc: {err}"))?;
    Ok((text, report, bak))
}

pub fn normalize_stem(stem: &str) -> String {
    stem.trim().to_lowercase()
}

fn parse_metadata_tag(line: &str) -> Option<(&str, &str)> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    let (key, val) = inner.split_once(':')?;
    let trimmed_key = key.trim();
    if VALID_METADATA_KEYS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(trimmed_key))
    {
        Some((trimmed_key, val.trim()))
    } else {
        None
    }
}

fn extract_leading_timestamps(mut s: &str) -> (Vec<f64>, &str) {
    let mut times = Vec::new();
    while let Some(after_open) = s.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            break;
        };
        let token = &after_open[..close_idx];
        let Some(parsed) = parse_timestamp_token(token) else {
            break;
        };
        times.push(parsed);
        s = &after_open[close_idx + 1..];
    }
    (times, s)
}

fn parse_timestamp_token(token: &str) -> Option<f64> {
    let (mm_str, rest) = token.trim().split_once(':')?;
    if mm_str.is_empty() || !mm_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mins: u64 = mm_str.parse().ok()?;

    let (ss_str, frac_secs) = match rest.split_once('.') {
        Some((s_part, f_part)) => {
            if f_part.is_empty() || !f_part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let frac_val: f64 = f_part.parse::<f64>().ok()?;
            let denom = 10f64.powi(f_part.len() as i32);
            (s_part, frac_val / denom)
        }
        None => (rest, 0.0),
    };

    if ss_str.is_empty() || !ss_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs: u64 = ss_str.parse().ok()?;
    if secs >= 60 {
        return None;
    }

    Some((mins * 60 + secs) as f64 + frac_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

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
                "beats_lyrics_test_{}_{}_{}_{}",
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

    #[test]
    fn sync_index_strict_le_rule() {
        let parsed = parse_lrc("[00:17.10]First line\n[00:21.03]Second line\n");
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(active_line_index(&parsed.lines, 11.0, 0), None);
        assert_eq!(active_line_index(&parsed.lines, 17.09, 0), None);
        assert_eq!(active_line_index(&parsed.lines, 17.10, 0), Some(0));
        assert_eq!(active_line_index(&parsed.lines, 21.02, 0), Some(0));
        assert_eq!(active_line_index(&parsed.lines, 21.03, 0), Some(1));
    }

    #[test]
    fn offset_and_metadata_tags_parse_cleanly() {
        let raw = "\
[id: abc123]
[ar: A.R. Rahman]
[ti: Tum Ho]
[al: Rockstar]
[by: Beats]
[length: 05:18]
[offset: +500]
[00:10.00]Line A
[00:12]Line B
[00:14.250]Line C
";
        let parsed = parse_lrc(raw);
        assert_eq!(parsed.offset_ms, 500);
        assert_eq!(parsed.lines.len(), 3);
        assert_eq!(parsed.lines[0].text, "Line A");
        assert_eq!(parsed.lines[1].text, "Line B");
        assert_eq!(parsed.lines[2].text, "Line C");
        assert!((parsed.lines[2].time_secs - 14.25).abs() < 1e-6);
        // With +500ms offset, Line A becomes active at 10.50s, not 10.20s.
        assert_eq!(active_line_index(&parsed.lines, 10.20, parsed.offset_ms), None);
        assert_eq!(active_line_index(&parsed.lines, 10.50, parsed.offset_ms), Some(0));
    }

    #[test]
    fn validation_warnings_and_errors() {
        let warn_only = "[ti: Demo]\nrandom note line\n[00:05.00]Hello\n";
        let rep = validate_lrc_text(warn_only);
        assert!(!rep.has_errors());
        assert_eq!(rep.warnings.len(), 1);
        assert_eq!(rep.warnings[0].line_number, 2);

        let no_ts = "Just plain text\nNo timestamps anywhere\n";
        let err_rep = validate_lrc_text(no_ts);
        assert!(err_rep.has_errors());

        let empty_rep = validate_lrc_text("   \n  ");
        assert!(empty_rep.has_errors());
    }

    #[test]
    fn backup_naming_uses_bak_then_timestamp() {
        let dir = TempDir::new("backup_name");
        let target = dir.path.join("Song.lrc");
        fs::write(&target, "[00:01.00]v1").unwrap();

        let bak1 = save_lrc_with_backup(&target, "[00:01.00]v2")
            .unwrap()
            .expect("first overwrite creates .bak");
        assert_eq!(bak1, dir.path.join("Song.lrc.bak"));
        assert_eq!(fs::read_to_string(&bak1).unwrap(), "[00:01.00]v1");

        let bak2 = backup_path_for_lrc(&target, 1700000000);
        assert_eq!(bak2, dir.path.join("Song.lrc.bak.1700000000"));
    }

    #[test]
    fn import_copy_leaves_source_unchanged() {
        let dir = TempDir::new("import_copy");
        let src = dir.path.join("downloaded.lrc");
        let dst = dir.path.join("MySong.lrc");
        let body = "[00:05.00]Imported line\n";
        fs::write(&src, body).unwrap();

        let (text, report, _) = import_lrc_file(&src, &dst).expect("import should succeed");
        assert!(!report.has_errors());
        assert_eq!(text, body);
        assert!(src.exists(), "source file must never be moved or deleted");
        assert_eq!(fs::read_to_string(&src).unwrap(), body);
        assert_eq!(fs::read_to_string(&dst).unwrap(), body);
    }

    #[test]
    fn overwrite_leaves_no_tmp_and_updates_content() {
        let dir = TempDir::new("overwrite_clean");
        let target = dir.path.join("Track.lrc");
        fs::write(&target, "[00:01.00]old line\n").unwrap();

        let bak = save_lrc_with_backup(&target, "[00:01.00]new line\n")
            .unwrap()
            .expect("overwrite must create backup");
        assert_eq!(fs::read_to_string(&bak).unwrap(), "[00:01.00]old line\n");
        assert_eq!(fs::read_to_string(&target).unwrap(), "[00:01.00]new line\n");
        assert!(!dir.path.join("Track.lrc.tmp").exists());
    }
}
