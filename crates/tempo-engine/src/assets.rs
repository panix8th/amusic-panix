//! Files the engine needs on disk: the page (served from a virtual https
//! host) and Microsoft's redistributable WebView2 loader.

use std::path::{Path, PathBuf};

const PAGE_HTML: &[u8] = include_bytes!("../page/engine.html");
const PAGE_JS: &[u8] = include_bytes!("../page/engine.js");

#[cfg(target_arch = "x86_64")]
const LOADER: &[u8] = include_bytes!("../assets/x64/WebView2Loader.dll");
#[cfg(not(target_arch = "x86_64"))]
compile_error!("Tempo bundles the x64 WebView2 loader only (ARM64 comes later).");

pub struct Files {
    pub page_dir: PathBuf,
    pub loader: PathBuf,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    std::fs::write(path, bytes).map_err(|e| format!("write {}: {e}", path.display()))
}

pub fn prepare(data_dir: &Path) -> Result<Files, String> {
    let engine_dir = data_dir.join("engine");
    let page_dir = engine_dir.join("page");
    std::fs::create_dir_all(&page_dir).map_err(|e| format!("create {}: {e}", page_dir.display()))?;
    write_if_changed(&page_dir.join("engine.html"), PAGE_HTML)?;
    write_if_changed(&page_dir.join("engine.js"), PAGE_JS)?;
    // Named by content: a running older Tempo may still hold the old file.
    let loader = engine_dir.join(format!("WebView2Loader-{:016x}.dll", fnv1a(LOADER)));
    write_if_changed(&loader, LOADER)?;
    Ok(Files { page_dir, loader })
}
