//! Pure playback state machine, queue logic, and formatting helpers.

use std::collections::BTreeSet;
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

/// Pure queue/transport state transitions (in-memory only).
#[derive(Debug, Clone)]
pub struct TransportState {
    pub queue: Vec<TrackInfo>,
    pub current_index: Option<usize>,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub volume: f32,
    pub muted: bool,
    pub played_in_cycle: BTreeSet<usize>,
    pub rng_state: u64,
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
            played_in_cycle: BTreeSet::new(),
            rng_state: default_rng_seed(),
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

    pub fn set_queue(&mut self, tracks: Vec<TrackInfo>, start_index: Option<usize>) {
        self.queue = tracks;
        self.played_in_cycle.clear();
        if self.queue.is_empty() {
            self.current_index = None;
        } else {
            let idx = start_index.unwrap_or(0).min(self.queue.len() - 1);
            self.current_index = Some(idx);
            self.played_in_cycle.insert(idx);
        }
    }

    pub fn mark_played(&mut self, idx: usize) {
        if idx < self.queue.len() {
            self.played_in_cycle.insert(idx);
        }
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        self.played_in_cycle.clear();
        if self.shuffle {
            if let Some(idx) = self.current_index {
                if idx < self.queue.len() {
                    self.played_in_cycle.insert(idx);
                }
            }
        }
    }

    pub fn cycle_repeat(&mut self) {
        self.repeat = self.repeat.next();
    }

    pub fn next_index_on_end(&mut self) -> Option<usize> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        let current = self.current_index?;

        if self.repeat == RepeatMode::One {
            return Some(current);
        }

        if self.shuffle && len > 1 {
            return self.pick_next_shuffle_index(current);
        }

        if current + 1 < len {
            let next = current + 1;
            self.played_in_cycle.insert(next);
            Some(next)
        } else if self.repeat == RepeatMode::All {
            self.played_in_cycle.clear();
            self.played_in_cycle.insert(0);
            Some(0)
        } else {
            None
        }
    }

    pub fn next_index_manual(&mut self) -> Option<usize> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        let current = self.current_index.unwrap_or(0);

        if self.repeat == RepeatMode::One {
            return Some(current);
        }

        if self.shuffle && len > 1 {
            return self.pick_next_shuffle_index(current);
        }

        if current + 1 < len {
            let next = current + 1;
            self.played_in_cycle.insert(next);
            Some(next)
        } else if self.repeat == RepeatMode::All {
            self.played_in_cycle.clear();
            self.played_in_cycle.insert(0);
            Some(0)
        } else {
            None
        }
    }

    pub fn prev_index_manual(&self) -> Option<usize> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        let current = self.current_index.unwrap_or(0);
        if self.repeat == RepeatMode::One {
            return Some(current);
        }
        if current > 0 {
            Some(current - 1)
        } else {
            Some(len - 1)
        }
    }

    /// Picks a random unplayed index from the current shuffle cycle.
    /// When all tracks in the cycle have played, starts a new cycle (avoiding an
    /// immediate back-to-back repeat of `current` when `queue.len() > 1`).
    fn pick_next_shuffle_index(&mut self, current: usize) -> Option<usize> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        if len == 1 {
            self.played_in_cycle.insert(0);
            return Some(0);
        }

        if current < len {
            self.played_in_cycle.insert(current);
        }

        let mut unplayed: Vec<usize> = (0..len)
            .filter(|i| !self.played_in_cycle.contains(i))
            .collect();

        if unplayed.is_empty() {
            self.played_in_cycle.clear();
            unplayed = (0..len).filter(|&i| i != current).collect();
        }

        let pick = (next_random_u64(&mut self.rng_state) as usize) % unplayed.len();
        let next = unplayed[pick];
        self.played_in_cycle.insert(next);
        Some(next)
    }
}

fn default_rng_seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    let seed = nanos ^ ((std::process::id() as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
    if seed == 0 {
        0xD1B5_4A32_D192_ED03
    } else {
        seed
    }
}

fn next_random_u64(state: &mut u64) -> u64 {
    let mut x = if *state == 0 {
        0xD1B5_4A32_D192_ED03
    } else {
        *state
    };
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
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
        let mut state = TransportState {
            queue: vec![sample_track("a"), sample_track("b"), sample_track("c")],
            current_index: Some(0),
            shuffle: true,
            rng_state: 42,
            ..Default::default()
        };
        assert_ne!(state.next_index_manual(), Some(0));
    }

    #[test]
    fn album_queue_next_respects_repeat_off_all_and_one() {
        let album = vec![sample_track("t1"), sample_track("t2"), sample_track("t3")];
        let mut state = TransportState {
            rng_state: 99,
            ..Default::default()
        };
        state.set_queue(album, Some(0));
        assert_eq!(state.queue.len(), 3);
        assert_eq!(state.current_index, Some(0));

        // Repeat Off: advances within album and stops at last track.
        let second = state.next_index_manual();
        assert_eq!(second, Some(1));
        state.current_index = second;

        let third = state.next_index_manual();
        assert_eq!(third, Some(2));
        state.current_index = third;

        assert_eq!(state.next_index_manual(), None);
        assert_eq!(state.next_index_on_end(), None);

        // Repeat All: wraps back to track 0 of the same album.
        state.repeat = RepeatMode::All;
        assert_eq!(state.next_index_manual(), Some(0));
        assert_eq!(state.next_index_on_end(), Some(0));

        // Repeat One: repeats current track in every mode (manual, auto, shuffle).
        state.repeat = RepeatMode::One;
        state.current_index = Some(2);
        assert_eq!(state.next_index_manual(), Some(2));
        assert_eq!(state.next_index_on_end(), Some(2));
        state.shuffle = true;
        assert_eq!(state.next_index_manual(), Some(2));
        assert_eq!(state.next_index_on_end(), Some(2));
    }

    #[test]
    fn shuffle_plays_every_track_once_before_repeat_across_two_cycles() {
        let queue_len = 6;
        let queue: Vec<TrackInfo> = (0..queue_len)
            .map(|i| sample_track(&format!("track_{i}")))
            .collect();
        let mut state = TransportState {
            rng_state: 0x1234_5678_9ABC_DEF0,
            ..Default::default()
        };
        state.set_queue(queue, Some(2));
        state.toggle_shuffle();

        // Cycle 1: starting track (2) plus 5 remaining must cover all 6 uniquely.
        let mut cycle1 = vec![state.current_index.unwrap()];
        for _ in 1..queue_len {
            let next = state.next_index_on_end().expect("next shuffle track");
            state.current_index = Some(next);
            cycle1.push(next);
        }
        let set1: BTreeSet<usize> = cycle1.iter().copied().collect();
        assert_eq!(cycle1.len(), queue_len);
        assert_eq!(set1.len(), queue_len, "cycle 1 repeated a track: {cycle1:?}");

        // Cycle 2: next pick starts a fresh cycle with no immediate repeat and covers all 6 uniquely.
        let mut cycle2 = Vec::with_capacity(queue_len);
        let prev_end = *cycle1.last().unwrap();
        for _ in 0..queue_len {
            let next = state.next_index_on_end().expect("next shuffle track cycle 2");
            state.current_index = Some(next);
            cycle2.push(next);
        }
        assert_ne!(cycle2[0], prev_end, "cycle 2 should not immediately repeat last track");
        let set2: BTreeSet<usize> = cycle2.iter().copied().collect();
        assert_eq!(cycle2.len(), queue_len);
        assert_eq!(set2.len(), queue_len, "cycle 2 repeated a track: {cycle2:?}");
    }
}
