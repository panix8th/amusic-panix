//! Per-process memory sampling.
//!
//! Windows (what PERF.md reports):
//! * working set: `PROCESS_MEMORY_COUNTERS_EX2::WorkingSetSize`
//! * private working set (Task Manager's default "Memory" column):
//!   `PrivateWorkingSetSize` (Windows 10/11 22H2 + Sept 2023 update). On
//!   older builds it falls back to walking the working set with
//!   `QueryWorkingSet` and counting non-shareable pages.
//! * commit ("private bytes"): `PrivateUsage`
//!
//! Linux (only used to sanity-check the cross-platform spikes in CI-like
//! environments, never reported as a Windows number): `VmRSS` and `RssAnon`
//! from `/proc/<pid>/status`.

use serde_json::{Value, json};

use crate::results::{mb, mib, opt_mb};

#[derive(Debug, Clone)]
pub struct ProcMem {
    pub pid: u32,
    pub name: String,
    pub role: String,
    pub working_set: u64,
    pub private_ws: Option<u64>,
    /// How `private_ws` was obtained: "ex2", "page-walk", "rss-anon" or "n/a".
    pub private_ws_source: &'static str,
    pub commit: Option<u64>,
    pub peak_working_set: Option<u64>,
    pub cmdline: Option<String>,
}

impl ProcMem {
    pub fn to_json(&self) -> Value {
        json!({
            "pid": self.pid,
            "name": self.name,
            "role": self.role,
            "working_set_mb": mib(self.working_set),
            "private_ws_mb": self.private_ws.map(mib),
            "private_ws_source": self.private_ws_source,
            "commit_mb": self.commit.map(mib),
            "peak_working_set_mb": self.peak_working_set.map(mib),
        })
    }
}

/// A labelled set of process samples taken at one moment.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub label: String,
    pub procs: Vec<ProcMem>,
}

impl Snapshot {
    pub fn total_ws(&self) -> u64 {
        self.procs.iter().map(|p| p.working_set).sum()
    }

    /// Sum of private working sets; `None` if any process lacks the value.
    pub fn total_private_ws(&self) -> Option<u64> {
        self.procs.iter().map(|p| p.private_ws).sum()
    }

    pub fn total_commit(&self) -> Option<u64> {
        self.procs.iter().map(|p| p.commit).sum()
    }

    /// Private working set of processes whose role starts with `prefix`.
    pub fn private_ws_of(&self, prefix: &str) -> Option<u64> {
        let mut found = false;
        let mut sum = 0;
        for p in self.procs.iter().filter(|p| p.role.starts_with(prefix)) {
            found = true;
            sum += p.private_ws?;
        }
        found.then_some(sum)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "label": self.label,
            "process_count": self.procs.len(),
            "total_working_set_mb": mib(self.total_ws()),
            "total_private_ws_mb": self.total_private_ws().map(mib),
            "total_commit_mb": self.total_commit().map(mib),
            "processes": self.procs.iter().map(ProcMem::to_json).collect::<Vec<_>>(),
        })
    }

    pub fn print(&self) {
        println!("\n[mem-report] {}", self.label);
        println!("  {:>7}  {:<28} {:>9} {:>11} {:>9}", "pid", "role", "WS MB", "privWS MB", "commit");
        for p in &self.procs {
            println!(
                "  {:>7}  {:<28} {:>9} {:>11} {:>9}",
                p.pid,
                truncate(&p.role, 28),
                mb(p.working_set),
                opt_mb(p.private_ws),
                opt_mb(p.commit)
            );
        }
        println!(
            "  {:>7}  {:<28} {:>9} {:>11} {:>9}",
            "",
            "TOTAL",
            mb(self.total_ws()),
            opt_mb(self.total_private_ws()),
            opt_mb(self.total_commit())
        );
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n - 1).collect::<String>() + "~" }
}

/// Derive a short role from a Chromium child command line, e.g.
/// `--type=utility --utility-sub-type=audio.mojom.AudioService` => `utility:audio`.
pub fn role_from_cmdline(cmdline: &str) -> String {
    let arg = |name: &str| {
        cmdline.split_whitespace().find_map(|a| a.trim_matches('"').strip_prefix(name).map(str::to_string))
    };
    match arg("--type=").as_deref() {
        None => "browser".to_string(),
        Some("renderer") => {
            if cmdline.contains("--extension-process") {
                "renderer:extension".to_string()
            } else {
                "renderer".to_string()
            }
        }
        Some("gpu-process") => "gpu".to_string(),
        Some("crashpad-handler") => "crashpad".to_string(),
        Some("utility") => {
            let sub = arg("--utility-sub-type=").unwrap_or_default();
            let short = match sub.as_str() {
                s if s.contains("AudioService") => "audio",
                s if s.contains("NetworkService") => "network",
                s if s.contains("StorageService") => "storage",
                s if s.contains("Cdm") => "cdm",
                s if s.contains("MediaFoundation") => "media-foundation",
                s if s.contains("VideoCapture") => "video-capture",
                s if s.contains("DataDecoder") => "data-decoder",
                "" => "unknown",
                s => s.rsplit('.').next().unwrap_or(s),
            };
            format!("utility:{short}")
        }
        Some(other) => other.to_string(),
    }
}

pub fn self_pid() -> u32 {
    std::process::id()
}

pub use imp::{descendants, process_list, sample, trim_self_working_set};

/// One row of the OS process table.
#[derive(Debug, Clone)]
pub struct ProcEntry {
    pub pid: u32,
    pub ppid: u32,
    pub exe: String,
}

/// Sample a list of `(pid, role)` pairs plus this process (role `host`).
pub fn snapshot(label: &str, pids: &[(u32, String)]) -> Snapshot {
    let mut procs = Vec::new();
    let me = self_pid();
    if let Some(mut p) = sample(me) {
        p.role = "host".to_string();
        procs.push(p);
    }
    for (pid, role) in pids {
        if *pid == me || procs.iter().any(|p| p.pid == *pid) {
            continue;
        }
        if let Some(mut p) = sample(*pid) {
            if p.role.is_empty() {
                p.role = role.clone();
            }
            procs.push(p);
        }
    }
    Snapshot { label: label.to_string(), procs }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    use windows::{
        Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS},
        Win32::{
            Foundation::{CloseHandle, HANDLE, UNICODE_STRING},
            System::{
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
                },
                ProcessStatus::{
                    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
                    PROCESS_MEMORY_COUNTERS_EX2, QueryWorkingSet,
                },
                Threading::{
                    GetCurrentProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION,
                    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ, QueryFullProcessImageNameW,
                    SetProcessWorkingSetSize,
                },
            },
        },
        core::PWSTR,
    };

    use super::{ProcEntry, ProcMem, role_from_cmdline};

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// Open with VM read rights if allowed (needed for the page walk),
    /// otherwise with limited query rights (enough for counters).
    fn open(pid: u32) -> Option<(Handle, bool)> {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) {
                return Some((Handle(h), true));
            }
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok().map(|h| (Handle(h), false))
        }
    }

    pub fn sample(pid: u32) -> Option<ProcMem> {
        let (handle, vm_read) = open(pid)?;
        let mut ex2: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        ex2.cb = size;
        let ok = unsafe {
            GetProcessMemoryInfo(
                handle.0,
                &mut ex2 as *mut PROCESS_MEMORY_COUNTERS_EX2 as *mut PROCESS_MEMORY_COUNTERS,
                size,
            )
        }
        .is_ok();
        if !ok {
            // Pre-EX2 systems reject the bigger struct: retry with EX.
            let mut ex: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            ex.cb = size;
            unsafe {
                GetProcessMemoryInfo(
                    handle.0,
                    &mut ex as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                    size,
                )
            }
            .ok()?;
            ex2.WorkingSetSize = ex.WorkingSetSize;
            ex2.PeakWorkingSetSize = ex.PeakWorkingSetSize;
            ex2.PrivateUsage = ex.PrivateUsage;
        }
        let (private_ws, source) = if ex2.PrivateWorkingSetSize > 0 {
            (Some(ex2.PrivateWorkingSetSize as u64), "ex2")
        } else if vm_read {
            match private_ws_page_walk(handle.0) {
                Some(v) => (Some(v), "page-walk"),
                None => (None, "n/a"),
            }
        } else {
            (None, "n/a")
        };
        let cmdline = command_line(handle.0);
        let name = image_name(handle.0).unwrap_or_default();
        let role = match &cmdline {
            Some(c) if name.eq_ignore_ascii_case("msedgewebview2.exe") => role_from_cmdline(c),
            _ => String::new(),
        };
        Some(ProcMem {
            pid,
            name,
            role,
            working_set: ex2.WorkingSetSize as u64,
            private_ws,
            private_ws_source: source,
            commit: Some(ex2.PrivateUsage as u64),
            peak_working_set: Some(ex2.PeakWorkingSetSize as u64),
            cmdline,
        })
    }

    /// Count working-set pages that are not shareable (Task Manager's
    /// definition of "private working set").
    fn private_ws_page_walk(h: HANDLE) -> Option<u64> {
        let mut entries: usize = 64 * 1024;
        for _ in 0..4 {
            let mut buf = vec![0usize; entries + 1];
            let bytes = (buf.len() * std::mem::size_of::<usize>()) as u32;
            let res = unsafe { QueryWorkingSet(h, buf.as_mut_ptr() as *mut c_void, bytes) };
            if res.is_ok() {
                let n = buf[0].min(buf.len() - 1);
                // PSAPI_WORKING_SET_BLOCK: bit 8 = Shared.
                let private = buf[1..=n].iter().filter(|f| (**f >> 8) & 1 == 0).count();
                return Some(private as u64 * 4096);
            }
            entries = buf[0].max(entries * 2) + 4096;
        }
        None
    }

    fn image_name(h: HANDLE) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size) }.ok()?;
        let path = String::from_utf16_lossy(&buf[..size as usize]);
        Some(path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string())
    }

    fn command_line(h: HANDLE) -> Option<String> {
        // ProcessCommandLineInformation, available with limited query rights.
        const PROCESS_COMMAND_LINE_INFORMATION: PROCESSINFOCLASS = PROCESSINFOCLASS(60);
        let mut len = 0u32;
        unsafe {
            let _ = NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, std::ptr::null_mut(), 0, &mut len);
        }
        if len == 0 || len > (1 << 20) {
            return None;
        }
        // u64 storage keeps the UNICODE_STRING header aligned.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let status = unsafe {
            NtQueryInformationProcess(
                h,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr() as *mut c_void,
                len,
                &mut len,
            )
        };
        if status.0 < 0 {
            return None;
        }
        let us = unsafe { &*(buf.as_ptr() as *const UNICODE_STRING) };
        if us.Buffer.is_null() || us.Length == 0 {
            return None;
        }
        let chars = unsafe { std::slice::from_raw_parts(us.Buffer.0, (us.Length / 2) as usize) };
        Some(String::from_utf16_lossy(chars))
    }

    pub fn process_list() -> Vec<ProcEntry> {
        let mut out = Vec::new();
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return out;
        };
        let snap = Handle(snap);
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if unsafe { Process32FirstW(snap.0, &mut entry) }.is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                out.push(ProcEntry {
                    pid: entry.th32ProcessID,
                    ppid: entry.th32ParentProcessID,
                    exe: String::from_utf16_lossy(&entry.szExeFile[..len]),
                });
                if unsafe { Process32NextW(snap.0, &mut entry) }.is_err() {
                    break;
                }
            }
        }
        out
    }

    /// All processes below `root` in the parent/child tree.
    pub fn descendants(root: u32) -> Vec<ProcEntry> {
        let all = process_list();
        let mut found: Vec<ProcEntry> = Vec::new();
        let mut frontier = vec![root];
        while let Some(parent) = frontier.pop() {
            for p in all.iter().filter(|p| p.ppid == parent && p.pid != root) {
                if !found.iter().any(|f| f.pid == p.pid) {
                    found.push(p.clone());
                    frontier.push(p.pid);
                }
            }
        }
        found
    }

    /// Ask Windows to trim this process' working set (what the real app
    /// will do when minimized to tray). Pages fault back in on use.
    pub fn trim_self_working_set() {
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::fs;

    use super::{ProcEntry, ProcMem};

    fn status_kb(status: &str, key: &str) -> Option<u64> {
        status
            .lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
            .map(|kb| kb * 1024)
    }

    pub fn sample(pid: u32) -> Option<ProcMem> {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let name =
            status.lines().find_map(|l| l.strip_prefix("Name:")).map(|s| s.trim().to_string()).unwrap_or_default();
        let cmdline = fs::read(format!("/proc/{pid}/cmdline"))
            .ok()
            .map(|b| String::from_utf8_lossy(&b).replace('\0', " ").trim().to_string());
        let anon = status_kb(&status, "RssAnon:");
        Some(ProcMem {
            pid,
            name,
            role: String::new(),
            working_set: status_kb(&status, "VmRSS:").unwrap_or(0),
            private_ws: anon,
            private_ws_source: if anon.is_some() { "rss-anon" } else { "n/a" },
            commit: None,
            peak_working_set: status_kb(&status, "VmHWM:"),
            cmdline,
        })
    }

    pub fn process_list() -> Vec<ProcEntry> {
        let mut out = Vec::new();
        let Ok(dir) = fs::read_dir("/proc") else {
            return out;
        };
        for entry in dir.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            // pid (comm) state ppid ...; comm may contain spaces.
            let Some(close) = stat.rfind(')') else {
                continue;
            };
            let exe = stat[stat.find('(').map_or(0, |i| i + 1)..close].to_string();
            let ppid = stat[close + 1..].split_whitespace().nth(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            out.push(ProcEntry { pid, ppid, exe });
        }
        out
    }

    pub fn descendants(root: u32) -> Vec<ProcEntry> {
        let all = process_list();
        let mut found: Vec<ProcEntry> = Vec::new();
        let mut frontier = vec![root];
        while let Some(parent) = frontier.pop() {
            for p in all.iter().filter(|p| p.ppid == parent && p.pid != root) {
                if !found.iter().any(|f| f.pid == p.pid) {
                    found.push(p.clone());
                    frontier.push(p.pid);
                }
            }
        }
        found
    }

    pub fn trim_self_working_set() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        assert_eq!(role_from_cmdline("msedgewebview2.exe --embedded-browser-webview=1"), "browser");
        assert_eq!(role_from_cmdline("x --type=renderer --foo"), "renderer");
        assert_eq!(role_from_cmdline("x --type=gpu-process"), "gpu");
        assert_eq!(role_from_cmdline("x --type=utility --utility-sub-type=audio.mojom.AudioService"), "utility:audio");
        assert_eq!(
            role_from_cmdline("x --type=utility --utility-sub-type=media.mojom.CdmServiceBroker"),
            "utility:cdm"
        );
        assert_eq!(role_from_cmdline("x --type=crashpad-handler"), "crashpad");
    }

    #[test]
    fn samples_self() {
        let s = snapshot("self", &[]);
        assert_eq!(s.procs.len(), 1);
        assert!(s.procs[0].working_set > 0);
        assert_eq!(s.procs[0].role, "host");
    }
}
