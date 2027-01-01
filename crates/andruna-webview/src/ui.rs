//! The WebView2 thread: one environment per process, one controller per
//! `android.webkit.WebView`, each in a host window of its own.
//!
//! Everything here runs on one single-threaded apartment thread with a
//! message loop, as WebView2 requires. Commands arrive through
//! [`crate::host::Host::send`] and a wake-up message; WebView2's events
//! become events for the Java side. Nothing on this thread waits for the
//! Java side: answers (resources, JavaScript interface results) come back
//! as commands and complete a deferral.
//!
//! Where a host window goes depends on who owns the app's task window
//! ([`crate::host::Parent`], [`placement`]):
//!
//! - sysd (`window_owner = "sysd"`): the host window starts as a hidden
//!   popup of this process. The adopter (sysd's compositor, over the
//!   window channel) makes it a child of the task window, where the view's
//!   frame puts it; the adoption runs on a helper thread while this thread
//!   keeps pumping messages, because reparenting sends messages to this
//!   thread's window.
//! - the app (`window_owner = "app"`, ADR 0172): the task window is a
//!   window of this process, and the host window is created as its child,
//!   hidden, then placed at the view's frame. No adoption, no other
//!   process: the top-level window, the host window and WebView2's windows
//!   are all in the app's AppContainer at one integrity level, which is
//!   what lets a real mouse press reach the page (spike S9 part A).
//!
//! This module is the FFI wrapper of the crate: every `unsafe` block is a
//! COM or Win32 call with arguments that live across the call.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};

use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, IStream};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w};

use crate::host::{ContentArea, Parent, Proxy, Shared};
use crate::progress::{self, Progress};
use crate::proto::{self, Bounds, Command, Settings};
use crate::url;

const WM_WAKE: u32 = WM_APP + 1;
const WM_ADOPTED: u32 = WM_APP + 2;
const CLASS: PCWSTR = w!("Andruna.WebView");
const WAKE_CLASS: PCWSTR = w!("Andruna.WebView.Wake");
/// The browser's arguments (ADR 0158). The browser connects to a
/// navigation's origin as the navigation starts, before the request is
/// offered to the app; for an origin the app serves itself that would reach
/// whatever listens on the PC. `localhost` on the privileged ports (no
/// Android app can listen there) and androidx's asset host do not resolve:
/// requests the app answers never need the network, and one it passes
/// fails as it would on a device. The host's own origins ([`url::FILE_ORIGIN`],
/// [`url::BRIDGE_ORIGIN`]) are never looked up either.
///
/// `--disable-breakpad`: Chromium's switch for no crash reporter. WebView2
/// starts its crash handler all the same, and every browser process
/// registers with it as it starts; [`crate::start_wait`] is there for those
/// that wait for it without end.
pub(crate) const BROWSER_ARGUMENTS: &str = "--host-resolver-rules=\"MAP localhost:80 ~NOTFOUND, \
     MAP localhost:443 ~NOTFOUND, MAP appassets.androidplatform.net ~NOTFOUND, \
     MAP *.andruna.invalid ~NOTFOUND\" --disable-breakpad";

/// [`BROWSER_ARGUMENTS`], and without `local_network` no address of the
/// local network either (ADR 0247), as the browser connects by itself: an
/// address in a URL goes through the same rules. A name that resolves to
/// such an address is stopped by the browser's own check of pages that
/// reach into the local network, and by the process's token where Windows
/// enforces it.
fn browser_arguments(local_network: bool, proxy: Proxy) -> String {
    let hosts = host_rules(local_network);
    let only = |port| {
        // The first rule that fits holds. The browser looks up nothing but
        // this PC, whose pages the app may serve itself.
        let hosts = hosts.replacen("\" ", ONLY_THIS_PC, 1);
        format!("{hosts} --proxy-server=http://127.0.0.1:{port} {ONLY_PROXIED}")
    };
    match proxy {
        Proxy::Windows => hosts,
        Proxy::None => format!("{hosts} --no-proxy-server"),
        Proxy::Loopback(p) => format!("{hosts} --proxy-server=http://127.0.0.1:{p}"),
        // The discard port: a proxy that never answers, not none.
        Proxy::Unavailable => format!("{hosts} --proxy-server=http://127.0.0.1:9"),
        Proxy::Only(p) => only(p.unwrap_or(9)),
    }
}

/// The end of the host rules with [`Proxy::Only`].
const ONLY_THIS_PC: &str = ", MAP localhost localhost, MAP *.localhost localhost, \
     MAP 127.0.0.1 127.0.0.1, MAP ::1 [::1], MAP * ~NOTFOUND\" ";

/// WebRTC over the proxy or not at all (it has two names, of older and newer
/// browsers), and no QUIC.
const ONLY_PROXIED: &str = "--force-webrtc-ip-handling-policy=disable_non_proxied_udp \
     --webrtc-ip-handling-policy=disable_non_proxied_udp --disable-quic";

fn host_rules(local_network: bool) -> String {
    if local_network {
        return BROWSER_ARGUMENTS.into();
    }
    let mut hosts: Vec<String> = ["10", "192.168", "169.254"].map(String::from).into();
    hosts.extend((16..32).map(|n| format!("172.{n}")));
    hosts.extend((64..128).map(|n| format!("100.{n}")));
    for h in &mut hosts {
        // Four parts: not a name such as `10.example`.
        h.push_str(&".*".repeat(3 - h.matches('.').count()));
    }
    // The same addresses in IPv6 form (`::ffff:a.b.c.d`), as the browser
    // writes them: two groups without leading zeros. `?` is one character
    // or none.
    let mapped = ["a??", "c0a8", "a9fe", "ac1?"].map(String::from);
    let shared = (0x644..0x648).map(|n| format!("{n:x}?"));
    hosts.extend(
        mapped
            .into_iter()
            .chain(shared)
            .map(|g| format!("::ffff:{g}:*")),
    );
    // A rule is held against the host and against `host:port`: only an
    // address has two colons.
    hosts.extend(["fe8", "fe9", "fea", "feb", "fc", "fd"].map(|p| format!("{p}*:*:*")));
    // The names of the local network, also written as complete ones.
    hosts.extend(["*.local", "*.local."].map(String::from));
    let rules: String = hosts
        .iter()
        .map(|h| format!("MAP {h} ~NOTFOUND, "))
        .collect();
    BROWSER_ARGUMENTS.replacen("MAP ", &format!("{rules}MAP "), 1)
}

/// The hidden view that holds the cookie manager before any WebView exists.
const COOKIE_VIEW: u32 = u32::MAX;

fn log(args: std::fmt::Arguments<'_>) {
    eprintln!("[andruna-webview] {args}");
}

/// Posts the wake-up message to the UI thread's message window.
pub(crate) fn wake(hwnd: isize) {
    if hwnd != 0 {
        // SAFETY: posting to a window handle; a stale handle fails.
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0)) };
    }
}

#[derive(PartialEq)]
enum EnvState {
    None,
    Creating,
    Ready,
    Failed(String),
}

struct View {
    hwnd: HWND,
    /// The environment its controller is of ([`Ui::env_generation`]).
    generation: u64,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    bounds: Bounds,
    settings: Settings,
    ask_override: bool,
    /// The browser URLs of navigations the app started (loadUrl and the
    /// like) that have not begun yet, oldest first: not offered to
    /// `shouldOverrideUrlLoading` ([`take_own`]).
    own: VecDeque<String>,
    /// WebView2's id of a navigation refused at its start to ask
    /// `shouldOverrideUrlLoading`, until its completion. WebView2 drops a
    /// navigation started in between without any event, and the app's
    /// answer is usually faster.
    refused: Option<u64>,
    /// What the app loads meanwhile, for after that completion.
    after_refused: Vec<(Command, Vec<u8>)>,
    /// Documents of `loadDataWithBaseURL`, by browser URL.
    docs: HashMap<String, (String, Vec<u8>)>,
    /// Script ids of JavaScript interfaces, by object name.
    interfaces: HashMap<String, Option<String>>,
    /// Commands waiting for the controller.
    queued: Vec<(Command, Vec<u8>)>,
    /// Every request is offered to the app, not only `file://` ones.
    intercept: bool,
    /// The main frame's navigation in progress: its URL, whether it is a
    /// redirect and whether a gesture started it (for the request the app
    /// is offered).
    main_nav: Option<(String, bool, bool)>,
    /// The browser URL of the main frame's navigation in progress, from
    /// its start to its completion.
    nav: Option<String>,
    /// The browser URL the view is at, for a change of it within the
    /// document ([`source_changed`]).
    source: String,
    /// WebView2's id of the main frame's latest navigation: a completion of
    /// an earlier one (it can come after the next one started, as when
    /// WebView2 loads a page again with the app's credentials) is stale.
    nav_id: u64,
    /// What happened to that navigation that its completion reports.
    note: auth::NavNote,
    /// Host and realm the app gave credentials for since the last
    /// completed navigation: a new challenge for them means the server
    /// refused them (`HttpAuthHandler.useHttpAuthUsernamePassword`).
    auth_tried: HashSet<String>,
    /// The app answered a credentials request: WebView2's next navigation
    /// of the page continues it (no new `onPageStarted`).
    auth_resume: bool,
    /// A main-frame navigation that ended aborted, held for
    /// [`HELD_MS`] in case WebView2 raises `DownloadStarting` for it next:
    /// the page shown (app URL) and the error status.
    held: Option<(String, i32)>,
    /// The darkening the view's pages have (prefers-color-scheme dark,
    /// algorithmic darkening), which `settings` may be ahead of while a
    /// navigation is in progress ([`dark`]).
    dark: (bool, bool),
}

/// The timer of a held navigation error (see `View::held`).
const HELD_TIMER: usize = 1;
/// The timer of a refused navigation (see `View::refused`); `permission`
/// has those in between.
const REFUSED_TIMER: usize = 5;
/// How long the app's loads wait for a refused navigation's completion,
/// should WebView2 not report it.
const REFUSED_MS: u32 = 2000;
/// How long an aborted navigation's error waits for its download.
const HELD_MS: u32 = 1000;

struct Ui {
    shared: Arc<Shared>,
    env: Option<ICoreWebView2Environment>,
    env_state: EnvState,
    /// Counts the environments made.
    env_generation: u64,
    language: Option<String>,
    /// Commands waiting for the environment.
    waiting: Vec<(Command, Vec<u8>)>,
    views: HashMap<u32, View>,
    /// Intercepted requests the Java side answers, by token.
    requests: HashMap<
        u64,
        (
            ICoreWebView2WebResourceRequestedEventArgs,
            ICoreWebView2Deferral,
        ),
    >,
    /// Cookie commands waiting for a cookie manager.
    cookie_waiting: Vec<Command>,
    /// `window.open` requests the Java side answers, by token.
    new_windows: HashMap<
        u64,
        (
            ICoreWebView2NewWindowRequestedEventArgs,
            ICoreWebView2Deferral,
        ),
    >,
    /// New windows waiting for their view's controller, by view.
    attach_waiting: HashMap<u32, u64>,
    /// Authentication and certificate events the Java side answers.
    pending: HashMap<u64, auth::Pending>,
    /// Camera and microphone requests of pages, by token.
    asked: HashMap<u64, permission::Asked>,
    captures: permission::Captures,
    /// The message ports pages hold.
    messages: messages::State,
    next_token: u64,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// Views whose navigation started and has not completed yet.
    static NAVIGATING: RefCell<std::collections::HashSet<u32>> =
        RefCell::new(std::collections::HashSet::new());
}

/// Asks DevTools for view `id`'s back/forward list (WebView2 has no API for
/// the list itself) and sends it as `historyList`, for copyBackForwardList.
fn request_history_list(id: u32, wv: &ICoreWebView2) {
    // SAFETY: a call on the live WebView on its UI thread; the handler is
    // owned by WebView2 until it runs.
    let _ = unsafe {
        wv.CallDevToolsProtocolMethod(
            w!("Page.getNavigationHistory"),
            w!("{}"),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, result| {
                if hr.is_ok()
                    && let Some(list) = history_list(id, &result)
                {
                    emit("historyList", list);
                }
                Ok(())
            })),
        )
    };
}

/// Runs `f` with the UI state; `None` when it is in use (re-entered from
/// a WebView2 callback) or gone.
fn with_ui<T>(f: impl FnOnce(&mut Ui) -> T) -> Option<T> {
    UI.with(|u| match u.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => {
            log(format_args!("UI state re-entered; call dropped"));
            None
        }
    })
}

fn emit(event: &str, fields: Value) {
    with_ui(|ui| ui.shared.emit(proto::event(event, fields)));
}

fn hs(s: &str) -> HSTRING {
    HSTRING::from(s)
}

/// Takes a WebView2 string (CoTaskMem) and frees it.
fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: WebView2 returned a NUL-terminated string allocated with
    // CoTaskMemAlloc; it is read once and freed.
    unsafe {
        let s = p.to_string().unwrap_or_default();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

macro_rules! get_str {
    ($obj:expr, $method:ident) => {{
        let mut p = PWSTR::null();
        // SAFETY: an out pointer for a WebView2 string.
        #[allow(unused_unsafe)]
        let _ = unsafe { $obj.$method(&mut p) };
        take_pwstr(p)
    }};
}

mod auth;
mod dark;
mod file_access;
mod messages;
mod permission;
mod print;

/// The name of a `COREWEBVIEW2_PROCESS_FAILED_KIND`.
fn failed_kind_name(kind: i32) -> &'static str {
    match kind {
        0 => "browserExited",
        1 => "rendererExited",
        2 => "rendererUnresponsive",
        3 => "frameRendererExited",
        4 => "utilityExited",
        5 => "sandboxHelperExited",
        6 => "gpuExited",
        7 => "pluginExited",
        8 => "pluginBrokerExited",
        _ => "unknown",
    }
}

/// What a failed process (`COREWEBVIEW2_PROCESS_FAILED_KIND`) means for the
/// view: its page is `gone` (its renderer, or the browser with it), its
/// renderer is `unresponsive`, or `none`: WebView2 starts a GPU, utility or
/// other helper process again by itself, and a frame of another site shows
/// an error where it was.
fn failure_effect(kind: i32) -> &'static str {
    match kind {
        0 | 1 => "gone",
        2 => "unresponsive",
        _ => "none",
    }
}

/// The browser of environment `generation` exited: the next view gets a new
/// environment, as this one's is of no use any more. Its other views report
/// the same exit, perhaps after that.
fn browser_exited(generation: u64) {
    with_ui(|ui| {
        if ui.env_generation == generation && ui.env_state == EnvState::Ready {
            ui.env = None;
            // Its captures ended with it.
            ui.captures = permission::Captures::default();
            ui.env_state = EnvState::None;
        }
    });
}

/// The name of a `COREWEBVIEW2_PROCESS_FAILED_REASON`.
fn failed_reason_name(reason: i32) -> &'static str {
    match reason {
        0 => "unexpected",
        1 => "unresponsive",
        2 => "terminated",
        3 => "crashed",
        4 => "launchFailed",
        5 => "outOfMemory",
        6 => "profileDeleted",
        _ => "unknown",
    }
}

/// Adds what the runtime says about a failed browser process to
/// `detail`: the reason, the exit code (a Windows status such as
/// 0xC0000022 for a denied access; 0x103, still running, for an
/// unresponsive renderer), the process description and the module the
/// failure came from, when the runtime reports them.
fn process_failure_detail(a: &ICoreWebView2ProcessFailedEventArgs, detail: &mut Value) {
    if let Ok(a2) = a.cast::<ICoreWebView2ProcessFailedEventArgs2>() {
        let mut reason = COREWEBVIEW2_PROCESS_FAILED_REASON::default();
        let mut code = 0i32;
        // SAFETY: getters of the event's arguments with out pointers.
        unsafe {
            let _ = a2.Reason(&mut reason);
            let _ = a2.ExitCode(&mut code);
        }
        detail["reason"] = json!(failed_reason_name(reason.0));
        detail["exitCode"] = json!(format!("{:#010x}", code as u32));
        let desc = get_str!(a2, ProcessDescription);
        if !desc.is_empty() {
            detail["process"] = json!(desc);
        }
    }
    if let Ok(a3) = a.cast::<ICoreWebView2ProcessFailedEventArgs3>() {
        let module = get_str!(a3, FailureSourceModulePath);
        if !module.is_empty() {
            detail["module"] = json!(module);
        }
    }
}

extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_WAKE => {
            drain();
            LRESULT(0)
        }
        WM_ADOPTED => {
            adopted(wp.0 as u32, lp.0 != 0);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == HELD_TIMER => {
            // SAFETY: stops this window's own timer.
            let _ = unsafe { KillTimer(Some(h), HELD_TIMER) };
            let id =
                with_ui(|ui| ui.views.iter().find(|(_, v)| v.hwnd == h).map(|(i, _)| *i)).flatten();
            if let Some(id) = id {
                flush_held(id, false);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == REFUSED_TIMER => {
            // SAFETY: stops this window's own timer.
            let _ = unsafe { KillTimer(Some(h), REFUSED_TIMER) };
            let id =
                with_ui(|ui| ui.views.iter().find(|(_, v)| v.hwnd == h).map(|(i, _)| *i)).flatten();
            if let Some(id) = id {
                refused_ended(id);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == permission::TIMER => {
            // SAFETY: stops this window's own timer.
            let _ = unsafe { KillTimer(Some(h), permission::TIMER) };
            let id =
                with_ui(|ui| ui.views.iter().find(|(_, v)| v.hwnd == h).map(|(i, _)| *i)).flatten();
            if let Some(id) = id {
                permission::ask(id);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == permission::SETTLE_TIMER || wp.0 == permission::AGAIN_TIMER => {
            // SAFETY: stops this window's own timer.
            let _ = unsafe { KillTimer(Some(h), wp.0) };
            if wp.0 == permission::SETTLE_TIMER {
                permission::settle();
            } else {
                permission::end_again();
            }
            LRESULT(0)
        }
        // A host window gets focus from a click: give it to the WebView.
        WM_SETFOCUS => {
            let c = with_ui(|ui| {
                ui.views
                    .values()
                    .find(|v| v.hwnd == h)
                    .and_then(|v| v.controller.clone())
            })
            .flatten();
            if let Some(c) = c {
                // SAFETY: a COM call on this thread.
                let _ = unsafe { c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
            }
            LRESULT(0)
        }
        // SAFETY: forwarding the message as received.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn register_classes() -> windows::core::Result<()> {
    // SAFETY: class registration with static strings and this module's
    // window procedure; registering twice fails harmlessly.
    unsafe {
        let inst = GetModuleHandleW(None)?;
        for class in [CLASS, WAKE_CLASS] {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassW(&wc);
        }
    }
    Ok(())
}

/// The UI thread's body.
pub(crate) fn run(shared: Arc<Shared>, started: Arc<(Mutex<bool>, Condvar)>) {
    let signal = || {
        let (m, c) = &*started;
        *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
        c.notify_all();
    };
    // SAFETY: thread setup calls without pointers.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok();
        // Pixels as the compositor and the app count them.
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if let Err(e) = register_classes() {
        log(format_args!("window classes: {e}"));
        signal();
        return;
    }
    // SAFETY: a message-only window of the class registered above.
    let wake = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WAKE_CLASS,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    };
    let wake = match wake {
        Ok(h) => h,
        Err(e) => {
            log(format_args!("message window: {e}"));
            signal();
            return;
        }
    };
    UI.with(|u| {
        *u.borrow_mut() = Some(Ui {
            shared: shared.clone(),
            env: None,
            env_state: EnvState::None,
            env_generation: 0,
            language: None,
            waiting: Vec::new(),
            views: HashMap::new(),
            requests: HashMap::new(),
            cookie_waiting: Vec::new(),
            new_windows: HashMap::new(),
            attach_waiting: HashMap::new(),
            pending: HashMap::new(),
            asked: HashMap::new(),
            captures: permission::Captures::default(),
            messages: messages::State::default(),
            next_token: 1,
        })
    });
    shared.wake.store(wake.0 as isize, Ordering::Release);
    signal();
    // Commands queued before the window existed.
    drain();
    let mut msg = MSG::default();
    // SAFETY: the standard message loop.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn drain() {
    let cmds = with_ui(|ui| ui.shared.take_commands()).unwrap_or_default();
    for (c, data) in cmds {
        command(c, data);
    }
}

/// Runs one command (or queues it until what it needs exists).
fn command(c: Command, data: Vec<u8>) {
    match c {
        Command::Version | Command::Profile { .. } => {}
        Command::Reclip => {
            let views: Vec<(HWND, Option<ICoreWebView2Controller>, Bounds)> = with_ui(|ui| {
                ui.views
                    .values()
                    .map(|v| (v.hwnd, v.controller.clone(), v.bounds.clone()))
                    .collect()
            })
            .unwrap_or_default();
            for (h, c, b) in views {
                place(h, c.as_ref(), &b);
            }
        }
        Command::Rehome => rehome(),
        Command::InUse => permission::in_use_changed(),
        Command::Create {
            id,
            bounds,
            settings,
            language,
        } => create(id, bounds, settings, language, data),
        Command::Resource {
            token,
            status,
            mime,
            reason,
            encoding,
            headers,
            cors,
            pass,
            more: _,
            body,
        } => {
            // No status (an app's response without one): 200, as Android.
            let status = if status < 100 { 200 } else { status };
            let answer = (!pass).then(|| Answer {
                status,
                reason: reason
                    .filter(|r| !r.is_empty())
                    .unwrap_or_else(|| proto::reason_phrase(status).into()),
                headers: proto::response_headers(&mime, encoding.as_deref(), &headers, cors),
                body: body.0.unwrap_or_else(|| crate::body::Body::complete(data)),
            });
            answer_resource(token, answer)
        }
        // Normally taken by `jni::call`; sent to the host directly (tests),
        // the chunk still goes to its body.
        Command::ResourceData { token, end, failed } => {
            crate::body::data(token, data, end, failed);
        }
        Command::JsReply { token, result } => {
            answer_request(token, 200, "application/json", result.as_bytes(), true)
        }
        Command::CookieSet { .. } | Command::CookieGet { .. } | Command::CookieRemove { .. } => {
            cookie(c)
        }
        Command::Destroy { id } => destroy(id),
        Command::NewWindow { token, view } => new_window(token, view),
        Command::HttpAuth {
            token,
            user,
            password,
        } => auth::answer_auth(token, user, password),
        Command::SslError { token, proceed } => auth::answer_ssl(token, proceed),
        Command::ClientCert { token, abort } => auth::answer_cert(token, abort),
        Command::Permission {
            token,
            video,
            audio,
        } => permission::answer(token, video, audio),
        other => {
            let Some(id) = view_of(&other) else { return };
            // Commands for a view whose controller is not ready wait.
            let ready = with_ui(|ui| match ui.views.get_mut(&id) {
                Some(v) if v.webview.is_some() => Some(true),
                Some(v) => {
                    v.queued.push((other.clone(), data.clone()));
                    Some(false)
                }
                None => None,
            })
            .flatten();
            match ready {
                Some(true) => view_command(id, other, data),
                Some(false) => {}
                None => {
                    if let Command::Pdf { token, .. } = other {
                        print::answer(token, Err("no such view".into()));
                    }
                    log(format_args!("command for unknown view {id}"));
                }
            }
        }
    }
}

fn view_of(c: &Command) -> Option<u32> {
    Some(match c {
        Command::Bounds { id, .. }
        | Command::Settings { id, .. }
        | Command::Load { id, .. }
        | Command::Post { id, .. }
        | Command::PostMessage { id, .. }
        | Command::PortMessage { id, .. }
        | Command::PortClose { id, .. }
        | Command::LoadData { id, .. }
        | Command::Navigate { id, .. }
        | Command::Eval { id, .. }
        | Command::Pdf { id, .. }
        | Command::Back { id }
        | Command::Forward { id }
        | Command::Reload { id }
        | Command::Stop { id }
        | Command::Override { id, .. }
        | Command::AddInterface { id, .. }
        | Command::RemoveInterface { id, .. }
        | Command::Focus { id }
        | Command::Key { id, .. }
        | Command::Input { id, .. }
        | Command::Intercept { id, .. }
        | Command::ClearSsl { id }
        | Command::Create { id, .. }
        | Command::Destroy { id } => *id,
        _ => return None,
    })
}

// --- environment and views ---------------------------------------------------------

fn ensure_environment() {
    let start = with_ui(|ui| {
        if ui.env_state == EnvState::None {
            ui.env_state = EnvState::Creating;
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if !start {
        return;
    }
    let Some(cfg) = crate::host::config() else {
        environment_ready(
            None,
            "the WebView host is not configured (no user data folder)".into(),
        );
        return;
    };
    crate::start_wait::watch();
    let options = CoreWebView2EnvironmentOptions::default();
    let language = with_ui(|ui| ui.language.clone()).flatten();
    if let Some(l) = language {
        // SAFETY: setter of the options object made above.
        unsafe { options.set_language(l) };
    }
    let arguments = browser_arguments(crate::host::local_network(), cfg.proxy);
    // SAFETY: setter of the options object made above.
    unsafe { options.set_additional_browser_arguments(arguments) };
    let folder = hs(&crate::host::user_data(cfg).display().to_string());
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(|hr, env| {
        match (hr, env) {
            (Ok(()), Some(e)) => environment_ready(Some(e), String::new()),
            (r, _) => environment_ready(None, format!("{r:?}")),
        }
        Ok(())
    }));
    let options: ICoreWebView2EnvironmentOptions = options.into();
    // SAFETY: all arguments live across the call; the handler is a COM
    // object WebView2 keeps.
    let r = unsafe {
        crate::loader::create_environment(
            PCWSTR::null(),
            PCWSTR(folder.as_ptr()),
            &options,
            &handler,
        )
    };
    if let Err(e) = r {
        environment_ready(None, format!("WebView2 runtime unavailable: {e}"));
    }
}

fn environment_ready(env: Option<ICoreWebView2Environment>, error: String) {
    let waiting = with_ui(|ui| {
        ui.env_state = if env.is_some() {
            ui.env_generation += 1;
            EnvState::Ready
        } else {
            log(format_args!("environment: {error}"));
            EnvState::Failed(error.clone())
        };
        ui.env = env;
        std::mem::take(&mut ui.waiting)
    })
    .unwrap_or_default();
    for (c, d) in waiting {
        command(c, d);
    }
}

fn create(id: u32, bounds: Bounds, settings: Settings, language: Option<String>, data: Vec<u8>) {
    let state = with_ui(|ui| {
        if ui.language.is_none() {
            ui.language = language.clone();
        }
        match &ui.env_state {
            EnvState::Ready => Ok(true),
            EnvState::Failed(e) => Err(e.clone()),
            _ => {
                ui.waiting.push((
                    Command::Create {
                        id,
                        bounds: bounds.clone(),
                        settings: settings.clone(),
                        language: language.clone(),
                    },
                    data.clone(),
                ));
                Ok(false)
            }
        }
    });
    match state {
        Some(Ok(true)) => {}
        Some(Ok(false)) => {
            ensure_environment();
            return;
        }
        Some(Err(e)) => {
            not_created(id, e);
            return;
        }
        None => return,
    }
    let placement = placement(id, &crate::host::place(bounds.window).parent);
    let (ex_style, style, parent) = host_window_style(&placement);
    // SAFETY: a hidden window of the class registered by this thread: a
    // popup, or a child of the app's own task window (a stale parent
    // handle makes the call fail).
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            CLASS,
            w!("Andruna WebView"),
            style,
            bounds.x,
            bounds.y,
            bounds.width.max(1),
            bounds.height.max(1),
            parent.map(|p| HWND(p as *mut _)),
            None,
            None,
            None,
        )
    };
    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => {
            not_created(id, e.to_string());
            return;
        }
    };
    with_ui(|ui| {
        ui.views.insert(
            id,
            View {
                hwnd,
                generation: 0,
                controller: None,
                webview: None,
                bounds,
                settings,
                ask_override: false,
                own: VecDeque::new(),
                refused: None,
                after_refused: Vec::new(),
                docs: HashMap::new(),
                interfaces: HashMap::new(),
                queued: Vec::new(),
                intercept: false,
                main_nav: None,
                source: String::new(),
                nav: None,
                nav_id: 0,
                note: auth::NavNote::None,
                auth_tried: HashSet::new(),
                auth_resume: false,
                held: None,
                dark: (false, false),
            },
        )
    });
    match placement {
        Placement::TopLevel => {
            adopted(id, false);
            return;
        }
        // A child of the app's own window already: nothing to adopt.
        Placement::Child(_) => {
            placed(id);
            return;
        }
        Placement::Adopted => {}
    }
    // The compositor reparents the window and sends it messages: wait for
    // its answer on another thread while this one pumps.
    let raw = hwnd.0 as isize;
    let parent = crate::host::place(0).parent;
    let wake_hwnd = with_ui(|ui| ui.shared.wake.load(Ordering::Acquire)).unwrap_or(0);
    let spawned = std::thread::Builder::new()
        .name("andruna-webview-adopt".into())
        .spawn(move || {
            let ok = match parent {
                Parent::Adopted(a) => a(raw),
                _ => false,
            };
            // SAFETY: posting to this module's message window.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(wake_hwnd as *mut _)),
                    WM_ADOPTED,
                    WPARAM(id as usize),
                    LPARAM(ok as isize),
                )
            };
        });
    if spawned.is_err() {
        adopted(id, false);
    }
}

/// View `id` cannot be shown. The cookie calls that wait for a view get
/// their answer when the hidden view for them is the one: an app that
/// waits for it (`removeAllCookies`) would wait forever otherwise.
fn not_created(id: u32, error: String) {
    progress::report(Progress::Unavailable(error.clone()));
    emit("created", json!({"id": id, "ok": false, "error": error}));
    if id != COOKIE_VIEW {
        return;
    }
    destroy(id);
    let waiting = with_ui(|ui| std::mem::take(&mut ui.cookie_waiting)).unwrap_or_default();
    for c in waiting {
        if let Command::CookieSet { token, .. }
        | Command::CookieGet { token, .. }
        | Command::CookieRemove { token, .. } = c
        {
            emit("cookieDone", json!({"token": token, "ok": false}));
        }
    }
}

/// How a view's host window is placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    /// A top-level window of this process.
    TopLevel,
    /// A popup that another process adopts into the task window.
    Adopted,
    /// A child of this window (the app's own task window) from its
    /// creation.
    Child(isize),
}

/// Where view `id`'s host window goes under the process's configuration.
/// The hidden view that holds the cookie manager stays top-level.
pub(crate) fn placement(id: u32, parent: &Parent) -> Placement {
    match parent {
        _ if id == COOKIE_VIEW => Placement::TopLevel,
        Parent::Adopted(_) => Placement::Adopted,
        Parent::Window(h) => Placement::Child(*h),
        Parent::Hidden | Parent::None => Placement::TopLevel,
    }
}

/// The process's own window opened or is about to close: every view's host
/// window becomes a child of it, or a hidden popup. The controllers stay:
/// their window is the host window.
fn rehome() {
    let change = crate::host::last_change();
    let views: Vec<(u32, HWND, Option<ICoreWebView2Controller>, Bounds)> = with_ui(|ui| {
        ui.views
            .iter()
            .map(|(id, v)| (*id, v.hwnd, v.controller.clone(), v.bounds.clone()))
            .collect()
    })
    .unwrap_or_default();
    for (id, hwnd, controller, bounds) in views {
        if move_home(id, hwnd, bounds.window) {
            place(hwnd, controller.as_ref(), &bounds);
        }
    }
    crate::host::moved(change);
}

/// Puts the host window of view `id` into the task window the view is in
/// ([`Bounds::window`]) unless it is there, hidden until it is placed.
/// False: it was not moved, and stays hidden.
fn move_home(id: u32, hwnd: HWND, window: u32) -> bool {
    let to = match placement(id, &crate::host::place(window).parent) {
        Placement::Child(h) => Some(h),
        Placement::TopLevel => None,
        // A window of sysd's is there for the life of the process.
        Placement::Adopted => return true,
    };
    // SAFETY: style and parent changes of this thread's own window; a
    // stale parent handle makes SetParent fail, which leaves the window
    // hidden.
    unsafe {
        let child = GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CHILD.0 != 0;
        let now = child
            .then(|| GetParent(hwnd).ok())
            .flatten()
            .map(|p| p.0 as isize);
        if child && now == to {
            return true;
        }
        let style = |from: WINDOW_STYLE, to: WINDOW_STYLE| {
            let st = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            SetWindowLongW(hwnd, GWL_STYLE, ((st & !from.0) | to.0) as i32);
        };
        let _ = ShowWindow(hwnd, SW_HIDE);
        match to {
            Some(h) => {
                style(WS_POPUP, WS_CHILD | WS_CLIPSIBLINGS);
                if let Err(e) = SetParent(hwnd, Some(HWND(h as *mut _))) {
                    log(format_args!("view {id}: not moved to the window: {e}"));
                    return false;
                }
            }
            None if child => {
                if let Err(e) = SetParent(hwnd, None) {
                    log(format_args!("view {id}: not taken out of the window: {e}"));
                }
                style(WS_CHILD, WS_POPUP);
            }
            None => {}
        }
    }
    true
}

/// The extended style, style and parent a host window is created with:
/// hidden in every case (placing it shows it).
pub(crate) fn host_window_style(p: &Placement) -> (WINDOW_EX_STYLE, WINDOW_STYLE, Option<isize>) {
    match *p {
        Placement::Child(parent) => (
            WS_EX_NOPARENTNOTIFY,
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            Some(parent),
        ),
        Placement::TopLevel | Placement::Adopted => (
            WS_EX_NOPARENTNOTIFY | WS_EX_TOOLWINDOW,
            WS_POPUP | WS_CLIPCHILDREN,
            None,
        ),
    }
}

/// The adoption ended (a child of the task window when `child`); a
/// top-level host window comes here without one.
fn adopted(id: u32, child: bool) {
    let Some(hwnd) = with_ui(|ui| ui.views.get(&id).map(|v| v.hwnd)).flatten() else {
        return;
    };
    if child {
        // SAFETY: style change of this thread's own window.
        unsafe {
            let st = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let st = (st & !WS_POPUP.0) | WS_CHILD.0 | WS_CLIPSIBLINGS.0;
            SetWindowLongW(hwnd, GWL_STYLE, st as i32);
        }
    } else if placement(id, &crate::host::place(0).parent) == Placement::Adopted {
        log(format_args!(
            "view {id}: the task window did not take its window"
        ));
    }
    placed(id);
}

/// The host window is where it stays: puts it at the view's frame and
/// creates the controller in it.
fn placed(id: u32) {
    let Some((hwnd, bounds)) =
        with_ui(|ui| ui.views.get(&id).map(|v| (v.hwnd, v.bounds.clone()))).flatten()
    else {
        return;
    };
    place(hwnd, None, &bounds);
    let env = with_ui(|ui| {
        if let Some(v) = ui.views.get_mut(&id) {
            v.generation = ui.env_generation;
        }
        ui.env.clone()
    })
    .flatten();
    let Some(env) = env else {
        not_created(id, "no environment".into());
        return;
    };
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, c| {
        match (hr, c) {
            (Ok(()), Some(c)) => controller_ready(id, c),
            (r, _) => not_created(id, format!("{r:?}")),
        }
        Ok(())
    }));
    // SAFETY: a COM call on this thread with a live window and handler.
    if let Err(e) = unsafe { env.CreateCoreWebView2Controller(hwnd, &handler) } {
        not_created(id, e.to_string());
    }
}

/// The part of a view's window to show, in its own coordinates: its
/// visible part (`clip`) without the task's surfaces drawn above its
/// window (occluders in client pixels, the lowest first, ADR 0116: those
/// after its window's own surface, or all when that is the main one, which
/// is not among them) and without the parts
/// views of its own window draw over (`holes`). `None`: all of it.
pub(crate) fn window_region(
    b: &Bounds,
    occluders: &[(u64, [i32; 4])],
) -> Option<([i32; 4], Vec<[i32; 4]>)> {
    let base = b.clip.unwrap_or([0, 0, b.width, b.height]);
    let overlaps =
        |o: &[i32; 4]| o[0] < base[2] && o[2] > base[0] && o[1] < base[3] && o[3] > base[1];
    let mut holes: Vec<[i32; 4]> = if b.main {
        let own = occluders.iter().position(|(id, _)| *id == b.surface);
        occluders[own.map_or(0, |i| i + 1)..]
            .iter()
            .map(|(_, o)| [o[0] - b.x, o[1] - b.y, o[2] - b.x, o[3] - b.y])
            .filter(overlaps)
            .collect()
    } else {
        Vec::new()
    };
    holes.extend(b.holes.iter().copied().filter(overlaps));
    (b.clip.is_some() || !holes.is_empty()).then_some((base, holes))
}

/// A view's frame (app pixels) in the task window's client pixels: moved
/// by the app area's origin and scaled by its scale, with its visible part
/// and holes scaled, and its visible part cut to the area (ADR 0163), so
/// the view's window never covers the title bar, its caption buttons and
/// drag area, or the bottom bar. Without an area: `b` as it is for a
/// top-level window (`in_task_window` false), hidden for a view in a task
/// window until the compositor sends the area.
pub(crate) fn to_client(b: &Bounds, area: Option<ContentArea>, in_task_window: bool) -> Bounds {
    let Some(a) = area else {
        return Bounds {
            visible: b.visible && !in_task_window,
            ..b.clone()
        };
    };
    let s = |v: i32| (v as f32 * a.scale).round() as i32;
    let r = |q: [i32; 4]| [s(q[0]), s(q[1]), s(q[2]), s(q[3])];
    let (x, y) = (a.rect[0] + s(b.x), a.rect[1] + s(b.y));
    let (width, height) = (s(b.width.max(0)), s(b.height.max(0)));
    let shown = b.clip.map_or([0, 0, width, height], r);
    let clip = [
        shown[0].max(a.rect[0] - x),
        shown[1].max(a.rect[1] - y),
        shown[2].min(a.rect[2] - x),
        shown[3].min(a.rect[3] - y),
    ];
    let empty = clip[0] >= clip[2] || clip[1] >= clip[3];
    Bounds {
        x,
        y,
        width,
        height,
        visible: b.visible && !empty,
        clip: (clip != [0, 0, width, height] && !empty).then_some(clip),
        main: b.main,
        holes: b.holes.iter().copied().map(r).collect(),
        window: b.window,
        surface: b.surface,
    }
}

/// Moves and shows or hides a host window and its controller; `b` is the
/// view's frame in app pixels.
fn place(hwnd: HWND, controller: Option<&ICoreWebView2Controller>, b: &Bounds) {
    // Shown without a task window only where there never is one (tests).
    let home = crate::host::place(b.window);
    let in_task_window = !matches!(home.parent, Parent::None);
    let b = &to_client(b, home.area, in_task_window);
    let (w, h) = (b.width.max(0), b.height.max(0));
    let show = b.visible && w > 0 && h > 0;
    // SAFETY: Win32 calls on this thread's own window; the region is
    // handed to the window (SetWindowRgn owns it).
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            b.x,
            b.y,
            w.max(1),
            h.max(1),
            SWP_NOACTIVATE | if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW },
        );
        match window_region(b, &home.occluders) {
            Some((base, holes)) if show => {
                let rgn = CreateRectRgn(base[0], base[1], base[2], base[3]);
                for o in holes {
                    let hole = CreateRectRgn(o[0], o[1], o[2], o[3]);
                    CombineRgn(Some(rgn), Some(rgn), Some(hole), RGN_DIFF);
                    let _ = DeleteObject(hole.into());
                }
                SetWindowRgn(hwnd, Some(rgn), true);
            }
            _ => {
                SetWindowRgn(hwnd, None, true);
            }
        }
        if let Some(c) = controller {
            let _ = c.SetBounds(RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            });
            let _ = c.SetIsVisible(show);
        }
    }
}

fn apply_settings(c: &ICoreWebView2Controller, wv: &ICoreWebView2, s: &Settings) {
    // SAFETY: COM calls on this thread; interfaces from the controller.
    unsafe {
        if let Ok(st) = wv.Settings() {
            let _ = st.SetIsScriptEnabled(s.javascript);
            let _ = st.SetIsZoomControlEnabled(s.zoom);
            let _ = st.SetAreDevToolsEnabled(s.debugging);
            let _ = st.SetIsStatusBarEnabled(false);
            let _ = st.SetAreDefaultScriptDialogsEnabled(true);
            if let Some(ua) = &s.user_agent
                && let Ok(st2) = st.cast::<ICoreWebView2Settings2>()
            {
                let _ = st2.SetUserAgent(&hs(ua));
            }
            if let Ok(st3) = st.cast::<ICoreWebView2Settings3>() {
                // An app's WebView has no browser shortcuts (find, print,
                // reload keys).
                let _ = st3.SetAreBrowserAcceleratorKeysEnabled(false);
            }
        }
        if let Ok(c2) = c.cast::<ICoreWebView2Controller2>() {
            let _ = c2.SetDefaultBackgroundColor(background_color(s.background));
        }
        if let Ok(c3) = c.cast::<ICoreWebView2Controller3>() {
            let _ = c3.SetShouldDetectMonitorScaleChanges(false);
            if s.scale > 0.0 {
                let _ = c3.SetRasterizationScale(s.scale);
            }
        }
    }
}

/// The WebView2 base color for `setBackgroundColor`'s ARGB color: WebView2
/// takes only fully transparent or opaque colors, so any alpha above 0 is
/// shown opaque; none set is white.
pub(crate) fn background_color(argb: Option<u32>) -> COREWEBVIEW2_COLOR {
    let c = argb.unwrap_or(0xFFFF_FFFF);
    let a = (c >> 24) as u8;
    COREWEBVIEW2_COLOR {
        A: if a == 0 { 0 } else { 255 },
        R: (c >> 16) as u8,
        G: (c >> 8) as u8,
        B: c as u8,
    }
}

fn controller_ready(id: u32, c: ICoreWebView2Controller) {
    // SAFETY: a COM getter on this thread.
    let wv = match unsafe { c.CoreWebView2() } {
        Ok(w) => w,
        Err(e) => {
            not_created(id, e.to_string());
            return;
        }
    };
    let found = with_ui(|ui| {
        ui.views.get_mut(&id).map(|v| {
            v.controller = Some(c.clone());
            v.webview = Some(wv.clone());
            (
                v.hwnd,
                v.bounds.clone(),
                v.settings.clone(),
                std::mem::take(&mut v.queued),
            )
        })
    })
    .flatten();
    let Some((hwnd, bounds, settings, queued)) = found else {
        // Destroyed while the controller was created.
        // SAFETY: a COM call on this thread.
        let _ = unsafe { c.Close() };
        return;
    };
    apply_settings(&c, &wv, &settings);
    dark::light_profile(&wv);
    // Before the queued commands below navigate.
    dark::update(id, &wv);
    place(hwnd, Some(&c), &bounds);
    if let Err(e) = add_handlers(id, &wv) {
        log(format_args!("view {id}: event handlers: {e}"));
    }
    if settings.universal_access {
        file_access::set(&wv, true);
    }
    if let Err(e) = add_controller_handlers(id, &c) {
        log(format_args!("view {id}: key handler: {e}"));
    }
    // A window.open waiting for this view shows in it (before anything
    // navigates it).
    if let Some(token) = with_ui(|ui| ui.attach_waiting.remove(&id)).flatten() {
        attach_new_window(token, Some(&wv));
    }
    emit("created", json!({"id": id, "ok": true}));
    if id != COOKIE_VIEW {
        progress::visible(bounds.visible);
    }
    with_ui(|ui| {
        let ready: Vec<Command> = std::mem::take(&mut ui.cookie_waiting);
        ready
    })
    .unwrap_or_default()
    .into_iter()
    .for_each(cookie);
    for (q, d) in queued {
        view_command(id, q, d);
    }
}

fn destroy(id: u32) {
    auth::drop_view(id);
    permission::cancel(id);
    messages::drop_view(id);
    let v = with_ui(|ui| ui.views.remove(&id)).flatten();
    if let Some(v) = v {
        // SAFETY: COM and Win32 calls on this thread's own objects.
        unsafe {
            if let Some(c) = v.controller {
                let _ = c.Close();
            }
            let _ = DestroyWindow(v.hwnd);
        }
    }
}

fn interface_script(name: &str, methods: &[String]) -> String {
    let n = serde_json::to_string(name).unwrap_or_default();
    let m = serde_json::to_string(methods).unwrap_or_default();
    let b = serde_json::to_string(url::BRIDGE_ORIGIN).unwrap_or_default();
    format!(
        "(function(){{var n={n},ms={m},b={b},o={{}};\
         ms.forEach(function(m){{o[m]=function(){{\
         var x=new XMLHttpRequest();\
         x.open('POST',b+'/'+encodeURIComponent(n)+'/'+encodeURIComponent(m),false);\
         x.setRequestHeader('Content-Type','text/plain');\
         x.send(JSON.stringify(Array.prototype.slice.call(arguments)));\
         var r=JSON.parse(x.responseText);\
         if(r.error!==undefined)throw new Error(r.error);\
         return r.value;}};}});\
         try{{Object.defineProperty(window,n,{{value:o,configurable:true,writable:true}});}}\
         catch(e){{window[n]=o;}}}})();"
    )
}

/// Whether the command starts a navigation.
fn navigates(c: &Command) -> bool {
    matches!(
        c,
        Command::Load { .. }
            | Command::Post { .. }
            | Command::LoadData { .. }
            | Command::Navigate { .. }
            | Command::Back { .. }
            | Command::Forward { .. }
            | Command::Reload { .. }
    )
}

/// The refused navigation ended: what the app loads instead starts now.
fn refused_ended(id: u32) {
    let next = with_ui(|ui| {
        let v = ui.views.get_mut(&id)?;
        v.refused.take()?;
        // SAFETY: stops this view's own timer.
        let _ = unsafe { KillTimer(Some(v.hwnd), REFUSED_TIMER) };
        Some(std::mem::take(&mut v.after_refused))
    })
    .flatten()
    .unwrap_or_default();
    for (c, data) in next {
        view_command(id, c, data);
    }
}

fn view_command(id: u32, c: Command, data: Vec<u8>) {
    if navigates(&c) {
        let wait = with_ui(|ui| {
            ui.views
                .get(&id)
                .is_some_and(|v| v.refused.is_some() && v.webview.is_some())
        })
        .unwrap_or(false);
        if wait {
            with_ui(|ui| {
                if let Some(v) = ui.views.get_mut(&id) {
                    v.after_refused.push((c, data));
                }
            });
            return;
        }
    }
    let Some((hwnd, controller, wv)) = with_ui(|ui| {
        ui.views
            .get(&id)
            .and_then(|v| Some((v.hwnd, v.controller.clone()?, v.webview.clone()?)))
    })
    .flatten() else {
        if let Command::Pdf { token, .. } = c {
            print::answer(token, Err("the view is gone or was not created".into()));
        }
        return;
    };
    // SAFETY: (the whole match) COM calls on this thread with arguments that
    // live across each call.
    unsafe {
        match c {
            Command::Bounds { mut bounds, .. } => {
                let was = with_ui(|ui| {
                    ui.views.get_mut(&id).map(|v| {
                        let was = v.bounds.window;
                        if bounds.window == 0 {
                            // Not in a window now: it stays where it is.
                            bounds.window = was;
                            bounds.surface = v.bounds.surface;
                        }
                        v.bounds = bounds.clone();
                        was
                    })
                })
                .flatten();
                // The app may show the view in another of its windows.
                if was == Some(bounds.window) || move_home(id, hwnd, bounds.window) {
                    place(hwnd, Some(&controller), &bounds);
                }
                progress::visible(bounds.visible);
            }
            Command::Settings { settings, .. } => {
                apply_settings(&controller, &wv, &settings);
                let was = with_ui(|ui| {
                    ui.views.get_mut(&id).map(|v| {
                        let was = v.settings.universal_access;
                        v.settings = settings.clone();
                        was
                    })
                })
                .flatten();
                if was.is_some_and(|w| w != settings.universal_access) {
                    file_access::set(&wv, settings.universal_access);
                }
                dark::update(id, &wv);
            }
            Command::Load {
                url: u, headers, ..
            } => {
                progress::report(Progress::Requested);
                let target = url::to_browser(&u);
                set_own(id, &target);
                if headers.is_empty() {
                    if let Err(e) = wv.Navigate(&hs(&target)) {
                        navigation_failed(id, &u, &e.to_string());
                    }
                } else {
                    load_request(id, &wv, &u, &target, &headers, None);
                }
            }
            Command::Post { url: u, .. } => {
                progress::report(Progress::Requested);
                set_own(id, &u);
                let headers = [(
                    "Content-Type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                )];
                load_request(id, &wv, &u, &u, &headers, Some(&data));
            }
            c @ (Command::PostMessage { .. }
            | Command::PortMessage { .. }
            | Command::PortClose { .. }) => messages::command(id, &wv, c, data),
            Command::Navigate { url: u, .. } => {
                let target = url::to_browser(&u);
                begin_own(id, &target, || wv.Navigate(&hs(&target)));
            }
            Command::LoadData { base_url, mime, .. } => {
                let base =
                    base_url.filter(|b| !b.is_empty() && !b.eq_ignore_ascii_case("about:blank"));
                match base {
                    None => {
                        let text = String::from_utf8_lossy(&data);
                        begin_own(id, "", || {
                            if mime.starts_with("text/html") {
                                wv.NavigateToString(&hs(&text))
                            } else {
                                wv.Navigate(&hs(&format!(
                                    "data:{mime};charset=utf-8,{}",
                                    percent_encode(&data)
                                )))
                            }
                        });
                    }
                    Some(b) => {
                        let target = url::to_browser(&b);
                        let key = target.split('#').next().unwrap_or("").to_string();
                        if !key.starts_with(url::FILE_ORIGIN) {
                            let _ = wv.AddWebResourceRequestedFilter(
                                &hs(&key),
                                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                            );
                        }
                        with_ui(|ui| {
                            if let Some(v) = ui.views.get_mut(&id) {
                                v.docs.insert(key, (mime, data));
                            }
                        });
                        begin_own(id, &target, || wv.Navigate(&hs(&target)));
                    }
                }
            }
            Command::Eval { token, script, .. } => {
                let h = ExecuteScriptCompletedHandler::create(Box::new(move |hr, result| {
                    let r = if hr.is_ok() { result } else { "null".into() };
                    emit("evalResult", json!({"token": token, "result": r}));
                    Ok(())
                }));
                if wv.ExecuteScript(&hs(&script), &h).is_err() {
                    emit("evalResult", json!({"token": token, "result": "null"}));
                }
            }
            Command::Pdf {
                token,
                width,
                height,
                margins,
                pages,
                ..
            } => print::to_pdf(
                &wv,
                token,
                &print::Paper {
                    width,
                    height,
                    margins,
                    pages,
                },
            ),
            Command::Back { .. } => {
                let _ = wv.GoBack();
            }
            Command::Forward { .. } => {
                let _ = wv.GoForward();
            }
            Command::Reload { .. } => {
                let _ = wv.Reload();
            }
            Command::Stop { .. } => {
                with_ui(|ui| {
                    if let Some(v) = ui.views.get_mut(&id) {
                        v.after_refused.clear();
                        v.own.clear();
                    }
                });
                let _ = wv.Stop();
            }
            Command::Override { ask, .. } => {
                with_ui(|ui| {
                    if let Some(v) = ui.views.get_mut(&id) {
                        v.ask_override = ask;
                    }
                });
            }
            Command::AddInterface { name, methods, .. } => {
                let script = interface_script(&name, &methods);
                with_ui(|ui| {
                    if let Some(v) = ui.views.get_mut(&id) {
                        v.interfaces.insert(name.clone(), None);
                    }
                });
                let n = name.clone();
                let h = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                    move |hr, sid| {
                        if hr.is_ok() {
                            with_ui(|ui| {
                                if let Some(v) = ui.views.get_mut(&id)
                                    && let Some(slot) = v.interfaces.get_mut(&n)
                                {
                                    *slot = Some(sid);
                                }
                            });
                        }
                        Ok(())
                    },
                ));
                let _ = wv.AddScriptToExecuteOnDocumentCreated(&hs(&script), &h);
            }
            Command::RemoveInterface { name, .. } => {
                let sid = with_ui(|ui| {
                    ui.views
                        .get_mut(&id)
                        .and_then(|v| v.interfaces.remove(&name))
                        .flatten()
                })
                .flatten();
                if let Some(sid) = sid {
                    let _ = wv.RemoveScriptToExecuteOnDocumentCreated(&hs(&sid));
                }
            }
            Command::Key {
                down,
                key,
                code,
                text,
                windows_key,
                modifiers,
                ..
            } => {
                let params = key_event_params(down, &key, &code, &text, windows_key, modifiers);
                let _ = wv.CallDevToolsProtocolMethod(
                    w!("Input.dispatchKeyEvent"),
                    &hs(&params),
                    &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(()))),
                );
            }
            Command::Input { method, params, .. } => {
                if input_method_allowed(&method) {
                    let _ = wv.CallDevToolsProtocolMethod(
                        &hs(&method),
                        &hs(&params),
                        &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                            |_, _| Ok(()),
                        )),
                    );
                } else {
                    log(format_args!("input method {method} refused"));
                }
            }
            Command::Focus { .. } => {
                let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
            Command::Intercept { on, .. } => {
                let was = with_ui(|ui| {
                    ui.views
                        .get_mut(&id)
                        .map(|v| std::mem::replace(&mut v.intercept, on))
                })
                .flatten()
                .unwrap_or(on);
                if was != on {
                    set_intercept_filter(&wv, on);
                }
            }
            Command::ClearSsl { .. } => auth::clear_ssl(&wv),
            _ => {}
        }
    }
}

/// Loads `target` with the app's headers: with GET, or with POST and the
/// body `post`.
fn load_request(
    id: u32,
    wv: &ICoreWebView2,
    app_url: &str,
    target: &str,
    headers: &[(String, String)],
    post: Option<&[u8]>,
) {
    let env = with_ui(|ui| ui.env.clone()).flatten();
    let mut text = String::new();
    for (k, v) in headers {
        // A header line cannot carry line breaks.
        if k.contains(['\r', '\n', ':']) || v.contains(['\r', '\n']) {
            continue;
        }
        text.push_str(&format!("{k}: {v}\r\n"));
    }
    // SAFETY: COM calls on this thread with arguments that live across
    // each call.
    let r = unsafe {
        (|| -> windows::core::Result<()> {
            let env2: ICoreWebView2Environment2 = env
                .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?
                .cast()?;
            let (method, body) = match post {
                None => (w!("GET"), None),
                Some(b) => {
                    let s = SHCreateMemStream(Some(b))
                        .ok_or(windows::Win32::Foundation::E_OUTOFMEMORY)?;
                    (w!("POST"), Some(s))
                }
            };
            let req =
                env2.CreateWebResourceRequest(&hs(target), method, body.as_ref(), &hs(&text))?;
            wv.cast::<ICoreWebView2_2>()?
                .NavigateWithWebResourceRequest(&req)
        })()
    };
    if let Err(e) = r {
        if post.is_some() {
            // Never loaded without its body.
            navigation_failed(id, app_url, &e.to_string());
            return;
        }
        // SAFETY: as above.
        if let Err(e) = unsafe { wv.Navigate(&hs(target)) } {
            navigation_failed(id, app_url, &e.to_string());
        }
    }
}

fn navigation_failed(id: u32, app_url: &str, why: &str) {
    // It never begins.
    with_ui(|ui| ui.views.get_mut(&id).and_then(|v| v.own.pop_back()));
    progress::report(Progress::NotLoaded(0));
    emit(
        "error",
        json!({"id": id, "url": app_url, "code": -12, "description": why}),
    );
}

/// The app starts a navigation to `url` (empty: a document of its own).
fn set_own(id: u32, url: &str) {
    with_ui(|ui| {
        if let Some(v) = ui.views.get_mut(&id) {
            v.own.push_back(url.to_string());
        }
    });
}

/// Starts a navigation of the app's to `url`; one that WebView2 does not
/// take never begins.
fn begin_own(id: u32, url: &str, go: impl FnOnce() -> windows::core::Result<()>) {
    set_own(id, url);
    if let Err(e) = go() {
        log(format_args!("a load was not taken: {e}"));
        with_ui(|ui| ui.views.get_mut(&id).and_then(|v| v.own.pop_back()));
    }
}

/// Whether the navigation that begins is one the app started, which it then
/// takes off the list, with those before it that never began. (WebView2
/// calls the app's navigations user initiated, so that tells nothing.)
fn take_own(own: &mut VecDeque<String>, url: &str, redirect: bool) -> bool {
    if redirect {
        return false;
    }
    let same = |o: &String| o.trim_end_matches('/') == url.trim_end_matches('/');
    match own.iter().position(same) {
        Some(i) => {
            own.drain(..=i);
            true
        }
        // The browser writes some URLs in another way.
        None => own.pop_front().is_some(),
    }
}

fn percent_encode(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len());
    for &c in b {
        if c.is_ascii_alphanumeric() || b"-_.~".contains(&c) {
            s.push(c as char);
        } else {
            s.push_str(&format!("%{c:02X}"));
        }
    }
    s
}

// --- WebView2 events --------------------------------------------------------------

fn uri_of_nav_start(a: &ICoreWebView2NavigationStartingEventArgs) -> String {
    get_str!(a, Uri)
}

fn add_handlers(id: u32, wv: &ICoreWebView2) -> windows::core::Result<()> {
    let mut token = Default::default();
    // SAFETY: (the whole function) event registrations on this thread; the
    // handlers are COM objects WebView2 keeps until the view closes.
    unsafe {
        wv.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, a| {
                if let Some(a) = a {
                    navigation_starting(id, &a);
                }
                Ok(())
            })),
            &mut token,
        )?;
        // The document changes here, before any script of the new one runs;
        // a navigation that is refused or becomes a download never gets
        // here, and the old document stays.
        wv.add_ContentLoading(
            &ContentLoadingEventHandler::create(Box::new(move |_, _| {
                permission::cancel(id);
                emit("document", json!({"id": id}));
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |s, a| {
                if let (Some(s), Some(a)) = (s, a) {
                    let mut nav_id = 0u64;
                    let _ = a.NavigationId(&mut nav_id);
                    navigation_completed(id, &s, &a);
                    let refused = with_ui(|ui| ui.views.get(&id).and_then(|v| v.refused));
                    if refused.flatten() == Some(nav_id) {
                        refused_ended(id);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |s, _| {
                if let Some(s) = s {
                    let t = get_str!(s, DocumentTitle);
                    emit("title", json!({"id": id, "title": t}));
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |s, a| {
                if let (Some(s), Some(a)) = (s, a) {
                    source_changed(id, &s, &a);
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |s, _| {
                if let Some(s) = s {
                    let (mut b, mut f) = (BOOL::default(), BOOL::default());
                    let _ = s.CanGoBack(&mut b);
                    let _ = s.CanGoForward(&mut f);
                    let src = url::to_app(&get_str!(s, Source));
                    emit(
                        "history",
                        json!({"id": id, "url": src, "back": b.as_bool(), "forward": f.as_bool()}),
                    );
                    // Not while a navigation is in progress: a DevTools call
                    // then cancels a pending HTTP authentication request.
                    // navigation_completed asks for the list after it.
                    if !NAVIGATING.with(|n| n.borrow().contains(&id)) {
                        request_history_list(id, &s);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.AddWebResourceRequestedFilter(
            &hs(&format!("{}/*", url::FILE_ORIGIN)),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
        wv.AddWebResourceRequestedFilter(
            &hs(&format!("{}/*", url::BRIDGE_ORIGIN)),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
        wv.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |s, a| {
                if let Some(a) = a {
                    resource_requested(id, s.as_ref(), a);
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |s, a| {
                if let (Some(s), Some(a)) = (s, a) {
                    new_window_requested(id, &s, a);
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                emit("closeWindow", json!({"id": id}));
                Ok(())
            })),
            &mut token,
        )?;
        // <input type=file> goes to WebChromeClient.onShowFileChooser.
        wv.AddScriptToExecuteOnDocumentCreated(
            &hs(&file_chooser_script()),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))),
        )?;
        // navigator.geolocation asks the app (onGeolocationPermissionsShowPrompt)
        // and gets its positions from the app's LocationManager (ADR 0117).
        wv.AddScriptToExecuteOnDocumentCreated(
            &hs(&geolocation_script()),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(()))),
        )?;
        wv.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, a| {
                // Geolocation never gets here from a page with the script
                // above; WebView2 never asks Windows for a position.
                if let Some(a) = a {
                    permission::requested(id, a);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let generation = with_ui(|ui| ui.views.get(&id).map(|v| v.generation))
            .flatten()
            .unwrap_or(0);
        wv.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, a| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                let mut detail = json!({"id": id});
                if let Some(a) = a {
                    let _ = a.ProcessFailedKind(&mut kind);
                    process_failure_detail(&a, &mut detail);
                }
                detail["kind"] = json!(kind.0);
                detail["what"] = json!(failed_kind_name(kind.0));
                detail["effect"] = json!(failure_effect(kind.0));
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED {
                    browser_exited(generation);
                }
                log(format_args!("browser process failed: {detail}"));
                emit("processFailed", detail);
                Ok(())
            })),
            &mut token,
        )?;
        if let Ok(wv4) = wv.cast::<ICoreWebView2_4>() {
            wv4.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        // Downloads go to the app's DownloadListener. A
                        // navigation that became one ends without an
                        // error, as on Android.
                        let _ = a.SetCancel(true);
                        // WebView2 completes the navigation (aborted)
                        // before it raises this: the held error is
                        // dropped. Raised first, the completion is noted.
                        let held = with_ui(|ui| {
                            let v = ui.views.get_mut(&id)?;
                            if v.nav.is_some() {
                                v.note = auth::NavNote::Download;
                            }
                            let held = v.held.take()?;
                            // SAFETY: stops this view's own timer.
                            let _ = KillTimer(Some(v.hwnd), HELD_TIMER);
                            Some(held)
                        })
                        .flatten();
                        if let Ok(op) = a.DownloadOperation() {
                            let u = url::to_app(&get_str!(op, Uri));
                            let mime = get_str!(op, MimeType);
                            let disposition = get_str!(op, ContentDisposition);
                            let mut len = 0i64;
                            let _ = op.TotalBytesToReceive(&mut len);
                            emit(
                                "download",
                                json!({"id": id, "url": u, "mime": mime, "length": len,
                                       "disposition": disposition}),
                            );
                        }
                        if let Some((page, _)) = held {
                            emit("pageFinished", json!({"id": id, "url": page}));
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        messages::add_handlers(id, wv)?;
        console_messages(id, wv)?;
    }
    file_access::add_handler(wv)?;
    auth::add_handlers(id, wv)
}

/// Whether the navigation is a POST with a body (its request has the
/// body's content type): `shouldOverrideUrlLoading` is not called for one,
/// and WebView2 has no other sign of the method here. Not known for a
/// redirect, which has the headers of the first request though it is
/// usually a GET now.
fn sends_body(a: &ICoreWebView2NavigationStartingEventArgs) -> bool {
    let mut has = BOOL::default();
    // SAFETY: getters on the event's arguments and its headers.
    unsafe {
        a.RequestHeaders()
            .and_then(|h| h.Contains(w!("Content-Type"), &mut has))
            .is_ok()
            && has.as_bool()
    }
}

fn navigation_starting(id: u32, a: &ICoreWebView2NavigationStartingEventArgs) {
    NAVIGATING.with(|n| n.borrow_mut().insert(id));
    let mut nav_id = 0u64;
    // SAFETY: a getter on the event's arguments.
    let _ = unsafe { a.NavigationId(&mut nav_id) };
    with_ui(|ui| {
        if let Some(v) = ui.views.get_mut(&id) {
            v.nav_id = nav_id;
        }
    });
    // One that ended aborted just before this one was replaced by it.
    flush_held(id, true);
    let browser_url = uri_of_nav_start(a);
    let app_url = url::to_app(&browser_url);
    let mut redirect = BOOL::default();
    let mut gesture = BOOL::default();
    // SAFETY: getters on the event's arguments.
    let kind = unsafe {
        let _ = a.IsRedirected(&mut redirect);
        let _ = a.IsUserInitiated(&mut gesture);
        a.cast::<ICoreWebView2NavigationStartingEventArgs3>()
            .ok()
            .and_then(|a3| {
                let mut k = COREWEBVIEW2_NAVIGATION_KIND::default();
                a3.NavigationKind(&mut k).ok().map(|_| k)
            })
            .unwrap_or(COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT)
    };
    let ask = with_ui(|ui| {
        let v = ui.views.get_mut(&id)?;
        let own = take_own(&mut v.own, &browser_url, redirect.as_bool());
        Some(
            v.ask_override
                && !own
                && (redirect.as_bool() || !sends_body(a))
                && kind == COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT
                && !browser_url.starts_with("about:")
                && !browser_url.starts_with("data:"),
        )
    })
    .flatten()
    .unwrap_or(false);
    if ask {
        // Offered to shouldOverrideUrlLoading: the Java side answers with
        // `navigate` when the WebView should load it after all.
        // SAFETY: a setter on the event's arguments.
        let _ = unsafe { a.SetCancel(true) };
        with_ui(|ui| {
            if let Some(v) = ui.views.get_mut(&id) {
                v.refused = Some(nav_id);
                // SAFETY: a timer of this view's own window.
                unsafe { SetTimer(Some(v.hwnd), REFUSED_TIMER, REFUSED_MS, None) };
            }
        });
        emit(
            "override",
            json!({"id": id, "url": app_url, "redirect": redirect.as_bool(),
                   "gesture": gesture.as_bool()}),
        );
        return;
    }
    let resumed = with_ui(|ui| {
        let v = ui.views.get_mut(&id)?;
        v.main_nav = Some((browser_url.clone(), redirect.as_bool(), gesture.as_bool()));
        let resumed = std::mem::take(&mut v.auth_resume)
            && v.nav
                .as_deref()
                .is_some_and(|n| same_document(n, &browser_url));
        if !resumed {
            // A new navigation: stored credentials may be offered again.
            v.auth_tried.clear();
        }
        v.nav = Some(browser_url.clone());
        v.note = auth::NavNote::None;
        Some(resumed)
    })
    .flatten()
    .unwrap_or(false);
    if !resumed {
        emit("pageStarted", json!({"id": id, "url": app_url}));
    }
}

/// The view's URL changed. Within the document WebView2 raises no
/// `NavigationStarting` or `NavigationCompleted`, but Android's WebView calls
/// `onPageFinished` (and no `onPageStarted`) when the URLs differ in their
/// fragment only; not for another URL of `history.pushState`.
fn source_changed(id: u32, s: &ICoreWebView2, a: &ICoreWebView2SourceChangedEventArgs) {
    let mut new_document = BOOL::default();
    // SAFETY: a getter on the event's arguments.
    let known = unsafe { a.IsNewDocument(&mut new_document) }.is_ok();
    let url = get_str!(s, Source);
    let before = with_ui(|ui| {
        let v = ui.views.get_mut(&id)?;
        Some(std::mem::replace(&mut v.source, url.clone()))
    })
    .flatten();
    if known && !new_document.as_bool() && before.is_some_and(|b| same_document(&b, &url)) {
        emit(
            "pageFinished",
            json!({"id": id, "url": url::to_app(&url), "inPage": true}),
        );
    }
}

fn navigation_completed(id: u32, s: &ICoreWebView2, a: &ICoreWebView2NavigationCompletedEventArgs) {
    let mut nav_id = 0u64;
    // SAFETY: a getter on the event's arguments.
    let _ = unsafe { a.NavigationId(&mut nav_id) };
    let latest = with_ui(|ui| ui.views.get(&id).map(|v| v.nav_id))
        .flatten()
        .unwrap_or(nav_id);
    if nav_id != latest {
        // Superseded: the navigation that replaced it reports the page.
        return;
    }
    let mut ok = BOOL::default();
    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
    // SAFETY: getters on the event's arguments.
    unsafe {
        let _ = a.IsSuccess(&mut ok);
        let _ = a.WebErrorStatus(&mut status);
    }
    let app_url = url::to_app(&get_str!(s, Source));
    let mut http = 0i32;
    if let Ok(a2) = a.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
        // SAFETY: as above.
        let _ = unsafe { a2.HttpStatusCode(&mut http) };
    }
    // While the app decides on credentials, WebView2 completes the
    // navigation with an empty document (the 401): not the page's end. It
    // may come just after the app's answer too, before WebView2 loads the
    // page again.
    let empty = with_ui(|ui| auth::page_waiting(ui, id)).unwrap_or(false);
    if empty {
        // The navigation goes on (no DevTools call yet: it would cancel
        // the credentials request or the one WebView2 makes next).
        return;
    }
    NAVIGATING.with(|n| n.borrow_mut().remove(&id));
    request_history_list(id, s);
    // A darkening change that waited for the navigation.
    dark::update(id, s);
    let note = with_ui(|ui| {
        let v = ui.views.get_mut(&id)?;
        v.nav = None;
        Some(std::mem::take(&mut v.note))
    })
    .flatten()
    .unwrap_or_default();
    let refused = with_ui(|ui| ui.views.get(&id).and_then(|v| v.refused)).flatten();
    if refused == Some(nav_id) {
        // The app was asked about it and it was canceled for that: neither
        // an error nor the end of a page.
        return;
    }
    if http >= 400 || ok.as_bool() {
        progress::report(Progress::Loaded(http));
    }
    if http >= 400 {
        // An HTTP error is a loaded page (onReceivedHttpError).
        emit(
            "httpError",
            json!({"id": id, "url": app_url, "status": http}),
        );
    } else if !ok.as_bool() {
        match note {
            // Given to the DownloadListener (WebView2 ends the navigation
            // as aborted), or a certificate error the app canceled: no
            // error, as on Android.
            auth::NavNote::Download | auth::NavNote::SslCanceled => {
                emit("pageFinished", json!({"id": id, "url": app_url}));
                return;
            }
            auth::NavNote::CertAborted => {
                progress::report(Progress::NotLoaded(status.0));
                emit(
                    "error",
                    json!({"id": id, "url": app_url, "code": -11,
                           "description": "net::ERR_SSL_CLIENT_AUTH_CERT_NEEDED: \
                                           the app's own client certificate cannot be used"}),
                );
                emit("pageFinished", json!({"id": id, "url": app_url}));
                return;
            }
            auth::NavNote::None => {}
        }
        if status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
            // Canceled for shouldOverrideUrlLoading or by stopLoading.
            return;
        }
        if status == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED {
            // Also how a navigation that became a download ends, before
            // DownloadStarting: held until it comes or the timer ends.
            // And how one ends that the next navigation replaces, which
            // is no error (`flush_held`).
            let held = with_ui(|ui| {
                let v = ui.views.get_mut(&id)?;
                v.held = Some((app_url.clone(), status.0));
                // SAFETY: a timer of this view's own window.
                unsafe { SetTimer(Some(v.hwnd), HELD_TIMER, HELD_MS, None) };
                Some(())
            })
            .flatten();
            if held.is_some() {
                return;
            }
        }
        progress::report(Progress::NotLoaded(status.0));
        emit(
            "error",
            json!({"id": id, "url": app_url, "code": proto::android_error(status.0),
                   "description": format!("net error {}", status.0)}),
        );
    }
    emit("pageFinished", json!({"id": id, "url": app_url}));
}

/// Reports a held navigation error (no download came for it), with the
/// page's end; only the end when another navigation `replaced` it, as on
/// Android.
fn flush_held(id: u32, replaced: bool) {
    let held = with_ui(|ui| {
        let v = ui.views.get_mut(&id)?;
        let held = v.held.take()?;
        // SAFETY: stops this view's own timer.
        let _ = unsafe { KillTimer(Some(v.hwnd), HELD_TIMER) };
        Some(held)
    })
    .flatten();
    let Some((app_url, status)) = held else {
        return;
    };
    if !replaced {
        progress::report(Progress::NotLoaded(status));
        emit(
            "error",
            json!({"id": id, "url": app_url, "code": proto::android_error(status),
                   "description": format!("net error {status}")}),
        );
    }
    emit("pageFinished", json!({"id": id, "url": app_url}));
}

fn read_stream(s: &IStream) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let mut n = 0u32;
        // SAFETY: reading into a buffer of the given size.
        let r = unsafe { s.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut n)) };
        if r.is_err() || n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() > 64 << 20 {
            break;
        }
    }
    out
}

fn resource_requested(
    id: u32,
    wv: Option<&ICoreWebView2>,
    a: ICoreWebView2WebResourceRequestedEventArgs,
) {
    // SAFETY: getters on the event's arguments.
    let Ok(req) = (unsafe { a.Request() }) else {
        return;
    };
    let uri = get_str!(req, Uri);
    let key = uri.split('#').next().unwrap_or("").to_string();
    // A loadDataWithBaseURL document (a POST to its URL is for the server).
    let doc = with_ui(|ui| ui.views.get(&id).and_then(|v| v.docs.get(&key).cloned())).flatten();
    if let Some((mime, body)) = doc
        && !get_str!(req, Method).eq_ignore_ascii_case("POST")
    {
        respond(&a, 200, &mime, &body, false);
        return;
    }
    let event = if let Some((object, method)) = url::bridge_call(&uri) {
        // SAFETY: a getter on the request.
        let body = unsafe { req.Content() }
            .ok()
            .map(|s| read_stream(&s))
            .unwrap_or_default();
        let mut fields = json!({"id": id, "object": object, "method": method,
                                "args": String::from_utf8_lossy(&body)});
        if object == "__andruna" {
            // The provider's own page scripts: the origin of the view's
            // document, which the page cannot choose (the geolocation
            // script runs only in frames of that origin).
            if let Some(o) = wv.and_then(|wv| url::origin(&url::to_app(&get_str!(wv, Source)))) {
                fields["origin"] = json!(o);
            }
        }
        Some(("jsCall", fields))
    } else {
        let path = url::file_path(&uri);
        let intercept =
            with_ui(|ui| ui.views.get(&id).is_some_and(|v| v.intercept)).unwrap_or(false);
        if path.is_none() && !intercept {
            // Not the app's: WebView2 loads it.
            return;
        }
        let mut fields = json!({"id": id, "url": url::to_app(&uri), "intercept": intercept});
        if let Some(p) = path {
            fields["path"] = json!(p);
            // A script's read (XHR, fetch): allowFileAccessFromFileURLs decides.
            let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
            // SAFETY: a getter on the event's arguments.
            let _ = unsafe { a.ResourceContext(&mut context) };
            fields["script"] = json!(
                context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
                    || context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
            );
        }
        if intercept {
            request_details(id, &a, &req, &uri, &mut fields);
        }
        Some(("resource", fields))
    };
    let Some((name, mut fields)) = event else {
        return;
    };
    // SAFETY: taking the event's deferral; completed by the answer.
    let Ok(deferral) = (unsafe { a.GetDeferral() }) else {
        return;
    };
    let token = with_ui(|ui| {
        let t = ui.next_token;
        ui.next_token += 1;
        ui.requests.insert(t, (a, deferral));
        t
    });
    if let Some(t) = token {
        fields["token"] = json!(t);
        emit(name, fields);
    }
}

/// What `WebResourceRequest` tells the app about a request: its method and
/// headers, whether it is the main frame's document (with the redirect and
/// gesture of that navigation) and whether a service worker or shared
/// worker made it (the app's `ServiceWorkerClient` is asked then).
fn request_details(
    id: u32,
    a: &ICoreWebView2WebResourceRequestedEventArgs,
    req: &ICoreWebView2WebResourceRequest,
    uri: &str,
    fields: &mut Value,
) {
    let method = get_str!(req, Method);
    let mut headers = serde_json::Map::new();
    let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
    let mut source = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_DOCUMENT;
    // SAFETY: getters on the event's arguments and the request's headers;
    // the header strings are taken (and freed) once each.
    unsafe {
        let _ = a.ResourceContext(&mut context);
        if let Ok(a2) = a.cast::<ICoreWebView2WebResourceRequestedEventArgs2>() {
            let _ = a2.RequestedSourceKind(&mut source);
        }
        if let Ok(it) = req.Headers().and_then(|h| h.GetIterator()) {
            let mut has = BOOL::default();
            while it.HasCurrentHeader(&mut has).is_ok() && has.as_bool() {
                let (mut n, mut v) = (PWSTR::null(), PWSTR::null());
                if it.GetCurrentHeader(&mut n, &mut v).is_ok() {
                    headers.insert(take_pwstr(n), json!(take_pwstr(v)));
                }
                let mut next = BOOL::default();
                if it.MoveNext(&mut next).is_err() || !next.as_bool() {
                    break;
                }
            }
        }
    }
    let worker = source == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SERVICE_WORKER
        || source == COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_SHARED_WORKER;
    // The main frame's document: the URL its navigation is loading.
    let nav = if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT && !worker {
        with_ui(|ui| {
            let v = ui.views.get_mut(&id)?;
            match &v.main_nav {
                Some((u, _, _)) if same_document(u, uri) => v.main_nav.take(),
                _ => None,
            }
        })
        .flatten()
    } else {
        None
    };
    fields["method"] = json!(if method.is_empty() {
        "GET".to_string()
    } else {
        method
    });
    fields["headers"] = Value::Object(headers);
    fields["mainFrame"] = json!(nav.is_some());
    fields["redirect"] = json!(nav.as_ref().is_some_and(|n| n.1));
    fields["gesture"] = json!(nav.as_ref().is_some_and(|n| n.2));
    fields["worker"] = json!(worker);
}

/// Whether two URLs name the same document (the fragment aside).
fn same_document(a: &str, b: &str) -> bool {
    a.split('#').next() == b.split('#').next()
}

/// Offers every request of a view to the app, or only its `file://` and
/// interface ones again. With WebView2's request source kinds, requests of
/// service and shared workers are offered too.
fn set_intercept_filter(wv: &ICoreWebView2, on: bool) {
    // SAFETY: COM calls on this thread with a static filter string.
    let r = unsafe {
        match wv.cast::<ICoreWebView2_22>() {
            Ok(w22) if on => w22.AddWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            ),
            Ok(w22) => w22.RemoveWebResourceRequestedFilterWithRequestSourceKinds(
                w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            ),
            Err(_) if on => {
                wv.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)
            }
            Err(_) => {
                wv.RemoveWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)
            }
        }
    };
    if let Err(e) = r {
        log(format_args!("request filter: {e}"));
    }
}

fn respond(
    a: &ICoreWebView2WebResourceRequestedEventArgs,
    status: u16,
    mime: &str,
    body: &[u8],
    no_store: bool,
) {
    let env = with_ui(|ui| ui.env.clone()).flatten();
    let Some(env) = env else { return };
    let reason = proto::reason_phrase(status);
    let mut headers = format!("Content-Type: {mime}\r\nAccess-Control-Allow-Origin: *");
    if no_store {
        headers.push_str("\r\nCache-Control: no-store");
    }
    // SAFETY: COM calls on this thread; the stream copies `body`.
    unsafe {
        let stream = SHCreateMemStream(Some(body));
        if let Ok(r) = env.CreateWebResourceResponse(
            stream.as_ref(),
            status as i32,
            &hs(reason),
            &hs(&headers),
        ) {
            let _ = a.SetResponse(&r);
        }
    }
}

/// The app's response to a request.
struct Answer {
    status: u16,
    reason: String,
    headers: String,
    body: std::sync::Arc<crate::body::Body>,
}

/// Completes an offered request: with the app's response, or (`None`)
/// left to WebView2.
fn answer_resource(token: u64, answer: Option<Answer>) {
    let r = with_ui(|ui| ui.requests.remove(&token)).flatten();
    let Some((a, d)) = r else {
        // The request is gone: its body's sender stops.
        if let Some(x) = answer {
            x.body.close();
        }
        return;
    };
    if let Some(x) = answer {
        let env = with_ui(|ui| ui.env.clone()).flatten();
        if let Some(env) = env {
            let stream = crate::body::stream(x.body);
            // SAFETY: COM calls on this thread; WebView2 reads the stream
            // (which waits for the body's further parts) after the
            // deferral completes.
            unsafe {
                if let Ok(r) = env.CreateWebResourceResponse(
                    &stream,
                    x.status as i32,
                    &hs(&x.reason),
                    &hs(&x.headers),
                ) {
                    let _ = a.SetResponse(&r);
                }
            }
        }
    }
    // SAFETY: completing the deferral taken for this request.
    let _ = unsafe { d.Complete() };
}

fn answer_request(token: u64, status: u16, mime: &str, body: &[u8], no_store: bool) {
    let r = with_ui(|ui| ui.requests.remove(&token)).flatten();
    if let Some((a, d)) = r {
        respond(&a, status, mime, body, no_store);
        // SAFETY: completing the deferral taken for this request.
        let _ = unsafe { d.Complete() };
    }
}

fn console_messages(id: u32, wv: &ICoreWebView2) -> windows::core::Result<()> {
    let mut token = Default::default();
    // SAFETY: DevTools protocol registrations on this thread.
    unsafe {
        let r = wv.GetDevToolsProtocolEventReceiver(w!("Runtime.consoleAPICalled"))?;
        r.add_DevToolsProtocolEventReceived(
            &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, a| {
                if let Some(a) = a {
                    let j = get_str!(a, ParameterObjectAsJson);
                    if let Some(m) = console_api_called(&j) {
                        emit("console", with_id(m, id));
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        let r = wv.GetDevToolsProtocolEventReceiver(w!("Runtime.exceptionThrown"))?;
        r.add_DevToolsProtocolEventReceived(
            &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, a| {
                if let Some(a) = a {
                    let j = get_str!(a, ParameterObjectAsJson);
                    if let Some(m) = exception_thrown(&j) {
                        emit("console", with_id(m, id));
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.CallDevToolsProtocolMethod(
            w!("Runtime.enable"),
            w!("{}"),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(()))),
        )?;
    }
    Ok(())
}

fn with_id(mut v: Value, id: u32) -> Value {
    v["id"] = json!(id);
    v
}

/// A console message from `Runtime.consoleAPICalled`: level (Android's
/// `ConsoleMessage.MessageLevel` name), message, source and line.
pub(crate) fn console_api_called(params: &str) -> Option<Value> {
    let p: Value = serde_json::from_str(params).ok()?;
    let level = match p["type"].as_str().unwrap_or("log") {
        "warning" => "WARNING",
        "error" | "assert" => "ERROR",
        "debug" => "DEBUG",
        _ => "LOG",
    };
    let parts: Vec<String> = p["args"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| match &x["value"] {
                    Value::String(s) => s.clone(),
                    Value::Null => x["description"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| x["type"].as_str().unwrap_or("").to_string()),
                    v => v.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let frame = &p["stackTrace"]["callFrames"][0];
    Some(json!({
        "level": level,
        "message": parts.join(" "),
        "source": url::to_app(frame["url"].as_str().unwrap_or("")),
        "line": frame["lineNumber"].as_i64().map_or(0, |l| l + 1),
    }))
}

/// An uncaught exception from `Runtime.exceptionThrown`, as Android
/// reports it ("Uncaught TypeError: ...").
pub(crate) fn exception_thrown(params: &str) -> Option<Value> {
    let p: Value = serde_json::from_str(params).ok()?;
    let d = &p["exceptionDetails"];
    let text = d["text"].as_str().unwrap_or("Uncaught");
    let desc = d["exception"]["description"]
        .as_str()
        .and_then(|s| s.lines().next())
        .unwrap_or("");
    let message = if desc.is_empty() {
        text.to_string()
    } else {
        format!("{text} {desc}")
    };
    Some(json!({
        "level": "ERROR",
        "message": message,
        "source": url::to_app(d["url"].as_str().unwrap_or("")),
        "line": d["lineNumber"].as_i64().map_or(0, |l| l + 1),
    }))
}

// --- new windows, keys, file chooser ----------------------------------------------

/// `window.open` and links to new windows: in this view unless the app
/// supports multiple windows, then offered to `onCreateWindow`.
fn new_window_requested(id: u32, s: &ICoreWebView2, a: ICoreWebView2NewWindowRequestedEventArgs) {
    let multiple = with_ui(|ui| ui.views.get(&id).map(|v| v.settings.multiple_windows))
        .flatten()
        .unwrap_or(false);
    let u = get_str!(a, Uri);
    if !multiple {
        // As an Android WebView without multiple windows: the page opens in
        // this view.
        // SAFETY: COM calls on this thread with the event's objects.
        unsafe {
            let _ = a.SetHandled(true);
            let _ = s.Navigate(&hs(&u));
        }
        return;
    }
    let mut gesture = BOOL::default();
    // SAFETY: a getter and the deferral of the event's arguments.
    let deferral = unsafe {
        let _ = a.IsUserInitiated(&mut gesture);
        a.GetDeferral()
    };
    let Ok(deferral) = deferral else { return };
    let token = with_ui(|ui| {
        let t = ui.next_token;
        ui.next_token += 1;
        ui.new_windows.insert(t, (a, deferral));
        t
    });
    if let Some(t) = token {
        emit(
            "newWindow",
            json!({"id": id, "token": t, "url": url::to_app(&u), "gesture": gesture.as_bool()}),
        );
    }
}

/// The Java side's answer to `newWindow`.
fn new_window(token: u64, view: Option<u32>) {
    let Some(v) = view else {
        attach_new_window(token, None);
        return;
    };
    let wv = with_ui(|ui| ui.views.get(&v).map(|x| x.webview.clone())).flatten();
    match wv {
        Some(Some(wv)) => attach_new_window(token, Some(&wv)),
        // The view's controller is still being created.
        Some(None) => {
            with_ui(|ui| ui.attach_waiting.insert(v, token));
        }
        None => attach_new_window(token, None),
    }
}

fn attach_new_window(token: u64, wv: Option<&ICoreWebView2>) {
    let Some((a, d)) = with_ui(|ui| ui.new_windows.remove(&token)).flatten() else {
        return;
    };
    // SAFETY: COM calls on this thread with the event's objects; the new
    // window's view has not navigated yet.
    unsafe {
        if let Some(wv) = wv {
            let _ = a.SetNewWindow(wv);
        }
        let _ = a.SetHandled(true);
        let _ = d.Complete();
    }
}

/// Keys of the WebView's own window that Andruna gives the system:
/// Alt+Left is Android's back key (as in the task window), so it goes to
/// the app's activity instead of the page.
fn add_controller_handlers(id: u32, c: &ICoreWebView2Controller) -> windows::core::Result<()> {
    let mut token = Default::default();
    // SAFETY: an event registration on this thread; the handler is a COM
    // object WebView2 keeps until the controller closes.
    unsafe {
        c.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, a| {
                let Some(a) = a else { return Ok(()) };
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                let mut vk = 0u32;
                let _ = a.KeyEventKind(&mut kind);
                let _ = a.VirtualKey(&mut vk);
                const VK_LEFT: u32 = 0x25;
                const VK_MENU: i32 = 0x12;
                let alt = windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(VK_MENU) < 0;
                if vk == VK_LEFT && alt {
                    let _ = a.SetHandled(true);
                    if kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                        || kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                    {
                        emit("backKey", json!({"id": id}));
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

/// The DevTools methods the `input` command may call: text input only.
pub(crate) fn input_method_allowed(method: &str) -> bool {
    matches!(
        method,
        "Input.insertText" | "Input.imeSetComposition" | "Input.dispatchKeyEvent"
    )
}

/// `Input.dispatchKeyEvent` parameters for a key from Android's input path.
pub(crate) fn key_event_params(
    down: bool,
    key: &str,
    code: &str,
    text: &str,
    windows_key: i32,
    modifiers: i32,
) -> String {
    let mut p = json!({
        "type": if !down { "keyUp" } else if text.is_empty() { "rawKeyDown" } else { "keyDown" },
        "key": key,
        "code": code,
        "windowsVirtualKeyCode": windows_key,
        "nativeVirtualKeyCode": windows_key,
        "modifiers": modifiers,
    });
    if down && !text.is_empty() {
        p["text"] = json!(text);
        p["unmodifiedText"] = json!(text);
    }
    p.to_string()
}

/// Turns a click on `<input type=file>` into a request to the app's
/// `WebChromeClient.onShowFileChooser` (the reserved object `__andruna`
/// of the interface bridge), and puts the files it chose into the input.
fn file_chooser_script() -> String {
    let b = serde_json::to_string(&format!("{}/__andruna/chooseFile", url::BRIDGE_ORIGIN))
        .unwrap_or_default();
    format!(
        "(function(){{var B={b};\
         document.addEventListener('click',function(e){{var t=e.target;\
         if(!(t instanceof HTMLInputElement)||t.type!=='file'||t.disabled)return;\
         e.preventDefault();\
         fetch(B,{{method:'POST',headers:{{'Content-Type':'text/plain'}},\
         body:JSON.stringify([t.accept||'',t.multiple,t.getAttribute('capture')||''])}})\
         .then(function(r){{return r.json();}}).then(function(r){{var v=r.value;\
         if(!v||!v.length)return;var dt=new DataTransfer();\
         v.forEach(function(f){{var s=atob(f.data),a=new Uint8Array(s.length);\
         for(var i=0;i<s.length;i++)a[i]=s.charCodeAt(i);\
         dt.items.add(new File([a],f.name,{{type:f.mime||''}}));}});\
         t.files=dt.files;t.dispatchEvent(new Event('input',{{bubbles:true}}));\
         t.dispatchEvent(new Event('change',{{bubbles:true}}));}});}},true);}})();"
    )
}

/// `navigator.geolocation` through the app (`geolocation.js`): the
/// permission from its `WebChromeClient`, the positions from its own
/// `LocationManager` (the reserved object `__andruna`, method
/// `geolocation`).
fn geolocation_script() -> String {
    let b = serde_json::to_string(&format!("{}/__andruna/geolocation", url::BRIDGE_ORIGIN))
        .unwrap_or_default();
    include_str!("geolocation.js").replace("@BRIDGE@", &b)
}

// --- cookies ----------------------------------------------------------------------

fn cookie_manager() -> Option<ICoreWebView2CookieManager> {
    let wv = with_ui(|ui| ui.views.values().find_map(|v| v.webview.clone())).flatten()?;
    // SAFETY: COM calls on this thread.
    unsafe { wv.cast::<ICoreWebView2_2>().ok()?.CookieManager().ok() }
}

fn cookie(c: Command) {
    if matches!(
        c,
        Command::CookieRemove {
            session_only: false,
            ..
        }
    ) {
        progress::report(Progress::CookiesClearing);
    }
    let Some(m) = cookie_manager() else {
        // No view yet: a hidden one holds the cookie manager.
        let first = with_ui(|ui| {
            ui.cookie_waiting.push(c);
            !ui.views.contains_key(&COOKIE_VIEW)
        })
        .unwrap_or(false);
        if first {
            command(
                Command::Create {
                    id: COOKIE_VIEW,
                    bounds: Bounds::default(),
                    settings: Settings::default(),
                    language: None,
                },
                Vec::new(),
            );
        }
        return;
    };
    // SAFETY: (the whole match) COM calls on this thread with arguments that
    // live across each call.
    unsafe {
        match c {
            Command::CookieSet {
                token,
                url: u,
                value,
            } => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_secs_f64());
                let ok = match url::parse_cookie(&u, &value, now) {
                    Some(k) => (|| -> windows::core::Result<()> {
                        let ck = m.CreateCookie(
                            &hs(&k.name),
                            &hs(&k.value),
                            &hs(&k.domain),
                            &hs(&k.path),
                        )?;
                        if let Some(e) = k.expires {
                            ck.SetExpires(e)?;
                        }
                        ck.SetIsSecure(k.secure)?;
                        ck.SetIsHttpOnly(k.http_only)?;
                        m.AddOrUpdateCookie(&ck)
                    })()
                    .is_ok(),
                    None => false,
                };
                emit("cookieDone", json!({"token": token, "ok": ok}));
            }
            Command::CookieGet { token, url: u } => {
                let h = GetCookiesCompletedHandler::create(Box::new(move |_, list| {
                    let mut parts = Vec::new();
                    if let Some(l) = list {
                        let mut n = 0u32;
                        let _ = l.Count(&mut n);
                        for i in 0..n {
                            if let Ok(c) = l.GetValueAtIndex(i) {
                                parts.push(format!("{}={}", get_str!(c, Name), get_str!(c, Value)));
                            }
                        }
                    }
                    let value = (!parts.is_empty()).then(|| parts.join("; "));
                    emit(
                        "cookieDone",
                        json!({"token": token, "ok": true, "value": value}),
                    );
                    Ok(())
                }));
                if m.GetCookies(&hs(&u), &h).is_err() {
                    emit("cookieDone", json!({"token": token, "ok": false}));
                }
                progress::report(Progress::CookiesRead);
            }
            Command::CookieRemove {
                token,
                session_only,
            } => {
                if !session_only {
                    let ok = m.DeleteAllCookies().is_ok();
                    progress::report(Progress::CookiesCleared);
                    emit("cookieDone", json!({"token": token, "ok": ok}));
                    return;
                }
                let mm = m.clone();
                let h = GetCookiesCompletedHandler::create(Box::new(move |_, list| {
                    if let Some(l) = list {
                        let mut n = 0u32;
                        let _ = l.Count(&mut n);
                        for i in 0..n {
                            if let Ok(c) = l.GetValueAtIndex(i) {
                                let mut s = BOOL::default();
                                let _ = c.IsSession(&mut s);
                                if s.as_bool() {
                                    let _ = mm.DeleteCookie(&c);
                                }
                            }
                        }
                    }
                    emit("cookieDone", json!({"token": token, "ok": true}));
                    Ok(())
                }));
                if m.GetCookies(PCWSTR::null(), &h).is_err() {
                    emit("cookieDone", json!({"token": token, "ok": false}));
                }
            }
            _ => {}
        }
    }
}

/// The `historyList` event of view `id` from DevTools'
/// `Page.getNavigationHistory` answer: the current index and each entry's
/// URL (as the app knows it) and title. `None` for an answer that is not
/// a list with its current entry in it.
fn history_list(id: u32, answer: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(answer).ok()?;
    let entries = v.get("entries")?.as_array()?;
    let index = v.get("currentIndex")?.as_i64()?;
    if index < 0 || index as usize >= entries.len() {
        return None;
    }
    let list: Vec<Value> = entries
        .iter()
        .map(|e| {
            let u = e.get("url").and_then(Value::as_str).unwrap_or("");
            let t = e.get("title").and_then(Value::as_str).unwrap_or("");
            json!({"url": url::to_app(u), "title": t})
        })
        .collect();
    Some(json!({"id": id, "index": index, "entries": list}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_apps_own_loads_are_told_from_the_pages() {
        let mut own = VecDeque::new();
        assert!(!take_own(&mut own, "https://a/1", false));
        // Two loads in a row are both the app's; what follows is the page's.
        own.extend(["https://a/1".to_string(), "https://a/2".to_string()]);
        assert!(take_own(&mut own, "https://a/1", false));
        assert!(take_own(&mut own, "https://a/2", false));
        assert!(!take_own(&mut own, "https://a/2", false));
        // The first never began.
        own.extend(["https://a/1".to_string(), "https://a".to_string()]);
        assert!(take_own(&mut own, "https://a/", false));
        assert!(own.is_empty());
        // A redirect uses none up.
        own.push_back("https://a/1".to_string());
        assert!(!take_own(&mut own, "https://a/x", true));
        assert!(take_own(&mut own, "https://a/1", false));
        // A document of the app's own, and a URL written in another way.
        own.extend([String::new(), "HTTPS://A/%7e".to_string()]);
        assert!(take_own(&mut own, "data:text/html,x", false));
        assert!(take_own(&mut own, "https://a/~", false));
    }

    #[test]
    fn only_the_pages_own_process_takes_the_page_with_it() {
        let effects: Vec<_> = (0..=9).map(failure_effect).collect();
        assert_eq!(effects[..3], ["gone", "gone", "unresponsive"]);
        assert!(effects[3..].iter().all(|e| *e == "none"));
    }

    #[test]
    fn the_history_list_has_the_apps_urls_and_its_current_entry() {
        let answer = format!(
            r#"{{"currentIndex":1,"entries":[
                {{"id":3,"url":"{0}/android_asset/index.html","userTypedURL":"","title":"Index","transitionType":"link"}},
                {{"id":4,"url":"https://example.org/b","userTypedURL":"","title":"B","transitionType":"link"}}]}}"#,
            url::FILE_ORIGIN
        );
        let l = history_list(7, &answer).unwrap();
        assert_eq!(l["id"], 7);
        assert_eq!(l["index"], 1);
        assert_eq!(l["entries"][0]["url"], "file:///android_asset/index.html");
        assert_eq!(l["entries"][0]["title"], "Index");
        assert_eq!(l["entries"][1]["url"], "https://example.org/b");
        assert_eq!(l["entries"].as_array().unwrap().len(), 2);
        // An index outside the list, or no list, is no answer.
        assert!(history_list(7, r#"{"currentIndex":2,"entries":[]}"#).is_none());
        assert!(history_list(7, r#"{"currentIndex":-1,"entries":[]}"#).is_none());
        assert!(history_list(7, "not json").is_none());
    }

    #[test]
    fn process_failures_are_named() {
        assert_eq!(
            failed_kind_name(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE.0),
            "rendererUnresponsive"
        );
        assert_eq!(
            failed_kind_name(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED.0),
            "rendererExited"
        );
        assert_eq!(
            failed_kind_name(COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED.0),
            "gpuExited"
        );
        assert_eq!(
            failed_reason_name(COREWEBVIEW2_PROCESS_FAILED_REASON_UNRESPONSIVE.0),
            "unresponsive"
        );
        assert_eq!(
            failed_reason_name(COREWEBVIEW2_PROCESS_FAILED_REASON_LAUNCH_FAILED.0),
            "launchFailed"
        );
    }

    #[test]
    fn host_windows_follow_the_task_windows_owner() {
        // sysd's task window: a popup that sysd's compositor adopts.
        let adopter = Parent::Adopted(std::sync::Arc::new(|_| true));
        assert_eq!(placement(1, &adopter), Placement::Adopted);
        let (ex, style, parent) = host_window_style(&Placement::Adopted);
        assert!(style.contains(WS_POPUP) && !style.contains(WS_CHILD));
        assert!(ex.contains(WS_EX_TOOLWINDOW));
        assert_eq!(parent, None);

        // The app's own task window: a child of it from the start, never
        // adopted.
        let own = Parent::Window(0x1234);
        assert_eq!(placement(1, &own), Placement::Child(0x1234));
        let (ex, style, parent) = host_window_style(&Placement::Child(0x1234));
        assert!(style.contains(WS_CHILD) && style.contains(WS_CLIPSIBLINGS));
        assert!(!style.contains(WS_POPUP) && !style.contains(WS_VISIBLE));
        assert!(!ex.contains(WS_EX_TOOLWINDOW));
        assert_eq!(parent, Some(0x1234));

        // No task window, and the cookie manager's hidden view: top-level.
        assert_eq!(placement(1, &Parent::None), Placement::TopLevel);
        assert_eq!(placement(1, &Parent::Hidden), Placement::TopLevel);
        for p in [&adopter, &own] {
            assert_eq!(placement(COOKIE_VIEW, p), Placement::TopLevel);
        }
        let (_, style, parent) = host_window_style(&Placement::TopLevel);
        assert!(style.contains(WS_POPUP) && !style.contains(WS_VISIBLE));
        assert_eq!(parent, None);
    }

    #[test]
    fn the_crash_reporter_is_asked_to_stay_off() {
        assert!(BROWSER_ARGUMENTS.ends_with(" --disable-breakpad"));
    }

    #[test]
    fn the_browser_gets_the_app_s_network() {
        let of = |proxy| browser_arguments(true, proxy);
        assert_eq!(of(Proxy::Windows), BROWSER_ARGUMENTS);
        assert!(of(Proxy::None).ends_with(" --no-proxy-server"));
        assert!(of(Proxy::Loopback(4000)).ends_with(" --proxy-server=http://127.0.0.1:4000"));
        assert!(of(Proxy::Unavailable).contains(" --proxy-server="));
        for (p, port) in [(Some(4000), 4000), (None, 9)] {
            let a = of(Proxy::Only(p));
            let proxy = format!(" --proxy-server=http://127.0.0.1:{port} ");
            assert!(a.contains(&proxy) && a.contains("disable_non_proxied_udp"));
            assert_eq!(a.matches('"').count(), 2, "{a}");
        }
        let a = browser_arguments(false, Proxy::Windows);
        for h in [
            "10.*.*.*",
            "192.168.*.*",
            "169.254.*.*",
            "172.16.*.*",
            "172.31.*.*",
            "100.64.*.*",
            "100.127.*.*",
            "fe8*:*:*",
            "fd*:*:*",
            "*.local",
            "localhost:80",
        ] {
            assert!(a.contains(&format!("MAP {h} ~NOTFOUND")), "{h}");
        }
        assert!(!a.contains("MAP 172.32") && !a.contains("MAP 100.128"));
        assert!(a.starts_with("--host-resolver-rules=\"MAP 10."));
        assert!(a.ends_with("\" --disable-breakpad"));
    }

    /// Chromium's `base::MatchPattern`, without its escapes.
    fn matches(s: &[u8], p: &[u8]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some((b'*', r)) => (0..=s.len()).any(|i| matches(&s[i..], r)),
            Some((b'?', r)) => matches(s, r) || (!s.is_empty() && matches(&s[1..], r)),
            Some((c, r)) => s.first() == Some(c) && matches(&s[1..], r),
        }
    }

    /// Whether the browser started with `arguments` looks `host` up, by
    /// Chromium's `HostMappingRules::RewriteHost`: a rule is held against
    /// the host (an IPv6 address without brackets) and against `host:port`.
    fn looked_up(arguments: &str, host: &str, port: u16) -> bool {
        let rules = arguments
            .split_once("--host-resolver-rules=\"")
            .and_then(|(_, r)| r.split_once('"'))
            .unwrap()
            .0;
        let with_port = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let first = rules.split(',').find_map(|r| {
            let parts: Vec<&str> = r.trim().split(' ').collect();
            let ["MAP", pattern, to] = parts[..] else {
                panic!("{r}")
            };
            [host, &with_port]
                .iter()
                .any(|h| matches(h.as_bytes(), pattern.as_bytes()))
                .then_some(to)
        });
        first != Some("~NOTFOUND")
    }

    #[test]
    fn with_all_through_the_proxy_the_browser_looks_up_only_this_pc() {
        for local in [false, true] {
            let a = browser_arguments(local, Proxy::Only(Some(4000)));
            for (h, port) in [
                ("localhost", 8080),
                ("a.localhost", 8080),
                ("127.0.0.1", 4000),
                ("::1", 8080),
            ] {
                assert!(looked_up(&a, h, port), "{h}");
            }
            for h in [
                "site.example",
                "192.0.2.1",
                "192.168.1.1",
                "2001:db8::1",
                "tv.local",
            ] {
                assert!(!looked_up(&a, h, 443), "{h}");
            }
            // The app's own origins as ever.
            assert!(!looked_up(&a, "localhost", 80));
        }
    }

    #[test]
    fn the_rules_stop_the_local_network_in_every_form_and_nothing_else() {
        let refused = browser_arguments(false, Proxy::Windows);
        let allowed = browser_arguments(true, Proxy::Windows);
        let mapped = |a: &str| {
            // As the browser writes it: hexadecimal groups.
            let [a, b, c, d] = a.parse::<std::net::Ipv4Addr>().unwrap().octets();
            let (hi, lo) = (u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]));
            format!("::ffff:{hi:x}:{lo:x}")
        };
        let v4 = [
            "10.0.0.1",
            "10.255.255.255",
            "192.168.0.0",
            "192.168.1.10",
            "169.254.7.7",
            "172.16.0.1",
            "172.31.255.1",
            "100.64.0.1",
            "100.127.255.255",
        ];
        let v4 = v4.iter().flat_map(|a| [a.to_string(), mapped(a)]);
        let other = [
            "printer.local",
            "printer.local.",
            "a.b.local.",
            "fe80::1",
            "febf::1",
            "fc00::1",
            "fd12:3456::9",
        ];
        for h in v4.chain(other.map(String::from)) {
            for port in [80, 443, 631] {
                assert!(!looked_up(&refused, &h, port), "{h}:{port}");
                assert!(looked_up(&allowed, &h, port), "{h}:{port}");
            }
        }
        let v4 = [
            "9.9.9.9",
            "11.0.0.1",
            "192.169.0.1",
            "172.15.0.1",
            "172.32.0.1",
        ];
        let more = ["100.63.0.1", "100.128.0.1", "161.35.0.1", "172.1.2.3"];
        let v4 = v4
            .iter()
            .chain(&more)
            .flat_map(|a| [a.to_string(), mapped(a)]);
        let names = [
            "fcbarcelona.com",
            "fdic.gov",
            "fe80.example",
            "local.example",
            "notlocal",
            "10.example.com",
            "2001:db8::fd00",
            "2606:4700::1111",
        ];
        for h in v4.chain(names.map(String::from)) {
            for port in [80, 443] {
                assert!(looked_up(&refused, &h, port), "{h}:{port}");
            }
        }
        assert!(!looked_up(&allowed, "localhost", 80));
        assert!(looked_up(&allowed, "localhost", 8080));
    }

    #[test]
    fn console_messages_from_devtools() {
        let m = console_api_called(
            r#"{"type":"warning","args":[{"type":"string","value":"a"},{"type":"number","value":3},
               {"type":"object","description":"Object"}],
               "stackTrace":{"callFrames":[{"url":"https://file.andruna.invalid/android_asset/x.js","lineNumber":4}]}}"#,
        )
        .unwrap();
        assert_eq!(m["level"], "WARNING");
        assert_eq!(m["message"], "a 3 Object");
        assert_eq!(m["source"], "file:///android_asset/x.js");
        assert_eq!(m["line"], 5);
        let e = exception_thrown(
            r#"{"exceptionDetails":{"text":"Uncaught","lineNumber":0,"url":"https://e.com/",
               "exception":{"description":"ReferenceError: x is not defined\n    at <anonymous>:1:1"}}}"#,
        )
        .unwrap();
        assert_eq!(e["message"], "Uncaught ReferenceError: x is not defined");
        assert_eq!(e["level"], "ERROR");
        assert_eq!(e["line"], 1);
    }

    #[test]
    fn frames_go_below_the_title_bar_in_client_pixels() {
        let b = Bounds {
            x: 84,
            y: 467,
            width: 450,
            height: 300,
            visible: true,
            clip: Some([0, 10, 450, 300]),
            main: false,
            holes: vec![[402, 0, 450, 48]],
            window: 0,
            surface: 0,
        };
        let area = |rect, scale| Some(ContentArea { rect, scale });
        let c = to_client(&b, area([0, 48, 618, 1300], 1.0), true);
        assert_eq!((c.x, c.y, c.width, c.height), (84, 515, 450, 300));
        assert_eq!(c.clip, b.clip);
        assert_eq!(c.holes, b.holes);
        // A letterboxed window: offset and scaled.
        let c = to_client(&b, area([100, 48, 400, 648], 0.5), true);
        assert_eq!((c.x, c.y, c.width, c.height), (142, 282, 225, 150));
        assert_eq!(c.clip, Some([0, 5, 225, 150]));
        assert_eq!(c.holes, vec![[201, 0, 225, 24]]);
    }

    #[test]
    fn views_are_cut_to_the_app_area_and_wait_for_it() {
        // A WebView that fills the app's window from its top (y 0), in a
        // task window whose app area starts below a 48 px title bar and
        // ends above a 72 px bottom bar.
        let area = Some(ContentArea {
            rect: [0, 48, 618, 1300],
            scale: 1.0,
        });
        let b = Bounds {
            x: 0,
            y: 0,
            width: 618,
            height: 1252,
            visible: true,
            clip: None,
            main: true,
            holes: Vec::new(),
            window: 0,
            surface: 0,
        };
        let c = to_client(&b, area, true);
        assert_eq!((c.x, c.y, c.width, c.height), (0, 48, 618, 1252));
        assert!(c.visible);
        assert_eq!(c.clip, None);
        // A frame larger than the app's window is cut at its edges, so
        // the title bar and the bottom bar stay uncovered.
        let tall = Bounds {
            y: -10,
            height: 1400,
            ..b.clone()
        };
        let c = to_client(&tall, area, true);
        assert_eq!(c.y, 38);
        assert_eq!(c.clip, Some([0, 10, 618, 1262]));
        // Wholly outside: hidden.
        let below = Bounds {
            y: 2000,
            ..b.clone()
        };
        assert!(!to_client(&below, area, true).visible);
        // Before the compositor said where the app's area is, a view in a
        // task window stays hidden; a top-level view is placed as given.
        assert!(!to_client(&b, None, true).visible);
        assert_eq!(to_client(&b, None, false), b);
    }

    #[test]
    fn background_colors_are_opaque_or_transparent() {
        let c = background_color(None);
        assert_eq!((c.A, c.R, c.G, c.B), (255, 255, 255, 255));
        let c = background_color(Some(0x0000_0000));
        assert_eq!(c.A, 0);
        let c = background_color(Some(0x80FF_8800));
        assert_eq!((c.A, c.R, c.G, c.B), (255, 0xFF, 0x88, 0x00));
    }

    #[test]
    fn occluders_cut_main_window_views() {
        let b = Bounds {
            x: 100,
            y: 50,
            width: 300,
            height: 200,
            visible: true,
            clip: None,
            main: true,
            holes: Vec::new(),
            window: 0,
            surface: 0,
        };
        assert_eq!(window_region(&b, &[]), None);
        // A dialog over the middle; another away from the view.
        let occ = [(2, [150, 100, 250, 200]), (3, [0, 0, 50, 40])];
        let (base, holes) = window_region(&b, &occ).unwrap();
        assert_eq!(base, [0, 0, 300, 200]);
        assert_eq!(holes, vec![[50, 50, 150, 150]]);
        // A view of an activity with a surface of its own (4) is cut by what
        // is above that one, not by itself or what is below it.
        let all = [0, 0, 600, 400];
        let own = |surface| Bounds {
            surface,
            ..b.clone()
        };
        let occ4 = [(7, all), (4, all), (5, [150, 100, 250, 200])];
        let (_, holes) = window_region(&own(4), &occ4).unwrap();
        assert_eq!(holes, vec![[50, 50, 150, 150]]);
        assert_eq!(window_region(&own(4), &occ4[..2]), None);
        assert_eq!(window_region(&own(1), &occ4).unwrap().1.len(), 3);
        // A view in a dialog is not cut by the task's surfaces.
        let d = Bounds {
            main: false,
            ..b.clone()
        };
        assert_eq!(window_region(&d, &occ), None);
        // Views of its own window drawn over it (a close button in a
        // dialog's corner) are cut out, in a dialog too.
        let x = Bounds {
            holes: vec![[260, 10, 290, 40], [400, 0, 410, 10]],
            ..d
        };
        let (base, holes) = window_region(&x, &occ).unwrap();
        assert_eq!(base, [0, 0, 300, 200]);
        assert_eq!(holes, vec![[260, 10, 290, 40]]);
    }

    #[test]
    fn keys_for_devtools() {
        let p: Value =
            serde_json::from_str(&key_event_params(true, "h", "KeyH", "h", 0x48, 0)).unwrap();
        assert_eq!(p["type"], "keyDown");
        assert_eq!(p["text"], "h");
        assert_eq!(p["windowsVirtualKeyCode"], 0x48);
        let p: Value =
            serde_json::from_str(&key_event_params(true, "Backspace", "Backspace", "", 8, 0))
                .unwrap();
        assert_eq!(p["type"], "rawKeyDown");
        assert!(p.get("text").is_none());
        let p: Value =
            serde_json::from_str(&key_event_params(false, "h", "KeyH", "h", 0x48, 8)).unwrap();
        assert_eq!(p["type"], "keyUp");
        assert_eq!(p["modifiers"], 8);
    }

    #[test]
    fn file_chooser_script_calls_the_reserved_object() {
        let s = file_chooser_script();
        assert!(s.contains("https://bridge.andruna.invalid/__andruna/chooseFile"));
        assert!(s.contains("t.type!=='file'"));
    }
    #[test]
    fn geolocation_script_asks_the_reserved_object() {
        let s = geolocation_script();
        assert!(s.contains("var B = \"https://bridge.andruna.invalid/__andruna/geolocation\";"));
        assert!(!s.contains("@BRIDGE@"));
        for m in ["getCurrentPosition", "watchPosition", "clearWatch"] {
            assert!(s.contains(&format!("['{m}', {m}]")), "{m}");
        }
    }

    #[test]
    fn interface_script_names_its_object() {
        let s = interface_script("Android", &["show".into(), "get\"x".into()]);
        assert!(s.contains("var n=\"Android\""));
        assert!(s.contains("\"get\\\"x\""));
        assert!(s.contains(url::BRIDGE_ORIGIN));
    }
}
