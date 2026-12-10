//! Global System Media Transport Controls: find the Apple Music session,
//! read it, control it, and watch its change events.

use std::{
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use spike_common::{Context, Res, win::playback_status_name};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as Manager, MediaPropertiesChangedEventArgs,
        PlaybackInfoChangedEventArgs, TimelinePropertiesChangedEventArgs,
    },
    Media::{MediaPlaybackAutoRepeatMode, MediaPlaybackType},
    Storage::Streams::DataReader,
    core::{Interface, Ref},
};

use windows_future::IAsyncOperation;

use crate::logic;

/// Package name of the official app (AUMID `AppleInc.AppleMusicWin_<publisher id>!App`).
pub const APPLE_MUSIC_PACKAGE: &str = "AppleInc.AppleMusicWin";

pub fn manager() -> Res<Manager> {
    Manager::RequestAsync()
        .and_then(|op| op.join())
        .ctx("GlobalSystemMediaTransportControlsSessionManager::RequestAsync")
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Keep app ids shareable: unpackaged apps may report a full exe path.
pub fn app_label(aumid: &str) -> String {
    aumid.rsplit(['\\', '/']).next().unwrap_or(aumid).to_string()
}

pub fn is_apple_music(aumid: &str) -> bool {
    aumid.to_ascii_lowercase().starts_with(&APPLE_MUSIC_PACKAGE.to_ascii_lowercase())
}

pub fn sessions(m: &Manager) -> Res<Vec<(String, Session)>> {
    let list = m.GetSessions().ctx("GetSessions")?;
    let mut out = Vec::new();
    for i in 0..list.Size().ctx("Size")? {
        let s = list.GetAt(i).ctx("GetAt")?;
        let id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
        out.push((id, s));
    }
    Ok(out)
}

pub fn find_apple_music(m: &Manager, aumid: Option<&str>) -> Res<Option<(String, Session)>> {
    Ok(sessions(m)?.into_iter().find(|(id, _)| match aumid {
        Some(want) => id.eq_ignore_ascii_case(want),
        None => is_apple_music(id),
    }))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Props {
    pub title: String,
    pub subtitle: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub track_number: i32,
    pub album_track_count: i32,
    pub genres: Vec<String>,
    pub playback_type: Option<&'static str>,
    pub has_thumbnail: bool,
}

impl Props {
    /// What the session exposes, without the values (shareable).
    pub fn presence(&self) -> Value {
        json!({
            "title": !self.title.is_empty(),
            "subtitle": !self.subtitle.is_empty(),
            "artist": !self.artist.is_empty(),
            "album": !self.album.is_empty(),
            "album_artist": !self.album_artist.is_empty(),
            "track_number": self.track_number > 0,
            "album_track_count": self.album_track_count > 0,
            "genres": self.genres.len(),
            "playback_type": self.playback_type,
            "thumbnail": self.has_thumbnail,
        })
    }

    /// Full values (personal: goes to results/private only).
    pub fn to_json(&self) -> Value {
        json!({
            "title": self.title, "subtitle": self.subtitle, "artist": self.artist, "album": self.album,
            "album_artist": self.album_artist, "track_number": self.track_number,
            "album_track_count": self.album_track_count, "genres": self.genres,
            "playback_type": self.playback_type,
        })
    }
}

fn playback_type_name(t: MediaPlaybackType) -> &'static str {
    match t {
        MediaPlaybackType::Music => "music",
        MediaPlaybackType::Video => "video",
        MediaPlaybackType::Image => "image",
        _ => "unknown",
    }
}

pub fn props(s: &Session) -> Res<Props> {
    let p = s.TryGetMediaPropertiesAsync().and_then(|op| op.join()).ctx("TryGetMediaPropertiesAsync")?;
    let text = |r: windows::core::Result<windows::core::HSTRING>| r.map(|h| h.to_string()).unwrap_or_default();
    let genres = p
        .Genres()
        .map(|g| (0..g.Size().unwrap_or(0)).filter_map(|i| g.GetAt(i).ok().map(|h| h.to_string())).collect())
        .unwrap_or_default();
    Ok(Props {
        title: text(p.Title()),
        subtitle: text(p.Subtitle()),
        artist: text(p.Artist()),
        album: text(p.AlbumTitle()),
        album_artist: text(p.AlbumArtist()),
        track_number: p.TrackNumber().unwrap_or(0),
        album_track_count: p.AlbumTrackCount().unwrap_or(0),
        genres,
        playback_type: p.PlaybackType().ok().and_then(|r| r.Value().ok()).map(playback_type_name),
        has_thumbnail: p.Thumbnail().is_ok(),
    })
}

/// Thumbnail bytes and content type, if the session has one.
pub fn thumbnail(s: &Session) -> Res<Option<(String, Vec<u8>)>> {
    let p = s.TryGetMediaPropertiesAsync().and_then(|op| op.join()).ctx("TryGetMediaPropertiesAsync")?;
    let Ok(reference) = p.Thumbnail() else {
        return Ok(None);
    };
    let stream = reference.OpenReadAsync().and_then(|op| op.join()).ctx("OpenReadAsync")?;
    let content_type = stream.ContentType().map(|h| h.to_string()).unwrap_or_default();
    let size = stream.Size().ctx("stream size")? as u32;
    let reader = DataReader::CreateDataReader(&stream).ctx("CreateDataReader")?;
    let load: IAsyncOperation<u32> = reader.LoadAsync(size).ctx("LoadAsync")?.cast().ctx("LoadAsync cast")?;
    let loaded = load.join().ctx("LoadAsync join")?;
    let mut buf = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut buf).ctx("ReadBytes")?;
    Ok(Some((content_type, buf)))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Timeline {
    pub position_ms: i64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub min_seek_ms: i64,
    pub max_seek_ms: i64,
    /// Unix ms of the app's last timeline update.
    pub last_updated_ms: i64,
}

impl Timeline {
    pub fn to_json(self) -> Value {
        json!({
            "position_ms": self.position_ms, "start_ms": self.start_ms, "end_ms": self.end_ms,
            "min_seek_ms": self.min_seek_ms, "max_seek_ms": self.max_seek_ms,
            "last_updated_age_ms": now_ms() - self.last_updated_ms,
        })
    }
}

pub fn timeline(s: &Session) -> Res<Timeline> {
    let t = s.GetTimelineProperties().ctx("GetTimelineProperties")?;
    let ms = |r: windows::core::Result<TimeSpan>| r.map(|ts| ts.Duration / logic::TICKS_PER_MS).unwrap_or(0);
    Ok(Timeline {
        position_ms: ms(t.Position()),
        start_ms: ms(t.StartTime()),
        end_ms: ms(t.EndTime()),
        min_seek_ms: ms(t.MinSeekTime()),
        max_seek_ms: ms(t.MaxSeekTime()),
        last_updated_ms: t.LastUpdatedTime().map(|d| logic::ticks_to_unix_ms(d.UniversalTime)).unwrap_or(0),
    })
}

#[derive(Debug, Clone)]
pub struct Info {
    pub status: &'static str,
    pub shuffle: Option<bool>,
    pub repeat: Option<&'static str>,
    pub rate: Option<f64>,
    pub controls: Value,
}

impl Info {
    pub fn playing(&self) -> bool {
        self.status == "playing"
    }
}

pub fn repeat_name(m: MediaPlaybackAutoRepeatMode) -> &'static str {
    match m {
        MediaPlaybackAutoRepeatMode::None => "none",
        MediaPlaybackAutoRepeatMode::Track => "track",
        MediaPlaybackAutoRepeatMode::List => "list",
        _ => "unknown",
    }
}

pub fn repeat_mode(name: &str) -> MediaPlaybackAutoRepeatMode {
    match name {
        "track" => MediaPlaybackAutoRepeatMode::Track,
        "list" => MediaPlaybackAutoRepeatMode::List,
        _ => MediaPlaybackAutoRepeatMode::None,
    }
}

pub fn info(s: &Session) -> Res<Info> {
    let i = s.GetPlaybackInfo().ctx("GetPlaybackInfo")?;
    let c = i.Controls().ctx("Controls")?;
    let f = |r: windows::core::Result<bool>| r.ok();
    let controls = json!({
        "play": f(c.IsPlayEnabled()),
        "pause": f(c.IsPauseEnabled()),
        "play_pause_toggle": f(c.IsPlayPauseToggleEnabled()),
        "stop": f(c.IsStopEnabled()),
        "next": f(c.IsNextEnabled()),
        "previous": f(c.IsPreviousEnabled()),
        "seek": f(c.IsPlaybackPositionEnabled()),
        "shuffle": f(c.IsShuffleEnabled()),
        "repeat": f(c.IsRepeatEnabled()),
        "rate": f(c.IsPlaybackRateEnabled()),
        "fast_forward": f(c.IsFastForwardEnabled()),
        "rewind": f(c.IsRewindEnabled()),
        "record": f(c.IsRecordEnabled()),
        "channel_up": f(c.IsChannelUpEnabled()),
        "channel_down": f(c.IsChannelDownEnabled()),
    });
    Ok(Info {
        status: i.PlaybackStatus().map(playback_status_name).unwrap_or("unknown"),
        shuffle: i.IsShuffleActive().ok().and_then(|r| r.Value().ok()),
        repeat: i.AutoRepeatMode().ok().and_then(|r| r.Value().ok()).map(repeat_name),
        rate: i.PlaybackRate().ok().and_then(|r| r.Value().ok()),
        controls,
    })
}

/// Await a `Try*Async` control request: did the app accept it?
pub fn request(op: windows::core::Result<IAsyncOperation<bool>>) -> Res<bool> {
    op.and_then(|o| o.join()).ctx("control request")
}

/// Estimated current position (extrapolated from the last update).
pub fn position_now(s: &Session) -> Res<i64> {
    let t = timeline(s)?;
    let playing = info(s)?.playing();
    Ok(logic::extrapolate_ms(t.position_ms, t.last_updated_ms, now_ms(), playing, 1.0))
}

/// Poll `cond` every 100 ms until it holds or `timeout` passes. Returns the
/// elapsed ms when it held.
pub fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> Option<u64> {
    let t = Instant::now();
    loop {
        if cond() {
            return Some(t.elapsed().as_millis() as u64);
        }
        if t.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Media,
    Playback,
    Timeline,
}

impl Change {
    pub fn name(self) -> &'static str {
        match self {
            Change::Media => "media_properties",
            Change::Playback => "playback_info",
            Change::Timeline => "timeline",
        }
    }
}

/// Subscribes to the session's change events; unsubscribes on drop.
pub struct Watcher {
    session: Session,
    tokens: [i64; 3],
    rx: mpsc::Receiver<(Change, Instant)>,
}

impl Watcher {
    pub fn new(session: &Session) -> Res<Watcher> {
        let (tx, rx) = mpsc::channel();
        let media = {
            let tx = tx.clone();
            session.MediaPropertiesChanged(&TypedEventHandler::new(
                move |_: Ref<Session>, _: Ref<MediaPropertiesChangedEventArgs>| {
                    let _ = tx.send((Change::Media, Instant::now()));
                    Ok(())
                },
            ))
        }
        .ctx("MediaPropertiesChanged")?;
        let playback = {
            let tx = tx.clone();
            session.PlaybackInfoChanged(&TypedEventHandler::new(
                move |_: Ref<Session>, _: Ref<PlaybackInfoChangedEventArgs>| {
                    let _ = tx.send((Change::Playback, Instant::now()));
                    Ok(())
                },
            ))
        }
        .ctx("PlaybackInfoChanged")?;
        let timeline = session
            .TimelinePropertiesChanged(&TypedEventHandler::new(
                move |_: Ref<Session>, _: Ref<TimelinePropertiesChangedEventArgs>| {
                    let _ = tx.send((Change::Timeline, Instant::now()));
                    Ok(())
                },
            ))
            .ctx("TimelinePropertiesChanged")?;
        Ok(Watcher { session: session.clone(), tokens: [media, playback, timeline], rx })
    }

    pub fn drain(&self) -> Vec<(Change, Instant)> {
        self.rx.try_iter().collect()
    }

    /// First event of `kind` within `timeout`, as ms after `since`.
    pub fn first(&self, kind: Change, since: Instant, timeout: Duration) -> Option<u64> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            match self.rx.recv_timeout(left) {
                Ok((k, at)) if k == kind => return Some(at.saturating_duration_since(since).as_millis() as u64),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens[0]);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens[1]);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens[2]);
    }
}
