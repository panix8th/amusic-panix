//! Platform-independent core of Tempo: where files live, settings, the log
//! file, synced-lyrics parsing and small formatting helpers.

pub mod fmt;
pub mod log;
pub mod lyrics;
pub mod paths;
pub mod settings;

/// Application version shown in the UI and sent as the MusicKit app build.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
