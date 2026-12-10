//! Environment description attached to every result file, so numbers from
//! different machines are never mixed up.

use serde_json::{Value, json};

pub fn environment() -> Value {
    json!({
        "os": os_description(),
        "arch": std::env::consts::ARCH,
        "logical_cpus": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
        "total_ram_mb": total_ram_mb(),
        "refresh_hz": refresh_hz(),
        "build_profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "toolchain": toolchain(),
        "measured_at": crate::results::now_iso(),
    })
}

/// Which C runtime and linker built this binary. The product uses MSVC; the
/// prebuilt Phase 0 package is cross-compiled with MinGW-w64 (GNU), which can
/// shift the host process's own memory by a little. WebView2 is unaffected.
pub fn toolchain() -> &'static str {
    if cfg!(target_env = "msvc") {
        "msvc"
    } else if cfg!(all(windows, target_env = "gnu")) {
        "gnu (MinGW-w64, prebuilt package)"
    } else if cfg!(target_env = "gnu") {
        "gnu"
    } else {
        "other"
    }
}

/// True when these numbers may be reported in PERF.md as Windows numbers.
pub fn is_windows() -> bool {
    cfg!(windows)
}

#[cfg(windows)]
pub fn os_description() -> String {
    use windows::{Wdk::System::SystemServices::RtlGetVersion, Win32::System::SystemInformation::OSVERSIONINFOW};
    let mut v =
        OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    unsafe {
        let _ = RtlGetVersion(&mut v);
    }
    const KEY: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let ubr = crate::win::reg_dword(KEY, "UBR").unwrap_or(0);
    let display = crate::win::reg_string(KEY, "DisplayVersion").unwrap_or_default();
    let product = if v.dwBuildNumber >= 22_000 { "Windows 11" } else { "Windows 10" };
    format!("{product} {display} (build {}.{ubr}, NT {}.{})", v.dwBuildNumber, v.dwMajorVersion, v.dwMinorVersion)
}

#[cfg(not(windows))]
pub fn os_description() -> String {
    let pretty = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map(|v| v.trim_matches('"').to_string()))
        .unwrap_or_else(|| std::env::consts::OS.to_string());
    let kernel =
        std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default();
    format!("{pretty} (Linux {kernel}) - NOT a Windows measurement")
}

#[cfg(windows)]
fn total_ram_mb() -> u64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m) }.map(|_| m.ullTotalPhys / 1_048_576).unwrap_or(0)
}

#[cfg(not(windows))]
fn total_ram_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
        })
        .map(|kb| kb / 1024)
        .unwrap_or(0)
}

#[cfg(windows)]
pub fn refresh_hz() -> Option<u32> {
    crate::win::primary_refresh_hz()
}

#[cfg(not(windows))]
pub fn refresh_hz() -> Option<u32> {
    None
}
