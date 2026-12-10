//! Phase 0 UI spike (Slint): a virtualized 20,000-row song table and a
//! 500-album artwork grid.
//!
//! The automated benchmark scrolls both views (steady, fling, random jumps),
//! records frame intervals and memory per phase, then simulates
//! minimize-to-tray (drop caches, trim) and restore. Results go to
//! `results/<out>.{json,md}`. Run with `--no-bench` to scroll by hand.
//!
//! Artwork is synthetic but generated at the exact physical pixel size of a
//! tile on a worker thread, which is what the memory budget depends on.

slint::include_modules!();

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use slint::{
    ComponentHandle, GraphicsAPI, Image, Model, ModelNotify, ModelRc, ModelTracker, RenderingState, Rgba8Pixel,
    SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel,
};
use spike_common::{
    Context, Res,
    args::Args,
    mem,
    results::{self, md_table, mib},
    stats::Summary,
    sysinfo,
};

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

const ALLOCATOR: &str = if cfg!(feature = "mimalloc") { "mimalloc" } else { "system" };
const PAGE: usize = 128;

const USAGE: &str = r#"spike-ui [options]

  --model sqlite|vec     song rows from SQLite pages (default) or one Vec in memory
  --songs 20000 --albums 500 --cols 6 --tile 160
  --art-budget-mb 32     byte budget of the decoded-artwork LRU
  --scroll-seconds 20    length of the steady-scroll phase
  --no-bench             just show the window (scroll by hand); --mem-report prints memory every 5 s
  --out NAME --label TEXT
Renderer: set SLINT_BACKEND=winit-software | winit-femtovg | winit-skia (if built with --features skia)."#;

// ---------------------------------------------------------------------------
// Synthetic library
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.max(1))
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }
}

const WORDS: &[&str] = &[
    "Midnight",
    "Echo",
    "Velvet",
    "Neon",
    "Paper",
    "Golden",
    "River",
    "Static",
    "Summer",
    "Glass",
    "Hollow",
    "Silver",
    "Wild",
    "Electric",
    "Quiet",
    "Northern",
    "Satellite",
    "Ocean",
    "Fever",
    "Shadow",
    "Crystal",
    "Desert",
    "Morning",
    "Thunder",
    "Lonely",
    "Burning",
    "Paradise",
    "Signal",
    "Little",
    "Heart",
    "City",
    "Lights",
    "Dream",
    "Fire",
    "Rain",
    "Stars",
    "Highway",
    "Wolves",
    "Garden",
    "Mirror",
    "Atlas",
    "Orbit",
    "Ember",
    "Harbor",
    "Saint",
    "Machine",
    "Parade",
    "Winter",
    "Tiger",
    "Bloom",
    "Voltage",
    "Comet",
    "Lantern",
    "Kingdom",
    "Drift",
    "Gravity",
    "Honey",
    "Ritual",
    "Nova",
    "Sleep",
];
const GENRES: &[&str] = &[
    "Pop",
    "Rock",
    "Alternative",
    "Electronic",
    "Hip-Hop/Rap",
    "Jazz",
    "Classical",
    "R&B/Soul",
    "Indie",
    "Metal",
    "Folk",
    "Soundtrack",
    "Ambient",
    "Country",
];

struct Song {
    title: String,
    artist: String,
    album: String,
    genre: &'static str,
    year: u32,
    duration_ms: u32,
    plays: u32,
}

struct Album {
    title: SharedString,
    artist: SharedString,
}

fn phrase(rng: &mut Rng, min: usize, max: usize) -> String {
    let n = min + rng.below(max - min + 1);
    (0..n).map(|_| rng.pick(WORDS)).collect::<Vec<_>>().join(" ")
}

fn generate(n_songs: usize, n_albums: usize) -> (Vec<Song>, Vec<Album>) {
    let mut rng = Rng::new(0x5eed_7e3f);
    let artists: Vec<String> = (0..(n_albums / 2).max(1)).map(|_| phrase(&mut rng, 1, 3)).collect();
    let albums: Vec<(String, String)> =
        (0..n_albums.max(1)).map(|i| (phrase(&mut rng, 1, 4), artists[i % artists.len()].clone())).collect();
    let songs = (0..n_songs)
        .map(|i| {
            let (album, artist) = &albums[i % albums.len()];
            Song {
                title: phrase(&mut rng, 1, 5),
                artist: artist.clone(),
                album: album.clone(),
                genre: rng.pick(GENRES),
                year: 1960 + rng.below(66) as u32,
                duration_ms: 90_000 + rng.below(330_000) as u32,
                plays: rng.below(500) as u32,
            }
        })
        .collect();
    let albums = albums.into_iter().take(n_albums).map(|(t, a)| Album { title: t.into(), artist: a.into() }).collect();
    (songs, albums)
}

fn fmt_duration(ms: u32) -> String {
    format!("{}:{:02}", ms / 60_000, (ms / 1000) % 60)
}

fn song_row(title: &str, artist: &str, album: &str, genre: &str, year: u32, duration_ms: u32, plays: u32) -> SongRow {
    SongRow {
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        genre: genre.into(),
        year: year.to_string().into(),
        duration: fmt_duration(duration_ms).into(),
        plays: plays.to_string().into(),
    }
}

// ---------------------------------------------------------------------------
// SQLite: library index with a materialised sort order and FTS5
// ---------------------------------------------------------------------------

fn db_path() -> PathBuf {
    std::env::temp_dir().join("tempo-ui-spike.sqlite")
}

fn remove_db(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

fn build_db(path: &Path, songs: &[Song]) -> rusqlite::Result<rusqlite::Connection> {
    remove_db(path);
    let conn = rusqlite::Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         CREATE TABLE songs(id INTEGER PRIMARY KEY, title TEXT NOT NULL, artist TEXT NOT NULL, album TEXT NOT NULL,
                            genre TEXT NOT NULL, year INTEGER, duration_ms INTEGER, plays INTEGER);
         CREATE INDEX songs_sort ON songs(artist, album, title);
         -- One row per visible position: a sorted view is a cheap range query.
         CREATE TABLE view_order(pos INTEGER PRIMARY KEY, song_id INTEGER NOT NULL);
         CREATE VIRTUAL TABLE songs_fts USING fts5(title, artist, album, content='songs', content_rowid='id', prefix='2 3');",
    )?;
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO songs(title, artist, album, genre, year, duration_ms, plays) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for s in songs {
            stmt.execute(rusqlite::params![s.title, s.artist, s.album, s.genre, s.year, s.duration_ms, s.plays])?;
        }
    }
    tx.execute(
        "INSERT INTO view_order(pos, song_id) SELECT row_number() OVER (ORDER BY artist, album, title) - 1, id FROM songs",
        [],
    )?;
    tx.execute("INSERT INTO songs_fts(songs_fts) VALUES('rebuild')", [])?;
    tx.commit()?;
    Ok(conn)
}

fn micros(t: Instant) -> f64 {
    (t.elapsed().as_secs_f64() * 1e6 * 10.0).round() / 10.0
}

fn db_bench(conn: &rusqlite::Connection, total: usize) -> rusqlite::Result<Value> {
    let mut rng = Rng::new(42);
    let (mut by_pos, mut by_offset, mut fts, mut hits) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut pos_stmt = conn.prepare(
        "SELECT s.title, s.artist, s.album, s.genre, s.year, s.duration_ms, s.plays
         FROM view_order v JOIN songs s ON s.id = v.song_id WHERE v.pos >= ?1 AND v.pos < ?2 ORDER BY v.pos",
    )?;
    let mut off_stmt = conn.prepare(
        "SELECT title, artist, album, genre, year, duration_ms, plays FROM songs ORDER BY artist, album, title LIMIT 128 OFFSET ?1",
    )?;
    for _ in 0..50 {
        let start = rng.below(total.saturating_sub(PAGE).max(1)) as i64;
        let t = Instant::now();
        let _ = pos_stmt.query_map([start, start + PAGE as i64], |_| Ok(()))?.count();
        by_pos.push(micros(t));
        let t = Instant::now();
        let _ = off_stmt.query_map([start], |_| Ok(()))?.count();
        by_offset.push(micros(t));
    }
    let mut fts_stmt = conn.prepare("SELECT rowid FROM songs_fts WHERE songs_fts MATCH ?1 LIMIT 50")?;
    for _ in 0..30 {
        let w = rng.pick(WORDS);
        let q = format!("{}*", &w[..3.min(w.len())]);
        let t = Instant::now();
        let n = fts_stmt.query_map([&q], |_| Ok(()))?.count();
        fts.push(micros(t));
        hits.push(n as f64);
    }
    Ok(json!({
        "page_by_position_us": Summary::of(&by_pos).to_json(),
        "page_by_offset_us": Summary::of(&by_offset).to_json(),
        "fts5_prefix_query_us": Summary::of(&fts).to_json(),
        "fts5_hits_per_query": Summary::of(&hits).to_json(),
    }))
}

/// Song rows fetched from SQLite one page at a time, with a small page LRU.
struct PagedSongs {
    conn: rusqlite::Connection,
    total: usize,
    pages: RefCell<VecDeque<(usize, Rc<Vec<SongRow>>)>>,
    max_pages: usize,
    notify: ModelNotify,
    query_us: RefCell<Vec<f64>>,
}

impl PagedSongs {
    fn page(&self, page: usize) -> Option<Rc<Vec<SongRow>>> {
        {
            let mut pages = self.pages.borrow_mut();
            if let Some(i) = pages.iter().position(|(p, _)| *p == page) {
                let entry = pages.remove(i)?;
                let rows = entry.1.clone();
                pages.push_front(entry);
                return Some(rows);
            }
        }
        let t = Instant::now();
        let rows = Rc::new(self.query(page).ok()?);
        self.query_us.borrow_mut().push(micros(t));
        let mut pages = self.pages.borrow_mut();
        pages.push_front((page, rows.clone()));
        pages.truncate(self.max_pages);
        Some(rows)
    }

    fn query(&self, page: usize) -> rusqlite::Result<Vec<SongRow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.title, s.artist, s.album, s.genre, s.year, s.duration_ms, s.plays
             FROM view_order v JOIN songs s ON s.id = v.song_id WHERE v.pos >= ?1 AND v.pos < ?2 ORDER BY v.pos",
        )?;
        let start = (page * PAGE) as i64;
        let rows = stmt.query_map([start, start + PAGE as i64], |r| {
            Ok(song_row(
                &r.get::<_, String>(0)?,
                &r.get::<_, String>(1)?,
                &r.get::<_, String>(2)?,
                &r.get::<_, String>(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?;
        rows.collect()
    }

    fn clear(&self) {
        self.pages.borrow_mut().clear();
        let _ = self.conn.execute_batch("PRAGMA shrink_memory");
    }
}

impl Model for PagedSongs {
    type Data = SongRow;

    fn row_count(&self) -> usize {
        self.total
    }

    fn row_data(&self, row: usize) -> Option<SongRow> {
        if row >= self.total {
            return None;
        }
        self.page(row / PAGE)?.get(row % PAGE).cloned()
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

// ---------------------------------------------------------------------------
// Artwork: worker-generated tiles at the exact pixel size, byte-budget LRU
// ---------------------------------------------------------------------------

struct ArtCache {
    map: HashMap<u32, (Image, usize)>,
    order: VecDeque<u32>,
    used: usize,
    budget: usize,
    peak: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
    decoded: u64,
}

impl ArtCache {
    fn new(budget: usize) -> Self {
        ArtCache {
            map: HashMap::new(),
            order: VecDeque::new(),
            used: 0,
            budget,
            peak: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            decoded: 0,
        }
    }

    fn get(&mut self, id: u32) -> Option<Image> {
        match self.map.get(&id) {
            Some((img, _)) => {
                let img = img.clone();
                if let Some(i) = self.order.iter().position(|x| *x == id) {
                    self.order.remove(i);
                }
                self.order.push_back(id);
                self.hits += 1;
                Some(img)
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    fn insert(&mut self, id: u32, img: Image, bytes: usize) {
        while self.used + bytes > self.budget {
            let Some(old) = self.order.pop_front() else { break };
            if let Some((_, b)) = self.map.remove(&old) {
                self.used -= b;
                self.evictions += 1;
            }
        }
        self.map.insert(id, (img, bytes));
        self.order.push_back(id);
        self.used += bytes;
        self.peak = self.peak.max(self.used);
        self.decoded += 1;
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.used = 0;
    }
}

fn render_art(id: u32, px: u32) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(px, px);
    let h = (id as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let c0 = [(h >> 8) as u8, (h >> 16) as u8, (h >> 24) as u8];
    let c1 = [(h >> 32) as u8, (h >> 40) as u8, (h >> 48) as u8];
    let half = px as f32 / 2.0;
    let ring_w = (px as f32 / 9.0).max(1.0);
    for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % px) as f32, (i as u32 / px) as f32);
        let t = (x + y) / (2.0 * px as f32);
        let ring = if (((x - half).hypot(y - half) / ring_w) as u32) % 2 == 0 { 0 } else { 28 };
        let mix = |a: u8, b: u8| ((a as f32 * (1.0 - t) + b as f32 * t) as u8).saturating_add(ring);
        *p = Rgba8Pixel::new(mix(c0[0], c1[0]), mix(c0[1], c1[1]), mix(c0[2], c1[2]), 255);
    }
    buf
}

struct AlbumGrid {
    albums: Vec<Album>,
    cols: usize,
    art: RefCell<ArtCache>,
    pending: RefCell<HashSet<u32>>,
    suspended: Cell<bool>,
    /// Physical tile size; known only once a window exists (per-monitor DPI).
    px: Cell<u32>,
    placeholder: Image,
    notify: ModelNotify,
    request_tx: mpsc::Sender<(u32, u32)>,
    worker_us: RefCell<Vec<f64>>,
}

thread_local! {
    static GRID: RefCell<Option<Rc<AlbumGrid>>> = const { RefCell::new(None) };
}

impl AlbumGrid {
    fn deliver(&self, id: u32, buf: SharedPixelBuffer<Rgba8Pixel>, us: f64) {
        self.pending.borrow_mut().remove(&id);
        self.worker_us.borrow_mut().push(us);
        if self.suspended.get() || buf.width() != self.px.get() {
            return;
        }
        let bytes = (buf.width() * buf.height() * 4) as usize;
        self.art.borrow_mut().insert(id, Image::from_rgba8(buf), bytes);
        self.notify.row_changed(id as usize / self.cols);
    }

    /// Tile size for the window's current scale factor. A change (window
    /// moved to another monitor) invalidates every cached tile.
    fn set_scale(&self, logical: u32, scale: f32) {
        let px = (logical as f32 * scale).ceil() as u32;
        if px != self.px.get() {
            self.px.set(px);
            self.art.borrow_mut().clear();
            self.notify.reset();
        }
    }

    /// Minimize to tray: drop every decoded image and stop loading.
    fn suspend(&self) {
        self.suspended.set(true);
        self.art.borrow_mut().clear();
        self.pending.borrow_mut().clear();
        self.notify.reset();
    }

    fn resume(&self) {
        self.suspended.set(false);
        self.notify.reset();
    }
}

impl Model for AlbumGrid {
    type Data = AlbumRow;

    fn row_count(&self) -> usize {
        self.albums.len().div_ceil(self.cols)
    }

    fn row_data(&self, row: usize) -> Option<AlbumRow> {
        let start = row * self.cols;
        if start >= self.albums.len() {
            return None;
        }
        let end = (start + self.cols).min(self.albums.len());
        let suspended = self.suspended.get();
        let tiles: Vec<AlbumTile> = (start..end)
            .map(|i| {
                let id = i as u32;
                let art = self.art.borrow_mut().get(id).unwrap_or_else(|| {
                    if !suspended && self.pending.borrow_mut().insert(id) {
                        let _ = self.request_tx.send((id, self.px.get()));
                    }
                    self.placeholder.clone()
                });
                AlbumTile { title: self.albums[i].title.clone(), artist: self.albums[i].artist.clone(), art }
            })
            .collect();
        Some(AlbumRow { tiles: ModelRc::new(VecModel::from(tiles)) })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

fn start_art_worker() -> mpsc::Sender<(u32, u32)> {
    let (tx, rx) = mpsc::channel::<(u32, u32)>();
    std::thread::spawn(move || {
        for (id, px) in rx {
            let t = Instant::now();
            let buf = render_art(id, px);
            let us = micros(t);
            let _ = slint::invoke_from_event_loop(move || {
                GRID.with(|g| {
                    if let Some(grid) = g.borrow().as_ref() {
                        grid.deliver(id, buf, us);
                    }
                })
            });
        }
    });
    tx
}

// ---------------------------------------------------------------------------
// Frame timing
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Frames {
    /// Per-frame binding probe (every renderer, while a list scrolls).
    probe: Vec<Instant>,
    /// Rendering notifier (GPU renderers only).
    before: Vec<Instant>,
    after: Vec<Instant>,
    render_ms: Vec<(Instant, f64)>,
    last_before: Option<Instant>,
    api: Option<&'static str>,
}

impl Frames {
    fn starts(&self) -> (&'static str, &[Instant]) {
        if self.before.is_empty() { ("frame-probe", &self.probe) } else { ("rendering-notifier", &self.before) }
    }
    /// Best available "frame on screen" timestamps.
    fn ends(&self) -> &[Instant] {
        if self.after.is_empty() { &self.probe } else { &self.after }
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn frame_stats(times: &[Instant], from: Instant, to: Instant, refresh_hz: f64) -> Value {
    let ts: Vec<Instant> = times.iter().copied().filter(|t| *t >= from && *t <= to).collect();
    let intervals: Vec<f64> = ts.windows(2).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0).collect();
    let budget = 1000.0 / refresh_hz;
    let jank = intervals.iter().filter(|i| **i > budget * 1.5).count();
    let secs = (to - from).as_secs_f64();
    json!({
        "frames": ts.len(),
        "fps": if secs > 0.0 { round1(ts.len() as f64 / secs) } else { 0.0 },
        "interval_ms": if intervals.is_empty() { Value::Null } else { Summary::of(&intervals).to_json() },
        "jank_frames": jank,
        "jank_pct": if intervals.is_empty() { Value::Null } else { json!(round1(jank as f64 / intervals.len() as f64 * 100.0)) },
        "frame_budget_ms": (budget * 100.0).round() / 100.0,
    })
}

/// Time from each event (jump, show) to the first frame after it.
fn latency_ms(events: &[Instant], frames: &[Instant]) -> Vec<f64> {
    events.iter().filter_map(|e| frames.iter().find(|f| *f >= e).map(|f| (*f - *e).as_secs_f64() * 1000.0)).collect()
}

// ---------------------------------------------------------------------------
// Benchmark driver
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Kind {
    Startup,
    Scroll {
        speed: f64,
        albums: bool,
        one_pass: bool,
    },
    Jumps {
        albums: bool,
    },
    Minimized,
    /// Window hidden (tray), caches dropped, working set trimmed.
    Hidden,
    /// Window component destroyed (tray), caches dropped, trimmed.
    Destroyed,
    /// Window created again and the album grid scrolled once.
    Recreated {
        speed: f64,
    },
}

struct PhaseDef {
    name: &'static str,
    kind: Kind,
    seconds: f64,
}

struct Bench {
    phases: Vec<PhaseDef>,
    idx: usize,
    started: Instant,
    seconds: f64,
    next_jump: f64,
    jumps: Vec<Instant>,
    trim_at: Option<f64>,
    query_mark: usize,
    rng: Rng,
    results: Vec<Value>,
    done: bool,
}

struct Ctx {
    /// Strong handle; `None` while the window is destroyed (tray only).
    app: RefCell<Option<AppWindow>>,
    songs_model: ModelRc<SongRow>,
    frames: Rc<RefCell<Frames>>,
    grid: Rc<AlbumGrid>,
    paged: Option<Rc<PagedSongs>>,
    tile: u32,
    status: String,
    refresh_hz: f64,
    mem_report: bool,
    notifier_ok: Cell<bool>,
    scale: Cell<f32>,
    shown_at: Cell<Option<Instant>>,
}

impl Ctx {
    fn app(&self) -> Option<AppWindow> {
        self.app.borrow().as_ref().map(|a| a.clone_strong())
    }

    /// Create and wire a window (also used to recreate it after "tray").
    fn make_window(&self) -> Res<AppWindow> {
        let app = AppWindow::new().ctx("create window")?;
        app.set_songs(self.songs_model.clone());
        app.set_albums(ModelRc::from(self.grid.clone()));
        app.set_tile_size(self.tile as f32);
        app.set_status(self.status.clone().into());
        let frames = self.frames.clone();
        let notifier = app.window().set_rendering_notifier(move |state, api| {
            let mut f = frames.borrow_mut();
            match state {
                RenderingState::RenderingSetup => {
                    f.api = Some(match api {
                        GraphicsAPI::NativeOpenGL { .. } => "OpenGL",
                        _ => "other",
                    })
                }
                RenderingState::BeforeRendering => {
                    let now = Instant::now();
                    f.before.push(now);
                    f.last_before = Some(now);
                }
                RenderingState::AfterRendering => {
                    let now = Instant::now();
                    f.after.push(now);
                    if let Some(b) = f.last_before.take() {
                        f.render_ms.push((b, (now - b).as_secs_f64() * 1000.0));
                    }
                }
                _ => {}
            }
        });
        self.notifier_ok.set(notifier.is_ok());
        let frames = self.frames.clone();
        app.on_frame_probe(move |_, _| {
            frames.borrow_mut().probe.push(Instant::now());
            1.0
        });
        Ok(app)
    }

    fn show(&self, app: &AppWindow) -> Res<()> {
        self.shown_at.set(Some(Instant::now()));
        app.show().ctx("show window")?;
        self.sync_scale(app);
        Ok(())
    }

    fn sync_scale(&self, app: &AppWindow) {
        let scale = app.window().scale_factor();
        self.scale.set(scale);
        self.grid.set_scale(self.tile, scale);
    }

    fn release_caches(&self) {
        self.grid.suspend();
        if let Some(p) = &self.paged {
            p.clear();
        }
        if let Some(app) = self.app() {
            // A hidden window never renders, so its list rows (and the images
            // they hold) would live on until the next frame. Reading the
            // lists' geometry makes Slint re-sync the rows with the models now.
            let _ = (app.get_albums_content_height(), app.get_songs_content_height());
        }
        mem::trim_self_working_set();
    }
}

fn mem_sample(label: &str, mem_report: bool) -> Value {
    let s = mem::snapshot(label, &[]);
    if mem_report {
        s.print();
    }
    let p = s.procs.first();
    json!({
        "private_ws_mb": p.and_then(|p| p.private_ws).map(mib),
        "private_ws_source": p.map(|p| p.private_ws_source),
        "working_set_mb": p.map(|p| mib(p.working_set)),
        "commit_mb": p.and_then(|p| p.commit).map(mib),
        "peak_working_set_mb": p.and_then(|p| p.peak_working_set).map(mib),
    })
}

fn max_scroll(app: &AppWindow, albums: bool) -> f64 {
    let (content, visible) = if albums {
        (app.get_albums_content_height(), app.get_albums_visible_height())
    } else {
        (app.get_songs_content_height(), app.get_songs_visible_height())
    };
    (content - visible).max(0.0) as f64
}

fn triangle(distance: f64, max: f64) -> f64 {
    if max <= 0.0 {
        return 0.0;
    }
    let d = distance % (2.0 * max);
    if d <= max { d } else { 2.0 * max - d }
}

fn set_y(app: &AppWindow, albums: bool, y: f64) {
    if albums {
        app.set_albums_y(-(y as f32));
    } else {
        app.set_songs_y(-(y as f32));
    }
}

fn begin_phase(b: &mut Bench, c: &Ctx) {
    let def = &b.phases[b.idx];
    b.started = Instant::now();
    b.seconds = def.seconds;
    b.next_jump = 0.0;
    b.jumps.clear();
    b.trim_at = None;
    b.query_mark = c.paged.as_ref().map(|p| p.query_us.borrow().len()).unwrap_or(0);
    let app = c.app();
    if let Some(app) = &app {
        app.set_status(format!("Phase 0 UI spike: {}", def.name).into());
    }
    match (def.kind, app) {
        (Kind::Scroll { speed, albums, one_pass }, Some(app)) => {
            app.set_view(if albums { 1 } else { 0 });
            set_y(&app, albums, 0.0);
            if one_pass {
                let max = max_scroll(&app, albums);
                if max > 0.0 {
                    b.seconds = (max / speed).clamp(3.0, 30.0);
                }
            }
        }
        (Kind::Jumps { albums }, Some(app)) => app.set_view(if albums { 1 } else { 0 }),
        (Kind::Minimized, Some(app)) => app.window().set_minimized(true),
        (Kind::Hidden, Some(app)) => {
            let _ = app.window().hide();
            c.release_caches();
            b.trim_at = Some(1.0);
        }
        (Kind::Destroyed, app) => {
            if let Some(app) = app {
                let _ = app.window().hide();
            }
            // Drops the component: item tree, renderer state, native window.
            c.app.borrow_mut().take();
            c.release_caches();
            b.trim_at = Some(1.0);
        }
        (Kind::Recreated { speed }, _) => match c.make_window() {
            Ok(app) => {
                c.grid.resume();
                app.set_view(1);
                app.set_status(format!("Phase 0 UI spike: {}", def.name).into());
                if let Err(e) = c.show(&app) {
                    eprintln!("{e}");
                }
                *c.app.borrow_mut() = Some(app.clone_strong());
                let max = max_scroll(&app, true);
                if max > 0.0 {
                    b.seconds = (max / speed).clamp(3.0, 30.0);
                }
            }
            Err(e) => eprintln!("{e}"),
        },
        (Kind::Startup, Some(app)) => app.set_view(0),
        _ => {}
    }
}

fn tick(b: &mut Bench, c: &Ctx) {
    if b.done {
        return;
    }
    let kind = b.phases[b.idx].kind;
    let t = b.started.elapsed().as_secs_f64();
    if let Some(app) = c.app() {
        c.sync_scale(&app);
        match kind {
            Kind::Scroll { speed, albums, .. } => set_y(&app, albums, triangle(speed * t, max_scroll(&app, albums))),
            Kind::Recreated { speed } => set_y(&app, true, triangle(speed * t, max_scroll(&app, true))),
            Kind::Jumps { albums } if t >= b.next_jump => {
                let y = (b.rng.next() % 10_000) as f64 / 10_000.0 * max_scroll(&app, albums);
                set_y(&app, albums, y);
                b.jumps.push(Instant::now());
                b.next_jump += 0.2;
            }
            _ => {}
        }
    }
    if b.trim_at.is_some_and(|at| t >= at) {
        // Again after the window and its rows are really gone.
        mem::trim_self_working_set();
        b.trim_at = None;
    }
    if t < b.seconds {
        return;
    }
    finish_phase(b, c, t);
    b.idx += 1;
    if b.idx >= b.phases.len() {
        b.done = true;
        return;
    }
    begin_phase(b, c);
}

fn finish_phase(b: &mut Bench, c: &Ctx, t: f64) {
    let def = &b.phases[b.idx];
    let now = Instant::now();
    let frames = c.frames.borrow();
    let (source, starts) = frames.starts();
    let mut stats = frame_stats(starts, b.started, now, c.refresh_hz);
    let render: Vec<f64> = frames.render_ms.iter().filter(|(at, _)| *at >= b.started).map(|(_, ms)| *ms).collect();
    let jumps = latency_ms(&b.jumps, frames.ends());
    let first_frame = match def.kind {
        Kind::Startup | Kind::Recreated { .. } => {
            c.shown_at.get().and_then(|s| latency_ms(&[s], frames.ends()).first().copied()).map(round1)
        }
        _ => None,
    };
    drop(frames);
    let scrolling = matches!(def.kind, Kind::Scroll { .. } | Kind::Recreated { .. });
    if !scrolling {
        // Frame intervals only mean something while content moves every frame.
        stats["fps"] = Value::Null;
        stats["jank_pct"] = Value::Null;
    }
    let queries: Vec<f64> = c.paged.as_ref().map(|p| p.query_us.borrow()[b.query_mark..].to_vec()).unwrap_or_default();
    let memory = mem_sample(def.name, c.mem_report);
    let art = c.grid.art.borrow();
    let show = |v: &Value| if v.is_null() { "-".to_string() } else { v.to_string() };
    println!(
        "{:<48} fps {:>6}  p95 {:>7} ms  jank {:>5}%  jump->frame p95 {:>6} ms  private WS {:>6} MB  commit {:>6} MB",
        def.name,
        show(&stats["fps"]),
        show(if scrolling { &stats["interval_ms"]["p95"] } else { &Value::Null }),
        show(&stats["jank_pct"]),
        if jumps.is_empty() { "-".to_string() } else { round1(Summary::of(&jumps).p95).to_string() },
        show(&memory["private_ws_mb"]),
        show(&memory["commit_mb"]),
    );
    b.results.push(json!({
        "phase": def.name,
        "seconds": round1(t),
        "frame_source": source,
        "frames": stats,
        "render_ms": if render.is_empty() { Value::Null } else { Summary::of(&render).to_json() },
        "jump_to_frame_ms": if jumps.is_empty() { Value::Null } else { Summary::of(&jumps).to_json() },
        "first_frame_after_show_ms": first_frame,
        "page_queries": queries.len(),
        "page_query_us": if queries.is_empty() { Value::Null } else { Summary::of(&queries).to_json() },
        "art_cache_mb": mib(art.used as u64),
        "art_cache_entries": art.map.len(),
        "window_exists": c.app.borrow().is_some(),
        "memory": memory,
    }));
}

fn phases(scroll_seconds: f64) -> Vec<PhaseDef> {
    let scroll = |speed, albums, one_pass| Kind::Scroll { speed, albums, one_pass };
    vec![
        PhaseDef { name: "startup: song table at the top", kind: Kind::Startup, seconds: 3.0 },
        PhaseDef {
            name: "songs: steady scroll 2,000 px/s",
            kind: scroll(2_000.0, false, false),
            seconds: scroll_seconds,
        },
        PhaseDef { name: "songs: fling 20,000 px/s", kind: scroll(20_000.0, false, false), seconds: 8.0 },
        PhaseDef { name: "songs: 50 random jumps", kind: Kind::Jumps { albums: false }, seconds: 10.0 },
        PhaseDef { name: "albums: first pass 1,500 px/s", kind: scroll(1_500.0, true, true), seconds: 12.0 },
        PhaseDef { name: "albums: second pass 1,500 px/s", kind: scroll(1_500.0, true, true), seconds: 12.0 },
        PhaseDef { name: "albums: 30 random jumps", kind: Kind::Jumps { albums: true }, seconds: 6.0 },
        PhaseDef { name: "minimized (nothing released)", kind: Kind::Minimized, seconds: 4.0 },
        PhaseDef { name: "tray A: window hidden, caches dropped", kind: Kind::Hidden, seconds: 5.0 },
        PhaseDef { name: "tray B: window destroyed, caches dropped", kind: Kind::Destroyed, seconds: 5.0 },
        PhaseDef {
            name: "window recreated, albums scrolled once",
            kind: Kind::Recreated { speed: 1_500.0 },
            seconds: 12.0,
        },
    ]
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn main() {
    if let Err(e) = run() {
        eprintln!("ERROR: {e}");
        std::process::exit(1);
    }
}

fn run() -> Res<()> {
    let process_start = Instant::now();
    let args = Args::from_env();
    if args.flag("help") || args.cmd() == "help" {
        println!("{USAGE}");
        return Ok(());
    }
    let model_kind = args.string("model", "sqlite");
    let n_songs = args.get("songs", 20_000usize);
    let n_albums = args.get("albums", 500usize);
    let cols = args.get("cols", 6usize).max(1);
    let tile = args.get("tile", 160u32);
    let budget_mb = args.get("art-budget-mb", 32usize);
    let scroll_seconds = args.get("scroll-seconds", 20.0f64);
    let bench = !args.flag("no-bench");
    let mem_report = args.flag("mem-report");
    let backend = std::env::var("SLINT_BACKEND").unwrap_or_else(|_| "default".into());
    let out = args.string("out", &format!("ui-{}-{model_kind}-{ALLOCATOR}", backend.replace(['/', '\\', ' '], "_")));
    let label = args.string("label", &format!("{backend}, {model_kind} model, {ALLOCATOR} allocator"));
    let refresh_hz = sysinfo::refresh_hz().map(f64::from).unwrap_or(60.0);

    let mem_start = mem_sample("process start", mem_report);
    let t = Instant::now();
    let (songs, albums) = generate(n_songs, n_albums);
    let generate_ms = t.elapsed().as_millis() as u64;

    let mut data = json!({ "songs": n_songs, "albums": n_albums, "model": model_kind, "generate_ms": generate_ms });
    let mut paged: Option<Rc<PagedSongs>> = None;
    let songs_model: ModelRc<SongRow> = if model_kind == "vec" {
        let t = Instant::now();
        let rows: Vec<SongRow> = songs
            .iter()
            .map(|s| song_row(&s.title, &s.artist, &s.album, s.genre, s.year, s.duration_ms, s.plays))
            .collect();
        data["vec_build_ms"] = json!(t.elapsed().as_millis() as u64);
        drop(songs);
        ModelRc::new(VecModel::from(rows))
    } else {
        let path = db_path();
        let t = Instant::now();
        let conn = build_db(&path, &songs).ctx("build SQLite library")?;
        data["db_build_ms"] = json!(t.elapsed().as_millis() as u64);
        drop(songs);
        data["db_file_mb"] = json!(std::fs::metadata(&path).map(|m| mib(m.len())).unwrap_or(0.0));
        data["db_queries"] = db_bench(&conn, n_songs).ctx("SQLite benchmark")?;
        let model = Rc::new(PagedSongs {
            conn,
            total: n_songs,
            pages: RefCell::new(VecDeque::new()),
            max_pages: 8,
            notify: ModelNotify::default(),
            query_us: RefCell::new(Vec::new()),
        });
        paged = Some(model.clone());
        ModelRc::from(model)
    };
    let mem_data = mem_sample("library loaded, no window yet", mem_report);

    let mut placeholder = SharedPixelBuffer::<Rgba8Pixel>::new(1, 1);
    placeholder.make_mut_slice()[0] = Rgba8Pixel::new(40, 40, 48, 255);
    let grid = Rc::new(AlbumGrid {
        albums,
        cols,
        art: RefCell::new(ArtCache::new(budget_mb * 1024 * 1024)),
        pending: RefCell::new(HashSet::new()),
        suspended: Cell::new(false),
        px: Cell::new(tile),
        placeholder: Image::from_rgba8(placeholder),
        notify: ModelNotify::default(),
        request_tx: start_art_worker(),
        worker_us: RefCell::new(Vec::new()),
    });
    GRID.with(|g| *g.borrow_mut() = Some(grid.clone()));

    let ctx = Rc::new(Ctx {
        app: RefCell::new(None),
        songs_model,
        frames: Rc::new(RefCell::new(Frames::default())),
        grid: grid.clone(),
        paged: paged.clone(),
        tile,
        status: format!("Tempo Phase 0 UI spike: {n_songs} songs, {n_albums} albums ({label})"),
        refresh_hz,
        mem_report,
        notifier_ok: Cell::new(false),
        scale: Cell::new(1.0),
        shown_at: Cell::new(None),
    });
    let app = ctx.make_window()?;
    *ctx.app.borrow_mut() = Some(app.clone_strong());
    let state = Rc::new(RefCell::new(Bench {
        phases: phases(scroll_seconds),
        idx: 0,
        started: Instant::now(),
        seconds: 0.0,
        next_jump: 0.0,
        jumps: Vec::new(),
        trim_at: None,
        query_mark: 0,
        rng: Rng::new(7),
        results: Vec::new(),
        done: false,
    }));
    let timer = Timer::default();
    let mut startup = Value::Null;
    if bench {
        let (ctx2, state2) = (ctx.clone(), state.clone());
        let started = Cell::new(false);
        timer.start(TimerMode::Repeated, Duration::from_millis(1), move || {
            let mut b = state2.borrow_mut();
            if !started.replace(true) {
                begin_phase(&mut b, &ctx2);
                return;
            }
            tick(&mut b, &ctx2);
            if b.done {
                let _ = slint::quit_event_loop();
            }
        });
    } else {
        let ctx2 = ctx.clone();
        timer.start(TimerMode::Repeated, Duration::from_secs(5), move || {
            if let Some(app) = ctx2.app() {
                ctx2.sync_scale(&app);
            }
            let m = mem_sample("manual", ctx2.mem_report);
            println!(
                "private WS {} MB, WS {} MB, commit {} MB",
                m["private_ws_mb"], m["working_set_mb"], m["commit_mb"]
            );
        });
        app.window().on_close_requested(|| {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        });
    }
    ctx.show(&app)?;
    drop(app);
    if !bench {
        startup = mem_sample("window shown", mem_report);
    }
    slint::run_event_loop_until_quit().ctx("event loop")?;
    timer.stop();

    let result = {
        let b = state.borrow();
        let f = ctx.frames.borrow();
        let art = grid.art.borrow();
        let worker: Vec<f64> = grid.worker_us.borrow().clone();
        let tile_px = grid.px.get();
        json!({
            "scenario": "ui",
            "label": label,
            "environment": sysinfo::environment(),
            "allocator": ALLOCATOR,
            "slint_backend_env": backend,
            "graphics_api": f.api,
            "rendering_notifier": ctx.notifier_ok.get(),
            "scale_factor": ctx.scale.get(),
            "refresh_hz": refresh_hz,
            "process_start_to_first_frame_ms": f.after.first().or(f.probe.first()).map(|t| (*t - process_start).as_millis() as u64),
            "tile": { "logical_px": tile, "physical_px": tile_px, "bytes_decoded": tile_px * tile_px * 4 },
            "data": data,
            "memory_before_window": { "process_start": mem_start, "library_loaded": mem_data },
            "memory_manual_startup": startup,
            "art_cache": {
                "budget_mb": budget_mb, "peak_mb": mib(art.peak as u64), "decoded": art.decoded,
                "hits": art.hits, "misses": art.misses, "evictions": art.evictions,
                "generate_us_per_tile": if worker.is_empty() { Value::Null } else { Summary::of(&worker).to_json() },
            },
            "phases": b.results,
        })
    };
    if bench {
        write_results(&out, &result)?;
    }
    // Close the SQLite connection (every Rc of the model) before deleting the
    // file: Windows refuses to delete an open database.
    drop(timer);
    ctx.app.borrow_mut().take();
    drop(ctx);
    GRID.with(|g| g.borrow_mut().take());
    drop(grid);
    if let Some(p) = paged {
        drop(p);
        remove_db(&db_path());
    }
    Ok(())
}

fn cell(v: &Value) -> String {
    if v.is_null() { "-".to_string() } else { v.to_string() }
}

fn write_results(out: &str, v: &Value) -> Res<()> {
    results::write_json(out, v).ctx("write json")?;
    let os = v["environment"]["os"].as_str().unwrap_or("");
    let mut md = format!(
        "# UI spike (Slint): {}\n\n- Measured: {} on {}\n- Renderer: SLINT_BACKEND={} (graphics API: {}; rendering notifier: {}), scale factor {}, display {} Hz\n- Library: {} songs ({} model), {} albums; artwork tiles {} px ({} KB decoded each), LRU budget {} MB\n",
        v["label"].as_str().unwrap_or(""),
        v["environment"]["measured_at"].as_str().unwrap_or(""),
        os,
        v["slint_backend_env"].as_str().unwrap_or(""),
        cell(&v["graphics_api"]),
        v["rendering_notifier"],
        v["scale_factor"],
        v["refresh_hz"],
        v["data"]["songs"],
        v["data"]["model"].as_str().unwrap_or(""),
        v["data"]["albums"],
        v["tile"]["physical_px"],
        v["tile"]["bytes_decoded"].as_u64().unwrap_or(0) / 1024,
        v["art_cache"]["budget_mb"],
    );
    md += &format!(
        "- Memory before the window: {} MB at start, {} MB with the library loaded (private WS); process start to first frame {} ms\n",
        cell(&v["memory_before_window"]["process_start"]["private_ws_mb"]),
        cell(&v["memory_before_window"]["library_loaded"]["private_ws_mb"]),
        cell(&v["process_start_to_first_frame_ms"]),
    );
    if let Some(q) = v["data"].get("db_queries") {
        md += &format!(
            "- SQLite: build {} ms, file {} MB; 128-row page by position p50 {} µs (by OFFSET p50 {} µs); FTS5 prefix query p50 {} µs\n",
            v["data"]["db_build_ms"],
            v["data"]["db_file_mb"],
            q["page_by_position_us"]["p50"],
            q["page_by_offset_us"]["p50"],
            q["fts5_prefix_query_us"]["p50"],
        );
    }
    md += &format!(
        "- Artwork cache: peak {} MB, {} tiles decoded, {} evictions; generation p50 {} µs per tile (worker thread)\n\n",
        v["art_cache"]["peak_mb"],
        v["art_cache"]["decoded"],
        v["art_cache"]["evictions"],
        v["art_cache"]["generate_us_per_tile"]["p50"],
    );
    let rows: Vec<Vec<String>> = v["phases"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| {
                    let f = &p["frames"];
                    let scrolling = !f["fps"].is_null();
                    let iv = |k: &str| if scrolling { cell(&f["interval_ms"][k]) } else { "-".to_string() };
                    vec![
                        p["phase"].as_str().unwrap_or("").to_string(),
                        cell(&f["fps"]),
                        iv("p50"),
                        iv("p95"),
                        iv("p99"),
                        cell(&f["jank_pct"]),
                        cell(&p["jump_to_frame_ms"]["p95"]),
                        cell(&p["first_frame_after_show_ms"]),
                        cell(&p["page_queries"]),
                        cell(&p["art_cache_mb"]),
                        cell(&p["memory"]["private_ws_mb"]),
                        cell(&p["memory"]["commit_mb"]),
                        cell(&p["memory"]["working_set_mb"]),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    md += &md_table(
        &[
            "Phase",
            "FPS",
            "Frame p50 ms",
            "p95",
            "p99",
            "Jank %",
            "Jump→frame p95 ms",
            "First frame ms",
            "Page queries",
            "Art cache MB",
            "Private WS MB",
            "Commit MB",
            "WS MB",
        ],
        &rows,
    );
    md += "\nJank = frame interval above 1.5x the display's frame budget, only while content moves every frame. Frame times come from Slint's rendering notifier (GPU renderers) or a per-frame binding probe (software renderer, approximate: it fires when the frame starts). Private WS = Task Manager's \"Memory\" column; Commit = private bytes.\n";
    results::write_md(out, &md).ctx("write md")?;
    Ok(())
}
