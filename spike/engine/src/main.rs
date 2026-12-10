//! Phase 0 engine spike: a hidden WebView2 that plays Apple Music through
//! MusicKit JS v3, plus the measurements the spec asks for. Throwaway code.

mod browser_args;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod scenarios;
#[cfg(windows)]
mod smtc;

#[cfg(windows)]
fn main() {
    std::process::exit(scenarios::main());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("spike-engine needs Windows (WebView2). Build and run it on Windows 10 22H2 or Windows 11.");
    std::process::exit(2);
}
