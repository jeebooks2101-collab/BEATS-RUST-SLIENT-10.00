//! Threaded playback engine powered by `rodio` 0.23.0 (`DeviceSinkBuilder` + `Player`).
//! Keeps file I/O and decoding off the Slint UI thread.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};

use super::decoder;
use super::state::{clamp_seek, PlaybackSnapshot, PlaybackStatus, TrackInfo, TransportState};

#[derive(Debug, Clone)]
pub struct ReleasedPlayback {
    pub track: Option<TrackInfo>,
    pub position_secs: f64,
    pub was_playing: bool,
}

enum Command {
    PlayTrack { track: TrackInfo },
    TogglePlayPause,
    Pause,
    Resume,
    Seek(f64),
    SetVolume(f32),
    ToggleMute,
    Next,
    Previous,
    ToggleShuffle,
    CycleRepeat,
    SetQueue(Vec<TrackInfo>),
    SetQueueAndPlay { tracks: Vec<TrackInfo>, start_index: usize },
    ReleaseForRename { reply: Sender<ReleasedPlayback> },
    RestoreAfterRename {
        old_path: PathBuf,
        new_track: TrackInfo,
        position_secs: f64,
        resume: bool,
    },
    UpdateQueueTrack {
        old_path: PathBuf,
        new_path: PathBuf,
        new_title: String,
    },
    Stop,
    Shutdown,
}

pub struct PlaybackEngine {
    tx: Sender<Command>,
    snapshot: Arc<Mutex<PlaybackSnapshot>>,
    _worker: Option<thread::JoinHandle<()>>,
}

impl PlaybackEngine {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        let snapshot = Arc::new(Mutex::new(PlaybackSnapshot::default()));
        let worker_snapshot = Arc::clone(&snapshot);

        let handle = thread::Builder::new()
            .name("beats-audio".to_owned())
            .spawn(move || run_worker(rx, worker_snapshot))
            .expect("Failed to spawn Beats audio thread");

        Self {
            tx,
            snapshot,
            _worker: Some(handle),
        }
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        self.snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    pub fn play_path(&self, path: PathBuf, title: String, artist: String, external_file: bool) {
        let track = TrackInfo {
            path,
            title,
            artist,
            duration_secs: 0,
            external_file,
        };
        let _ = self.tx.send(Command::PlayTrack { track });
    }

    pub fn set_queue(&self, tracks: Vec<TrackInfo>) {
        let _ = self.tx.send(Command::SetQueue(tracks));
    }

    pub fn play_queue(&self, tracks: Vec<TrackInfo>, start_index: usize) {
        let _ = self.tx.send(Command::SetQueueAndPlay {
            tracks,
            start_index,
        });
    }

    pub fn toggle_play_pause(&self) {
        let _ = self.tx.send(Command::TogglePlayPause);
    }

    pub fn pause(&self) {
        let _ = self.tx.send(Command::Pause);
    }

    pub fn resume(&self) {
        let _ = self.tx.send(Command::Resume);
    }

    pub fn seek(&self, secs: f64) {
        let _ = self.tx.send(Command::Seek(secs));
    }

    pub fn set_volume(&self, volume: f32) {
        let _ = self.tx.send(Command::SetVolume(volume));
    }

    pub fn toggle_mute(&self) {
        let _ = self.tx.send(Command::ToggleMute);
    }

    pub fn next(&self) {
        let _ = self.tx.send(Command::Next);
    }

    pub fn previous(&self) {
        let _ = self.tx.send(Command::Previous);
    }

    pub fn toggle_shuffle(&self) {
        let _ = self.tx.send(Command::ToggleShuffle);
    }

    pub fn cycle_repeat(&self) {
        let _ = self.tx.send(Command::CycleRepeat);
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Command::Stop);
    }

    /// Synchronously closes the active audio file handle so Windows allows renaming
    /// the playing song without sharing violations or crashes.
    pub fn release_for_rename(&self) -> ReleasedPlayback {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.tx.send(Command::ReleaseForRename { reply: reply_tx }).is_err() {
            return ReleasedPlayback {
                track: None,
                position_secs: 0.0,
                was_playing: false,
            };
        }
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or(ReleasedPlayback {
                track: None,
                position_secs: 0.0,
                was_playing: false,
            })
    }

    /// Re-opens the track (at its new or original path), updates matching queue entries,
    /// seeks back to the saved position, and smoothly resumes or stays paused.
    pub fn restore_after_rename(
        &self,
        old_path: PathBuf,
        new_track: TrackInfo,
        position_secs: f64,
        resume: bool,
    ) {
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.current_track = Some(new_track.clone());
            snap.position_secs = position_secs;
            snap.status = if resume {
                PlaybackStatus::Playing
            } else {
                PlaybackStatus::Paused
            };
        }
        let _ = self.tx.send(Command::RestoreAfterRename {
            old_path,
            new_track,
            position_secs,
            resume,
        });
    }

    /// Updates matching queue entries when a song path/title changes in place.
    pub fn update_queue_track(&self, old_path: PathBuf, new_path: PathBuf, new_title: String) {
        let _ = self.tx.send(Command::UpdateQueueTrack {
            old_path,
            new_path,
            new_title,
        });
    }
}

impl Default for PlaybackEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PlaybackEngine {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(worker) = self._worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_worker(rx: Receiver<Command>, snapshot: Arc<Mutex<PlaybackSnapshot>>) {
    let mut device_sink: Option<MixerDeviceSink> = None;
    let mut player: Option<Player> = None;
    let mut transport = TransportState::default();
    let mut status = PlaybackStatus::Stopped;
    let mut current_track: Option<TrackInfo> = None;
    let mut position_secs = 0.0f64;
    let mut duration_secs = 0.0f64;
    let mut last_error: Option<String> = None;

    let ensure_player = |device_sink: &mut Option<MixerDeviceSink>,
                         player: &mut Option<Player>,
                         vol: f32|
     -> Result<(), String> {
        if device_sink.is_none() || player.is_none() {
            let handle = DeviceSinkBuilder::open_default_sink()
                .map_err(|err| format!("Audio output error: {}", err))?;
            let p = Player::connect_new(handle.mixer());
            p.set_volume(vol);
            *device_sink = Some(handle);
            *player = Some(p);
        }
        Ok(())
    };

    let load_track = |track: TrackInfo,
                      device_sink: &mut Option<MixerDeviceSink>,
                      player: &mut Option<Player>,
                      status: &mut PlaybackStatus,
                      current_track: &mut Option<TrackInfo>,
                      position_secs: &mut f64,
                      duration_secs: &mut f64,
                      last_error: &mut Option<String>,
                      vol: f32| {
        match decoder::open_file(&track.path) {
            Ok(opened) => {
                if let Err(err) = ensure_player(device_sink, player, vol) {
                    *last_error = Some(err);
                    *status = PlaybackStatus::Stopped;
                    return;
                }
                if let Some(p) = player.as_ref() {
                    p.clear();
                    p.set_volume(vol);
                    p.append(opened.source);
                    p.play();
                }
                *duration_secs = opened.duration_secs;
                *position_secs = 0.0;
                *current_track = Some(track);
                *status = PlaybackStatus::Playing;
                *last_error = None;
            }
            Err(err) => {
                if let Some(p) = player.as_ref() {
                    p.clear();
                }
                *last_error = Some(err.to_string());
                *status = PlaybackStatus::Stopped;
            }
        }
    };

    loop {
        let mut should_exit = false;
        loop {
            match rx.try_recv() {
                Ok(cmd) => match cmd {
                    Command::PlayTrack { track } => {
                        if let Some(pos) = transport.queue.iter().position(|t| t.path == track.path) {
                            transport.current_index = Some(pos);
                            transport.mark_played(pos);
                        } else {
                            transport.queue.push(track.clone());
                            let pos = transport.queue.len() - 1;
                            transport.current_index = Some(pos);
                            transport.mark_played(pos);
                        }
                        load_track(
                            track,
                            &mut device_sink,
                            &mut player,
                            &mut status,
                            &mut current_track,
                            &mut position_secs,
                            &mut duration_secs,
                            &mut last_error,
                            transport.effective_volume(),
                        );
                    }
                    Command::SetQueue(tracks) => {
                        transport.set_queue(tracks, None);
                    }
                    Command::SetQueueAndPlay {
                        tracks,
                        start_index,
                    } => {
                        if let Some(track) = tracks.get(start_index).cloned() {
                            transport.set_queue(tracks, Some(start_index));
                            load_track(
                                track,
                                &mut device_sink,
                                &mut player,
                                &mut status,
                                &mut current_track,
                                &mut position_secs,
                                &mut duration_secs,
                                &mut last_error,
                                transport.effective_volume(),
                            );
                        }
                    }
                    Command::TogglePlayPause => match status {
                        PlaybackStatus::Playing => {
                            if let Some(p) = player.as_ref() {
                                p.pause();
                            }
                            status = PlaybackStatus::Paused;
                        }
                        PlaybackStatus::Paused => {
                            if let Some(p) = player.as_ref() {
                                p.play();
                            }
                            status = PlaybackStatus::Playing;
                        }
                        PlaybackStatus::Stopped => {
                            if let Some(idx) = transport.current_index {
                                if let Some(track) = transport.queue.get(idx).cloned() {
                                    load_track(
                                        track,
                                        &mut device_sink,
                                        &mut player,
                                        &mut status,
                                        &mut current_track,
                                        &mut position_secs,
                                        &mut duration_secs,
                                        &mut last_error,
                                        transport.effective_volume(),
                                    );
                                }
                            }
                        }
                    },
                    Command::Pause => {
                        if status == PlaybackStatus::Playing {
                            if let Some(p) = player.as_ref() {
                                p.pause();
                            }
                            status = PlaybackStatus::Paused;
                        }
                    }
                    Command::Resume => {
                        if status == PlaybackStatus::Paused {
                            if let Some(p) = player.as_ref() {
                                p.play();
                            }
                            status = PlaybackStatus::Playing;
                        }
                    }
                    Command::Seek(secs) => {
                        if let Some(p) = player.as_ref() {
                            let target = clamp_seek(secs, duration_secs);
                            match p.try_seek(Duration::from_secs_f64(target)) {
                                Ok(()) => {
                                    position_secs = target;
                                    last_error = None;
                                }
                                Err(err) => {
                                    last_error = Some(format!("Seek error: {}", err));
                                }
                            }
                        }
                    }
                    Command::SetVolume(vol) => {
                        transport.set_volume(vol);
                        if let Some(p) = player.as_ref() {
                            p.set_volume(transport.effective_volume());
                        }
                    }
                    Command::ToggleMute => {
                        transport.toggle_mute();
                        if let Some(p) = player.as_ref() {
                            p.set_volume(transport.effective_volume());
                        }
                    }
                    Command::Next => {
                        if let Some(idx) = transport.next_index_manual() {
                            transport.current_index = Some(idx);
                            if let Some(track) = transport.queue.get(idx).cloned() {
                                load_track(
                                    track,
                                    &mut device_sink,
                                    &mut player,
                                    &mut status,
                                    &mut current_track,
                                    &mut position_secs,
                                    &mut duration_secs,
                                    &mut last_error,
                                    transport.effective_volume(),
                                );
                            }
                        } else {
                            if let Some(p) = player.as_ref() {
                                p.clear();
                            }
                            status = PlaybackStatus::Stopped;
                            position_secs = 0.0;
                        }
                    }
                    Command::Previous => {
                        if position_secs > 3.0 {
                            if let Some(p) = player.as_ref() {
                                if p.try_seek(Duration::ZERO).is_ok() {
                                    position_secs = 0.0;
                                }
                            }
                        } else if let Some(idx) = transport.prev_index_manual() {
                            transport.current_index = Some(idx);
                            transport.mark_played(idx);
                            if let Some(track) = transport.queue.get(idx).cloned() {
                                load_track(
                                    track,
                                    &mut device_sink,
                                    &mut player,
                                    &mut status,
                                    &mut current_track,
                                    &mut position_secs,
                                    &mut duration_secs,
                                    &mut last_error,
                                    transport.effective_volume(),
                                );
                            }
                        }
                    }
                    Command::ToggleShuffle => transport.toggle_shuffle(),
                    Command::CycleRepeat => transport.cycle_repeat(),
                    Command::ReleaseForRename { reply } => {
                        let was_playing = status == PlaybackStatus::Playing;
                        if let Some(p) = player.take() {
                            p.clear();
                            drop(p);
                        }
                        // Allow the OS audio thread to close the underlying file handle on Windows.
                        thread::sleep(Duration::from_millis(60));
                        if current_track.is_some() {
                            status = PlaybackStatus::Paused;
                        }
                        let _ = reply.send(ReleasedPlayback {
                            track: current_track.clone(),
                            position_secs,
                            was_playing,
                        });
                    }
                    Command::RestoreAfterRename {
                        old_path,
                        new_track,
                        position_secs: saved_pos,
                        resume,
                    } => {
                        let old_str = old_path.to_string_lossy();
                        for entry in &mut transport.queue {
                            if entry.path.to_string_lossy().eq_ignore_ascii_case(&old_str) {
                                entry.path = new_track.path.clone();
                                entry.title = new_track.title.clone();
                            }
                        }
                        match decoder::open_file(&new_track.path) {
                            Ok(opened) => {
                                let vol = transport.effective_volume();
                                if let Err(err) = ensure_player(&mut device_sink, &mut player, vol)
                                {
                                    last_error = Some(err);
                                    status = PlaybackStatus::Stopped;
                                } else {
                                    duration_secs = opened.duration_secs;
                                    let target = clamp_seek(saved_pos, duration_secs);
                                    if let Some(p) = player.as_ref() {
                                        p.clear();
                                        p.set_volume(vol);
                                        p.append(opened.source);
                                        if target > 0.0 {
                                            let _ = p.try_seek(Duration::from_secs_f64(target));
                                        }
                                        if resume {
                                            p.play();
                                            status = PlaybackStatus::Playing;
                                        } else {
                                            p.pause();
                                            status = PlaybackStatus::Paused;
                                        }
                                    }
                                    position_secs = target;
                                    current_track = Some(new_track);
                                    last_error = None;
                                }
                            }
                            Err(err) => {
                                current_track = Some(new_track);
                                last_error = Some(format!(
                                    "Song renamed, but playback could not resume: {err}"
                                ));
                                status = PlaybackStatus::Stopped;
                            }
                        }
                    }
                    Command::UpdateQueueTrack {
                        old_path,
                        new_path,
                        new_title,
                    } => {
                        let old_str = old_path.to_string_lossy();
                        for entry in &mut transport.queue {
                            if entry.path.to_string_lossy().eq_ignore_ascii_case(&old_str) {
                                entry.path = new_path.clone();
                                entry.title = new_title.clone();
                            }
                        }
                    }
                    Command::Stop => {
                        if let Some(p) = player.as_ref() {
                            p.clear();
                        }
                        status = PlaybackStatus::Stopped;
                        position_secs = 0.0;
                    }
                    Command::Shutdown => {
                        should_exit = true;
                        break;
                    }
                },
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    should_exit = true;
                    break;
                }
            }
        }

        if should_exit {
            break;
        }

        if status == PlaybackStatus::Playing {
            if let Some(p) = player.as_ref() {
                if p.empty() {
                    if let Some(next_idx) = transport.next_index_on_end() {
                        transport.current_index = Some(next_idx);
                        if let Some(next_track) = transport.queue.get(next_idx).cloned() {
                            load_track(
                                next_track,
                                &mut device_sink,
                                &mut player,
                                &mut status,
                                &mut current_track,
                                &mut position_secs,
                                &mut duration_secs,
                                &mut last_error,
                                transport.effective_volume(),
                            );
                        }
                    } else {
                        status = PlaybackStatus::Stopped;
                        position_secs = 0.0;
                    }
                } else {
                    position_secs = p.get_pos().as_secs_f64();
                }
            }
        }

        if let Ok(mut snap) = snapshot.lock() {
            snap.status = status;
            snap.current_track = current_track.clone();
            snap.position_secs = position_secs;
            snap.duration_secs = duration_secs;
            snap.volume = transport.volume;
            snap.muted = transport.muted;
            snap.shuffle = transport.shuffle;
            snap.repeat = transport.repeat;
            snap.last_error = last_error.clone();
            snap.queue_index = transport.current_index;
            snap.queue_len = transport.queue.len();
        }

        thread::sleep(Duration::from_millis(50));
    }
}
