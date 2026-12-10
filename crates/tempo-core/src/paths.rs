//! Where Tempo keeps its files.
//!
//! * Config (`%APPDATA%\Tempo`): settings, the developer token.
//! * Data (`%LOCALAPPDATA%\Tempo`): log file, the engine's WebView2 profile
//!   and extracted engine files.

use std::path::PathBuf;

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn home() -> PathBuf {
    env_dir("HOME").or_else(|| env_dir("USERPROFILE")).unwrap_or_else(|| PathBuf::from("."))
}

/// Roaming configuration: `%APPDATA%\Tempo` (or `~/.config/tempo`).
pub fn config_dir() -> PathBuf {
    if cfg!(windows) {
        env_dir("APPDATA").unwrap_or_else(home).join("Tempo")
    } else {
        env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config")).join("tempo")
    }
}

/// Local data: `%LOCALAPPDATA%\Tempo` (or `~/.local/share/tempo`).
pub fn data_dir() -> PathBuf {
    if cfg!(windows) {
        env_dir("LOCALAPPDATA").unwrap_or_else(home).join("Tempo")
    } else {
        env_dir("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local").join("share")).join("tempo")
    }
}

/// Where the Phase 0 token script put its developer token.
pub fn spike_config_dir() -> PathBuf {
    if cfg!(windows) {
        env_dir("APPDATA").unwrap_or_else(home).join("TempoSpike")
    } else {
        env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config")).join("tempo-spike")
    }
}

pub fn settings_file() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn log_file() -> PathBuf {
    data_dir().join("tempo.log")
}
