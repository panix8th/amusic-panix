//! Developer token (JWT) loading and Music User Token storage.
//!
//! * Developer token: created by `tools/new-dev-token.ps1` from your `.p8`
//!   key. Looked up in `$TEMPO_DEV_TOKEN`, then `$TEMPO_DEV_TOKEN_FILE`, then
//!   `%APPDATA%\TempoSpike\developer-token.jwt` (Windows) or
//!   `~/.config/tempo-spike/developer-token.jwt`. Never stored in the repo.
//! * Music User Token: written by the engine spike after sign-in. Windows:
//!   Credential Manager (generic credential `TempoSpike/MusicUserToken`).
//!   Elsewhere: `$TEMPO_MUSIC_USER_TOKEN` or a 0600 file.

use std::path::PathBuf;

use serde_json::Value;

use crate::{Res, results::unix_secs};

pub const MUT_CREDENTIAL: &str = "TempoSpike/MusicUserToken";
const WARN_DAYS: u64 = 14;

#[derive(Debug, Clone)]
pub struct DevToken {
    pub jwt: String,
    pub kid: Option<String>,
    pub team_id: Option<String>,
    pub issued_at: Option<u64>,
    pub expires_at: Option<u64>,
    pub origin_claim: Option<Value>,
    pub source: String,
}

impl DevToken {
    pub fn parse(jwt: &str, source: &str) -> Res<DevToken> {
        let jwt = jwt.trim().to_string();
        let parts: Vec<&str> = jwt.split('.').collect();
        if parts.len() != 3 {
            return Err(format!("developer token from {source} is not a JWT (expected 3 parts)"));
        }
        let header: Value = b64url_decode(parts[0])
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or("developer token header is not valid base64url JSON")?;
        let payload: Value = b64url_decode(parts[1])
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or("developer token payload is not valid base64url JSON")?;
        if header["alg"] != "ES256" {
            return Err(format!("developer token alg is {}, Apple requires ES256", header["alg"]));
        }
        Ok(DevToken {
            kid: header["kid"].as_str().map(str::to_string),
            team_id: payload["iss"].as_str().map(str::to_string),
            issued_at: payload["iat"].as_u64(),
            expires_at: payload["exp"].as_u64(),
            origin_claim: payload.get("origin").cloned(),
            source: source.to_string(),
            jwt,
        })
    }

    pub fn days_left(&self) -> Option<i64> {
        self.expires_at.map(|exp| (exp as i64 - unix_secs() as i64).div_euclid(86_400))
    }

    /// `Err` if expired, `Ok(Some(warning))` inside the two-week window.
    pub fn check_expiry(&self) -> Res<Option<String>> {
        let Some(exp) = self.expires_at else {
            return Ok(Some("developer token has no exp claim".to_string()));
        };
        let now = unix_secs();
        if exp <= now {
            return Err(format!(
                "developer token expired at {}; run tools/new-dev-token.ps1 again",
                crate::results::iso_utc(exp)
            ));
        }
        if exp - now < WARN_DAYS * 86_400 {
            return Ok(Some(format!(
                "developer token expires in {} days ({}); create a new one soon",
                (exp - now) / 86_400,
                crate::results::iso_utc(exp)
            )));
        }
        Ok(None)
    }
}

pub fn default_dev_token_path() -> PathBuf {
    config_dir().join("developer-token.jwt")
}

fn config_dir() -> PathBuf {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("TempoSpike")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("tempo-spike")
    }
}

/// Find and parse the developer token, printing an expiry warning if needed.
pub fn load_dev_token() -> Res<DevToken> {
    let (jwt, source) = if let Ok(t) = std::env::var("TEMPO_DEV_TOKEN") {
        (t, "$TEMPO_DEV_TOKEN".to_string())
    } else {
        let path = std::env::var_os("TEMPO_DEV_TOKEN_FILE").map(PathBuf::from).unwrap_or_else(default_dev_token_path);
        let text = std::fs::read_to_string(&path).map_err(|e| {
            format!("no developer token at {} ({e}). Create one with spike/tools/new-dev-token.ps1", path.display())
        })?;
        (text, path.display().to_string())
    };
    let token = DevToken::parse(&jwt, &source)?;
    if let Some(warning) = token.check_expiry()? {
        eprintln!("WARNING: {warning}");
    }
    Ok(token)
}

pub fn load_music_user_token() -> Option<String> {
    if let Ok(t) = std::env::var("TEMPO_MUSIC_USER_TOKEN") {
        if !t.trim().is_empty() {
            return Some(t.trim().to_string());
        }
    }
    imp::read()
}

/// Store the Music User Token. Returns a description of where it went.
pub fn save_music_user_token(token: &str) -> Res<String> {
    imp::write(token.trim())
}

pub fn delete_music_user_token() {
    imp::delete();
}

#[cfg(windows)]
mod imp {
    use windows::{
        Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
        },
        core::{PCWSTR, PWSTR},
    };

    use super::MUT_CREDENTIAL;
    use crate::{Res, win::to_wide};

    pub fn write(token: &str) -> Res<String> {
        let mut target = to_wide(MUT_CREDENTIAL);
        let mut user = to_wide("tempo-spike");
        let blob = token.as_bytes();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_ptr() as *mut u8,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR(user.as_mut_ptr()),
            ..Default::default()
        };
        unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("CredWriteW failed ({} bytes): {e}", blob.len()))?;
        Ok(format!("Windows Credential Manager ({MUT_CREDENTIAL})"))
    }

    pub fn read() -> Option<String> {
        let target = to_wide(MUT_CREDENTIAL);
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        unsafe {
            CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut ptr).ok()?;
            let cred = &*ptr;
            let data = if cred.CredentialBlob.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize).to_vec()
            };
            CredFree(ptr as *const core::ffi::c_void);
            String::from_utf8(data).ok().filter(|s| !s.is_empty())
        }
    }

    pub fn delete() {
        let target = to_wide(MUT_CREDENTIAL);
        unsafe {
            let _ = CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    use crate::Res;

    fn path() -> PathBuf {
        super::config_dir().join("music-user-token")
    }

    pub fn write(token: &str) -> Res<String> {
        let p = path();
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, token).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
        Ok(p.display().to_string())
    }

    pub fn read() -> Option<String> {
        std::fs::read_to_string(path()).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub fn delete() {
        let _ = std::fs::remove_file(path());
    }
}

/// Decode unpadded or padded base64url (also accepts standard base64).
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Redact a secret for logs: first 6 chars + length.
pub fn redact(secret: &str) -> String {
    let head: String = secret.chars().take(6).collect();
    format!("{head}… ({} chars)", secret.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url() {
        assert_eq!(b64url_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(b64url_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b64url_decode("-_8").unwrap(), vec![0xfb, 0xff]);
        assert!(b64url_decode("a b").is_none());
    }

    #[test]
    fn parses_and_checks_expiry() {
        // {"alg":"ES256","kid":"ABC123DEFG"} . {"iss":"TEAM123456","iat":1,"exp":<far future>}
        let header = "eyJhbGciOiJFUzI1NiIsImtpZCI6IkFCQzEyM0RFRkcifQ";
        let payload = "eyJpc3MiOiJURUFNMTIzNDU2IiwiaWF0IjoxLCJleHAiOjQxMDI0NDQ4MDB9";
        let t = DevToken::parse(&format!("{header}.{payload}.sig"), "test").unwrap();
        assert_eq!(t.kid.as_deref(), Some("ABC123DEFG"));
        assert_eq!(t.team_id.as_deref(), Some("TEAM123456"));
        assert_eq!(t.expires_at, Some(4_102_444_800));
        assert!(t.check_expiry().unwrap().is_none());

        // exp = 2 -> expired
        let expired = "eyJpc3MiOiJUIiwiaWF0IjoxLCJleHAiOjJ9";
        let t = DevToken::parse(&format!("{header}.{expired}.sig"), "test").unwrap();
        assert!(t.check_expiry().is_err());

        // alg HS256 is rejected
        let hs = "eyJhbGciOiJIUzI1NiJ9";
        assert!(DevToken::parse(&format!("{hs}.{payload}.sig"), "test").is_err());
    }

    #[test]
    fn warns_inside_two_weeks() {
        let header = "eyJhbGciOiJFUzI1NiIsImtpZCI6IkFCQzEyM0RFRkcifQ";
        let exp = unix_secs() + 5 * 86_400;
        let payload_json = format!(r#"{{"iss":"T","iat":1,"exp":{exp}}}"#);
        let payload = b64url_encode(payload_json.as_bytes());
        let t = DevToken::parse(&format!("{header}.{payload}.sig"), "test").unwrap();
        let warning = t.check_expiry().unwrap().unwrap();
        assert!(warning.contains("expires in 4 days") || warning.contains("expires in 5 days"));
    }

    fn b64url_encode(bytes: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
            for i in 0..=chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        out
    }
}
