//! Shared helpers for the Phase 0 spikes.
//!
//! Throwaway code: it exists to measure things, so it favours clarity and
//! honest reporting over abstraction. Every number it prints must come from
//! an OS API, never from an estimate.

pub mod args;
pub mod img;
pub mod mem;
pub mod prompt;
pub mod results;
pub mod stats;
pub mod sysinfo;
pub mod tokens;
#[cfg(windows)]
pub mod win;

/// Simple string error used by all spikes.
pub type Res<T> = Result<T, String>;

/// Convert any displayable error into a `String` error with context.
pub trait Context<T> {
    fn ctx(self, what: &str) -> Res<T>;
}

impl<T, E: std::fmt::Display> Context<T> for Result<T, E> {
    fn ctx(self, what: &str) -> Res<T> {
        self.map_err(|e| format!("{what}: {e}"))
    }
}

impl<T> Context<T> for Option<T> {
    fn ctx(self, what: &str) -> Res<T> {
        self.ok_or_else(|| format!("{what}: missing"))
    }
}
