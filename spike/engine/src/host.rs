//! Hidden WebView2 host for the engine page.
//!
//! Threading: the main thread is an STA UI thread that owns every WebView2
//! object and runs the Win32 message loop. A scenario runs on a worker
//! thread and drives the engine through [`Engine`], which posts commands to
//! the UI thread (`WM_ENGINE_CMD`) and receives page messages and WebView2
//! events over a channel. This keeps scenarios as straight-line code.

use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::c_void,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use spike_common::{
    Context, Res,
    mem::{self, Snapshot},
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
            Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, GetClientRect, GetMessageW, IDC_ARROW, LoadCursorW, MSG, PostMessageW,
                PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow, TranslateMessage,
                WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
            },
        },
    },
    core::{BOOL, Interface, PCWSTR, PWSTR},
};

use crate::smtc;

/// Virtual host the engine page is served from (https origin, secure context).
pub const ENGINE_HOST: &str = "engine.tempo.example";
pub const ENGINE_ORIGIN: &str = "https://engine.tempo.example";
const WM_ENGINE_CMD: u32 = WM_APP + 1;
const CLASS_NAME: &str = "TempoSpikeEngineHost";

#[derive(Clone, Debug)]
pub struct HostOptions {
    pub browser_args: String,
    pub user_data_dir: PathBuf,
    pub page_dir: PathBuf,
    pub show_window: bool,
    pub webview_visible: bool,
    pub devtools: bool,
    /// Handle `NewWindowRequested` ourselves (spec) instead of letting the
    /// runtime open its default popup window.
    pub handle_popups: bool,
    pub query: String,
    pub title: String,
    pub verbose: bool,
}

/// Commands executed on the UI thread.
pub enum Cmd {
    Post(String),
    SetWebViewVisible(bool),
    ShowWindow(bool),
    MemoryTargetLow(bool),
    ProcessInfos(mpsc::Sender<Res<Vec<(u32, String)>>>),
    BrowserInfo(mpsc::Sender<Res<(u32, String)>>),
    SetPermission {
        kind: COREWEBVIEW2_PERMISSION_KIND,
        state: COREWEBVIEW2_PERMISSION_STATE,
        reply: mpsc::Sender<Res<()>>,
    },
    Smtc(smtc::SmtcCommand, mpsc::Sender<Res<()>>),
    OpenDevTools,
    Quit,
}

/// Events delivered to the scenario thread.
#[derive(Debug, Clone)]
pub enum Evt {
    Page(Value),
    Navigation { ok: bool, status: i32 },
    ProcessFailed { kind: String, exit_code: Option<i32> },
    Popup { phase: String, detail: Value },
    Permission { kind: i32, uri: String, decided: String },
    WindowClosed,
}

impl Evt {
    pub fn to_json(&self) -> Value {
        match self {
            Evt::Page(v) => v.clone(),
            Evt::Navigation { ok, status } => json!({"type": "host", "name": "navigation", "ok": ok, "status": status}),
            Evt::ProcessFailed { kind, exit_code } => {
                json!({"type": "host", "name": "processFailed", "kind": kind, "exit_code": exit_code})
            }
            Evt::Popup { phase, detail } => json!({"type": "host", "name": "popup", "phase": phase, "detail": detail}),
            Evt::Permission { kind, uri, decided } => {
                json!({"type": "host", "name": "permission", "kind": kind, "uri": uri, "decided": decided})
            }
            Evt::WindowClosed => json!({"type": "host", "name": "windowClosed"}),
        }
    }

    /// Page event name (`{"type":"event","name":...}`), if any.
    pub fn page_event(&self) -> Option<(&str, &Value)> {
        match self {
            Evt::Page(v) if v["type"] == "event" => Some((v["name"].as_str().unwrap_or(""), &v["data"])),
            _ => None,
        }
    }
}

struct HostState {
    hwnd: HWND,
    env: ICoreWebView2Environment,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    cmd_rx: mpsc::Receiver<Cmd>,
    evt_tx: mpsc::Sender<Evt>,
    popups: Vec<(HWND, ICoreWebView2Controller)>,
    smtc: Option<smtc::OwnSession>,
}

thread_local! {
    static HOST: RefCell<Option<HostState>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn take_pwstr(p: PWSTR) -> String {
    CoTaskMemPWSTR::from(p).to_string()
}

fn host_of(uri: &str) -> String {
    uri.split("://").nth(1).and_then(|r| r.split(['/', '?', '#']).next()).unwrap_or("").to_string()
}

/// Run a scenario against a freshly created engine. Returns the scenario's
/// JSON result with host startup timings added.
pub fn run<F>(opts: HostOptions, scenario: F) -> Res<Value>
where
    F: FnOnce(&mut Engine) -> Res<Value> + Send + 'static,
{
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok().ctx("CoInitializeEx")?;
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let t0 = Instant::now();
    let scale = unsafe { GetDpiForSystem() } as i32;
    let hwnd = create_window(&opts.title, 460 * scale / 96, 600 * scale / 96)?;
    let env = create_environment(&opts)?;
    let env_ms = t0.elapsed().as_millis() as u64;
    let controller = create_controller(&env, hwnd)?;
    let controller_ms = t0.elapsed().as_millis() as u64;
    let webview = unsafe { controller.CoreWebView2() }.ctx("CoreWebView2")?;
    configure_webview(&webview, &opts)?;
    unsafe {
        controller.SetIsVisible(opts.webview_visible).ctx("SetIsVisible")?;
    }
    resize(hwnd, &controller);

    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (evt_tx, evt_rx) = mpsc::channel::<Evt>();
    register_handlers(&webview, &env, evt_tx.clone(), opts.handle_popups)?;
    preset_permission(&webview, COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, evt_tx.clone());

    HOST.with(|h| {
        *h.borrow_mut() = Some(HostState {
            hwnd,
            env: env.clone(),
            controller: controller.clone(),
            webview: webview.clone(),
            cmd_rx,
            evt_tx: evt_tx.clone(),
            popups: Vec::new(),
            smtc: None,
        })
    });

    let url = format!("{ENGINE_ORIGIN}/engine.html{}", opts.query);
    let url_w = wide(&url);
    unsafe { webview.Navigate(PCWSTR(url_w.as_ptr())) }.ctx("Navigate")?;
    if opts.show_window {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    let browser_pid = {
        let mut pid = 0u32;
        unsafe {
            let _ = webview.BrowserProcessId(&mut pid);
        }
        pid
    };

    let (done_tx, done_rx) = mpsc::channel::<Res<Value>>();
    let hwnd_raw = hwnd.0 as isize;
    let verbose = opts.verbose;
    let worker = std::thread::spawn(move || {
        // Posts Quit even if the scenario panics (debug builds unwind).
        struct QuitGuard(isize, mpsc::Sender<Cmd>);
        impl Drop for QuitGuard {
            fn drop(&mut self) {
                let _ = self.1.send(Cmd::Quit);
                unsafe {
                    let _ = PostMessageW(Some(HWND(self.0 as *mut c_void)), WM_ENGINE_CMD, WPARAM(0), LPARAM(0));
                }
            }
        }
        let _guard = QuitGuard(hwnd_raw, cmd_tx.clone());
        let mut engine = Engine::new(cmd_tx, evt_rx, hwnd_raw, verbose);
        let result = scenario(&mut engine);
        let _ = done_tx.send(result);
    });

    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 == 0 || r.0 == -1 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = worker.join();
    let result = done_rx.try_recv().unwrap_or_else(|_| Err("scenario ended without a result".to_string()));

    teardown();
    drop(webview);
    drop(controller);
    drop(env);
    let browser_exit_ms = wait_for_exit(browser_pid, 15_000);
    unsafe { CoUninitialize() };

    result.map(|mut v| {
        if v.is_object() {
            v["host_startup"] = json!({
                "environment_ms": env_ms,
                "controller_ms": controller_ms,
                "browser_exit_wait_ms": browser_exit_ms,
                "browser_args": opts.browser_args,
            });
        }
        v
    })
}

fn create_window(title: &str, width: i32, height: i32) -> Res<HWND> {
    let class = wide(CLASS_NAME);
    let title_w = wide(title);
    unsafe {
        let instance: Option<HINSTANCE> = GetModuleHandleW(None).ok().map(|h| HINSTANCE(h.0));
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc); // fails harmlessly if already registered
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width,
            height,
            None,
            None,
            instance,
            None,
        )
        .ctx("CreateWindowExW")
    }
}

fn create_environment(opts: &HostOptions) -> Res<ICoreWebView2Environment> {
    std::fs::create_dir_all(&opts.user_data_dir).ctx("create user data folder")?;
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        options.set_additional_browser_arguments(opts.browser_args.clone());
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let data_dir = wide(&opts.user_data_dir.to_string_lossy());
    let (tx, rx) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), PCWSTR(data_dir.as_ptr()), &options, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |hr, env| {
            hr?;
            tx.send(env.ok_or_else(|| windows::core::Error::from(E_POINTER))).expect("send environment");
            Ok(())
        }),
    )
    .map_err(|e| format!("create WebView2 environment: {e} (is the WebView2 Runtime installed?)"))?;
    rx.recv().ctx("environment channel")?.ctx("environment")
}

fn create_controller(env: &ICoreWebView2Environment, hwnd: HWND) -> Res<ICoreWebView2Controller> {
    let (tx, rx) = mpsc::channel();
    let env = env.clone();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            env.CreateCoreWebView2Controller(hwnd, &handler).map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |hr, controller| {
            hr?;
            tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER))).expect("send controller");
            Ok(())
        }),
    )
    .map_err(|e| format!("create WebView2 controller: {e}"))?;
    rx.recv().ctx("controller channel")?.ctx("controller")
}

fn configure_webview(webview: &ICoreWebView2, opts: &HostOptions) -> Res<()> {
    unsafe {
        let settings = webview.Settings().ctx("Settings")?;
        settings.SetIsStatusBarEnabled(false).ctx("status bar")?;
        settings.SetAreDefaultContextMenusEnabled(opts.devtools).ctx("context menus")?;
        settings.SetAreDevToolsEnabled(opts.devtools).ctx("devtools")?;
        settings.SetIsZoomControlEnabled(false).ctx("zoom")?;
        let wv3: ICoreWebView2_3 = webview.cast().ctx("ICoreWebView2_3")?;
        let host = wide(ENGINE_HOST);
        let folder = wide(&opts.page_dir.to_string_lossy());
        wv3.SetVirtualHostNameToFolderMapping(
            PCWSTR(host.as_ptr()),
            PCWSTR(folder.as_ptr()),
            COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY_CORS,
        )
        .ctx("SetVirtualHostNameToFolderMapping")?;
    }
    Ok(())
}

fn register_handlers(
    webview: &ICoreWebView2,
    env: &ICoreWebView2Environment,
    evt_tx: mpsc::Sender<Evt>,
    handle_popups: bool,
) -> Res<()> {
    let mut token = 0i64;
    unsafe {
        let tx = evt_tx.clone();
        webview
            .add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_wv, args| {
                    if let Some(args) = args {
                        let mut p = PWSTR::null();
                        if args.WebMessageAsJson(&mut p).is_ok() {
                            let text = take_pwstr(p);
                            match serde_json::from_str::<Value>(&text) {
                                Ok(v) => {
                                    let _ = tx.send(Evt::Page(v));
                                }
                                Err(e) => eprintln!("[host] bad page message ({e}): {text}"),
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
            .ctx("add_WebMessageReceived")?;

        let tx = evt_tx.clone();
        webview
            .add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_wv, args| {
                    if let Some(args) = args {
                        let mut ok = BOOL::default();
                        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                        let _ = args.IsSuccess(&mut ok);
                        let _ = args.WebErrorStatus(&mut status);
                        let _ = tx.send(Evt::Navigation { ok: ok.as_bool(), status: status.0 });
                    }
                    Ok(())
                })),
                &mut token,
            )
            .ctx("add_NavigationCompleted")?;

        let tx = evt_tx.clone();
        webview
            .add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_wv, args| {
                    if let Some(args) = args {
                        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                        let _ = args.ProcessFailedKind(&mut kind);
                        let exit_code = args.cast::<ICoreWebView2ProcessFailedEventArgs2>().ok().and_then(|a2| {
                            let mut code = 0i32;
                            a2.ExitCode(&mut code).ok().map(|_| code)
                        });
                        let _ = tx.send(Evt::ProcessFailed { kind: failed_kind_name(kind).to_string(), exit_code });
                    }
                    Ok(())
                })),
                &mut token,
            )
            .ctx("add_ProcessFailed")?;

        let tx = evt_tx.clone();
        webview
            .add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(move |_wv, args| {
                    if let Some(args) = args {
                        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                        let _ = args.PermissionKind(&mut kind);
                        let mut p = PWSTR::null();
                        let uri = if args.Uri(&mut p).is_ok() { take_pwstr(p) } else { String::new() };
                        let decided = if kind == COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY {
                            let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW);
                            "allow"
                        } else {
                            "default"
                        };
                        let _ = tx.send(Evt::Permission { kind: kind.0, uri, decided: decided.to_string() });
                    }
                    Ok(())
                })),
                &mut token,
            )
            .ctx("add_PermissionRequested")?;

        let tx = evt_tx.clone();
        let env = env.clone();
        webview
            .add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |_wv, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut p = PWSTR::null();
                    let uri = if args.Uri(&mut p).is_ok() { take_pwstr(p) } else { String::new() };
                    let mut user = BOOL::default();
                    let _ = args.IsUserInitiated(&mut user);
                    let _ = tx.send(Evt::Popup {
                        phase: "requested".to_string(),
                        detail: json!({
                            "host": host_of(&uri),
                            "user_initiated": user.as_bool(),
                            "handled_by": if handle_popups { "tempo" } else { "runtime-default" },
                        }),
                    });
                    if !handle_popups {
                        return Ok(());
                    }
                    open_popup(&env, &args, tx.clone())
                })),
                &mut token,
            )
            .ctx("add_NewWindowRequested")?;
    }
    Ok(())
}

/// Host the sign-in popup in our own visible window (spec: handle the Apple
/// sign-in popup via WebView2 new-window events). Keeps `window.opener`.
fn open_popup(
    env: &ICoreWebView2Environment,
    args: &ICoreWebView2NewWindowRequestedEventArgs,
    tx: mpsc::Sender<Evt>,
) -> windows::core::Result<()> {
    let deferral = unsafe { args.GetDeferral()? };
    let scale = unsafe { GetDpiForSystem() } as i32;
    let popup = match create_window("Sign in to Apple Music (Tempo spike)", 520 * scale / 96, 760 * scale / 96) {
        Ok(h) => h,
        Err(e) => {
            let _ = unsafe { deferral.Complete() };
            let _ = tx.send(Evt::Popup { phase: "failed".to_string(), detail: json!({ "error": e }) });
            return Ok(());
        }
    };
    unsafe {
        let _ = ShowWindow(popup, SW_SHOW);
        let _ = SetForegroundWindow(popup);
    }
    let args2 = args.clone();
    let tx2 = tx.clone();
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, controller| {
        let attach = || -> windows::core::Result<ICoreWebView2Controller> {
            hr?;
            let controller = controller.ok_or_else(|| windows::core::Error::from(E_POINTER))?;
            unsafe {
                let mut rect = RECT::default();
                GetClientRect(popup, &mut rect)?;
                controller.SetBounds(rect)?;
                controller.SetIsVisible(true)?;
                let wv = controller.CoreWebView2()?;
                let raw = popup.0 as isize;
                let mut token = 0i64;
                wv.add_WindowCloseRequested(
                    &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                        let _ = PostMessageW(Some(HWND(raw as *mut c_void)), WM_CLOSE, WPARAM(0), LPARAM(0));
                        Ok(())
                    })),
                    &mut token,
                )?;
                args2.SetNewWindow(&wv)?;
                args2.SetHandled(true)?;
            }
            Ok(controller)
        };
        let result = attach();
        let _ = unsafe { deferral.Complete() };
        match result {
            Ok(controller) => {
                HOST.with(|h| {
                    if let Some(state) = h.borrow_mut().as_mut() {
                        state.popups.push((popup, controller));
                    }
                });
                let _ = tx2.send(Evt::Popup { phase: "created".to_string(), detail: json!({}) });
            }
            Err(e) => {
                let _ = tx2.send(Evt::Popup { phase: "failed".to_string(), detail: json!({ "error": e.to_string() }) });
            }
        }
        Ok(())
    }));
    unsafe { env.CreateCoreWebView2Controller(popup, &handler) }
}

fn preset_permission(webview: &ICoreWebView2, kind: COREWEBVIEW2_PERMISSION_KIND, tx: mpsc::Sender<Evt>) {
    let result = (|| -> windows::core::Result<()> {
        let wv13: ICoreWebView2_13 = webview.cast()?;
        let profile4: ICoreWebView2Profile4 = unsafe { wv13.Profile()? }.cast()?;
        let origin = wide(ENGINE_ORIGIN);
        let tx2 = tx.clone();
        unsafe {
            profile4.SetPermissionState(
                kind,
                PCWSTR(origin.as_ptr()),
                COREWEBVIEW2_PERMISSION_STATE_ALLOW,
                &SetPermissionStateCompletedHandler::create(Box::new(move |hr| {
                    let decided = if hr.is_ok() { "preset-allow" } else { "preset-failed" };
                    let _ = tx2.send(Evt::Permission {
                        kind: kind.0,
                        uri: ENGINE_ORIGIN.to_string(),
                        decided: decided.to_string(),
                    });
                    Ok(())
                })),
            )
        }
    })();
    if let Err(e) = result {
        let _ = tx.send(Evt::Permission {
            kind: kind.0,
            uri: ENGINE_ORIGIN.to_string(),
            decided: format!("preset-unavailable: {e}"),
        });
    }
}

fn failed_kind_name(k: COREWEBVIEW2_PROCESS_FAILED_KIND) -> &'static str {
    match k {
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => "browser-exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => "render-exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => "render-unresponsive",
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED => "frame-render-exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED => "utility-exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED => "sandbox-helper-exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED => "gpu-exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_PLUGIN_PROCESS_EXITED => "ppapi-plugin-exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_BROKER_PROCESS_EXITED => "ppapi-broker-exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED => "unknown-exited",
        _ => "unknown",
    }
}

fn process_kind_name(k: COREWEBVIEW2_PROCESS_KIND) -> &'static str {
    match k {
        COREWEBVIEW2_PROCESS_KIND_BROWSER => "browser",
        COREWEBVIEW2_PROCESS_KIND_RENDERER => "renderer",
        COREWEBVIEW2_PROCESS_KIND_UTILITY => "utility",
        COREWEBVIEW2_PROCESS_KIND_SANDBOX_HELPER => "sandbox-helper",
        COREWEBVIEW2_PROCESS_KIND_GPU => "gpu",
        COREWEBVIEW2_PROCESS_KIND_PPAPI_PLUGIN => "ppapi-plugin",
        COREWEBVIEW2_PROCESS_KIND_PPAPI_BROKER => "ppapi-broker",
        _ => "unknown",
    }
}

fn resize(hwnd: HWND, controller: &ICoreWebView2Controller) {
    unsafe {
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect).is_ok() {
            let _ = controller.SetBounds(rect);
        }
    }
}

fn controller_for(hwnd: HWND) -> Option<(ICoreWebView2Controller, bool)> {
    HOST.with(|h| {
        let state = h.borrow();
        let state = state.as_ref()?;
        if state.hwnd == hwnd {
            return Some((state.controller.clone(), true));
        }
        state.popups.iter().find(|(p, _)| *p == hwnd).map(|(_, c)| (c.clone(), false))
    })
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ENGINE_CMD => {
            process_commands();
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some((controller, _)) = controller_for(hwnd) {
                resize(hwnd, &controller);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            match controller_for(hwnd) {
                Some((_, true)) => {
                    // Main engine window: hide instead of destroying.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    send_evt(Evt::WindowClosed);
                }
                Some((controller, false)) => {
                    unsafe {
                        let _ = controller.Close();
                    }
                    HOST.with(|h| {
                        if let Some(state) = h.borrow_mut().as_mut() {
                            state.popups.retain(|(p, _)| *p != hwnd);
                        }
                    });
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    send_evt(Evt::Popup { phase: "closed".to_string(), detail: json!({}) });
                }
                None => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn send_evt(evt: Evt) {
    HOST.with(|h| {
        if let Some(state) = h.borrow().as_ref() {
            let _ = state.evt_tx.send(evt);
        }
    });
}

fn process_commands() {
    let cmds: Vec<Cmd> = HOST.with(|h| h.borrow().as_ref().map(|s| s.cmd_rx.try_iter().collect()).unwrap_or_default());
    for cmd in cmds {
        if let Err(e) = execute(cmd) {
            eprintln!("[host] command failed: {e}");
        }
    }
}

type Handles = (HWND, ICoreWebView2Environment, ICoreWebView2Controller, ICoreWebView2, mpsc::Sender<Evt>);

fn handles() -> Option<Handles> {
    HOST.with(|h| {
        h.borrow().as_ref().map(|s| (s.hwnd, s.env.clone(), s.controller.clone(), s.webview.clone(), s.evt_tx.clone()))
    })
}

fn execute(cmd: Cmd) -> Res<()> {
    if let Cmd::Quit = cmd {
        unsafe { PostQuitMessage(0) };
        return Ok(());
    }
    let (hwnd, env, controller, webview, evt_tx) = handles().ctx("host state")?;
    match cmd {
        Cmd::Post(json) => {
            let w = wide(&json);
            unsafe { webview.PostWebMessageAsJson(PCWSTR(w.as_ptr())) }.ctx("PostWebMessageAsJson")
        }
        Cmd::SetWebViewVisible(v) => unsafe { controller.SetIsVisible(v) }.ctx("SetIsVisible"),
        Cmd::ShowWindow(v) => {
            unsafe {
                let _ = ShowWindow(hwnd, if v { SW_SHOW } else { SW_HIDE });
            }
            Ok(())
        }
        Cmd::MemoryTargetLow(low) => {
            let wv19: ICoreWebView2_19 = webview.cast().ctx("ICoreWebView2_19 (runtime too old?)")?;
            let level = if low {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            };
            unsafe { wv19.SetMemoryUsageTargetLevel(level) }.ctx("SetMemoryUsageTargetLevel")
        }
        Cmd::ProcessInfos(reply) => {
            let result = (|| -> Res<Vec<(u32, String)>> {
                let env8: ICoreWebView2Environment8 = env.cast().ctx("ICoreWebView2Environment8")?;
                let infos = unsafe { env8.GetProcessInfos() }.ctx("GetProcessInfos")?;
                let mut count = 0u32;
                unsafe { infos.Count(&mut count) }.ctx("Count")?;
                let mut out = Vec::new();
                for i in 0..count {
                    let info = unsafe { infos.GetValueAtIndex(i) }.ctx("GetValueAtIndex")?;
                    let mut pid = 0i32;
                    let mut kind = COREWEBVIEW2_PROCESS_KIND::default();
                    unsafe {
                        info.ProcessId(&mut pid).ctx("ProcessId")?;
                        info.Kind(&mut kind).ctx("Kind")?;
                    }
                    out.push((pid as u32, process_kind_name(kind).to_string()));
                }
                Ok(out)
            })();
            let _ = reply.send(result);
            Ok(())
        }
        Cmd::BrowserInfo(reply) => {
            let mut pid = 0u32;
            let mut p = PWSTR::null();
            let result = unsafe { webview.BrowserProcessId(&mut pid) }
                .and_then(|_| unsafe { env.BrowserVersionString(&mut p) })
                .map(|_| (pid, take_pwstr(p)))
                .ctx("browser info");
            let _ = reply.send(result);
            Ok(())
        }
        Cmd::SetPermission { kind, state, reply } => {
            let result = (|| -> windows::core::Result<()> {
                let wv13: ICoreWebView2_13 = webview.cast()?;
                let profile4: ICoreWebView2Profile4 = unsafe { wv13.Profile()? }.cast()?;
                let origin = wide(ENGINE_ORIGIN);
                let reply2 = reply.clone();
                unsafe {
                    profile4.SetPermissionState(
                        kind,
                        PCWSTR(origin.as_ptr()),
                        state,
                        &SetPermissionStateCompletedHandler::create(Box::new(move |hr| {
                            let _ = reply2.send(hr.ctx("SetPermissionState"));
                            Ok(())
                        })),
                    )
                }
            })();
            if let Err(e) = result {
                let _ = reply.send(Err(format!("SetPermissionState: {e}")));
            }
            Ok(())
        }
        Cmd::Smtc(command, reply) => {
            let current = HOST.with(|h| h.borrow_mut().as_mut().and_then(|s| s.smtc.take()));
            let (next, result) = smtc::handle(hwnd, current, command, evt_tx);
            HOST.with(|h| {
                if let Some(s) = h.borrow_mut().as_mut() {
                    s.smtc = next;
                }
            });
            let _ = reply.send(result);
            Ok(())
        }
        Cmd::OpenDevTools => unsafe { webview.OpenDevToolsWindow() }.ctx("OpenDevToolsWindow"),
        Cmd::Quit => Ok(()),
    }
}

fn teardown() {
    let state = HOST.with(|h| h.borrow_mut().take());
    if let Some(state) = state {
        if let Some(session) = state.smtc {
            session.remove();
        }
        for (hwnd, controller) in state.popups {
            unsafe {
                let _ = controller.Close();
                let _ = DestroyWindow(hwnd);
            }
        }
        unsafe {
            let _ = state.controller.Close();
            let _ = DestroyWindow(state.hwnd);
        }
    }
}

/// Wait for the WebView2 browser process to exit so the next run can reuse
/// the user data folder with different arguments. Returns waited ms.
fn wait_for_exit(pid: u32, timeout_ms: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let t = Instant::now();
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, false, pid).ok()?;
        let r = WaitForSingleObject(handle, timeout_ms);
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        (r == WAIT_OBJECT_0).then(|| t.elapsed().as_millis() as u64)
    }
}

// ---------------------------------------------------------------------------
// Scenario-side handle
// ---------------------------------------------------------------------------

pub struct Engine {
    tx: mpsc::Sender<Cmd>,
    rx: mpsc::Receiver<Evt>,
    hwnd: isize,
    next_id: u64,
    backlog: VecDeque<Evt>,
    pub log: Vec<Value>,
    t0: Instant,
    verbose: bool,
    pub mem_report: bool,
}

impl Engine {
    fn new(tx: mpsc::Sender<Cmd>, rx: mpsc::Receiver<Evt>, hwnd: isize, verbose: bool) -> Self {
        Engine {
            tx,
            rx,
            hwnd,
            next_id: 1,
            backlog: VecDeque::new(),
            log: Vec::new(),
            t0: Instant::now(),
            verbose,
            mem_report: false,
        }
    }

    pub fn elapsed_s(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    fn send(&self, cmd: Cmd) -> Res<()> {
        self.tx.send(cmd).map_err(|_| "engine host is gone".to_string())?;
        unsafe { PostMessageW(Some(HWND(self.hwnd as *mut c_void)), WM_ENGINE_CMD, WPARAM(0), LPARAM(0)) }
            .ctx("PostMessageW")
    }

    fn record(&mut self, e: &Evt) {
        let mut v = e.to_json();
        redact_secrets(&mut v);
        if self.verbose {
            println!("  [{:7.1}s] {}", self.elapsed_s(), v);
        } else if let Some(("log" | "error" | "authError", data)) = e.page_event() {
            println!("  [{:7.1}s] page: {}", self.elapsed_s(), data);
        }
        if let Evt::ProcessFailed { kind, exit_code } = e {
            println!("  [{:7.1}s] WebView2 process failed: {kind} (exit {exit_code:?})", self.elapsed_s());
        }
        // fft frames are high-volume; keep them out of the persistent log
        if matches!(e.page_event(), Some(("fft", _))) {
            return;
        }
        if self.log.len() < 20_000 {
            self.log.push(json!({"t_s": (self.elapsed_s() * 10.0).round() / 10.0, "event": v}));
        }
    }

    fn recv_until(&mut self, deadline: Instant) -> Option<Evt> {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        match self.rx.recv_timeout(deadline - now) {
            Ok(e) => {
                self.record(&e);
                Some(e)
            }
            Err(_) => None,
        }
    }

    fn push_backlog(&mut self, e: Evt) {
        self.backlog.push_back(e);
        while self.backlog.len() > 10_000 {
            self.backlog.pop_front();
        }
    }

    /// Send a command to the page and wait for its reply.
    pub fn call(&mut self, cmd: &str, args: Value, timeout: Duration) -> Res<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut msg = if args.is_object() { args } else { json!({}) };
        msg["id"] = json!(id);
        msg["cmd"] = json!(cmd);
        self.send(Cmd::Post(msg.to_string()))?;
        let deadline = Instant::now() + timeout;
        loop {
            let Some(e) = self.recv_until(deadline) else {
                return Err(format!("{cmd}: no reply within {}s", timeout.as_secs()));
            };
            if let Evt::Page(v) = &e {
                if v["type"] == "reply" && v["id"] == json!(id) {
                    return if v["ok"] == true {
                        Ok(v["data"].clone())
                    } else {
                        Err(format!("{cmd} failed: {}", v["error"]))
                    };
                }
            }
            self.push_backlog(e);
        }
    }

    /// Wait for an event matching `pred` (checks the backlog first).
    pub fn wait_for(&mut self, timeout: Duration, pred: impl Fn(&Evt) -> bool) -> Option<Evt> {
        if let Some(pos) = self.backlog.iter().position(&pred) {
            return self.backlog.remove(pos);
        }
        let deadline = Instant::now() + timeout;
        while let Some(e) = self.recv_until(deadline) {
            if pred(&e) {
                return Some(e);
            }
            self.push_backlog(e);
        }
        None
    }

    /// Wait for a named page event and return its data.
    pub fn wait_event(&mut self, name: &str, timeout: Duration) -> Res<Value> {
        self.wait_for(timeout, |e| matches!(e.page_event(), Some((n, _)) if n == name))
            .and_then(|e| e.page_event().map(|(_, d)| d.clone()))
            .ok_or_else(|| format!("no '{name}' event within {}s", timeout.as_secs()))
    }

    /// Wait until MusicKit reports the given playback state name.
    pub fn wait_state(&mut self, state: &str, timeout: Duration) -> Res<()> {
        self.wait_for(timeout, |e| {
            matches!(e.page_event(), Some(("state", d)) if d["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(state)))
        })
        .map(|_| ())
        .ok_or_else(|| format!("playback did not reach '{state}' within {}s", timeout.as_secs()))
    }

    /// Receive events for `d`, keeping them in the backlog.
    pub fn pump(&mut self, d: Duration) {
        let deadline = Instant::now() + d;
        while let Some(e) = self.recv_until(deadline) {
            self.push_backlog(e);
        }
    }

    /// Remove and return all backlog page events with this name.
    pub fn take_events(&mut self, name: &str) -> Vec<Value> {
        let mut out = Vec::new();
        self.backlog.retain(|e| match e.page_event() {
            Some((n, d)) if n == name => {
                out.push(d.clone());
                false
            }
            _ => true,
        });
        out
    }

    /// Remove and return backlog events matching `pred`.
    pub fn take_where(&mut self, pred: impl Fn(&Evt) -> bool) -> Vec<Evt> {
        let mut out = Vec::new();
        self.backlog.retain(|e| {
            if pred(e) {
                out.push(e.clone());
                false
            } else {
                true
            }
        });
        out
    }

    pub fn clear_backlog(&mut self) {
        self.backlog.clear();
    }

    /// All logged events (redacted) whose page/host name is one of `names`.
    pub fn logged(&self, names: &[&str]) -> Vec<Value> {
        self.log.iter().filter(|l| names.iter().any(|n| l["event"]["name"] == *n)).cloned().collect()
    }

    pub fn set_webview_visible(&self, v: bool) -> Res<()> {
        self.send(Cmd::SetWebViewVisible(v))
    }

    pub fn show_window(&self, v: bool) -> Res<()> {
        self.send(Cmd::ShowWindow(v))
    }

    pub fn memory_low(&self, low: bool) -> Res<()> {
        self.send(Cmd::MemoryTargetLow(low))
    }

    pub fn open_devtools(&self) -> Res<()> {
        self.send(Cmd::OpenDevTools)
    }

    pub fn process_infos(&mut self) -> Res<Vec<(u32, String)>> {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::ProcessInfos(tx))?;
        rx.recv_timeout(Duration::from_secs(10)).ctx("process infos")?
    }

    pub fn browser_info(&mut self) -> Res<(u32, String)> {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::BrowserInfo(tx))?;
        rx.recv_timeout(Duration::from_secs(10)).ctx("browser info")?
    }

    pub fn set_permission(&mut self, kind: COREWEBVIEW2_PERMISSION_KIND, allow: Option<bool>) -> Res<()> {
        let state = match allow {
            Some(true) => COREWEBVIEW2_PERMISSION_STATE_ALLOW,
            Some(false) => COREWEBVIEW2_PERMISSION_STATE_DENY,
            None => COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
        };
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::SetPermission { kind, state, reply: tx })?;
        rx.recv_timeout(Duration::from_secs(10)).ctx("set permission")?
    }

    pub fn smtc(&mut self, command: smtc::SmtcCommand) -> Res<()> {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::Smtc(command, tx))?;
        rx.recv_timeout(Duration::from_secs(10)).ctx("smtc")?
    }

    /// Memory of the host process and every WebView2 process.
    pub fn mem_snapshot(&mut self, label: &str) -> Res<Snapshot> {
        let mut pids = self.process_infos()?;
        let (browser_pid, _) = self.browser_info()?;
        if !pids.iter().any(|(p, _)| *p == browser_pid) {
            pids.push((browser_pid, "browser".to_string()));
        }
        for d in mem::descendants(browser_pid) {
            if !pids.iter().any(|(p, _)| *p == d.pid) {
                pids.push((d.pid, format!("child:{}", d.exe)));
            }
        }
        let snap = mem::snapshot(label, &pids);
        if self.mem_report {
            snap.print();
        }
        Ok(snap)
    }

    /// Take `n` snapshots `interval` apart and return the median one (by
    /// total private working set).
    pub fn mem_median(&mut self, label: &str, n: usize, interval: Duration) -> Res<Snapshot> {
        let mut snaps = Vec::new();
        for i in 0..n.max(1) {
            if i > 0 {
                self.pump(interval);
            }
            snaps.push(self.mem_snapshot(label)?);
        }
        snaps.sort_by_key(|s| s.total_private_ws().unwrap_or_else(|| s.total_ws()));
        let median = snaps[snaps.len() / 2].clone();
        if !self.mem_report {
            println!(
                "  [{:7.1}s] mem '{}': total private WS {} MB in {} processes (engine only {} MB)",
                self.elapsed_s(),
                label,
                spike_common::results::opt_mb(median.total_private_ws()),
                median.procs.len(),
                spike_common::results::opt_mb(engine_private_ws(&median)),
            );
        }
        Ok(median)
    }
}

/// Private working set of the WebView2 processes only (excludes the host).
pub fn engine_private_ws(s: &Snapshot) -> Option<u64> {
    s.procs.iter().filter(|p| p.role != "host").map(|p| p.private_ws).sum()
}

/// Replace secret-looking values so logs and result files never hold tokens.
pub fn redact_secrets(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                let key = k.to_ascii_lowercase();
                if key.contains("token") && val.is_string() {
                    let n = val.as_str().map(|s| s.len()).unwrap_or(0);
                    *val = json!(format!("<redacted {n} chars>"));
                } else {
                    redact_secrets(val);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_secrets),
        _ => {}
    }
}
