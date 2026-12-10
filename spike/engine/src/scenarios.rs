//! Phase 0 engine scenarios. Each writes `results/<name>.json` (evidence)
//! and `results/<name>.md` (summary). Nothing here records audio: the only
//! audio-derived data are analyser levels and FFT magnitudes, in memory.
//!
//! Personal data stays out of result files: tokens are redacted, output
//! device labels and other apps' media titles are only printed to the
//! console, and app ids are reduced to a file name.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use spike_common::{
    Context, Res,
    args::Args,
    mem::Snapshot,
    prompt,
    results::{self, md_table, mib},
    sysinfo, tokens,
};
use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_KIND_MICROPHONE;

use crate::{
    browser_args,
    host::{self, Engine, Evt, HostOptions, engine_private_ws, redact_secrets},
    smtc::{self, SmtcCommand},
};

const USAGE: &str = r#"spike-engine <scenario> [options]          (Windows only)

Scenarios
  probe      key systems (EME), MSE codecs, setSinkId, MusicKit init, idle memory
  signin     MusicKit authorize() with the Apple popup handled via NewWindowRequested;
             stores the Music User Token in Windows Credential Manager
             --force (sign in again)  --no-click (authorize() without a user click)
  play       play hidden and measure memory: idle, playing hidden, playing visible,
             hidden again, hidden + MemoryUsageTargetLevel=Low, paused
             --quick --no-visible --no-low --samples N --settle S --out NAME --label TEXT
  memexp     `play --quick` once per browser-argument experiment, then the winners
             combined   --only NAME (repeatable) --repeat N --no-combined
  soak       play hidden for --minutes 65 (memory target Low after --low-after 60 s)
  webaudio   route MusicKit audio through EQ + analyser: DRM check, A/B listening test
  sink       output devices: enumerateDevices and setSinkId (element, AudioContext)
             --with-webaudio
  smtc       does WebView2 publish its own media session, can ours replace it
  devtools   open the engine visibly with DevTools for manual debugging

Common options
  --song ID | --album ID | --playlist ID | --station ID   (default: results/sample-ids.json)
  --key-system auto|widevine|playready    (default auto)
  --browser-args="--flag1 --flag2"        (use the = form)
  --mem-report        print a per-process memory table at every sample
  --user-data-dir DIR (default %LOCALAPPDATA%\TempoSpike\EngineProfile)
  --page-dir DIR      (default: page\ next to the exe, else the source tree)
  --show  --devtools  --verbose  --runtime-popups
Set TEMPO_SPIKE_NONINTERACTIVE=1 to skip questions (answers are recorded as "not tested")."#;

const MEM_NOTE: &str = "Private WS = private working set (Task Manager's \"Memory\" column). \
WS = full working set including shared pages. Engine = every WebView2 process. \
Host = this spike's own process (no UI). Values in MB (MiB).";

pub fn main() -> i32 {
    let args = Args::from_env();
    let result = match args.cmd() {
        "probe" => probe(&args),
        "signin" => signin(&args),
        "play" => play(&args),
        "memexp" => memexp(&args),
        "soak" => soak(&args),
        "webaudio" => webaudio(&args),
        "sink" => sink(&args),
        "smtc" if args.flag("child") => smtc_child(&args),
        "smtc" => smtc_parent(&args),
        "devtools" => devtools(&args),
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

// ---------------------------------------------------------------------------
// Shared setup
// ---------------------------------------------------------------------------

struct Setup {
    opts: HostOptions,
    key_system: String,
    mem_report: bool,
}

fn default_user_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("TempoSpike")
        .join("EngineProfile")
}

fn default_page_dir() -> PathBuf {
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("page"))) {
        if dir.join("engine.html").exists() {
            return dir;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("page")
}

fn setup(args: &Args, title: &str) -> Res<Setup> {
    let page_dir = args.value("page-dir").map(PathBuf::from).unwrap_or_else(default_page_dir);
    let page_dir = std::path::absolute(&page_dir).ctx("page dir")?;
    if !page_dir.join("engine.html").exists() || !page_dir.join("engine.js").exists() {
        return Err(format!(
            "engine page not found in {} (needs engine.html and engine.js); pass --page-dir",
            page_dir.display()
        ));
    }
    let user_data_dir = args.value("user-data-dir").map(PathBuf::from).unwrap_or_else(default_user_data_dir);
    let user_data_dir = std::path::absolute(&user_data_dir).unwrap_or(user_data_dir);
    let key_system = args.string("key-system", "auto");
    if !matches!(key_system.as_str(), "auto" | "widevine" | "playready") {
        return Err(format!("--key-system must be auto, widevine or playready (got {key_system})"));
    }
    let show = args.flag("show");
    Ok(Setup {
        opts: HostOptions {
            browser_args: args.string("browser-args", ""),
            user_data_dir,
            page_dir,
            show_window: show,
            webview_visible: show,
            devtools: args.flag("devtools"),
            handle_popups: !args.flag("runtime-popups"),
            query: String::new(),
            title: title.to_string(),
            verbose: args.flag("verbose"),
        },
        key_system,
        mem_report: args.flag("mem-report"),
    })
}

/// Developer token, checked for an `origin` claim that would lock out the
/// engine's virtual host.
fn engine_dev_token() -> Res<tokens::DevToken> {
    let dev = tokens::load_dev_token()?;
    if let Some(origin) = &dev.origin_claim {
        let ok = match origin {
            Value::String(s) => s == host::ENGINE_ORIGIN,
            Value::Array(list) => list.iter().any(|o| o == host::ENGINE_ORIGIN),
            _ => false,
        };
        if !ok {
            return Err(format!(
                "the developer token's origin claim {origin} does not include {}; create one without -Origin or with that origin",
                host::ENGINE_ORIGIN
            ));
        }
    }
    Ok(dev)
}

/// What to play: an explicit `--song/--album/--playlist/--station`, else the
/// first of `prefer` found in `results/sample-ids.json` (API spike output).
fn queue_args(args: &Args, prefer: &[&str]) -> Res<Value> {
    for kind in ["song", "album", "playlist", "station"] {
        if let Some(id) = args.value(kind) {
            return Ok(json!({ "kind": kind, "id": id }));
        }
    }
    let ids = results::read_json("sample-ids").ok_or(
        "nothing to play: pass --song/--album/--playlist/--station ID, or run the API spike first (it writes results/sample-ids.json)",
    )?;
    for kind in prefer {
        if let Some(id) = ids[*kind].as_str() {
            return Ok(json!({ "kind": kind, "id": id }));
        }
    }
    Err(format!("results/sample-ids.json has none of {prefer:?}"))
}

fn passthrough(args: &Args) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["song", "album", "playlist", "station", "key-system", "user-data-dir", "page-dir", "samples", "settle"]
    {
        if let Some(v) = args.value(key) {
            out.push(format!("--{key}={v}"));
        }
    }
    for flag in ["mem-report", "verbose"] {
        if args.flag(flag) {
            out.push(format!("--{flag}"));
        }
    }
    out
}

fn run_child(child_args: &[String]) -> Res<bool> {
    let exe = std::env::current_exe().ctx("current_exe")?;
    println!("\n=== spike-engine {}", child_args.join(" "));
    let status = Command::new(exe).args(child_args).status().ctx("start child run")?;
    Ok(status.success())
}

fn write_result(name: &str, value: &Value, markdown: &str) -> Res<()> {
    results::write_json(name, value).ctx("write result json")?;
    results::write_md(name, markdown).ctx("write result markdown")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn clean(v: &Value) -> Value {
    let mut c = v.clone();
    redact_secrets(&mut c);
    c
}

fn txt(v: &Value) -> String {
    match v {
        Value::Null => "n/a".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn mbs(v: &Value) -> String {
    v.as_f64().map(|x| format!("{x:.1}")).unwrap_or_else(|| "n/a".to_string())
}

fn yes(v: &Value) -> &'static str {
    match v.as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not tested",
    }
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

fn file_name_only(id: &str) -> String {
    id.rsplit(['\\', '/']).next().unwrap_or(id).to_string()
}

fn wait_ready(e: &mut Engine) -> Res<Value> {
    let nav = e
        .wait_for(Duration::from_secs(30), |ev| matches!(ev, Evt::Navigation { .. }))
        .ok_or("the engine page did not finish loading within 30 s")?;
    if let Evt::Navigation { ok: false, status } = nav {
        return Err(format!("the engine page failed to load (WebView2 web error status {status})"));
    }
    e.wait_event("ready", Duration::from_secs(15))
}

fn start_musickit(e: &mut Engine, dev: &tokens::DevToken, key_system: &str, need_auth: bool) -> Res<Value> {
    let init = e.call(
        "init",
        json!({
            "developerToken": dev.jwt,
            "keySystemPolicy": key_system,
            "appName": "Tempo Phase 0",
            "appBuild": "0.0.0-phase0",
        }),
        Duration::from_secs(60),
    )?;
    if need_auth && init["isAuthorized"] != true {
        return Err("not signed in: without a Music User Token MusicKit only plays 30-second previews. Run `spike-engine signin` first.".to_string());
    }
    Ok(init)
}

fn status(e: &mut Engine) -> Res<Value> {
    e.call("status", json!({}), Duration::from_secs(10))
}

fn start_playback(e: &mut Engine, queue: &Value) -> Res<Value> {
    let t = Instant::now();
    let set_queue = e.call("setQueue", queue.clone(), Duration::from_secs(60))?;
    e.wait_state("playing", Duration::from_secs(60))?;
    let ms = t.elapsed().as_millis() as u64;
    println!("  [{:7.1}s] playing ({} ms after setQueue)", e.elapsed_s(), ms);
    Ok(json!({ "queue": queue, "set_queue": set_queue, "time_to_playing_ms": ms }))
}

/// Did playback advance in real time over `window`?
fn measure_progress(e: &mut Engine, label: &str, window: Duration) -> Res<Value> {
    let a = status(e)?;
    let t = Instant::now();
    e.pump(window);
    let b = status(e)?;
    let wall = t.elapsed().as_secs_f64();
    let advanced = b["time"].as_f64().unwrap_or(0.0) - a["time"].as_f64().unwrap_or(0.0);
    let changed = a["nowPlaying"]["id"] != b["nowPlaying"]["id"];
    let state = b["stateName"].as_str().unwrap_or("?").to_string();
    let ok = state.eq_ignore_ascii_case("playing") && (changed || advanced >= wall * 0.8);
    println!(
        "  [{:7.1}s] progress '{label}': {} (+{advanced:.1} s in {wall:.1} s, state {state}{})",
        e.elapsed_s(),
        if ok { "OK" } else { "FAILED" },
        if changed { ", track changed" } else { "" }
    );
    Ok(json!({
        "label": label,
        "ok": ok,
        "wall_s": round1(wall),
        "advanced_s": round1(advanced),
        "track_changed": changed,
        "state": state,
        "visibility": b["visibility"],
    }))
}

fn mem_row(key: &str, s: &Snapshot) -> Value {
    let mut roles: BTreeMap<String, (usize, u64, u64)> = BTreeMap::new();
    for p in &s.procs {
        let r = roles.entry(p.role.clone()).or_default();
        r.0 += 1;
        r.1 += p.private_ws.unwrap_or(0);
        r.2 += p.working_set;
    }
    let by_role: serde_json::Map<String, Value> = roles
        .into_iter()
        .map(|(role, (n, pws, ws))| (role, json!({ "count": n, "private_ws_mb": mib(pws), "working_set_mb": mib(ws) })))
        .collect();
    let engine_ws: u64 = s.procs.iter().filter(|p| p.role != "host").map(|p| p.working_set).sum();
    json!({
        "key": key,
        "label": s.label,
        "process_count": s.procs.len(),
        "host_private_ws_mb": s.private_ws_of("host").map(mib),
        "engine_private_ws_mb": engine_private_ws(s).map(mib),
        "engine_working_set_mb": mib(engine_ws),
        "total_private_ws_mb": s.total_private_ws().map(mib),
        "total_working_set_mb": mib(s.total_ws()),
        "private_ws_source": s.procs.iter().find(|p| p.role != "host").map(|p| p.private_ws_source),
        "by_role": by_role,
        "snapshot": s.to_json(),
    })
}

fn mem_table(rows: &[Value]) -> String {
    let role = |r: &Value, prefix: &str| -> f64 {
        r["by_role"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(k, _)| k.starts_with(prefix))
                    .map(|(_, v)| v["private_ws_mb"].as_f64().unwrap_or(0.0))
                    .sum()
            })
            .unwrap_or(0.0)
    };
    let headers = [
        "State",
        "Procs",
        "Host",
        "Browser",
        "Renderer",
        "GPU",
        "Audio",
        "Network",
        "Other WebView2",
        "Engine private WS",
        "All private WS",
        "All WS",
    ];
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let named = ["browser", "renderer", "gpu", "utility:audio", "utility:network"];
            let parts: Vec<f64> = named.iter().map(|p| role(r, p)).collect();
            let engine = r["engine_private_ws_mb"].as_f64();
            let other = engine.map(|e| e - parts.iter().sum::<f64>());
            vec![
                txt(&r["label"]),
                txt(&r["process_count"]),
                format!("{:.1}", role(r, "host")),
                format!("{:.1}", parts[0]),
                format!("{:.1}", parts[1]),
                format!("{:.1}", parts[2]),
                format!("{:.1}", parts[3]),
                format!("{:.1}", parts[4]),
                other.map(|x| format!("{x:.1}")).unwrap_or_else(|| "n/a".into()),
                mbs(&r["engine_private_ws_mb"]),
                mbs(&r["total_private_ws_mb"]),
                mbs(&r["total_working_set_mb"]),
            ]
        })
        .collect();
    md_table(&headers, &body)
}

/// Logged events without the per-second `time` noise, plus counts.
fn event_log(e: &Engine) -> Value {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut kept = Vec::new();
    for l in &e.log {
        let name = l["event"]["name"].as_str().unwrap_or("?").to_string();
        *counts.entry(name.clone()).or_default() += 1;
        if name != "time" && kept.len() < 3000 {
            kept.push(l.clone());
        }
    }
    json!({ "counts": counts, "events": kept })
}

fn md_header(title: &str, v: &Value) -> String {
    format!(
        "# {title}\n\n- Measured: {} on {} ({} logical CPUs, {} MB RAM)\n- WebView2 Runtime: {}\n- Browser arguments: `{}`\n",
        txt(&v["environment"]["measured_at"]),
        txt(&v["environment"]["os"]),
        txt(&v["environment"]["logical_cpus"]),
        txt(&v["environment"]["total_ram_mb"]),
        txt(&v["webview2_version"]),
        v["host_startup"]["browser_args"].as_str().unwrap_or(""),
    )
}

// ---------------------------------------------------------------------------
// probe
// ---------------------------------------------------------------------------

fn probe(args: &Args) -> Res<()> {
    let s = setup(args, "Tempo spike engine (probe)")?;
    let dev = match engine_dev_token() {
        Ok(d) => Some(d),
        Err(e) => {
            println!("note: {e}; MusicKit part skipped");
            None
        }
    };
    let (key_system, mem_report) = (s.key_system.clone(), s.mem_report);
    let result = host::run(s.opts, move |e| {
        e.mem_report = mem_report;
        let ready = wait_ready(e)?;
        let (_, version) = e.browser_info()?;
        e.pump(Duration::from_secs(3));
        let mut memory =
            vec![mem_row("page", &e.mem_median("page loaded, no MusicKit (hidden)", 3, Duration::from_secs(1))?)];
        let eme = e.call("probeEme", json!({}), Duration::from_secs(90))?;
        let mut out = json!({
            "scenario": "probe",
            "environment": sysinfo::environment(),
            "webview2_version": version,
            "ready": ready,
            "eme_probe": eme,
        });
        if let Some(dev) = dev {
            let t = Instant::now();
            match start_musickit(e, &dev, &key_system, false) {
                Ok(init) => {
                    out["musickit_init"] = clean(&init);
                    out["musickit_init_wall_ms"] = json!(t.elapsed().as_millis() as u64);
                    e.pump(Duration::from_secs(5));
                    let idle = e.mem_median("MusicKit configured, idle (hidden)", 3, Duration::from_secs(1))?;
                    memory.push(mem_row("idle", &idle));
                }
                Err(err) => out["musickit_init_error"] = json!(err),
            }
            out["media_session"] = e.call("mediaSession", json!({}), Duration::from_secs(10)).unwrap_or(Value::Null);
        } else {
            out["musickit_init_error"] = json!("no developer token");
        }
        out["resources"] = e.call("resources", json!({}), Duration::from_secs(10)).unwrap_or(Value::Null);
        out["process_infos"] = json!(
            e.process_infos()?.into_iter().map(|(pid, kind)| json!({ "pid": pid, "kind": kind })).collect::<Vec<_>>()
        );
        out["memory"] = json!(memory);
        out["events"] = event_log(e);
        Ok(out)
    })?;
    write_result("engine-probe", &result, &probe_md(&result))
}

fn probe_md(v: &Value) -> String {
    let mut md = md_header("Engine probe", v);
    let p = &v["eme_probe"];
    md += &format!(
        "- Secure context: {}\n- setSinkId on media elements: {}; on AudioContext: {}\n- navigator.mediaSession: {}\n\n",
        txt(&p["secureContext"]),
        txt(&p["setSinkIdOnElement"]),
        txt(&p["setSinkIdOnAudioContext"]),
        txt(&p["mediaSession"]),
    );
    md += "## Key systems (requestMediaKeySystemAccess)\n\n";
    let mut rows = Vec::new();
    if let Some(systems) = p["systems"].as_object() {
        for (ks, entry) in systems {
            let granted = |obj: &Value| -> String {
                obj.as_object()
                    .map(|m| {
                        let list: Vec<&str> =
                            m.iter().filter(|(_, v)| v == &&json!(true)).map(|(k, _)| k.as_str()).collect();
                        if list.is_empty() { "none".to_string() } else { list.join(", ") }
                    })
                    .unwrap_or_else(|| "-".to_string())
            };
            let base = &entry["aacLc"];
            rows.push(vec![
                ks.clone(),
                if base["ok"] == true { "yes".into() } else { format!("no ({})", txt(&base["error"])) },
                granted(&entry["robustness"]),
                granted(&entry["codecs"]),
            ]);
        }
    }
    md += &md_table(&["Key system", "AAC-LC audio", "Robustness granted", "Audio codecs granted"], &rows);
    md += "\n## MSE / canPlayType\n\n";
    let mut rows = Vec::new();
    if let Some(mse) = p["mseTypeSupport"].as_object() {
        for (t, ok) in mse {
            rows.push(vec![format!("`{t}`"), txt(ok), txt(&p["canPlayType"][t])]);
        }
    }
    md += &md_table(&["Type", "MSE isTypeSupported", "canPlayType"], &rows);
    md += "\n## MusicKit\n\n";
    if let Some(err) = v["musickit_init_error"].as_str() {
        md += &format!("Not initialised: {err}\n");
    } else {
        let i = &v["musickit_init"];
        md += &format!(
            "- Version {}; signed in: {}; storefront: {}; bitrate setting: {}; preview only: {}\n- configure(): {} ms in page, {} ms wall (includes loading musickit.js)\n",
            txt(&i["version"]),
            txt(&i["isAuthorized"]),
            txt(&i["storefrontId"]),
            txt(&i["bitrate"]),
            txt(&i["previewOnly"]),
            txt(&i["configureMs"]),
            txt(&v["musickit_init_wall_ms"]),
        );
    }
    md += "\n## Memory\n\n";
    md += &mem_table(v["memory"].as_array().map(Vec::as_slice).unwrap_or(&[]));
    md += &format!("\n{MEM_NOTE}\n\n## Hosts the engine page contacted (input for a future CSP)\n\n");
    let mut rows = Vec::new();
    if let Some(hosts) = v["resources"].as_object() {
        for (h, info) in hosts {
            rows.push(vec![h.clone(), txt(&info["count"]), txt(&info["initiators"])]);
        }
    }
    md += &md_table(&["Host", "Requests", "Initiators"], &rows);
    md
}

// ---------------------------------------------------------------------------
// signin
// ---------------------------------------------------------------------------

fn signin(args: &Args) -> Res<()> {
    let mut s = setup(args, "Tempo spike: sign in to Apple Music")?;
    s.opts.show_window = true;
    s.opts.webview_visible = true;
    let dev = engine_dev_token()?;
    let force = args.flag("force");
    let no_click = args.flag("no-click");
    let timeout = Duration::from_secs(args.get("timeout", 300u64));
    let key_system = s.key_system.clone();
    let result = host::run(s.opts, move |e| {
        wait_ready(e)?;
        let (_, version) = e.browser_info()?;
        let init = start_musickit(e, &dev, &key_system, false)?;
        let mut out = json!({
            "scenario": "signin",
            "environment": sysinfo::environment(),
            "webview2_version": version,
            "already_authorized": init["isAuthorized"],
            "init": clean(&init),
        });
        let mut token: Option<String> = None;
        if init["isAuthorized"] == true && !force {
            token = init["musicUserToken"].as_str().map(str::to_string);
            out["method"] = json!("already signed in: MusicKit restored the session from the WebView2 profile");
        } else {
            if init["isAuthorized"] == true {
                e.call("unauthorize", json!({}), Duration::from_secs(20))?;
            }
            let t = Instant::now();
            if no_click {
                e.call("authorizeNow", json!({}), Duration::from_secs(10))?;
                out["method"] = json!("authorize() without user activation");
                println!("\n>>> authorize() called without a click. Finish the Apple sign-in if a window opens.");
            } else {
                e.call("showSignin", json!({}), Duration::from_secs(10))?;
                out["method"] = json!("authorize() from a button click (user activation)");
                println!("\n>>> In the engine window, click \"Sign in to Apple Music\" and finish the Apple sign-in.");
            }
            println!("    Waiting up to {} s ...", timeout.as_secs());
            let evt = e.wait_for(timeout, |ev| matches!(ev.page_event(), Some(("authorized" | "authError", _))));
            out["signin_seconds"] = json!(round1(t.elapsed().as_secs_f64()));
            match evt.as_ref().and_then(|ev| ev.page_event()) {
                Some(("authorized", d)) => {
                    token = d["token"].as_str().map(str::to_string);
                    out["storefront"] = d["storefrontId"].clone();
                }
                Some((_, d)) => out["auth_error"] = d.clone(),
                None => out["auth_error"] = json!("timed out"),
            }
        }
        out["popup_events"] = json!(e.logged(&["popup"]));
        out["signed_in"] = json!(token.is_some());
        if let Some(t) = &token {
            out["token_length"] = json!(t.len());
            match tokens::save_music_user_token(t) {
                Ok(location) => {
                    println!("Music User Token stored: {location}");
                    out["stored_in"] = json!(location);
                }
                Err(err) => out["store_error"] = json!(err),
            }
            out["credential_roundtrip_ok"] = json!(tokens::load_music_user_token().as_deref() == Some(t.as_str()));
        }
        out["status_after"] = clean(&status(e)?);
        out["events"] = event_log(e);
        Ok(out)
    })?;
    let md = format!(
        "{}\n## Result\n\n- Signed in: {}\n- Method: {}\n- Was already signed in: {}\n- Time to sign in: {} s\n- Storefront: {}\n- Error: {}\n- Token stored in: {} (length {}; round trip ok: {})\n- Popup events (NewWindowRequested): {}\n",
        md_header("Engine sign-in", &result),
        txt(&result["signed_in"]),
        txt(&result["method"]),
        txt(&result["already_authorized"]),
        txt(&result["signin_seconds"]),
        txt(&result["storefront"]),
        txt(&result["auth_error"]),
        txt(&result["stored_in"]),
        txt(&result["token_length"]),
        txt(&result["credential_roundtrip_ok"]),
        result["popup_events"]
            .as_array()
            .map(|a| a.iter().map(|p| txt(&p["event"]["phase"])).collect::<Vec<_>>().join(" → "))
            .unwrap_or_default(),
    );
    write_result("engine-signin", &result, &md)?;
    if result["signed_in"] != true {
        return Err("sign-in did not complete".to_string());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// play: the main memory measurement
// ---------------------------------------------------------------------------

fn play(args: &Args) -> Res<()> {
    let s = setup(args, "Tempo spike engine (play)")?;
    let dev = engine_dev_token()?;
    let queue = queue_args(args, &["album", "playlist", "song", "station"])?;
    let quick = args.flag("quick");
    let visible_phase = !args.flag("no-visible") && !s.opts.show_window;
    let low_phase = !args.flag("no-low");
    let allow_preview = args.flag("allow-preview");
    let samples = args.get("samples", if quick { 3usize } else { 5 });
    let interval = Duration::from_secs(if quick { 1 } else { 2 });
    let settle = Duration::from_secs(args.get("settle", if quick { 10u64 } else { 20 }));
    let window = Duration::from_secs(if quick { 8 } else { 10 });
    let out_name = args.string("out", "engine-play");
    let label = args.string("label", if s.opts.browser_args.is_empty() { "baseline" } else { "custom" });
    let (key_system, mem_report, browser_args) = (s.key_system.clone(), s.mem_report, s.opts.browser_args.clone());
    let result = host::run(s.opts, move |e| {
        e.mem_report = mem_report;
        wait_ready(e)?;
        let (_, version) = e.browser_info()?;
        let init = start_musickit(e, &dev, &key_system, !allow_preview)?;
        let mut memory = Vec::new();
        let mut checks = Vec::new();

        e.pump(settle / 2);
        memory.push(mem_row(
            "idle",
            &e.mem_median("idle: MusicKit configured, not playing (hidden)", samples, interval)?,
        ));

        let playback = start_playback(e, &queue)?;
        e.pump(settle);
        checks.push(measure_progress(e, "playing hidden", window)?);
        memory.push(mem_row("playing_hidden", &e.mem_median("playing, hidden", samples, interval)?));

        if visible_phase {
            e.show_window(true)?;
            e.set_webview_visible(true)?;
            e.pump(settle);
            checks.push(measure_progress(e, "playing visible", window)?);
            memory.push(mem_row(
                "playing_visible",
                &e.mem_median("playing, window + WebView visible", samples, interval)?,
            ));
            e.set_webview_visible(false)?;
            e.show_window(false)?;
            e.pump(settle);
            checks.push(measure_progress(e, "playing hidden again", window)?);
            memory.push(mem_row("playing_hidden_again", &e.mem_median("playing, hidden again", samples, interval)?));
        }
        if low_phase {
            e.memory_low(true)?;
            e.pump(settle);
            checks.push(measure_progress(e, "playing hidden, memory target Low", window)?);
            memory.push(mem_row(
                "playing_low",
                &e.mem_median("playing, hidden, MemoryUsageTargetLevel=Low", samples, interval)?,
            ));
        }
        let st = status(e)?;
        let eme = e.call("eme", json!({}), Duration::from_secs(10))?;
        let mse = e.call("mse", json!({}), Duration::from_secs(10))?;
        e.call("pause", json!({}), Duration::from_secs(10))?;
        e.pump(settle);
        let paused_label = if low_phase { "paused, hidden, Low" } else { "paused, hidden" };
        memory.push(mem_row("paused", &e.mem_median(paused_label, samples, interval)?));

        let playback_ok = checks.iter().all(|c| c["ok"] == true);
        let key = eme["activeKeySystem"].clone();
        Ok(json!({
            "scenario": "play",
            "label": label,
            "browser_args": browser_args,
            "environment": sysinfo::environment(),
            "webview2_version": version,
            "musickit": {
                "version": init["version"],
                "signed_in": init["isAuthorized"],
                "storefront": init["storefrontId"],
                "bitrate_setting": init["bitrate"],
                "playback_bitrates": init["playbackBitrates"],
            },
            "playback": playback,
            "checks": checks,
            "playback_ok": playback_ok,
            "drm": { "active_key_system": key, "policy": eme["policy"], "log": eme["log"] },
            "drm_ok": playback_ok && key.is_string(),
            "codec_evidence": { "source_buffers": mse, "bitrate_reported_by_musickit": st["bitrate"] },
            "now_playing_traits": st["nowPlaying"]["audioTraits"],
            "memory": memory,
            "events": event_log(e),
        }))
    })?;
    write_result(&out_name, &result, &play_md(&result))?;
    if result["playback_ok"] != true {
        return Err("playback did not progress in every phase (see the checks)".to_string());
    }
    Ok(())
}

fn play_md(v: &Value) -> String {
    let mut md = md_header(&format!("Engine playback and memory: {}", txt(&v["label"])), v);
    let m = &v["musickit"];
    let sb = &v["codec_evidence"]["source_buffers"];
    let codec = sb
        .as_array()
        .map(|list| {
            list.iter()
                .map(|b| format!("`{}` ≈ {} kbps", txt(&b["mime"]), txt(&b["approxKbps"])))
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_else(|| "n/a".into());
    md += &format!(
        "- MusicKit {} (signed in: {}), storefront {}, bitrate setting {}\n- Played {} `{}`; time from setQueue to playing: {} ms\n- DRM key system in use: {}\n- Declared codec per MSE source buffer (bytes appended / seconds buffered, includes container overhead): {}\n- Audio traits of the item: {}\n\n",
        txt(&m["version"]),
        txt(&m["signed_in"]),
        txt(&m["storefront"]),
        txt(&m["bitrate_setting"]),
        txt(&v["playback"]["queue"]["kind"]),
        txt(&v["playback"]["queue"]["id"]),
        txt(&v["playback"]["time_to_playing_ms"]),
        txt(&v["drm"]["active_key_system"]),
        codec,
        txt(&v["now_playing_traits"]),
    );
    md += "## Playback checks\n\n";
    let rows: Vec<Vec<String>> = v["checks"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| {
                    vec![
                        txt(&c["label"]),
                        yes(&c["ok"]).to_string(),
                        format!("+{} s in {} s", txt(&c["advanced_s"]), txt(&c["wall_s"])),
                        txt(&c["state"]),
                        txt(&c["visibility"]),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    md += &md_table(&["Phase", "Progressing", "Playback time", "State", "document.visibilityState"], &rows);
    md += "\n## Memory (private working set, MB; median of the samples)\n\n";
    md += &mem_table(v["memory"].as_array().map(Vec::as_slice).unwrap_or(&[]));
    md += &format!("\n{MEM_NOTE}\n");
    md
}

// ---------------------------------------------------------------------------
// memexp: browser-argument experiments, one child process per run
// ---------------------------------------------------------------------------

fn summarize_play(v: &Value) -> Value {
    let row = |key: &str| -> Value {
        v["memory"].as_array().and_then(|rows| rows.iter().find(|r| r["key"] == key)).cloned().unwrap_or(Value::Null)
    };
    json!({
        "playback_ok": v["playback_ok"],
        "drm_ok": v["drm_ok"],
        "active_key_system": v["drm"]["active_key_system"],
        "idle_engine_mb": row("idle")["engine_private_ws_mb"],
        "playing_engine_mb": row("playing_hidden")["engine_private_ws_mb"],
        "low_engine_mb": row("playing_low")["engine_private_ws_mb"],
        "paused_engine_mb": row("paused")["engine_private_ws_mb"],
        "playing_processes": row("playing_hidden")["process_count"],
        "playing_roles": row("playing_hidden")["by_role"],
        "host_playing_mb": row("playing_hidden")["host_private_ws_mb"],
        "time_to_playing_ms": v["playback"]["time_to_playing_ms"],
        "startup": v["host_startup"],
    })
}

fn memexp(args: &Args) -> Res<()> {
    let only: Vec<String> = args.values("only").into_iter().map(str::to_string).collect();
    let repeat = args.get("repeat", 1usize).max(1);
    let pass = passthrough(args);
    // (name, args, risky, note)
    let mut plan: Vec<(String, String, bool, String)> =
        vec![("baseline".into(), String::new(), false, "no extra arguments".into())];
    for x in browser_args::EXPERIMENTS {
        if only.is_empty() || only.iter().any(|o| o == x.name) {
            plan.push((x.name.into(), x.args.into(), x.risky, x.note.into()));
        }
    }
    plan.push(("baseline-end".into(), String::new(), false, "baseline again: run-to-run noise".into()));

    let mut runs: Vec<Value> = Vec::new();
    let child_run = |idx: usize, name: &str, bargs: &str, risky: bool, note: &str, runs: &mut Vec<Value>| -> Res<()> {
        for r in 0..repeat {
            let suffix = if repeat > 1 { format!("-r{r}") } else { String::new() };
            let out = format!("engine-memexp-{idx:02}-{name}{suffix}");
            let mut c = vec![
                "play".to_string(),
                "--quick".into(),
                "--no-visible".into(),
                format!("--browser-args={bargs}"),
                format!("--out={out}"),
                format!("--label={name}"),
            ];
            c.extend(pass.iter().cloned());
            let exit_ok = run_child(&c)?;
            let summary = results::read_json(&out).map(|v| summarize_play(&v)).unwrap_or(Value::Null);
            runs.push(json!({
                "config": name, "browser_args": bargs, "risky": risky, "note": note,
                "repeat": r, "exit_ok": exit_ok, "result_file": out, "summary": summary,
            }));
        }
        Ok(())
    };
    for (i, (name, bargs, risky, note)) in plan.iter().enumerate() {
        child_run(i, name, bargs, *risky, note, &mut runs)?;
    }

    let metric = |runs: &[Value], name: &str, field: &str| -> Option<f64> {
        let mut vals: Vec<f64> =
            runs.iter().filter(|r| r["config"] == name).filter_map(|r| r["summary"][field].as_f64()).collect();
        median(&mut vals)
    };
    let all_ok = |runs: &[Value], name: &str| -> bool {
        let mut it = runs.iter().filter(|r| r["config"] == name).peekable();
        it.peek().is_some()
            && it.all(|r| r["exit_ok"] == true && r["summary"]["playback_ok"] == true && r["summary"]["drm_ok"] == true)
    };
    let mean2 = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => Some((a + b) / 2.0),
        (a, b) => a.or(b),
    };
    let b_play =
        mean2(metric(&runs, "baseline", "playing_engine_mb"), metric(&runs, "baseline-end", "playing_engine_mb"));
    let b_low = mean2(metric(&runs, "baseline", "low_engine_mb"), metric(&runs, "baseline-end", "low_engine_mb"));
    let b_idle = mean2(metric(&runs, "baseline", "idle_engine_mb"), metric(&runs, "baseline-end", "idle_engine_mb"));
    let noise =
        match (metric(&runs, "baseline", "playing_engine_mb"), metric(&runs, "baseline-end", "playing_engine_mb")) {
            (Some(a), Some(b)) => (a - b).abs(),
            _ => 0.0,
        };
    let threshold = noise.max(2.0);

    let mut table = Vec::new();
    let mut winners: Vec<String> = Vec::new();
    for (name, bargs, risky, note) in &plan {
        let playing = metric(&runs, name, "playing_engine_mb");
        let low = metric(&runs, name, "low_engine_mb");
        let idle = metric(&runs, name, "idle_engine_mb");
        let ok = all_ok(&runs, name);
        let delta = playing.zip(b_play).map(|(p, b)| p - b);
        let delta_low = low.zip(b_low).map(|(p, b)| p - b);
        let saves = delta.is_some_and(|d| d <= -threshold);
        let verdict = if name.starts_with("baseline") {
            "reference".to_string()
        } else if !ok {
            "breaks playback or DRM: reject".to_string()
        } else if saves && *risky {
            format!("saves memory but risky ({note})")
        } else if saves {
            winners.push(bargs.clone());
            "keep".to_string()
        } else {
            "no gain beyond noise: drop".to_string()
        };
        let key = runs
            .iter()
            .find(|r| r["config"] == name.as_str())
            .map(|r| r["summary"]["active_key_system"].clone())
            .unwrap_or(Value::Null);
        let procs = runs
            .iter()
            .find(|r| r["config"] == name.as_str())
            .map(|r| r["summary"]["playing_processes"].clone())
            .unwrap_or(Value::Null);
        table.push(json!({
            "config": name, "browser_args": bargs, "ok": ok, "key_system": key, "processes_playing": procs,
            "idle_mb": idle, "playing_mb": playing, "delta_playing_mb": delta.map(round1),
            "low_mb": low, "delta_low_mb": delta_low.map(round1), "verdict": verdict, "note": note,
        }));
    }

    let mut combined = Value::Null;
    let mut recommended = String::new();
    if !winners.is_empty() && !args.flag("no-combined") {
        let parts: Vec<&str> = winners.iter().map(String::as_str).collect();
        let merged = browser_args::merge(&parts);
        child_run(plan.len(), "combined", &merged, false, "all winners together", &mut runs)?;
        let playing = metric(&runs, "combined", "playing_engine_mb");
        let low = metric(&runs, "combined", "low_engine_mb");
        let ok = all_ok(&runs, "combined");
        let delta = playing.zip(b_play).map(|(p, b)| p - b);
        if ok && delta.is_some_and(|d| d <= -threshold) {
            recommended = merged.clone();
        }
        combined = json!({
            "browser_args": merged, "ok": ok, "playing_mb": playing, "low_mb": low,
            "delta_playing_mb": delta.map(round1),
            "delta_low_mb": low.zip(b_low).map(|(p, b)| round1(p - b)),
        });
    }
    if recommended.is_empty() {
        // Fall back to the single best winner, if any.
        recommended = table
            .iter()
            .filter(|r| r["verdict"] == "keep")
            .min_by(|a, b| {
                a["delta_playing_mb"].as_f64().unwrap_or(0.0).total_cmp(&b["delta_playing_mb"].as_f64().unwrap_or(0.0))
            })
            .map(|r| txt(&r["browser_args"]))
            .unwrap_or_default();
    }

    let result = json!({
        "scenario": "memexp",
        "environment": sysinfo::environment(),
        "repeat": repeat,
        "baseline": { "idle_mb": b_idle, "playing_mb": b_play, "low_mb": b_low, "noise_mb": round1(noise), "threshold_mb": round1(threshold) },
        "configs": table,
        "combined": combined,
        "recommended_browser_args": recommended,
        "runs": runs,
    });
    let mut md = format!(
        "# Engine browser-argument experiments\n\n- Measured: {} on {}\n- Each row is a separate `play --quick --no-visible` run (fresh browser process). Memory = engine private working set (all WebView2 processes), median of the samples.\n- Baseline playing hidden: {} MB (Low: {} MB); run-to-run noise {} MB, so a config must save more than {} MB to count.\n\n",
        txt(&result["environment"]["measured_at"]),
        txt(&result["environment"]["os"]),
        mbs(&result["baseline"]["playing_mb"]),
        mbs(&result["baseline"]["low_mb"]),
        txt(&result["baseline"]["noise_mb"]),
        txt(&result["baseline"]["threshold_mb"]),
    );
    let rows: Vec<Vec<String>> = table
        .iter()
        .map(|r| {
            vec![
                txt(&r["config"]),
                format!("`{}`", txt(&r["browser_args"])),
                yes(&r["ok"]).into(),
                txt(&r["key_system"]),
                txt(&r["processes_playing"]),
                mbs(&r["idle_mb"]),
                mbs(&r["playing_mb"]),
                mbs(&r["delta_playing_mb"]),
                mbs(&r["low_mb"]),
                mbs(&r["delta_low_mb"]),
                txt(&r["verdict"]),
            ]
        })
        .collect();
    md += &md_table(
        &[
            "Config",
            "Arguments",
            "DRM playback OK",
            "Key system",
            "Procs",
            "Idle",
            "Playing hidden",
            "Δ",
            "Playing + Low",
            "Δ Low",
            "Verdict",
        ],
        &rows,
    );
    if !combined.is_null() {
        md += &format!(
            "\nCombined `{}`: OK {}, playing hidden {} MB (Δ {}), with Low {} MB (Δ {}).\n",
            txt(&combined["browser_args"]),
            yes(&combined["ok"]),
            mbs(&combined["playing_mb"]),
            mbs(&combined["delta_playing_mb"]),
            mbs(&combined["low_mb"]),
            mbs(&combined["delta_low_mb"]),
        );
    }
    md += &format!(
        "\nRecommended engine arguments: `{}`\n",
        if recommended.is_empty() { "(none: keep the defaults)" } else { &recommended }
    );
    write_result("engine-memexp", &result, &md)
}

// ---------------------------------------------------------------------------
// soak: 60+ minutes hidden
// ---------------------------------------------------------------------------

fn soak(args: &Args) -> Res<()> {
    let s = setup(args, "Tempo spike engine (soak)")?;
    let dev = engine_dev_token()?;
    let queue = queue_args(args, &["station", "playlist", "album", "song"])?;
    let minutes = args.get("minutes", 65u64).max(1);
    let low_after = Duration::from_secs(args.get("low-after", 60u64));
    let (key_system, mem_report) = (s.key_system.clone(), s.mem_report);
    println!("Soak: {minutes} minutes hidden. Leave the PC awake (no sleep) and do not touch the engine.");
    let result = host::run(s.opts, move |e| {
        e.mem_report = mem_report;
        wait_ready(e)?;
        let (_, version) = e.browser_info()?;
        start_musickit(e, &dev, &key_system, true)?;
        if queue["kind"] != "station" {
            let _ = e.call("repeat", json!({ "mode": "all" }), Duration::from_secs(10));
        }
        let playback = start_playback(e, &queue)?;
        let start = Instant::now();
        let mut last = status(e)?;
        let mut tracks: BTreeSet<String> = BTreeSet::new();
        if let Some(id) = last["nowPlaying"]["id"].as_str() {
            tracks.insert(id.to_string());
        }
        let (mut rows, mut stalls, mut not_playing, mut failures) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut low_set = false;
        for minute in 1..=minutes {
            let target = Duration::from_secs(minute * 60);
            while start.elapsed() < target {
                e.pump((target - start.elapsed()).min(Duration::from_secs(5)));
                if !low_set && start.elapsed() >= low_after {
                    e.memory_low(true)?;
                    low_set = true;
                }
            }
            for ev in e.take_where(|ev| matches!(ev, Evt::ProcessFailed { .. })) {
                failures.push(json!({ "minute": minute, "event": ev.to_json() }));
            }
            e.clear_backlog();
            let now = match status(e) {
                Ok(v) => v,
                Err(err) => {
                    failures.push(json!({ "minute": minute, "status_error": err }));
                    continue;
                }
            };
            let advanced = now["time"].as_f64().unwrap_or(0.0) - last["time"].as_f64().unwrap_or(0.0);
            let changed = now["nowPlaying"]["id"] != last["nowPlaying"]["id"];
            let state = now["stateName"].as_str().unwrap_or("?").to_string();
            let playing = state.eq_ignore_ascii_case("playing");
            if let Some(id) = now["nowPlaying"]["id"].as_str() {
                tracks.insert(id.to_string());
            }
            if !playing {
                not_playing.push(json!({ "minute": minute, "state": state }));
            } else if !changed && advanced < 30.0 {
                stalls.push(json!({ "minute": minute, "advanced_s": round1(advanced) }));
            }
            let snap = e.mem_snapshot(&format!("soak minute {minute}"))?;
            let engine = engine_private_ws(&snap).map(mib);
            let host_mb = snap.private_ws_of("host").map(mib);
            println!(
                "  [{minute:>3}/{minutes} min] {state}, +{advanced:.0} s{}, engine {} MB, host {} MB, {} processes",
                if changed { ", next track" } else { "" },
                engine.map(|x| format!("{x:.1}")).unwrap_or_else(|| "n/a".into()),
                host_mb.map(|x| format!("{x:.1}")).unwrap_or_else(|| "n/a".into()),
                snap.procs.len()
            );
            rows.push(json!({
                "minute": minute, "state": state, "advanced_s": round1(advanced), "track_changed": changed,
                "visibility": now["visibility"], "memory_low": low_set,
                "engine_private_ws_mb": engine, "host_private_ws_mb": host_mb,
                "total_private_ws_mb": snap.total_private_ws().map(mib), "process_count": snap.procs.len(),
            }));
            last = now;
        }
        let engine_series: Vec<f64> = rows
            .iter()
            .filter(|r| r["memory_low"] == true)
            .filter_map(|r| r["engine_private_ws_mb"].as_f64())
            .collect();
        let first = engine_series.first().copied();
        let lastv = engine_series.last().copied();
        let max = engine_series.iter().copied().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x))));
        let ok = stalls.is_empty() && not_playing.is_empty() && failures.is_empty() && minutes >= 60;
        let errors = e.logged(&["error"]);
        let media_waits = e.logged(&["media"]).iter().filter(|l| l["event"]["data"]["event"] == "waiting").count();
        Ok(json!({
            "scenario": "soak",
            "environment": sysinfo::environment(),
            "webview2_version": version,
            "minutes": minutes,
            "playback": playback,
            "ok": ok,
            "short_run": minutes < 60,
            "distinct_tracks": tracks.len(),
            "stalls": stalls,
            "not_playing": not_playing,
            "process_failures": failures,
            "page_errors": errors.len(),
            "page_errors_first": errors.into_iter().take(20).collect::<Vec<_>>(),
            "media_waiting_events": media_waits,
            "engine_mb_low": { "first": first, "last": lastv, "max": max, "growth": first.zip(lastv).map(|(a, b)| round1(b - a)) },
            "per_minute": rows,
        }))
    })?;
    let mut md = md_header("Engine soak (hidden playback)", &result);
    md += &format!(
        "- Duration: {} min; played: {} `{}`; distinct tracks: {}\n- Result: {}\n- Stalls (playing but < 30 s progress per minute): {}; minutes not playing: {}; WebView2 process failures: {}; page errors: {}; media `waiting` events: {}\n- Engine private WS with memory target Low: first {} MB, last {} MB, max {} MB, growth {} MB\n\n",
        txt(&result["minutes"]),
        txt(&result["playback"]["queue"]["kind"]),
        txt(&result["playback"]["queue"]["id"]),
        txt(&result["distinct_tracks"]),
        if result["ok"] == true {
            "PASS"
        } else if result["short_run"] == true {
            "short run (< 60 min), not conclusive"
        } else {
            "FAIL"
        },
        result["stalls"].as_array().map_or(0, Vec::len),
        result["not_playing"].as_array().map_or(0, Vec::len),
        result["process_failures"].as_array().map_or(0, Vec::len),
        txt(&result["page_errors"]),
        txt(&result["media_waiting_events"]),
        mbs(&result["engine_mb_low"]["first"]),
        mbs(&result["engine_mb_low"]["last"]),
        mbs(&result["engine_mb_low"]["max"]),
        mbs(&result["engine_mb_low"]["growth"]),
    );
    let all_rows = result["per_minute"].as_array().cloned().unwrap_or_default();
    let n = all_rows.len();
    let rows: Vec<Vec<String>> = all_rows
        .iter()
        .enumerate()
        .filter(|(i, _)| *i == 0 || (i + 1) % 5 == 0 || *i + 1 == n)
        .map(|(_, r)| {
            vec![
                txt(&r["minute"]),
                txt(&r["state"]),
                txt(&r["advanced_s"]),
                txt(&r["visibility"]),
                mbs(&r["engine_private_ws_mb"]),
                mbs(&r["host_private_ws_mb"]),
                txt(&r["process_count"]),
            ]
        })
        .collect();
    md += &md_table(&["Minute", "State", "Progress (s)", "Visibility", "Engine MB", "Host MB", "Procs"], &rows);
    write_result("engine-soak", &result, &md)?;
    if result["ok"] != true {
        return Err("soak did not pass (see results/engine-soak.md)".to_string());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// webaudio: EQ + analyser on the DRM stream
// ---------------------------------------------------------------------------

fn webaudio(args: &Args) -> Res<()> {
    let s = setup(args, "Tempo spike engine (webaudio)")?;
    let dev = engine_dev_token()?;
    let queue = queue_args(args, &["album", "playlist", "song", "station"])?;
    let (key_system, mem_report) = (s.key_system.clone(), s.mem_report);
    let result = host::run(s.opts, move |e| {
        e.mem_report = mem_report;
        wait_ready(e)?;
        let (_, version) = e.browser_info()?;
        start_musickit(e, &dev, &key_system, true)?;
        let playback = start_playback(e, &queue)?;
        e.pump(Duration::from_secs(8));
        let before = e.mem_median("playing hidden, no Web Audio", 3, Duration::from_secs(1))?;
        let short = Duration::from_secs(10);
        let long = Duration::from_secs(30);

        // Positive control: unencrypted generated tone, same kind of graph.
        let control = e.call("clearToneTest", json!({}), long)?;

        let attach = e.call("webaudioAttach", json!({}), long)?;
        e.pump(Duration::from_secs(2));
        let heard_routed =
            prompt::yes_no("Music now goes through the Web Audio graph (EQ flat). Is it still playing normally?");
        let flat = e.call("analyserStats", json!({ "ms": 3000 }), long)?;

        println!("\n>>> Listen: for the next 6 seconds the music should sound muffled (low-pass at 300 Hz).");
        e.call("eqTestFilter", json!({ "on": true, "freq": 300 }), short)?;
        let lowpass = e.call("analyserStats", json!({ "ms": 6000 }), long)?;
        e.call("eqTestFilter", json!({ "on": false }), short)?;
        let heard_lowpass = prompt::yes_no("Did the music sound muffled for a few seconds and then return to normal?");

        println!("\n>>> Listen: for the next 6 seconds the bass is boosted (up to +12 dB, preamp -6 dB).");
        e.call("eqSet", json!({ "gains": [12, 10, 6, 0, 0, 0, 0, 0, 0, 0], "preampDb": -6 }), short)?;
        let boosted = e.call("analyserStats", json!({ "ms": 6000 }), long)?;
        e.call("eqSet", json!({ "gains": vec![0; 10], "preampDb": 0 }), short)?;
        let heard_bass = prompt::yes_no("Did the bass get clearly stronger for a few seconds?");

        // FFT frames to Rust at a capped rate (visualizer feed).
        let _ = e.take_events("fft");
        let t = Instant::now();
        e.call("analyserStream", json!({ "fps": 30, "bins": 64, "seconds": 5 }), short)?;
        let done = e.wait_event("fftDone", Duration::from_secs(20))?;
        let wall = t.elapsed().as_secs_f64();
        let frames = e.take_events("fft");
        let nonzero = frames
            .iter()
            .filter(|f| f["bins"].as_array().is_some_and(|b| b.iter().any(|x| x.as_u64().unwrap_or(0) > 0)))
            .count();
        let avg_bytes = frames.iter().map(|f| f.to_string().len()).sum::<usize>() / frames.len().max(1);

        let after = e.mem_median("playing hidden, Web Audio EQ + analyser", 3, Duration::from_secs(1))?;
        let progress = measure_progress(e, "playing after routing", Duration::from_secs(10))?;

        let frac = |v: &Value| v["nonZeroFraction"].as_f64().unwrap_or(0.0);
        let drm_nonzero = frac(&flat) >= 0.5 && flat["maxAbs"].as_f64().unwrap_or(0.0) > 0.001;
        let control_ok = frac(&control["stats"]) >= 0.5;
        let filter_effect = match (flat["hfShare"].as_f64(), lowpass["hfShare"].as_f64()) {
            (Some(a), Some(b)) if a > 0.0 => Some(b < a * 0.3),
            _ => None,
        };
        let usable =
            drm_nonzero && filter_effect == Some(true) && heard_routed != Some(false) && heard_lowpass != Some(false);
        let engine_delta =
            engine_private_ws(&after).zip(engine_private_ws(&before)).map(|(a, b)| round1(mib(a) - mib(b)));
        Ok(json!({
            "scenario": "webaudio",
            "environment": sysinfo::environment(),
            "webview2_version": version,
            "playback": playback,
            "positive_control": control,
            "positive_control_ok": control_ok,
            "attach": attach,
            "analyser_flat": flat,
            "analyser_lowpass_300hz": lowpass,
            "analyser_bass_boost": boosted,
            "drm_analyser_nonzero": drm_nonzero,
            "filter_changes_signal": filter_effect,
            "heard_after_routing": heard_routed,
            "heard_lowpass": heard_lowpass,
            "heard_bass_boost": heard_bass,
            "fft": {
                "requested_fps": 30, "bins": 64, "frames": frames.len(), "page_frames": done["frames"],
                "wall_s": round1(wall), "delivered_fps": round1(frames.len() as f64 / wall.max(0.001)),
                "nonzero_frames": nonzero, "avg_message_bytes": avg_bytes,
            },
            "playback_after": progress,
            "memory": [mem_row("before", &before), mem_row("after", &after)],
            "engine_delta_mb": engine_delta,
            "eq_and_visualizer_usable": usable,
            "events": event_log(e),
        }))
    })?;
    let mut md = md_header("Web Audio on the MusicKit (DRM) stream", &result);
    md += &format!(
        "- Positive control (unencrypted tone through an analyser): {}\n- Analyser sees the DRM stream (non-zero samples): {} (non-zero fraction {}, peak {})\n- Low-pass 300 Hz changes the analysed signal (share of power above 2 kHz {} → {}): {}\n- Still audible after routing: {}; low-pass audible: {}; bass boost audible: {}\n- FFT feed: {} frames in {} s ({} fps delivered of 30 requested, {} non-zero, ~{} bytes per message)\n- Playback after routing: {}\n- Engine memory: {} MB before, {} MB with the graph (Δ {} MB)\n\n**EQ and visualizer usable in Built-in Mode: {}**\n",
        yes(&result["positive_control_ok"]),
        yes(&result["drm_analyser_nonzero"]),
        txt(&result["analyser_flat"]["nonZeroFraction"]),
        txt(&result["analyser_flat"]["maxAbs"]),
        txt(&result["analyser_flat"]["hfShare"]),
        txt(&result["analyser_lowpass_300hz"]["hfShare"]),
        yes(&result["filter_changes_signal"]),
        yes(&result["heard_after_routing"]),
        yes(&result["heard_lowpass"]),
        yes(&result["heard_bass_boost"]),
        txt(&result["fft"]["frames"]),
        txt(&result["fft"]["wall_s"]),
        txt(&result["fft"]["delivered_fps"]),
        txt(&result["fft"]["nonzero_frames"]),
        txt(&result["fft"]["avg_message_bytes"]),
        yes(&result["playback_after"]["ok"]),
        mbs(&result["memory"][0]["engine_private_ws_mb"]),
        mbs(&result["memory"][1]["engine_private_ws_mb"]),
        mbs(&result["engine_delta_mb"]),
        yes(&result["eq_and_visualizer_usable"]),
    );
    write_result("engine-webaudio", &result, &md)
}

// ---------------------------------------------------------------------------
// sink: output device selection
// ---------------------------------------------------------------------------

fn sink(args: &Args) -> Res<()> {
    let s = setup(args, "Tempo spike engine (sink)")?;
    let dev = engine_dev_token()?;
    let queue = queue_args(args, &["album", "playlist", "song", "station"])?;
    let with_webaudio = args.flag("with-webaudio");
    let (key_system, mem_report) = (s.key_system.clone(), s.mem_report);
    let result = host::run(s.opts, move |e| {
        e.mem_report = mem_report;
        wait_ready(e)?;
        let (_, version) = e.browser_info()?;
        start_musickit(e, &dev, &key_system, true)?;
        start_playback(e, &queue)?;
        e.pump(Duration::from_secs(5));
        let t = Duration::from_secs(10);

        let summarize = |list: &Value| -> Value {
            let items = list.as_array().cloned().unwrap_or_default();
            json!({
                "count": items.len(),
                "labels_present": items.iter().filter(|d| d["label"].as_str().is_some_and(|l| !l.is_empty())).count(),
                "ids": items.iter().map(|d| {
                    let id = d["deviceId"].as_str().unwrap_or("");
                    if id == "default" || id == "communications" || id.is_empty() { id.to_string() } else { "<hashed id>".to_string() }
                }).collect::<Vec<_>>(),
            })
        };
        let before = e.call("sinkList", json!({}), t)?;
        let permission = e.set_permission(COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, Some(true));
        let after = e.call("sinkList", json!({}), t)?;
        println!("\nAudio outputs visible to the engine (labels are not written to results):");
        for d in after.as_array().cloned().unwrap_or_default() {
            println!(
                "  - {} [{}]",
                txt(&d["label"]),
                if d["deviceId"].as_str().is_some_and(|i| i.len() > 20) {
                    "hashed id"
                } else {
                    d["deviceId"].as_str().unwrap_or("")
                }
            );
        }
        let target = after.as_array().and_then(|list| {
            list.iter()
                .find(|d| {
                    d["deviceId"].as_str().is_some_and(|id| !id.is_empty() && id != "default" && id != "communications")
                })
                .cloned()
        });

        let switch_test = |e: &mut Engine, which: &str| -> Res<Value> {
            let Some(dev) = target.clone() else {
                return Ok(json!({ "skipped": "only the default output is available" }));
            };
            let label = txt(&dev["label"]);
            let id = txt(&dev["deviceId"]);
            println!(
                "\n>>> Listen: audio ({which}) moves to \"{label}\" for 8 seconds, then back to the default output."
            );
            let set = e.call("sinkSet", json!({ "deviceId": id, "target": which }), t);
            let st = status(e)?;
            let applied = if which == "element" {
                st["media"]["sinkId"] == json!(id)
            } else {
                set.as_ref().is_ok_and(|v| v["sinkId"] == json!(id))
            };
            let progress =
                measure_progress(e, &format!("playing on the chosen device ({which})"), Duration::from_secs(8))?;
            let restore = e.call("sinkSet", json!({ "deviceId": "", "target": which }), t);
            let heard = prompt::yes_no(&format!("Did the audio move to \"{label}\" and come back?"));
            Ok(json!({
                "set_ok": set.is_ok(), "set_error": set.err(), "sink_applied": applied,
                "playback_ok": progress["ok"], "restore_ok": restore.is_ok(), "heard_on_device": heard,
            }))
        };
        let element = switch_test(e, "element")?;
        let context = if with_webaudio {
            let attach = e.call("webaudioAttach", json!({}), Duration::from_secs(30))?;
            let r = switch_test(e, "context")?;
            json!({ "attach": attach, "result": r })
        } else {
            Value::Null
        };
        let reset = e.set_permission(COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, None);
        let revoked = e.call("sinkList", json!({}), t)?;
        Ok(json!({
            "scenario": "sink",
            "environment": sysinfo::environment(),
            "webview2_version": version,
            "without_permission": summarize(&before),
            "microphone_permission_set": permission.is_ok(),
            "microphone_permission_error": permission.err(),
            "with_permission": summarize(&after),
            "element_switch": element,
            "context_switch": context,
            "permission_reset_ok": reset.is_ok(),
            "after_reset": summarize(&revoked),
            "events": event_log(e),
        }))
    })?;
    let md = format!(
        "{}\n- Outputs listed without permission: {} ({} with labels)\n- After granting the microphone permission to the engine origin (profile-level, no prompt, no capture): {} ({} with labels)\n- setSinkId on the media element: accepted {}, applied {}, playback continued {}, heard on device {}\n- setSinkId on the AudioContext (Web Audio routing): {}\n- After resetting the permission: {} outputs ({} with labels)\n",
        md_header("Output device selection", &result),
        txt(&result["without_permission"]["count"]),
        txt(&result["without_permission"]["labels_present"]),
        txt(&result["with_permission"]["count"]),
        txt(&result["with_permission"]["labels_present"]),
        yes(&result["element_switch"]["set_ok"]),
        yes(&result["element_switch"]["sink_applied"]),
        yes(&result["element_switch"]["playback_ok"]),
        yes(&result["element_switch"]["heard_on_device"]),
        if result["context_switch"].is_null() {
            "not tested (pass --with-webaudio)".to_string()
        } else {
            result["context_switch"]["result"].to_string()
        },
        txt(&result["after_reset"]["count"]),
        txt(&result["after_reset"]["labels_present"]),
    );
    write_result("engine-sink", &result, &md)
}

// ---------------------------------------------------------------------------
// smtc: WebView2's own media session vs ours
// ---------------------------------------------------------------------------

struct FlyoutEntry {
    app: String,
    is_ours: bool,
    matches_track: bool,
    status: String,
}

fn flyout(title: &str) -> Res<Vec<FlyoutEntry>> {
    let list = spike_common::win::media_sessions().ctx("GlobalSystemMediaTransportControlsSessionManager")?;
    Ok(list
        .into_iter()
        .map(|s| FlyoutEntry {
            app: file_name_only(&s.aumid),
            is_ours: s.title.starts_with(smtc::TITLE_PREFIX),
            matches_track: !title.is_empty() && s.title.contains(title),
            status: s.status,
        })
        .collect())
}

fn flyout_json(list: &[FlyoutEntry]) -> Value {
    let relevant: Vec<Value> = list
        .iter()
        .filter(|s| s.is_ours || s.matches_track)
        .map(|s| json!({ "app": s.app, "ours": s.is_ours, "status": s.status }))
        .collect();
    json!({
        "total_sessions": list.len(),
        "sessions_for_our_track": relevant,
        "webview2_session": list.iter().any(|s| s.matches_track && !s.is_ours),
        "own_session": list.iter().any(|s| s.is_ours),
    })
}

/// Poll the flyout until `done` or timeout (sessions appear asynchronously).
fn poll_flyout(title: &str, timeout: Duration, done: impl Fn(&[FlyoutEntry]) -> bool) -> Res<Vec<FlyoutEntry>> {
    let t = Instant::now();
    loop {
        let list = flyout(title)?;
        if done(&list) || t.elapsed() >= timeout {
            return Ok(list);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn smtc_child(args: &Args) -> Res<()> {
    let s = setup(args, "Tempo spike engine (smtc)")?;
    let dev = engine_dev_token()?;
    let queue = queue_args(args, &["album", "playlist", "song", "station"])?;
    let variant = args.string("variant", "default");
    let publish_own = args.flag("publish-own");
    let out_name = args.string("out", &format!("engine-smtc-{variant}"));
    let (key_system, mem_report) = (s.key_system.clone(), s.mem_report);
    let result = host::run(s.opts, move |e| {
        e.mem_report = mem_report;
        wait_ready(e)?;
        let (_, version) = e.browser_info()?;
        start_musickit(e, &dev, &key_system, false)?;
        start_playback(e, &queue)?;
        e.pump(Duration::from_secs(5));
        let st = status(e)?;
        let title = st["nowPlaying"]["title"].as_str().unwrap_or("").to_string();
        let artist = st["nowPlaying"]["artist"].as_str().unwrap_or("").to_string();
        let page_session = e.call("mediaSession", json!({}), Duration::from_secs(10))?;
        let sessions = poll_flyout(&title, Duration::from_secs(10), |l| l.iter().any(|s| s.matches_track))?;
        let mut out = json!({
            "scenario": "smtc",
            "variant": variant,
            "environment": sysinfo::environment(),
            "webview2_version": version,
            "page_media_session": { "supported": page_session["supported"], "handlers": page_session["handlers"], "metadata_set": page_session["title"].is_string() },
            "flyout_engine_only": flyout_json(&sessions),
        });
        if publish_own {
            e.smtc(SmtcCommand::Publish { title: title.clone(), artist, playing: true })?;
            let with_own = poll_flyout(&title, Duration::from_secs(10), |l| l.iter().any(|s| s.is_ours))?;
            out["flyout_with_own"] = flyout_json(&with_own);
        }
        if prompt::interactive() {
            println!(
                "\n>>> Press the Play/Pause media key on your keyboard (or use the Windows media flyout) within 20 s."
            );
            let t = Instant::now();
            let mut presses = Vec::new();
            while t.elapsed() < Duration::from_secs(20) {
                let remaining = if presses.is_empty() {
                    Duration::from_secs(20).saturating_sub(t.elapsed())
                } else {
                    Duration::from_secs(2)
                };
                match e
                    .wait_for(remaining, |ev| matches!(ev.page_event(), Some(("smtcButton" | "mediaSessionAction", _))))
                {
                    Some(ev) => {
                        if let Some((name, d)) = ev.page_event() {
                            presses.push(json!({ "event": name, "data": d }));
                        }
                    }
                    None => break,
                }
            }
            let state_after = status(e)?["stateName"].clone();
            out["media_key_test"] = json!({ "events": presses, "state_after": state_after });
            if state_after != "playing" {
                let _ = e.call("play", json!({}), Duration::from_secs(10));
            }
        } else {
            out["media_key_test"] = Value::Null;
        }
        if publish_own {
            e.smtc(SmtcCommand::Remove)?;
        }
        out["events"] = event_log(e);
        Ok(out)
    })?;
    let md = format!(
        "{}\n- Variant: {}\n- WebView2 session for the track in the flyout: {}\n- Our own session (published from Rust): {}\n- Media key test: {}\n",
        md_header("Media session (SMTC) check", &result),
        txt(&result["variant"]),
        yes(&result["flyout_engine_only"]["webview2_session"]),
        if result["flyout_with_own"].is_null() {
            "not published".to_string()
        } else {
            result["flyout_with_own"].to_string()
        },
        txt(&result["media_key_test"]),
    );
    write_result(&out_name, &result, &md)
}

fn smtc_parent(args: &Args) -> Res<()> {
    let pass = passthrough(args);
    let variants = [("default", "", false), ("no-hw-media-keys", "--disable-features=HardwareMediaKeyHandling", true)];
    let mut children = Vec::new();
    for (name, bargs, own) in variants {
        let out = format!("engine-smtc-{name}");
        let mut c = vec![
            "smtc".to_string(),
            "--child".into(),
            format!("--variant={name}"),
            format!("--browser-args={bargs}"),
            format!("--out={out}"),
        ];
        if own {
            c.push("--publish-own".into());
        }
        c.extend(pass.iter().cloned());
        let ok = run_child(&c)?;
        children
            .push(json!({ "variant": name, "exit_ok": ok, "result": results::read_json(&out).unwrap_or(Value::Null) }));
    }
    let d = &children[0]["result"];
    let n = &children[1]["result"];
    let wv_default = d["flyout_engine_only"]["webview2_session"].as_bool();
    let wv_with_flag = n["flyout_engine_only"]["webview2_session"].as_bool();
    let own_visible = n["flyout_with_own"]["own_session"].as_bool();
    let entries_with_own = n["flyout_with_own"]["sessions_for_our_track"].as_array().map(Vec::len);
    let recommendation = match (wv_default, wv_with_flag, own_visible, entries_with_own) {
        (Some(true), Some(false), Some(true), Some(1)) => {
            "WebView2 publishes its own session, the flag removes it, and ours then is the only entry: start the engine with --disable-features=HardwareMediaKeyHandling and publish Tempo's own SMTC session from Rust (also needed for Companion-mode-independent controls)"
        }
        (Some(true), Some(true), _, _) => {
            "WebView2 keeps its session even with the flag: in Built-in Mode use WebView2's session (fed by MusicKit's navigator.mediaSession) and do not publish a second one"
        }
        (Some(false), _, Some(true), _) => {
            "WebView2 publishes no session here: publish Tempo's own SMTC session from Rust"
        }
        _ => "inconclusive: see the per-variant results",
    };
    let result = json!({
        "scenario": "smtc",
        "environment": sysinfo::environment(),
        "webview2_session_by_default": wv_default,
        "webview2_session_with_flag": wv_with_flag,
        "own_session_visible": own_visible,
        "entries_for_track_with_own": entries_with_own,
        "recommendation": recommendation,
        "children": children,
    });
    let md = format!(
        "# Media session (SMTC)\n\n- WebView2 publishes a flyout session by default: {}\n- ... with `--disable-features=HardwareMediaKeyHandling`: {}\n- Our Rust-published session visible: {}; flyout entries for the track with ours published: {}\n- Media keys, default: {}\n- Media keys, flag + ours: {}\n\n**Recommendation:** {}\n",
        yes(&json!(wv_default)),
        yes(&json!(wv_with_flag)),
        yes(&json!(own_visible)),
        entries_with_own.map(|n| n.to_string()).unwrap_or_else(|| "n/a".into()),
        txt(&d["media_key_test"]),
        txt(&n["media_key_test"]),
        recommendation,
    );
    write_result("engine-smtc", &result, &md)
}

// ---------------------------------------------------------------------------
// devtools: manual debugging
// ---------------------------------------------------------------------------

fn devtools(args: &Args) -> Res<()> {
    let mut s = setup(args, "Tempo spike engine (DevTools)")?;
    s.opts.show_window = true;
    s.opts.webview_visible = true;
    s.opts.devtools = true;
    let dev = engine_dev_token().ok();
    let key_system = s.key_system.clone();
    let seconds = args.get("seconds", 0u64);
    host::run(s.opts, move |e| {
        wait_ready(e)?;
        e.open_devtools()?;
        if let Some(dev) = dev {
            let init = start_musickit(e, &dev, &key_system, false)?;
            println!("MusicKit {} configured, signed in: {}", txt(&init["version"]), txt(&init["isAuthorized"]));
        }
        if seconds > 0 {
            e.pump(Duration::from_secs(seconds));
        } else {
            prompt::pause(
                "DevTools is open. Page functions are globals, e.g. `await handle('status', {})` in the console. Close with Enter.",
            );
        }
        Ok(json!({}))
    })?;
    Ok(())
}
