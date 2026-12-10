//! Our own System Media Transport Controls session, published from Rust for
//! the engine host window. Phase 0 compares it with the session WebView2
//! publishes by itself from `navigator.mediaSession`, to make sure Tempo ends
//! up with exactly one entry in the Windows media flyout.

use std::sync::mpsc;

use serde_json::json;
use spike_common::{Context, Res};
use windows::{
    Foundation::TypedEventHandler,
    Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls, SystemMediaTransportControlsButton,
        SystemMediaTransportControlsButtonPressedEventArgs,
    },
    Win32::{Foundation::HWND, System::WinRT::ISystemMediaTransportControlsInterop},
    core::{HSTRING, Ref, factory},
};

use crate::host::Evt;

/// Title prefix that marks our session in the flyout and in GSMTC listings.
pub const TITLE_PREFIX: &str = "Tempo spike: ";

#[derive(Debug, Clone)]
pub enum SmtcCommand {
    Publish { title: String, artist: String, playing: bool },
    Remove,
}

pub struct OwnSession {
    smtc: SystemMediaTransportControls,
    token: i64,
}

impl OwnSession {
    pub fn remove(self) {
        let _ = self.smtc.RemoveButtonPressed(self.token);
        if let Ok(updater) = self.smtc.DisplayUpdater() {
            let _ = updater.ClearAll();
            let _ = updater.Update();
        }
        let _ = self.smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = self.smtc.SetIsEnabled(false);
    }
}

/// Runs on the UI thread. Takes the current session (if any) and returns
/// the session to keep.
pub fn handle(
    hwnd: HWND,
    current: Option<OwnSession>,
    cmd: SmtcCommand,
    evt_tx: mpsc::Sender<Evt>,
) -> (Option<OwnSession>, Res<()>) {
    match cmd {
        SmtcCommand::Remove => {
            if let Some(session) = current {
                session.remove();
            }
            (None, Ok(()))
        }
        SmtcCommand::Publish { title, artist, playing } => {
            let session = match current {
                Some(s) => s,
                None => match create(hwnd, evt_tx) {
                    Ok(s) => s,
                    Err(e) => return (None, Err(e)),
                },
            };
            let result = update(&session, &title, &artist, playing);
            (Some(session), result)
        }
    }
}

fn create(hwnd: HWND, evt_tx: mpsc::Sender<Evt>) -> Res<OwnSession> {
    let interop =
        factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>().ctx("SMTC interop factory")?;
    let smtc: SystemMediaTransportControls = unsafe { interop.GetForWindow(hwnd) }.ctx("GetForWindow")?;
    smtc.SetIsEnabled(true).ctx("SetIsEnabled")?;
    smtc.SetIsPlayEnabled(true).ctx("SetIsPlayEnabled")?;
    smtc.SetIsPauseEnabled(true).ctx("SetIsPauseEnabled")?;
    smtc.SetIsNextEnabled(true).ctx("SetIsNextEnabled")?;
    smtc.SetIsPreviousEnabled(true).ctx("SetIsPreviousEnabled")?;
    let handler = TypedEventHandler::new(
        move |_sender: Ref<SystemMediaTransportControls>,
              args: Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
            if let Ok(args) = args.ok() {
                let button = args.Button().map(button_name).unwrap_or("unknown");
                let _ = evt_tx.send(Evt::Page(json!({
                    "type": "event",
                    "name": "smtcButton",
                    "data": { "button": button, "source": "tempo-smtc" },
                })));
            }
            Ok(())
        },
    );
    let token = smtc.ButtonPressed(&handler).ctx("ButtonPressed")?;
    Ok(OwnSession { smtc, token })
}

fn update(session: &OwnSession, title: &str, artist: &str, playing: bool) -> Res<()> {
    let smtc = &session.smtc;
    let updater = smtc.DisplayUpdater().ctx("DisplayUpdater")?;
    updater.SetType(MediaPlaybackType::Music).ctx("SetType")?;
    let music = updater.MusicProperties().ctx("MusicProperties")?;
    music.SetTitle(&HSTRING::from(format!("{TITLE_PREFIX}{title}"))).ctx("SetTitle")?;
    music.SetArtist(&HSTRING::from(artist)).ctx("SetArtist")?;
    updater.Update().ctx("Update")?;
    let status = if playing { MediaPlaybackStatus::Playing } else { MediaPlaybackStatus::Paused };
    smtc.SetPlaybackStatus(status).ctx("SetPlaybackStatus")
}

fn button_name(b: SystemMediaTransportControlsButton) -> &'static str {
    match b {
        SystemMediaTransportControlsButton::Play => "play",
        SystemMediaTransportControlsButton::Pause => "pause",
        SystemMediaTransportControlsButton::Stop => "stop",
        SystemMediaTransportControlsButton::Next => "next",
        SystemMediaTransportControlsButton::Previous => "previous",
        SystemMediaTransportControlsButton::FastForward => "fast-forward",
        SystemMediaTransportControlsButton::Rewind => "rewind",
        SystemMediaTransportControlsButton::ChannelUp => "channel-up",
        SystemMediaTransportControlsButton::ChannelDown => "channel-down",
        SystemMediaTransportControlsButton::Record => "record",
        _ => "unknown",
    }
}
