//! Playlists storage (`beats-playlists.json` inside the lyrics folder) with
//! atomic temp-file writes, `.bak` backups, and corrupt-file recovery.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const PLAYLISTS_FILE_NAME: &str = "beats-playlists.json";
pub const PLAYLISTS_BAK_NAME: &str = "beats-playlists.bak.json";
pub const PLAYLISTS_TMP_NAME: &str = "beats-playlists.json.tmp";
pub const PLAYLISTS_VERSION: u32 = 1;

static ID_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub song_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistStore {
    pub version: u32,
    pub playlists: Vec<Playlist>,
}

impl Default for PlaylistStore {
    fn default() -> Self {
        Self {
            version: PLAYLISTS_VERSION,
            playlists: Vec::new(),
        }
    }
}

impl PlaylistStore {
    pub fn file_path(lyrics_folder: &Path) -> PathBuf {
        lyrics_folder.join(PLAYLISTS_FILE_NAME)
    }

    pub fn bak_path(lyrics_folder: &Path) -> PathBuf {
        lyrics_folder.join(PLAYLISTS_BAK_NAME)
    }

    pub fn tmp_path(lyrics_folder: &Path) -> PathBuf {
        lyrics_folder.join(PLAYLISTS_TMP_NAME)
    }

    /// Loads `beats-playlists.json` from `lyrics_folder`, falling back to
    /// `beats-playlists.bak.json` when missing or corrupt.
    pub fn load_from_folder(lyrics_folder: &Path) -> Option<Self> {
        let primary = Self::file_path(lyrics_folder);
        if let Some(store) = try_read_store(&primary) {
            return Some(store);
        }
        let bak = Self::bak_path(lyrics_folder);
        try_read_store(&bak)
    }

    /// Writes `beats-playlists.json` atomically into an EXISTING lyrics folder:
    /// 1. Write serialized JSON to temp file and fsync.
    /// 2. Copy existing valid `beats-playlists.json` to `beats-playlists.bak.json`.
    /// 3. Rename temp file over `beats-playlists.json`.
    /// Never creates missing directories.
    pub fn save_to_folder(&self, lyrics_folder: &Path) -> io::Result<()> {
        if !lyrics_folder.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Lyrics folder does not exist.",
            ));
        }

        let primary = Self::file_path(lyrics_folder);
        let bak = Self::bak_path(lyrics_folder);
        let tmp = Self::tmp_path(lyrics_folder);

        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

        {
            let mut file = File::create(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }

        if primary.exists() && try_read_store(&primary).is_some() {
            let _ = fs::copy(&primary, &bak);
        }

        fs::rename(&tmp, &primary)
    }

    pub fn create(&mut self, name: &str) -> Option<String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("pl-{now}-{seq}");
        self.playlists.push(Playlist {
            id: id.clone(),
            name: trimmed.to_owned(),
            song_paths: Vec::new(),
        });
        Some(id)
    }

    pub fn rename(&mut self, id: &str, new_name: &str) -> bool {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(pl) = self.playlists.iter_mut().find(|p| p.id == id) {
            pl.name = trimmed.to_owned();
            true
        } else {
            false
        }
    }

    pub fn delete(&mut self, id: &str) -> bool {
        let before = self.playlists.len();
        self.playlists.retain(|p| p.id != id);
        self.playlists.len() != before
    }

    pub fn add_song(&mut self, id: &str, song_path: &str) -> bool {
        let trimmed = song_path.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(pl) = self.playlists.iter_mut().find(|p| p.id == id) else {
            return false;
        };
        if pl.song_paths.iter().any(|p| p.eq_ignore_ascii_case(trimmed)) {
            return false;
        }
        pl.song_paths.push(trimmed.to_owned());
        true
    }

    pub fn remove_song(&mut self, id: &str, song_path: &str) -> bool {
        let Some(pl) = self.playlists.iter_mut().find(|p| p.id == id) else {
            return false;
        };
        let before = pl.song_paths.len();
        pl.song_paths.retain(|p| !p.eq_ignore_ascii_case(song_path));
        pl.song_paths.len() != before
    }

    pub fn replace_song_path(&mut self, old_path: &str, new_path: &str) -> bool {
        let old_trimmed = old_path.trim();
        let new_trimmed = new_path.trim();
        if old_trimmed.is_empty() || new_trimmed.is_empty() {
            return false;
        }
        let mut changed = false;
        for pl in &mut self.playlists {
            let mut next_paths: Vec<String> = Vec::with_capacity(pl.song_paths.len());
            for existing in pl.song_paths.drain(..) {
                let candidate = if existing.eq_ignore_ascii_case(old_trimmed) {
                    changed = true;
                    new_trimmed.to_owned()
                } else {
                    existing
                };
                if !next_paths
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&candidate))
                {
                    next_paths.push(candidate);
                }
            }
            pl.song_paths = next_paths;
        }
        changed
    }
}

fn try_read_store(path: &Path) -> Option<PlaylistStore> {
    let bytes = fs::read(path).ok()?;
    let mut store: PlaylistStore = serde_json::from_slice(&bytes).ok()?;
    if store.version == 0 {
        store.version = PLAYLISTS_VERSION;
    }
    Some(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "beats_playlists_test_{}_{}_{}_{}",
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
    fn playlist_crud_round_trip() {
        let dir = TempDir::new("crud");
        let mut store = PlaylistStore::default();
        let id = store.create("Road Trip").expect("create playlist");
        assert!(store.add_song(&id, r"D:\Music\a.mp3"));
        assert!(!store.add_song(&id, r"D:\Music\A.mp3"), "no duplicate song paths");
        assert!(store.rename(&id, "Long Drive"));
        store.save_to_folder(&dir.path).expect("save playlists");

        let loaded = PlaylistStore::load_from_folder(&dir.path).expect("load playlists");
        assert_eq!(loaded.playlists.len(), 1);
        assert_eq!(loaded.playlists[0].name, "Long Drive");
        assert_eq!(loaded.playlists[0].song_paths, vec![r"D:\Music\a.mp3"]);

        assert!(store.remove_song(&id, r"D:\Music\a.mp3"));
        assert!(store.delete(&id));
        store.save_to_folder(&dir.path).unwrap();
        let after = PlaylistStore::load_from_folder(&dir.path).unwrap();
        assert!(after.playlists.is_empty());
    }

    #[test]
    fn playlist_replace_song_path_updates_and_dedups() {
        let mut store = PlaylistStore::default();
        let id = store.create("Mix").unwrap();
        store.add_song(&id, r"D:\Music\old.mp3");
        assert!(store.replace_song_path(r"D:\Music\OLD.mp3", r"D:\Music\new.mp3"));
        assert_eq!(store.playlists[0].song_paths, vec![r"D:\Music\new.mp3"]);
    }

    #[test]
    fn corrupt_playlist_file_falls_back_to_bak() {
        let dir = TempDir::new("corrupt_bak");
        let mut first = PlaylistStore::default();
        first.create("Saved One").unwrap();
        first.save_to_folder(&dir.path).unwrap();

        let mut second = first.clone();
        second.create("Second One").unwrap();
        second.save_to_folder(&dir.path).unwrap();
        assert!(PlaylistStore::bak_path(&dir.path).exists());

        fs::write(PlaylistStore::file_path(&dir.path), b"{ broken json").unwrap();
        let recovered = PlaylistStore::load_from_folder(&dir.path).expect("recover from bak");
        assert_eq!(recovered, first);
    }
}
