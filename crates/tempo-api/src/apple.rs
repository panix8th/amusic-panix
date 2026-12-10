//! The documented Apple Music API (api.music.apple.com), called from Rust.

use std::time::Duration;

use reqwest::{Client, StatusCode, Url, header};
use serde_json::Value;

use crate::devtoken::DevToken;

pub const API: &str = "https://api.music.apple.com";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Song {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: i64,
    pub artwork: Option<String>,
    pub explicit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub track_count: i64,
    pub year: String,
    pub artwork: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub songs: Vec<Song>,
    pub albums: Vec<Album>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiError {
    /// 401: the developer token is expired, malformed or from the wrong key.
    DeveloperToken,
    /// 403: the Music User Token was refused (signed out, or no subscription).
    UserToken,
    NotFound,
    RateLimited,
    Http(u16),
    Network(String),
    Parse(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::DeveloperToken => {
                f.write_str("Apple did not accept the developer token. Create a new one in Settings.")
            }
            ApiError::UserToken => f.write_str("Apple did not accept your sign-in. Sign in again in Settings."),
            ApiError::NotFound => f.write_str("Apple Music did not find it."),
            ApiError::RateLimited => f.write_str("Apple Music asked Tempo to slow down. Try again in a moment."),
            ApiError::Http(code) => write!(f, "Apple Music answered with HTTP {code}."),
            ApiError::Network(e) => write!(f, "No connection to Apple Music ({e})."),
            ApiError::Parse(e) => write!(f, "Unexpected answer from Apple Music ({e})."),
        }
    }
}

#[derive(Clone)]
pub struct AppleMusic {
    http: Client,
    dev: String,
    origin: Option<String>,
    user: Option<String>,
}

impl AppleMusic {
    pub fn new(dev: &DevToken, user: Option<String>) -> Result<AppleMusic, String> {
        let http = Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(crate::USER_AGENT)
            .build()
            .map_err(|e| format!("HTTP client: {e}"))?;
        Ok(AppleMusic { http, dev: dev.jwt.clone(), origin: dev.origin.clone(), user })
    }

    pub fn has_user_token(&self) -> bool {
        self.user.is_some()
    }

    async fn get(&self, url: Url, with_user: bool) -> Result<Value, ApiError> {
        for attempt in 0..3 {
            let mut req = self.http.get(url.clone()).bearer_auth(&self.dev);
            if let Some(o) = &self.origin {
                req = req.header(header::ORIGIN, o);
            }
            if with_user && let Some(u) = &self.user {
                req = req.header("Music-User-Token", u);
            }
            let resp = req.send().await.map_err(|e| ApiError::Network(short_error(&e)))?;
            match resp.status() {
                s if s.is_success() => {
                    return resp.json::<Value>().await.map_err(|e| ApiError::Parse(short_error(&e)));
                }
                StatusCode::UNAUTHORIZED => return Err(ApiError::DeveloperToken),
                StatusCode::FORBIDDEN => return Err(ApiError::UserToken),
                StatusCode::NOT_FOUND => return Err(ApiError::NotFound),
                StatusCode::TOO_MANY_REQUESTS if attempt < 2 => {
                    let wait = resp
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(2)
                        .min(10);
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
                StatusCode::TOO_MANY_REQUESTS => return Err(ApiError::RateLimited),
                s => return Err(ApiError::Http(s.as_u16())),
            }
        }
        Err(ApiError::RateLimited)
    }

    fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url, ApiError> {
        Url::parse_with_params(&format!("{API}{path}"), query).map_err(|e| ApiError::Parse(e.to_string()))
    }

    /// The signed-in user's storefront (needs a Music User Token).
    pub async fn storefront(&self) -> Result<String, ApiError> {
        let v = self.get(self.url("/v1/me/storefront", &[])?, true).await?;
        v["data"][0]["id"].as_str().map(str::to_string).ok_or_else(|| ApiError::Parse("no storefront id".into()))
    }

    /// Cheap call that only succeeds with a valid developer token. Uses the
    /// US storefront, which always exists, so a region without Apple Music
    /// never looks like a bad token.
    pub async fn validate(&self) -> Result<(), ApiError> {
        self.get(self.url("/v1/storefronts/us", &[])?, false).await.map(|_| ())
    }

    pub async fn search(&self, storefront: &str, term: &str, limit: u32) -> Result<SearchResults, ApiError> {
        let limit = limit.clamp(1, 25).to_string();
        let url = self.url(
            &format!("/v1/catalog/{storefront}/search"),
            &[("term", term.trim()), ("types", "songs,albums"), ("limit", &limit)],
        )?;
        let v = self.get(url, false).await?;
        Ok(parse_search(&v))
    }

    /// Artwork bytes from Apple's image CDN. No tokens are sent there.
    pub async fn image(&self, url: &str) -> Result<Vec<u8>, String> {
        let resp = self.http.get(url).send().await.map_err(|e| short_error(&e))?;
        if !resp.status().is_success() {
            return Err(format!("artwork: HTTP {}", resp.status().as_u16()));
        }
        resp.bytes().await.map(|b| b.to_vec()).map_err(|e| short_error(&e))
    }
}

/// One-line error text without the URL (it can contain search terms).
pub fn short_error(e: &reqwest::Error) -> String {
    let kind = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else if e.is_decode() {
        "could not read the answer"
    } else if e.is_body() {
        "the answer was cut off"
    } else {
        "request failed"
    };
    // The innermost cause (DNS, TLS, ...) never contains the URL.
    let mut cause: &dyn std::error::Error = e;
    while let Some(next) = cause.source() {
        cause = next;
    }
    if std::ptr::addr_eq(cause, e as &dyn std::error::Error) { kind.to_string() } else { format!("{kind}: {cause}") }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

pub fn parse_search(v: &Value) -> SearchResults {
    let items = |kind: &str| v["results"][kind]["data"].as_array().cloned().unwrap_or_default();
    let songs = items("songs")
        .iter()
        .filter_map(|s| {
            let a = &s["attributes"];
            Some(Song {
                id: s["id"].as_str()?.to_string(),
                name: text(&a["name"]),
                artist: text(&a["artistName"]),
                album: text(&a["albumName"]),
                duration_ms: a["durationInMillis"].as_i64().unwrap_or(0),
                artwork: a["artwork"]["url"].as_str().map(str::to_string),
                explicit: a["contentRating"] == "explicit",
            })
        })
        .collect();
    let albums = items("albums")
        .iter()
        .filter_map(|s| {
            let a = &s["attributes"];
            Some(Album {
                id: s["id"].as_str()?.to_string(),
                name: text(&a["name"]),
                artist: text(&a["artistName"]),
                track_count: a["trackCount"].as_i64().unwrap_or(0),
                year: a["releaseDate"].as_str().map(|d| d.chars().take(4).collect()).unwrap_or_default(),
                artwork: a["artwork"]["url"].as_str().map(str::to_string),
            })
        })
        .collect();
    SearchResults { songs, albums }
}

/// Fill Apple's artwork URL template for a square image of `px` pixels.
pub fn artwork_url(template: &str, px: u32) -> String {
    let px = px.clamp(16, 3000).to_string();
    template.replace("{w}", &px).replace("{h}", &px).replace("{c}", "bb").replace("{f}", "jpg")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_search_results() {
        let v = json!({"results": {
            "songs": {"data": [
                {"id": "1", "type": "songs", "attributes": {"name": "Song A", "artistName": "Artist",
                 "albumName": "Album", "durationInMillis": 201000, "contentRating": "explicit",
                 "artwork": {"url": "https://is1.mzstatic.com/a/{w}x{h}bb.jpg"}}},
                {"type": "songs", "attributes": {"name": "no id"}}
            ]},
            "albums": {"data": [
                {"id": "9", "type": "albums", "attributes": {"name": "Album", "artistName": "Artist",
                 "trackCount": 12, "releaseDate": "2019-05-03"}}
            ]}
        }});
        let r = parse_search(&v);
        assert_eq!(r.songs.len(), 1);
        assert_eq!(r.songs[0].duration_ms, 201_000);
        assert!(r.songs[0].explicit);
        assert_eq!(r.albums[0].year, "2019");
        assert_eq!(r.albums[0].track_count, 12);
        assert_eq!(parse_search(&json!({})), SearchResults::default());
    }

    #[test]
    fn fills_artwork_template() {
        assert_eq!(artwork_url("https://x/{w}x{h}bb.jpg", 600), "https://x/600x600bb.jpg");
        assert_eq!(artwork_url("https://x/{w}x{h}{c}.{f}", 5), "https://x/16x16bb.jpg");
    }

    #[test]
    fn error_texts_are_actionable() {
        assert!(ApiError::DeveloperToken.to_string().contains("Settings"));
        assert!(ApiError::Http(500).to_string().contains("500"));
    }
}
