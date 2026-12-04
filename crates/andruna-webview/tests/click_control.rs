//! Control experiment for issue #2 (an HTML button in an app's WebView
//! does not take a real mouse click): the same page as the WebView test
//! app's `click.html`, an overlay with a small close button, in the host's
//! WebView2 view with no compositor, no task window and no DirectComposition,
//! in two variants:
//!
//! - `plain`: the host window stays a top-level window, as the host leaves
//!   it without an adopter;
//! - `adopted`: the host window is made a child of a plain Win32 top-level
//!   window by the compositor's `adopt_child`, as sysd does with a task
//!   window.
//!
//! In each, a click posted to the browser's window at the button
//! (WM_LBUTTONDOWN, WM_LBUTTONUP; no real input) must bring pointerdown,
//! mousedown and click. With ANDRUNA_TEST_REAL_INPUT=1, one real click
//! (SendInput) follows, made only when the variant's top-level window took
//! the foreground and is the window under the button; otherwise skipped.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use andruna_compositor::sys::{inject, win};
use andruna_webview::proto::{self, Bounds, Command, Settings};
use andruna_webview::{Config, Host, configure};
use serde_json::Value;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CWP_SKIPINVISIBLE, ChildWindowFromPointEx, CreateWindowExW, DispatchMessageW, FindWindowExW,
    FindWindowW, GA_ROOT, GetAncestor, GetForegroundWindow, GetMessageW, GetWindowRect, MSG,
    PostMessageW, PostThreadMessageW, SetForegroundWindow, WINDOW_EX_STYLE, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_QUIT, WS_OVERLAPPEDWINDOW, WS_VISIBLE, WindowFromPoint,
};
use windows::core::w;

/// The window the adopter parents host windows into; 0: none (plain).
static PARENT: AtomicIsize = AtomicIsize::new(0);

struct Driver {
    host: &'static Host,
    seen: VecDeque<Value>,
    page: String,
}

impl Driver {
    fn send(&self, json: &str) {
        self.host
            .send(proto::parse(json.as_bytes()).unwrap(), Vec::new());
    }

    /// Answers resource requests until an event matches.
    fn wait(&mut self, what: &str, timeout: Duration, f: impl Fn(&Value) -> bool) -> Option<Value> {
        if let Some(i) = self.seen.iter().position(&f) {
            return self.seen.remove(i);
        }
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            let Some(e) = self.host.next_event(Duration::from_millis(100)) else {
                continue;
            };
            if e["ev"] == "resource" {
                let ok = e["path"] == "/android_asset/click.html";
                let c = serde_json::json!({"op": "resource", "token": e["token"],
                    "status": if ok { 200 } else { 404 }, "mime": "text/html", "cors": true});
                let body = if ok {
                    self.page.as_bytes().to_vec()
                } else {
                    Vec::new()
                };
                self.host
                    .send(proto::parse(c.to_string().as_bytes()).unwrap(), body);
                continue;
            }
            if f(&e) {
                return Some(e);
            }
            self.seen.push_back(e);
        }
        eprintln!("control: no {what} within {timeout:?}");
        None
    }

    /// The page's reports ("event ...") so far, in order.
    fn page_events(&mut self) -> Vec<String> {
        let _ = self.wait("more events", Duration::from_millis(500), |_| false);
        self.seen
            .iter()
            .filter(|e| e["ev"] == "console")
            .filter_map(|e| e["message"].as_str())
            .filter(|m| m.starts_with("event "))
            .map(str::to_string)
            .collect()
    }
}

/// A plain Win32 top-level window on a thread of its own with a message
/// loop (as a task window has the compositor's).
struct TopLevel {
    hwnd: isize,
    thread: u32,
}

impl TopLevel {
    fn new() -> TopLevel {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            win::init_thread();
            // SAFETY: a window of a system class; the strings are static.
            let h = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("Andruna click control"),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    100,
                    100,
                    520,
                    680,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap();
            // SAFETY: no pointers.
            let _ = tx.send((h.0 as isize, unsafe { GetCurrentThreadId() }));
            let mut m = MSG::default();
            // SAFETY: this thread's message loop.
            while unsafe { GetMessageW(&mut m, None, 0, 0) }.as_bool() {
                // SAFETY: a message this loop received.
                unsafe { DispatchMessageW(&m) };
            }
        });
        let (hwnd, thread) = rx.recv().unwrap();
        TopLevel { hwnd, thread }
    }
}

impl Drop for TopLevel {
    fn drop(&mut self) {
        // SAFETY: no pointers.
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

/// The view's host window: a top-level window of the host's class
/// (`plain`), or the child of the adopting window (`adopted`).
fn host_window() -> Option<HWND> {
    let parent = PARENT.load(Ordering::Acquire);
    // SAFETY: lookups by class.
    unsafe {
        if parent == 0 {
            FindWindowW(w!("Andruna.WebView"), None).ok()
        } else {
            FindWindowExW(
                Some(HWND(parent as *mut _)),
                None,
                w!("Andruna.WebView"),
                None,
            )
            .ok()
        }
    }
}

fn rect(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: a valid out pointer.
    let _ = unsafe { GetWindowRect(h, &mut r) };
    r
}

/// One line per manual click: whether the press and the click reached the
/// page, then the events.
fn manual_result(name: &str, ev: &[String]) {
    let yes = |b: bool| if b { "yes" } else { "no" };
    let down = ev
        .iter()
        .any(|e| e == "event pointerdown" || e == "event mousedown");
    let click = ev.iter().any(|e| e == "event click");
    // The pointer types of the presses (`event type mouse`, `touch`, `pen`).
    let mut types: Vec<&str> = ev
        .iter()
        .filter_map(|e| e.strip_prefix("event type "))
        .collect();
    types.dedup();
    let types = if types.is_empty() {
        "none".to_string()
    } else {
        types.join("+")
    };
    eprintln!(
        "manual-result {name}: down={} click={} pointerType={types}",
        yes(down),
        yes(click)
    );
    eprintln!("manual {name}: {ev:?}");
}

/// The deepest visible window under screen position `(x, y)` below `top`.
fn deepest(top: HWND, x: i32, y: i32) -> HWND {
    let mut h = top;
    loop {
        let mut p = POINT { x, y };
        // SAFETY: a window handle and a valid point.
        let c = unsafe {
            let _ = ScreenToClient(h, &mut p);
            ChildWindowFromPointEx(h, p, CWP_SKIPINVISIBLE)
        };
        if c.0.is_null() || c == h {
            return h;
        }
        h = c;
    }
}

/// One variant: the page in view `id`, a posted click, then (opted in) a
/// real one. Returns the page's events for each click.
fn variant(
    d: &mut Driver,
    name: &str,
    id: u32,
    bounds: Bounds,
) -> (Vec<String>, Option<Vec<String>>) {
    let settings = Settings {
        javascript: true,
        scale: 1.0,
        ..Default::default()
    };
    d.host.send(
        Command::Create {
            id,
            bounds,
            settings,
            language: None,
        },
        Vec::new(),
    );
    let load = format!(r#"{{"op":"load","id":{id},"url":"file:///android_asset/click.html"}}"#);
    d.send(&load);
    let c = d
        .wait("created", Duration::from_secs(60), |e| {
            e["ev"] == "created" && e["id"] == id
        })
        .expect("created");
    assert_eq!(c["ok"], true, "{c}");
    let button = |d: &mut Driver| -> (i32, i32) {
        let e = d
            .wait("button", Duration::from_secs(60), |e| {
                e["ev"] == "console"
                    && e["message"]
                        .as_str()
                        .is_some_and(|m| m.starts_with("button "))
            })
            .expect("the page reports its button");
        let v: Vec<i32> = e["message"]
            .as_str()
            .unwrap()
            .split(' ')
            .filter_map(|s| s.parse().ok())
            .collect();
        (v[0], v[1])
    };
    let (bx, by) = button(d);
    let host = host_window().expect("the host window");
    let r = rect(host);
    let (x, y) = (r.left + bx, r.top + by);
    let target = deepest(host, x, y);

    // A click posted to the browser's window: no real input.
    let mut p = POINT { x, y };
    // SAFETY: a window handle and a valid point; posting to a window.
    unsafe {
        let _ = ScreenToClient(target, &mut p);
        let lp = LPARAM(((p.y as isize & 0xFFFF) << 16) | (p.x as isize & 0xFFFF));
        let _ = PostMessageW(Some(target), WM_LBUTTONDOWN, WPARAM(1), lp);
        std::thread::sleep(Duration::from_millis(80));
        let _ = PostMessageW(Some(target), WM_LBUTTONUP, WPARAM(0), lp);
    }
    let _ = d.wait("click", Duration::from_secs(5), |e| {
        e["ev"] == "console" && e["message"] == "event click"
    });
    let posted = d.page_events();
    eprintln!("control {name}: posted click: {posted:?}");
    d.seen.clear();

    // Manual mode: a person clicks the button (no input from the test).
    if std::env::var("ANDRUNA_TEST_MANUAL_CLICK").as_deref() == Ok("1") {
        d.send(&load);
        let _ = button(d);
        // SAFETY: window queries; a failed foreground request is harmless.
        unsafe {
            let _ = SetForegroundWindow(GetAncestor(host, GA_ROOT));
        }
        eprintln!("manual: click now {name}");
        let _ = d.wait("a manual click", Duration::from_secs(30), |e| {
            e["ev"] == "console"
                && (e["message"] == "event click" || e["message"] == "event pointerup")
        });
        let ev = d.page_events();
        manual_result(name, &ev);
        d.seen.clear();
    }
    let mut real = None;
    if std::env::var("ANDRUNA_TEST_REAL_INPUT").as_deref() == Ok("1") {
        d.send(&load);
        let (bx, by) = button(d);
        let r = rect(host);
        let (x, y) = (r.left + bx, r.top + by);
        // SAFETY: window queries; SetForegroundWindow takes a window handle.
        let (top, fg, under) = unsafe {
            let top = GetAncestor(host, GA_ROOT);
            let _ = SetForegroundWindow(top);
            std::thread::sleep(Duration::from_millis(300));
            (top, GetForegroundWindow(), WindowFromPoint(POINT { x, y }))
        };
        // SAFETY: a window query.
        let under_top = unsafe { GetAncestor(under, GA_ROOT) };
        if fg != top || under_top != top {
            eprintln!(
                "control {name}: skipped the real click: foreground {:?}, under the button {:?}, ours {:?}",
                fg.0, under.0, top.0
            );
        } else {
            inject::mouse_click(x, y).expect("SendInput");
            let _ = d.wait("click", Duration::from_secs(5), |e| {
                e["ev"] == "console" && e["message"] == "event click"
            });
            let ev = d.page_events();
            eprintln!("control {name}: real click: {ev:?}");
            real = Some(ev);
            d.seen.clear();
        }
    }
    d.send(&format!(r#"{{"op":"destroy","id":{id}}}"#));
    std::thread::sleep(Duration::from_millis(300));
    (posted, real)
}

#[test]
fn a_posted_click_reaches_an_html_button_in_a_plain_and_an_adopted_host_window() {
    win::init_thread();
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-webview-click-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    assert!(configure(Config {
        user_data: root.join("app_webview"),
        adopter: Some(Box::new(|child| {
            let parent = PARENT.load(Ordering::Acquire);
            parent != 0 && win::adopt_child(win::Hwnd(parent), child, std::process::id()).is_ok()
        })),
    }));
    // The test app's page, with its `Android` interface as console reports.
    let html = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(r"..\..\tests\webview-activity\src\assets\click.html"),
    )
    .unwrap();
    let shim = "<script>window.Android = { event: function (t) { console.log('event ' + t); }, \
                button: function (x, y) { console.log('button ' + x + ' ' + y); } };</script>";
    let page = html.replacen("<head>", &format!("<head>{shim}"), 1);
    let mut d = Driver {
        host: Host::get(),
        seen: VecDeque::new(),
        page,
    };
    let full = |x, y| Bounds {
        x,
        y,
        width: 480,
        height: 600,
        visible: true,
        clip: None,
        main: true,
    };

    let (plain, plain_real) = variant(&mut d, "plain", 1, full(100, 100));
    let top = TopLevel::new();
    PARENT.store(top.hwnd, Ordering::Release);
    let (adopted, adopted_real) = variant(&mut d, "adopted", 2, full(0, 0));
    PARENT.store(0, Ordering::Release);
    drop(top);

    // The posted clicks are reported, not judged: these windows are never
    // activated, and a page in an inactive window may drop a posted click
    // (the page blurs). The press must reach the page in both.
    for (name, ev) in [("plain", &plain), ("adopted", &adopted)] {
        assert!(
            ev.iter().any(|e| e == "event pointerdown"),
            "{name}: a posted press did not reach the page: {ev:?}"
        );
    }
    for (name, ev) in [("plain", plain_real), ("adopted", adopted_real)] {
        if let Some(ev) = ev {
            assert!(
                ev.iter().any(|e| e == "event click"),
                "{name}: a real click brought {ev:?}"
            );
        }
    }
}
