//! Phase 0 companion spike: read and control the official Apple Music app
//! for Windows (Companion Mode). Throwaway code.

mod logic;

#[cfg(windows)]
mod gsmtc;
#[cfg(windows)]
mod scenarios;
#[cfg(windows)]
mod uia;

#[cfg(windows)]
fn main() {
    std::process::exit(scenarios::main());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("spike-companion needs Windows (SMTC, UI Automation). Run it on Windows 10 22H2 or Windows 11.");
    std::process::exit(2);
}
