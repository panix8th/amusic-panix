//! Windows-only helpers shared by the engine and companion spikes.

use windows::{
    Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    },
    Win32::{
        Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW},
        System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW},
    },
    core::PCWSTR,
};

/// Null-terminated UTF-16.
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn playback_status_name(s: Status) -> &'static str {
    match s {
        Status::Closed => "closed",
        Status::Opened => "opened",
        Status::Changing => "changing",
        Status::Stopped => "stopped",
        Status::Playing => "playing",
        Status::Paused => "paused",
        _ => "unknown",
    }
}

/// One entry of the Windows media flyout (Global SMTC session list).
#[derive(Debug, Clone)]
pub struct MediaSessionInfo {
    pub aumid: String,
    pub title: String,
    pub artist: String,
    pub status: String,
}

/// List every session Windows shows in the media flyout.
pub fn media_sessions() -> windows::core::Result<Vec<MediaSessionInfo>> {
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?;
    let sessions = manager.GetSessions()?;
    let mut out = Vec::new();
    for i in 0..sessions.Size()? {
        let session = sessions.GetAt(i)?;
        let aumid = session.SourceAppUserModelId()?.to_string();
        let (title, artist) = match session.TryGetMediaPropertiesAsync().and_then(|op| op.join()) {
            Ok(p) => (
                p.Title().map(|s| s.to_string()).unwrap_or_default(),
                p.Artist().map(|s| s.to_string()).unwrap_or_default(),
            ),
            Err(_) => (String::new(), String::new()),
        };
        let status = session
            .GetPlaybackInfo()
            .and_then(|i| i.PlaybackStatus())
            .map(playback_status_name)
            .unwrap_or("unknown")
            .to_string();
        out.push(MediaSessionInfo { aumid, title, artist, status });
    }
    Ok(out)
}

pub fn reg_dword(subkey: &str, value: &str) -> Option<u32> {
    let sub = to_wide(subkey);
    let val = to_wide(value);
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    rc.is_ok().then_some(data)
}

pub fn reg_string(subkey: &str, value: &str) -> Option<String> {
    let sub = to_wide(subkey);
    let val = to_wide(value);
    let mut buf = vec![0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if rc.is_err() {
        return None;
    }
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Refresh rate of the primary display in Hz.
pub fn primary_refresh_hz() -> Option<u32> {
    let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode) };
    (ok.as_bool() && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
}
