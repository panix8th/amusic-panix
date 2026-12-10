//! User settings, stored as JSON in the config folder.

use std::{io, path::Path};

use serde_json::{Value, json};

/// Who plays the music.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The official Apple Music app plays (Lossless / Hi-Res per its settings);
    /// Tempo shows and controls it. No WebView runs.
    Companion,
    /// Tempo's own engine (MusicKit JS in a hidden WebView2), AAC 256 kbps.
    Builtin,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Companion => "companion",
            Mode::Builtin => "builtin",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "companion" => Some(Mode::Companion),
            "builtin" => Some(Mode::Builtin),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub mode: Mode,
    /// Apple Music storefront (two-letter, lower case). `None`: ask Apple or
    /// derive it from the Windows region.
    pub storefront: Option<String>,
    /// Built-in volume, 0.0 to 1.0.
    pub volume: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { mode: Mode::Companion, storefront: None, volume: 0.8 }
    }
}

impl Settings {
    pub fn from_json(v: &Value) -> Settings {
        let d = Settings::default();
        Settings {
            mode: v["mode"].as_str().and_then(Mode::parse).unwrap_or(d.mode),
            storefront: v["storefront"]
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_lowercase())),
            volume: v["volume"].as_f64().filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 1.0)).unwrap_or(d.volume),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({ "mode": self.mode.as_str(), "storefront": self.storefront, "volume": self.volume })
    }

    /// Missing or unreadable files give the defaults.
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .map(|v| Settings::from_json(&v))
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(&self.to_json()).map_err(io::Error::other)?;
        // Write then rename, so a crash never leaves a half-written file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_validation() {
        let s = Settings { mode: Mode::Builtin, storefront: Some("de".into()), volume: 0.5 };
        assert_eq!(Settings::from_json(&s.to_json()), s);

        let odd = Settings::from_json(&json!({"mode": "loud", "storefront": "Germany", "volume": 7}));
        assert_eq!(odd.mode, Mode::Companion);
        assert_eq!(odd.storefront, None);
        assert_eq!(odd.volume, 1.0);
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("tempo-settings-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        let s = Settings { mode: Mode::Builtin, storefront: Some("us".into()), volume: 0.25 };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        assert_eq!(Settings::load(&dir.join("missing.json")), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
