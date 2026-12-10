//! A tiny log file (`%LOCALAPPDATA%\Tempo\tempo.log`), so problems on a PC
//! nobody can watch can still be diagnosed. Secrets never go in here.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

static LOG: OnceLock<Mutex<Option<(File, PathBuf)>>> = OnceLock::new();
const MAX_BYTES: u64 = 1024 * 1024;

/// Open the log file. A file over 1 MB is moved to `tempo.log.old` first.
pub fn init(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    let file = OpenOptions::new().create(true).append(true).open(path).ok();
    let slot = LOG.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = file.map(|f| (f, path.to_path_buf()));
    }
}

pub fn path() -> Option<PathBuf> {
    LOG.get()?.lock().ok()?.as_ref().map(|(_, p)| p.clone())
}

pub fn write(level: &str, msg: &str) {
    let line = format!("{} {level:5} {msg}\n", crate::fmt::datetime_utc(crate::fmt::unix_secs()));
    if cfg!(debug_assertions) {
        eprint!("{line}");
    }
    if let Some(slot) = LOG.get()
        && let Ok(mut guard) = slot.lock()
        && let Some((file, _)) = guard.as_mut()
    {
        let _ = file.write_all(line.as_bytes());
    }
}

#[macro_export]
macro_rules! log_info {
    ($($t:tt)*) => { $crate::log::write("INFO", &format!($($t)*)) };
}

#[macro_export]
macro_rules! log_warn {
    ($($t:tt)*) => { $crate::log::write("WARN", &format!($($t)*)) };
}

#[macro_export]
macro_rules! log_error {
    ($($t:tt)*) => { $crate::log::write("ERROR", &format!($($t)*)) };
}
