use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::playlists::Playlist;

pub const STATE_VERSION: u32 = 1;
pub const APP_DIR_NAME: &str = "com.beats.player";
pub const STATE_FILE_NAME: &str = "state.json";
pub const MAX_ACCENT_INDEX: u8 = 5;
pub const MAX_FONT_STYLE_INDEX: u8 = 5;
pub const MIN_FONT_PERCENT: u16 = 80;
pub const MAX_FONT_PERCENT: u16 = 400;
pub const DEFAULT_FONT_PERCENT: u16 = 145;
pub const MIN_LINE_SPACING_PERCENT: u16 = 100;
pub const MAX_LINE_SPACING_PERCENT: u16 = 250;
pub const DEFAULT_LINE_SPACING_PERCENT: u16 = 100;
pub const MIN_SETTINGS_SPACING: u16 = 8;
pub const MAX_SETTINGS_SPACING: u16 = 64;
pub const DEFAULT_SETTINGS_SPACING: u16 = 24;
pub const MIN_ATMOSPHERE_INTENSITY_PCT: u16 = 20;
pub const MAX_ATMOSPHERE_INTENSITY_PCT: u16 = 150;
pub const DEFAULT_ATMOSPHERE_INTENSITY_PCT: u16 = 75;
#[cfg(test)]
pub const FONT_PRESET_SMALL: u16 = 100;
#[cfg(test)]
pub const FONT_PRESET_MEDIUM: u16 = 120;
#[cfg(test)]
pub const FONT_PRESET_LARGE: u16 = 135;
#[cfg(test)]
pub const FONT_PRESET_EXTRA_LARGE: u16 = 145;
pub const RECENT_LIMIT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub path: String,
    pub played_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeStyle {
    #[default]
    Default,
    LiquidGlass,
    AlbumArt,
}

impl ThemeStyle {
    pub fn to_ui_index(self) -> i32 {
        match self {
            Self::Default => 0,
            Self::LiquidGlass => 1,
            Self::AlbumArt => 2,
        }
    }

    pub fn from_ui_index(idx: i32) -> Self {
        match idx {
            1 => Self::LiquidGlass,
            2 => Self::AlbumArt,
            _ => Self::Default,
        }
    }
}

impl<'de> Deserialize<'de> for ThemeStyle {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("liquid_glass") => Self::LiquidGlass,
            Some("album_art") => Self::AlbumArt,
            // Missing, unknown, or legacy "current" migrates cleanly to the v11 Default theme.
            _ => Self::Default,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccentMode {
    Fixed,
    #[default]
    MatchAlbumArt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NowPlayingBackground {
    #[default]
    BlurCover,
    ColourGradient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LyricsLayout {
    #[default]
    Cover,
    Centre,
}

impl LyricsLayout {
    pub fn toggle(self) -> Self {
        match self {
            Self::Cover => Self::Centre,
            Self::Centre => Self::Cover,
        }
    }

    pub fn to_ui_index(self) -> i32 {
        match self {
            Self::Cover => 0,
            Self::Centre => 1,
        }
    }
}

impl<'de> Deserialize<'de> for LyricsLayout {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("centre") => Self::Centre,
            _ => Self::Cover,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AtmosphereEffectMode {
    #[default]
    None,
    Smoke,
    Snowfall,
    Fireflies,
    Starfield,
}

impl AtmosphereEffectMode {
    pub fn to_ui_index(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Smoke => 1,
            Self::Snowfall => 2,
            Self::Fireflies => 3,
            Self::Starfield => 4,
        }
    }

    pub fn from_ui_index(idx: i32) -> Self {
        match idx {
            1 => Self::Smoke,
            2 => Self::Snowfall,
            3 => Self::Fireflies,
            4 => Self::Starfield,
            _ => Self::None,
        }
    }
}

impl<'de> Deserialize<'de> for AtmosphereEffectMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("smoke") => Self::Smoke,
            Some("snowfall") => Self::Snowfall,
            Some("fireflies") => Self::Fireflies,
            Some("starfield") => Self::Starfield,
            _ => Self::None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    pub version: u32,
    pub music_folder: String,
    pub lyrics_folder: String,
    pub theme: ThemeMode,
    pub theme_style: ThemeStyle,
    pub accent_mode: AccentMode,
    pub accent_fixed_index: u8,
    pub now_playing_bg: NowPlayingBackground,
    pub lyrics_layout: LyricsLayout,
    pub lyrics_font_style: u8,
    pub lyrics_font_percent: u16,
    pub lyrics_line_spacing: u16,
    pub settings_spacing: u16,
    pub atmosphere_effect: AtmosphereEffectMode,
    pub atmosphere_zoom_enabled: bool,
    pub atmosphere_intensity_pct: u16,
    pub recently_played: Vec<RecentEntry>,
    pub favourites: Vec<String>,
    pub playlists: Vec<Playlist>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            music_folder: String::new(),
            lyrics_folder: String::new(),
            theme: ThemeMode::Dark,
            theme_style: ThemeStyle::Default,
            accent_mode: AccentMode::MatchAlbumArt,
            accent_fixed_index: 0,
            now_playing_bg: NowPlayingBackground::BlurCover,
            lyrics_layout: LyricsLayout::Cover,
            lyrics_font_style: 0,
            lyrics_font_percent: DEFAULT_FONT_PERCENT,
            lyrics_line_spacing: DEFAULT_LINE_SPACING_PERCENT,
            settings_spacing: DEFAULT_SETTINGS_SPACING,
            atmosphere_effect: AtmosphereEffectMode::None,
            atmosphere_zoom_enabled: true,
            atmosphere_intensity_pct: DEFAULT_ATMOSPHERE_INTENSITY_PCT,
            recently_played: Vec::new(),
            favourites: Vec::new(),
            playlists: Vec::new(),
        }
    }
}

impl AppState {
    /// Clamps out-of-range persisted values to safe bounds without discarding valid state.
    pub fn normalize(&mut self) {
        if self.version == 0 {
            self.version = STATE_VERSION;
        }
        self.accent_fixed_index = self.accent_fixed_index.min(MAX_ACCENT_INDEX);
        self.lyrics_font_style = self.lyrics_font_style.min(MAX_FONT_STYLE_INDEX);
        self.lyrics_font_percent = self
            .lyrics_font_percent
            .clamp(MIN_FONT_PERCENT, MAX_FONT_PERCENT);
        self.lyrics_line_spacing = self
            .lyrics_line_spacing
            .clamp(MIN_LINE_SPACING_PERCENT, MAX_LINE_SPACING_PERCENT);
        self.settings_spacing = self
            .settings_spacing
            .clamp(MIN_SETTINGS_SPACING, MAX_SETTINGS_SPACING);
        self.atmosphere_intensity_pct = self
            .atmosphere_intensity_pct
            .clamp(MIN_ATMOSPHERE_INTENSITY_PCT, MAX_ATMOSPHERE_INTENSITY_PCT);
        self.recently_played.truncate(RECENT_LIMIT);
    }

    /// Records a song at the top of Recently Played (unique by path, newest first, max 50).
    pub fn record_recent(&mut self, path: &str, played_at: u64) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recently_played
            .retain(|entry| !entry.path.eq_ignore_ascii_case(trimmed));
        self.recently_played.insert(
            0,
            RecentEntry {
                path: trimmed.to_owned(),
                played_at,
            },
        );
        self.recently_played.truncate(RECENT_LIMIT);
    }

    pub fn is_favourite(&self, path: &str) -> bool {
        let trimmed = path.trim();
        !trimmed.is_empty()
            && self
                .favourites
                .iter()
                .any(|p| p.eq_ignore_ascii_case(trimmed))
    }

    /// Toggles favourite state for `path`. Returns the new favourite state.
    pub fn toggle_favourite(&mut self, path: &str) -> bool {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(pos) = self
            .favourites
            .iter()
            .position(|p| p.eq_ignore_ascii_case(trimmed))
        {
            self.favourites.remove(pos);
            false
        } else {
            self.favourites.push(trimmed.to_owned());
            true
        }
    }

    /// Updates saved references in `recently_played` and `favourites` after a song rename.
    /// Returns `true` if any stored path was updated.
    pub fn replace_song_path(&mut self, old_path: &str, new_path: &str) -> bool {
        let old_trimmed = old_path.trim();
        let new_trimmed = new_path.trim();
        if old_trimmed.is_empty() || new_trimmed.is_empty() {
            return false;
        }
        let mut changed = false;

        let mut updated_recent: Vec<RecentEntry> = Vec::with_capacity(self.recently_played.len());
        for mut entry in self.recently_played.drain(..) {
            if entry.path.eq_ignore_ascii_case(old_trimmed) {
                entry.path = new_trimmed.to_owned();
                changed = true;
            }
            if !updated_recent
                .iter()
                .any(|existing| existing.path.eq_ignore_ascii_case(&entry.path))
            {
                updated_recent.push(entry);
            }
        }
        self.recently_played = updated_recent;

        let mut updated_favs: Vec<String> = Vec::with_capacity(self.favourites.len());
        for fav in self.favourites.drain(..) {
            let next = if fav.eq_ignore_ascii_case(old_trimmed) {
                changed = true;
                new_trimmed.to_owned()
            } else {
                fav
            };
            if !updated_favs
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&next))
            {
                updated_favs.push(next);
            }
        }
        self.favourites = updated_favs;

        changed
    }

    /// Resolves `%APPDATA%\com.beats.player\state.json` on Windows (platform config dir elsewhere).
    pub fn default_path() -> Option<PathBuf> {
        dirs::config_dir().map(|base| base.join(APP_DIR_NAME).join(STATE_FILE_NAME))
    }

    /// Loads state from `path`, falling back to `state.bak.json` if missing or corrupt,
    /// and finally to `AppState::default()`. Never panics.
    pub fn load_from_path(path: &Path) -> Self {
        if let Some(state) = try_read_state(path) {
            return state;
        }

        let bak_path = backup_path_for(path);
        if let Some(state) = try_read_state(&bak_path) {
            return state;
        }

        Self::default()
    }

    /// Convenience helper using `AppState::default_path()`.
    pub fn load() -> Self {
        match Self::default_path() {
            Some(path) => Self::load_from_path(&path),
            None => Self::default(),
        }
    }

    /// Writes atomically:
    /// 1. Write serialized JSON to `state.json.tmp` and fsync.
    /// 2. Copy the existing valid `state.json` to `state.bak.json`.
    /// 3. Rename `state.json.tmp` over `state.json`.
    pub fn save_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut normalized = self.clone();
        normalized.normalize();
        let bytes = serde_json::to_vec_pretty(&normalized)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

        let tmp_path = temp_path_for(path);
        let bak_path = backup_path_for(path);

        {
            let mut tmp_file = File::create(&tmp_path)?;
            if let Err(err) = tmp_file.write_all(&bytes).and_then(|()| tmp_file.sync_all()) {
                drop(tmp_file);
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        }

        // Preserve the previous state.json before replacing it; skip if it is corrupt
        // so a broken file never clobbers a good backup.
        if path.exists() && try_read_state(path).is_some() {
            let _ = fs::copy(path, &bak_path);
        }

        if let Err(rename_err) = fs::rename(&tmp_path, path) {
            if path.exists() {
                if let Ok(meta) = fs::metadata(path) {
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        perms.set_readonly(false);
                        let _ = fs::set_permissions(path, perms);
                    }
                }
                if fs::remove_file(path).is_ok() {
                    if let Err(retry_err) = fs::rename(&tmp_path, path) {
                        let _ = fs::remove_file(&tmp_path);
                        return Err(retry_err);
                    }
                    return Ok(());
                }
            }
            let _ = fs::remove_file(&tmp_path);
            return Err(rename_err);
        }
        Ok(())
    }

    /// Convenience helper using `AppState::default_path()`.
    pub fn save(&self) -> io::Result<()> {
        let path = Self::default_path().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Could not locate platform config directory (%APPDATA%).",
            )
        })?;
        self.save_to_path(&path)
    }
}

fn temp_path_for(path: &Path) -> PathBuf {
    path.with_extension("json.tmp")
}

fn backup_path_for(path: &Path) -> PathBuf {
    path.with_extension("bak.json")
}

fn try_read_state(path: &Path) -> Option<AppState> {
    let bytes = fs::read(path).ok()?;
    let mut state: AppState = serde_json::from_slice(&bytes).ok()?;
    state.normalize();
    Some(state)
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
                "beats_state_test_{}_{}_{}_{}",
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
    fn state_round_trip_saves_and_loads_same_values() {
        let dir = TempDir::new("round_trip");
        let path = dir.path.join("state.json");

        let original = AppState {
            version: 1,
            music_folder: r"D:\Music".to_owned(),
            lyrics_folder: r"D:\Music\00LYRICS".to_owned(),
            theme: ThemeMode::Light,
            theme_style: ThemeStyle::AlbumArt,
            accent_mode: AccentMode::Fixed,
            accent_fixed_index: 3,
            now_playing_bg: NowPlayingBackground::ColourGradient,
            lyrics_layout: LyricsLayout::Centre,
            lyrics_font_style: 4,
            lyrics_font_percent: 135,
            lyrics_line_spacing: 160,
            settings_spacing: 32,
            atmosphere_effect: AtmosphereEffectMode::Fireflies,
            atmosphere_zoom_enabled: false,
            atmosphere_intensity_pct: 120,
            recently_played: vec![RecentEntry {
                path: r"D:\Music\song.mp3".to_owned(),
                played_at: 1700000001,
            }],
            favourites: vec![r"D:\Music\song.mp3".to_owned()],
            playlists: Vec::new(),
        };

        original.save_to_path(&path).expect("save state");
        let loaded = AppState::load_from_path(&path);
        assert_eq!(loaded, original);
        assert!(!temp_path_for(&path).exists(), "tmp file should be renamed away");
    }

    #[test]
    fn missing_fields_load_with_defaults() {
        let dir = TempDir::new("missing_fields");
        let path = dir.path.join("state.json");

        fs::write(&path, br#"{"theme":"light"}"#).expect("write partial json");
        let loaded = AppState::load_from_path(&path);

        assert_eq!(loaded.version, STATE_VERSION);
        assert_eq!(loaded.music_folder, "");
        assert_eq!(loaded.lyrics_folder, "");
        assert_eq!(loaded.theme, ThemeMode::Light);
        assert_eq!(loaded.theme_style, ThemeStyle::Default);
        assert_eq!(loaded.accent_mode, AccentMode::MatchAlbumArt);
        assert_eq!(loaded.accent_fixed_index, 0);
        assert_eq!(loaded.now_playing_bg, NowPlayingBackground::BlurCover);
        assert_eq!(loaded.lyrics_layout, LyricsLayout::Cover);
        assert_eq!(loaded.lyrics_font_style, 0);
        assert_eq!(loaded.lyrics_font_percent, DEFAULT_FONT_PERCENT);
        assert_eq!(loaded.lyrics_line_spacing, DEFAULT_LINE_SPACING_PERCENT);
        assert_eq!(loaded.settings_spacing, DEFAULT_SETTINGS_SPACING);
        assert_eq!(loaded.atmosphere_effect, AtmosphereEffectMode::None);
        assert!(loaded.atmosphere_zoom_enabled);
        assert_eq!(loaded.atmosphere_intensity_pct, DEFAULT_ATMOSPHERE_INTENSITY_PCT);
    }

    #[test]
    fn corrupt_state_falls_back_to_backup() {
        let dir = TempDir::new("corrupt_fallback");
        let path = dir.path.join("state.json");
        let bak_path = backup_path_for(&path);

        let first = AppState {
            music_folder: r"C:\Songs".to_owned(),
            theme: ThemeMode::Light,
            accent_mode: AccentMode::Fixed,
            accent_fixed_index: 4,
            ..AppState::default()
        };
        let second = AppState {
            music_folder: r"D:\Songs".to_owned(),
            theme: ThemeMode::Dark,
            ..AppState::default()
        };

        // Saving twice copies the valid `first` state to state.bak.json.
        first.save_to_path(&path).expect("save first state");
        second.save_to_path(&path).expect("save second state");
        assert!(bak_path.exists(), "backup file should exist after overwrite");

        // Corrupt the primary state.json file.
        fs::write(&path, b"{ not valid json !!!").expect("corrupt state.json");

        let loaded = AppState::load_from_path(&path);
        assert_eq!(loaded, first);
    }

    #[test]
    fn recent_list_keeps_limit_50_newest_first_without_duplicates() {
        let mut state = AppState::default();
        for i in 0..65u64 {
            state.record_recent(&format!(r"D:\Music\track_{i}.mp3"), 1000 + i);
        }
        assert_eq!(state.recently_played.len(), RECENT_LIMIT);
        assert_eq!(state.recently_played[0].path, r"D:\Music\track_64.mp3");

        // Re-playing an older track moves it to the top with no duplicate.
        state.record_recent(r"D:\Music\track_20.mp3", 2000);
        assert_eq!(state.recently_played.len(), RECENT_LIMIT);
        assert_eq!(state.recently_played[0].path, r"D:\Music\track_20.mp3");
        assert_eq!(
            state
                .recently_played
                .iter()
                .filter(|e| e.path == r"D:\Music\track_20.mp3")
                .count(),
            1
        );
    }

    #[test]
    fn favourites_toggle_round_trip() {
        let dir = TempDir::new("fav_round_trip");
        let path = dir.path.join("state.json");
        let mut state = AppState::default();
        let song = r"D:\Music\fav.mp3";

        assert!(!state.is_favourite(song));
        assert!(state.toggle_favourite(song));
        assert!(state.is_favourite(song));
        state.save_to_path(&path).unwrap();

        let mut loaded = AppState::load_from_path(&path);
        assert!(loaded.is_favourite(song));
        assert!(!loaded.toggle_favourite(song));
        assert!(!loaded.is_favourite(song));
    }

    #[test]
    fn lyrics_layout_toggle_switches_cover_and_centre_and_back() {
        let initial = LyricsLayout::Cover;
        assert_eq!(initial.to_ui_index(), 0);
        let toggled = initial.toggle();
        assert_eq!(toggled, LyricsLayout::Centre);
        assert_eq!(toggled.to_ui_index(), 1);
        let back = toggled.toggle();
        assert_eq!(back, LyricsLayout::Cover);
        assert_eq!(back.to_ui_index(), 0);
    }

    #[test]
    fn lyrics_layout_round_trips_both_variants_in_state_json() {
        let dir = TempDir::new("layout_round_trip");
        let path = dir.path.join("state.json");

        for (layout, expected_json) in [
            (LyricsLayout::Cover, r#""lyrics_layout": "cover""#),
            (LyricsLayout::Centre, r#""lyrics_layout": "centre""#),
        ] {
            let state = AppState {
                lyrics_layout: layout,
                ..AppState::default()
            };
            state.save_to_path(&path).expect("save state");
            let raw = fs::read_to_string(&path).expect("read state.json");
            assert!(
                raw.contains(expected_json),
                "expected state.json to contain {expected_json}, got: {raw}"
            );
            let loaded = AppState::load_from_path(&path);
            assert_eq!(loaded.lyrics_layout, layout);
        }
    }

    #[test]
    fn lyrics_layout_missing_or_unknown_loads_as_cover() {
        let dir = TempDir::new("layout_fallback");
        let path = dir.path.join("state.json");

        for payload in [
            br#"{"theme":"light"}"#.as_slice(),
            br#"{"theme":"light","lyrics_layout":"unknown"}"#.as_slice(),
            br#"{"theme":"light","lyrics_layout":"center"}"#.as_slice(),
            br#"{"theme":"light","lyrics_layout":123}"#.as_slice(),
            br#"{"theme":"light","lyrics_layout":null}"#.as_slice(),
        ] {
            fs::write(&path, payload).expect("write test state");
            let loaded = AppState::load_from_path(&path);
            assert_eq!(loaded.theme, ThemeMode::Light);
            assert_eq!(loaded.lyrics_layout, LyricsLayout::Cover);
        }
    }

    #[test]
    fn lyrics_font_percent_clamps_at_80_and_400() {
        let dir = TempDir::new("font_clamp");
        let path = dir.path.join("state.json");

        for (raw_pct, expected) in [
            (0u16, 80u16),
            (50, 80),
            (80, 80),
            (160, 160),
            (275, 275),
            (400, 400),
            (401, 400),
            (999, 400),
        ] {
            let mut direct = AppState {
                lyrics_font_percent: raw_pct,
                ..AppState::default()
            };
            direct.normalize();
            assert_eq!(direct.lyrics_font_percent, expected);

            let json = format!(r#"{{"lyrics_font_percent":{raw_pct}}}"#);
            fs::write(&path, json).expect("write font test json");
            let loaded = AppState::load_from_path(&path);
            assert_eq!(loaded.lyrics_font_percent, expected);
        }
    }

    #[test]
    fn lyrics_font_presets_are_unchanged() {
        assert_eq!(FONT_PRESET_SMALL, 100);
        assert_eq!(FONT_PRESET_MEDIUM, 120);
        assert_eq!(FONT_PRESET_LARGE, 135);
        assert_eq!(FONT_PRESET_EXTRA_LARGE, 145);
        for preset in [
            FONT_PRESET_SMALL,
            FONT_PRESET_MEDIUM,
            FONT_PRESET_LARGE,
            FONT_PRESET_EXTRA_LARGE,
        ] {
            assert!((MIN_FONT_PERCENT..=MAX_FONT_PERCENT).contains(&preset));
        }
    }

    #[test]
    fn lyrics_font_percent_saved_160_loads_unchanged() {
        let dir = TempDir::new("font_160");
        let path = dir.path.join("state.json");

        for saved in [160u16, 350, 400] {
            let state = AppState {
                lyrics_font_percent: saved,
                ..AppState::default()
            };
            state.save_to_path(&path).expect("save state");
            let loaded = AppState::load_from_path(&path);
            assert_eq!(loaded.lyrics_font_percent, saved);
        }
    }

    #[test]
    fn theme_style_round_trips_and_falls_back_to_default() {
        let dir = TempDir::new("theme_style");
        let path = dir.path.join("state.json");

        for (style, expected_json) in [
            (ThemeStyle::Default, r#""theme_style": "default""#),
            (ThemeStyle::LiquidGlass, r#""theme_style": "liquid_glass""#),
            (ThemeStyle::AlbumArt, r#""theme_style": "album_art""#),
        ] {
            let state = AppState {
                theme_style: style,
                ..AppState::default()
            };
            state.save_to_path(&path).expect("save state");
            let raw = fs::read_to_string(&path).expect("read state.json");
            assert!(raw.contains(expected_json), "got: {raw}");
            assert_eq!(AppState::load_from_path(&path).theme_style, style);
        }

        for legacy_or_bad in [
            br#"{"theme_style":"bogus"}"#.as_slice(),
            br#"{"theme_style":"current"}"#.as_slice(),
        ] {
            fs::write(&path, legacy_or_bad).expect("write fallback");
            assert_eq!(AppState::load_from_path(&path).theme_style, ThemeStyle::Default);
        }
    }

    #[test]
    fn replace_song_path_updates_recent_and_favourites() {
        let mut state = AppState::default();
        state.record_recent(r"D:\Music\old.mp3", 100);
        state.toggle_favourite(r"D:\Music\old.mp3");
        assert!(state.replace_song_path(r"D:\Music\OLD.mp3", r"D:\Music\new.mp3"));
        assert_eq!(state.recently_played[0].path, r"D:\Music\new.mp3");
        assert!(state.is_favourite(r"D:\Music\new.mp3"));
        assert!(!state.is_favourite(r"D:\Music\old.mp3"));
    }

    #[test]
    fn settings_spacing_clamps_to_safe_bounds() {
        let dir = TempDir::new("settings_spacing");
        let path = dir.path.join("state.json");

        for (raw, expected) in [
            (0u16, MIN_SETTINGS_SPACING),
            (4, MIN_SETTINGS_SPACING),
            (8, 8),
            (24, 24),
            (48, 48),
            (64, 64),
            (120, MAX_SETTINGS_SPACING),
        ] {
            let json = format!(r#"{{"settings_spacing":{raw}}}"#);
            fs::write(&path, json).expect("write spacing json");
            assert_eq!(AppState::load_from_path(&path).settings_spacing, expected);
        }
    }

    #[test]
    fn atmosphere_settings_round_trip_and_clamp() {
        let dir = TempDir::new("atmosphere");
        let path = dir.path.join("state.json");

        let state = AppState {
            atmosphere_effect: AtmosphereEffectMode::Starfield,
            atmosphere_zoom_enabled: false,
            atmosphere_intensity_pct: 250,
            ..AppState::default()
        };
        state.save_to_path(&path).expect("save state");
        let loaded = AppState::load_from_path(&path);
        assert_eq!(loaded.atmosphere_effect, AtmosphereEffectMode::Starfield);
        assert!(!loaded.atmosphere_zoom_enabled);
        assert_eq!(loaded.atmosphere_intensity_pct, MAX_ATMOSPHERE_INTENSITY_PCT);

        fs::write(&path, br#"{"atmosphere_effect":"unknown","atmosphere_intensity_pct":5}"#)
            .expect("write fallback");
        let fallback = AppState::load_from_path(&path);
        assert_eq!(fallback.atmosphere_effect, AtmosphereEffectMode::None);
        assert_eq!(fallback.atmosphere_intensity_pct, MIN_ATMOSPHERE_INTENSITY_PCT);
    }

    #[test]
    fn lyrics_line_spacing_defaults_clamps_round_trips_and_preserves_font_fields() {
        let dir = TempDir::new("line_spacing");
        let path = dir.path.join("state.json");

        // Missing field loads as 100 and leaves other fields intact.
        fs::write(
            &path,
            br#"{"lyrics_font_style":3,"lyrics_font_percent":200}"#,
        )
        .expect("write missing line spacing json");
        let loaded_missing = AppState::load_from_path(&path);
        assert_eq!(loaded_missing.lyrics_line_spacing, 100);
        assert_eq!(loaded_missing.lyrics_font_style, 3);
        assert_eq!(loaded_missing.lyrics_font_percent, 200);

        // Below 100 clamps to 100; above 250 clamps to 250.
        for (raw, expected) in [
            (0u16, 100u16),
            (50, 100),
            (99, 100),
            (100, 100),
            (130, 130),
            (170, 170),
            (220, 220),
            (250, 250),
            (251, 250),
            (999, 250),
        ] {
            let json = format!(r#"{{"lyrics_line_spacing":{raw}}}"#);
            fs::write(&path, json).expect("write clamping json");
            assert_eq!(AppState::load_from_path(&path).lyrics_line_spacing, expected);
        }

        // Saved 160 round-trips and does not alter font percent or font style.
        let mut state = AppState {
            lyrics_font_style: 4,
            lyrics_font_percent: 185,
            lyrics_line_spacing: 160,
            ..AppState::default()
        };
        state.save_to_path(&path).expect("save line spacing state");
        let reloaded = AppState::load_from_path(&path);
        assert_eq!(reloaded.lyrics_line_spacing, 160);
        assert_eq!(reloaded.lyrics_font_style, 4);
        assert_eq!(reloaded.lyrics_font_percent, 185);

        state.lyrics_line_spacing = 220;
        state.normalize();
        assert_eq!(state.lyrics_font_style, 4);
        assert_eq!(state.lyrics_font_percent, 185);
    }
}
