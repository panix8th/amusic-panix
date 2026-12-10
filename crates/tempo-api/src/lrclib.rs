//! Synced lyrics from LRCLIB (lrclib.net): free, no key, community lyrics.

use std::time::Duration;

use reqwest::{Client, StatusCode, Url};
use serde_json::Value;

use crate::apple::short_error;

const BASE: &str = "https://lrclib.net/api";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub synced: Option<String>,
    pub plain: Option<String>,
    pub instrumental: bool,
}

pub fn client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(crate::USER_AGENT)
        .build()
        .map_err(|e| format!("HTTP client: {e}"))
}

fn found(v: &Value) -> Option<Found> {
    let text = |k: &str| v[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let f = Found { synced: text("syncedLyrics"), plain: text("plainLyrics"), instrumental: v["instrumental"] == true };
    (f.synced.is_some() || f.plain.is_some() || f.instrumental).then_some(f)
}

/// The best search hit: synced lyrics first, then the closest duration
/// (within 3 s when the duration is known).
pub fn best_match(items: &[Value], duration_s: Option<u64>) -> Option<&Value> {
    let diff = |v: &Value| -> Option<u64> {
        match (duration_s, v["duration"].as_f64()) {
            (Some(want), Some(have)) => Some((have - want as f64).abs().round() as u64),
            _ => None,
        }
    };
    items
        .iter()
        .filter(|v| found(v).is_some())
        .filter(|v| diff(v).is_none_or(|d| d <= 3))
        .min_by_key(|v| (v["syncedLyrics"].as_str().is_none_or(str::is_empty), diff(v).unwrap_or(0)))
}

/// Look up lyrics for a track. `Ok(None)` when LRCLIB has none.
pub async fn fetch(
    http: &Client,
    title: &str,
    artist: &str,
    album: &str,
    duration_s: Option<u64>,
) -> Result<Option<Found>, String> {
    if title.trim().is_empty() {
        return Ok(None);
    }
    // Exact lookup needs every field.
    if let (false, Some(d)) = (album.trim().is_empty(), duration_s) {
        let d = d.to_string();
        let url = Url::parse_with_params(
            &format!("{BASE}/get"),
            &[("track_name", title), ("artist_name", artist), ("album_name", album), ("duration", d.as_str())],
        )
        .map_err(|e| e.to_string())?;
        let resp = http.get(url).send().await.map_err(|e| format!("lyrics: {}", short_error(&e)))?;
        if resp.status().is_success() {
            let v: Value = resp.json().await.map_err(|e| format!("lyrics: {}", short_error(&e)))?;
            if let Some(f) = found(&v) {
                return Ok(Some(f));
            }
        } else if resp.status() != StatusCode::NOT_FOUND {
            return Err(format!("lyrics: HTTP {}", resp.status().as_u16()));
        }
    }
    let url = Url::parse_with_params(&format!("{BASE}/search"), &[("track_name", title), ("artist_name", artist)])
        .map_err(|e| e.to_string())?;
    let resp = http.get(url).send().await.map_err(|e| format!("lyrics: {}", short_error(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("lyrics: HTTP {}", resp.status().as_u16()));
    }
    let v: Value = resp.json().await.map_err(|e| format!("lyrics: {}", short_error(&e)))?;
    let items = v.as_array().cloned().unwrap_or_default();
    Ok(best_match(&items, duration_s).and_then(found))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn prefers_synced_and_close_duration() {
        let items = vec![
            json!({"id": 1, "duration": 200.0, "plainLyrics": "plain only"}),
            json!({"id": 2, "duration": 230.0, "syncedLyrics": "[00:01.00]too long"}),
            json!({"id": 3, "duration": 201.0, "syncedLyrics": "[00:01.00]right one"}),
            json!({"id": 4, "duration": 200.0}),
        ];
        assert_eq!(best_match(&items, Some(200)).unwrap()["id"], 3);
        assert_eq!(best_match(&items, None).unwrap()["id"], 2);
        assert_eq!(best_match(&items[..1], Some(200)).unwrap()["id"], 1);
        assert!(best_match(&items[3..], Some(200)).is_none());
    }

    #[test]
    fn instrumental_counts_as_found() {
        let f = found(&json!({"instrumental": true, "plainLyrics": ""})).unwrap();
        assert!(f.instrumental && f.plain.is_none());
        assert!(found(&json!({"plainLyrics": "  "})).is_none());
    }
}
