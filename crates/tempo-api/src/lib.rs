//! Network and credentials for Tempo. Every Apple Music API call is made
//! here, in Rust (the engine WebView only plays audio).

pub mod apple;
pub mod b64;
pub mod devtoken;
pub mod lrclib;
pub mod pkcs8;
pub mod secrets;

pub use reqwest;

/// User-Agent for third-party services (LRCLIB asks clients to identify).
pub const USER_AGENT: &str = concat!("Tempo/", env!("CARGO_PKG_VERSION"), " (Apple Music client for Windows)");
