//! Small Windows helpers: message box, file picker, opening things, region.

use std::path::PathBuf;

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;

    use windows::{
        Win32::{
            Globalization::GetUserDefaultGeoName,
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            },
            UI::{
                Shell::{
                    Common::COMDLG_FILTERSPEC, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog,
                    SIGDN_FILESYSPATH, ShellExecuteW,
                },
                WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW, SW_SHOWNORMAL},
            },
        },
        core::{PCWSTR, w},
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn message_box(title: &str, text: &str) {
        let (t, m) = (wide(title), wide(text));
        unsafe {
            MessageBoxW(None, PCWSTR(m.as_ptr()), PCWSTR(t.as_ptr()), MB_OK | MB_ICONERROR);
        }
    }

    pub fn pick_key_file() -> Option<PathBuf> {
        unsafe {
            // Already initialised on the UI thread by winit; harmless if so.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let filters = [
                COMDLG_FILTERSPEC { pszName: w!("MusicKit key (*.p8)"), pszSpec: w!("*.p8") },
                COMDLG_FILTERSPEC { pszName: w!("All files (*.*)"), pszSpec: w!("*.*") },
            ];
            let _ = dialog.SetFileTypes(&filters);
            let _ = dialog.SetTitle(w!("Choose your MusicKit key"));
            if let Ok(opts) = dialog.GetOptions() {
                let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
            }
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = name.to_string().ok();
            CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
            path.map(PathBuf::from)
        }
    }

    pub fn open(target: &str) -> Result<(), String> {
        let (verb, file) = (wide("open"), wide(target));
        let r = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(file.as_ptr()), None, None, SW_SHOWNORMAL) };
        if r.0 as isize > 32 { Ok(()) } else { Err(format!("Windows could not open {target}")) }
    }

    /// Two-letter country of the Windows region, lower case.
    pub fn region() -> Option<String> {
        let mut buf = [0u16; 16];
        let n = unsafe { GetUserDefaultGeoName(&mut buf) };
        if n <= 1 {
            return None;
        }
        let code = String::from_utf16_lossy(&buf[..(n as usize - 1)]).to_ascii_lowercase();
        (code.len() == 2 && code.bytes().all(|b| b.is_ascii_lowercase())).then_some(code)
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    pub fn message_box(title: &str, text: &str) {
        eprintln!("{title}: {text}");
    }

    pub fn pick_key_file() -> Option<PathBuf> {
        None
    }

    pub fn open(target: &str) -> Result<(), String> {
        std::process::Command::new("xdg-open").arg(target).spawn().map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn region() -> Option<String> {
        None
    }
}

pub fn message_box(title: &str, text: &str) {
    imp::message_box(title, text)
}

pub fn pick_key_file() -> Option<PathBuf> {
    imp::pick_key_file()
}

pub fn open(target: &str) -> Result<(), String> {
    imp::open(target)
}

pub fn region() -> Option<String> {
    imp::region()
}
