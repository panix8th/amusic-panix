//! Platform-independent helpers for the companion spike (unit-tested on any
//! OS): time conversions, image sizes, manifest parsing, UIA heuristics.

#![cfg_attr(not(windows), allow(dead_code))]

/// `DateTime.UniversalTime` ticks (100 ns since 1601-01-01 UTC) at the Unix epoch.
pub const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
pub const TICKS_PER_MS: i64 = 10_000;

pub fn ticks_to_unix_ms(ticks: i64) -> i64 {
    (ticks - UNIX_EPOCH_TICKS) / TICKS_PER_MS
}

#[cfg(test)]
pub fn unix_ms_to_ticks(ms: i64) -> i64 {
    UNIX_EPOCH_TICKS + ms * TICKS_PER_MS
}

/// Where playback should be at `now` if it kept playing since the app's last
/// timeline update. SMTC timelines are not continuous: readers extrapolate.
pub fn extrapolate_ms(position_ms: i64, last_updated_ms: i64, now_ms: i64, playing: bool, rate: f64) -> i64 {
    if !playing {
        return position_ms;
    }
    position_ms + ((now_ms - last_updated_ms).max(0) as f64 * rate) as i64
}

/// Values of `attr="..."` on elements whose local tag name is `tag`
/// (namespace prefix ignored), e.g. ("Protocol", "Name") in AppxManifest.xml.
pub fn manifest_attr_values(xml: &str, tag: &str, attr: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find('<') {
        rest = &rest[pos + 1..];
        let end = rest.find('>').unwrap_or(rest.len());
        let element = &rest[..end];
        let name = element.split_whitespace().next().unwrap_or("");
        let local = name.rsplit(':').next().unwrap_or(name).trim_end_matches('/');
        if local == tag {
            if let Some(v) = attr_value(element, attr) {
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        }
        rest = &rest[end..];
    }
    out
}

fn attr_value(element: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let mut offset = 0;
    while let Some(p) = element[offset..].find(&needle) {
        let at = offset + p;
        let boundary = at == 0 || element[..at].ends_with(char::is_whitespace);
        let start = at + needle.len();
        if boundary {
            let len = element[start..].find('"')?;
            return Some(element[start..start + len].to_string());
        }
        offset = start;
    }
    None
}

/// Split UI text or a camelCase automation id into lowercase words.
pub fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase() || c.is_numeric();
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    // "kHz" / "192kHz" must stay one word despite the camelCase rule.
    let mut merged: Vec<String> = Vec::with_capacity(out.len());
    for w in out {
        match merged.last_mut() {
            Some(prev) if w == "hz" && prev.ends_with('k') => prev.push_str("hz"),
            _ => merged.push(w),
        }
    }
    merged
}

/// Transport roles a UIA element might play, from its name and automation
/// id (English and German UI). A heuristic for the dump, not a contract.
pub fn transport_role(name: &str, automation_id: &str) -> Option<&'static str> {
    // (role, whole words, substrings of the joined words). Shuffle and repeat
    // come first: German "Zufallswiedergabe" contains "wiedergabe".
    const TABLE: &[(&str, &[&str], &[&str])] = &[
        ("shuffle", &["shuffle", "zufällig", "zufallswiedergabe"], &["shuffle", "zufall"]),
        ("repeat", &["repeat", "wiederholen", "wiederholung"], &["repeat", "wiederhol"]),
        ("play-pause", &["play", "pause", "wiedergabe", "wiedergeben", "abspielen"], &["playpause"]),
        ("next", &["next", "weiter", "nächster", "nächste", "forward"], &["skipforward", "nexttrack"]),
        ("previous", &["previous", "zurück", "vorheriger", "vorherige", "back"], &["skipback", "previoustrack"]),
        ("volume", &["volume", "lautstärke"], &["volume", "lautstärke"]),
        (
            "seek",
            &["seek", "progress", "playhead", "scrubber", "position", "fortschritt"],
            &["seekbar", "progressbar", "scrubber", "playhead"],
        ),
        ("lyrics", &["lyrics", "liedtext", "songtext"], &["lyrics"]),
        ("queue", &["queue", "warteschlange"], &["upnext", "queue"]),
    ];
    let mut ws = words(name);
    ws.extend(words(automation_id));
    let joined: String = ws.concat();
    TABLE
        .iter()
        .find(|(_, exact, subs)| {
            exact.iter().any(|k| ws.iter().any(|w| w == k)) || subs.iter().any(|k| joined.contains(k))
        })
        .map(|(role, _, _)| *role)
}

/// Audio-quality keywords in UI text ("Lossless", "Hi-Res Lossless",
/// "Dolby Atmos", "24-bit/192 kHz", ...). Returns the keywords found.
pub fn quality_keywords(text: &str) -> Vec<&'static str> {
    const KEYS: &[&str] =
        &["lossless", "verlustfrei", "hi", "res", "dolby", "atmos", "spatial", "alac", "aac", "khz", "bit"];
    let ws = words(text);
    let mut found: Vec<&'static str> = Vec::new();
    for k in KEYS {
        let hit = match *k {
            // "hi" and "res" only count together ("Hi-Res")
            "hi" | "res" => ws.windows(2).any(|p| p[0] == "hi" && p[1] == "res"),
            "khz" => ws.iter().any(|w| w == "khz" || (w.ends_with("khz") && w.len() > 3)),
            _ => ws.iter().any(|w| w == k),
        };
        if hit && !found.contains(k) {
            found.push(k);
        }
    }
    if found.contains(&"hi") {
        found.retain(|k| *k != "hi" && *k != "res");
        found.push("hi-res");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_conversions() {
        assert_eq!(ticks_to_unix_ms(UNIX_EPOCH_TICKS), 0);
        assert_eq!(ticks_to_unix_ms(unix_ms_to_ticks(1_765_000_000_123)), 1_765_000_000_123);
    }

    #[test]
    fn extrapolation() {
        assert_eq!(extrapolate_ms(10_000, 1_000, 3_000, true, 1.0), 12_000);
        assert_eq!(extrapolate_ms(10_000, 1_000, 3_000, false, 1.0), 10_000);
        assert_eq!(extrapolate_ms(10_000, 5_000, 3_000, true, 1.0), 10_000);
    }

    #[test]
    fn manifest_parsing() {
        let xml = r#"<Package><Applications><Application Id="App" Executable="AppleMusic.exe">
            <Extensions><uap:Extension Category="windows.protocol"><uap:Protocol Name="music"/></uap:Extension>
            <uap:Extension Category="windows.protocol"><uap:Protocol Name="itms" ReturnResults="none"></uap:Protocol></uap:Extension>
            <uap3:Extension Category="windows.appUriHandler"><uap3:AppUriHandler><uap3:Host Name="music.apple.com" /></uap3:AppUriHandler></uap3:Extension>
            </Extensions></Application></Applications></Package>"#;
        assert_eq!(manifest_attr_values(xml, "Protocol", "Name"), vec!["music", "itms"]);
        assert_eq!(manifest_attr_values(xml, "Host", "Name"), vec!["music.apple.com"]);
        assert_eq!(manifest_attr_values(xml, "Application", "Id"), vec!["App"]);
        // "ReturnResults" must not match "Name" by suffix
        assert_eq!(manifest_attr_values(r#"<a xName="no" Name="yes">"#, "a", "Name"), vec!["yes"]);
    }

    #[test]
    fn word_splitting() {
        assert_eq!(words("PlayPauseButton"), vec!["play", "pause", "button"]);
        assert_eq!(words("Hi-Res Lossless"), vec!["hi", "res", "lossless"]);
        assert_eq!(words("24-bit/192 kHz"), vec!["24", "bit", "192", "khz"]);
        assert_eq!(words("48kHz"), vec!["48khz"]);
    }

    #[test]
    fn transport_heuristics() {
        assert_eq!(transport_role("Play", ""), Some("play-pause"));
        assert_eq!(transport_role("", "PlayPauseButton"), Some("play-pause"));
        assert_eq!(transport_role("Playlists", ""), None);
        assert_eq!(transport_role("Nächster Titel", ""), Some("next"));
        assert_eq!(transport_role("Zufallswiedergabe", ""), Some("shuffle"));
        assert_eq!(transport_role("Repeat", "RepeatButton"), Some("repeat"));
        assert_eq!(transport_role("Wiedergabelisten", ""), None);
    }

    #[test]
    fn quality_detection() {
        assert_eq!(quality_keywords("Hi-Res Lossless"), vec!["lossless", "hi-res"]);
        assert_eq!(quality_keywords("Dolby Atmos"), vec!["dolby", "atmos"]);
        assert_eq!(quality_keywords("24-bit/192 kHz ALAC"), vec!["alac", "khz", "bit"]);
        assert!(quality_keywords("Bitte warten").is_empty());
        assert!(quality_keywords("High Resolution").is_empty());
    }
}
