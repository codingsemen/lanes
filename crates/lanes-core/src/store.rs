//! Loading and saving `settings.json` atomically, with recovery from corrupt files
//! and detection of edits made outside the app (e.g. in Notepad).

use crate::settings::Settings;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Per-user data folder: `%APPDATA%\Lanes` on Windows, `~/.config/Lanes` elsewhere.
/// `LANES_HOME` (or the older `LOCAL_DESKTOP_HOME`) overrides it (portable installs, tests).
pub fn data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("LANES_HOME").or_else(|| std::env::var_os("LOCAL_DESKTOP_HOME")) {
        return PathBuf::from(p);
    }
    base_dir().join(crate::brand::ID)
}

fn base_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.unwrap_or_else(std::env::temp_dir)
}

/// Moves the pre-rebrand data folder (`local-desktop`) to the new name once. Returns true if moved.
pub fn migrate_legacy_data_dir() -> bool {
    if std::env::var_os("LANES_HOME").is_some() || std::env::var_os("LOCAL_DESKTOP_HOME").is_some() {
        return false;
    }
    let (old, new) = (base_dir().join(crate::brand::LEGACY_ID), base_dir().join(crate::brand::ID));
    old.is_dir() && !new.exists() && fs::rename(&old, &new).is_ok()
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    /// No file existed; defaults were written.
    Created,
    /// File loaded. Warnings list values that were repaired (and saved back).
    Loaded { warnings: Vec<String> },
    /// File was unreadable; it was moved aside and defaults were written.
    Recovered { error: String, backup: PathBuf },
}

pub struct SettingsStore {
    path: PathBuf,
    seen_modified: Option<SystemTime>,
}

impl SettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into(), seen_modified: None }
    }

    pub fn default_path() -> PathBuf {
        data_dir().join("settings.json")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&mut self) -> io::Result<(Settings, LoadOutcome)> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let s = Settings::default();
                self.save(&s)?;
                return Ok((s, LoadOutcome::Created));
            }
            Err(e) => return Err(e),
        };

        match serde_json::from_str::<Settings>(&text) {
            Ok(mut s) => {
                let warnings = s.normalize();
                if !warnings.is_empty() {
                    self.save(&s)?;
                } else {
                    self.seen_modified = modified(&self.path);
                }
                Ok((s, LoadOutcome::Loaded { warnings }))
            }
            Err(e) => {
                let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let backup = self.path.with_extension(format!("json.corrupt-{stamp}"));
                fs::rename(&self.path, &backup)?;
                let s = Settings::default();
                self.save(&s)?;
                Ok((s, LoadOutcome::Recovered { error: e.to_string(), backup }))
            }
        }
    }

    /// Re-reads after an outside edit. Unlike `load`, a broken file is left untouched (the user is
    /// probably mid-edit) and reported as an error; the caller keeps its current settings.
    pub fn reload(&mut self) -> Result<(Settings, Vec<String>), String> {
        self.seen_modified = modified(&self.path);
        let text = fs::read_to_string(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        let mut s: Settings = serde_json::from_str(&text)
            .map_err(|e| format!("{}: {e} (keeping previous settings)", self.path.display()))?;
        let warnings = s.normalize();
        if !warnings.is_empty() {
            self.save(&s).map_err(|e| e.to_string())?;
        }
        Ok((s, warnings))
    }

    /// Writes to a temp file and renames it over the target, so a crash never leaves half a file.
    pub fn save(&mut self, settings: &Settings) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            serde_json::to_writer_pretty(&mut f, settings)?;
            f.write_all(b"\n")?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &self.path)?;
        self.seen_modified = modified(&self.path);
        Ok(())
    }

    /// True if the file changed since this store last read or wrote it.
    pub fn changed_on_disk(&self) -> bool {
        match (modified(&self.path), self.seen_modified) {
            (Some(now), Some(seen)) => now != seen,
            (Some(_), None) => true,
            _ => false,
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn missing_file_creates_defaults() {
        let dir = TempDir::new("store-missing");
        let mut store = SettingsStore::new(dir.path().join("sub/settings.json"));
        let (s, outcome) = store.load().unwrap();
        assert_eq!(outcome, LoadOutcome::Created);
        assert_eq!(s, Settings::default());
        assert!(store.path().exists());
        assert!(!store.changed_on_disk());
    }

    #[test]
    fn round_trip_persists_desktop_count() {
        let dir = TempDir::new("store-roundtrip");
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(&path);
        let (mut s, _) = store.load().unwrap();
        s.set_desktop_count(3);
        store.save(&s).unwrap();

        let (loaded, outcome) = SettingsStore::new(&path).load().unwrap();
        assert_eq!(loaded.desktop_count, 3);
        assert_eq!(outcome, LoadOutcome::Loaded { warnings: vec![] });
    }

    #[test]
    fn corrupt_file_is_backed_up_and_replaced() {
        let dir = TempDir::new("store-corrupt");
        let path = dir.path().join("settings.json");
        fs::write(&path, "{ not json").unwrap();
        let (s, outcome) = SettingsStore::new(&path).load().unwrap();
        assert_eq!(s, Settings::default());
        match outcome {
            LoadOutcome::Recovered { backup, .. } => assert_eq!(fs::read_to_string(backup).unwrap(), "{ not json"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn invalid_values_are_repaired_and_saved() {
        let dir = TempDir::new("store-repair");
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"desktop_count": 0}"#).unwrap();
        let (s, outcome) = SettingsStore::new(&path).load().unwrap();
        assert_eq!(s.desktop_count, 1);
        assert!(matches!(outcome, LoadOutcome::Loaded { ref warnings } if warnings.len() == 1));
        assert!(fs::read_to_string(&path).unwrap().contains(r#""desktop_count": 1"#));
    }

    #[test]
    fn external_edit_is_detected() {
        let dir = TempDir::new("store-watch");
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(&path);
        store.load().unwrap();
        assert!(!store.changed_on_disk());
        // Make sure the timestamp differs even on coarse file systems.
        let later = SystemTime::now() + std::time::Duration::from_secs(5);
        fs::write(&path, r#"{"desktop_count": 3}"#).unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(later).unwrap();
        assert!(store.changed_on_disk());
        let (s, _) = store.reload().unwrap();
        assert_eq!(s.desktop_count, 3);
        assert!(!store.changed_on_disk());
    }

    #[test]
    fn reload_keeps_broken_file_untouched() {
        let dir = TempDir::new("store-reload-broken");
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(&path);
        store.load().unwrap();
        fs::write(&path, r#"{"desktop_count": 3,"#).unwrap();
        assert!(store.reload().unwrap_err().contains("keeping previous settings"));
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"desktop_count": 3,"#);
        assert!(!store.changed_on_disk(), "the same broken version is reported only once");
    }
}
