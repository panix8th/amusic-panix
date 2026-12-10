//! Tempo's Built-in engine: MusicKit JS v3 in a hidden WebView2.
//!
//! The engine runs on its own thread (an STA with a Win32 message loop) and
//! owns every WebView2 object. Tempo sends JSON commands with [`Engine::call`]
//! and receives [`EngineEvent`]s through the callback given to
//! [`Engine::start`]. The page and the WebView2 loader are embedded in the
//! exe and unpacked to `%LOCALAPPDATA%\Tempo\engine` on first use.

use std::path::PathBuf;

use serde_json::Value;

#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// The engine page loaded and accepts commands.
    Ready,
    /// A page event: `state`, `nowPlaying`, `time`, `authorized`, `authError`,
    /// `error`, `bitrate`, `codec`, `keySystem`, `authStatus`, `log`.
    Page { name: String, data: Value },
    /// The answer to a command sent with [`Engine::call`].
    Reply { id: u64, cmd: String, ok: bool, data: Value, error: String },
    /// A WebView2 process failed or the page did not load. Restart the engine.
    Crashed(String),
    /// The user closed the sign-in window.
    SignInClosed,
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// `%LOCALAPPDATA%\Tempo`; the engine uses `engine\` below it.
    pub data_dir: PathBuf,
    /// Extra Chromium switches (empty by default).
    pub browser_args: String,
    /// Window title of the sign-in window.
    pub title: String,
}

#[cfg(windows)]
mod assets;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod loader;

#[cfg(windows)]
pub use host::Engine;

/// Stand-in on other systems: the engine needs WebView2.
#[cfg(not(windows))]
pub struct Engine;

#[cfg(not(windows))]
impl Engine {
    pub fn start(
        _cfg: EngineConfig,
        _on_event: impl Fn(EngineEvent) + Send + Sync + 'static,
    ) -> Result<Engine, String> {
        Err("The Built-in engine needs Windows (WebView2).".to_string())
    }
    pub fn call(&self, _cmd: &str, _args: Value) -> u64 {
        0
    }
    pub fn show_signin(&self, _show: bool) {}
    pub fn memory_low(&self, _low: bool) {}
    pub fn shutdown(self) {}
}
