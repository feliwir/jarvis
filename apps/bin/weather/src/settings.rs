//! What the window remembers between runs: the place and the unit, in
//! `~/.config/weather/settings.json`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::api::Place;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub place: Option<Place>,
    /// °F (and mph) rather than °C (and km/h).
    #[serde(default)]
    pub fahrenheit: bool,
}

/// Where they are kept: under `$XDG_CONFIG_HOME`, or `$HOME/.config`.
pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|dir| !dir.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    Some(base.join("weather").join("settings.json"))
}

impl Settings {
    /// The settings kept at `path`; the defaults if there are none or
    /// they cannot be read.
    pub fn load(path: Option<&PathBuf>) -> Self {
        path.and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Keeps them at `path`; a failure is only reported, as the window
    /// works on without.
    pub fn save(&self, path: Option<&PathBuf>) {
        let Some(path) = path else { return };
        let saved = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
                std::fs::write(path, text + "\n")
            });
        if let Err(error) = saved {
            eprintln!(
                "weather: cannot keep the settings in {}: {error}",
                path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_kept_and_read_back() {
        let dir = std::env::temp_dir().join(format!("weather-settings-{}", std::process::id()));
        let path = dir.join("weather").join("settings.json");
        assert_eq!(Settings::load(Some(&path)), Settings::default());
        let settings = Settings {
            place: Some(Place {
                name: "Paris".into(),
                region: Some("Texas".into()),
                country: Some("United States".into()),
                latitude: 33.66,
                longitude: -95.56,
            }),
            fahrenheit: true,
        };
        settings.save(Some(&path));
        assert_eq!(Settings::load(Some(&path)), settings);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
