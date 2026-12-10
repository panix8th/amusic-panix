//! `CreateCoreWebView2EnvironmentWithOptions` from the unpacked loader DLL.
//! Loading it at run time keeps tempo.exe a single file on any toolchain.

use std::{ffi::c_void, path::Path};

use windows::{
    Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW},
    core::{HRESULT, PCWSTR, s},
};

pub type CreateEnvironmentFn = unsafe extern "system" fn(PCWSTR, PCWSTR, *mut c_void, *mut c_void) -> HRESULT;

pub fn load(path: &Path) -> Result<CreateEnvironmentFn, String> {
    let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    // Never freed: WebView2 keeps using it for the life of the process.
    let module = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
        .map_err(|e| format!("Could not load the WebView2 loader ({}): {e}", path.display()))?;
    let proc = unsafe { GetProcAddress(module, s!("CreateCoreWebView2EnvironmentWithOptions")) }
        .ok_or("The WebView2 loader has no CreateCoreWebView2EnvironmentWithOptions")?;
    // SAFETY: the documented signature of this export.
    Ok(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateEnvironmentFn>(proc) })
}
