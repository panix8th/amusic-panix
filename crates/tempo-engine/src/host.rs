//! The engine thread: hidden window, WebView2 environment, controller, page.

use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::c_void,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};

use serde_json::{Value, json};
use webview2_com::{
    CoTaskMemPWSTR, CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, Microsoft::Web::WebView2::Win32::*, NavigationCompletedEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
    SetPermissionStateCompletedHandler, WebMessageReceivedEventHandler, WindowCloseRequestedEventHandler,
};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::GetDpiForSystem,
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, GetClientRect, GetMessageW, HICON, IDC_ARROW, LoadCursorW, LoadIconW, MSG,
                PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow,
                TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
            },
        },
    },
    core::{BOOL, Interface, PCWSTR, PWSTR},
};

use crate::{EngineConfig, EngineEvent, assets, loader};

const ENGINE_HOST: &str = "engine.tempo.example";
const ENGINE_ORIGIN: &str = "https://engine.tempo.example";
const WM_ENGINE_CMD: u32 = WM_APP + 1;
const CLASS_NAME: &str = "TempoEngineHost";

type Sink = Arc<dyn Fn(EngineEvent) + Send + Sync>;

enum Cmd {
    Post { id: u64, cmd: String, json: String },
    ShowSignin(bool),
    MemoryLow(bool),
    Quit,
}

struct HostState {
    hwnd: HWND,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    cmd_rx: mpsc::Receiver<Cmd>,
    sink: Sink,
    popups: Vec<(HWND, ICoreWebView2Controller)>,
    pending: HashMap<u64, String>,
}

thread_local! {
    static HOST: RefCell<Option<HostState>> = const { RefCell::new(None) };
    static ENV: RefCell<Option<ICoreWebView2Environment>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    wide(&p.to_string_lossy())
}

fn take_pwstr(p: PWSTR) -> String {
    CoTaskMemPWSTR::from(p).to_string()
}

/// Handle to the running engine. Dropping it shuts the engine down.
pub struct Engine {
    tx: mpsc::Sender<Cmd>,
    hwnd: isize,
    next_id: AtomicU64,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// Start the engine thread and wait until the page is navigating.
    pub fn start(cfg: EngineConfig, on_event: impl Fn(EngineEvent) + Send + Sync + 'static) -> Result<Engine, String> {
        let sink: Sink = Arc::new(on_event);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let thread = std::thread::Builder::new()
            .name("tempo-engine".into())
            .spawn(move || thread_main(cfg, sink, cmd_rx, ready_tx))
            .map_err(|e| format!("Could not start the engine thread: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(60)) {
            Ok(Ok(hwnd)) => Ok(Engine { tx: cmd_tx, hwnd, next_id: AtomicU64::new(1), thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("WebView2 did not start within a minute.".to_string()),
        }
    }

    fn send(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd as *mut c_void)), WM_ENGINE_CMD, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Send a command to the page. The answer arrives as [`EngineEvent::Reply`].
    pub fn call(&self, cmd: &str, args: Value) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = if args.is_object() { args } else { json!({}) };
        msg["id"] = json!(id);
        msg["cmd"] = json!(cmd);
        self.send(Cmd::Post { id, cmd: cmd.to_string(), json: msg.to_string() });
        id
    }

    /// Show or hide the sign-in window (the engine page itself).
    pub fn show_signin(&self, show: bool) {
        self.send(Cmd::ShowSignin(show));
    }

    /// Ask WebView2 to trim memory (while Tempo is in the tray).
    pub fn memory_low(&self, low: bool) {
        self.send(Cmd::MemoryLow(low));
    }

    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if let Some(t) = self.thread.take() {
            self.send(Cmd::Quit);
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn thread_main(
    cfg: EngineConfig,
    sink: Sink,
    cmd_rx: mpsc::Receiver<Cmd>,
    ready_tx: mpsc::Sender<Result<isize, String>>,
) {
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok() {
        let _ = ready_tx.send(Err(format!("COM init failed: {e}")));
        return;
    }
    match startup(&cfg, sink.clone()) {
        Ok((hwnd, controller, webview)) => {
            HOST.with(|h| {
                *h.borrow_mut() = Some(HostState {
                    hwnd,
                    controller,
                    webview,
                    cmd_rx,
                    sink,
                    popups: Vec::new(),
                    pending: HashMap::new(),
                })
            });
            let _ = ready_tx.send(Ok(hwnd.0 as isize));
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
            teardown();
        }
        Err(e) => {
            let _ = ready_tx.send(Err(e));
        }
    }
    ENV.with(|e| e.borrow_mut().take());
    unsafe { CoUninitialize() };
}

fn startup(cfg: &EngineConfig, sink: Sink) -> Result<(HWND, ICoreWebView2Controller, ICoreWebView2), String> {
    let files = assets::prepare(&cfg.data_dir)?;
    let create_env = loader::load(&files.loader)?;
    let scale = unsafe { GetDpiForSystem() }.max(96) as i32;
    let hwnd = create_window(&cfg.title, 440 * scale / 96, 560 * scale / 96)?;
    let env = create_environment(create_env, &cfg.data_dir.join("engine").join("profile"), &cfg.browser_args)?;
    ENV.with(|e| *e.borrow_mut() = Some(env.clone()));
    let controller = create_controller(&env, hwnd)?;
    let webview = unsafe { controller.CoreWebView2() }.map_err(|e| format!("CoreWebView2: {e}"))?;
    configure(&webview, &files.page_dir)?;
    // Visible inside a window that stays hidden: the page keeps running like
    // a foreground tab, which matters for long hidden playback.
    unsafe { controller.SetIsVisible(true) }.map_err(|e| format!("SetIsVisible: {e}"))?;
    resize(hwnd, &controller);
    register_handlers(&webview, sink)?;
    allow_autoplay(&webview);
    let url = wide(&format!("{ENGINE_ORIGIN}/engine.html"));
    unsafe { webview.Navigate(PCWSTR(url.as_ptr())) }.map_err(|e| format!("Navigate: {e}"))?;
    Ok((hwnd, controller, webview))
}

fn create_window(title: &str, width: i32, height: i32) -> Result<HWND, String> {
    let class = wide(CLASS_NAME);
    let title_w = wide(title);
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
        // Icon resource 1 of tempo.exe, if it has one.
        let icon: HICON = LoadIconW(Some(instance), PCWSTR(std::ptr::without_provenance(1))).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hIcon: icon,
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
            Some(instance),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))
    }
}

fn explain_environment_error(e: &windows::core::Error) -> String {
    // 0x80070002: no WebView2 Runtime on this PC.
    if e.code().0 as u32 == 0x8007_0002 {
        "The Microsoft Edge WebView2 Runtime is not installed. Install it from \
         https://developer.microsoft.com/microsoft-edge/webview2/ and restart Tempo."
            .to_string()
    } else {
        format!("WebView2 did not start: {e}")
    }
}

fn create_environment(
    create: loader::CreateEnvironmentFn,
    data_dir: &Path,
    browser_args: &str,
) -> Result<ICoreWebView2Environment, String> {
    std::fs::create_dir_all(data_dir).map_err(|e| format!("create {}: {e}", data_dir.display()))?;
    let options = CoreWebView2EnvironmentOptions::default();
    if !browser_args.is_empty() {
        unsafe { options.set_additional_browser_arguments(browser_args.to_string()) };
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let dir = wide_path(data_dir);
    let (tx, rx) = mpsc::channel();
    let mut first_error: Option<windows::core::Error> = None;
    let result = CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            create(PCWSTR::null(), PCWSTR(dir.as_ptr()), options.as_raw(), handler.as_raw())
                .ok()
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |hr, env| {
            hr?;
            tx.send(env.ok_or_else(|| windows::core::Error::from(E_POINTER))).expect("send environment");
            Ok(())
        }),
    );
    if let Err(webview2_com::Error::WindowsError(e)) = &result {
        first_error = Some(e.clone());
    }
    if let Err(e) = result {
        return Err(first_error.as_ref().map(explain_environment_error).unwrap_or_else(|| format!("WebView2: {e}")));
    }
    rx.recv()
        .map_err(|_| "WebView2 environment was not delivered".to_string())?
        .map_err(|e| explain_environment_error(&e))
}

fn create_controller(env: &ICoreWebView2Environment, hwnd: HWND) -> Result<ICoreWebView2Controller, String> {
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
    .map_err(|e| format!("WebView2 controller: {e}"))?;
    rx.recv()
        .map_err(|_| "WebView2 controller was not delivered".to_string())?
        .map_err(|e| format!("WebView2 controller: {e}"))
}

fn configure(webview: &ICoreWebView2, page_dir: &Path) -> Result<(), String> {
    unsafe {
        let settings = webview.Settings().map_err(|e| format!("Settings: {e}"))?;
        let _ = settings.SetIsStatusBarEnabled(false);
        let _ = settings.SetAreDefaultContextMenusEnabled(false);
        let _ = settings.SetAreDevToolsEnabled(cfg!(debug_assertions));
        let _ = settings.SetIsZoomControlEnabled(false);
        let wv3: ICoreWebView2_3 = webview.cast().map_err(|e| format!("WebView2 is too old (ICoreWebView2_3): {e}"))?;
        let host = wide(ENGINE_HOST);
        let folder = wide_path(page_dir);
        wv3.SetVirtualHostNameToFolderMapping(
            PCWSTR(host.as_ptr()),
            PCWSTR(folder.as_ptr()),
            COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY_CORS,
        )
        .map_err(|e| format!("SetVirtualHostNameToFolderMapping: {e}"))?;
    }
    Ok(())
}

fn emit(evt: EngineEvent) {
    let sink = HOST.with(|h| h.borrow().as_ref().map(|s| s.sink.clone()));
    if let Some(sink) = sink {
        sink(evt);
    }
}

fn on_page_message(v: Value) {
    match v["type"].as_str() {
        Some("reply") => {
            let id = v["id"].as_u64().unwrap_or(0);
            let cmd = HOST.with(|h| h.borrow_mut().as_mut().and_then(|s| s.pending.remove(&id))).unwrap_or_default();
            let error = match &v["error"] {
                Value::Null => String::new(),
                e => e["message"].as_str().map(str::to_string).unwrap_or_else(|| e.to_string()),
            };
            emit(EngineEvent::Reply { id, cmd, ok: v["ok"] == true, data: v["data"].clone(), error });
        }
        Some("event") => {
            let name = v["name"].as_str().unwrap_or_default().to_string();
            if name == "ready" {
                emit(EngineEvent::Ready);
            } else {
                emit(EngineEvent::Page { name, data: v["data"].clone() });
            }
        }
        _ => {}
    }
}

fn register_handlers(webview: &ICoreWebView2, sink: Sink) -> Result<(), String> {
    let mut token = 0i64;
    unsafe {
        webview
            .add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_wv, args| {
                    if let Some(args) = args {
                        let mut p = PWSTR::null();
                        if args.WebMessageAsJson(&mut p).is_ok()
                            && let Ok(v) = serde_json::from_str::<Value>(&take_pwstr(p))
                        {
                            on_page_message(v);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(|e| format!("WebMessageReceived: {e}"))?;

        let s = sink.clone();
        webview
            .add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_wv, args| {
                    if let Some(args) = args {
                        let mut ok = BOOL::default();
                        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                        let _ = args.IsSuccess(&mut ok);
                        let _ = args.WebErrorStatus(&mut status);
                        if !ok.as_bool() {
                            s(EngineEvent::Crashed(format!("the engine page did not load (status {})", status.0)));
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(|e| format!("NavigationCompleted: {e}"))?;

        let s = sink.clone();
        webview
            .add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_wv, args| {
                    if let Some(args) = args {
                        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                        let _ = args.ProcessFailedKind(&mut kind);
                        let what = match kind {
                            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => Some("browser process exited"),
                            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => Some("page process exited"),
                            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => {
                                Some("page stopped responding")
                            }
                            // GPU and utility processes restart on their own.
                            _ => None,
                        };
                        if let Some(what) = what {
                            s(EngineEvent::Crashed(format!("WebView2 {what}")));
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(|e| format!("ProcessFailed: {e}"))?;

        webview
            .add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(move |_wv, args| {
                    if let Some(args) = args {
                        let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                        let _ = args.PermissionKind(&mut kind);
                        if kind == COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY {
                            let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )
            .map_err(|e| format!("PermissionRequested: {e}"))?;

        webview
            .add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |_wv, args| {
                    let Some(args) = args else { return Ok(()) };
                    open_popup(&args)
                })),
                &mut token,
            )
            .map_err(|e| format!("NewWindowRequested: {e}"))?;
    }
    Ok(())
}

/// Apple's sign-in popup, hosted in our own window so `window.opener` works.
fn open_popup(args: &ICoreWebView2NewWindowRequestedEventArgs) -> windows::core::Result<()> {
    let Some(env) = ENV.with(|e| e.borrow().clone()) else { return Ok(()) };
    let deferral = unsafe { args.GetDeferral()? };
    let scale = unsafe { GetDpiForSystem() }.max(96) as i32;
    let popup = match create_window("Sign in to Apple Music", 520 * scale / 96, 760 * scale / 96) {
        Ok(h) => h,
        Err(_) => {
            let _ = unsafe { deferral.Complete() };
            return Ok(());
        }
    };
    unsafe {
        let _ = ShowWindow(popup, SW_SHOW);
        let _ = SetForegroundWindow(popup);
    }
    let args2 = args.clone();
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
            Ok(controller) => HOST.with(|h| {
                if let Some(state) = h.borrow_mut().as_mut() {
                    state.popups.push((popup, controller));
                }
            }),
            Err(_) => unsafe {
                let _ = DestroyWindow(popup);
            },
        }
        Ok(())
    }));
    unsafe { env.CreateCoreWebView2Controller(popup, &handler) }
}

fn allow_autoplay(webview: &ICoreWebView2) {
    let _ = (|| -> windows::core::Result<()> {
        let wv13: ICoreWebView2_13 = webview.cast()?;
        let profile4: ICoreWebView2Profile4 = unsafe { wv13.Profile()? }.cast()?;
        let origin = wide(ENGINE_ORIGIN);
        unsafe {
            profile4.SetPermissionState(
                COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY,
                PCWSTR(origin.as_ptr()),
                COREWEBVIEW2_PERMISSION_STATE_ALLOW,
                &SetPermissionStateCompletedHandler::create(Box::new(|_| Ok(()))),
            )
        }
    })();
}

fn resize(hwnd: HWND, controller: &ICoreWebView2Controller) {
    unsafe {
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect).is_ok() {
            let _ = controller.SetBounds(rect);
        }
    }
}

/// The controller of `hwnd`, and whether it is the main engine window.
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
                    // The sign-in window hides; the engine keeps running.
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    emit(EngineEvent::SignInClosed);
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

fn process_commands() {
    let cmds: Vec<Cmd> = HOST.with(|h| h.borrow().as_ref().map(|s| s.cmd_rx.try_iter().collect()).unwrap_or_default());
    for cmd in cmds {
        execute(cmd);
    }
}

fn execute(cmd: Cmd) {
    let Some((hwnd, controller, webview)) =
        HOST.with(|h| h.borrow().as_ref().map(|s| (s.hwnd, s.controller.clone(), s.webview.clone())))
    else {
        return;
    };
    match cmd {
        Cmd::Post { id, cmd, json } => {
            HOST.with(|h| {
                if let Some(s) = h.borrow_mut().as_mut() {
                    s.pending.insert(id, cmd.clone());
                }
            });
            let w = wide(&json);
            if let Err(e) = unsafe { webview.PostWebMessageAsJson(PCWSTR(w.as_ptr())) } {
                emit(EngineEvent::Reply { id, cmd, ok: false, data: Value::Null, error: e.to_string() });
            }
        }
        Cmd::ShowSignin(show) => unsafe {
            let _ = ShowWindow(hwnd, if show { SW_SHOW } else { SW_HIDE });
            if show {
                let _ = SetForegroundWindow(hwnd);
            }
        },
        Cmd::MemoryLow(low) => {
            if let Ok(wv19) = webview.cast::<ICoreWebView2_19>() {
                let level = if low {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                } else {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                };
                let _ = unsafe { wv19.SetMemoryUsageTargetLevel(level) };
            }
            let _ = controller;
        }
        Cmd::Quit => unsafe { PostQuitMessage(0) },
    }
}

fn teardown() {
    let state = HOST.with(|h| h.borrow_mut().take());
    if let Some(state) = state {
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
