//! System settings (`docs/behaviour.md`, "Settings"): the few things
//! people truly differ on, changed in Settings or in the program they
//! concern, and the same everywhere.
//!
//! They live in one file, `$XDG_CONFIG_HOME/settings/settings` (else
//! `~/.config/…`), a line `name<TAB>value` each, written safely
//! ([`keep::write_safely`](crate::keep::write_safely)). A program reads
//! them with a [`Store`], which notices when another program changed
//! them ([`Store::changed`], from its tick), so a change takes effect at
//! once everywhere.
//!
//! The scale is not here: it is the desktop's, asked of it
//! (`appinfo::desktop::scale`).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The size of thumbnails in lists (Files'), in units: the screen's scale
/// makes them larger as it makes everything larger.
pub mod thumbnails {
    /// The setting's name.
    pub const NAME: &str = "thumbnails";
    /// The sizes there are, and what they are called.
    pub const SIZES: [(f64, &str); 6] = [
        (24.0, "Smallest"),
        (32.0, "Small"),
        (48.0, "Medium"),
        (64.0, "Large"),
        (96.0, "Larger"),
        (128.0, "Largest"),
    ];
    /// The size they have until changed.
    pub const DEFAULT: f64 = 32.0;

    /// Which of `SIZES` is nearest `size`.
    pub fn index(size: f64) -> usize {
        (0..SIZES.len())
            .min_by(|&a, &b| {
                (SIZES[a].0 - size)
                    .abs()
                    .total_cmp(&(SIZES[b].0 - size).abs())
            })
            .unwrap_or(0)
    }
}

/// The settings, as last read from their file.
pub struct Store {
    path: PathBuf,
    /// The file's time when read, to notice another program's change.
    read: Option<SystemTime>,
    values: BTreeMap<String, String>,
}

impl Store {
    /// The user's settings.
    pub fn system() -> Store {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map_or_else(|| PathBuf::from("/"), PathBuf::from)
                    .join(".config")
            });
        Store::at(config.join("settings").join("settings"))
    }

    /// The settings in the file at `path` (for tests, say).
    pub fn at(path: impl Into<PathBuf>) -> Store {
        let mut store = Store {
            path: path.into(),
            read: None,
            values: BTreeMap::new(),
        };
        store.reread();
        store
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The setting `name`, if set.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// The setting `name` as a number, else `default`.
    pub fn number(&self, name: &str, default: f64) -> f64 {
        self.get(name)
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite())
            .unwrap_or(default)
    }

    /// Sets `name` to `value` and writes the settings, as they are now
    /// in the file with this one changed.
    pub fn set(&mut self, name: &str, value: &str) -> io::Result<()> {
        self.reread();
        self.values.insert(name.to_string(), value.to_string());
        let text: String = self
            .values
            .iter()
            .map(|(name, value)| format!("{name}\t{value}\n"))
            .collect();
        crate::keep::write_safely(&self.path, text.as_bytes())?;
        self.read = modified(&self.path);
        Ok(())
    }

    /// Reads the file again if another program changed it since; says
    /// whether it did.
    pub fn changed(&mut self) -> bool {
        if modified(&self.path) == self.read {
            return false;
        }
        let before = self.values.clone();
        self.reread();
        self.values != before
    }

    fn reread(&mut self) {
        self.read = modified(&self.path);
        self.values = std::fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_changed_by_one_program_reaches_another() {
        let folder = std::env::temp_dir().join(format!("ui-settings-{}", std::process::id()));
        let path = folder.join("settings");
        let mut one = Store::at(&path);
        let mut other = Store::at(&path);
        assert_eq!(one.number(thumbnails::NAME, thumbnails::DEFAULT), 32.0);
        one.set(thumbnails::NAME, "64").unwrap();
        one.set("other", "kept").unwrap();
        assert!(!one.changed(), "its own change is known");
        // Times may be coarse: written again later, it is seen.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(other.changed());
        assert_eq!(other.number(thumbnails::NAME, 32.0), 64.0);
        other.set(thumbnails::NAME, "96").unwrap();
        assert_eq!(Store::at(&path).get("other"), Some("kept"));
        assert_eq!(thumbnails::index(96.0), 4);
        assert_eq!(thumbnails::index(50.0), 2);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
