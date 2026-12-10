//! Companion Mode scenarios. Results go to `results/companion-*.{json,md}`.
//! What the user is listening to (titles, artists) and the full UI dump go
//! to `results/private/` only.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use spike_common::{
    Context, Res,
    args::Args,
    mem, prompt,
    results::{self, md_table, mib},
    stats::Summary,
    sysinfo,
};
use windows::{
    Management::Deployment::PackageManager,
    Media::Control::GlobalSystemMediaTransportControlsSession as Session,
    Win32::{
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, SW_SHOWNORMAL},
        },
    },
    core::{HSTRING, PCWSTR},
};

use crate::{
    gsmtc::{self, Change},
    logic, uia,
};

const USAGE: &str = r#"spike-companion <scenario> [options]          (Windows only)

Start the official Apple Music app and play an album or playlist first.

Scenarios
  sessions   list the media sessions Windows knows (is Apple Music one?)
  probe      read the Apple Music session: metadata, artwork thumbnail, timeline,
             control flags; watch updates for --seconds 60; memory of reader and app
  controls   try play/pause/toggle/seek/next/previous/shuffle/repeat through SMTC
             and verify each (changes playback briefly, then restores)   --yes
  uia        UI Automation dump of the Apple Music window (fallback reader)
             --max-depth 30 --max-nodes 5000 --invoke (test pressing Play/Pause)
  links      which URL schemes the app registers, and whether links open a
             specific album/song (interactive)   --album ID --song ID --storefront CC
  all        sessions, probe, controls, uia, links
Options: --aumid ID (session to use; default: the Apple Music app)  --mem-report
Set TEMPO_SPIKE_NONINTERACTIVE=1 to skip questions (answers are recorded as "not tested")."#;

/// `--mem-report`: print the per-process memory table at every sample.
static MEM_REPORT: AtomicBool = AtomicBool::new(false);

pub fn main() -> i32 {
    // MTA: UI Automation clients and blocking WinRT waits are fine here.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let args = Args::from_env();
    MEM_REPORT.store(args.flag("mem-report"), Ordering::Relaxed);
    let result = match args.cmd() {
        "sessions" => sessions(&args),
        "probe" => probe(&args),
        "controls" => controls(&args),
        "uia" => uia_scenario(&args),
        "links" => links(&args),
        "all" => all(&args),
        "" | "help" => {
            println!("{USAGE}");
            return 0;
        }
        other => Err(format!("unknown scenario '{other}'. Run without arguments for help.")),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("\nERROR: {e}");
            1
        }
    }
}

fn write_result(name: &str, value: &Value, markdown: &str) -> Res<()> {
    results::write_json(name, value).ctx("write result json")?;
    results::write_md(name, markdown).ctx("write result markdown")?;
    Ok(())
}

fn txt(v: &Value) -> String {
    match v {
        Value::Null => "n/a".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn yes(v: &Value) -> &'static str {
    match v.as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not tested",
    }
}

fn apple_music_session(args: &Args) -> Res<(String, Session)> {
    let m = gsmtc::manager()?;
    gsmtc::find_apple_music(&m, args.value("aumid"))?.ok_or_else(|| {
        "no Apple Music media session: start the Apple Music app and play something (run `sessions` to see what Windows lists)"
            .to_string()
    })
}

/// AppleMusic.exe with its child processes, plus Apple helper processes (AMP*).
fn apple_music_processes() -> Vec<(u32, String)> {
    let mut out: Vec<(u32, String)> = Vec::new();
    for p in mem::process_list() {
        let exe = p.exe.to_ascii_lowercase();
        if exe == "applemusic.exe" {
            out.push((p.pid, "apple-music".to_string()));
            for d in mem::descendants(p.pid) {
                if !out.iter().any(|(pid, _)| *pid == d.pid) {
                    out.push((d.pid, format!("apple-music child:{}", d.exe)));
                }
            }
        } else if exe.starts_with("amp") && exe.ends_with(".exe") && !out.iter().any(|(pid, _)| *pid == p.pid) {
            out.push((p.pid, format!("apple helper:{}", p.exe)));
        }
    }
    out
}

fn apple_music_running() -> bool {
    apple_music_processes().iter().any(|(_, role)| role == "apple-music")
}

fn memory(label: &str) -> Value {
    let pids = apple_music_processes();
    let mut snap = mem::snapshot(label, &pids);
    for p in snap.procs.iter_mut() {
        if p.role != "host" && !p.role.starts_with("apple") {
            p.role = format!("apple-music child:{}", p.role);
        }
    }
    if MEM_REPORT.load(Ordering::Relaxed) {
        snap.print();
    }
    let app: Option<u64> = snap.procs.iter().filter(|p| p.role != "host").map(|p| p.private_ws).sum();
    json!({
        "label": label,
        "reader_private_ws_mb": snap.private_ws_of("host").map(mib),
        "apple_music_private_ws_mb": app.map(mib),
        "apple_music_processes": snap.procs.iter().filter(|p| p.role != "host").count(),
        "snapshot": snap.to_json(),
    })
}

// ---------------------------------------------------------------------------
// sessions
// ---------------------------------------------------------------------------

fn sessions(_args: &Args) -> Res<()> {
    let m = gsmtc::manager()?;
    let current = m.GetCurrentSession().ok().and_then(|s| s.SourceAppUserModelId().ok()).map(|h| h.to_string());
    let list = gsmtc::sessions(&m)?;
    println!("Media sessions Windows shows in the media flyout:");
    let mut rows = Vec::new();
    for (id, s) in &list {
        let p = gsmtc::props(s).unwrap_or_default();
        let status = gsmtc::info(s).map(|i| i.status).unwrap_or("unknown");
        let apple = gsmtc::is_apple_music(id);
        println!("  {} {id}: \"{}\" by {} [{status}]", if apple { "*" } else { " " }, p.title, p.artist);
        rows.push(json!({
            "app": gsmtc::app_label(id),
            "apple_music": apple,
            "current": current.as_deref() == Some(id.as_str()),
            "status": status,
        }));
    }
    let found = rows.iter().any(|r| r["apple_music"] == true);
    let result = json!({
        "scenario": "companion-sessions",
        "environment": sysinfo::environment(),
        "apple_music_running": apple_music_running(),
        "apple_music_session": found,
        "sessions": rows,
    });
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|r| vec![txt(&r["app"]), yes(&r["apple_music"]).into(), yes(&r["current"]).into(), txt(&r["status"])])
        .collect();
    let md = format!(
        "# Media sessions\n\n- Measured: {} on {}\n- Apple Music running: {}; has a media session: {}\n\n{}",
        txt(&result["environment"]["measured_at"]),
        txt(&result["environment"]["os"]),
        yes(&result["apple_music_running"]),
        yes(&result["apple_music_session"]),
        md_table(&["App", "Apple Music", "Current session", "Status"], &table),
    );
    write_result("companion-sessions", &result, &md)?;
    if !found {
        println!("\nNo Apple Music session. Start the Apple Music app and play something.");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// probe
// ---------------------------------------------------------------------------

fn probe(args: &Args) -> Res<()> {
    let seconds = args.get("seconds", 60u64).max(5);
    let (aumid, s) = apple_music_session(args)?;
    let t0 = Instant::now();
    let p = gsmtc::props(&s)?;
    let props_ms = t0.elapsed().as_millis() as u64;
    let tl = gsmtc::timeline(&s)?;
    let inf = gsmtc::info(&s)?;
    println!("Apple Music session {aumid}: \"{}\" by {} [{}]", p.title, p.artist, inf.status);
    let _ = results::write_private(
        "companion-now-playing.json",
        serde_json::to_string_pretty(&p.to_json()).unwrap_or_default().as_bytes(),
    );

    let thumb = match gsmtc::thumbnail(&s) {
        Ok(Some((content_type, bytes))) => {
            let ext = if content_type.contains("png") { "png" } else { "jpg" };
            let saved = results::write_private(&format!("companion-thumbnail.{ext}"), &bytes).is_ok();
            let dims = spike_common::img::image_dims(&bytes);
            println!("Thumbnail: {content_type}, {} bytes, {dims:?}", bytes.len());
            json!({ "content_type": content_type, "bytes": bytes.len(), "width": dims.map(|d| d.0), "height": dims.map(|d| d.1), "saved_to_private": saved })
        }
        Ok(None) => json!({ "present": false }),
        Err(e) => json!({ "error": e }),
    };

    println!(
        "\nWatching the session for {seconds} s. Keep music playing. Optional: skip one track and seek once in Apple Music, to see how changes arrive."
    );
    let watcher = gsmtc::Watcher::new(&s)?;
    let start = Instant::now();
    let mut event_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut prev: Option<(gsmtc::Timeline, bool, String)> = None;
    let mut title = p.title.clone();
    let (mut intervals, mut errors, mut staleness) = (Vec::new(), Vec::new(), Vec::new());
    let (mut updates, mut title_changes, mut seeks_or_jumps) = (0usize, 0usize, 0usize);
    while start.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(250));
        let changes = watcher.drain();
        for (kind, _) in &changes {
            *event_counts.entry(kind.name()).or_default() += 1;
        }
        if changes.iter().any(|(k, _)| *k == Change::Media) {
            if let Ok(np) = gsmtc::props(&s) {
                if np.title != title {
                    title_changes += 1;
                    title = np.title;
                }
            }
        }
        let Ok(tl) = gsmtc::timeline(&s) else { continue };
        let playing = gsmtc::info(&s).map(|i| i.playing()).unwrap_or(false);
        if playing {
            staleness.push((gsmtc::now_ms() - tl.last_updated_ms) as f64);
        }
        match &prev {
            Some((ptl, pplaying, ptitle)) if tl.last_updated_ms != ptl.last_updated_ms => {
                updates += 1;
                intervals.push((tl.last_updated_ms - ptl.last_updated_ms) as f64);
                if *pplaying && playing && *ptitle == title {
                    let predicted =
                        logic::extrapolate_ms(ptl.position_ms, ptl.last_updated_ms, tl.last_updated_ms, true, 1.0);
                    let err = tl.position_ms - predicted;
                    if err.abs() < 5_000 {
                        errors.push(err as f64);
                    } else {
                        seeks_or_jumps += 1;
                    }
                }
                prev = Some((tl, playing, title.clone()));
            }
            None => prev = Some((tl, playing, title.clone())),
            _ => {}
        }
    }
    drop(watcher);
    let summary = |v: &[f64]| if v.is_empty() { Value::Null } else { Summary::of(v).to_json() };
    let mem = memory("companion reader (this process) and the Apple Music app");
    let result = json!({
        "scenario": "companion-probe",
        "environment": sysinfo::environment(),
        "session_app": gsmtc::app_label(&aumid),
        "metadata_fields": p.presence(),
        "metadata_read_ms": props_ms,
        "thumbnail": thumb,
        "timeline": tl.to_json(),
        "timeline_has_duration": tl.end_ms > 0,
        "playback": {
            "status": inf.status, "shuffle": inf.shuffle, "repeat": inf.repeat, "rate": inf.rate,
            "control_flags": inf.controls,
        },
        "watch": {
            "seconds": seconds,
            "events": event_counts,
            "timeline_updates": updates,
            "title_changes": title_changes,
            "seeks_or_jumps": seeks_or_jumps,
            "update_interval_ms": summary(&intervals),
            "extrapolation_error_ms": summary(&errors),
            "timeline_age_while_playing_ms": summary(&staleness),
        },
        "memory": mem,
    });
    let mut md = format!(
        "# Companion probe (Apple Music app via SMTC)\n\n- Measured: {} on {}\n- Session app id: `{}`\n- Metadata fields present: {}\n- Metadata read: {} ms\n- Thumbnail: {}\n- Timeline: {}\n- Playback: status {}, shuffle {}, repeat {}, rate {}\n\n## Control flags the app declares\n\n",
        txt(&result["environment"]["measured_at"]),
        txt(&result["environment"]["os"]),
        txt(&result["session_app"]),
        result["metadata_fields"],
        props_ms,
        result["thumbnail"],
        result["timeline"],
        inf.status,
        txt(&json!(inf.shuffle)),
        txt(&json!(inf.repeat)),
        txt(&json!(inf.rate)),
    );
    let flags: Vec<Vec<String>> = inf
        .controls
        .as_object()
        .map(|m| m.iter().map(|(k, v)| vec![k.clone(), yes(v).into()]).collect())
        .unwrap_or_default();
    md += &md_table(&["Control", "Enabled"], &flags);
    let w = &result["watch"];
    md += &format!(
        "\n## Timeline behaviour over {} s\n\n- Change events: {}\n- Timeline updates seen: {}; title changes: {}; seeks/jumps: {}\n- Interval between timeline updates (ms): {}\n- Extrapolation error at each update, same track (ms): {}\n- Age of the last timeline update while playing (ms): {}\n\nReaders must extrapolate the position between updates (position + time since LastUpdatedTime while playing).\n\n## Memory\n\n- This reader process: {} MB private WS (upper bound for Tempo's companion module; includes the console runtime)\n- Apple Music app: {} MB private WS in {} processes\n",
        seconds,
        w["events"],
        txt(&w["timeline_updates"]),
        txt(&w["title_changes"]),
        txt(&w["seeks_or_jumps"]),
        txt(&w["update_interval_ms"]),
        txt(&w["extrapolation_error_ms"]),
        txt(&w["timeline_age_while_playing_ms"]),
        txt(&result["memory"]["reader_private_ws_mb"]),
        txt(&result["memory"]["apple_music_private_ws_mb"]),
        txt(&result["memory"]["apple_music_processes"]),
    );
    write_result("companion-probe", &result, &md)
}

// ---------------------------------------------------------------------------
// controls
// ---------------------------------------------------------------------------

fn control_test(
    name: &str,
    flag: &Value,
    watcher: &gsmtc::Watcher,
    event: Change,
    send: impl FnOnce() -> windows::core::Result<windows_future::IAsyncOperation<bool>>,
    observed: impl FnMut() -> bool,
) -> Value {
    watcher.drain();
    let t = Instant::now();
    let accepted = gsmtc::request(send());
    let latency = gsmtc::wait_until(Duration::from_secs(4), observed);
    let event_ms = watcher.first(event, t, Duration::from_millis(500));
    println!(
        "  {name:<18} flag {:<5} accepted {:<14} observed {:<12} {} event {}",
        txt(flag),
        format!("{:?}", accepted.as_ref().ok()),
        latency.map(|ms| format!("after {ms} ms")).unwrap_or_else(|| "NO".into()),
        event.name(),
        event_ms.map(|ms| format!("after {ms} ms")).unwrap_or_else(|| "none".into()),
    );
    json!({
        "control": name,
        "flag_enabled": flag,
        "accepted": accepted.as_ref().ok(),
        "error": accepted.err(),
        "observed": latency.is_some(),
        "latency_ms": latency,
        "event": event.name(),
        "event_ms": event_ms,
    })
}

fn controls(args: &Args) -> Res<()> {
    let (_, s) = apple_music_session(args)?;
    if !args.flag("yes")
        && prompt::yes_no(
            "This briefly pauses, seeks, skips tracks and toggles shuffle/repeat in the Apple Music app, then restores them. Continue?",
        ) != Some(true)
    {
        println!("controls test skipped");
        return Ok(());
    }
    let inf0 = gsmtc::info(&s)?;
    if !inf0.playing() {
        return Err("start playback in Apple Music first (an album or playlist with several tracks)".to_string());
    }
    let p0 = gsmtc::props(&s)?;
    let flags = inf0.controls.clone();
    let watcher = gsmtc::Watcher::new(&s)?;
    let status_is = |want: &'static str| {
        let s = s.clone();
        move || gsmtc::info(&s).map(|i| i.status == want).unwrap_or(false)
    };
    let mut rows = Vec::new();
    println!("\nSMTC control matrix:");
    rows.push(control_test(
        "pause",
        &flags["pause"],
        &watcher,
        Change::Playback,
        || s.TryPauseAsync(),
        status_is("paused"),
    ));
    rows.push(control_test(
        "play",
        &flags["play"],
        &watcher,
        Change::Playback,
        || s.TryPlayAsync(),
        status_is("playing"),
    ));
    rows.push(control_test(
        "toggle → paused",
        &flags["play_pause_toggle"],
        &watcher,
        Change::Playback,
        || s.TryTogglePlayPauseAsync(),
        status_is("paused"),
    ));
    rows.push(control_test(
        "toggle → playing",
        &flags["play_pause_toggle"],
        &watcher,
        Change::Playback,
        || s.TryTogglePlayPauseAsync(),
        status_is("playing"),
    ));

    std::thread::sleep(Duration::from_secs(2));
    let pos = gsmtc::position_now(&s)?;
    let end = gsmtc::timeline(&s)?.end_ms;
    let target = (pos + 30_000).min((end - 10_000).max(0));
    let near = |target: i64| {
        let s = s.clone();
        move || gsmtc::position_now(&s).map(|p| (p - target).abs() < 3_000).unwrap_or(false)
    };
    let mut seek = control_test(
        "seek +30 s",
        &flags["seek"],
        &watcher,
        Change::Timeline,
        || s.TryChangePlaybackPositionAsync(target * logic::TICKS_PER_MS),
        near(target),
    );
    seek["heard"] = json!(prompt::yes_no("Did Apple Music jump forward by about 30 seconds?"));
    rows.push(seek);
    let _ = gsmtc::request(s.TryChangePlaybackPositionAsync(pos.max(0) * logic::TICKS_PER_MS));

    let title_is_not = |old: String| {
        let s = s.clone();
        move || gsmtc::props(&s).map(|p| !p.title.is_empty() && p.title != old).unwrap_or(false)
    };
    rows.push(control_test(
        "next",
        &flags["next"],
        &watcher,
        Change::Media,
        || s.TrySkipNextAsync(),
        title_is_not(p0.title.clone()),
    ));
    std::thread::sleep(Duration::from_secs(3));
    let after_next = gsmtc::props(&s).map(|p| p.title).unwrap_or_default();
    let mut prev = control_test(
        "previous",
        &flags["previous"],
        &watcher,
        Change::Media,
        || s.TrySkipPreviousAsync(),
        title_is_not(after_next.clone()),
    );
    if prev["observed"] != true {
        // Many players restart the current track first; a second press goes back.
        let second = control_test(
            "previous (2nd)",
            &flags["previous"],
            &watcher,
            Change::Media,
            || s.TrySkipPreviousAsync(),
            title_is_not(after_next),
        );
        prev["second_press"] = second;
    }
    rows.push(prev);

    let shuffle0 = inf0.shuffle.unwrap_or(false);
    let shuffle_is = |want: bool| {
        let s = s.clone();
        move || gsmtc::info(&s).map(|i| i.shuffle == Some(want)).unwrap_or(false)
    };
    rows.push(control_test(
        "shuffle toggle",
        &flags["shuffle"],
        &watcher,
        Change::Playback,
        || s.TryChangeShuffleActiveAsync(!shuffle0),
        shuffle_is(!shuffle0),
    ));
    let _ = gsmtc::request(s.TryChangeShuffleActiveAsync(shuffle0));

    let repeat0 = inf0.repeat.unwrap_or("none");
    let repeat1 = if repeat0 == "list" { "none" } else { "list" };
    let repeat_is = |want: &'static str| {
        let s = s.clone();
        move || gsmtc::info(&s).map(|i| i.repeat == Some(want)).unwrap_or(false)
    };
    rows.push(control_test(
        "repeat",
        &flags["repeat"],
        &watcher,
        Change::Playback,
        || s.TryChangeAutoRepeatModeAsync(gsmtc::repeat_mode(repeat1)),
        repeat_is(repeat1),
    ));
    let _ = gsmtc::request(s.TryChangeAutoRepeatModeAsync(gsmtc::repeat_mode(repeat0)));
    if !gsmtc::info(&s).map(|i| i.playing()).unwrap_or(false) {
        let _ = gsmtc::request(s.TryPlayAsync());
    }
    drop(watcher);
    let restored = gsmtc::info(&s).ok();
    let result = json!({
        "scenario": "companion-controls",
        "environment": sysinfo::environment(),
        "initial": { "shuffle": inf0.shuffle, "repeat": inf0.repeat },
        "restored": restored.map(|i| json!({ "status": i.status, "shuffle": i.shuffle, "repeat": i.repeat })),
        "controls": rows,
    });
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            vec![
                txt(&r["control"]),
                yes(&r["flag_enabled"]).into(),
                yes(&r["accepted"]).into(),
                if r["observed"] == true { format!("yes ({} ms)", txt(&r["latency_ms"])) } else { "no".into() },
                format!(
                    "{} {}",
                    txt(&r["event"]),
                    r["event_ms"].as_u64().map(|ms| format!("{ms} ms")).unwrap_or_else(|| "none".into())
                ),
                match r.get("heard") {
                    Some(h) => yes(h).into(),
                    None => "-".into(),
                },
                r.get("second_press")
                    .map(|s| format!("2nd press observed: {}", yes(&s["observed"])))
                    .unwrap_or_default(),
            ]
        })
        .collect();
    let md = format!(
        "# Companion controls (SMTC → Apple Music app)\n\n- Measured: {} on {}\n- \"Accepted\" is the app's answer to the request; \"Observed\" means the session state really changed.\n\n{}",
        txt(&result["environment"]["measured_at"]),
        txt(&result["environment"]["os"]),
        md_table(&["Control", "Flag", "Accepted", "Observed", "Change event", "Heard", "Note"], &table),
    );
    write_result("companion-controls", &result, &md)
}

// ---------------------------------------------------------------------------
// uia
// ---------------------------------------------------------------------------

fn uia_scenario(args: &Args) -> Res<()> {
    let pids: Vec<u32> =
        apple_music_processes().into_iter().filter(|(_, role)| role == "apple-music").map(|(pid, _)| pid).collect();
    if pids.is_empty() {
        return Err("AppleMusic.exe is not running".to_string());
    }
    let max_depth = args.get("max-depth", 30usize);
    let max_nodes = args.get("max-nodes", 5000usize);
    let d = uia::dump(&pids, max_depth, max_nodes)?;
    println!(
        "UI Automation: {} window(s), {} nodes in {} ms{}",
        d.windows.len(),
        d.nodes.len(),
        d.ms,
        if d.truncated { " (truncated)" } else { "" }
    );

    let mut tree = String::new();
    for n in &d.nodes {
        let _ = writeln!(
            tree,
            "{}[w{}] {} name={:?} id={:?} class={:?} fw={:?} enabled={} invoke={} toggle={:?} range={:?} value={:?} select={} expand={} size={}x{}",
            "  ".repeat(n.depth),
            n.window,
            n.control_type,
            n.name,
            n.automation_id,
            n.class_name,
            n.framework,
            n.enabled,
            n.invoke,
            n.toggle,
            n.range,
            n.value,
            n.selection_item,
            n.expand_collapse,
            n.size.0,
            n.size.1
        );
    }
    let _ = results::write_private("companion-uia-tree.txt", tree.as_bytes());

    let smtc = gsmtc::manager().ok().and_then(|m| gsmtc::find_apple_music(&m, None).ok().flatten()).map(|(_, s)| s);
    let props = smtc.as_ref().and_then(|s| gsmtc::props(s).ok()).unwrap_or_default();
    let duration_s = smtc.as_ref().and_then(|s| gsmtc::timeline(s).ok()).map(|t| t.end_ms as f64 / 1000.0);
    let mentions = |needle: &str| -> usize {
        if needle.is_empty() {
            return 0;
        }
        d.nodes
            .iter()
            .filter(|n| n.name.contains(needle) || n.value.as_deref().is_some_and(|v| v.contains(needle)))
            .count()
    };

    let mut types: BTreeMap<&str, usize> = BTreeMap::new();
    let mut frameworks: BTreeMap<String, usize> = BTreeMap::new();
    for n in &d.nodes {
        *types.entry(n.control_type).or_default() += 1;
        *frameworks.entry(n.framework.clone()).or_default() += 1;
    }
    let mut transport = Vec::new();
    for (i, n) in d.nodes.iter().enumerate() {
        let Some(role) = logic::transport_role(&n.name, &n.automation_id) else { continue };
        if !(n.invoke || n.toggle.is_some() || n.range.is_some()) {
            continue;
        }
        println!("  transport candidate [{i}] {role}: {} {:?} id={:?}", n.control_type, n.name, n.automation_id);
        transport.push(json!({
            "index": i, "role": role, "control_type": n.control_type, "automation_id": n.automation_id,
            "invoke": n.invoke, "toggle_state": n.toggle, "range": n.range.map(|(v, m)| json!([v, m])), "enabled": n.enabled,
        }));
    }
    let sliders: Vec<Value> = d
        .nodes
        .iter()
        .filter(|n| matches!(n.control_type, "Slider" | "ProgressBar") && n.range.is_some())
        .map(|n| {
            let (v, m) = n.range.unwrap_or_default();
            json!({
                "control_type": n.control_type, "automation_id": n.automation_id, "value": v, "max": m,
                "max_matches_track_duration_s": duration_s.is_some_and(|d| (m - d).abs() < 2.0 || (m / 1000.0 - d).abs() < 2.0),
            })
        })
        .collect();
    let mut badges = Vec::new();
    for n in &d.nodes {
        for text in std::iter::once(n.name.as_str()).chain(n.value.as_deref()) {
            let keys = logic::quality_keywords(text);
            if !keys.is_empty() {
                println!("  quality text: {} {:?}", n.control_type, text);
                badges.push(json!({ "control_type": n.control_type, "automation_id": n.automation_id, "keywords": keys, "text_length": text.chars().count() }));
            }
        }
    }

    let mut invoke_test = Value::Null;
    if args.flag("invoke") {
        let candidate = transport
            .iter()
            .find(|t| t["role"] == "play-pause" && t["invoke"] == true)
            .and_then(|t| t["index"].as_u64());
        match (candidate, smtc.as_ref()) {
            (Some(index), Some(s))
                if prompt::yes_no(
                    "Press Apple Music's Play/Pause button through UI Automation (and again to restore)?",
                ) == Some(true) =>
            {
                let before = gsmtc::info(s).map(|i| i.status).unwrap_or("unknown");
                let t = Instant::now();
                let r = d.invoke(index as usize);
                let changed = gsmtc::wait_until(Duration::from_secs(4), || {
                    gsmtc::info(s).map(|i| i.status != before).unwrap_or(false)
                });
                let r2 = d.invoke(index as usize);
                invoke_test = json!({ "invoke_ok": r.is_ok(), "error": r.err(), "status_changed_ms": changed, "restore_ok": r2.is_ok(), "total_ms": t.elapsed().as_millis() as u64 });
            }
            (None, _) => invoke_test = json!({ "skipped": "no play/pause candidate with the Invoke pattern" }),
            _ => invoke_test = json!({ "skipped": "not confirmed or no SMTC session to verify against" }),
        }
    }
    let mem = memory("after the UI Automation dump");
    let result = json!({
        "scenario": "companion-uia",
        "environment": sysinfo::environment(),
        "windows": d.windows,
        "nodes": d.nodes.len(),
        "truncated": d.truncated,
        "dump_ms": d.ms,
        "frameworks": frameworks,
        "control_types": types,
        "sees_smtc_title": mentions(&props.title) > 0,
        "sees_smtc_artist": mentions(&props.artist) > 0,
        "sees_smtc_album": mentions(&props.album) > 0,
        "transport_candidates": transport,
        "sliders": sliders,
        "quality_text": badges,
        "invoke_test": invoke_test,
        "memory": mem,
    });
    let cand: Vec<Vec<String>> = result["transport_candidates"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|t| {
                    vec![
                        txt(&t["role"]),
                        txt(&t["control_type"]),
                        txt(&t["automation_id"]),
                        yes(&t["invoke"]).into(),
                        txt(&t["toggle_state"]),
                        txt(&t["range"]),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    let md = format!(
        "# Companion UI Automation reader\n\n- Measured: {} on {}\n- Windows: {}; nodes: {} ({}), dump took {} ms\n- UI frameworks: {}\n- The tree contains the SMTC title / artist / album: {} / {} / {}\n- Audio-quality text found in the UI: {}\n- Sliders: {}\n- Invoke test: {}\n- Reader memory after the dump: {} MB\n\n## Transport candidates\n\n{}\nFull tree (personal data): `results/private/companion-uia-tree.txt`.\n",
        txt(&result["environment"]["measured_at"]),
        txt(&result["environment"]["os"]),
        txt(&result["windows"]),
        txt(&result["nodes"]),
        if d.truncated { "truncated" } else { "complete" },
        txt(&result["dump_ms"]),
        txt(&result["frameworks"]),
        yes(&result["sees_smtc_title"]),
        yes(&result["sees_smtc_artist"]),
        yes(&result["sees_smtc_album"]),
        txt(&result["quality_text"]),
        txt(&result["sliders"]),
        txt(&result["invoke_test"]),
        txt(&result["memory"]["reader_private_ws_mb"]),
        md_table(&["Role", "Control", "Automation id", "Invoke", "Toggle", "Range"], &cand),
    );
    write_result("companion-uia", &result, &md)
}

// ---------------------------------------------------------------------------
// links
// ---------------------------------------------------------------------------

fn package_info() -> Res<Option<Value>> {
    let pm = PackageManager::new().ctx("PackageManager")?;
    let packages = pm.FindPackagesByUserSecurityId(&HSTRING::new()).ctx("FindPackagesByUserSecurityId")?;
    let it = packages.First().ctx("First")?;
    while it.HasCurrent().unwrap_or(false) {
        let p = it.Current().ctx("Current")?;
        let id = p.Id().ctx("Id")?;
        if id.Name().map(|n| n.to_string()).unwrap_or_default().eq_ignore_ascii_case(gsmtc::APPLE_MUSIC_PACKAGE) {
            let v = id.Version().ctx("Version")?;
            let path = p.InstalledPath().map(|h| h.to_string()).unwrap_or_default();
            let manifest = std::fs::read_to_string(Path::new(&path).join("AppxManifest.xml")).unwrap_or_default();
            return Ok(Some(json!({
                "family_name": id.FamilyName().map(|h| h.to_string()).unwrap_or_default(),
                "version": format!("{}.{}.{}.{}", v.Major, v.Minor, v.Build, v.Revision),
                "manifest_read": !manifest.is_empty(),
                "protocols": logic::manifest_attr_values(&manifest, "Protocol", "Name"),
                "app_uri_handler_hosts": logic::manifest_attr_values(&manifest, "Host", "Name"),
                "file_type_associations": logic::manifest_attr_values(&manifest, "FileType", "ContentType"),
                "executables": logic::manifest_attr_values(&manifest, "Application", "Executable"),
            })));
        }
        it.MoveNext().ctx("MoveNext")?;
    }
    Ok(None)
}

fn foreground_app() -> String {
    let mut pid = 0u32;
    unsafe {
        let hwnd = GetForegroundWindow();
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    mem::process_list().into_iter().find(|p| p.pid == pid).map(|p| p.exe).unwrap_or_default()
}

fn open_link(uri: &str, expect: &str) -> Value {
    let running_before = apple_music_running();
    println!("\n>>> Opening {uri}");
    let r = unsafe {
        ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(uri), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
    };
    let shell_ok = r.0 as isize > 32;
    std::thread::sleep(Duration::from_secs(5));
    let foreground = foreground_app();
    let running_after = apple_music_running();
    let navigated = prompt::yes_no(&format!("Did the Apple Music app come up and show {expect}?"));
    let kind = uri.split("://").next().unwrap_or("").to_string()
        + if uri.contains("?i=") {
            " (song)"
        } else if uri.contains("app=music") {
            " (?app=music)"
        } else {
            " (album)"
        };
    json!({
        "link": kind,
        "app_running_before": running_before,
        "shell_execute_ok": shell_ok,
        "foreground_app_after": foreground,
        "app_running_after": running_after,
        "user_saw_item": navigated,
    })
}

fn links(args: &Args) -> Res<()> {
    let pkg = package_info().unwrap_or_else(|e| {
        println!("package lookup failed: {e}");
        None
    });
    match &pkg {
        Some(p) => println!(
            "Apple Music package {}: protocols {}, app URI hosts {}",
            txt(&p["version"]),
            p["protocols"],
            p["app_uri_handler_hosts"]
        ),
        None => {
            println!("The Apple Music app (package {}) is not installed for this user.", gsmtc::APPLE_MUSIC_PACKAGE)
        }
    }
    let ids = results::read_json("sample-ids").unwrap_or(Value::Null);
    let pick = |key: &str| args.value(key).map(str::to_string).or_else(|| ids[key].as_str().map(str::to_string));
    let storefront = pick("storefront").unwrap_or_else(|| "us".to_string());
    let album = pick("album");
    let song = pick("song");
    let album_label =
        ids["album_name"].as_str().map(|n| format!("the album \"{n}\"")).unwrap_or_else(|| "the test album".into());
    let song_label =
        ids["song_name"].as_str().map(|n| format!("the song \"{n}\"")).unwrap_or_else(|| "the test song".into());

    let protocols: Vec<String> = pkg
        .as_ref()
        .and_then(|p| p["protocols"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let mut tests = Vec::new();
    if let Some(album) = &album {
        let mut candidates: Vec<(String, String)> = Vec::new();
        for scheme in protocols.iter().take(6) {
            candidates.push((format!("{scheme}://music.apple.com/{storefront}/album/{album}"), album_label.clone()));
        }
        candidates.push((format!("https://music.apple.com/{storefront}/album/{album}"), album_label.clone()));
        candidates.push((format!("https://music.apple.com/{storefront}/album/{album}?app=music"), album_label.clone()));
        if let (Some(song), Some(scheme)) =
            (&song, protocols.iter().find(|p| p.starts_with("music")).or(protocols.first()))
        {
            candidates
                .push((format!("{scheme}://music.apple.com/{storefront}/album/{album}?i={song}"), song_label.clone()));
        }
        if prompt::interactive() {
            println!("\nLink test, app running. Each link opens; say whether Apple Music showed the item.");
            if !apple_music_running() {
                prompt::pause("Start the Apple Music app first");
            }
            for (uri, expect) in &candidates {
                let mut r = open_link(uri, expect);
                r["phase"] = json!("app running");
                tests.push(r);
            }
            if prompt::yes_no(
                "Test again with Apple Music closed? (quit it completely, also from the tray, before each link)",
            ) == Some(true)
            {
                for (uri, expect) in candidates
                    .iter()
                    .filter(|(u, _)| u.starts_with("music") || u.starts_with("https://") && !u.contains('?'))
                {
                    prompt::pause("Quit Apple Music completely now");
                    let mut r = open_link(uri, expect);
                    r["phase"] = json!("app closed");
                    tests.push(r);
                }
            }
        } else {
            println!("non-interactive: link opening not tested");
        }
    } else {
        println!("No album id (pass --album or run the API spike first): link opening not tested");
    }
    let result = json!({
        "scenario": "companion-links",
        "environment": sysinfo::environment(),
        "package": pkg,
        "tests": tests,
    });
    let rows: Vec<Vec<String>> = tests
        .iter()
        .map(|t| {
            vec![
                txt(&t["phase"]),
                txt(&t["link"]),
                yes(&t["shell_execute_ok"]).into(),
                txt(&t["foreground_app_after"]),
                yes(&t["user_saw_item"]).into(),
            ]
        })
        .collect();
    let md = format!(
        "# Companion deep links\n\n- Measured: {} on {}\n- Package: {}\n- Registered URL schemes: {}\n- App URI handler hosts (https links the app claims): {}\n\n{}",
        txt(&result["environment"]["measured_at"]),
        txt(&result["environment"]["os"]),
        pkg.as_ref()
            .map(|p| format!("{} {}", txt(&p["family_name"]), txt(&p["version"])))
            .unwrap_or_else(|| "not installed".into()),
        pkg.as_ref().map(|p| txt(&p["protocols"])).unwrap_or_else(|| "n/a".into()),
        pkg.as_ref().map(|p| txt(&p["app_uri_handler_hosts"])).unwrap_or_else(|| "n/a".into()),
        if rows.is_empty() {
            "Link opening not tested.\n".to_string()
        } else {
            md_table(&["Phase", "Link", "Shell OK", "Foreground app after 5 s", "Showed the item"], &rows)
        },
    );
    write_result("companion-links", &result, &md)
}

fn all(args: &Args) -> Res<()> {
    type Step = fn(&Args) -> Res<()>;
    let steps: [(&str, Step); 5] =
        [("sessions", sessions), ("probe", probe), ("controls", controls), ("uia", uia_scenario), ("links", links)];
    let mut failed = Vec::new();
    for (name, f) in steps {
        println!("\n=== companion {name}");
        if let Err(e) = f(args) {
            eprintln!("companion {name} failed: {e}");
            failed.push(name);
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(format!("failed: {}", failed.join(", "))) }
}
