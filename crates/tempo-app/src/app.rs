//! The controller: connects the window to Companion Mode, the Built-in
//! engine, the Apple Music API, lyrics and artwork.
//!
//! Everything here runs on the UI thread. Other threads (engine, companion,
//! network) hand results back with [`post`].

use std::{
    cell::RefCell,
    future::Future,
    pin::Pin,
    rc::{Rc, Weak},
    time::Duration,
};

use serde_json::{Value, json};
use slint::{ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode, VecModel};
use tempo_api::{
    apple::{self, ApiError, AppleMusic, SearchResults},
    devtoken::{self, DevToken, Expiry},
    lrclib, reqwest, secrets,
};
use tempo_companion::{Companion, CompanionCmd, CompanionEvent, Controls, Repeat};
use tempo_core::{
    VERSION, fmt, log_error, log_info, log_warn,
    lyrics::Lyrics,
    paths,
    settings::{Mode, Settings},
};
use tempo_engine::{Engine, EngineConfig, EngineEvent};

use crate::{AppWindow, LyricLine, ResultRow, art, sys};

/// Logical sizes of the Now Playing artwork and the player bar thumbnail.
const COVER_LOGICAL: f32 = 320.0;
const THUMB_LOGICAL: f32 = 54.0;

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Run `f` on the UI thread with the app, from any thread.
fn post(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let app = APP.with(|a| a.borrow().clone());
        if let Some(app) = app {
            f(&app);
        }
    });
}

type Job = Pin<Box<dyn Future<Output = ()> + Send>>;

/// One network thread with a small async runtime (search, lyrics, artwork).
struct Net {
    tx: tokio::sync::mpsc::UnboundedSender<Job>,
}

impl Net {
    fn start() -> Net {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Job>();
        let _ = std::thread::Builder::new().name("tempo-net".into()).spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    log_error!("network runtime: {e}");
                    return;
                }
            };
            rt.block_on(async move {
                while let Some(job) = rx.recv().await {
                    tokio::spawn(job);
                }
            });
        });
        Net { tx }
    }

    fn spawn(&self, f: impl Future<Output = ()> + Send + 'static) {
        let _ = self.tx.send(Box::pin(f));
    }
}

#[derive(Clone)]
enum Item {
    Song(apple::Song),
    Album(apple::Album),
}

#[derive(Default)]
struct State {
    // tokens and account
    dev: Option<DevToken>,
    dev_error: Option<String>,
    dev_checked: Option<Result<(), String>>,
    user_token: Option<String>,
    api: Option<AppleMusic>,
    storefront: String,
    // Built-in engine
    engine_starting: bool,
    engine_page_ready: bool,
    engine_ready: bool,
    authorized: bool,
    bitrate: Option<i64>,
    is_preview: bool,
    pending_queue: Option<(String, String)>,
    signin_wanted: bool,
    // Companion
    connected: bool,
    app_id: Option<String>,
    // what plays (both modes)
    has_track: bool,
    track_key: String,
    title: String,
    artist: String,
    album: String,
    duration_ms: i64,
    position_ms: i64,
    position_at: i64,
    playing: bool,
    controls: Controls,
    shuffle: bool,
    repeat: Option<Repeat>,
    art_gen: u64,
    // lyrics
    lyrics: Option<Lyrics>,
    lyric_index: i32,
    lyrics_requested: String,
    // search
    results: Vec<Item>,
    search_gen: u64,
}

pub struct App {
    ui: slint::Weak<AppWindow>,
    net: Net,
    lyrics_http: Option<reqwest::Client>,
    settings: RefCell<Settings>,
    engine: RefCell<Option<Engine>>,
    companion: RefCell<Option<Companion>>,
    st: RefCell<State>,
    ticker: Timer,
    toast_timer: Timer,
    lyrics_timer: Timer,
    minimized: std::cell::Cell<bool>,
}

fn shut_down_in_background(engine: Engine) {
    let _ = std::thread::Builder::new().name("tempo-engine-stop".into()).spawn(move || engine.shutdown());
}

fn track_key(title: &str, artist: &str, album: &str) -> String {
    format!("{title}\u{1f}{artist}\u{1f}{album}")
}

impl App {
    pub fn new(ui: &AppWindow) -> Rc<App> {
        let settings = Settings::load(&paths::settings_file());
        let storefront = settings.storefront.clone().or_else(sys::region).unwrap_or_else(|| "us".to_string());
        let mode = settings.mode;
        let app = Rc::new(App {
            ui: ui.as_weak(),
            net: Net::start(),
            lyrics_http: lrclib::client().ok(),
            settings: RefCell::new(settings),
            engine: RefCell::new(None),
            companion: RefCell::new(None),
            st: RefCell::new(State { storefront, lyric_index: -1, ..Default::default() }),
            ticker: Timer::default(),
            toast_timer: Timer::default(),
            lyrics_timer: Timer::default(),
            minimized: std::cell::Cell::new(false),
        });
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));
        app.bind(ui);
        ui.set_version(VERSION.into());
        ui.set_log_path(paths::log_file().display().to_string().into());
        ui.set_volume(app.settings.borrow().volume as f32);
        app.load_tokens();
        app.enter_mode(mode);
        if std::env::var_os("TEMPO_DEMO").is_some() {
            app.demo();
        }
        app
    }

    fn bind(self: &Rc<Self>, ui: &AppWindow) {
        let a = self.clone();
        ui.on_play_pause(move || a.play_pause());
        let a = self.clone();
        ui.on_next(move || a.skip(true));
        let a = self.clone();
        ui.on_previous(move || a.skip(false));
        let a = self.clone();
        ui.on_seek(move |f| a.seek_fraction(f));
        let a = self.clone();
        ui.on_set_volume(move |v| a.set_volume(v));
        let a = self.clone();
        ui.on_toggle_shuffle(move || a.toggle_shuffle());
        let a = self.clone();
        ui.on_cycle_repeat(move || a.cycle_repeat());
        let a = self.clone();
        ui.on_choose_mode(move |builtin| a.set_mode(if builtin { Mode::Builtin } else { Mode::Companion }));
        let a = self.clone();
        ui.on_search(move |t| a.search(t.to_string()));
        let a = self.clone();
        ui.on_play_result(move |i| a.play_result(i.max(0) as usize));
        let a = self.clone();
        ui.on_browse_key(move || a.browse_key());
        let a = self.clone();
        ui.on_create_token(move || a.create_token());
        let a = self.clone();
        ui.on_sign_in(move || a.sign_in());
        let a = self.clone();
        ui.on_sign_out(move || a.sign_out());
        let a = self.clone();
        ui.on_empty_action_clicked(move || a.empty_action());
        ui.on_open_log_folder(|| {
            let _ = sys::open(&paths::data_dir().display().to_string());
        });
        let a = self.clone();
        ui.on_lyric_clicked(move |i| a.lyric_clicked(i.max(0) as usize));
        let a = Rc::downgrade(self);
        ui.on_format_time(move |f| {
            let dur = a.upgrade().and_then(|a| a.st.try_borrow().ok().map(|s| s.duration_ms)).unwrap_or(0);
            fmt::mmss((f.clamp(0.0, 1.0) as f64 * dur as f64) as i64).into()
        });
    }

    fn ui(&self) -> Option<AppWindow> {
        self.ui.upgrade()
    }

    fn mode(&self) -> Mode {
        self.settings.borrow().mode
    }

    pub fn shutdown(&self) {
        self.ticker.stop();
        if let Err(e) = self.settings.borrow().save(&paths::settings_file()) {
            log_warn!("settings not saved: {e}");
        }
        self.companion.borrow_mut().take();
        let engine = self.engine.borrow_mut().take();
        if let Some(engine) = engine {
            engine.shutdown();
        }
        APP.with(|a| a.borrow_mut().take());
    }

    fn toast(&self, msg: impl Into<String>) {
        let msg = msg.into();
        log_info!("message: {msg}");
        let Some(ui) = self.ui() else { return };
        let ms = (3000 + 45 * msg.chars().count() as u64).min(10_000);
        ui.set_toast(msg.into());
        let weak = self.ui.clone();
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_millis(ms), move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_toast(SharedString::new());
            }
        });
    }

    fn save_settings(&self) {
        if let Err(e) = self.settings.borrow().save(&paths::settings_file()) {
            log_warn!("settings not saved: {e}");
        }
    }

    // ------------------------------------------------------------------
    // modes
    // ------------------------------------------------------------------

    fn enter_mode(self: &Rc<Self>, mode: Mode) {
        match mode {
            Mode::Companion => {
                let engine = self.engine.borrow_mut().take();
                if let Some(engine) = engine {
                    // No WebView in Companion Mode.
                    shut_down_in_background(engine);
                }
                {
                    let mut st = self.st.borrow_mut();
                    st.engine_starting = false;
                    st.engine_page_ready = false;
                    st.engine_ready = false;
                    st.pending_queue = None;
                    st.signin_wanted = false;
                }
                if self.companion.borrow().is_none() {
                    let c = Companion::start(|e| post(move |app| app.on_companion(e)));
                    *self.companion.borrow_mut() = Some(c);
                }
            }
            Mode::Builtin => {
                self.companion.borrow_mut().take();
                self.st.borrow_mut().connected = false;
                // The engine starts on the first play or sign-in.
            }
        }
        self.clear_track();
        self.refresh_all();
    }

    fn set_mode(self: &Rc<Self>, mode: Mode) {
        if self.mode() == mode {
            return;
        }
        log_info!("mode: {}", mode.as_str());
        self.settings.borrow_mut().mode = mode;
        self.save_settings();
        self.enter_mode(mode);
        self.toast(match mode {
            Mode::Companion => "Tempo now follows the Apple Music app (Lossless, as set in the app).",
            Mode::Builtin => "Built-in mode: Tempo plays by itself, AAC 256 kbps.",
        });
    }

    // ------------------------------------------------------------------
    // tokens
    // ------------------------------------------------------------------

    fn load_tokens(self: &Rc<Self>) {
        let (dev, dev_error) = match devtoken::load() {
            Ok(d) => (Some(d), None),
            Err(e) if e.starts_with("No developer token") => (None, None),
            Err(e) => (None, Some(e)),
        };
        if let Some(d) = &dev {
            log_info!("developer token from {} (expires {:?})", d.source, d.expires_on());
        }
        let user = secrets::load_music_user_token();
        {
            let mut st = self.st.borrow_mut();
            st.dev = dev;
            st.dev_error = dev_error;
            st.dev_checked = None;
            st.user_token = user;
        }
        self.rebuild_api();
        self.validate_dev_token();
        self.fetch_storefront();
    }

    fn rebuild_api(&self) {
        let mut st = self.st.borrow_mut();
        st.api = st.dev.as_ref().and_then(|d| AppleMusic::new(d, st.user_token.clone()).ok());
    }

    fn validate_dev_token(&self) {
        let api = {
            let st = self.st.borrow();
            let expired = st.dev.as_ref().is_some_and(|d| d.expiry() == Expiry::Expired);
            match (&st.api, expired) {
                (Some(api), false) => api.clone(),
                _ => return,
            }
        };
        self.net.spawn(async move {
            let r = api.validate().await.map_err(|e| e.to_string());
            post(move |app| {
                if let Err(e) = &r {
                    log_warn!("developer token check: {e}");
                }
                app.st.borrow_mut().dev_checked = Some(r);
                app.refresh_settings();
            });
        });
    }

    fn fetch_storefront(&self) {
        if self.settings.borrow().storefront.is_some() {
            return;
        }
        let Some(api) = self.st.borrow().api.clone().filter(|a| a.has_user_token()) else { return };
        self.net.spawn(async move {
            match api.storefront().await {
                Ok(sf) => post(move |app| {
                    log_info!("storefront: {sf}");
                    app.st.borrow_mut().storefront = sf;
                }),
                Err(e) => log_warn!("storefront: {e}"),
            }
        });
    }

    fn store_user_token(&self, token: &str) {
        if self.st.borrow().user_token.as_deref() == Some(token) {
            return;
        }
        if let Err(e) = secrets::save_music_user_token(token) {
            log_warn!("Music User Token not stored: {e}");
        }
        self.st.borrow_mut().user_token = Some(token.to_string());
        self.rebuild_api();
        self.fetch_storefront();
    }

    fn browse_key(&self) {
        let Some(path) = sys::pick_key_file() else { return };
        let Some(ui) = self.ui() else { return };
        // Apple names the file AuthKey_<Key ID>.p8.
        if let Some(id) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("AuthKey_"))
            .filter(|id| id.len() == 10)
            && ui.get_key_id().is_empty()
        {
            ui.set_key_id(id.into());
        }
        ui.set_key_path(path.display().to_string().into());
    }

    fn create_token(self: &Rc<Self>) {
        let Some(ui) = self.ui() else { return };
        let path = ui.get_key_path().trim().to_string();
        if path.is_empty() {
            self.toast("Choose your MusicKit key file (.p8) first.");
            return;
        }
        let pem = match std::fs::read_to_string(&path) {
            Ok(p) => p,
            Err(e) => {
                self.toast(format!("Could not read the key file: {e}"));
                return;
            }
        };
        let made = devtoken::create(&pem, &ui.get_key_id(), &ui.get_team_id(), devtoken::DEFAULT_DAYS, None)
            .and_then(|jwt| devtoken::save(&jwt).map(|saved| (jwt, saved)));
        match made {
            Ok((jwt, saved)) => {
                log_info!("developer token created at {}", saved.display());
                let dev = DevToken::parse(&jwt, &saved.display().to_string()).ok();
                {
                    let mut st = self.st.borrow_mut();
                    st.dev = dev;
                    st.dev_error = None;
                    st.dev_checked = None;
                }
                self.rebuild_api();
                // A running engine still uses the old token.
                let engine = self.engine.borrow_mut().take();
                if let Some(engine) = engine {
                    shut_down_in_background(engine);
                    let mut st = self.st.borrow_mut();
                    st.engine_ready = false;
                    st.engine_page_ready = false;
                }
                self.toast("Developer token created. Checking it with Apple…");
                self.validate_dev_token();
                self.refresh_all();
            }
            Err(e) => self.toast(e),
        }
    }

    // ------------------------------------------------------------------
    // Built-in engine
    // ------------------------------------------------------------------

    fn ensure_engine(self: &Rc<Self>) {
        {
            let mut st = self.st.borrow_mut();
            if self.engine.borrow().is_some() || st.engine_starting || st.dev.is_none() {
                return;
            }
            st.engine_starting = true;
            st.engine_page_ready = false;
            st.engine_ready = false;
        }
        self.refresh_settings();
        let cfg = EngineConfig {
            data_dir: paths::data_dir(),
            browser_args: String::new(),
            title: "Sign in to Apple Music - Tempo".to_string(),
        };
        let _ = std::thread::Builder::new().name("tempo-engine-start".into()).spawn(move || {
            let result = Engine::start(cfg, |evt| post(move |app| app.on_engine(evt)));
            post(move |app| app.engine_started(result));
        });
    }

    fn engine_started(self: &Rc<Self>, result: Result<Engine, String>) {
        self.st.borrow_mut().engine_starting = false;
        match result {
            Ok(engine) => {
                if self.mode() != Mode::Builtin {
                    shut_down_in_background(engine);
                    return;
                }
                log_info!("engine started");
                *self.engine.borrow_mut() = Some(engine);
                if self.st.borrow().engine_page_ready {
                    self.send_init();
                }
            }
            Err(e) => {
                log_error!("engine: {e}");
                {
                    let mut st = self.st.borrow_mut();
                    st.pending_queue = None;
                    st.signin_wanted = false;
                }
                self.toast(e);
            }
        }
        self.refresh_all();
    }

    fn call(&self, cmd: &str, args: Value) -> bool {
        match self.engine.borrow().as_ref() {
            Some(e) => {
                e.call(cmd, args);
                true
            }
            None => false,
        }
    }

    fn send_init(&self) {
        let Some(jwt) = self.st.borrow().dev.as_ref().map(|d| d.jwt.clone()) else { return };
        let volume = self.settings.borrow().volume;
        self.call("init", json!({ "developerToken": jwt, "appBuild": VERSION, "volume": volume }));
    }

    fn on_engine(self: &Rc<Self>, evt: EngineEvent) {
        match evt {
            EngineEvent::Ready => {
                self.st.borrow_mut().engine_page_ready = true;
                if self.engine.borrow().is_some() {
                    self.send_init();
                }
            }
            EngineEvent::Reply { cmd, ok, data, error, .. } => self.on_engine_reply(&cmd, ok, &data, &error),
            EngineEvent::Page { name, data } => self.on_engine_page(&name, &data),
            EngineEvent::Crashed(msg) => {
                log_error!("engine crashed: {msg}");
                let engine = self.engine.borrow_mut().take();
                if let Some(engine) = engine {
                    shut_down_in_background(engine);
                }
                {
                    let mut st = self.st.borrow_mut();
                    st.engine_ready = false;
                    st.engine_page_ready = false;
                    st.playing = false;
                }
                self.toast(format!("The player stopped ({msg}). It starts again when you play something."));
                self.update_ticker();
                self.refresh_all();
            }
            EngineEvent::SignInClosed => self.st.borrow_mut().signin_wanted = false,
        }
    }

    fn on_engine_reply(self: &Rc<Self>, cmd: &str, ok: bool, data: &Value, error: &str) {
        match (cmd, ok) {
            ("init", true) => {
                let authorized = data["isAuthorized"] == true;
                {
                    let mut st = self.st.borrow_mut();
                    st.engine_ready = true;
                    st.authorized = authorized;
                    st.bitrate = data["bitrate"].as_i64();
                    if self.settings.borrow().storefront.is_none()
                        && let Some(sf) = data["storefrontId"].as_str().filter(|s| s.len() == 2)
                    {
                        st.storefront = sf.to_ascii_lowercase();
                    }
                }
                log_info!("MusicKit {} ready, signed in: {authorized}", data["version"]);
                if let Some(t) = data["musicUserToken"].as_str().filter(|t| !t.is_empty()) {
                    self.store_user_token(t);
                }
                let (wanted, queue) = {
                    let mut st = self.st.borrow_mut();
                    (std::mem::take(&mut st.signin_wanted), st.pending_queue.take())
                };
                if wanted {
                    if authorized {
                        self.toast("You are signed in to Apple Music.");
                    } else {
                        self.st.borrow_mut().signin_wanted = true;
                        self.show_signin();
                    }
                }
                if let Some((kind, id)) = queue {
                    self.call("setQueue", json!({ "kind": kind, "itemId": id, "startPlaying": true }));
                    if !authorized {
                        self.toast("Not signed in: Apple Music plays 30-second previews. Sign in under Settings.");
                    }
                }
                self.refresh_all();
            }
            ("init", false) => {
                log_error!("MusicKit init: {error}");
                self.toast(format!("Apple Music's player did not start: {error}"));
            }
            ("setQueue" | "play" | "toggle" | "next" | "prev", false) => {
                log_warn!("{cmd}: {error}");
                self.toast(format!("Could not play that: {error}"));
            }
            (_, false) => log_warn!("engine {cmd}: {error}"),
            _ => {}
        }
    }

    fn on_engine_page(self: &Rc<Self>, name: &str, data: &Value) {
        match name {
            "state" => {
                let state = data["name"].as_str().unwrap_or_default().to_ascii_lowercase();
                self.st.borrow_mut().playing = state == "playing";
                self.update_ticker();
                self.refresh_transport();
            }
            "nowPlaying" => self.engine_now_playing(data),
            "time" => {
                {
                    let mut st = self.st.borrow_mut();
                    st.position_ms = (data["t"].as_f64().unwrap_or(0.0) * 1000.0) as i64;
                    st.position_at = fmt::unix_ms();
                    let d = (data["d"].as_f64().unwrap_or(0.0) * 1000.0) as i64;
                    if d > 0 {
                        st.duration_ms = d;
                    }
                }
                self.refresh_progress();
                self.update_lyric_index();
            }
            "authorized" => {
                if let Some(t) = data["token"].as_str() {
                    self.store_user_token(t);
                }
                {
                    let mut st = self.st.borrow_mut();
                    st.authorized = true;
                    st.signin_wanted = false;
                }
                if let Some(e) = self.engine.borrow().as_ref() {
                    e.show_signin(false);
                }
                self.toast("Signed in to Apple Music.");
                self.refresh_all();
            }
            "authError" => {
                let msg = data["message"].as_str().unwrap_or("unknown error").to_string();
                log_warn!("sign-in failed: {msg}");
                self.toast(format!(
                    "Apple sign-in did not finish: {msg}. Apple has an open sign-in problem with Windows \
                     browsers; Apple Music app mode works without signing in."
                ));
            }
            "authStatus" => {
                self.st.borrow_mut().authorized = data["isAuthorized"] == true;
                self.refresh_settings();
            }
            "bitrate" => {
                self.st.borrow_mut().bitrate = data["bitrate"].as_i64();
                self.refresh_track();
            }
            "error" => {
                let msg = data["message"].as_str().unwrap_or_default().to_string();
                log_warn!("engine error ({}): {msg}", data["where"]);
                if data["where"] == "playback" {
                    self.toast(format!("Playback problem: {msg}"));
                }
            }
            "codec" | "keySystem" => log_info!("engine {name}: {data}"),
            _ => {}
        }
    }

    fn engine_now_playing(self: &Rc<Self>, data: &Value) {
        let text = |k: &str| data[k].as_str().unwrap_or_default().to_string();
        let (title, artist, album) = (text("title"), text("artist"), text("album"));
        if title.is_empty() {
            self.clear_track();
            self.refresh_all();
            return;
        }
        let key = track_key(&title, &artist, &album);
        let new_track = {
            let mut st = self.st.borrow_mut();
            st.is_preview = data["isPreview"] == true;
            let new_track = st.track_key != key;
            if new_track {
                st.track_key = key;
                st.title = title;
                st.artist = artist;
                st.album = album;
                st.has_track = true;
                st.position_ms = 0;
                st.position_at = fmt::unix_ms();
                st.duration_ms = data["durationMs"].as_i64().unwrap_or(0);
            }
            new_track
        };
        if new_track {
            self.reset_lyrics();
            self.maybe_fetch_lyrics(true);
            match data["artworkUrl"].as_str() {
                Some(template) => self.load_art_url(template.to_string()),
                None => self.clear_art(),
            }
        }
        self.refresh_all();
    }

    fn show_signin(&self) {
        if let Some(e) = self.engine.borrow().as_ref() {
            e.call("showSignin", json!({}));
            e.show_signin(true);
        }
    }

    fn sign_in(self: &Rc<Self>) {
        if self.st.borrow().dev.is_none() {
            self.toast("Create the developer token first (above).");
            return;
        }
        if self.mode() != Mode::Builtin {
            self.set_mode(Mode::Builtin);
        }
        self.st.borrow_mut().signin_wanted = true;
        if self.st.borrow().engine_ready {
            self.show_signin();
        } else {
            self.ensure_engine();
            self.toast("Opening the Apple sign-in…");
        }
    }

    fn sign_out(self: &Rc<Self>) {
        self.call("unauthorize", json!({}));
        secrets::delete_music_user_token();
        {
            let mut st = self.st.borrow_mut();
            st.user_token = None;
            st.authorized = false;
        }
        self.rebuild_api();
        self.toast("Signed out of Apple Music.");
        self.refresh_settings();
    }

    // ------------------------------------------------------------------
    // Companion Mode
    // ------------------------------------------------------------------

    fn on_companion(self: &Rc<Self>, e: CompanionEvent) {
        if self.mode() != Mode::Companion {
            return;
        }
        match e {
            CompanionEvent::Session { connected, app_id } => {
                log_info!("Apple Music app session: {connected}");
                {
                    let mut st = self.st.borrow_mut();
                    st.connected = connected;
                    if app_id.is_some() {
                        st.app_id = app_id;
                    }
                }
                if !connected {
                    self.clear_track();
                }
                self.refresh_all();
            }
            CompanionEvent::Track { track, artwork } => {
                let key = track_key(&track.title, &track.artist, &track.album);
                let new_track = {
                    let mut st = self.st.borrow_mut();
                    let new_track = st.track_key != key;
                    if new_track {
                        st.track_key = key;
                        st.has_track = !track.title.is_empty();
                        st.title = track.title;
                        st.artist = track.artist;
                        st.album = track.album;
                        st.duration_ms = 0;
                    }
                    new_track
                };
                if new_track {
                    self.reset_lyrics();
                    // Wait briefly for the duration (exact LRCLIB match), then look anyway.
                    let weak: Weak<App> = Rc::downgrade(self);
                    self.lyrics_timer.start(TimerMode::SingleShot, Duration::from_millis(1500), move || {
                        if let Some(app) = weak.upgrade() {
                            app.maybe_fetch_lyrics(true);
                        }
                    });
                }
                match artwork {
                    Some(bytes) => self.load_art_bytes(bytes),
                    None if new_track => self.clear_art(),
                    None => {}
                }
                self.refresh_all();
            }
            CompanionEvent::Playback { playing, shuffle, repeat, controls } => {
                {
                    let mut st = self.st.borrow_mut();
                    if st.playing != playing {
                        // Freeze or restart the extrapolation at the current point.
                        let now = fmt::unix_ms();
                        st.position_ms = tempo_companion::position_now(
                            st.position_ms,
                            st.position_at,
                            now,
                            st.playing,
                            st.duration_ms,
                        );
                        st.position_at = now;
                    }
                    st.playing = playing;
                    st.controls = controls;
                    st.shuffle = shuffle.unwrap_or(false);
                    st.repeat = repeat;
                }
                self.update_ticker();
                self.refresh_transport();
                self.refresh_progress();
            }
            CompanionEvent::Timeline { position_ms, duration_ms, updated_unix_ms } => {
                {
                    let mut st = self.st.borrow_mut();
                    st.position_ms = position_ms;
                    st.position_at = updated_unix_ms;
                    if duration_ms > 0 {
                        st.duration_ms = duration_ms;
                    }
                }
                self.maybe_fetch_lyrics(false);
                self.refresh_progress();
                self.refresh_transport();
                self.update_lyric_index();
            }
            CompanionEvent::Error(msg) => {
                log_warn!("companion: {msg}");
                self.toast(msg);
            }
        }
    }

    // ------------------------------------------------------------------
    // transport
    // ------------------------------------------------------------------

    fn play_pause(self: &Rc<Self>) {
        match self.mode() {
            Mode::Companion => {
                if let Some(c) = self.companion.borrow().as_ref() {
                    c.send(CompanionCmd::TogglePlayPause);
                }
            }
            Mode::Builtin => {
                if !self.call("toggle", json!({})) {
                    self.empty_action();
                }
            }
        }
    }

    fn skip(&self, forward: bool) {
        match self.mode() {
            Mode::Companion => {
                if let Some(c) = self.companion.borrow().as_ref() {
                    c.send(if forward { CompanionCmd::Next } else { CompanionCmd::Previous });
                }
            }
            Mode::Builtin => {
                self.call(if forward { "next" } else { "prev" }, json!({}));
            }
        }
    }

    fn seek_ms(&self, ms: i64) {
        {
            let mut st = self.st.borrow_mut();
            st.position_ms = ms;
            st.position_at = fmt::unix_ms();
        }
        match self.mode() {
            Mode::Companion => {
                if let Some(c) = self.companion.borrow().as_ref() {
                    c.send(CompanionCmd::Seek(ms));
                }
            }
            Mode::Builtin => {
                self.call("seek", json!({ "seconds": ms as f64 / 1000.0 }));
            }
        }
        self.refresh_progress();
        self.update_lyric_index();
    }

    fn seek_fraction(&self, f: f32) {
        let dur = self.st.borrow().duration_ms;
        if dur > 0 {
            self.seek_ms((f.clamp(0.0, 1.0) as f64 * dur as f64) as i64);
        }
    }

    fn set_volume(&self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        self.settings.borrow_mut().volume = v as f64;
        if let Some(ui) = self.ui() {
            ui.set_volume(v);
        }
        self.call("volume", json!({ "value": v }));
    }

    fn toggle_shuffle(&self) {
        let on = !self.st.borrow().shuffle;
        match self.mode() {
            Mode::Companion => {
                if let Some(c) = self.companion.borrow().as_ref() {
                    c.send(CompanionCmd::Shuffle(on));
                }
            }
            Mode::Builtin => {
                if self.call("shuffle", json!({ "on": on })) {
                    self.st.borrow_mut().shuffle = on;
                    self.refresh_transport();
                }
            }
        }
    }

    fn cycle_repeat(&self) {
        let next = match self.st.borrow().repeat {
            None | Some(Repeat::Off) => Repeat::All,
            Some(Repeat::All) => Repeat::One,
            Some(Repeat::One) => Repeat::Off,
        };
        match self.mode() {
            Mode::Companion => {
                if let Some(c) = self.companion.borrow().as_ref() {
                    c.send(CompanionCmd::Repeat(next));
                }
            }
            Mode::Builtin => {
                let name = match next {
                    Repeat::Off => "none",
                    Repeat::All => "all",
                    Repeat::One => "one",
                };
                if self.call("repeat", json!({ "mode": name })) {
                    self.st.borrow_mut().repeat = Some(next);
                    self.refresh_transport();
                }
            }
        }
    }

    fn position_now(&self) -> i64 {
        let st = self.st.borrow();
        tempo_companion::position_now(st.position_ms, st.position_at, fmt::unix_ms(), st.playing, st.duration_ms)
    }

    fn update_ticker(self: &Rc<Self>) {
        let playing = {
            let st = self.st.borrow();
            st.playing && st.has_track
        };
        if playing && !self.ticker.running() {
            let weak = Rc::downgrade(self);
            self.ticker.start(TimerMode::Repeated, Duration::from_millis(200), move || {
                if let Some(app) = weak.upgrade() {
                    app.tick();
                }
            });
        } else if !playing {
            self.ticker.stop();
        }
    }

    /// While playing: move the position and lyrics. Minimized: draw nothing
    /// and let the engine trim its memory.
    fn tick(&self) {
        let minimized = self.ui().is_some_and(|ui| ui.window().is_minimized());
        if minimized != self.minimized.get() {
            self.minimized.set(minimized);
            if let Some(e) = self.engine.borrow().as_ref() {
                e.memory_low(minimized);
            }
        }
        if !minimized {
            self.refresh_progress();
            self.update_lyric_index();
        }
    }

    fn empty_action(self: &Rc<Self>) {
        let Some(ui) = self.ui() else { return };
        match self.mode() {
            Mode::Companion => {
                let app_id = self.st.borrow().app_id.clone();
                if let Err(e) = tempo_companion::open_apple_music(app_id.as_deref()) {
                    self.toast(e);
                }
            }
            Mode::Builtin => {
                let has_token = self.st.borrow().dev.is_some();
                ui.set_page(if has_token { 1 } else { 2 });
            }
        }
    }

    // ------------------------------------------------------------------
    // search
    // ------------------------------------------------------------------

    fn search(self: &Rc<Self>, term: String) {
        let Some(ui) = self.ui() else { return };
        let term = term.trim().to_string();
        if term.is_empty() {
            self.st.borrow_mut().results.clear();
            ui.set_results(ModelRc::default());
            ui.set_search_status(SharedString::new());
            return;
        }
        let (api, sf, generation) = {
            let mut st = self.st.borrow_mut();
            let Some(api) = st.api.clone() else {
                drop(st);
                ui.set_search_status(
                    "Search needs your Apple Music developer token. Create it in Settings; it takes a minute.".into(),
                );
                return;
            };
            st.search_gen += 1;
            (api, st.storefront.clone(), st.search_gen)
        };
        ui.set_search_status("Searching…".into());
        self.net.spawn(async move {
            let r = api.search(&sf, &term, 25).await;
            post(move |app| app.search_done(generation, r));
        });
    }

    fn search_done(&self, generation: u64, r: Result<SearchResults, ApiError>) {
        let Some(ui) = self.ui() else { return };
        if generation != self.st.borrow().search_gen {
            return;
        }
        match r {
            Ok(res) => {
                let mut rows = Vec::new();
                let mut items = Vec::new();
                for s in res.songs {
                    rows.push(ResultRow {
                        kind: "song".into(),
                        title: s.name.clone().into(),
                        subtitle: format!("{} · {}", s.artist, s.album).into(),
                        detail: format!("{}{}", if s.explicit { "Explicit · " } else { "" }, fmt::mmss(s.duration_ms))
                            .into(),
                    });
                    items.push(Item::Song(s));
                }
                for a in res.albums {
                    let songs =
                        if a.track_count == 1 { "1 song".to_string() } else { format!("{} songs", a.track_count) };
                    rows.push(ResultRow {
                        kind: "album".into(),
                        title: a.name.clone().into(),
                        subtitle: format!("Album · {}", a.artist).into(),
                        detail: if a.year.is_empty() { songs } else { format!("{} · {songs}", a.year) }.into(),
                    });
                    items.push(Item::Album(a));
                }
                ui.set_search_status(if rows.is_empty() { "Nothing found.".into() } else { SharedString::new() });
                ui.set_results(ModelRc::new(VecModel::from(rows)));
                self.st.borrow_mut().results = items;
            }
            Err(e) => {
                if e == ApiError::DeveloperToken {
                    self.st.borrow_mut().dev_checked = Some(Err(e.to_string()));
                    self.refresh_settings();
                }
                ui.set_search_status(e.to_string().into());
            }
        }
    }

    fn play_result(self: &Rc<Self>, i: usize) {
        let Some(item) = self.st.borrow().results.get(i).cloned() else { return };
        let (kind, id) = match item {
            Item::Song(s) => ("song", s.id),
            Item::Album(a) => ("album", a.id),
        };
        if self.mode() != Mode::Builtin {
            self.set_mode(Mode::Builtin);
        }
        if self.st.borrow().engine_ready {
            self.call("setQueue", json!({ "kind": kind, "itemId": id, "startPlaying": true }));
        } else {
            self.st.borrow_mut().pending_queue = Some((kind.to_string(), id));
            self.ensure_engine();
        }
        if let Some(ui) = self.ui() {
            ui.set_page(0);
        }
    }

    // ------------------------------------------------------------------
    // lyrics
    // ------------------------------------------------------------------

    fn reset_lyrics(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.lyrics = None;
            st.lyric_index = -1;
            st.lyrics_requested.clear();
        }
        if let Some(ui) = self.ui() {
            ui.set_lyrics(ModelRc::default());
            ui.set_lyric_index(-1);
            ui.set_lyrics_y(0.0);
            ui.set_lyrics_status("Looking for lyrics…".into());
        }
    }

    fn maybe_fetch_lyrics(&self, force: bool) {
        let job = {
            let mut st = self.st.borrow_mut();
            if !st.has_track || st.lyrics_requested == st.track_key || (!force && st.duration_ms <= 0) {
                return;
            }
            st.lyrics_requested = st.track_key.clone();
            let duration = (st.duration_ms > 0).then(|| ((st.duration_ms + 500) / 1000) as u64);
            (st.track_key.clone(), st.title.clone(), st.artist.clone(), st.album.clone(), duration)
        };
        self.lyrics_timer.stop();
        let Some(http) = self.lyrics_http.clone() else { return };
        let (key, title, artist, album, duration) = job;
        self.net.spawn(async move {
            let r = lrclib::fetch(&http, &title, &artist, &album, duration).await;
            post(move |app| app.lyrics_done(key, r));
        });
    }

    fn lyrics_done(&self, key: String, r: Result<Option<lrclib::Found>, String>) {
        let Some(ui) = self.ui() else { return };
        if self.st.borrow().track_key != key {
            return;
        }
        let (lyrics, status) = match r {
            Ok(Some(found)) => {
                let lyr = match (&found.synced, &found.plain) {
                    (Some(s), _) => Lyrics::parse_lrc(s),
                    (None, Some(p)) => Lyrics::plain(p),
                    _ => Lyrics::default(),
                };
                if lyr.is_empty() {
                    let status = if found.instrumental { "Instrumental" } else { "No lyrics for this song." };
                    (None, status.to_string())
                } else {
                    (Some(lyr), String::new())
                }
            }
            Ok(None) => (None, "No lyrics for this song.".to_string()),
            Err(e) => {
                log_warn!("{e}");
                (None, "Lyrics are not available right now.".to_string())
            }
        };
        match &lyrics {
            Some(l) => {
                let lines: Vec<LyricLine> = l.lines.iter().map(|x| LyricLine { text: x.text.clone().into() }).collect();
                ui.set_lyrics_synced(l.synced);
                ui.set_lyrics(ModelRc::new(VecModel::from(lines)));
            }
            None => ui.set_lyrics(ModelRc::default()),
        }
        ui.set_lyrics_status(status.into());
        {
            let mut st = self.st.borrow_mut();
            st.lyrics = lyrics;
            st.lyric_index = -1;
        }
        self.update_lyric_index();
    }

    fn update_lyric_index(&self) {
        let pos = self.position_now();
        let Some(ui) = self.ui() else { return };
        let mut st = self.st.borrow_mut();
        let idx = st.lyrics.as_ref().and_then(|l| l.index_at(pos.max(0) as u64)).map(|i| i as i32).unwrap_or(-1);
        if idx != st.lyric_index {
            st.lyric_index = idx;
            ui.set_lyric_index(idx);
            ui.set_lyrics_y(-(idx.max(0) as f32) * ui.get_lyric_row_height());
        }
    }

    fn lyric_clicked(&self, i: usize) {
        let ms = self.st.borrow().lyrics.as_ref().filter(|l| l.synced).and_then(|l| l.lines.get(i)).map(|l| l.ms);
        if let Some(ms) = ms {
            self.seek_ms(ms as i64);
        }
    }

    // ------------------------------------------------------------------
    // artwork
    // ------------------------------------------------------------------

    fn art_sizes(&self) -> (u32, u32) {
        let scale = self.ui().map(|ui| ui.window().scale_factor()).unwrap_or(1.0).max(1.0);
        ((COVER_LOGICAL * scale).round() as u32, (THUMB_LOGICAL * scale).round() as u32)
    }

    fn next_art_gen(&self) -> u64 {
        let mut st = self.st.borrow_mut();
        st.art_gen += 1;
        st.art_gen
    }

    fn load_art_bytes(&self, bytes: Vec<u8>) {
        let generation = self.next_art_gen();
        let (cover, thumb) = self.art_sizes();
        self.net.spawn(async move {
            match tokio::task::spawn_blocking(move || art::process(&bytes, cover, thumb)).await {
                Ok(Ok(a)) => post(move |app| app.art_done(generation, a)),
                Ok(Err(e)) => log_warn!("{e}"),
                Err(e) => log_warn!("artwork task: {e}"),
            }
        });
    }

    fn load_art_url(&self, template: String) {
        let Some(api) = self.st.borrow().api.clone() else { return };
        let generation = self.next_art_gen();
        let (cover, thumb) = self.art_sizes();
        let url = apple::artwork_url(&template, cover);
        self.net.spawn(async move {
            let bytes = match api.image(&url).await {
                Ok(b) => b,
                Err(e) => {
                    log_warn!("artwork: {e}");
                    return;
                }
            };
            match tokio::task::spawn_blocking(move || art::process(&bytes, cover, thumb)).await {
                Ok(Ok(a)) => post(move |app| app.art_done(generation, a)),
                Ok(Err(e)) => log_warn!("{e}"),
                Err(e) => log_warn!("artwork task: {e}"),
            }
        });
    }

    fn art_done(&self, generation: u64, a: art::Art) {
        if generation != self.st.borrow().art_gen {
            return;
        }
        let Some(ui) = self.ui() else { return };
        ui.set_np_art(Image::from_rgba8(a.cover));
        ui.set_np_thumb(Image::from_rgba8(a.thumb));
        ui.set_np_backdrop(Image::from_rgba8(a.backdrop));
        ui.set_np_has_art(true);
        ui.set_np_has_backdrop(true);
    }

    fn clear_art(&self) {
        self.next_art_gen();
        if let Some(ui) = self.ui() {
            ui.set_np_has_art(false);
            ui.set_np_has_backdrop(false);
            ui.set_np_art(Image::default());
            ui.set_np_thumb(Image::default());
            ui.set_np_backdrop(Image::default());
        }
    }

    fn clear_track(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.has_track = false;
            st.track_key.clear();
            st.title.clear();
            st.artist.clear();
            st.album.clear();
            st.duration_ms = 0;
            st.position_ms = 0;
            st.playing = false;
            st.is_preview = false;
        }
        self.ticker.stop();
        self.reset_lyrics();
        if let Some(ui) = self.ui() {
            ui.set_lyrics_status(SharedString::new());
        }
        self.clear_art();
    }

    // ------------------------------------------------------------------
    // pushing state to the window
    // ------------------------------------------------------------------

    fn refresh_all(&self) {
        self.refresh_track();
        self.refresh_transport();
        self.refresh_progress();
        self.refresh_settings();
    }

    fn refresh_track(&self) {
        let Some(ui) = self.ui() else { return };
        let mode = self.mode();
        let st = self.st.borrow();
        ui.set_builtin_mode(mode == Mode::Builtin);
        ui.set_show_volume(mode == Mode::Builtin);
        match mode {
            Mode::Companion => {
                ui.set_mode_name("Apple Music app".into());
                ui.set_mode_hint(
                    if st.connected { "Lossless, as set in the app" } else { "Waiting for the Apple Music app" }.into(),
                );
            }
            Mode::Builtin => {
                ui.set_mode_name("Built-in".into());
                ui.set_mode_hint("AAC 256 kbps, Tempo plays by itself".into());
            }
        }
        ui.set_has_track(st.has_track);
        ui.set_np_title(st.title.clone().into());
        ui.set_np_artist(st.artist.clone().into());
        ui.set_np_album(st.album.clone().into());
        // Only what is known for certain (SPEC: never a guessed quality).
        let quality = match (mode, st.has_track) {
            (_, false) => String::new(),
            (Mode::Companion, true) => "Playing in Apple Music app".to_string(),
            (Mode::Builtin, true) if st.is_preview => "Preview".to_string(),
            (Mode::Builtin, true) => match st.bitrate {
                Some(256) => "AAC 256 kbps".to_string(),
                _ => "AAC".to_string(),
            },
        };
        ui.set_quality(quality.into());
        let (title, hint, action) = match mode {
            Mode::Companion if !st.connected => (
                "The Apple Music app isn't playing",
                "Start a song in the Apple Music app. Tempo shows it here with synced lyrics, and you can control it from \
                 Tempo. Lossless and Hi-Res Lossless play as set in the app.",
                "Open Apple Music",
            ),
            Mode::Companion => ("Nothing playing", "Play something in the Apple Music app.", ""),
            Mode::Builtin if st.dev.is_none() => (
                "Set up Built-in mode",
                "Built-in mode plays inside Tempo. It needs a developer token from your Apple Developer account; \
                 Settings walks you through it.",
                "Open Settings",
            ),
            Mode::Builtin => ("Nothing playing", "Search Apple Music and pick a song or an album.", "Search"),
        };
        ui.set_empty_title(title.into());
        ui.set_empty_hint(hint.into());
        ui.set_empty_action(action.into());
    }

    fn refresh_transport(&self) {
        let Some(ui) = self.ui() else { return };
        let mode = self.mode();
        let st = self.st.borrow();
        ui.set_playing(st.playing);
        let ready = match mode {
            Mode::Companion => st.connected,
            Mode::Builtin => st.engine_ready && st.has_track,
        };
        let c = st.controls;
        let companion = mode == Mode::Companion;
        ui.set_can_play(if companion { ready && c.play_pause } else { ready });
        ui.set_can_next(if companion { ready && c.next } else { ready });
        ui.set_can_prev(if companion { ready && c.previous } else { ready });
        ui.set_can_seek(ready && st.duration_ms > 0 && (!companion || c.seek));
        ui.set_can_shuffle(if companion { ready && c.shuffle } else { st.engine_ready });
        ui.set_can_repeat(if companion { ready && c.repeat } else { st.engine_ready });
        ui.set_shuffle_on(st.shuffle);
        ui.set_repeat_mode(match st.repeat {
            Some(Repeat::All) => 1,
            Some(Repeat::One) => 2,
            _ => 0,
        });
    }

    fn refresh_progress(&self) {
        let pos = self.position_now();
        let Some(ui) = self.ui() else { return };
        let dur = self.st.borrow().duration_ms;
        ui.set_progress(if dur > 0 { (pos as f64 / dur as f64) as f32 } else { 0.0 });
        ui.set_position_text(fmt::mmss(pos).into());
        ui.set_duration_text(fmt::mmss(dur).into());
    }

    fn refresh_settings(&self) {
        let Some(ui) = self.ui() else { return };
        let mode = self.mode();
        let st = self.st.borrow();
        let (status, ok) = match (&st.dev, &st.dev_error) {
            (_, Some(e)) => (e.clone(), false),
            (None, None) => (
                "No developer token yet. Search and Built-in mode need one; Apple Music app mode works without it."
                    .to_string(),
                false,
            ),
            (Some(d), None) => {
                let until = d.expires_on().unwrap_or_else(|| "an unknown date".into());
                match d.expiry() {
                    Expiry::Expired => (format!("Your developer token expired on {until}. Create a new one."), false),
                    Expiry::Soon { days_left } => (
                        format!("Your developer token expires in {days_left} days ({until}). Create a new one soon."),
                        false,
                    ),
                    Expiry::Valid { .. } | Expiry::Unknown => match &st.dev_checked {
                        None => (format!("Developer token valid until {until}. Checking it with Apple…"), true),
                        Some(Ok(())) => (format!("Developer token valid until {until}. Apple accepted it."), true),
                        Some(Err(e)) => (format!("Apple did not accept the developer token: {e}"), false),
                    },
                }
            }
        };
        ui.set_token_status(status.into());
        ui.set_token_ok(ok);
        let signed_in = st.authorized || (st.user_token.is_some() && !st.engine_ready);
        let account = if st.dev.is_none() {
            "Create the developer token first."
        } else if st.engine_starting {
            "Starting the player…"
        } else if mode == Mode::Companion {
            if signed_in {
                "Signed in. Apple Music app mode does not need it; Built-in mode does."
            } else {
                "Not needed in Apple Music app mode. Sign in to play full songs in Built-in mode."
            }
        } else if signed_in {
            "Signed in to Apple Music."
        } else {
            "Not signed in. Built-in mode plays 30-second previews until you sign in."
        };
        ui.set_account_status(account.into());
        ui.set_signed_in(signed_in);
        ui.set_can_sign_in(st.dev.is_some() && !st.engine_starting);
    }

    /// Sample content for screenshots and UI checks (`TEMPO_DEMO=1`).
    fn demo(self: &Rc<Self>) {
        let Some(ui) = self.ui() else { return };
        {
            let mut st = self.st.borrow_mut();
            st.connected = true;
            st.has_track = true;
            st.title = "Midnight Static".into();
            st.artist = "The Paper Lanterns".into();
            st.album = "Afterglow Avenue".into();
            st.track_key = "demo".into();
            st.duration_ms = 214_000;
            st.position_ms = 71_000;
            st.position_at = fmt::unix_ms();
            st.controls =
                Controls { play_pause: true, next: true, previous: true, seek: true, shuffle: true, repeat: true };
            st.repeat = Some(Repeat::All);
            st.lyrics = Some(Lyrics::parse_lrc(
                "[00:52.00]Streetlights hum a borrowed tune\n[00:58.00]We were counting cars till noon\n\
                 [01:04.00]Every window full of rain\n[01:10.00]Every echo says your name\n\
                 [01:16.00]Hold the static, hold it close\n[01:22.00]It's the frequency I know the most\n\
                 [01:28.00]\n[01:34.00]Turn it up and let it glow",
            ));
        }
        let lines: Vec<LyricLine> = self
            .st
            .borrow()
            .lyrics
            .as_ref()
            .map_or(Vec::new(), |l| l.lines.iter().map(|x| LyricLine { text: x.text.clone().into() }).collect());
        ui.set_lyrics_synced(true);
        ui.set_lyrics(ModelRc::new(VecModel::from(lines)));
        ui.set_lyrics_status(SharedString::new());
        let art = art::process(
            &{
                let img = image::RgbaImage::from_fn(300, 300, |x, y| {
                    image::Rgba([(60 + x / 3) as u8, (40 + y / 4) as u8, (150 + (x + y) / 8).min(255) as u8, 255])
                });
                let mut out = std::io::Cursor::new(Vec::new());
                let _ = img.write_to(&mut out, image::ImageFormat::Png);
                out.into_inner()
            },
            self.art_sizes().0,
            self.art_sizes().1,
        );
        if let Ok(a) = art {
            let g = self.next_art_gen();
            self.art_done(g, a);
        }
        ui.set_results(ModelRc::new(VecModel::from(vec![
            ResultRow {
                kind: "song".into(),
                title: "Midnight Static".into(),
                subtitle: "The Paper Lanterns · Afterglow Avenue".into(),
                detail: "3:34".into(),
            },
            ResultRow {
                kind: "album".into(),
                title: "Afterglow Avenue".into(),
                subtitle: "Album · The Paper Lanterns".into(),
                detail: "2024 · 11 songs".into(),
            },
        ])));
        self.refresh_all();
        self.st.borrow_mut().playing = true;
        self.update_ticker();
        self.refresh_transport();
        self.update_lyric_index();
        match std::env::var("TEMPO_DEMO").as_deref() {
            Ok("search") => ui.set_page(1),
            Ok("settings") => ui.set_page(2),
            _ => {}
        }
    }
}
