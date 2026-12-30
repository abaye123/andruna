//! A test program for the host outside an app: loads one URL in one view
//! and prints the host's events as JSON lines, for the AppContainer tests
//! (`tests/appcontainer.rs`, `tests/app_window.rs`), which run it inside a
//! package's container.
//!
//! ```text
//! andruna-webview-probe <user data folder> <adopt|top|child> <url> [linger ms]
//! ```
//!
//! `html:<document>` in place of the URL loads that document at an https
//! URL (a secure context), without the network.
//!
//! With `adopt`, the view's window is offered for adoption: the probe
//! prints `hwnd <value>` and waits (up to 20 s) until another process made
//! it a child window, as sysd's compositor does. With `child`, the probe
//! opens a top-level window of its own first, as andruna-app does for the
//! app's own task window (`window_owner = "app"`, ADR 0172), prints
//! `parent <value>`, and the view's window is created as its child
//! ([`Parent::Window`]). After the page finished it prints the document's
//! title (`title <json>`), keeps the window for `linger` milliseconds
//! (default 0; the host's events are still printed meanwhile) and exits
//! with 0, or with 1 when the view could not be created. A page's camera
//! and microphone requests are granted (the tests use fake devices), or
//! answered as the page's last console message `ANSWER <what>` says: `all`,
//! `audio`, `none`, or `late` (granted only once it was canceled). `USES
//! <all|camera|microphone|none>` says what an app may use of the two from
//! then on, as sysd does, and `USES_SOON` says it half a second later.
//! `https://frame.invalid/` is the page itself again, for a frame of
//! another origin.
//!
//! `andruna-webview-probe start-wait <browser>` loads nothing: it starts
//! stand-ins for browser processes that hang ([`stand_in`]), for
//! `tests/start_wait.rs`.

use std::io::Write;
use std::time::{Duration, Instant};

use andruna_webview::host::{InUse, set_in_use};
use andruna_webview::proto::{Bounds, Command, Settings};
use andruna_webview::{Config, Host, Parent, configure, set_task_layout};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GA_PARENT, GetAncestor, GetDesktopWindow};

fn adopt(raw: isize) -> bool {
    println!("hwnd {raw}");
    let _ = std::io::stdout().flush();
    let h = HWND(raw as *mut _);
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        // SAFETY: queries of a window handle; no pointers.
        let child = unsafe { GetAncestor(h, GA_PARENT) != GetDesktopWindow() };
        if child {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// The probe's own top-level window, standing in for the app's task window
/// (andruna-compositor's window in andruna-app): on a thread of its own
/// with a message loop, per-monitor DPI aware, with mouse input routed
/// through pointer messages as andruna-compositor sets up its thread.
mod own_window {
    use std::sync::mpsc;

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::CreateSolidBrush;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::Pointer::EnableMouseInPointer;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    /// The window's background, 0xBBGGRR (`#205090`).
    const BACKGROUND: u32 = 0x90_5020;

    extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if m == WM_DESTROY {
            // SAFETY: no pointers.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        // SAFETY: forwarding the message as received.
        unsafe { DefWindowProcW(h, m, wp, lp) }
    }

    /// Opens the window; its handle, or `None` when it could not be made.
    pub fn open() -> Option<isize> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("own-window".into())
            .spawn(move || {
                // SAFETY: thread setup, class registration and window
                // creation with static strings, then this thread's message
                // loop.
                unsafe {
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    let _ = EnableMouseInPointer(true);
                    let Ok(inst) = GetModuleHandleW(None) else {
                        let _ = tx.send(None);
                        return;
                    };
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(wndproc),
                        hInstance: inst.into(),
                        lpszClassName: w!("AndrunaProbeOwnWindow"),
                        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                        hbrBackground: CreateSolidBrush(COLORREF(BACKGROUND)),
                        ..Default::default()
                    };
                    RegisterClassW(&wc);
                    let h = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("AndrunaProbeOwnWindow"),
                        w!("Andruna app-owned window probe"),
                        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
                        100,
                        100,
                        640,
                        480,
                        None,
                        None,
                        Some(inst.into()),
                        None,
                    );
                    let _ = tx.send(h.ok().map(|h| h.0 as isize));
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .ok()?;
        rx.recv().ok().flatten()
    }
}

/// Stand-ins for browser processes that hang as they start (ADR 0288):
/// copies of this program whose first thread waits without end, for a busy
/// pipe or for something else.
mod stand_in {
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Pipes::{
        CreateNamedPipeW, NMPWAIT_WAIT_FOREVER, PIPE_TYPE_BYTE, WaitNamedPipeW,
    };
    use windows::core::{HSTRING, Owned};

    const PIPE: &str = r"\\.\pipe\LOCAL\andruna-stand-in";

    fn open() -> windows::core::Result<Owned<HANDLE>> {
        // SAFETY: a NUL-terminated name; the new handle is owned at once.
        unsafe {
            CreateFileW(
                &HSTRING::from(PIPE),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
            .map(|h| Owned::new(h))
        }
    }

    /// A stand-in's only thread: `pipe` waits for the busy pipe, `read` for
    /// input that does not come.
    pub fn child(what: &str) {
        if what == "read" {
            let _ = std::io::stdin().read_line(&mut String::new());
        } else {
            let busy = open().is_err_and(|e| e.code() == ERROR_PIPE_BUSY.to_hresult());
            assert!(busy, "the pipe is not busy");
            // SAFETY: a NUL-terminated name.
            let _ = unsafe { WaitNamedPipeW(&HSTRING::from(PIPE), NMPWAIT_WAIT_FOREVER) };
        }
    }

    fn start(exe: &Path, what: &str) -> Child {
        Command::new(exe)
            .args(["stand-in", what])
            .stdin(Stdio::piped())
            .spawn()
            .expect("a stand-in")
    }

    /// Starts them and prints which ended within 8 s (`<name> freed` or
    /// `<name> waits`). `browser` is a copy with the browser's file name.
    pub fn run(browser: &Path) {
        // SAFETY: a NUL-terminated name; the handle is owned at once.
        let pipe = unsafe {
            let h = CreateNamedPipeW(
                &HSTRING::from(PIPE),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE,
                1,
                0,
                0,
                0,
                None,
            );
            assert!(!h.is_invalid(), "no pipe");
            Owned::new(h)
        };
        let taken = open().expect("the free pipe");
        let own = std::env::current_exe().expect("this program");
        let before = start(browser, "pipe");
        andruna_webview::start_wait::watch();
        let mut all = [
            ("before", before),
            ("stuck", start(browser, "pipe")),
            ("stuck too", start(browser, "pipe")),
            ("reading", start(browser, "read")),
            ("other file", start(&own, "pipe")),
        ];
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        for (name, c) in &mut all {
            let ended = c.try_wait().expect("its state");
            println!(
                "{name} {}",
                match ended {
                    None => "waits",
                    Some(s) if s.success() => "freed",
                    Some(_) => "failed",
                }
            );
            let _ = c.kill();
            let _ = c.wait();
        }
        drop((taken, pipe));
        println!("done");
    }
}

/// Where the page of `html:` is again.
const FRAME: &str = "https://frame.invalid/";

fn uses(what: &str) {
    set_in_use(InUse {
        camera: matches!(what, "all" | "camera"),
        microphone: matches!(what, "all" | "microphone"),
    });
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("stand-in") => return stand_in::child(&args[2]),
        Some("start-wait") => return stand_in::run(std::path::Path::new(&args[2])),
        _ => {}
    }
    if args.len() < 4 {
        eprintln!("usage: andruna-webview-probe <user data> <adopt|top|child> <url> [linger ms]");
        std::process::exit(2);
    }
    let linger = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(0u64);
    let parent = match args[2].as_str() {
        "adopt" => Parent::Adopted(std::sync::Arc::new(adopt)),
        "child" => {
            let Some(h) = own_window::open() else {
                println!("exit: the probe's own window could not be opened");
                std::process::exit(1);
            };
            println!("parent {h}");
            let _ = std::io::stdout().flush();
            Parent::Window(h)
        }
        _ => Parent::None,
    };
    // No compositor tells the probe where an app's area is: the whole
    // window is (a view in a task window stays hidden until it is known).
    if !matches!(parent, Parent::None) {
        set_task_layout([0, 0, 16384, 16384], 1.0, Vec::new());
    }
    configure(Config {
        user_data: args[1].clone().into(),
        suffixes: true,
        parent,
        proxy: Default::default(),
    });
    let host = Host::get();
    host.send(
        Command::Create {
            id: 1,
            bounds: Bounds {
                x: 20,
                y: 60,
                width: 400,
                height: 300,
                visible: true,
                clip: None,
                main: true,
                holes: Vec::new(),
                window: 0,
                surface: 0,
            },
            settings: Settings {
                javascript: true,
                ..Default::default()
            },
            language: None,
        },
        Vec::new(),
    );
    let page = args[3].strip_prefix("html:");
    if page.is_some_and(|p| p.contains(FRAME)) {
        host.send(Command::Intercept { id: 1, on: true }, Vec::new());
    }
    match page {
        Some(page) => host.send(
            Command::LoadData {
                id: 1,
                base_url: Some("https://probe.invalid/".into()),
                mime: "text/html".into(),
                history_url: None,
            },
            page.as_bytes().to_vec(),
        ),
        None => host.send(
            Command::Load {
                id: 1,
                url: args[3].clone(),
                headers: Vec::new(),
            },
            Vec::new(),
        ),
    }
    let print = |e: &serde_json::Value| {
        println!("{e}");
        let _ = std::io::stdout().flush();
    };
    let grant = |token: &serde_json::Value, what: &str| {
        host.send(
            Command::Permission {
                token: token.as_u64().unwrap_or(0),
                video: matches!(what, "all" | "late"),
                audio: what != "none",
            },
            Vec::new(),
        );
    };
    let answers = std::cell::RefCell::new("all".to_string());
    // What the page asks for, and the answers it wants.
    let capture = |e: &serde_json::Value| {
        let what = answers.borrow().clone();
        match e["ev"].as_str() {
            Some("console") => {
                if let Some(w) = e["message"]
                    .as_str()
                    .and_then(|m| m.strip_prefix("ANSWER "))
                {
                    *answers.borrow_mut() = w.to_string();
                }
                let said = |p| e["message"].as_str().and_then(|m| m.strip_prefix(p));
                if let Some(w) = said("USES ") {
                    uses(w);
                } else if let Some(w) = said("USES_SOON ").map(str::to_string) {
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(500));
                        uses(&w);
                    });
                }
            }
            Some("resource") => {
                let mine = e["url"] == FRAME;
                let answer = serde_json::json!({
                    "op": "resource", "token": e["token"], "status": 200,
                    "mime": "text/html", "pass": !mine,
                });
                let data = page.filter(|_| mine).unwrap_or_default();
                match serde_json::from_value(answer) {
                    Ok(c) => host.send(c, data.as_bytes().to_vec()),
                    Err(e) => println!("exit: {e}"),
                }
            }
            Some("permission") if what != "late" => grant(&e["token"], &what),
            Some("permissionCanceled") => grant(&e["request"], "late"),
            _ => {}
        }
    };
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        let Some(e) = host.next_event(Duration::from_millis(100)) else {
            continue;
        };
        print(&e);
        capture(&e);
        match e["ev"].as_str() {
            Some("created") if e["ok"] != true => std::process::exit(1),
            Some("pageFinished") => {
                host.send(
                    Command::Eval {
                        id: 1,
                        token: 1,
                        script: "document.title".into(),
                    },
                    Vec::new(),
                );
            }
            Some("evalResult") => {
                println!("title {}", e["result"].as_str().unwrap_or(""));
                let _ = std::io::stdout().flush();
                // The window stays; what the page reports meanwhile (its
                // console) is printed.
                let until = Instant::now() + Duration::from_millis(linger);
                while let Some(left) = until.checked_duration_since(Instant::now()) {
                    if let Some(e) = host.next_event(left.min(Duration::from_millis(100))) {
                        print(&e);
                        capture(&e);
                    }
                }
                std::process::exit(0);
            }
            _ => {}
        }
    }
    std::process::exit(3);
}
