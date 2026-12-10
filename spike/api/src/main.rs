//! Phase 0 API spike: the documented Apple Music API, called from Rust.
//!
//! Answers "what can Tempo's Rust core get from the Apple Music API?" with a
//! developer token (catalog) plus the Music User Token (`/v1/me/...`):
//! library paging, catalog and library search, recommendations, recently
//! played, heavy rotation, charts in two storefronts, genres, stations,
//! artist views, ratings, audio-variant badges, artwork templates, mapping
//! "title + artist" (what Companion Mode sees) to catalog ids, and, only with
//! `--write-tests`, writes that are reversible or clearly labelled.
//!
//! Only documented endpoints are called. Nothing here touches audio.
//!
//! Output: `results/api.{json,md}` (status, timing, sizes, which fields
//! exist; no library content), `results/sample-ids.json` (public chart ids
//! the engine and companion spikes use), raw responses in
//! `results/private/api/` (they contain your library: never commit them).

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use reqwest::{
    Client, Method,
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, ORIGIN, RETRY_AFTER},
};
use serde_json::{Map, Value, json};
use spike_common::{
    Context, Res,
    args::Args,
    img, mem, prompt,
    results::{self, md_table, mib},
    stats::Summary,
    sysinfo, tokens,
};

const USAGE: &str = r#"spike-api [options]

Tokens: developer token from %APPDATA%\TempoSpike\developer-token.jwt (or
$TEMPO_DEV_TOKEN / $TEMPO_DEV_TOKEN_FILE); Music User Token from Credential
Manager (saved by `spike-engine signin`) or $TEMPO_MUSIC_USER_TOKEN.
Without a Music User Token only catalog endpoints run.

  --storefront us        when there is no Music User Token (else /v1/me/storefront)
  --storefront2 gb       second storefront for the chart comparison
  --term love            catalog search term; --library-term love for library search
  --max-pages 3          library pages (100 items each) per type; --full pages everything
  --write-tests          also run writes (asks first; --yes skips the question):
                         love + restore a rating, re-add a song already in the
                         library, create a playlist "Tempo Phase 0 test (safe to delete)"
  --origin URL           send an Origin header (needed if the developer token has an origin claim)
  --base URL --no-proxy  point at a mock server (tests)
  --mem-report           print the memory table at each checkpoint"#;

const APPLE_API: &str = "https://api.music.apple.com";
const PLAYLIST_NAME: &str = "Tempo Phase 0 test (safe to delete)";

// ---------------------------------------------------------------------------
// HTTP client with logging, 429 handling and private raw dumps
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Resp {
    /// 0 = not sent (skipped) or network error.
    status: u16,
    body: Value,
    raw: Vec<u8>,
    ms: f64,
    http: String,
    retries: u32,
    note: String,
}

impl Resp {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    fn data(&self) -> &[Value] {
        self.body["data"].as_array().map(Vec::as_slice).unwrap_or(&[])
    }
    fn items(&self) -> usize {
        if let Some(d) = self.body["data"].as_array() {
            return d.len();
        }
        // search, charts: results.<type>[...].data or results.<type>.data
        self.body["results"]
            .as_object()
            .map(|r| {
                r.values()
                    .map(|v| match v {
                        // charts: [{chart, data: [...]}]; hints: ["term", ...]
                        Value::Array(a) if a.iter().all(Value::is_object) => {
                            a.iter().map(|c| c["data"].as_array().map_or(1, Vec::len)).sum()
                        }
                        Value::Array(a) => a.len(),
                        _ => v["data"].as_array().map_or(0, Vec::len),
                    })
                    .sum()
            })
            .unwrap_or(0)
    }
}

struct Api {
    http: Client,
    base: String,
    dev: String,
    user: Option<String>,
    origin: Option<String>,
    log: Vec<Value>,
    throttled: u32,
    calls: u32,
}

fn ms_since(t: Instant) -> f64 {
    (t.elapsed().as_secs_f64() * 10_000.0).round() / 10.0
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Apple error objects: `{"errors":[{"code":"40400","title":"Resource Not Found"}]}`.
fn api_error(body: &Value) -> String {
    body["errors"]
        .as_array()
        .and_then(|e| e.first())
        .map(|e| {
            format!("{} {}", e["code"].as_str().unwrap_or(""), e["title"].as_str().unwrap_or("")).trim().to_string()
        })
        .unwrap_or_default()
}

/// Library ids (`i.`, `l.`, `p.`, `r.`, `a.` + id) and search terms under
/// /v1/me are personal: keep them out of the public log.
fn redact_path(p: &str) -> String {
    let b = p.as_bytes();
    let mut out = String::with_capacity(p.len());
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || matches!(b[i - 1], b'/' | b'=' | b',');
        if boundary && i + 2 < b.len() && matches!(b[i], b'i' | b'l' | b'p' | b'r' | b'a') && b[i + 1] == b'.' {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_alphanumeric() {
                j += 1;
            }
            if j - (i + 2) >= 6 {
                out.push_str("{library-id}");
                i = j;
                continue;
            }
        }
        out.push(b[i] as char);
        i += 1;
    }
    if out.starts_with("/v1/me/") {
        if let Some(pos) = out.find("term=") {
            let end = out[pos..].find('&').map_or(out.len(), |e| pos + e);
            out.replace_range(pos + 5..end, "…");
        }
    }
    out
}

fn slug(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect()
}

/// Percent-encode a query value (RFC 3986 unreserved characters stay).
fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl Api {
    /// Send, then log publicly (redacted path, status, timing, size) and dump
    /// the raw body privately.
    async fn call(&mut self, name: &str, method: Method, path: &str, body: Option<&Value>, user: bool) -> Resp {
        let r = self.send(method.clone(), path, body, user).await;
        self.record(name, &method, path, &r);
        if !r.raw.is_empty() {
            let _ = results::write_private(&format!("api/{}.json", slug(name)), &r.raw);
        }
        r
    }

    async fn get(&mut self, name: &str, path: &str, user: bool) -> Resp {
        self.call(name, Method::GET, path, None, user).await
    }

    fn record(&mut self, name: &str, method: &Method, path: &str, r: &Resp) {
        let status = if r.status == 0 { Value::Null } else { json!(r.status) };
        let line = format!(
            "{:<44} {:>4} {:>8} ms {:>7} KB {:>4} items  {}",
            name,
            r.status,
            r.ms,
            round1(r.raw.len() as f64 / 1024.0),
            r.items(),
            r.note
        );
        println!("{}", line.trim_end());
        self.log.push(json!({
            "name": name,
            "method": method.as_str(),
            "path": redact_path(path),
            "status": status,
            "ms": r.ms,
            "kb": round1(r.raw.len() as f64 / 1024.0),
            "items": r.items(),
            "http": r.http,
            "retries_429": r.retries,
            "note": r.note,
        }));
    }

    async fn send(&mut self, method: Method, path: &str, body: Option<&Value>, user: bool) -> Resp {
        let mut r = Resp::default();
        if user && self.user.is_none() {
            r.note = "skipped: no Music User Token (run `spike-engine signin`)".into();
            return r;
        }
        let url = if path.starts_with("http") { path.to_string() } else { format!("{}{path}", self.base) };
        loop {
            let mut req = self.http.request(method.clone(), &url).bearer_auth(&self.dev);
            if user {
                if let Some(t) = &self.user {
                    req = req.header("Music-User-Token", t);
                }
            }
            if let Some(o) = &self.origin {
                req = req.header(ORIGIN, o);
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            let t = Instant::now();
            self.calls += 1;
            match req.send().await {
                Err(e) => {
                    r.ms = ms_since(t);
                    r.note = format!("network error: {e}");
                    return r;
                }
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    r.http = format!("{:?}", resp.version());
                    let retry_after = resp
                        .headers()
                        .get(RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok());
                    let bytes = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
                    r.ms = ms_since(t);
                    if status == 429 && r.retries < 3 {
                        self.throttled += 1;
                        r.retries += 1;
                        let wait = retry_after.unwrap_or(1 << r.retries).min(30);
                        println!("  429 Too Many Requests: waiting {wait} s (Retry-After {retry_after:?})");
                        tokio::time::sleep(Duration::from_secs(wait)).await;
                        continue;
                    }
                    r.status = status;
                    r.body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                    r.raw = bytes;
                    if !r.ok() {
                        r.note = api_error(&r.body);
                    }
                    return r;
                }
            }
        }
    }

    /// Same request asking for gzip; returns (status, content-encoding, bytes
    /// on the wire). The body is not decoded: this only sizes the saving.
    async fn wire_size_gzip(&mut self, path: &str, user: bool) -> Option<(u16, String, usize)> {
        if user && self.user.is_none() {
            return None;
        }
        let mut req =
            self.http.get(format!("{}{path}", self.base)).bearer_auth(&self.dev).header(ACCEPT_ENCODING, "gzip");
        if user {
            req = req.header("Music-User-Token", self.user.as_deref()?);
        }
        if let Some(o) = &self.origin {
            req = req.header(ORIGIN, o);
        }
        self.calls += 1;
        let resp = req.send().await.ok()?;
        let status = resp.status().as_u16();
        let encoding =
            resp.headers().get(CONTENT_ENCODING).and_then(|v| v.to_str().ok()).unwrap_or("identity").to_string();
        let len = resp.bytes().await.ok()?.len();
        Some((status, encoding, len))
    }
}

// ---------------------------------------------------------------------------
// Probe: runs the checks and collects capabilities
// ---------------------------------------------------------------------------

struct Probe {
    api: Api,
    sf: String,
    caps: Vec<Value>,
    facts: Map<String, Value>,
    samples: Map<String, Value>,
    memory: Vec<Value>,
    mem_report: bool,
    /// From the charts: (id, name, artist, isrc)
    chart_songs: Vec<(String, String, String, Option<String>)>,
    chart_albums: Vec<String>,
    artist_id: Option<String>,
    library_song_catalog_id: Option<String>,
    library_playlist_id: Option<String>,
}

fn status_text(r: &Resp) -> String {
    if r.status == 0 {
        r.note.clone()
    } else {
        format!("HTTP {}{}", r.status, if r.note.is_empty() { String::new() } else { format!(" ({})", r.note) })
    }
}

impl Probe {
    fn cap(&mut self, feature: &str, result: &str, evidence: impl Into<String>) {
        self.caps.push(json!({ "feature": feature, "result": result, "evidence": evidence.into() }));
    }

    /// works / fails / skipped from one response.
    fn cap_from(&mut self, feature: &str, r: &Resp, evidence: impl Into<String>) {
        let result = if r.ok() {
            "works"
        } else if r.status == 0 && r.note.starts_with("skipped") {
            "skipped"
        } else {
            "fails"
        };
        let evidence = evidence.into();
        let evidence = if r.ok() { evidence } else { status_text(r) };
        self.cap(feature, result, evidence);
    }

    fn checkpoint(&mut self, label: &str) {
        let s = mem::snapshot(label, &[]);
        if self.mem_report {
            s.print();
        }
        let p = s.procs.first();
        self.memory.push(json!({
            "checkpoint": label,
            "private_ws_mb": p.and_then(|p| p.private_ws).map(mib),
            "working_set_mb": p.map(|p| mib(p.working_set)),
            "commit_mb": p.and_then(|p| p.commit).map(mib),
        }));
    }

    // -- storefront --------------------------------------------------------

    async fn storefront(&mut self, fallback: &str) {
        let r = self.api.get("me: storefront", "/v1/me/storefront", true).await;
        if r.ok() {
            if let Some(id) = r.data().first().and_then(|d| d["id"].as_str()) {
                self.sf = id.to_string();
            }
            let lang = r.data().first().map(|d| d["attributes"]["defaultLanguageTag"].clone()).unwrap_or(Value::Null);
            self.facts.insert("storefront_language".into(), lang);
            self.cap("Music User Token accepted (/v1/me/storefront)", "works", format!("storefront {}", self.sf));
        } else {
            self.sf = fallback.to_string();
            self.cap_from("Music User Token accepted (/v1/me/storefront)", &r, "");
        }
        self.facts.insert("storefront".into(), json!(self.sf));
    }

    // -- catalog -----------------------------------------------------------

    async fn charts(&mut self, sf2: &str) {
        let sf = self.sf.clone();
        let r = self
            .api
            .get(
                "catalog: charts",
                &format!("/v1/catalog/{sf}/charts?types=songs,albums,playlists,music-videos&limit=10"),
                false,
            )
            .await;
        if r.status == 401 || r.status == 403 {
            self.cap(
                "Developer token accepted",
                "fails",
                format!(
                    "{} on the first catalog call: check the token, its expiry and any origin claim",
                    status_text(&r)
                ),
            );
        } else if r.ok() {
            self.cap("Developer token accepted", "works", "catalog calls succeed");
        }
        let first_chart = |kind: &str| r.body["results"][kind][0]["data"].as_array().cloned().unwrap_or_default();
        let songs = first_chart("songs");
        let albums = first_chart("albums");
        let playlists = first_chart("playlists");
        let videos = first_chart("music-videos");
        self.chart_songs = songs
            .iter()
            .filter_map(|s| {
                Some((
                    s["id"].as_str()?.to_string(),
                    s["attributes"]["name"].as_str()?.to_string(),
                    s["attributes"]["artistName"].as_str().unwrap_or("").to_string(),
                    s["attributes"]["isrc"].as_str().map(str::to_string),
                ))
            })
            .collect();
        self.chart_albums = albums.iter().filter_map(|a| a["id"].as_str().map(str::to_string)).collect();
        if let Some((id, name, artist, _)) = self.chart_songs.first().cloned() {
            self.samples.insert("song".into(), json!(id));
            self.samples.insert("song_name".into(), json!(name));
            self.samples.insert("song_artist".into(), json!(artist));
        }
        if let Some(a) = albums.first() {
            self.samples.insert("album".into(), a["id"].clone());
            self.samples.insert("album_name".into(), a["attributes"]["name"].clone());
        }
        if let Some(p) = playlists.first() {
            self.samples.insert("playlist".into(), p["id"].clone());
            self.samples.insert("playlist_name".into(), p["attributes"]["name"].clone());
        }
        let chart_names: Vec<Value> = ["songs", "albums", "playlists", "music-videos"]
            .iter()
            .flat_map(|k| r.body["results"][*k].as_array().cloned().unwrap_or_default())
            .map(|c| json!({ "chart": c["chart"], "name": c["name"], "items": c["data"].as_array().map_or(0, Vec::len) }))
            .collect();
        self.facts.insert("charts".into(), json!(chart_names));
        self.cap_from(
            "Charts (songs, albums, playlists, music videos)",
            &r,
            format!(
                "{} songs, {} albums, {} playlists, {} videos",
                songs.len(),
                albums.len(),
                playlists.len(),
                videos.len()
            ),
        );

        let r2 = self
            .api
            .get("catalog: charts, second storefront", &format!("/v1/catalog/{sf2}/charts?types=songs&limit=10"), false)
            .await;
        let ids2: Vec<&str> = r2.body["results"]["songs"][0]["data"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| s["id"].as_str()).collect())
            .unwrap_or_default();
        let overlap = self.chart_songs.iter().filter(|(id, ..)| ids2.contains(&id.as_str())).count();
        self.cap_from(
            "Charts for another country (storefront switch)",
            &r2,
            format!("{sf2}: {} songs, {overlap} of them also in the {} top 10", ids2.len(), self.sf),
        );
    }

    async fn genres(&mut self) {
        let sf = self.sf.clone();
        let r = self.api.get("catalog: genres", &format!("/v1/catalog/{sf}/genres?limit=50"), false).await;
        let genres = r.data().len();
        // "34" is the root "Music" genre; pick a real one for genre charts.
        let pick = r.data().iter().find(|g| g["id"].as_str().is_some_and(|id| id != "34")).cloned();
        self.cap_from("Genres", &r, format!("{genres} genres"));
        if let Some(g) = pick {
            let gid = g["id"].as_str().unwrap_or("");
            let gr = self
                .api
                .get(
                    "catalog: charts by genre",
                    &format!("/v1/catalog/{sf}/charts?types=songs,albums&genre={gid}&limit=5"),
                    false,
                )
                .await;
            self.cap_from("Charts per genre (browse by genre)", &gr, format!("genre {gid}: {} items", gr.items()));
        }
    }

    async fn search(&mut self, term: &str) {
        let sf = self.sf.clone();
        let t = enc(term);
        let r = self
            .api
            .get("catalog: search", &format!("/v1/catalog/{sf}/search?term={t}&types=songs,albums,artists,playlists,stations,music-videos&limit=10&with=topResults"), false)
            .await;
        let groups: Vec<String> = r.body["results"]
            .as_object()
            .map(|o| o.iter().map(|(k, v)| format!("{k} {}", v["data"].as_array().map_or(0, Vec::len))).collect())
            .unwrap_or_default();
        self.cap_from(
            "Catalog search (grouped, with top results)",
            &r,
            format!("{:.0} ms; {}", r.ms, groups.join(", ")),
        );
        let prefix: String = term.chars().take(3).collect();
        let h = self
            .api
            .get(
                "catalog: search hints",
                &format!("/v1/catalog/{sf}/search/hints?term={}&limit=10", enc(&prefix)),
                false,
            )
            .await;
        let hints = h.body["results"]["terms"].as_array().map_or(0, Vec::len);
        self.cap_from(
            "Search hints (type-ahead terms)",
            &h,
            format!("{hints} terms for \"{prefix}\" in {:.0} ms", h.ms),
        );
        let s = self
            .api
            .get(
                "catalog: search suggestions",
                &format!("/v1/catalog/{sf}/search/suggestions?term={}&kinds=terms,topResults&types=songs,albums,artists&limit=10", enc(&prefix)),
                false,
            )
            .await;
        let suggestions = s.body["results"]["suggestions"].as_array().map_or(0, Vec::len);
        self.cap_from(
            "Search suggestions (terms + top results)",
            &s,
            format!("{suggestions} suggestions in {:.0} ms", s.ms),
        );
    }

    /// Companion Mode only sees title/artist/album (SMTC). Can that be mapped
    /// back to a catalog id reliably? Uses the public chart songs as ground truth.
    async fn companion_mapping(&mut self) {
        let sf = self.sf.clone();
        let songs = self.chart_songs.clone();
        if songs.is_empty() {
            self.cap("Map title + artist (SMTC) to a catalog id", "skipped", "no chart songs");
            return;
        }
        let (mut hits, mut tried, mut times) = (0, 0, Vec::new());
        for (id, name, artist, _) in songs.iter().take(10) {
            let term = enc(&format!("{name} {artist}"));
            let r = self
                .api
                .send(Method::GET, &format!("/v1/catalog/{sf}/search?term={term}&types=songs&limit=3"), None, false)
                .await;
            if !r.ok() {
                continue;
            }
            tried += 1;
            times.push(r.ms);
            if r.body["results"]["songs"]["data"][0]["id"].as_str() == Some(id.as_str()) {
                hits += 1;
            }
        }
        let summary = Summary::of(&times);
        self.facts.insert("mapping_search_ms".into(), summary.to_json());
        let result = if tried == 0 {
            "fails"
        } else if hits == tried {
            "works"
        } else {
            "partial"
        };
        self.cap(
            "Map title + artist (SMTC) to a catalog id",
            result,
            format!("top search hit was the right song for {hits} of {tried} chart songs; p50 {:.0} ms", summary.p50),
        );
        if let Some(isrc) = songs.iter().find_map(|s| s.3.clone()) {
            let r = self
                .api
                .get("catalog: songs by ISRC", &format!("/v1/catalog/{sf}/songs?filter[isrc]={}", enc(&isrc)), false)
                .await;
            self.cap_from("Look up songs by ISRC", &r, format!("{} match(es)", r.data().len()));
        }
    }

    async fn details_and_badges(&mut self) {
        let sf = self.sf.clone();
        let Some((song_id, ..)) = self.chart_songs.first().cloned() else {
            self.cap("Song and album details", "skipped", "no chart songs");
            return;
        };
        let r = self
            .api
            .get(
                "catalog: song (extend=audioVariants)",
                &format!("/v1/catalog/{sf}/songs/{song_id}?extend=audioVariants&include=artists,albums"),
                false,
            )
            .await;
        let attrs = &r.data().first().map(|d| d["attributes"].clone()).unwrap_or(Value::Null);
        let keys: Vec<String> = attrs.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
        self.facts.insert("song_attribute_keys".into(), json!(keys));
        self.artist_id =
            r.data().first().and_then(|d| d["relationships"]["artists"]["data"][0]["id"].as_str()).map(str::to_string);
        let traits = attrs.get("audioTraits").cloned().unwrap_or(Value::Null);
        let variants = attrs.get("audioVariants").cloned().unwrap_or(Value::Null);
        self.cap_from(
            "Song details (+ audioTraits / audioVariants)",
            &r,
            format!(
                "audioTraits {traits}, audioVariants {variants}, hasLyrics {}, isAppleDigitalMaster {}",
                attrs["hasLyrics"], attrs["isAppleDigitalMaster"]
            ),
        );

        // Badge coverage over the chart albums in one batch request.
        let ids = self.chart_albums.join(",");
        if !ids.is_empty() {
            let a = self
                .api
                .get(
                    "catalog: albums batch (extend=audioVariants)",
                    &format!("/v1/catalog/{sf}/albums?ids={ids}&extend=audioVariants"),
                    false,
                )
                .await;
            let mut count: BTreeMap<String, usize> = BTreeMap::new();
            let mut with_notes = 0;
            for album in a.data() {
                let at = &album["attributes"];
                for v in at["audioVariants"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(at["audioTraits"].as_array().into_iter().flatten())
                {
                    if let Some(s) = v.as_str() {
                        *count.entry(s.to_string()).or_default() += 1;
                    }
                }
                if at["editorialNotes"].is_object() {
                    with_notes += 1;
                }
            }
            let n = a.data().len();
            let first_keys: Vec<String> = a
                .data()
                .first()
                .and_then(|d| d["attributes"].as_object())
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default();
            self.facts.insert("album_attribute_keys".into(), json!(first_keys));
            self.facts.insert(
                "album_badges".into(),
                json!({ "albums": n, "counts": count, "with_editorial_notes": with_notes }),
            );
            let badges = count.iter().map(|(k, v)| format!("{k} {v}/{n}")).collect::<Vec<_>>().join(", ");
            self.cap_from("Audio badges per album (Lossless / Hi-Res / Atmos)", &a, format!("chart albums: {badges}"));
            self.cap(
                "Editorial notes, label, release date",
                if with_notes > 0 { "works" } else { "partial" },
                format!(
                    "editorialNotes on {with_notes}/{n} chart albums; recordLabel present: {}",
                    first_keys.iter().any(|k| k == "recordLabel")
                ),
            );
            // Artwork template: request exact sizes, never the original.
            let url = a.data().first().and_then(|d| d["attributes"]["artwork"]["url"].as_str()).map(str::to_string);
            if let Some(url) = url {
                self.artwork(&url).await;
            }
        }
        // Multi-id song lookup (library enrichment, release radar).
        let ids: Vec<&str> = self.chart_songs.iter().map(|s| s.0.as_str()).collect();
        let b =
            self.api.get("catalog: songs batch", &format!("/v1/catalog/{sf}/songs?ids={}", ids.join(",")), false).await;
        self.cap_from(
            "Batch lookup by id (up to 300 per request)",
            &b,
            format!("{} of {} songs in one request, {:.0} ms", b.data().len(), ids.len(), b.ms),
        );
    }

    async fn artwork(&mut self, template: &str) {
        let mut sizes = Vec::new();
        for px in [160u32, 320, 600] {
            let url = template
                .replace("{w}", &px.to_string())
                .replace("{h}", &px.to_string())
                .replace("{f}", "jpg")
                .replace("{c}", "bb");
            let t = Instant::now();
            // Artwork is on Apple's CDN: no tokens go there.
            let resp = self.api.http.get(&url).send().await;
            let (status, bytes) = match resp {
                Ok(r) => (r.status().as_u16(), r.bytes().await.map(|b| b.to_vec()).unwrap_or_default()),
                Err(_) => (0, Vec::new()),
            };
            let dims = img::image_dims(&bytes);
            sizes.push(json!({ "requested": px, "status": status, "dims": dims, "kb": round1(bytes.len() as f64 / 1024.0), "ms": ms_since(t) }));
        }
        let ok = sizes.iter().all(|s| s["dims"][0].as_u64().is_some_and(|w| w == s["requested"].as_u64().unwrap_or(0)));
        let summary = sizes
            .iter()
            .map(|s| format!("{}px → {} {} KB", s["requested"], s["dims"], s["kb"]))
            .collect::<Vec<_>>()
            .join("; ");
        self.facts.insert("artwork_sizes".into(), json!(sizes));
        self.cap("Artwork at exact pixel sizes ({w}x{h} template)", if ok { "works" } else { "partial" }, summary);
    }

    async fn artist_views(&mut self) {
        let sf = self.sf.clone();
        let Some(aid) = self.artist_id.clone() else {
            self.cap("Artist pages (discography, singles, appears on, similar)", "skipped", "no artist id");
            return;
        };
        let mut counts = Vec::new();
        let mut failed = Vec::new();
        for view in [
            "full-albums",
            "singles",
            "appears-on-albums",
            "compilation-albums",
            "live-albums",
            "similar-artists",
            "top-songs",
            "latest-release",
            "featured-playlists",
            "top-music-videos",
        ] {
            let r = self
                .api
                .get(
                    &format!("catalog: artist view {view}"),
                    &format!("/v1/catalog/{sf}/artists/{aid}/view/{view}?limit=10"),
                    false,
                )
                .await;
            if r.ok() {
                counts.push(format!("{view} {}", r.data().len()));
            } else {
                failed.push(format!("{view}: {}", status_text(&r)));
            }
        }
        let result = if failed.is_empty() {
            "works"
        } else if counts.is_empty() {
            "fails"
        } else {
            "partial"
        };
        let mut evidence = counts.join(", ");
        if !failed.is_empty() {
            evidence += &format!("; failed: {}", failed.join(", "));
        }
        self.cap("Artist pages (discography, singles, appears on, similar)", result, evidence);
    }

    async fn stations(&mut self) {
        let sf = self.sf.clone();
        if let Some((song_id, ..)) = self.chart_songs.first().cloned() {
            let r = self
                .api
                .get("catalog: song station", &format!("/v1/catalog/{sf}/songs/{song_id}/station"), false)
                .await;
            if let Some(id) = r.data().first().and_then(|d| d["id"].as_str()) {
                self.samples.insert("station".into(), json!(id));
            }
            self.cap_from("Station from a song", &r, format!("{} station(s)", r.data().len()));
        }
        if let Some(aid) = self.artist_id.clone() {
            let r = self
                .api
                .get("catalog: artist station", &format!("/v1/catalog/{sf}/artists/{aid}/station"), false)
                .await;
            self.cap_from("Station from an artist", &r, format!("{} station(s)", r.data().len()));
        }
        self.cap(
            "Station from an album",
            "not documented",
            "albums have no station relationship; start the station of the album's first song or of its artist",
        );
        let live = self
            .api
            .get(
                "catalog: live radio stations",
                &format!("/v1/catalog/{sf}/stations?filter[featured]=apple-music-live-radio"),
                false,
            )
            .await;
        if !self.samples.contains_key("station") {
            if let Some(id) = live.data().first().and_then(|d| d["id"].as_str()) {
                self.samples.insert("station".into(), json!(id));
            }
        }
        self.cap_from("Live radio stations", &live, format!("{} station(s)", live.data().len()));
        let personal = self
            .api
            .get("catalog: personal station", &format!("/v1/catalog/{sf}/stations?filter[identity]=personal"), true)
            .await;
        self.cap_from("Personal station", &personal, format!("{} station(s)", personal.data().len()));
    }

    // -- library and personal endpoints -------------------------------------

    async fn library(&mut self, max_pages: usize) {
        let mut rows = Vec::new();
        for kind in ["songs", "albums", "playlists", "artists", "music-videos"] {
            rows.push(self.page_library(kind, max_pages).await);
        }
        self.facts.insert("library_paging".into(), json!(rows));

        if let Some(pid) = self.library_playlist_id.clone() {
            let r = self
                .api
                .get("me: library playlist tracks", &format!("/v1/me/library/playlists/{pid}/tracks?limit=100"), true)
                .await;
            self.cap_from("Library playlist tracks", &r, format!("{} tracks on the first page", r.data().len()));
        }
        let r = self
            .api
            .get("me: library songs page with catalog", "/v1/me/library/songs?limit=100&include=catalog", true)
            .await;
        let with_catalog = r
            .data()
            .iter()
            .filter(|s| s["relationships"]["catalog"]["data"].as_array().is_some_and(|a| !a.is_empty()))
            .count();
        self.cap_from(
            "Library songs with their catalog versions (include=catalog)",
            &r,
            format!(
                "{with_catalog}/{} songs carry a catalog resource; {:.0} ms, {} KB per 100",
                r.data().len(),
                r.ms,
                r.raw.len() / 1024
            ),
        );
        if let Some((status, encoding, wire)) = self.api.wire_size_gzip("/v1/me/library/songs?limit=100", true).await {
            let plain = self.facts["library_paging"][0]["first_page_kb"].as_f64().unwrap_or(0.0);
            self.facts.insert(
                "gzip_library_page".into(),
                json!({ "status": status, "content_encoding": encoding, "wire_kb": round1(wire as f64 / 1024.0), "identity_kb": plain }),
            );
            self.cap(
                "Compressed responses (Accept-Encoding: gzip)",
                if encoding == "gzip" { "works" } else { "partial" },
                format!(
                    "100 library songs: {} KB on the wire with {encoding} vs {plain} KB uncompressed",
                    round1(wire as f64 / 1024.0)
                ),
            );
        }
    }

    async fn page_library(&mut self, kind: &str, max_pages: usize) -> Value {
        let mut path = format!("/v1/me/library/{kind}?limit=100");
        let (mut pages, mut items, mut times, mut kb) = (0usize, 0usize, Vec::new(), Vec::new());
        let mut total: Option<u64> = None;
        let mut keys: BTreeMap<String, usize> = BTreeMap::new();
        let mut catalog_ids = 0usize;
        let mut has_next = false;
        let started = Instant::now();
        let mut first_status = String::new();
        loop {
            let name = format!("me: library {kind}");
            let r = if pages == 0 {
                self.api.get(&name, &path, true).await
            } else {
                self.api.send(Method::GET, &path, None, true).await
            };
            if !r.ok() {
                if pages == 0 {
                    first_status = status_text(&r);
                }
                break;
            }
            pages += 1;
            times.push(r.ms);
            kb.push(r.raw.len() as f64 / 1024.0);
            if total.is_none() {
                total = r.body["meta"]["total"].as_u64();
            }
            for item in r.data() {
                items += 1;
                if let Some(a) = item["attributes"].as_object() {
                    for k in a.keys() {
                        *keys.entry(k.clone()).or_default() += 1;
                    }
                }
                let catalog_id = item["attributes"]["playParams"]["catalogId"].as_str();
                if catalog_id.is_some() {
                    catalog_ids += 1;
                }
                if kind == "songs" && self.library_song_catalog_id.is_none() {
                    self.library_song_catalog_id = catalog_id.map(str::to_string);
                }
                if kind == "playlists" && self.library_playlist_id.is_none() {
                    self.library_playlist_id = item["id"].as_str().map(str::to_string);
                }
            }
            match r.body["next"].as_str() {
                Some(next) => {
                    has_next = true;
                    if pages >= max_pages {
                        break;
                    }
                    path = if next.contains("limit=") { next.to_string() } else { format!("{next}&limit=100") };
                }
                None => break,
            }
        }
        let elapsed = started.elapsed().as_secs_f64();
        let page_ms = Summary::of(&times);
        let presence: BTreeMap<String, String> =
            keys.iter().map(|(k, n)| (k.clone(), format!("{}%", n * 100 / items.max(1)))).collect();
        let full_sync_s = total.map(|t| round1(t.div_ceil(100) as f64 * page_ms.p50 / 1000.0));
        let feature = format!("Library {kind}: paging");
        if pages == 0 {
            let result = if first_status.starts_with("skipped") { "skipped" } else { "fails" };
            self.cap(&feature, result, first_status);
        } else {
            self.cap(
                &feature,
                "works",
                format!(
                    "{items} items in {pages} page(s), p50 {:.0} ms/page; meta.total {}; next links {}",
                    page_ms.p50,
                    total.map_or("absent".to_string(), |t| t.to_string()),
                    if has_next { "yes" } else { "no (single page)" }
                ),
            );
        }
        json!({
            "kind": kind,
            "pages": pages,
            "items": items,
            "meta_total": total,
            "page_ms": page_ms.to_json(),
            "first_page_kb": kb.first().map(|k| round1(*k)),
            "seconds": round1(elapsed),
            "estimated_full_sync_s": full_sync_s,
            "with_catalog_id": catalog_ids,
            "attribute_presence": presence,
        })
    }

    async fn personal(&mut self, library_term: &str) {
        let t = enc(library_term);
        let r = self
            .api
            .get("me: library search", &format!("/v1/me/library/search?term={t}&types=library-songs,library-albums,library-artists,library-playlists&limit=10"), true)
            .await;
        self.cap_from(
            "Library search (server side)",
            &r,
            format!(
                "{} results in {:.0} ms (Tempo searches its own SQLite index; this is the fallback)",
                r.items(),
                r.ms
            ),
        );
        let r = self.api.get("me: recently added", "/v1/me/library/recently-added?limit=10", true).await;
        self.cap_from("Recently added", &r, format!("{} items", r.data().len()));
        let r = self.api.get("me: recommendations", "/v1/me/recommendations?limit=10", true).await;
        let kinds: Vec<String> = r
            .data()
            .iter()
            .map(|d| {
                format!(
                    "{} ({} items)",
                    d["attributes"]["kind"].as_str().unwrap_or("?"),
                    d["relationships"]["contents"]["data"].as_array().map_or(0, Vec::len)
                )
            })
            .collect();
        self.cap_from(
            "Recommendations (Home: made for you, mixes)",
            &r,
            format!("{} groups: {}", r.data().len(), kinds.join(", ")),
        );
        let r = self.api.get("me: recently played", "/v1/me/recent/played?limit=10", true).await;
        self.cap_from("Recently played (albums, playlists, stations)", &r, format!("{} items", r.data().len()));
        let r = self
            .api
            .get("me: recently played tracks", "/v1/me/recent/played/tracks?limit=10&types=songs,library-songs", true)
            .await;
        self.cap_from("Recently played tracks", &r, format!("{} tracks", r.data().len()));
        let r = self.api.get("me: recent radio stations", "/v1/me/recent/radio-stations?limit=10", true).await;
        self.cap_from("Recent radio stations", &r, format!("{} stations", r.data().len()));
        let r = self.api.get("me: heavy rotation", "/v1/me/history/heavy-rotation?limit=10", true).await;
        self.cap_from("Heavy rotation", &r, format!("{} items", r.data().len()));
        if let Some((song_id, ..)) = self.chart_songs.first().cloned() {
            let r = self
                .api
                .get("me: rating of a catalog song", &format!("/v1/me/ratings/songs?ids={song_id}"), true)
                .await;
            // 404 is the documented answer when a song has no rating.
            let ok = r.ok() || r.status == 404;
            let result = if r.status == 0 {
                "skipped"
            } else if ok {
                "works"
            } else {
                "fails"
            };
            let ev = match r.status {
                0 => r.note.clone(),
                404 => "HTTP 404 = the song has no rating (documented answer)".to_string(),
                s => format!("HTTP {s}, {} rating(s)", r.data().len()),
            };
            self.cap("Read ratings (love / dislike)", result, ev);
        }
    }

    // -- writes (opt-in) ------------------------------------------------------

    async fn writes(&mut self) {
        let Some((song_id, song_name, ..)) = self.chart_songs.first().cloned() else {
            self.cap("Write tests", "skipped", "no chart songs");
            return;
        };
        // 1. Rating round trip, restoring the original rating.
        let path = format!("/v1/me/ratings/songs/{song_id}");
        let before = self.api.get("write: rating before", &path, true).await;
        let original =
            if before.ok() { before.data().first().and_then(|d| d["attributes"]["value"].as_i64()) } else { None };
        let love = json!({ "type": "rating", "attributes": { "value": 1 } });
        let put = self.api.call("write: love song", Method::PUT, &path, Some(&love), true).await;
        let after = self.api.get("write: rating after love", &path, true).await;
        let loved = after.data().first().and_then(|d| d["attributes"]["value"].as_i64()) == Some(1);
        let restore = match original {
            None => self.api.call("write: remove rating (restore)", Method::DELETE, &path, None, true).await,
            Some(v) => {
                let body = json!({ "type": "rating", "attributes": { "value": v } });
                self.api.call("write: restore original rating", Method::PUT, &path, Some(&body), true).await
            }
        };
        let check = self.api.get("write: rating after restore", &path, true).await;
        let now = if check.ok() { check.data().first().and_then(|d| d["attributes"]["value"].as_i64()) } else { None };
        let restored = now == original;
        let rating = |v: Option<i64>| match v {
            None => "none".to_string(),
            Some(1) => "loved".to_string(),
            Some(-1) => "disliked".to_string(),
            Some(v) => v.to_string(),
        };
        self.cap(
            "Love / unlove (ratings write)",
            if put.ok() && loved && restore.ok() && restored { "works" } else { "fails" },
            format!(
                "PUT {} → read back {}; restore {} → rating {} (was {}){}",
                put.status,
                if loved { "loved" } else { "NOT loved" },
                restore.status,
                rating(now),
                rating(original),
                if restored { "" } else { " — CHECK THIS SONG'S RATING BY HAND" }
            ),
        );

        // 2. Add to library, idempotently: a song that is already there.
        match self.library_song_catalog_id.clone() {
            Some(cid) => {
                let r = self
                    .api
                    .call(
                        "write: add to library (already there)",
                        Method::POST,
                        &format!("/v1/me/library?ids[songs]={cid}"),
                        None,
                        true,
                    )
                    .await;
                self.cap_from(
                    "Add to library",
                    &r,
                    format!("HTTP {} for a song already in the library (no change)", r.status),
                );
            }
            None => self.cap(
                "Add to library",
                "skipped",
                "no library song with a catalog id; not adding a new item, because the API cannot remove it again",
            ),
        }

        // 3. Create a clearly named playlist and add a track to it.
        let date = results::now_iso();
        let create = json!({
            "attributes": { "name": PLAYLIST_NAME, "description": format!("Created by the Tempo Phase 0 API spike on {date}. Safe to delete.") },
            "relationships": { "tracks": { "data": [ { "id": song_id, "type": "songs" } ] } }
        });
        let r = self
            .api
            .call("write: create playlist", Method::POST, "/v1/me/library/playlists", Some(&create), true)
            .await;
        let pid = r.data().first().and_then(|d| d["id"].as_str()).map(str::to_string);
        self.cap_from(
            "Create playlist (with a first track)",
            &r,
            format!("HTTP {}: \"{PLAYLIST_NAME}\" created", r.status),
        );
        if let Some(pid) = pid {
            let second = self.chart_songs.get(1).map(|s| s.0.clone()).unwrap_or_else(|| song_id.clone());
            let add = json!({ "data": [ { "id": second, "type": "songs" } ] });
            let r = self
                .api
                .call(
                    "write: add track to playlist",
                    Method::POST,
                    &format!("/v1/me/library/playlists/{pid}/tracks"),
                    Some(&add),
                    true,
                )
                .await;
            let mut tracks = 0;
            for attempt in 0..4 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                let t = self.api.send(Method::GET, &format!("/v1/me/library/playlists/{pid}/tracks"), None, true).await;
                tracks = t.data().len();
                if tracks >= 2 {
                    break;
                }
            }
            self.cap_from(
                "Add tracks to a playlist",
                &r,
                format!("HTTP {}; playlist now lists {tracks} track(s)", r.status),
            );
        }
        println!(
            "\nNOTE: the API cannot delete playlists. Delete \"{PLAYLIST_NAME}\" in the Apple Music app when you are done.\n(The rating of \"{song_name}\" was restored.)"
        );
    }

    fn not_documented(&mut self) {
        for (feature, note) in [
            (
                "Rename a playlist",
                "no documented endpoint (PATCH on library playlists is not in Apple's reference); not attempted",
            ),
            ("Remove tracks from a playlist", "no documented endpoint; not attempted"),
            ("Delete a playlist", "no documented endpoint; not attempted"),
            ("Remove items from the library", "no documented endpoint; not attempted"),
            ("Lyrics from Apple", "no documented endpoint for third parties; Tempo uses LRCLIB (spec)"),
        ] {
            self.cap(feature, "not documented", note);
        }
        self.cap(
            "Lossless / Hi-Res playback through MusicKit JS",
            "not available",
            "MusicKit JS plays AAC 256 kbps; the badges above are catalog metadata only",
        );
    }
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn main() {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ERROR: tokio runtime: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = rt.block_on(run()) {
        eprintln!("ERROR: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Res<()> {
    let args = Args::from_env();
    if args.flag("help") || args.cmd() == "help" {
        println!("{USAGE}");
        return Ok(());
    }
    let mem_report = args.flag("mem-report");
    let start_mem = mem::snapshot("process start", &[]);
    let dev = tokens::load_dev_token()?;
    let user = tokens::load_music_user_token();
    let origin = args.value("origin").map(str::to_string).or_else(|| match &dev.origin_claim {
        Some(Value::Array(a)) => a.first().and_then(|v| v.as_str()).map(str::to_string),
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    });
    println!(
        "Developer token: {} ({} days left){}. Music User Token: {}.",
        dev.source,
        dev.days_left().map_or("?".to_string(), |d| d.to_string()),
        origin.as_deref().map(|o| format!(", origin {o}")).unwrap_or_default(),
        user.as_deref().map(tokens::redact).unwrap_or_else(|| "none (catalog only)".into())
    );
    let write_tests = args.flag("write-tests");
    if write_tests && user.is_some() && !args.flag("yes") && prompt::interactive() {
        println!(
            "\n--write-tests will, on your Apple Music account:\n  1. love the #1 chart song, then restore its previous rating\n  2. re-add a song that is already in your library (no change)\n  3. create a playlist \"{PLAYLIST_NAME}\" with two chart songs; the API cannot delete it, so you delete it in Apple Music afterwards"
        );
        if prompt::yes_no("Continue?") != Some(true) {
            return Err("write tests cancelled".into());
        }
    }

    let mut builder = Client::builder().timeout(Duration::from_secs(30)).user_agent("TempoPhase0/0.0");
    if args.flag("no-proxy") {
        builder = builder.no_proxy();
    }
    let http = builder.build().ctx("HTTP client")?;
    let mut p = Probe {
        api: Api {
            http,
            base: args.string("base", APPLE_API),
            dev: dev.jwt.trim().to_string(),
            user,
            origin,
            log: Vec::new(),
            throttled: 0,
            calls: 0,
        },
        sf: String::new(),
        caps: Vec::new(),
        facts: Map::new(),
        samples: Map::new(),
        memory: Vec::new(),
        mem_report,
        chart_songs: Vec::new(),
        chart_albums: Vec::new(),
        artist_id: None,
        library_song_catalog_id: None,
        library_playlist_id: None,
    };
    p.memory.push(json!({
        "checkpoint": "process start",
        "private_ws_mb": start_mem.procs.first().and_then(|p| p.private_ws).map(mib),
        "working_set_mb": start_mem.procs.first().map(|p| mib(p.working_set)),
        "commit_mb": start_mem.procs.first().and_then(|p| p.commit).map(mib),
    }));
    let started = Instant::now();

    let fallback = args.string("storefront", "us");
    p.storefront(&fallback).await;
    let sf2 = args.string("storefront2", if p.sf == "us" { "gb" } else { "us" });
    p.charts(&sf2).await;
    p.checkpoint("after first requests (TLS, HTTP/2 up)");
    p.genres().await;
    p.search(&args.string("term", "love")).await;
    p.companion_mapping().await;
    p.details_and_badges().await;
    p.artist_views().await;
    p.stations().await;
    p.checkpoint("after catalog checks");
    let max_pages = if args.flag("full") { usize::MAX } else { args.get("max-pages", 3usize).max(1) };
    p.library(max_pages).await;
    p.personal(&args.string("library-term", "love")).await;
    p.checkpoint("after library paging (responses dropped)");
    if write_tests {
        p.writes().await;
    } else {
        p.cap("Write tests (rating, add to library, playlists)", "skipped", "run with --write-tests");
    }
    p.not_documented();

    let total_s = round1(started.elapsed().as_secs_f64());
    let first_ms = p.api.log.first().and_then(|l| l["ms"].as_f64());
    let result = json!({
        "scenario": "api",
        "environment": sysinfo::environment(),
        "api_base": p.api.base,
        "storefront": p.sf,
        "music_user_token": p.api.user.is_some(),
        "developer_token_days_left": dev.days_left(),
        "requests": p.api.calls,
        "throttled_429": p.api.throttled,
        "first_request_ms": first_ms,
        "total_seconds": total_s,
        "capabilities": p.caps,
        "facts": p.facts,
        "memory": p.memory,
        "log": p.api.log,
    });
    results::write_json("api", &result).ctx("write api.json")?;
    write_md(&result)?;
    if !p.samples.is_empty() {
        p.samples.insert("storefront".into(), json!(p.sf));
        p.samples.insert("source".into(), json!("public charts (not your library)"));
        results::write_json("sample-ids", &Value::Object(p.samples)).ctx("write sample-ids.json")?;
    }
    println!(
        "\n{} requests in {total_s} s, {} answered 429. Raw responses: {}",
        p.api.calls,
        p.api.throttled,
        results::private_dir().join("api").display()
    );
    Ok(())
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn write_md(v: &Value) -> Res<()> {
    let base = v["api_base"].as_str().unwrap_or(APPLE_API);
    let base_note = if base == APPLE_API {
        String::new()
    } else {
        format!(
            "- **API base {base} is not Apple's API.** This run tested the probe code against a stand-in server; its results say nothing about Apple Music.\n"
        )
    };
    let mut md = format!(
        "# API spike (Apple Music API from Rust)\n\n- Measured: {} on {}\n{base_note}- Storefront {}; Music User Token: {}; {} requests in {} s; first request (TLS + HTTP/2 setup) {} ms; HTTP 429 answers: {}\n\n## Capabilities\n\n",
        cell(&v["environment"]["measured_at"]),
        cell(&v["environment"]["os"]),
        cell(&v["storefront"]),
        if v["music_user_token"].as_bool() == Some(true) { "yes" } else { "no (catalog only)" },
        v["requests"],
        v["total_seconds"],
        cell(&v["first_request_ms"]),
        v["throttled_429"],
    );
    let caps: Vec<Vec<String>> = v["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| vec![cell(&c["feature"]), cell(&c["result"]), cell(&c["evidence"])])
        .collect();
    md += &md_table(&["Feature", "Result", "Evidence"], &caps);

    md += "\n## Library paging (100 per page)\n\n";
    let paging: Vec<Vec<String>> = v["facts"]["library_paging"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let presence = r["attribute_presence"]
                .as_object()
                .map(|o| o.iter().map(|(k, p)| format!("{k} {}", cell(p))).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            vec![
                cell(&r["kind"]),
                cell(&r["pages"]),
                cell(&r["items"]),
                cell(&r["meta_total"]),
                cell(&r["page_ms"]["p50"]),
                cell(&r["first_page_kb"]),
                cell(&r["estimated_full_sync_s"]),
                cell(&r["with_catalog_id"]),
                presence,
            ]
        })
        .collect();
    md += &md_table(
        &[
            "Type",
            "Pages read",
            "Items",
            "meta.total",
            "ms/page p50",
            "KB/page",
            "Full sync est. s",
            "With catalog id",
            "Attributes present",
        ],
        &paging,
    );

    md += "\n## Memory of this process (reqwest + tokio + native TLS)\n\n";
    let mem_rows: Vec<Vec<String>> = v["memory"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            vec![cell(&m["checkpoint"]), cell(&m["private_ws_mb"]), cell(&m["commit_mb"]), cell(&m["working_set_mb"])]
        })
        .collect();
    md += &md_table(&["Checkpoint", "Private WS MB", "Commit MB", "WS MB"], &mem_rows);

    md += "\n## Requests\n\n";
    let log: Vec<Vec<String>> = v["log"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            vec![
                cell(&l["name"]),
                cell(&l["method"]),
                format!("`{}`", cell(&l["path"])),
                cell(&l["status"]),
                cell(&l["ms"]),
                cell(&l["kb"]),
                cell(&l["items"]),
                cell(&l["http"]),
                cell(&l["note"]),
            ]
        })
        .collect();
    md += &md_table(&["Check", "Method", "Path", "Status", "ms", "KB", "Items", "HTTP", "Note"], &log);
    md += "\nLibrary ids and library search terms are redacted. Raw responses (your library) are only in results/private/api/.\n";
    results::write_md("api", &md).ctx("write api.md")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_library_ids_and_me_terms() {
        assert_eq!(
            redact_path("/v1/me/library/playlists/p.AbCdEf123/tracks"),
            "/v1/me/library/playlists/{library-id}/tracks"
        );
        assert_eq!(
            redact_path("/v1/me/ratings/library-songs?ids=i.ABCDEFG1,i.HIJKLMN2"),
            "/v1/me/ratings/library-songs?ids={library-id},{library-id}"
        );
        assert_eq!(
            redact_path("/v1/me/library/search?term=secret&types=library-songs"),
            "/v1/me/library/search?term=…&types=library-songs"
        );
        // Catalog ids (pl./ra.) and catalog search terms are public.
        assert_eq!(redact_path("/v1/catalog/us/playlists/pl.u-123456789"), "/v1/catalog/us/playlists/pl.u-123456789");
        assert_eq!(redact_path("/v1/catalog/us/search?term=love"), "/v1/catalog/us/search?term=love");
        // Short tokens after a dot are not ids.
        assert_eq!(redact_path("/v1/me/x/a.b"), "/v1/me/x/a.b");
    }

    #[test]
    fn percent_encoding() {
        assert_eq!(enc("Beyoncé & Jay-Z"), "Beyonc%C3%A9%20%26%20Jay-Z");
        assert_eq!(enc("a+b/c"), "a%2Bb%2Fc");
    }

    #[test]
    fn item_counts() {
        let r = Resp { status: 200, body: json!({ "data": [1, 2, 3] }), ..Default::default() };
        assert_eq!(r.items(), 3);
        let s = Resp {
            status: 200,
            body: json!({ "results": { "songs": { "data": [1, 2] }, "albums": { "data": [1] } } }),
            ..Default::default()
        };
        assert_eq!(s.items(), 3);
        let h = Resp { status: 200, body: json!({ "results": { "terms": ["a", "b"] } }), ..Default::default() };
        assert_eq!(h.items(), 2);
        let c =
            Resp { status: 200, body: json!({ "results": { "songs": [ { "data": [1, 2] } ] } }), ..Default::default() };
        assert_eq!(c.items(), 2);
        assert!(!Resp::default().ok());
    }

    #[test]
    fn api_error_text() {
        assert_eq!(
            api_error(&json!({ "errors": [ { "code": "40400", "title": "Resource Not Found" } ] })),
            "40400 Resource Not Found"
        );
        assert_eq!(api_error(&Value::Null), "");
    }
}
