//! The MusicKit developer token: an ES256 JWT signed with your `.p8` key.
//!
//! Tempo reads it from `%APPDATA%\Tempo\developer-token.jwt`, or from the
//! Phase 0 script's location (`%APPDATA%\TempoSpike\...`). It can also create
//! one from the `.p8` file, signing with Windows CNG (no crypto crates).

use std::path::PathBuf;

use serde_json::{Value, json};
use tempo_core::{fmt, paths};

use crate::{b64, pkcs8};

/// Apple allows at most 15,777,000 seconds (about 182 days).
pub const MAX_LIFETIME_SECS: u64 = 15_777_000;
pub const DEFAULT_DAYS: u32 = 180;
const WARN_DAYS: i64 = 14;

#[derive(Clone)]
pub struct DevToken {
    pub jwt: String,
    pub key_id: Option<String>,
    pub team_id: Option<String>,
    pub issued_at: Option<u64>,
    pub expires_at: Option<u64>,
    /// First entry of the optional `origin` claim (sent as the Origin header).
    pub origin: Option<String>,
    pub source: String,
}

impl std::fmt::Debug for DevToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevToken")
            .field("key_id", &self.key_id)
            .field("team_id", &self.team_id)
            .field("expires_at", &self.expires_at)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expiry {
    Valid { days_left: i64 },
    Soon { days_left: i64 },
    Expired,
    Unknown,
}

impl DevToken {
    pub fn parse(jwt: &str, source: &str) -> Result<DevToken, String> {
        let jwt = jwt.trim().to_string();
        let parts: Vec<&str> = jwt.split('.').collect();
        if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
            return Err(format!("{source} does not contain a developer token (a JWT has three parts)"));
        }
        let header: Value = b64::decode(parts[0])
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(|| format!("{source}: the token header is unreadable"))?;
        let payload: Value = b64::decode(parts[1])
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(|| format!("{source}: the token claims are unreadable"))?;
        if header["alg"] != "ES256" {
            return Err(format!("{source}: the token is signed with {}, Apple requires ES256", header["alg"]));
        }
        let origin = match &payload["origin"] {
            Value::String(s) => Some(s.clone()),
            Value::Array(a) => a.first().and_then(|v| v.as_str()).map(str::to_string),
            _ => None,
        };
        Ok(DevToken {
            key_id: header["kid"].as_str().map(str::to_string),
            team_id: payload["iss"].as_str().map(str::to_string),
            issued_at: payload["iat"].as_u64(),
            expires_at: payload["exp"].as_u64(),
            origin,
            source: source.to_string(),
            jwt,
        })
    }

    pub fn expiry(&self) -> Expiry {
        let Some(exp) = self.expires_at else { return Expiry::Unknown };
        let now = fmt::unix_secs();
        if exp <= now {
            return Expiry::Expired;
        }
        let days_left = ((exp - now) / 86_400) as i64;
        if days_left < WARN_DAYS { Expiry::Soon { days_left } } else { Expiry::Valid { days_left } }
    }

    pub fn expires_on(&self) -> Option<String> {
        self.expires_at.map(fmt::date_utc)
    }
}

/// Where Tempo saves a token it creates.
pub fn token_path() -> PathBuf {
    paths::config_dir().join("developer-token.jwt")
}

fn candidates() -> Vec<PathBuf> {
    vec![token_path(), paths::spike_config_dir().join("developer-token.jwt")]
}

/// The developer token: `$TEMPO_DEV_TOKEN`, Tempo's file, then the Phase 0
/// script's file. Expired tokens are returned too (the caller shows it).
pub fn load() -> Result<DevToken, String> {
    if let Ok(t) = std::env::var("TEMPO_DEV_TOKEN")
        && !t.trim().is_empty()
    {
        return DevToken::parse(&t, "TEMPO_DEV_TOKEN");
    }
    for path in candidates() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            return DevToken::parse(&text, &path.display().to_string());
        }
    }
    Err("No developer token yet. Create one in Settings from your MusicKit key (.p8).".to_string())
}

pub fn save(jwt: &str) -> Result<PathBuf, String> {
    DevToken::parse(jwt, "the new token")?;
    let path = token_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    std::fs::write(&path, jwt.trim()).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

fn check_id(value: &str, what: &str) -> Result<String, String> {
    let v = value.trim().to_ascii_uppercase();
    if v.len() == 10 && v.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(v)
    } else {
        Err(format!("The {what} has 10 letters and digits (it is shown in your Apple Developer account)."))
    }
}

/// `header.claims`, base64url, ready to be signed.
pub fn signing_input(key_id: &str, team_id: &str, iat: u64, exp: u64, origin: Option<&str>) -> String {
    let header = json!({ "alg": "ES256", "kid": key_id });
    let mut claims = json!({ "iss": team_id, "iat": iat, "exp": exp });
    if let Some(o) = origin {
        claims["origin"] = json!([o]);
    }
    format!("{}.{}", b64::encode_url(header.to_string().as_bytes()), b64::encode_url(claims.to_string().as_bytes()))
}

/// Create a developer token from the `.p8` file's text.
pub fn create(p8_pem: &str, key_id: &str, team_id: &str, days: u32, origin: Option<&str>) -> Result<String, String> {
    let key_id = check_id(key_id, "Key ID")?;
    let team_id = check_id(team_id, "Team ID")?;
    let key = pkcs8::parse_pem(p8_pem)?;
    // A minute of slack for a clock that runs slightly fast.
    let iat = fmt::unix_secs().saturating_sub(60);
    let lifetime = (days.max(1) as u64 * 86_400).min(MAX_LIFETIME_SECS - 120);
    let input = signing_input(&key_id, &team_id, iat, iat + lifetime, origin);
    let sig = sign_es256(&key, input.as_bytes())?;
    Ok(format!("{input}.{}", b64::encode_url(&sig)))
}

#[cfg(not(windows))]
fn sign_es256(_key: &pkcs8::EcKey, _msg: &[u8]) -> Result<[u8; 64], String> {
    Err("Creating a developer token needs Windows (or use tools/new-dev-token.ps1).".to_string())
}

/// ECDSA P-256 over SHA-256 with Windows CNG; returns `r ‖ s`, the JWS form.
#[cfg(windows)]
fn sign_es256(key: &pkcs8::EcKey, msg: &[u8]) -> Result<[u8; 64], String> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_ALG_HANDLE, BCRYPT_ECCPRIVATE_BLOB, BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDSA_PRIVATE_P256_MAGIC,
        BCRYPT_FLAGS, BCRYPT_KEY_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALG_HANDLE,
        BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptHash, BCryptImportKeyPair, BCryptOpenAlgorithmProvider,
        BCryptSignHash, BCryptVerifySignature,
    };

    // BCRYPT_ECCKEY_BLOB { magic, cbKey } followed by X, Y and d.
    let mut blob = Vec::with_capacity(8 + 96);
    blob.extend_from_slice(&BCRYPT_ECDSA_PRIVATE_P256_MAGIC.to_le_bytes());
    blob.extend_from_slice(&32u32.to_le_bytes());
    blob.extend_from_slice(&key.x);
    blob.extend_from_slice(&key.y);
    blob.extend_from_slice(&key.d);

    let mut alg = BCRYPT_ALG_HANDLE::default();
    let mut hkey = BCRYPT_KEY_HANDLE::default();
    let result = unsafe {
        (|| -> Result<[u8; 64], String> {
            BCryptOpenAlgorithmProvider(
                &mut alg,
                BCRYPT_ECDSA_P256_ALGORITHM,
                None,
                BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
            )
            .ok()
            .map_err(|e| format!("Windows crypto (open ECDSA P-256): {e}"))?;
            BCryptImportKeyPair(alg, None, BCRYPT_ECCPRIVATE_BLOB, &mut hkey, &blob, 0)
                .ok()
                .map_err(|e| format!("Windows crypto refused the key: {e}"))?;
            let mut hash = [0u8; 32];
            BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, msg, &mut hash)
                .ok()
                .map_err(|e| format!("Windows crypto (SHA-256): {e}"))?;
            let mut sig = [0u8; 64];
            let mut len = 0u32;
            BCryptSignHash(hkey, None, &hash, Some(&mut sig), &mut len, BCRYPT_FLAGS(0))
                .ok()
                .map_err(|e| format!("Windows crypto (sign): {e}"))?;
            if len != 64 {
                return Err(format!("Windows crypto returned a {len}-byte signature, expected 64"));
            }
            BCryptVerifySignature(hkey, None, &hash, &sig, BCRYPT_FLAGS(0))
                .ok()
                .map_err(|e| format!("the new signature did not verify: {e}"))?;
            Ok(sig)
        })()
    };
    unsafe {
        if !hkey.is_invalid() {
            let _ = BCryptDestroyKey(hkey);
        }
        if !alg.is_invalid() {
            let _ = BCryptCloseAlgorithmProvider(alg, 0);
        }
    }
    blob.iter_mut().for_each(|b| *b = 0);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claims_and_expiry() {
        let input = signing_input("ABC123DEFG", "TEAM123456", 1, 4_102_444_800, Some("https://engine.tempo.example"));
        let t = DevToken::parse(&format!("{input}.c2ln"), "test").unwrap();
        assert_eq!(t.key_id.as_deref(), Some("ABC123DEFG"));
        assert_eq!(t.team_id.as_deref(), Some("TEAM123456"));
        assert_eq!(t.origin.as_deref(), Some("https://engine.tempo.example"));
        assert!(matches!(t.expiry(), Expiry::Valid { .. }));
        assert_eq!(t.expires_on().as_deref(), Some("2100-01-01"));
        assert!(!format!("{t:?}").contains(&t.jwt));

        let soon = signing_input("ABC123DEFG", "T", 1, fmt::unix_secs() + 3 * 86_400 + 60, None);
        assert_eq!(DevToken::parse(&format!("{soon}.c2ln"), "t").unwrap().expiry(), Expiry::Soon { days_left: 3 });
        let old = signing_input("ABC123DEFG", "T", 1, 2, None);
        assert_eq!(DevToken::parse(&format!("{old}.c2ln"), "t").unwrap().expiry(), Expiry::Expired);
    }

    #[test]
    fn rejects_bad_tokens_and_ids() {
        assert!(DevToken::parse("abc", "t").is_err());
        let hs = format!("{}.{}.c2ln", b64::encode_url(br#"{"alg":"HS256"}"#), b64::encode_url(b"{}"));
        assert!(DevToken::parse(&hs, "t").unwrap_err().contains("ES256"));
        assert_eq!(check_id(" abc123defg ", "Key ID").unwrap(), "ABC123DEFG");
        assert!(check_id("ABC", "Key ID").is_err());
        assert!(check_id("ABC123DEF!", "Key ID").is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn create_explains_platform_on_linux() {
        let pem = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgEw6+CLKXsOjKMo87
6PcTyqrtYuAdGsACjrbTRPCPXyyhRANCAATHwdcOhza1Lm0bAwrBaUtD46CJ6Pum
cUk3WGhLplKbzoX1wPQcpmwzJxWwJL5UUauSc6xFnKT+oPlLrjbcHsZE
-----END PRIVATE KEY-----";
        assert!(create(pem, "ABC123DEFG", "TEAM123456", 180, None).unwrap_err().contains("needs Windows"));
        assert!(create(pem, "short", "TEAM123456", 180, None).unwrap_err().contains("Key ID"));
    }
}
