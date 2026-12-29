//! Pure playback state machine, queue logic, and formatting helpers.

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus {
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub duration_secs: u64,
    pub external_file: bool,
}

#[derive(Debug, Clone)]
pub struct PlaybackSnapshot {
    pub status: PlaybackStatus,
    pub current_track: Option<TrackInfo>,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub volume: f32,
    pub muted: bool,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub last_error: Option<String>,
    pub queue_index: Option<usize>,
    pub queue_len: usize,
}

impl Default for PlaybackSnapshot {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Stopped,
            current_track: None,
            position_secs: 0.0,
            duration_secs: 0.0,
            volume: 0.85,
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            last_error: None,
            queue_index: None,
            queue_len: 0,
        }
    }
}

/// Pure deterministic queue/transport state transitions.
#[derive(Debug, Clone)]
pub struct TransportState {
    pub queue: Vec<TrackInfo>,
    pub current_index: Option<usize>,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub volume: f32,
    pub muted: bool,
}

impl Default for TransportState {
    fn default() -> Self {
        Self {
            queue: Vec::new(),
            current_index: None,
            shuffle: false,
            repeat: RepeatMode::Off,
            volume: 0.85,
            muted: false,
        }
    }
}

impl TransportState {
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        if self.volume > 0.0 && self.muted {
            self.muted = false;
        }
    }

    pub fn effective_volume(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume.clamp(0.0, 1.0)
        }
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
    }

    pub fn cycle_repeat(&mut self) {
        self.repeat = self.repeat.next();
    }

    pub fn next_index_on_end(&self) -> Option<usize> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        let current = self.current_index?;

        if self.repeat == RepeatMode::One {
            return Some(current);
        }

        if self.shuffle && len > 1 {
            return Some(deterministic_shuffle_step(current, len));
        }

        if current + 1 < len {
            Some(current + 1)
        } else if self.repeat == RepeatMode::All {
            Some(0)
        } else {
            None
        }
    }

    pub fn next_index_manual(&self) -> Option<usize> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        if self.shuffle && len > 1 {
            return Some(deterministic_shuffle_step(current, len));
        }
        if current + 1 < len {
            Some(current + 1)
        } else {
            Some(0)
        }
    }

    pub fn prev_index_manual(&self) -> Option<usize> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        if current > 0 {
            Some(current - 1)
        } else {
            Some(len - 1)
        }
    }
}

fn deterministic_shuffle_step(current: usize, len: usize) -> usize {
    let step = (len / 2).max(1);
    let candidate = (current + step) % len;
    if candidate == current {
        (current + 1) % len
    } else {
        candidate
    }
}

/// Clamp a requested seek timestamp to `[0.0, duration_secs]`.
pub fn clamp_seek(requested_secs: f64, duration_secs: f64) -> f64 {
    if !requested_secs.is_finite() || requested_secs < 0.0 {
        return 0.0;
    }
    if duration_secs > 0.0 {
        requested_secs.min(duration_secs)
    } else {
        requested_secs
    }
}

/// Format seconds as `m:ss` (e.g. `0:54`, `5:18`).
pub fn format_time(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.floor() as u64
    } else {
        0
    };
    let minutes = total / 60;
    let seconds = total % 60;
    format!("{}:{:02}", minutes, seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track(name: &str) -> TrackInfo {
        TrackInfo {
            path: PathBuf::from(format!("{}.mp3", name)),
            title: name.to_owned(),
            artist: "Test Artist".to_owned(),
            duration_secs: 180,
            external_file: false,
        }
    }

    #[test]
    fn format_time_matches_screenshot_style() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(2.8), "0:02");
        assert_eq!(format_time(54.0), "0:54");
        assert_eq!(format_time(318.0), "5:18");
        assert_eq!(format_time(-5.0), "0:00");
        assert_eq!(format_time(f64::NAN), "0:00");
    }

    #[test]
    fn clamp_seek_stays_in_bounds() {
        assert_eq!(clamp_seek(-10.0, 120.0), 0.0);
        assert_eq!(clamp_seek(45.5, 120.0), 45.5);
        assert_eq!(clamp_seek(200.0, 120.0), 120.0);
        assert_eq!(clamp_seek(f64::INFINITY, 120.0), 0.0);
    }

    #[test]
    fn repeat_mode_cycles_correctly() {
        assert_eq!(RepeatMode::Off.next(), RepeatMode::All);
        assert_eq!(RepeatMode::All.next(), RepeatMode::One);
        assert_eq!(RepeatMode::One.next(), RepeatMode::Off);
    }

    #[test]
    fn volume_clamps_and_unmutes_on_raise() {
        let mut state = TransportState::default();
        state.set_volume(1.5);
        assert_eq!(state.volume, 1.0);
        state.set_volume(-0.2);
        assert_eq!(state.volume, 0.0);
        state.toggle_mute();
        assert_eq!(state.effective_volume(), 0.0);
        state.set_volume(0.6);
        assert!(!state.muted);
        assert_eq!(state.effective_volume(), 0.6);
    }

    #[test]
    fn end_of_track_respects_repeat_modes() {
        let mut state = TransportState {
            queue: vec![sample_track("a"), sample_track("b")],
            current_index: Some(1),
            ..Default::default()
        };
        assert_eq!(state.next_index_on_end(), None);

        state.repeat = RepeatMode::All;
        assert_eq!(state.next_index_on_end(), Some(0));

        state.repeat = RepeatMode::One;
        assert_eq!(state.next_index_on_end(), Some(1));
    }

    #[test]
    fn shuffle_picks_different_track_when_possible() {
        let state = TransportState {
            queue: vec![sample_track("a"), sample_track("b"), sample_track("c")],
            current_index: Some(0),
            shuffle: true,
            ..Default::default()
        };
        assert_ne!(state.next_index_manual(), Some(0));
    }
}
