//! The watcher thread (Windows): finds the Apple Music app's media session,
//! follows its change events, and sends control requests to it.

use std::{
    sync::mpsc::{self, RecvTimeoutError},
    thread::JoinHandle,
    time::Duration,
};

use windows::{
    Foundation::TypedEventHandler,
    Media::{
        Control::{
            GlobalSystemMediaTransportControlsSession as Session,
            GlobalSystemMediaTransportControlsSessionManager as Manager,
            GlobalSystemMediaTransportControlsSessionMediaProperties as MediaProperties,
            GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status, MediaPropertiesChangedEventArgs,
            PlaybackInfoChangedEventArgs, SessionsChangedEventArgs, TimelinePropertiesChangedEventArgs,
        },
        MediaPlaybackAutoRepeatMode,
    },
    Storage::Streams::DataReader,
    Win32::{
        Foundation::ERROR_SUCCESS,
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
            Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW},
        },
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    core::{Interface, PCWSTR, PWSTR, Ref},
};
use windows_future::IAsyncOperation;

use crate::{CompanionCmd, CompanionEvent, Controls, Repeat, Track};

const APP_PREFIX: &str = "appleinc.applemusicwin";
/// Fallback app id (Apple's Store publisher id); the real one is looked up.
const DEFAULT_APP_ID: &str = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";
const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
const TICKS_PER_MS: i64 = 10_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Media,
    Playback,
    Timeline,
}

enum Msg {
    Cmd(CompanionCmd),
    Changed(Change),
    SessionsChanged,
    Quit,
}

/// Handle to the watcher thread. Dropping it stops the watcher.
pub struct Companion {
    tx: mpsc::Sender<Msg>,
    _thread: Option<JoinHandle<()>>,
}

impl Companion {
    pub fn start(on_event: impl Fn(CompanionEvent) + Send + 'static) -> Companion {
        let (tx, rx) = mpsc::channel();
        let tx2 = tx.clone();
        let thread = std::thread::Builder::new()
            .name("tempo-companion".into())
            .spawn(move || run(rx, tx2, Box::new(on_event)))
            .ok();
        Companion { tx, _thread: thread }
    }

    pub fn send(&self, cmd: CompanionCmd) {
        let _ = self.tx.send(Msg::Cmd(cmd));
    }

    pub fn stop(self) {}
}

impl Drop for Companion {
    fn drop(&mut self) {
        // Not joined: a hung media session must never freeze Tempo's window.
        let _ = self.tx.send(Msg::Quit);
    }
}

fn run(rx: mpsc::Receiver<Msg>, tx: mpsc::Sender<Msg>, sink: Box<dyn Fn(CompanionEvent) + Send>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    {
        let mut w = Watch { sink, tx, manager: None, current: None, connected: None, last_track: None };
        w.run(&rx);
    }
    unsafe { CoUninitialize() };
}

struct Current {
    session: Session,
    tokens: [i64; 3],
}

impl Drop for Current {
    fn drop(&mut self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.tokens[0]);
        let _ = self.session.RemovePlaybackInfoChanged(self.tokens[1]);
        let _ = self.session.RemoveTimelinePropertiesChanged(self.tokens[2]);
    }
}

struct Watch {
    sink: Box<dyn Fn(CompanionEvent) + Send>,
    tx: mpsc::Sender<Msg>,
    manager: Option<(Manager, i64)>,
    current: Option<Current>,
    connected: Option<bool>,
    last_track: Option<(Track, usize)>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.current = None;
        if let Some((m, token)) = self.manager.take() {
            let _ = m.RemoveSessionsChanged(token);
        }
    }
}

impl Watch {
    fn emit(&self, e: CompanionEvent) {
        (self.sink)(e);
    }

    fn run(&mut self, rx: &mpsc::Receiver<Msg>) {
        loop {
            if self.manager.is_none() {
                self.connect_manager();
            }
            let timeout = if self.current.is_some() { Duration::from_secs(5) } else { Duration::from_secs(3) };
            let first = match rx.recv_timeout(timeout) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    // Slow fallback: correct position drift, notice a new session.
                    if self.current.is_some() {
                        self.read_timeline();
                    } else {
                        self.find_session();
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // A track change fires several events; take them together.
            if matches!(first, Msg::Changed(Change::Media)) {
                std::thread::sleep(Duration::from_millis(250));
            }
            let mut batch = vec![first];
            batch.extend(rx.try_iter());
            let (mut media, mut playback, mut timeline) = (false, false, false);
            for m in batch {
                match m {
                    Msg::Quit => return,
                    Msg::Cmd(c) => {
                        self.command(c);
                        playback = true;
                        timeline = true;
                    }
                    Msg::SessionsChanged => self.find_session(),
                    Msg::Changed(Change::Media) => media = true,
                    Msg::Changed(Change::Playback) => playback = true,
                    Msg::Changed(Change::Timeline) => timeline = true,
                }
            }
            if media {
                self.read_media();
            }
            if playback {
                self.read_playback();
            }
            if timeline {
                self.read_timeline();
            }
        }
    }

    fn connect_manager(&mut self) {
        match Manager::RequestAsync().and_then(|op| op.join()) {
            Ok(m) => {
                let tx = self.tx.clone();
                let token = m
                    .SessionsChanged(&TypedEventHandler::new(
                        move |_: Ref<Manager>, _: Ref<SessionsChangedEventArgs>| {
                            let _ = tx.send(Msg::SessionsChanged);
                            Ok(())
                        },
                    ))
                    .unwrap_or(0);
                self.manager = Some((m, token));
                self.find_session();
            }
            Err(e) => self.emit(CompanionEvent::Error(format!("Windows media sessions are unavailable: {e}"))),
        }
    }

    fn set_connected(&mut self, connected: bool, app_id: Option<String>) {
        if self.connected != Some(connected) {
            self.connected = Some(connected);
            self.emit(CompanionEvent::Session { connected, app_id });
        }
    }

    fn find_session(&mut self) {
        let Some((manager, _)) = &self.manager else { return };
        let found = manager.GetSessions().ok().and_then(|list| {
            let n = list.Size().unwrap_or(0);
            (0..n).filter_map(|i| list.GetAt(i).ok()).find_map(|s| {
                let id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
                id.to_ascii_lowercase().starts_with(APP_PREFIX).then_some((id, s))
            })
        });
        match found {
            Some((app_id, session)) => {
                let tokens = match subscribe(&session, &self.tx) {
                    Ok(t) => t,
                    Err(e) => {
                        self.emit(CompanionEvent::Error(format!("Could not follow the Apple Music app: {e}")));
                        return;
                    }
                };
                self.current = Some(Current { session, tokens });
                self.set_connected(true, Some(app_id));
                self.read_media();
                self.read_playback();
                self.read_timeline();
            }
            None => {
                self.current = None;
                self.last_track = None;
                self.set_connected(false, None);
            }
        }
    }

    fn read_media(&mut self) {
        let Some(cur) = &self.current else { return };
        let Ok(props) = cur.session.TryGetMediaPropertiesAsync().and_then(|op| op.join()) else { return };
        let text = |r: windows::core::Result<windows::core::HSTRING>| r.map(|h| h.to_string()).unwrap_or_default();
        let mut track =
            Track { title: text(props.Title()), artist: text(props.Artist()), album: text(props.AlbumTitle()) };
        // Some players put "Artist — Album" in the artist field.
        if track.album.is_empty()
            && let Some((artist, album)) = track.artist.clone().split_once(" \u{2014} ")
        {
            track.artist = artist.trim().to_string();
            track.album = album.trim().to_string();
        }
        let artwork = thumbnail(&props);
        let key = (track.clone(), artwork.as_ref().map(|a| a.len()).unwrap_or(0));
        if self.last_track.as_ref() != Some(&key) {
            self.last_track = Some(key);
            self.emit(CompanionEvent::Track { track, artwork });
        }
    }

    fn read_playback(&self) {
        let Some(cur) = &self.current else { return };
        let Ok(info) = cur.session.GetPlaybackInfo() else { return };
        let playing = info.PlaybackStatus().map(|s| s == Status::Playing).unwrap_or(false);
        let on = |r: windows::core::Result<bool>| r.unwrap_or(false);
        let controls = info
            .Controls()
            .map(|c| Controls {
                play_pause: on(c.IsPlayPauseToggleEnabled()) || on(c.IsPlayEnabled()) || on(c.IsPauseEnabled()),
                next: on(c.IsNextEnabled()),
                previous: on(c.IsPreviousEnabled()),
                seek: on(c.IsPlaybackPositionEnabled()),
                shuffle: on(c.IsShuffleEnabled()),
                repeat: on(c.IsRepeatEnabled()),
            })
            .unwrap_or_default();
        let shuffle = info.IsShuffleActive().ok().and_then(|r| r.Value().ok());
        let repeat = info.AutoRepeatMode().ok().and_then(|r| r.Value().ok()).map(|m| match m {
            MediaPlaybackAutoRepeatMode::Track => Repeat::One,
            MediaPlaybackAutoRepeatMode::List => Repeat::All,
            _ => Repeat::Off,
        });
        self.emit(CompanionEvent::Playback { playing, shuffle, repeat, controls });
    }

    fn read_timeline(&self) {
        let Some(cur) = &self.current else { return };
        let Ok(t) = cur.session.GetTimelineProperties() else { return };
        let ms = |r: windows::core::Result<windows::Foundation::TimeSpan>| {
            r.map(|ts| ts.Duration / TICKS_PER_MS).unwrap_or(0)
        };
        let (start, end, position) = (ms(t.StartTime()), ms(t.EndTime()), ms(t.Position()));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let updated = t
            .LastUpdatedTime()
            .map(|d| (d.UniversalTime - UNIX_EPOCH_TICKS) / TICKS_PER_MS)
            .ok()
            .filter(|u| *u > 0 && *u <= now)
            .unwrap_or(now);
        self.emit(CompanionEvent::Timeline {
            position_ms: (position - start).max(0),
            duration_ms: (end - start).max(0),
            updated_unix_ms: updated,
        });
    }

    fn command(&self, c: CompanionCmd) {
        let Some(cur) = &self.current else {
            self.emit(CompanionEvent::Error("The Apple Music app is not playing anything.".into()));
            return;
        };
        let s = &cur.session;
        let op: windows::core::Result<IAsyncOperation<bool>> = match c {
            CompanionCmd::TogglePlayPause => s.TryTogglePlayPauseAsync(),
            CompanionCmd::Next => s.TrySkipNextAsync(),
            CompanionCmd::Previous => s.TrySkipPreviousAsync(),
            CompanionCmd::Seek(ms) => s.TryChangePlaybackPositionAsync(ms.max(0) * TICKS_PER_MS),
            CompanionCmd::Shuffle(on) => s.TryChangeShuffleActiveAsync(on),
            CompanionCmd::Repeat(r) => s.TryChangeAutoRepeatModeAsync(match r {
                Repeat::Off => MediaPlaybackAutoRepeatMode::None,
                Repeat::One => MediaPlaybackAutoRepeatMode::Track,
                Repeat::All => MediaPlaybackAutoRepeatMode::List,
            }),
        };
        match op.and_then(|o| o.join()) {
            Ok(true) => {}
            Ok(false) => self.emit(CompanionEvent::Error("The Apple Music app did not accept that request.".into())),
            Err(e) => self.emit(CompanionEvent::Error(format!("The Apple Music app did not answer: {e}"))),
        }
    }
}

fn subscribe(session: &Session, tx: &mpsc::Sender<Msg>) -> windows::core::Result<[i64; 3]> {
    let t1 = tx.clone();
    let media = session.MediaPropertiesChanged(&TypedEventHandler::new(
        move |_: Ref<Session>, _: Ref<MediaPropertiesChangedEventArgs>| {
            let _ = t1.send(Msg::Changed(Change::Media));
            Ok(())
        },
    ))?;
    let t2 = tx.clone();
    let playback = session.PlaybackInfoChanged(&TypedEventHandler::new(
        move |_: Ref<Session>, _: Ref<PlaybackInfoChangedEventArgs>| {
            let _ = t2.send(Msg::Changed(Change::Playback));
            Ok(())
        },
    ))?;
    let t3 = tx.clone();
    let timeline = session.TimelinePropertiesChanged(&TypedEventHandler::new(
        move |_: Ref<Session>, _: Ref<TimelinePropertiesChangedEventArgs>| {
            let _ = t3.send(Msg::Changed(Change::Timeline));
            Ok(())
        },
    ))?;
    Ok([media, playback, timeline])
}

/// The session's thumbnail bytes (at most 8 MB).
fn thumbnail(props: &MediaProperties) -> Option<Vec<u8>> {
    let reference = props.Thumbnail().ok()?;
    let stream = reference.OpenReadAsync().and_then(|op| op.join()).ok()?;
    let size = stream.Size().ok()?.min(8 * 1024 * 1024) as u32;
    if size == 0 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    let load: IAsyncOperation<u32> = reader.LoadAsync(size).ok()?.cast().ok()?;
    let loaded = load.join().ok()?;
    let mut buf = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The installed app's id, from the per-user package repository.
fn registry_app_id() -> Option<String> {
    let sub = wide(
        "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository\\Packages",
    );
    let mut key = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()), Some(0), KEY_READ, &mut key) != ERROR_SUCCESS {
            return None;
        }
        let mut found = None;
        let mut buf = vec![0u16; 512];
        for i in 0.. {
            let mut len = buf.len() as u32;
            let rc = RegEnumKeyExW(key, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None);
            if rc != ERROR_SUCCESS {
                break;
            }
            let name = String::from_utf16_lossy(&buf[..len as usize]);
            // Full name: Name_Version_Arch_ResourceId_PublisherId
            if name.to_ascii_lowercase().starts_with(APP_PREFIX)
                && let Some(publisher) = name.rsplit('_').next().filter(|p| !p.is_empty())
            {
                let family = name.split('_').next().unwrap_or("AppleInc.AppleMusicWin");
                found = Some(format!("{family}_{publisher}!App"));
                break;
            }
        }
        let _ = RegCloseKey(key);
        found
    }
}

fn shell_open(target: &str) -> Result<(), String> {
    let verb = wide("open");
    let file = wide(target);
    let r = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(file.as_ptr()), None, None, SW_SHOWNORMAL) };
    if r.0 as isize > 32 { Ok(()) } else { Err(format!("Windows could not open {target} (code {})", r.0 as isize)) }
}

/// Start the Apple Music app, or open its Microsoft Store page if it is not installed.
pub fn open_apple_music(known_app_id: Option<&str>) -> Result<(), String> {
    let app_id = known_app_id.map(str::to_string).or_else(registry_app_id);
    match app_id {
        Some(id) => shell_open(&format!("shell:AppsFolder\\{id}")),
        None => shell_open(&format!("shell:AppsFolder\\{DEFAULT_APP_ID}"))
            .or_else(|_| shell_open("ms-windows-store://search/?query=Apple%20Music")),
    }
}
