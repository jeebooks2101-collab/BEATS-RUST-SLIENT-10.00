//! Widget mode: hides the main window and shows a small always-on-top player.
//! The main window stays the single source of truth. The widget only mirrors it
//! and forwards button clicks back to the main window's callbacks.

use std::cell::Cell;
use std::rc::Rc;

use slint::{
    CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalPosition, VecModel,
};

use crate::{BeatsWindow, LyricLine, PlayerWidget, Theme};

/// Lyric rows visible in the widget.
const ROWS: usize = 6;
/// Rows shown above the active line when possible.
const ROWS_ABOVE: usize = 3;

pub struct WidgetMode {
    widget: PlayerWidget,
    lines: Rc<VecModel<LyricLine>>,
    /// Index (in the full song) of the first row shown in the widget.
    first_line: Cell<usize>,
    widget_pos: Cell<Option<PhysicalPosition>>,
    main_pos: Cell<Option<PhysicalPosition>>,
    main_maximized: Cell<bool>,
}

impl WidgetMode {
    pub fn install(main: &BeatsWindow) -> Result<Rc<Self>, slint::PlatformError> {
        let lines = Rc::new(VecModel::<LyricLine>::default());
        let widget = PlayerWidget::new()?;
        widget.set_lyrics(ModelRc::from(lines.clone()));

        let this = Rc::new(Self {
            widget,
            lines,
            first_line: Cell::new(0),
            widget_pos: Cell::new(None),
            main_pos: Cell::new(None),
            main_maximized: Cell::new(false),
        });

        // Resize button in the player bar: main window -> widget.
        {
            let weak = main.as_weak();
            let mode = Rc::downgrade(&this);
            main.on_open_widget(move || {
                if let (Some(main), Some(mode)) = (weak.upgrade(), mode.upgrade()) {
                    mode.open(&main);
                }
            });
        }
        // Resize button in the widget: widget -> main window.
        {
            let weak = main.as_weak();
            let mode = Rc::downgrade(&this);
            this.widget.on_expand_widget(move || {
                if let (Some(main), Some(mode)) = (weak.upgrade(), mode.upgrade()) {
                    mode.close(&main);
                }
            });
        }
        // Alt+F4 on the widget returns to the main window instead of quitting.
        {
            let weak = main.as_weak();
            let mode = Rc::downgrade(&this);
            this.widget.window().on_close_requested(move || {
                if let (Some(main), Some(mode)) = (weak.upgrade(), mode.upgrade()) {
                    mode.close(&main);
                }
                CloseRequestResponse::HideWindow
            });
        }
        // Drag the frameless widget around the desktop.
        {
            let weak = this.widget.as_weak();
            this.widget.on_drag_window(move |dx, dy| {
                let Some(widget) = weak.upgrade() else { return };
                let window = widget.window();
                let scale = window.scale_factor();
                let pos = window.position();
                window.set_position(PhysicalPosition::new(
                    pos.x + (dx * scale).round() as i32,
                    pos.y + (dy * scale).round() as i32,
                ));
            });
        }

        // Transport buttons reuse the main window's handlers.
        macro_rules! forward {
            ($on:ident, $invoke:ident) => {{
                let weak = main.as_weak();
                this.widget.$on(move || {
                    if let Some(main) = weak.upgrade() {
                        main.$invoke();
                    }
                });
            }};
        }
        forward!(on_toggle_play, invoke_toggle_play_pause);
        forward!(on_prev_track, invoke_prev_track);
        forward!(on_next_track, invoke_next_track);
        forward!(on_toggle_shuffle, invoke_toggle_shuffle);
        forward!(on_cycle_repeat, invoke_cycle_repeat);
        {
            let weak = main.as_weak();
            this.widget.on_seek(move |ratio| {
                if let Some(main) = weak.upgrade() {
                    main.invoke_seek_changed(ratio);
                }
            });
        }
        // Click a lyric line to jump to it.
        {
            let weak = main.as_weak();
            let mode = Rc::downgrade(&this);
            this.widget.on_select_lyric(move |row| {
                let (Some(main), Some(mode)) = (weak.upgrade(), mode.upgrade()) else {
                    return;
                };
                let index = mode.first_line.get() + row.max(0) as usize;
                if let Some(line) = main.get_lyrics_lines().row_data(index) {
                    main.invoke_seek_to_time(line.time_secs);
                }
            });
        }

        Ok(this)
    }

    fn open(&self, main: &BeatsWindow) {
        self.main_maximized.set(main.window().is_maximized());
        self.main_pos.set(Some(main.window().position()));
        self.copy_state(main);
        if let Some(pos) = self.widget_pos.get() {
            self.widget.window().set_position(pos);
        }
        // Show the new window BEFORE hiding the old one: Slint ends the app
        // when the last visible window goes away.
        if self.widget.show().is_ok() {
            let _ = main.hide();
        }
    }

    /// Returns to the main window. Does nothing if the widget is not open.
    pub fn close(&self, main: &BeatsWindow) {
        if !self.widget.window().is_visible() {
            return;
        }
        self.widget_pos.set(Some(self.widget.window().position()));
        if main.show().is_err() {
            return;
        }
        if self.main_maximized.get() {
            main.window().set_maximized(true);
        } else if let Some(pos) = self.main_pos.get() {
            main.window().set_position(pos);
        }
        let _ = self.widget.hide();
        if main.get_sync_following() && main.get_active_nav() == "now-playing" {
            main.invoke_center_active_lyric();
        }
    }

    /// Called by the UI timer.
    pub fn sync(&self, main: &BeatsWindow) {
        if self.widget.window().is_visible() {
            self.copy_state(main);
        }
    }

    fn copy_state(&self, main: &BeatsWindow) {
        let w = &self.widget;
        let title = main.get_current_title();
        let has_track = !title.is_empty();

        w.set_dark_mode(main.global::<Theme>().get_dark_mode());
        w.set_track_title(if has_track { title } else { "Nothing playing".into() });
        w.set_artist_name(main.get_current_artist());
        w.set_has_cover(main.get_has_current_cover());
        w.set_cover(main.get_current_cover());
        w.set_is_playing(main.get_is_playing());
        w.set_shuffle(main.get_shuffle_on());
        // Main window: 0 = off, 1 = all, 2 = one. Widget: 0 = off, 1 = one, 2 = all.
        w.set_repeat_mode(match main.get_repeat_mode() {
            1 => 2,
            2 => 1,
            _ => 0,
        });
        w.set_progress(main.get_progress());
        w.set_current_time(main.get_elapsed_text());
        w.set_total_time(main.get_total_text());
        self.copy_lyrics(main, has_track);
    }

    /// Shows a 6-line slice of the lyrics that follows the active line.
    fn copy_lyrics(&self, main: &BeatsWindow, has_track: bool) {
        let all = main.get_lyrics_lines();
        let count = if has_track { all.row_count() } else { 0 };
        let active = main.get_active_lyric_index();

        let first = (active.max(0) as usize)
            .saturating_sub(ROWS_ABOVE)
            .min(count.saturating_sub(ROWS));
        self.first_line.set(first);

        let mut rows: Vec<LyricLine> = (first..count.min(first + ROWS))
            .filter_map(|i| all.row_data(i))
            .map(|line| LyricLine {
                text: line.text,
                time_sec: line.time_secs,
            })
            .collect();
        if rows.is_empty() && has_track {
            rows.push(LyricLine {
                text: "No synced lyrics for this song".into(),
                time_sec: 0.0,
            });
        }

        // Only touch the model when text changes, so a click is never lost to a rebuild.
        let unchanged = rows.len() == self.lines.row_count()
            && rows
                .iter()
                .enumerate()
                .all(|(i, r)| self.lines.row_data(i).as_ref() == Some(r));
        if !unchanged {
            self.lines.set_vec(rows);
        }
        self.widget.set_active_line(if count == 0 || active < 0 {
            -1
        } else {
            active - first as i32
        });
    }
}
