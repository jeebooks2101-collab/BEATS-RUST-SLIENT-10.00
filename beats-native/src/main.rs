#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod covers;
mod library;
mod lyrics;
mod playback;
mod playlists;
mod rename;
mod scanner;
mod state;
mod text;
mod widget;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rfd::FileDialog;
use slint::{
    Color, ComponentHandle, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer,
    TimerMode, VecModel,
};

use covers::{
    default_cache_dir, extract_cover_palette, fallback_index_for_album, lighten_rgb,
    load_cached_thumbnail_rgba, resolve_and_cache_song_cover, BlurredBgCache, CoverPalette,
    DirImageCache, FallbackCovers, Rgb, ThumbnailMemoryCache, THUMB_SIZE,
};
use library::{compute_grid_columns, Library, SongRecord};
use lyrics::{
    active_line_index, find_matching_lrc, format_lrc_timestamp, import_lrc_file,
    index_lyrics_folder, normalize_stem, parse_lrc, save_lrc_with_backup, target_lrc_path,
    validate_lrc_text, ParsedLyrics,
};
use playback::{format_time, PlaybackEngine, PlaybackStatus, RepeatMode, TrackInfo};
use playlists::PlaylistStore;
use scanner::{
    delete_duplicate_extras, find_duplicate_groups, format_file_size, scan_lyrics_folder,
    DuplicateGroup,
};
use state::{
    AccentMode, AppState, AtmosphereEffectMode, NowPlayingBackground, ThemeMode, ThemeStyle,
    MAX_ACCENT_INDEX, MAX_ATMOSPHERE_INTENSITY_PCT, MAX_FONT_PERCENT, MAX_FONT_STYLE_INDEX,
    MAX_LINE_SPACING_PERCENT, MAX_SETTINGS_SPACING, MIN_ATMOSPHERE_INTENSITY_PCT, MIN_FONT_PERCENT,
    MIN_LINE_SPACING_PERCENT, MIN_SETTINGS_SPACING,
};
use text::decode_html_entities;

slint::include_modules!();

struct AppRuntime {
    fallback_covers: FallbackCovers,
    fallback_images: Vec<slint::Image>,
    fallback_blur_images: Vec<slint::Image>,
    cover_cache_dir: Option<PathBuf>,
    thumb_cache: ThumbnailMemoryCache,
    blurred_bg_cache: BlurredBgCache,
    lrc_index: HashMap<String, PathBuf>,
    active_song_path: Option<PathBuf>,
    active_song_title: String,
    active_song_artist: String,
    active_song_album: String,
    active_has_real_cover: bool,
    active_palette: CoverPalette,
    parsed_lyrics: ParsedLyrics,
    last_lyric_idx: i32,
    external_toast_ticks: u32,
    current_grid_cols: usize,
    songs_filter: i32, // 0 = All, 1 = Has Lyrics, 2 = No Lyrics
    pending_playlist_song_path: Option<String>,
    editor_target_path: Option<PathBuf>,
    playlist_store: PlaylistStore,
    selected_playlist_id: String,
    songs_visible_indices: Vec<usize>,
    selected_album_indices: Vec<usize>,
    selected_artist_indices: Vec<usize>,
    selected_folder_indices: Vec<usize>,
    recent_indices: Vec<usize>,
    favourite_indices: Vec<usize>,
    home_recent_indices: Vec<usize>,
    home_favourite_indices: Vec<usize>,
    selected_playlist_indices: Vec<usize>,
    search_song_indices: Vec<usize>,
    search_album_indices: Vec<usize>,
    search_recent_indices: Vec<usize>,
}

impl AppRuntime {
    fn new() -> Self {
        let fallback_covers = FallbackCovers::load_embedded();
        let fallback_images: Vec<slint::Image> = (0..covers::FALLBACK_COUNT as u8)
            .map(|i| {
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                    fallback_covers.rgba(i),
                    THUMB_SIZE,
                    THUMB_SIZE,
                );
                slint::Image::from_rgba8(buf)
            })
            .collect();
        let fallback_blur_images: Vec<slint::Image> = (0..covers::FALLBACK_COUNT as u8)
            .map(|i| {
                let (raw, w, h) = fallback_covers.blurred_rgba(i);
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(raw, w, h);
                slint::Image::from_rgba8(buf)
            })
            .collect();
        let active_palette = fallback_covers.palette(0);

        Self {
            fallback_covers,
            fallback_images,
            fallback_blur_images,
            cover_cache_dir: default_cache_dir(),
            thumb_cache: ThumbnailMemoryCache::new(96),
            blurred_bg_cache: BlurredBgCache::new(12),
            lrc_index: HashMap::new(),
            active_song_path: None,
            active_song_title: String::new(),
            active_song_artist: String::new(),
            active_song_album: String::new(),
            active_has_real_cover: false,
            active_palette,
            parsed_lyrics: ParsedLyrics::default(),
            last_lyric_idx: -1,
            external_toast_ticks: 0,
            current_grid_cols: 4,
            songs_filter: 0,
            pending_playlist_song_path: None,
            editor_target_path: None,
            playlist_store: PlaylistStore::default(),
            selected_playlist_id: String::new(),
            songs_visible_indices: Vec::new(),
            selected_album_indices: Vec::new(),
            selected_artist_indices: Vec::new(),
            selected_folder_indices: Vec::new(),
            recent_indices: Vec::new(),
            favourite_indices: Vec::new(),
            home_recent_indices: Vec::new(),
            home_favourite_indices: Vec::new(),
            selected_playlist_indices: Vec::new(),
            search_song_indices: Vec::new(),
            search_album_indices: Vec::new(),
            search_recent_indices: Vec::new(),
        }
    }

    fn resolve_cover_image(&mut self, has_real: bool, cache_key: &str, fallback_idx: u8) -> slint::Image {
        if has_real {
            if let Some(dir) = self.cover_cache_dir.as_deref() {
                if let Some(img) = self.thumb_cache.get_or_load(dir, cache_key) {
                    return img;
                }
            }
        }
        let idx = (fallback_idx as usize) % self.fallback_images.len().max(1);
        self.fallback_images[idx].clone()
    }

    fn resolve_blurred_bg_image(
        &mut self,
        has_real: bool,
        cache_key: &str,
        fallback_idx: u8,
        raw_thumb: Option<&[u8]>,
    ) -> slint::Image {
        if has_real {
            if let Some(dir) = self.cover_cache_dir.as_deref() {
                if let Some(img) = self.blurred_bg_cache.get_or_build(dir, cache_key, raw_thumb) {
                    return img;
                }
            }
        }
        let idx = (fallback_idx as usize) % self.fallback_blur_images.len().max(1);
        self.fallback_blur_images[idx].clone()
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let initial_cli_path = std::env::args().nth(1).map(|arg| {
        let raw_path = PathBuf::from(&arg);
        strip_windows_verbatim(fs::canonicalize(&raw_path).unwrap_or(raw_path))
    });

    // Single-instance guard: if Beats is already running, forward the file path
    // to the existing window and exit cleanly without opening a second window.
    let _instance_lock = match try_acquire_instance_lock() {
        InstanceLockOutcome::Primary(file) => Some(file),
        InstanceLockOutcome::Secondary => {
            enqueue_open_request(initial_cli_path.as_deref());
            return Ok(());
        }
        InstanceLockOutcome::Unavailable => None,
    };

    let window = BeatsWindow::new()?;
    if let Some((w, h, rgba)) = decode_app_icon_from_ico(APP_ICON_ICO) {
        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
        window.set_app_icon(slint::Image::from_rgba8(buf));
    }
    let engine = Rc::new(PlaybackEngine::new());
    let last_duration = Rc::new(Cell::new(0.0f64));
    let last_position = Rc::new(Cell::new(0.0f64));
    let dismissed_error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let library: Rc<RefCell<Library>> = Rc::new(RefCell::new(Library::default()));
    let runtime = Rc::new(RefCell::new(AppRuntime::new()));
    let prev_nav_before_search: Rc<RefCell<String>> = Rc::new(RefCell::new("home".to_owned()));
    let last_duplicate_groups: Rc<RefCell<Vec<DuplicateGroup>>> =
        Rc::new(RefCell::new(Vec::new()));

    // Load persisted state BEFORE first frame so the UI never flashes defaults.
    let app_state = Rc::new(RefCell::new(AppState::load()));
    apply_state_to_ui(&window, &app_state.borrow());
    if let Some(default_blur) = runtime.borrow().fallback_blur_images.first().cloned() {
        window.set_np_bg_image(default_blur);
    }

    let initial_music = app_state.borrow().music_folder.clone();
    let initial_lyrics = app_state.borrow().lyrics_folder.clone();
    refresh_music_folder(&window, &library, &runtime, &app_state, &engine, &initial_music);
    refresh_lyrics_folder(&window, &library, &runtime, &app_state, &initial_lyrics);
    load_playlists_for_state(&window, &library, &runtime, &app_state);
    refresh_recent_and_favourites(&window, &library, &runtime, &app_state);

    // Optional CLI argument (opened directly from Windows Explorer / default app association).
    // Music & lyrics folders and lrc_index are already loaded above, so lyrics auto-sync immediately.
    if let Some(path) = initial_cli_path {
        open_audio_file_in_player(&window, &engine, path, false);
    }

    // Theme toggle (Sidebar, Settings, and Now Playing)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        let rt = Rc::clone(&runtime);
        window.on_toggle_theme(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let dark = w.global::<Theme>().get_dark_mode();
            let mut s = state.borrow_mut();
            s.theme = if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            apply_active_palette(&w, &rt.borrow(), &s);
            save_state_or_banner(&w, &s);
        });
    }

    // Theme Style toggle (0 = Default, 1 = Liquid Glass, 2 = Album Art)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_theme_style_changed(move |style_idx| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let style = ThemeStyle::from_ui_index(style_idx);
            let theme = w.global::<Theme>();
            theme.set_theme_style_liquid_glass(style == ThemeStyle::LiquidGlass);
            theme.set_theme_style_album_art(style == ThemeStyle::AlbumArt);
            w.set_theme_style(style.to_ui_index());

            let mut s = state.borrow_mut();
            s.theme_style = style;
            save_state_or_banner(&w, &s);
        });
    }

    // Settings Spacing slider / presets (8..=64 px)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_settings_spacing_changed(move |px| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let clamped = px.clamp(MIN_SETTINGS_SPACING as i32, MAX_SETTINGS_SPACING as i32);
            w.set_settings_spacing(clamped);

            let mut s = state.borrow_mut();
            s.settings_spacing = clamped as u16;
            save_state_or_banner(&w, &s);
        });
    }

    // Background atmosphere effect (effect type, zoom toggle, intensity)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_atmosphere_changed(move |cfg| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let effect_mode = match cfg.effect {
                AtmosphereEffect::Smoke => AtmosphereEffectMode::Smoke,
                AtmosphereEffect::Snowfall => AtmosphereEffectMode::Snowfall,
                AtmosphereEffect::Fireflies => AtmosphereEffectMode::Fireflies,
                AtmosphereEffect::Starfield => AtmosphereEffectMode::Starfield,
                AtmosphereEffect::None => AtmosphereEffectMode::None,
            };
            let pct = (cfg.intensity * 100.0)
                .round()
                .clamp(MIN_ATMOSPHERE_INTENSITY_PCT as f32, MAX_ATMOSPHERE_INTENSITY_PCT as f32)
                as u16;
            let mut s = state.borrow_mut();
            s.atmosphere_effect = effect_mode;
            s.atmosphere_zoom_enabled = cfg.zoom_enabled;
            s.atmosphere_intensity_pct = pct;
            w.set_atmosphere(atmosphere_to_ui(&s));
            save_state_or_banner(&w, &s);
        });
    }

    // Songs view filter (0 = All, 1 = Has Lyrics, 2 = No Lyrics)
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_songs_filter_changed(move |mode| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let clamped = mode.clamp(0, 2);
            rt.borrow_mut().songs_filter = clamped;
            w.set_songs_filter(clamped);
            refresh_songs_list_and_grid(&w, &lib, &rt, &state);
        });
    }

    // Now Playing sparkle icon toggles lyrics layout between "cover" and "centre"
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_toggle_lyrics_layout(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let next_layout = {
                let mut s = state.borrow_mut();
                s.lyrics_layout = s.lyrics_layout.toggle();
                save_state_or_banner(&w, &s);
                s.lyrics_layout
            };
            w.set_lyrics_layout(next_layout.to_ui_index());
            if w.get_sync_following() {
                w.invoke_center_active_lyric();
            }
        });
    }

    // Accent: Match Album Art toggle
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        let rt = Rc::clone(&runtime);
        window.on_match_album_art_changed(move |enabled| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let theme = w.global::<Theme>();
            theme.set_match_album_art(enabled);
            w.set_match_album_art(enabled);

            let mut s = state.borrow_mut();
            s.accent_mode = if enabled {
                AccentMode::MatchAlbumArt
            } else {
                AccentMode::Fixed
            };
            apply_active_palette(&w, &rt.borrow(), &s);
            save_state_or_banner(&w, &s);
        });
    }

    // Accent: Fixed colour swatch (0..=5)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_accent_swatch_selected(move |index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let clamped = index.clamp(0, MAX_ACCENT_INDEX as i32);
            let theme = w.global::<Theme>();
            theme.set_match_album_art(false);
            theme.set_has_dynamic_accent(false);
            theme.set_fixed_accent_index(clamped);
            w.set_match_album_art(false);
            w.set_selected_swatch(clamped);

            let mut s = state.borrow_mut();
            s.accent_mode = AccentMode::Fixed;
            s.accent_fixed_index = clamped as u8;
            save_state_or_banner(&w, &s);
        });
    }

    // Now Playing background mode (0 = Blur cover, 1 = Colour gradient)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_now_playing_bg_changed(move |mode| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let bg = if mode == 1 {
                NowPlayingBackground::ColourGradient
            } else {
                NowPlayingBackground::BlurCover
            };
            let ui_mode = if bg == NowPlayingBackground::ColourGradient {
                1
            } else {
                0
            };
            w.set_now_playing_bg(ui_mode);

            let mut s = state.borrow_mut();
            s.now_playing_bg = bg;
            save_state_or_banner(&w, &s);
        });
    }

    // Lyrics font style (0..=5)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_lyrics_font_style_changed(move |style| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let clamped = style.clamp(0, MAX_FONT_STYLE_INDEX as i32);
            w.set_lyrics_font_style(clamped);

            let mut s = state.borrow_mut();
            s.lyrics_font_style = clamped as u8;
            save_state_or_banner(&w, &s);
        });
    }

    // Lyrics font size percent (80..=400)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_lyrics_font_percent_changed(move |pct| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let clamped = pct.clamp(MIN_FONT_PERCENT as i32, MAX_FONT_PERCENT as i32);
            w.set_lyrics_font_percent(clamped);

            let mut s = state.borrow_mut();
            s.lyrics_font_percent = clamped as u16;
            save_state_or_banner(&w, &s);
        });
    }

    // Lyrics line spacing percent (100..=250)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        window.on_lyrics_line_spacing_changed(move |pct| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let clamped =
                pct.clamp(MIN_LINE_SPACING_PERCENT as i32, MAX_LINE_SPACING_PERCENT as i32);
            w.set_lyrics_line_spacing(clamped);

            let mut s = state.borrow_mut();
            s.lyrics_line_spacing = clamped as u16;
            save_state_or_banner(&w, &s);
        });
    }

    // Settings: Find Duplicates (read-only until user confirms "Keep Best Ones")
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        let dup_cache = Rc::clone(&last_duplicate_groups);
        window.on_find_duplicates(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let folder = state.borrow().music_folder.clone();
            run_duplicate_scan_into_ui(&w, &folder, &dup_cache, "");
        });
    }

    // Settings: Confirm "Keep Best Ones" (deletes ONLY lower-quality extra copies)
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let eng = Rc::clone(&engine);
        let dup_cache = Rc::clone(&last_duplicate_groups);
        window.on_confirm_keep_best(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let groups = dup_cache.borrow().clone();
            if groups.is_empty() {
                return;
            }
            let result = delete_duplicate_extras(&groups);

            // If the currently playing file was deleted, stop playback cleanly.
            let active_deleted = rt.borrow().active_song_path.as_ref().is_some_and(|active| {
                result
                    .deleted_paths
                    .iter()
                    .any(|p| p == active || p.to_string_lossy().eq_ignore_ascii_case(&active.to_string_lossy()))
            });
            if active_deleted {
                eng.stop();
                rt.borrow_mut().active_song_path = None;
                rt.borrow_mut().last_lyric_idx = -1;
            }

            let folder = state.borrow().music_folder.clone();
            refresh_music_folder(&w, &lib, &rt, &state, &eng, &folder);
            let lyrics_folder = state.borrow().lyrics_folder.clone();
            refresh_lyrics_folder(&w, &lib, &rt, &state, &lyrics_folder);
            refresh_recent_and_favourites(&w, &lib, &rt, &state);
            refresh_playlist_models(&w, &lib, &rt, &state);

            let status = if result.failed_count > 0 {
                format!(
                    "Deleted {} extra duplicate copy/copies ({} failed). Kept the best copy in each group.",
                    result.deleted_count, result.failed_count
                )
            } else {
                format!(
                    "Deleted {} extra duplicate copy/copies. Kept the best copy in each group.",
                    result.deleted_count
                )
            };
            run_duplicate_scan_into_ui(&w, &folder, &dup_cache, &status);
        });
    }

    // Settings: Change / Rescan Music Folder
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let eng = Rc::clone(&engine);
        window.on_change_music_folder(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let current = state.borrow().music_folder.clone();
            let Some(picked) = pick_folder("Select Music Folder", &current) else {
                return;
            };

            let abs_path = absolute_display_path(&picked);
            {
                let mut s = state.borrow_mut();
                s.music_folder = abs_path.clone();
                save_state_or_banner(&w, &s);
            }
            w.set_music_folder(abs_path.clone().into());
            refresh_music_folder(&w, &lib, &rt, &state, &eng, &abs_path);
            let lyrics_folder = state.borrow().lyrics_folder.clone();
            refresh_lyrics_folder(&w, &lib, &rt, &state, &lyrics_folder);
            refresh_recent_and_favourites(&w, &lib, &rt, &state);
            refresh_playlist_models(&w, &lib, &rt, &state);
        });
    }

    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let eng = Rc::clone(&engine);
        window.on_rescan_music_folder(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let folder = state.borrow().music_folder.clone();
            refresh_music_folder(&w, &lib, &rt, &state, &eng, &folder);
            let lyrics_folder = state.borrow().lyrics_folder.clone();
            refresh_lyrics_folder(&w, &lib, &rt, &state, &lyrics_folder);
            refresh_recent_and_favourites(&w, &lib, &rt, &state);
            refresh_playlist_models(&w, &lib, &rt, &state);
        });
    }

    // Settings: Change / Rescan Lyrics Folder
    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        window.on_change_lyrics_folder(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let current = state.borrow().lyrics_folder.clone();
            let Some(picked) = pick_folder("Select Lyrics Folder", &current) else {
                return;
            };

            let abs_path = absolute_display_path(&picked);
            {
                let mut s = state.borrow_mut();
                s.lyrics_folder = abs_path.clone();
                save_state_or_banner(&w, &s);
            }
            w.set_lyrics_folder(abs_path.clone().into());
            refresh_lyrics_folder(&w, &lib, &rt, &state, &abs_path);
            load_playlists_for_state(&w, &lib, &rt, &state);
        });
    }

    {
        let weak = window.as_weak();
        let state = Rc::clone(&app_state);
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        window.on_rescan_lyrics_folder(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let folder = state.borrow().lyrics_folder.clone();
            refresh_lyrics_folder(&w, &lib, &rt, &state, &folder);
            load_playlists_for_state(&w, &lib, &rt, &state);
        });
    }

    // Play song from any list (replaces queue with the active screen's list order)
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let eng = Rc::clone(&engine);
        window.on_play_track(move |index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let nav = w.get_active_nav();
            let source = nav_to_play_source(nav.as_str());
            play_from_source(&lib, &rt, &eng, source, index);
        });
    }

    // Play song from an explicit source list (replaces queue with that list in screen order)
    {
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let eng = Rc::clone(&engine);
        window.on_play_track_from(move |source, index| {
            play_from_source(&lib, &rt, &eng, source.as_str(), index);
        });
    }

    // Play Library from Home
    {
        let lib = Rc::clone(&library);
        let eng = Rc::clone(&engine);
        window.on_play_library(move || {
            let borrowed = lib.borrow();
            if !borrowed.songs.is_empty() {
                eng.play_queue(build_queue(&borrowed.songs), 0);
            }
        });
    }

    // Open album detail
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_open_album(move |album_index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let borrowed = lib.borrow();
            if album_index < 0 {
                return;
            }
            let Some(album) = borrowed.albums.get(album_index as usize) else {
                return;
            };
            let album_indices = album.song_indices.clone();
            let s = state.borrow();
            let mut r = rt.borrow_mut();
            let rows = build_song_rows_for_indices(&borrowed.songs, &album_indices, &s, &mut r);
            let cover = r.resolve_cover_image(
                album.has_real_cover,
                &album.cover_cache_key,
                album.fallback_index,
            );
            r.selected_album_indices = album_indices;
            w.set_selected_album_title(album.title.as_str().into());
            w.set_selected_album_artist(album.artist.as_str().into());
            w.set_selected_album_cover(cover);
            w.set_selected_album_has_real_cover(album.has_real_cover);
            w.set_selected_album_songs(ModelRc::from(Rc::new(VecModel::from(rows))));
            w.set_active_nav("album-detail".into());
        });
    }

    // Open artist detail
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_open_artist(move |artist_index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let borrowed = lib.borrow();
            if artist_index < 0 {
                return;
            }
            let Some(artist) = borrowed.artists.get(artist_index as usize) else {
                return;
            };
            let artist_indices = artist.song_indices.clone();
            let s = state.borrow();
            let mut r = rt.borrow_mut();
            let rows = build_song_rows_for_indices(&borrowed.songs, &artist_indices, &s, &mut r);
            r.selected_artist_indices = artist_indices;
            w.set_selected_artist_name(artist.name.as_str().into());
            w.set_selected_artist_songs(ModelRc::from(Rc::new(VecModel::from(rows))));
            w.set_active_nav("artist-detail".into());
        });
    }

    // Open folder detail
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_open_folder(move |folder_index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let borrowed = lib.borrow();
            if folder_index < 0 {
                return;
            }
            let Some(folder) = borrowed.folders.get(folder_index as usize) else {
                return;
            };
            let folder_indices = folder.song_indices.clone();
            let s = state.borrow();
            let mut r = rt.borrow_mut();
            let rows = build_song_rows_for_indices(&borrowed.songs, &folder_indices, &s, &mut r);
            r.selected_folder_indices = folder_indices;
            w.set_selected_folder_name(folder.name.as_str().into());
            w.set_selected_folder_rel_path(folder.rel_path.as_str().into());
            w.set_selected_folder_songs(ModelRc::from(Rc::new(VecModel::from(rows))));
            w.set_active_nav("folder-detail".into());
        });
    }

    // Live sidebar search (remembers previous screen when cleared)
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        let prev_nav = Rc::clone(&prev_nav_before_search);
        window.on_search_changed(move |query| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let q = query.to_string();
            if q.trim().is_empty() {
                clear_search_models(&w, &mut rt.borrow_mut());
                w.set_search_active_tab(0);
                if w.get_active_nav().as_str() == "search" {
                    let target = prev_nav.borrow().clone();
                    let restore = if target.is_empty() || target == "search" {
                        "home"
                    } else {
                        target.as_str()
                    };
                    w.set_active_nav(restore.into());
                }
                return;
            }

            let current_nav = w.get_active_nav().to_string();
            if current_nav != "search" {
                *prev_nav.borrow_mut() = current_nav;
            }

            refresh_search_models(&w, &lib, &rt, &state, &q);
            w.set_active_nav("search".into());
        });
    }

    // Toggle favourite for currently playing song (bottom bar & Now Playing hearts)
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_toggle_favourite(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let Some(path) = rt.borrow().active_song_path.clone() else {
                return;
            };
            let path_str = path.to_string_lossy().into_owned();
            let new_fav = {
                let mut s = state.borrow_mut();
                let f = s.toggle_favourite(&path_str);
                save_state_or_banner(&w, &s);
                f
            };
            w.set_current_is_favourite(new_fav);
            refresh_all_song_models_favourites(&w, &lib, &rt, &state);
        });
    }

    // Toggle favourite for any song row
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_toggle_song_favourite(move |index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            if index < 0 {
                return;
            }
            let Some(path) = lib.borrow().songs.get(index as usize).map(|s| s.path.clone()) else {
                return;
            };
            let path_str = path.to_string_lossy().into_owned();
            let new_fav = {
                let mut s = state.borrow_mut();
                let f = s.toggle_favourite(&path_str);
                save_state_or_banner(&w, &s);
                f
            };
            if rt.borrow().active_song_path.as_ref() == Some(&path) {
                w.set_current_is_favourite(new_fav);
            }
            refresh_all_song_models_favourites(&w, &lib, &rt, &state);
        });
    }

    // Playlists callbacks
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        window.on_request_add_to_playlist(move |song_index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            if song_index < 0 {
                return;
            }
            let Some(song) = lib.borrow().songs.get(song_index as usize).cloned() else {
                return;
            };
            rt.borrow_mut().pending_playlist_song_path =
                Some(song.path.to_string_lossy().into_owned());
            w.set_playlist_picker_song_title(song.title.into());
            w.set_playlist_picker_open(true);
        });
    }

    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_pick_playlist_for_song(move |playlist_id| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let Some(song_path) = rt.borrow_mut().pending_playlist_song_path.take() else {
                w.set_playlist_picker_open(false);
                return;
            };
            if !can_mutate_playlists(&state.borrow()) {
                w.set_error_message("Lyrics folder is missing — playlists are read-only.".into());
                w.set_playlist_picker_open(false);
                return;
            }
            {
                let mut r = rt.borrow_mut();
                r.playlist_store.add_song(playlist_id.as_str(), &song_path);
            }
            persist_playlists(&w, &rt, &state);
            refresh_playlist_models(&w, &lib, &rt, &state);
            w.set_playlist_picker_open(false);
        });
    }

    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_select_playlist(move |id| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            rt.borrow_mut().selected_playlist_id = id.to_string();
            refresh_playlist_models(&w, &lib, &rt, &state);
        });
    }

    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_create_playlist(move |name| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            if !can_mutate_playlists(&state.borrow()) {
                w.set_error_message("Lyrics folder is missing — playlists are read-only.".into());
                return;
            }
            let created = rt.borrow_mut().playlist_store.create(name.as_str());
            if let Some(id) = created {
                rt.borrow_mut().selected_playlist_id = id;
                persist_playlists(&w, &rt, &state);
                refresh_playlist_models(&w, &lib, &rt, &state);
            }
        });
    }

    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_rename_playlist(move |id, new_name| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            if !can_mutate_playlists(&state.borrow()) {
                w.set_error_message("Lyrics folder is missing — playlists are read-only.".into());
                return;
            }
            if rt.borrow_mut().playlist_store.rename(id.as_str(), new_name.as_str()) {
                persist_playlists(&w, &rt, &state);
                refresh_playlist_models(&w, &lib, &rt, &state);
            }
        });
    }

    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_delete_playlist(move |id| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            if !can_mutate_playlists(&state.borrow()) {
                w.set_error_message("Lyrics folder is missing — playlists are read-only.".into());
                return;
            }
            if rt.borrow_mut().playlist_store.delete(id.as_str()) {
                let next_id = rt
                    .borrow()
                    .playlist_store
                    .playlists
                    .first()
                    .map(|p| p.id.clone())
                    .unwrap_or_default();
                rt.borrow_mut().selected_playlist_id = next_id;
                persist_playlists(&w, &rt, &state);
                refresh_playlist_models(&w, &lib, &rt, &state);
            }
        });
    }

    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_remove_song_from_playlist(move |pl_id, song_index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            if !can_mutate_playlists(&state.borrow()) {
                w.set_error_message("Lyrics folder is missing — playlists are read-only.".into());
                return;
            }
            if song_index < 0 {
                return;
            }
            let Some(path) = lib.borrow().songs.get(song_index as usize).map(|s| s.path.clone()) else {
                return;
            };
            if rt
                .borrow_mut()
                .playlist_store
                .remove_song(pl_id.as_str(), &path.to_string_lossy())
            {
                persist_playlists(&w, &rt, &state);
                refresh_playlist_models(&w, &lib, &rt, &state);
            }
        });
    }

    // Inline song + matching lyrics rename (double-click title block in Now Playing)
    {
        let weak = window.as_weak();
        let eng = Rc::clone(&engine);
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_rename_active_song(move |raw_name| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            rename_active_song_in_place(&w, &eng, &lib, &rt, &state, raw_name.as_str());
        });
    }

    // Lyrics editor & Import .lrc callbacks
    {
        let weak = window.as_weak();
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_edit_lyrics(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let lyrics_folder = state.borrow().lyrics_folder.clone();
            if lyrics_folder.is_empty() || !Path::new(&lyrics_folder).is_dir() {
                w.set_error_message(
                    "Set a valid Lyrics Folder in Settings before editing or saving .lrc files."
                        .into(),
                );
                return;
            }
            let Some(song_path) = rt.borrow().active_song_path.clone() else {
                w.set_error_message("Play a song first to edit its synced lyrics.".into());
                return;
            };

            let matched = find_matching_lrc(&song_path, &rt.borrow().lrc_index)
                .filter(|p| p.parent().is_some_and(|dir| dir == Path::new(&lyrics_folder)));
            let target = matched
                .clone()
                .unwrap_or_else(|| target_lrc_path(Path::new(&lyrics_folder), &song_path));
            let existing = matched
                .and_then(|p| fs::read_to_string(p).ok())
                .unwrap_or_default();
            let folder_name = Path::new(&lyrics_folder)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| lyrics_folder.clone());
            let file_name = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "song.lrc".to_owned());

            {
                let mut r = rt.borrow_mut();
                r.editor_target_path = Some(target);
                w.set_editor_song_title(r.active_song_title.as_str().into());
                w.set_editor_song_artist(r.active_song_artist.as_str().into());
            }
            w.set_editor_target_subtitle(
                format!("Target: {file_name} in {folder_name}").into(),
            );
            w.set_editor_text(existing.as_str().into());
            apply_validation_to_ui(&w, &existing);
            w.set_editor_open(true);
        });
    }

    {
        let weak = window.as_weak();
        window.on_editor_text_changed(move |text| {
            if let Some(w) = weak.upgrade() {
                apply_validation_to_ui(&w, text.as_str());
            }
        });
    }

    {
        let weak = window.as_weak();
        let pos = Rc::clone(&last_position);
        window.on_editor_insert_timestamp(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let stamp = format_lrc_timestamp(pos.get());
            let current = w.get_editor_text().to_string();
            let updated = if current.is_empty() || current.ends_with('\n') {
                format!("{current}{stamp} ")
            } else {
                format!("{current}\n{stamp} ")
            };
            w.set_editor_text(updated.as_str().into());
            apply_validation_to_ui(&w, &updated);
        });
    }

    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        let pos = Rc::clone(&last_position);
        window.on_editor_save(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let text = w.get_editor_text().to_string();
            let report = validate_lrc_text(&text);
            apply_validation_to_ui(&w, &text);
            if report.has_errors() {
                return;
            }
            let folder = state.borrow().lyrics_folder.clone();
            if folder.is_empty() || !Path::new(&folder).is_dir() {
                w.set_error_message(
                    "Set a valid Lyrics Folder in Settings before saving .lrc files.".into(),
                );
                return;
            }
            let folder_path = Path::new(&folder);
            let target = {
                let r = rt.borrow();
                if let Some(ref existing) = r.editor_target_path {
                    if existing.parent().is_some_and(|dir| dir == folder_path) {
                        existing.clone()
                    } else if let Some(ref song_path) = r.active_song_path {
                        find_matching_lrc(song_path, &r.lrc_index)
                            .filter(|p| p.parent().is_some_and(|dir| dir == folder_path))
                            .unwrap_or_else(|| target_lrc_path(folder_path, song_path))
                    } else {
                        w.set_error_message(
                            "Could not determine target .lrc file inside your Lyrics Folder."
                                .into(),
                        );
                        return;
                    }
                } else if let Some(ref song_path) = r.active_song_path {
                    find_matching_lrc(song_path, &r.lrc_index)
                        .filter(|p| p.parent().is_some_and(|dir| dir == folder_path))
                        .unwrap_or_else(|| target_lrc_path(folder_path, song_path))
                } else {
                    w.set_error_message(
                        "Play a song first to save its synced lyrics.".into(),
                    );
                    return;
                }
            };
            match save_lrc_with_backup(&target, &text) {
                Ok(_) => {
                    w.set_error_message("".into());
                    refresh_lyrics_folder(&w, &lib, &rt, &state, &folder);
                    let active_path = rt.borrow().active_song_path.clone();
                    if let Some(active_path) = active_path {
                        load_active_song_lyrics(&w, &rt, &active_path);
                        let now_pos = pos.get();
                        let next_idx = {
                            let r = rt.borrow();
                            active_line_index(
                                &r.parsed_lyrics.lines,
                                now_pos,
                                r.parsed_lyrics.offset_ms,
                            )
                            .map(|i| i as i32)
                            .unwrap_or(-1)
                        };
                        rt.borrow_mut().last_lyric_idx = next_idx;
                        w.set_active_lyric_index(next_idx);
                    }
                    w.set_sync_following(true);

                    // Close the modal and centre lyrics on the next event-loop tick so we do
                    // not destroy the LyricsEditorModal subtree inside its own clicked callback.
                    let deferred_weak = weak.clone();
                    Timer::single_shot(Duration::from_millis(0), move || {
                        if let Some(w) = deferred_weak.upgrade() {
                            w.set_editor_open(false);
                            w.set_sync_following(true);
                            w.invoke_center_active_lyric();
                        }
                    });
                }
                Err(err) => {
                    w.set_error_message(format!("Could not save lyrics: {err}").into());
                }
            }
        });
    }

    // Import .lrc: first pick target song from library, then choose .lrc file
    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let state = Rc::clone(&app_state);
        window.on_open_import_lyrics(move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let lyrics_folder = state.borrow().lyrics_folder.clone();
            if lyrics_folder.is_empty() || !Path::new(&lyrics_folder).is_dir() {
                w.set_error_message(
                    "Set a valid Lyrics Folder in Settings before importing .lrc files.".into(),
                );
                return;
            }
            let picker_songs: Vec<LyricPickerSong> = lib
                .borrow()
                .songs
                .iter()
                .enumerate()
                .map(|(i, s)| LyricPickerSong {
                    index: i as i32,
                    title: s.title.as_str().into(),
                    artist: s.artist.as_str().into(),
                })
                .collect();
            w.set_import_picker_songs(ModelRc::from(Rc::new(VecModel::from(picker_songs))));
            w.set_import_picker_open(true);
        });
    }

    {
        let weak = window.as_weak();
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        window.on_pick_import_song(move |song_index| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            w.set_import_picker_open(false);
            if song_index < 0 {
                return;
            }
            let Some(song) = lib.borrow().songs.get(song_index as usize).cloned() else {
                return;
            };
            let lyrics_folder = state.borrow().lyrics_folder.clone();
            if lyrics_folder.is_empty() || !Path::new(&lyrics_folder).is_dir() {
                w.set_error_message("Lyrics folder does not exist.".into());
                return;
            }

            let Some(src) = FileDialog::new()
                .set_title("Import .lrc Lyrics File")
                .add_filter("LRC Lyrics", &["lrc"])
                .pick_file()
            else {
                return;
            };

            let target = target_lrc_path(Path::new(&lyrics_folder), &song.path);
            match import_lrc_file(&src, &target) {
                Ok((imported_text, _, _)) => {
                    refresh_lyrics_folder(&w, &lib, &rt, &state, &lyrics_folder);
                    if rt.borrow().active_song_path.as_ref() == Some(&song.path) {
                        load_active_song_lyrics(&w, &rt, &song.path);
                    }
                    if w.get_editor_open() {
                        w.set_editor_text(imported_text.as_str().into());
                        apply_validation_to_ui(&w, &imported_text);
                    }
                }
                Err(err) => {
                    w.set_error_message(format!("Import failed: {err}").into());
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let rt = Rc::clone(&runtime);
        window.on_resync_lyrics(move || {
            if let Some(w) = weak.upgrade() {
                w.set_sync_following(true);
                rt.borrow_mut().last_lyric_idx = -1;
                w.invoke_center_active_lyric();
            }
        });
    }

    // Playback controls
    {
        let eng = Rc::clone(&engine);
        window.on_toggle_play_pause(move || eng.toggle_play_pause());
    }
    {
        let eng = Rc::clone(&engine);
        window.on_prev_track(move || eng.previous());
    }
    {
        let eng = Rc::clone(&engine);
        window.on_next_track(move || eng.next());
    }
    {
        let eng = Rc::clone(&engine);
        window.on_toggle_shuffle(move || eng.toggle_shuffle());
    }
    {
        let eng = Rc::clone(&engine);
        window.on_cycle_repeat(move || eng.cycle_repeat());
    }
    {
        let eng = Rc::clone(&engine);
        let dur = Rc::clone(&last_duration);
        window.on_seek_changed(move |ratio| {
            let total = dur.get();
            if total > 0.0 {
                eng.seek((ratio.clamp(0.0, 1.0) as f64) * total);
            }
        });
    }
    {
        let eng = Rc::clone(&engine);
        window.on_seek_to_time(move |secs| eng.seek(secs.max(0.0) as f64));
    }
    {
        let eng = Rc::clone(&engine);
        window.on_volume_changed(move |vol| eng.set_volume(vol));
    }
    {
        let eng = Rc::clone(&engine);
        window.on_toggle_mute(move || eng.toggle_mute());
    }
    {
        let weak = window.as_weak();
        let dismissed = Rc::clone(&dismissed_error);
        window.on_dismiss_error(move || {
            if let Some(w) = weak.upgrade() {
                let current = w.get_error_message().to_string();
                *dismissed.borrow_mut() = if current.is_empty() {
                    None
                } else {
                    Some(current)
                };
                w.set_error_message("".into());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_open_now_playing(move || {
            if let Some(w) = weak.upgrade() {
                w.set_active_nav("now-playing".into());
            }
        });
    }
    {
        let weak = window.as_weak();
        window.on_toggle_lyrics(move || {
            if let Some(w) = weak.upgrade() {
                let next = if w.get_active_nav().as_str() == "now-playing" {
                    "home"
                } else {
                    "now-playing"
                };
                w.set_active_nav(next.into());
            }
        });
    }

    let widget_mode = widget::WidgetMode::install(&window)?;

    // 5 Hz UI sync timer: playback state, track-change hooks (cover, palette, recents, auto-lyrics),
    // strict <= lyric highlighting, 3s external toast countdown, and responsive grid column count.
    let ui_timer = Timer::default();
    {
        let weak = window.as_weak();
        let eng = Rc::clone(&engine);
        let lib = Rc::clone(&library);
        let rt = Rc::clone(&runtime);
        let state = Rc::clone(&app_state);
        let dur_cell = Rc::clone(&last_duration);
        let pos_cell = Rc::clone(&last_position);
        let dismissed = Rc::clone(&dismissed_error);
        let widget_mode = Rc::clone(&widget_mode);

        ui_timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
            let Some(w) = weak.upgrade() else {
                return;
            };

            // Check for single-instance handoff requests (another file double-clicked in Explorer).
            if let Some(req_path) = poll_open_requests() {
                widget_mode.close(&w);
                w.window().set_minimized(false);
                let _ = w.show();
                focus_existing_window();
                if let Some(audio_path) = req_path {
                    open_audio_file_in_player(&w, &eng, audio_path, true);
                }
            }

            // Responsive uniform grid columns when window is resized.
            let scale = w.window().scale_factor().max(0.5);
            let logical_w = (w.window().size().width as f32) / scale;
            let content_w = (logical_w - 216.0 - 56.0).max(320.0);
            let desired_cols = compute_grid_columns(content_w);
            if desired_cols != rt.borrow().current_grid_cols {
                rt.borrow_mut().current_grid_cols = desired_cols;
                w.set_grid_cols(desired_cols as i32);
                rebuild_grid_models(&w, &lib, &rt, &state);
            }

            let snap = eng.snapshot();
            dur_cell.set(snap.duration_secs);
            pos_cell.set(snap.position_secs);

            if let Some(track) = snap.current_track {
                let track_changed = {
                    rt.borrow().active_song_path.as_ref() != Some(&track.path)
                };

                if track_changed {
                    on_track_started(&w, &lib, &rt, &state, &track);
                }

                // Strict <= lyric sync update
                let next_idx = {
                    let r = rt.borrow();
                    active_line_index(
                        &r.parsed_lyrics.lines,
                        snap.position_secs,
                        r.parsed_lyrics.offset_ms,
                    )
                    .map(|i| i as i32)
                    .unwrap_or(-1)
                };
                if next_idx != rt.borrow().last_lyric_idx {
                    rt.borrow_mut().last_lyric_idx = next_idx;
                    w.set_active_lyric_index(next_idx);
                    if w.get_sync_following() && w.get_active_nav().as_str() == "now-playing" {
                        w.invoke_center_active_lyric();
                    }
                }
            } else {
                {
                    let mut r = rt.borrow_mut();
                    r.active_song_path = None;
                    r.last_lyric_idx = -1;
                }
                w.set_current_title("".into());
                w.set_current_artist("".into());
                w.set_current_album("".into());
                w.set_has_current_cover(false);
                w.set_current_has_real_cover(false);
            }

            // External file toast auto-dismiss after ~3 seconds
            {
                let mut r = rt.borrow_mut();
                if r.external_toast_ticks > 0 {
                    r.external_toast_ticks -= 1;
                    if r.external_toast_ticks == 0 {
                        w.set_show_external_toast(false);
                    }
                }
            }

            w.set_is_playing(snap.status == PlaybackStatus::Playing);
            w.set_shuffle_on(snap.shuffle);
            w.set_repeat_mode(match snap.repeat {
                RepeatMode::Off => 0,
                RepeatMode::All => 1,
                RepeatMode::One => 2,
            });
            w.set_volume(snap.volume);
            w.set_muted(snap.muted);

            let progress = if snap.duration_secs > 0.0 {
                (snap.position_secs / snap.duration_secs).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            w.set_progress(progress);
            w.set_elapsed_text(format_time(snap.position_secs).into());
            w.set_total_text(format_time(snap.duration_secs).into());

            match snap.last_error {
                Some(err) => {
                    if dismissed.borrow().as_deref() != Some(err.as_str()) {
                        *dismissed.borrow_mut() = None;
                        w.set_error_message(err.into());
                    }
                }
                None => {
                    *dismissed.borrow_mut() = None;
                }
            }

            // Keep the floating widget in step with the main window.
            widget_mode.sync(&w);
        });
    }

    window.run()
}

fn on_track_started(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
    track: &TrackInfo,
) {
    let lib_song = library
        .borrow()
        .songs
        .iter()
        .find(|s| s.path == track.path)
        .cloned();

    let (title, artist, album, has_real, cache_key, fb_idx) = match lib_song {
        Some(ref s) => (
            s.title.clone(),
            s.artist.clone(),
            s.album.clone(),
            s.has_real_cover,
            s.cover_cache_key.clone(),
            s.fallback_index,
        ),
        None => {
            let t = decode_html_entities(&track.title);
            let a = decode_html_entities(&track.artist);
            let fb = fallback_index_for_album("Unknown Album", &a);
            // Resolve art for external files outside the library using (a) embedded,
            // (b) same-stem image, (c) same-folder image only (music_root = None).
            let resolved = {
                let cache_dir = runtime.borrow().cover_cache_dir.clone();
                cache_dir.map(|dir| {
                    let mut dir_cache = DirImageCache::new();
                    resolve_and_cache_song_cover(&track.path, None, &dir, &mut dir_cache)
                })
            };
            match resolved {
                Some(res) if res.has_real_cover => {
                    (t, a, "Unknown Album".to_owned(), true, res.cache_key, fb)
                }
                _ => (t, a, "Unknown Album".to_owned(), false, String::new(), fb),
            }
        }
    };

    let (cover_img, blur_bg_img, palette) = {
        let mut r = runtime.borrow_mut();
        let img = r.resolve_cover_image(has_real, &cache_key, fb_idx);
        let raw_thumb = if has_real {
            r.cover_cache_dir
                .as_deref()
                .and_then(|dir| load_cached_thumbnail_rgba(dir, &cache_key))
        } else {
            None
        };
        let pal = raw_thumb
            .as_deref()
            .map(extract_cover_palette)
            .unwrap_or_else(|| r.fallback_covers.palette(fb_idx));
        let blur_img =
            r.resolve_blurred_bg_image(has_real, &cache_key, fb_idx, raw_thumb.as_deref());

        r.active_song_path = Some(track.path.clone());
        r.active_song_title = title.clone();
        r.active_song_artist = artist.clone();
        r.active_song_album = album.clone();
        r.active_has_real_cover = has_real;
        r.active_palette = pal;
        r.last_lyric_idx = -1;
        if track.external_file {
            r.external_toast_ticks = 15; // 15 * 200ms = 3.0s
        }
        (img, blur_img, pal)
    };

    window.set_current_title(title.into());
    window.set_current_artist(artist.into());
    window.set_current_album(album.into());
    window.set_current_cover(cover_img);
    window.set_np_bg_image(blur_bg_img);
    window.set_has_current_cover(true);
    window.set_current_has_real_cover(has_real);
    window.set_show_external_toast(track.external_file);

    let path_str = track.path.to_string_lossy().into_owned();
    let is_fav = {
        let mut s = state.borrow_mut();
        if !track.external_file {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            s.record_recent(&path_str, now);
            save_state_or_banner(window, &s);
        }
        s.is_favourite(&path_str)
    };
    window.set_current_is_favourite(is_fav);

    let _ = palette;
    apply_active_palette(window, &runtime.borrow(), &state.borrow());

    // Auto-match lyrics immediately on every play (including first play after startup)
    load_active_song_lyrics(window, runtime, &track.path);
    refresh_recent_and_favourites(window, library, runtime, state);
}

fn apply_active_palette(window: &BeatsWindow, runtime: &AppRuntime, state: &AppState) {
    let dark = state.theme == ThemeMode::Dark;
    let pal = runtime.active_palette;

    if dark {
        window.set_np_bg_start(rgb_to_color(pal.bg_dark_start));
        window.set_np_bg_end(rgb_to_color(pal.bg_dark_end));
    } else {
        window.set_np_bg_start(rgb_to_color(pal.bg_light_start));
        window.set_np_bg_end(rgb_to_color(pal.bg_light_end));
    }

    let theme = window.global::<Theme>();
    // Match Album Art: real cover => readability-adjusted dominant accent;
    // no real cover => default teal (dark) / sky blue (light).
    if state.accent_mode == AccentMode::MatchAlbumArt && runtime.active_has_real_cover {
        let base = if dark {
            pal.accent_dark
        } else {
            pal.accent_light
        };
        let hover = lighten_rgb(base, if dark { 0.06 } else { -0.05 });
        let soft = if dark {
            Color::from_argb_u8(48, base.r, base.g, base.b)
        } else {
            Color::from_argb_u8(34, base.r, base.g, base.b)
        };
        theme.set_dynamic_accent(rgb_to_color(base));
        theme.set_dynamic_accent_hover(rgb_to_color(hover));
        theme.set_dynamic_accent_soft(soft);
        theme.set_has_dynamic_accent(true);
    } else {
        theme.set_has_dynamic_accent(false);
    }
}

fn load_active_song_lyrics(
    window: &BeatsWindow,
    runtime: &Rc<RefCell<AppRuntime>>,
    song_path: &Path,
) {
    let matched = find_matching_lrc(song_path, &runtime.borrow().lrc_index);
    let parsed = matched
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|raw| parse_lrc(&raw))
        .unwrap_or_default();

    let ui_lines: Vec<LyricLineItem> = parsed
        .lines
        .iter()
        .enumerate()
        .map(|(i, line)| LyricLineItem {
            index: i as i32,
            time_secs: line.time_secs as f32,
            text: line.text.as_str().into(),
        })
        .collect();

    runtime.borrow_mut().parsed_lyrics = parsed;
    runtime.borrow_mut().last_lyric_idx = -1;
    window.set_lyrics_lines(ModelRc::from(Rc::new(VecModel::from(ui_lines))));
    window.set_active_lyric_index(-1);
    window.set_sync_following(true);
}

fn apply_validation_to_ui(window: &BeatsWindow, text: &str) {
    let report = validate_lrc_text(text);
    let warnings: Vec<SharedString> = report
        .warnings
        .iter()
        .map(|w| format!("Line {}: {}", w.line_number, w.message).into())
        .collect();
    let errors: Vec<SharedString> = report
        .errors
        .iter()
        .map(|e| format!("Line {}: {}", e.line_number, e.message).into())
        .collect();
    window.set_editor_warnings(ModelRc::from(Rc::new(VecModel::from(warnings))));
    window.set_editor_errors(ModelRc::from(Rc::new(VecModel::from(errors))));
}

fn apply_state_to_ui(window: &BeatsWindow, state: &AppState) {
    let dark_mode = state.theme == ThemeMode::Dark;
    let match_art = state.accent_mode == AccentMode::MatchAlbumArt;
    let fixed_index = state.accent_fixed_index.min(MAX_ACCENT_INDEX) as i32;

    let theme = window.global::<Theme>();
    theme.set_dark_mode(dark_mode);
    theme.set_theme_style_liquid_glass(state.theme_style == ThemeStyle::LiquidGlass);
    theme.set_theme_style_album_art(state.theme_style == ThemeStyle::AlbumArt);
    theme.set_match_album_art(match_art);
    theme.set_has_dynamic_accent(false);
    theme.set_fixed_accent_index(fixed_index);
    window.invoke_sync_palette();

    window.set_theme_style(state.theme_style.to_ui_index());
    window.set_match_album_art(match_art);
    window.set_selected_swatch(fixed_index);
    window.set_now_playing_bg(match state.now_playing_bg {
        NowPlayingBackground::BlurCover => 0,
        NowPlayingBackground::ColourGradient => 1,
    });
    window.set_lyrics_layout(state.lyrics_layout.to_ui_index());
    window.set_lyrics_font_style(state.lyrics_font_style.min(MAX_FONT_STYLE_INDEX) as i32);
    window.set_lyrics_font_percent(
        state
            .lyrics_font_percent
            .clamp(MIN_FONT_PERCENT, MAX_FONT_PERCENT) as i32,
    );
    window.set_lyrics_line_spacing(
        state
            .lyrics_line_spacing
            .clamp(MIN_LINE_SPACING_PERCENT, MAX_LINE_SPACING_PERCENT) as i32,
    );
    window.set_settings_spacing(
        state
            .settings_spacing
            .clamp(MIN_SETTINGS_SPACING, MAX_SETTINGS_SPACING) as i32,
    );
    window.set_atmosphere(atmosphere_to_ui(state));
    window.set_music_folder(state.music_folder.as_str().into());
    window.set_lyrics_folder(state.lyrics_folder.as_str().into());
}

fn refresh_music_folder(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
    engine: &Rc<PlaybackEngine>,
    folder: &str,
) {
    if folder.is_empty() {
        *library.borrow_mut() = Library::default();
        runtime.borrow_mut().thumb_cache.clear();
        runtime.borrow_mut().blurred_bg_cache.clear();
        window.set_music_folder_missing(false);
        window.set_music_count(0);
        window.set_song_count(0);
        window.set_album_count(0);
        window.set_scanned_files(0);
        window.set_unreadable_count(0);
        window.set_no_tag_count(0);
        window.set_empty_title_count(0);
        window.set_real_cover_count(0);
        window.set_fallback_cover_count(0);
        window.set_cover_error_count(0);
        window.set_unreadable_paths(ModelRc::from(Rc::new(VecModel::<SharedString>::default())));
        clear_library_models(window, &mut runtime.borrow_mut());
        return;
    }

    let cache_dir = runtime.borrow().cover_cache_dir.clone();
    let scanned = Library::scan_with_covers(Path::new(folder), cache_dir.as_deref());
    if !scanned.exists {
        window.set_music_folder_missing(true);
        return;
    }

    eprintln!(
        "Beats scan: scanned={}, readable={}, open/read_errors={}, no_tag={}, empty_title={}, real_covers={}, fallback_covers={}, cover_errors={}",
        scanned.scanned_files,
        scanned.songs.len(),
        scanned.unreadable_count,
        scanned.no_tag_count,
        scanned.empty_title_count,
        scanned.real_cover_count,
        scanned.fallback_cover_count,
        scanned.cover_error_count
    );

    let bad_paths: Vec<SharedString> = scanned
        .unreadable_paths
        .iter()
        .map(|p| p.as_str().into())
        .collect();

    window.set_music_folder_missing(false);
    window.set_music_count(scanned.songs.len() as i32);
    window.set_song_count(scanned.songs.len() as i32);
    window.set_album_count(scanned.albums.len() as i32);
    window.set_scanned_files(scanned.scanned_files as i32);
    window.set_unreadable_count(scanned.unreadable_count as i32);
    window.set_no_tag_count(scanned.no_tag_count as i32);
    window.set_empty_title_count(scanned.empty_title_count as i32);
    window.set_real_cover_count(scanned.real_cover_count as i32);
    window.set_fallback_cover_count(scanned.fallback_cover_count as i32);
    window.set_cover_error_count(scanned.cover_error_count as i32);
    window.set_unreadable_paths(ModelRc::from(Rc::new(VecModel::from(bad_paths))));

    let s = state.borrow();
    let mut rt = runtime.borrow_mut();

    let artist_rows: Vec<ArtistRowItem> = scanned
        .artists
        .iter()
        .enumerate()
        .map(|(idx, artist)| ArtistRowItem {
            index: idx as i32,
            name: artist.name.as_str().into(),
            song_count: artist.song_indices.len() as i32,
        })
        .collect();
    let home_albums: Vec<AlbumCardData> = scanned
        .albums
        .iter()
        .take(12)
        .enumerate()
        .map(|(idx, album)| AlbumCardData {
            id: idx as i32,
            title: album.title.as_str().into(),
            artist: album.artist.as_str().into(),
            cover: rt.resolve_cover_image(
                album.has_real_cover,
                &album.cover_cache_key,
                album.fallback_index,
            ),
            has_cover: true,
        })
        .collect();

    let cols = rt.current_grid_cols;
    let album_rows = build_album_rows_n(&scanned, cols, &mut rt);
    let filtered_indices = filter_song_indices(&scanned.songs, rt.songs_filter, &rt.lrc_index);
    let filtered_song_rows =
        build_song_rows_for_indices(&scanned.songs, &filtered_indices, &s, &mut rt);
    let song_grid_rows = build_song_grid_rows_n(&filtered_song_rows, cols);
    rt.songs_visible_indices = filtered_indices;
    let should_seed_queue = rt.active_song_path.is_none();

    window.set_songs_rows(ModelRc::from(Rc::new(VecModel::from(filtered_song_rows))));
    window.set_songs_grid_rows(ModelRc::from(Rc::new(VecModel::from(song_grid_rows))));
    window.set_album_rows(ModelRc::from(Rc::new(VecModel::from(album_rows))));
    window.set_artist_rows(ModelRc::from(Rc::new(VecModel::from(artist_rows))));
    window.set_albums(ModelRc::from(Rc::new(VecModel::from(home_albums))));

    drop(rt);
    drop(s);

    if should_seed_queue {
        engine.set_queue(build_queue(&scanned.songs));
    }
    *library.borrow_mut() = scanned;

    let current_query = window.get_search_query().to_string();
    if !current_query.trim().is_empty() {
        refresh_search_models(window, library, runtime, state, &current_query);
    }
}

fn rebuild_grid_models(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
) {
    let borrowed = library.borrow();
    if borrowed.songs.is_empty() && borrowed.albums.is_empty() {
        return;
    }
    let s = state.borrow();
    let mut rt = runtime.borrow_mut();
    let cols = rt.current_grid_cols;

    let album_rows = build_album_rows_n(&borrowed, cols, &mut rt);
    let filtered_indices = filter_song_indices(&borrowed.songs, rt.songs_filter, &rt.lrc_index);
    let filtered_song_rows =
        build_song_rows_for_indices(&borrowed.songs, &filtered_indices, &s, &mut rt);
    let song_grid_rows = build_song_grid_rows_n(&filtered_song_rows, cols);
    rt.songs_visible_indices = filtered_indices;

    window.set_songs_grid_rows(ModelRc::from(Rc::new(VecModel::from(song_grid_rows))));
    window.set_album_rows(ModelRc::from(Rc::new(VecModel::from(album_rows))));

    if !rt.search_album_indices.is_empty() {
        let search_album_indices = rt.search_album_indices.clone();
        let search_album_rows =
            build_album_rows_for_indices(&borrowed, &search_album_indices, cols, &mut rt);
        window.set_search_album_rows(ModelRc::from(Rc::new(VecModel::from(search_album_rows))));
    }
}

fn refresh_lyrics_folder(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
    folder: &str,
) {
    if folder.is_empty() {
        runtime.borrow_mut().lrc_index.clear();
        window.set_lyrics_folder_missing(false);
        window.set_lyrics_count(0);
        window.set_lyrics_matched_count(0);
        window.set_playlists_lyrics_unset(true);
        window.set_songs_with_lyrics(ModelRc::from(Rc::new(VecModel::<SongLyricItem>::default())));
        refresh_songs_list_and_grid(window, library, runtime, state);
        return;
    }

    let result = scan_lyrics_folder(Path::new(folder));
    if !result.exists {
        window.set_lyrics_folder_missing(true);
        window.set_playlists_lyrics_unset(false);
        return;
    }

    let index = index_lyrics_folder(Path::new(folder));
    let mut matched_items = Vec::new();
    for song in &library.borrow().songs {
        if let Some(lrc_path) = find_matching_lrc(&song.path, &index) {
            let lrc_name = lrc_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            matched_items.push(SongLyricItem {
                title: song.title.as_str().into(),
                artist: song.artist.as_str().into(),
                lrc_name: lrc_name.into(),
            });
        }
    }

    runtime.borrow_mut().lrc_index = index;
    window.set_lyrics_folder_missing(false);
    window.set_playlists_lyrics_unset(false);
    window.set_lyrics_count(result.count as i32);
    window.set_lyrics_matched_count(matched_items.len() as i32);
    window.set_songs_with_lyrics(ModelRc::from(Rc::new(VecModel::from(matched_items))));
    refresh_songs_list_and_grid(window, library, runtime, state);
}

fn refresh_songs_with_lyrics_model(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
) {
    let rt = runtime.borrow();
    let mut matched_items = Vec::new();
    for song in &library.borrow().songs {
        if let Some(lrc_path) = find_matching_lrc(&song.path, &rt.lrc_index) {
            let lrc_name = lrc_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            matched_items.push(SongLyricItem {
                title: song.title.as_str().into(),
                artist: song.artist.as_str().into(),
                lrc_name: lrc_name.into(),
            });
        }
    }
    window.set_lyrics_matched_count(matched_items.len() as i32);
    window.set_songs_with_lyrics(ModelRc::from(Rc::new(VecModel::from(matched_items))));
}

fn rename_active_song_in_place(
    window: &BeatsWindow,
    engine: &Rc<PlaybackEngine>,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
    raw_name: &str,
) {
    let clean_name = match rename::validate_song_name(raw_name) {
        Ok(name) => name,
        Err(msg) => {
            window.set_error_message(msg.into());
            return;
        }
    };

    let (old_path, current_title, matched_lrc) = {
        let rt = runtime.borrow();
        let Some(path) = rt.active_song_path.clone() else {
            window.set_error_message("Play a song first to rename it.".into());
            return;
        };
        let matched = find_matching_lrc(&path, &rt.lrc_index);
        (path, rt.active_song_title.clone(), matched)
    };

    let old_stem = old_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if clean_name == old_stem && clean_name == current_title {
        return;
    }

    // Release the OS file handle on Windows before attempting to rename the playing song.
    let released = engine.release_for_rename();
    if let Some(ref track) = released.track {
        if !rename::is_same_path_case_insensitive(&track.path, &old_path) {
            engine.restore_after_rename(
                track.path.clone(),
                track.clone(),
                released.position_secs,
                released.was_playing,
            );
            window.set_error_message("Active track changed before rename could finish.".into());
            return;
        }
    }

    match rename::rename_song_and_lyrics(&old_path, matched_lrc.as_deref(), &clean_name) {
        Ok(outcome) => {
            let old_str = old_path.to_string_lossy().into_owned();
            let new_str = outcome.new_audio_path.to_string_lossy().into_owned();

            // Update in-memory Library record in place so existing row index maps remain valid.
            {
                let mut lib = library.borrow_mut();
                for song in &mut lib.songs {
                    if rename::is_same_path_case_insensitive(&song.path, &old_path) {
                        song.path = outcome.new_audio_path.clone();
                        song.title = outcome.new_title.clone();
                    }
                }
            }

            // Update runtime state and lyrics index without resetting live synced lyrics.
            let playlists_changed = {
                let mut rt = runtime.borrow_mut();
                rt.active_song_path = Some(outcome.new_audio_path.clone());
                rt.active_song_title = outcome.new_title.clone();
                if outcome.lrc_renamed {
                    if let (Some(old_lrc), Some(new_lrc)) =
                        (matched_lrc.as_ref(), outcome.new_lrc_path.as_ref())
                    {
                        if let Some(old_lrc_stem) = old_lrc.file_stem().and_then(|s| s.to_str()) {
                            let old_key = normalize_stem(old_lrc_stem);
                            if rt
                                .lrc_index
                                .get(&old_key)
                                .is_some_and(|p| rename::is_same_path_case_insensitive(p, old_lrc))
                            {
                                rt.lrc_index.remove(&old_key);
                            }
                        }
                        if let Some(new_lrc_stem) = new_lrc.file_stem().and_then(|s| s.to_str()) {
                            rt.lrc_index
                                .insert(normalize_stem(new_lrc_stem), new_lrc.clone());
                        }
                    }
                }
                rt.playlist_store.replace_song_path(&old_str, &new_str)
            };

            let state_changed = {
                let mut s = state.borrow_mut();
                s.replace_song_path(&old_str, &new_str)
            };
            if state_changed {
                save_state_or_banner(window, &state.borrow());
            }
            if playlists_changed {
                persist_playlists(window, runtime, state);
            }

            // Resume playback smoothly at the saved timestamp with the renamed track info.
            if let Some(mut new_track) = released.track {
                new_track.path = outcome.new_audio_path.clone();
                new_track.title = outcome.new_title.clone();
                engine.restore_after_rename(
                    old_path,
                    new_track,
                    released.position_secs,
                    released.was_playing,
                );
            } else {
                engine.update_queue_track(
                    old_path,
                    outcome.new_audio_path,
                    outcome.new_title.clone(),
                );
            }

            window.set_current_title(outcome.new_title.as_str().into());
            if let Some(warn) = outcome.tag_warning {
                window.set_error_message(
                    format!("Song renamed, but embedded title tag could not be updated: {warn}")
                        .into(),
                );
            } else {
                window.set_error_message("".into());
            }

            refresh_all_song_models_favourites(window, library, runtime, state);
            rebuild_grid_models(window, library, runtime, state);
            refresh_songs_with_lyrics_model(window, library, runtime);
        }
        Err(msg) => {
            if let Some(orig_track) = released.track {
                engine.restore_after_rename(
                    old_path,
                    orig_track,
                    released.position_secs,
                    released.was_playing,
                );
            }
            window.set_error_message(msg.into());
        }
    }
}

fn can_mutate_playlists(state: &AppState) -> bool {
    state.lyrics_folder.is_empty() || Path::new(&state.lyrics_folder).is_dir()
}

fn load_playlists_for_state(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
) {
    let lyrics_folder = state.borrow().lyrics_folder.clone();
    let loaded = if !lyrics_folder.is_empty() && Path::new(&lyrics_folder).is_dir() {
        PlaylistStore::load_from_folder(Path::new(&lyrics_folder)).unwrap_or_else(|| {
            PlaylistStore {
                version: playlists::PLAYLISTS_VERSION,
                playlists: state.borrow().playlists.clone(),
            }
        })
    } else {
        PlaylistStore {
            version: playlists::PLAYLISTS_VERSION,
            playlists: state.borrow().playlists.clone(),
        }
    };

    let first_id = loaded.playlists.first().map(|p| p.id.clone()).unwrap_or_default();
    {
        let mut r = runtime.borrow_mut();
        r.playlist_store = loaded;
        if r.selected_playlist_id.is_empty()
            || !r
                .playlist_store
                .playlists
                .iter()
                .any(|p| p.id == r.selected_playlist_id)
        {
            r.selected_playlist_id = first_id;
        }
    }

    refresh_playlist_models(window, library, runtime, state);
}

fn persist_playlists(
    window: &BeatsWindow,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
) {
    let store = runtime.borrow().playlist_store.clone();
    let lyrics_folder = {
        let mut s = state.borrow_mut();
        s.playlists = store.playlists.clone();
        save_state_or_banner(window, &s);
        s.lyrics_folder.clone()
    };

    if !lyrics_folder.is_empty() && Path::new(&lyrics_folder).is_dir() {
        if let Err(err) = store.save_to_folder(Path::new(&lyrics_folder)) {
            window.set_error_message(format!("Could not save beats-playlists.json: {err}").into());
        }
    }
}

fn refresh_playlist_models(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
) {
    let borrowed = library.borrow();
    let s = state.borrow();
    let mut rt = runtime.borrow_mut();

    let summaries: Vec<PlaylistSummaryItem> = rt
        .playlist_store
        .playlists
        .iter()
        .map(|pl| PlaylistSummaryItem {
            id: pl.id.as_str().into(),
            name: pl.name.as_str().into(),
            song_count: pl.song_paths.len() as i32,
        })
        .collect();

    let selected_id = rt.selected_playlist_id.clone();
    let selected_pl = rt
        .playlist_store
        .playlists
        .iter()
        .find(|p| p.id == selected_id)
        .cloned();

    let (sel_name, sel_indices) = match selected_pl {
        Some(pl) => {
            let indices: Vec<usize> = pl
                .song_paths
                .iter()
                .filter_map(|p| {
                    borrowed
                        .songs
                        .iter()
                        .position(|song| song.path.to_string_lossy().eq_ignore_ascii_case(p))
                })
                .collect();
            (pl.name, indices)
        }
        None => (String::new(), Vec::new()),
    };

    let sel_rows = build_song_rows_for_indices(&borrowed.songs, &sel_indices, &s, &mut rt);
    rt.selected_playlist_indices = sel_indices;

    window.set_playlists(ModelRc::from(Rc::new(VecModel::from(summaries))));
    window.set_selected_playlist_id(selected_id.into());
    window.set_selected_playlist_name(sel_name.into());
    window.set_selected_playlist_songs(ModelRc::from(Rc::new(VecModel::from(sel_rows))));
}

fn refresh_recent_and_favourites(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
) {
    let borrowed = library.borrow();
    let s = state.borrow();
    let mut rt = runtime.borrow_mut();

    let recent_indices: Vec<usize> = s
        .recently_played
        .iter()
        .filter_map(|entry| {
            borrowed
                .songs
                .iter()
                .position(|song| song.path.to_string_lossy().eq_ignore_ascii_case(&entry.path))
        })
        .collect();
    let fav_indices: Vec<usize> = s
        .favourites
        .iter()
        .filter_map(|path| {
            borrowed
                .songs
                .iter()
                .position(|song| song.path.to_string_lossy().eq_ignore_ascii_case(path))
        })
        .collect();

    let home_recent_indices: Vec<usize> = recent_indices.iter().take(12).copied().collect();
    let home_fav_indices: Vec<usize> = fav_indices.iter().take(12).copied().collect();

    let recent_rows = build_song_rows_for_indices(&borrowed.songs, &recent_indices, &s, &mut rt);
    let fav_rows = build_song_rows_for_indices(&borrowed.songs, &fav_indices, &s, &mut rt);

    let recent_cards: Vec<TrackCardData> = home_recent_indices
        .iter()
        .filter_map(|&idx| borrowed.songs.get(idx).map(|song| song_to_card(idx, song, &s, &mut rt)))
        .collect();
    let fav_cards: Vec<TrackCardData> = home_fav_indices
        .iter()
        .filter_map(|&idx| borrowed.songs.get(idx).map(|song| song_to_card(idx, song, &s, &mut rt)))
        .collect();

    rt.recent_indices = recent_indices;
    rt.favourite_indices = fav_indices;
    rt.home_recent_indices = home_recent_indices;
    rt.home_favourite_indices = home_fav_indices;

    window.set_recent_rows(ModelRc::from(Rc::new(VecModel::from(recent_rows))));
    window.set_favourite_rows(ModelRc::from(Rc::new(VecModel::from(fav_rows))));
    window.set_recently_played_cards(ModelRc::from(Rc::new(VecModel::from(recent_cards))));
    window.set_favourite_cards(ModelRc::from(Rc::new(VecModel::from(fav_cards))));

    drop(rt);
    drop(s);
    drop(borrowed);

    let q = window.get_search_query().to_string();
    if !q.trim().is_empty() {
        refresh_search_models(window, library, runtime, state, &q);
    }
}

fn refresh_all_song_models_favourites(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
) {
    {
        let borrowed = library.borrow();
        let s = state.borrow();
        let mut rt = runtime.borrow_mut();

        let filtered_indices = filter_song_indices(&borrowed.songs, rt.songs_filter, &rt.lrc_index);
        let filtered = build_song_rows_for_indices(&borrowed.songs, &filtered_indices, &s, &mut rt);
        rt.songs_visible_indices = filtered_indices;
        window.set_songs_rows(ModelRc::from(Rc::new(VecModel::from(filtered))));

        if !rt.selected_album_indices.is_empty() {
            let album_indices = rt.selected_album_indices.clone();
            let album_rows = build_song_rows_for_indices(&borrowed.songs, &album_indices, &s, &mut rt);
            window.set_selected_album_songs(ModelRc::from(Rc::new(VecModel::from(album_rows))));
        }
        if !rt.selected_artist_indices.is_empty() {
            let artist_indices = rt.selected_artist_indices.clone();
            let artist_rows =
                build_song_rows_for_indices(&borrowed.songs, &artist_indices, &s, &mut rt);
            window.set_selected_artist_songs(ModelRc::from(Rc::new(VecModel::from(artist_rows))));
        }
        if !rt.selected_folder_indices.is_empty() {
            let folder_indices = rt.selected_folder_indices.clone();
            let folder_rows =
                build_song_rows_for_indices(&borrowed.songs, &folder_indices, &s, &mut rt);
            window.set_selected_folder_songs(ModelRc::from(Rc::new(VecModel::from(folder_rows))));
        }
    }

    refresh_recent_and_favourites(window, library, runtime, state);
    refresh_playlist_models(window, library, runtime, state);
}

fn clear_search_models(window: &BeatsWindow, rt: &mut AppRuntime) {
    rt.search_song_indices.clear();
    rt.search_album_indices.clear();
    rt.search_recent_indices.clear();
    window.set_search_song_count(0);
    window.set_search_album_count(0);
    window.set_search_artist_count(0);
    window.set_search_folder_count(0);
    window.set_search_recent_count(0);
    window.set_search_results(ModelRc::from(Rc::new(VecModel::<SongRowItem>::default())));
    window.set_search_album_rows(ModelRc::from(Rc::new(VecModel::<AlbumRowFive>::default())));
    window.set_search_artist_rows(ModelRc::from(Rc::new(VecModel::<ArtistRowItem>::default())));
    window.set_search_folder_rows(ModelRc::from(Rc::new(VecModel::<FolderRowItem>::default())));
    window.set_search_recent_results(ModelRc::from(Rc::new(VecModel::<SongRowItem>::default())));
}

fn refresh_search_models(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
    query: &str,
) {
    let borrowed = library.borrow();
    let s = state.borrow();
    let mut rt = runtime.borrow_mut();

    let recent_song_indices: Vec<usize> = s
        .recently_played
        .iter()
        .filter_map(|entry| {
            borrowed
                .songs
                .iter()
                .position(|song| song.path.to_string_lossy().eq_ignore_ascii_case(&entry.path))
        })
        .collect();

    let results = borrowed.search_all(query, &recent_song_indices);
    let song_rows = build_song_rows_for_indices(&borrowed.songs, &results.song_indices, &s, &mut rt);
    let cols = rt.current_grid_cols;
    let album_rows = build_album_rows_for_indices(&borrowed, &results.album_indices, cols, &mut rt);
    let artist_rows: Vec<ArtistRowItem> = results
        .artist_indices
        .iter()
        .filter_map(|&idx| {
            borrowed.artists.get(idx).map(|artist| ArtistRowItem {
                index: idx as i32,
                name: artist.name.as_str().into(),
                song_count: artist.song_indices.len() as i32,
            })
        })
        .collect();
    let folder_rows: Vec<FolderRowItem> = results
        .folder_indices
        .iter()
        .filter_map(|&idx| {
            borrowed.folders.get(idx).map(|folder| FolderRowItem {
                index: idx as i32,
                name: folder.name.as_str().into(),
                rel_path: folder.rel_path.as_str().into(),
                song_count: folder.song_indices.len() as i32,
            })
        })
        .collect();
    let recent_rows =
        build_song_rows_for_indices(&borrowed.songs, &results.recent_song_indices, &s, &mut rt);

    window.set_search_song_count(results.song_indices.len() as i32);
    window.set_search_album_count(results.album_indices.len() as i32);
    window.set_search_artist_count(results.artist_indices.len() as i32);
    window.set_search_folder_count(results.folder_indices.len() as i32);
    window.set_search_recent_count(results.recent_song_indices.len() as i32);

    rt.search_song_indices = results.song_indices;
    rt.search_album_indices = results.album_indices;
    rt.search_recent_indices = results.recent_song_indices;

    window.set_search_results(ModelRc::from(Rc::new(VecModel::from(song_rows))));
    window.set_search_album_rows(ModelRc::from(Rc::new(VecModel::from(album_rows))));
    window.set_search_artist_rows(ModelRc::from(Rc::new(VecModel::from(artist_rows))));
    window.set_search_folder_rows(ModelRc::from(Rc::new(VecModel::from(folder_rows))));
    window.set_search_recent_results(ModelRc::from(Rc::new(VecModel::from(recent_rows))));
}

fn clear_library_models(window: &BeatsWindow, rt: &mut AppRuntime) {
    rt.songs_visible_indices.clear();
    rt.selected_album_indices.clear();
    rt.selected_artist_indices.clear();
    rt.selected_folder_indices.clear();
    rt.recent_indices.clear();
    rt.favourite_indices.clear();
    rt.home_recent_indices.clear();
    rt.home_favourite_indices.clear();
    rt.selected_playlist_indices.clear();
    clear_search_models(window, rt);

    window.set_songs_rows(ModelRc::from(Rc::new(VecModel::<SongRowItem>::default())));
    window.set_songs_grid_rows(ModelRc::from(Rc::new(VecModel::<SongGridRowFive>::default())));
    window.set_album_rows(ModelRc::from(Rc::new(VecModel::<AlbumRowFive>::default())));
    window.set_artist_rows(ModelRc::from(Rc::new(VecModel::<ArtistRowItem>::default())));
    window.set_albums(ModelRc::from(Rc::new(VecModel::<AlbumCardData>::default())));
    window.set_selected_album_songs(ModelRc::from(Rc::new(VecModel::<SongRowItem>::default())));
    window.set_selected_artist_songs(ModelRc::from(Rc::new(VecModel::<SongRowItem>::default())));
    window.set_selected_folder_name("".into());
    window.set_selected_folder_rel_path("".into());
    window.set_selected_folder_songs(ModelRc::from(Rc::new(VecModel::<SongRowItem>::default())));
}

fn song_to_row(
    idx: usize,
    song: &SongRecord,
    state: &AppState,
    runtime: &mut AppRuntime,
) -> SongRowItem {
    let has_lyrics = find_matching_lrc(&song.path, &runtime.lrc_index).is_some();
    let cover =
        runtime.resolve_cover_image(song.has_real_cover, &song.cover_cache_key, song.fallback_index);
    SongRowItem {
        index: idx as i32,
        title: song.title.as_str().into(),
        artist: song.artist.as_str().into(),
        album: song.album.as_str().into(),
        duration: format_time(song.duration_secs as f64).into(),
        is_favourite: state.is_favourite(&song.path.to_string_lossy()),
        has_lyrics,
        cover,
        has_real_cover: song.has_real_cover,
    }
}

fn filter_song_indices(
    songs: &[SongRecord],
    filter_mode: i32,
    lrc_index: &HashMap<String, PathBuf>,
) -> Vec<usize> {
    songs
        .iter()
        .enumerate()
        .filter(|(_, song)| match filter_mode {
            1 => find_matching_lrc(&song.path, lrc_index).is_some(),
            2 => find_matching_lrc(&song.path, lrc_index).is_none(),
            _ => true,
        })
        .map(|(i, _)| i)
        .collect()
}

fn refresh_songs_list_and_grid(
    window: &BeatsWindow,
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    state: &Rc<RefCell<AppState>>,
) {
    let borrowed = library.borrow();
    let s = state.borrow();
    let mut rt = runtime.borrow_mut();
    let filtered_indices = filter_song_indices(&borrowed.songs, rt.songs_filter, &rt.lrc_index);
    let filtered = build_song_rows_for_indices(&borrowed.songs, &filtered_indices, &s, &mut rt);
    let cols = rt.current_grid_cols;
    let grid_rows = build_song_grid_rows_n(&filtered, cols);
    rt.songs_visible_indices = filtered_indices;
    window.set_songs_rows(ModelRc::from(Rc::new(VecModel::from(filtered))));
    window.set_songs_grid_rows(ModelRc::from(Rc::new(VecModel::from(grid_rows))));
}

fn nav_to_play_source(nav: &str) -> &str {
    match nav {
        "songs" => "songs",
        "album-detail" => "album-detail",
        "artist-detail" => "artist-detail",
        "folder-detail" => "folder-detail",
        "search" => "search-songs",
        "recent" => "recent",
        "favourites" => "favourites",
        "playlists" => "playlists",
        _ => "library",
    }
}

fn resolve_source_indices(
    source: &str,
    song_count: usize,
    rt: &AppRuntime,
) -> Vec<usize> {
    match source {
        "home-recent" => rt.home_recent_indices.clone(),
        "home-favourites" => rt.home_favourite_indices.clone(),
        "songs" => rt.songs_visible_indices.clone(),
        "album-detail" => rt.selected_album_indices.clone(),
        "artist-detail" => rt.selected_artist_indices.clone(),
        "folder-detail" => rt.selected_folder_indices.clone(),
        "search-songs" => rt.search_song_indices.clone(),
        "search-recent" => rt.search_recent_indices.clone(),
        "recent" => rt.recent_indices.clone(),
        "favourites" => rt.favourite_indices.clone(),
        "playlists" => rt.selected_playlist_indices.clone(),
        _ => (0..song_count).collect(),
    }
}

fn song_to_track_info(song: &SongRecord) -> TrackInfo {
    TrackInfo {
        path: song.path.clone(),
        title: song.title.clone(),
        artist: song.artist.clone(),
        duration_secs: song.duration_secs,
        external_file: false,
    }
}

fn play_from_source(
    library: &Rc<RefCell<Library>>,
    runtime: &Rc<RefCell<AppRuntime>>,
    engine: &Rc<PlaybackEngine>,
    source: &str,
    song_index: i32,
) {
    if song_index < 0 {
        return;
    }
    let target_idx = song_index as usize;
    let borrowed = library.borrow();
    if borrowed.songs.get(target_idx).is_none() {
        return;
    }
    let source_indices = {
        let rt = runtime.borrow();
        resolve_source_indices(source, borrowed.songs.len(), &rt)
    };
    let mut queue = Vec::with_capacity(source_indices.len());
    let mut start_pos = None;
    for idx in source_indices {
        if let Some(song) = borrowed.songs.get(idx) {
            if idx == target_idx && start_pos.is_none() {
                start_pos = Some(queue.len());
            }
            queue.push(song_to_track_info(song));
        }
    }
    if let Some(pos) = start_pos {
        engine.play_queue(queue, pos);
    } else if let Some(song) = borrowed.songs.get(target_idx) {
        engine.play_queue(vec![song_to_track_info(song)], 0);
    }
}

fn atmosphere_to_ui(state: &AppState) -> AtmosphereSettings {
    let effect = match state.atmosphere_effect {
        AtmosphereEffectMode::None => AtmosphereEffect::None,
        AtmosphereEffectMode::Smoke => AtmosphereEffect::Smoke,
        AtmosphereEffectMode::Snowfall => AtmosphereEffect::Snowfall,
        AtmosphereEffectMode::Fireflies => AtmosphereEffect::Fireflies,
        AtmosphereEffectMode::Starfield => AtmosphereEffect::Starfield,
    };
    let pct = state
        .atmosphere_intensity_pct
        .clamp(MIN_ATMOSPHERE_INTENSITY_PCT, MAX_ATMOSPHERE_INTENSITY_PCT);
    AtmosphereSettings {
        effect,
        zoom_enabled: state.atmosphere_zoom_enabled,
        intensity: (pct as f32) / 100.0,
    }
}

fn run_duplicate_scan_into_ui(
    window: &BeatsWindow,
    folder: &str,
    dup_cache: &Rc<RefCell<Vec<DuplicateGroup>>>,
    override_status: &str,
) {
    window.set_duplicates_scanned(true);
    if folder.is_empty() {
        dup_cache.borrow_mut().clear();
        window.set_duplicate_group_count(0);
        window.set_duplicate_extra_count(0);
        window.set_duplicate_status_message(
            "Select a Music Folder first to find duplicates.".into(),
        );
        window.set_duplicate_rows(ModelRc::from(Rc::new(VecModel::<DuplicateRowItem>::default())));
        return;
    }

    let scan = find_duplicate_groups(Path::new(folder));
    if !scan.exists {
        dup_cache.borrow_mut().clear();
        window.set_duplicate_group_count(0);
        window.set_duplicate_extra_count(0);
        window.set_duplicate_status_message(
            "Folder not found. Connect the drive or choose a new folder.".into(),
        );
        window.set_duplicate_rows(ModelRc::from(Rc::new(VecModel::<DuplicateRowItem>::default())));
        return;
    }

    let mut rows = Vec::new();
    for group in &scan.groups {
        let entry_count = group.entries.len();
        for (idx, entry) in group.entries.iter().enumerate() {
            rows.push(DuplicateRowItem {
                group_label: group.base_name.as_str().into(),
                file_name: entry.file_name.as_str().into(),
                file_size: format_file_size(entry.size_bytes).into(),
                is_keep: entry.keep,
                show_group_header: idx == 0,
                show_divider: idx + 1 < entry_count,
            });
        }
    }

    window.set_duplicate_group_count(scan.groups.len() as i32);
    window.set_duplicate_extra_count(scan.extra_count as i32);
    window.set_duplicate_status_message(override_status.into());
    window.set_duplicate_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    *dup_cache.borrow_mut() = scan.groups;
}

fn open_audio_file_in_player(
    window: &BeatsWindow,
    engine: &Rc<PlaybackEngine>,
    path: PathBuf,
    stop_first: bool,
) {
    if stop_first {
        engine.stop();
    }
    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Track")
        .to_owned();
    window.set_active_nav("now-playing".into());
    engine.play_path(
        path,
        decode_html_entities(&fallback_title),
        "Unknown Artist".to_owned(),
        true,
    );
}

enum InstanceLockOutcome {
    Primary(File),
    Secondary,
    Unavailable,
}

fn app_data_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|base| base.join(state::APP_DIR_NAME))
}

fn open_requests_dir() -> Option<PathBuf> {
    app_data_dir().map(|d| d.join("open-requests"))
}

fn try_acquire_instance_lock() -> InstanceLockOutcome {
    let Some(dir) = app_data_dir() else {
        return InstanceLockOutcome::Unavailable;
    };
    if fs::create_dir_all(&dir).is_err() {
        return InstanceLockOutcome::Unavailable;
    }
    let lock_path = dir.join("instance.lock");
    let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return InstanceLockOutcome::Unavailable;
    };
    match file.try_lock() {
        Ok(()) => InstanceLockOutcome::Primary(file),
        Err(TryLockError::WouldBlock) => InstanceLockOutcome::Secondary,
        Err(TryLockError::Error(_)) => InstanceLockOutcome::Unavailable,
    }
}

fn enqueue_open_request(file_path: Option<&Path>) {
    let Some(dir) = open_requests_dir() else {
        return;
    };
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let stem = format!("req-{nanos:020}-{pid}");
    let tmp = dir.join(format!("{stem}.tmp"));
    let dest = dir.join(format!("{stem}.txt"));
    let payload = file_path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Ok(mut f) = File::create(&tmp) {
        if f.write_all(payload.as_bytes()).is_ok() {
            let _ = f.sync_all();
            drop(f);
            let _ = fs::rename(&tmp, &dest);
            return;
        }
    }
    let _ = fs::remove_file(&tmp);
}

/// Reads and removes any queued single-instance open requests.
/// Returns `Some(Some(path))` to open a file, `Some(None)` for focus-only, or `None` if idle.
fn poll_open_requests() -> Option<Option<PathBuf>> {
    let dir = open_requests_dir()?;
    if !dir.is_dir() {
        return None;
    }
    let Ok(entries) = fs::read_dir(&dir) else {
        return None;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("txt"))
        .collect();
    if files.is_empty() {
        return None;
    }
    files.sort();
    let mut latest: Option<PathBuf> = None;
    for path in files {
        if let Ok(raw) = fs::read_to_string(&path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                latest = Some(PathBuf::from(trimmed));
            }
        }
        let _ = fs::remove_file(&path);
    }
    Some(latest)
}

#[cfg(windows)]
fn focus_existing_window() {
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> isize;
        fn ShowWindow(hwnd: isize, cmd_show: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
    }
    const SW_RESTORE: i32 = 9;
    let title: Vec<u16> = "Beats\0".encode_utf16().collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd != 0 {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(windows))]
fn focus_existing_window() {}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path
}

fn song_to_card(
    idx: usize,
    song: &SongRecord,
    state: &AppState,
    runtime: &mut AppRuntime,
) -> TrackCardData {
    let cover =
        runtime.resolve_cover_image(song.has_real_cover, &song.cover_cache_key, song.fallback_index);
    TrackCardData {
        id: idx as i32,
        title: song.title.as_str().into(),
        artist: song.artist.as_str().into(),
        album: song.album.as_str().into(),
        duration: format_time(song.duration_secs as f64).into(),
        cover,
        has_cover: true,
        is_favourite: state.is_favourite(&song.path.to_string_lossy()),
    }
}

fn build_song_rows_for_indices(
    songs: &[SongRecord],
    indices: &[usize],
    state: &AppState,
    runtime: &mut AppRuntime,
) -> Vec<SongRowItem> {
    indices
        .iter()
        .filter_map(|&idx| songs.get(idx).map(|s| song_to_row(idx, s, state, runtime)))
        .collect()
}

fn build_album_rows_n(
    library: &Library,
    cols: usize,
    runtime: &mut AppRuntime,
) -> Vec<AlbumRowFive> {
    let all_indices: Vec<usize> = (0..library.albums.len()).collect();
    build_album_rows_for_indices(library, &all_indices, cols, runtime)
}

fn build_album_rows_for_indices(
    library: &Library,
    album_indices: &[usize],
    cols: usize,
    runtime: &mut AppRuntime,
) -> Vec<AlbumRowFive> {
    let cols = cols.clamp(2, 5);
    let empty = AlbumGridItem {
        index: -1,
        title: "".into(),
        artist: "".into(),
        song_count: 0,
        cover: Default::default(),
        has_real_cover: false,
    };

    album_indices
        .chunks(cols)
        .map(|chunk| {
            let mut make = |offset: usize| -> (bool, AlbumGridItem) {
                match chunk.get(offset).copied().and_then(|orig_idx| {
                    library.albums.get(orig_idx).map(|album| (orig_idx, album))
                }) {
                    Some((orig_idx, album)) => (
                        true,
                        AlbumGridItem {
                            index: orig_idx as i32,
                            title: album.title.as_str().into(),
                            artist: album.artist.as_str().into(),
                            song_count: album.song_indices.len() as i32,
                            cover: runtime.resolve_cover_image(
                                album.has_real_cover,
                                &album.cover_cache_key,
                                album.fallback_index,
                            ),
                            has_real_cover: album.has_real_cover,
                        },
                    ),
                    None => (false, empty.clone()),
                }
            };
            let (has_0, item_0) = make(0);
            let (has_1, item_1) = make(1);
            let (has_2, item_2) = make(2);
            let (has_3, item_3) = make(3);
            let (has_4, item_4) = make(4);
            AlbumRowFive {
                has_0,
                item_0,
                has_1,
                item_1,
                has_2,
                item_2,
                has_3,
                item_3,
                has_4,
                item_4,
            }
        })
        .collect()
}

fn build_song_grid_rows_n(songs: &[SongRowItem], cols: usize) -> Vec<SongGridRowFive> {
    let cols = cols.clamp(2, 5);
    let empty = SongRowItem {
        index: -1,
        title: "".into(),
        artist: "".into(),
        album: "".into(),
        duration: "".into(),
        is_favourite: false,
        has_lyrics: false,
        cover: Default::default(),
        has_real_cover: false,
    };

    songs
        .chunks(cols)
        .map(|chunk| {
            let make = |offset: usize| -> (bool, SongRowItem) {
                match chunk.get(offset) {
                    Some(item) => (true, item.clone()),
                    None => (false, empty.clone()),
                }
            };
            let (has_0, item_0) = make(0);
            let (has_1, item_1) = make(1);
            let (has_2, item_2) = make(2);
            let (has_3, item_3) = make(3);
            let (has_4, item_4) = make(4);
            SongGridRowFive {
                has_0,
                item_0,
                has_1,
                item_1,
                has_2,
                item_2,
                has_3,
                item_3,
                has_4,
                item_4,
            }
        })
        .collect()
}

fn build_queue(songs: &[SongRecord]) -> Vec<TrackInfo> {
    songs
        .iter()
        .map(|s| TrackInfo {
            path: s.path.clone(),
            title: s.title.clone(),
            artist: s.artist.clone(),
            duration_secs: s.duration_secs,
            external_file: false,
        })
        .collect()
}

fn rgb_to_color(c: Rgb) -> Color {
    Color::from_rgb_u8(c.r, c.g, c.b)
}

fn pick_folder(title: &str, current: &str) -> Option<PathBuf> {
    let mut dialog = FileDialog::new().set_title(title);
    if !current.is_empty() {
        let existing = Path::new(current);
        if existing.is_dir() {
            dialog = dialog.set_directory(existing);
        }
    }
    dialog.pick_folder()
}

fn absolute_display_path(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    abs.to_string_lossy().into_owned()
}

fn save_state_or_banner(window: &BeatsWindow, state: &AppState) {
    if let Err(err) = state.save() {
        window.set_error_message(format!("Could not save settings: {err}").into());
    }
}

const APP_ICON_ICO: &[u8] = include_bytes!("../assets/icons/beats.ico");
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Extracts and decodes the largest image frame from an embedded `.ico` byte slice.
/// Supports PNG-compressed frames (Vista+/Win11 256px) and 32-bpp uncompressed DIB frames.
fn decode_app_icon_from_ico(ico: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let icon_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || icon_type != 1 || count == 0 {
        return None;
    }

    let mut best: Option<(u32, &[u8])> = None;
    for i in 0..count {
        let entry_off = 6usize.checked_add(i.checked_mul(16)?)?;
        let entry_end = entry_off.checked_add(16)?;
        if entry_end > ico.len() {
            break;
        }
        let w = if ico[entry_off] == 0 {
            256u32
        } else {
            ico[entry_off] as u32
        };
        let h = if ico[entry_off + 1] == 0 {
            256u32
        } else {
            ico[entry_off + 1] as u32
        };
        let size = u32::from_le_bytes([
            ico[entry_off + 8],
            ico[entry_off + 9],
            ico[entry_off + 10],
            ico[entry_off + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            ico[entry_off + 12],
            ico[entry_off + 13],
            ico[entry_off + 14],
            ico[entry_off + 15],
        ]) as usize;
        let Some(end) = offset.checked_add(size) else {
            continue;
        };
        if end > ico.len() || size == 0 {
            continue;
        }
        let area = w.saturating_mul(h);
        if best.map(|(best_area, _)| area > best_area).unwrap_or(true) {
            best = Some((area, &ico[offset..end]));
        }
    }

    let (_, frame) = best?;
    if frame.starts_with(PNG_SIGNATURE) {
        let rgba = image::load_from_memory_with_format(frame, image::ImageFormat::Png)
            .ok()?
            .to_rgba8();
        let (w, h) = rgba.dimensions();
        return Some((w, h, rgba.into_raw()));
    }

    if frame.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
    let width_i32 = i32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]);
    let height_i32 = i32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
    let bit_count = u16::from_le_bytes([frame[14], frame[15]]);
    let compression = u32::from_le_bytes([frame[16], frame[17], frame[18], frame[19]]);
    if header_size != 40 || bit_count != 32 || compression != 0 || width_i32 <= 0 {
        return None;
    }
    let w = width_i32 as u32;
    let total_h = height_i32.unsigned_abs();
    let h = total_h / 2;
    if h == 0 {
        return None;
    }
    let pixel_count = (w as usize).checked_mul(h as usize)?;
    let byte_count = pixel_count.checked_mul(4)?;
    let pixels_end = (header_size as usize).checked_add(byte_count)?;
    if pixels_end > frame.len() {
        return None;
    }
    let src = &frame[header_size as usize..pixels_end];
    let mut out = vec![0u8; byte_count];
    let row_bytes = (w as usize) * 4;
    let top_down = height_i32 < 0;
    for y in 0..h as usize {
        let src_y = if top_down { y } else { h as usize - 1 - y };
        let src_row = &src[src_y * row_bytes..(src_y + 1) * row_bytes];
        let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w as usize {
            let p = x * 4;
            dst_row[p] = src_row[p + 2];
            dst_row[p + 1] = src_row[p + 1];
            dst_row[p + 2] = src_row[p];
            dst_row[p + 3] = src_row[p + 3];
        }
    }
    Some((w, h, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_beats_ico_decodes_with_transparent_corners() {
        let (w, h, rgba) =
            decode_app_icon_from_ico(APP_ICON_ICO).expect("decode embedded beats.ico");
        assert_eq!(w, 256);
        assert_eq!(h, 256);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        // Top-left corner alpha must be transparent.
        assert_eq!(rgba[3], 0);
        // Center pixel alpha must be opaque.
        let center_alpha = rgba[(((h / 2) * w + (w / 2)) * 4 + 3) as usize];
        assert_eq!(center_alpha, 255);
    }
}
