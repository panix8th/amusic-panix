//! Companion Mode: the official Apple Music app plays (Lossless and Hi-Res
//! Lossless per its own settings); Tempo reads and controls its Windows media
//! session (Global System Media Transport Controls). No WebView runs.
//!
//! [`Companion::start`] runs a small watcher thread. It reports what plays
//! through [`CompanionEvent`]s and carries out [`CompanionCmd`]s.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Controls {
    pub play_pause: bool,
    pub next: bool,
    pub previous: bool,
    pub seek: bool,
    pub shuffle: bool,
    pub repeat: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    Off,
    One,
    All,
}

#[derive(Clone, Debug)]
pub enum CompanionEvent {
    /// Whether the Apple Music app has a media session right now.
    Session {
        connected: bool,
        app_id: Option<String>,
    },
    /// A new track (artwork: the app's thumbnail, JPEG or PNG).
    Track {
        track: Track,
        artwork: Option<Vec<u8>>,
    },
    Playback {
        playing: bool,
        shuffle: Option<bool>,
        repeat: Option<Repeat>,
        controls: Controls,
    },
    /// Position as of `updated_unix_ms`; extrapolate with [`position_now`].
    Timeline {
        position_ms: i64,
        duration_ms: i64,
        updated_unix_ms: i64,
    },
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompanionCmd {
    TogglePlayPause,
    Next,
    Previous,
    /// Position in milliseconds.
    Seek(i64),
    Shuffle(bool),
    Repeat(Repeat),
}

/// Where playback is now if it kept playing since the app's last update.
/// Media sessions report the position only now and then; readers extrapolate.
pub fn position_now(position_ms: i64, updated_unix_ms: i64, now_unix_ms: i64, playing: bool, duration_ms: i64) -> i64 {
    let p = if playing { position_ms + (now_unix_ms - updated_unix_ms).max(0) } else { position_ms };
    if duration_ms > 0 { p.clamp(0, duration_ms) } else { p.max(0) }
}

#[cfg(windows)]
mod watcher;
#[cfg(windows)]
pub use watcher::{Companion, open_apple_music};

/// Stand-in on other systems: Companion Mode reads a Windows API.
#[cfg(not(windows))]
pub struct Companion;

#[cfg(not(windows))]
impl Companion {
    pub fn start(on_event: impl Fn(CompanionEvent) + Send + 'static) -> Companion {
        on_event(CompanionEvent::Error("Companion Mode needs Windows.".into()));
        Companion
    }
    pub fn send(&self, _cmd: CompanionCmd) {}
    pub fn stop(self) {}
}

#[cfg(not(windows))]
pub fn open_apple_music(_known_app_id: Option<&str>) -> Result<(), String> {
    Err("The Apple Music app runs on Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extrapolates_only_while_playing() {
        assert_eq!(position_now(10_000, 1_000, 3_500, true, 200_000), 12_500);
        assert_eq!(position_now(10_000, 1_000, 3_500, false, 200_000), 10_000);
        assert_eq!(position_now(199_000, 0, 5_000, true, 200_000), 200_000);
        assert_eq!(position_now(5_000, 9_000, 1_000, true, 0), 5_000);
    }
}
