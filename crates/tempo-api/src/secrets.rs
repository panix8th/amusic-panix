//! The Music User Token lives in Windows Credential Manager (generic
//! credential `Tempo/MusicUserToken`), never in a file or the log.

pub const MUT_TARGET: &str = "Tempo/MusicUserToken";
/// Written by the Phase 0 sign-in test; read as a fallback.
pub const SPIKE_MUT_TARGET: &str = "TempoSpike/MusicUserToken";

pub fn load_music_user_token() -> Option<String> {
    imp::read(MUT_TARGET).or_else(|| imp::read(SPIKE_MUT_TARGET))
}

pub fn save_music_user_token(token: &str) -> Result<(), String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("empty Music User Token".into());
    }
    imp::write(MUT_TARGET, token)
}

pub fn delete_music_user_token() {
    imp::delete(MUT_TARGET);
    imp::delete(SPIKE_MUT_TARGET);
}

#[cfg(windows)]
mod imp {
    use windows::{
        Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
        },
        core::{PCWSTR, PWSTR},
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn write(target: &str, token: &str) -> Result<(), String> {
        let mut target_w = wide(target);
        let mut user = wide("tempo");
        let blob = token.as_bytes();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target_w.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_ptr() as *mut u8,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("Credential Manager refused the token: {e}"))
    }

    pub fn read(target: &str) -> Option<String> {
        let target_w = wide(target);
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        unsafe {
            CredReadW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None, &mut ptr).ok()?;
            let cred = &*ptr;
            let data = if cred.CredentialBlob.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize).to_vec()
            };
            CredFree(ptr as *const core::ffi::c_void);
            String::from_utf8(data).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        }
    }

    pub fn delete(target: &str) {
        let target_w = wide(target);
        unsafe {
            let _ = CredDeleteW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None);
        }
    }
}

/// Other systems (development only): a file readable by the user alone.
#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    fn path(target: &str) -> PathBuf {
        tempo_core::paths::config_dir().join(target.replace('/', "-"))
    }

    pub fn write(target: &str, token: &str) -> Result<(), String> {
        let p = path(target);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, token).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn read(target: &str) -> Option<String> {
        std::fs::read_to_string(path(target)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub fn delete(target: &str) {
        let _ = std::fs::remove_file(path(target));
    }
}
