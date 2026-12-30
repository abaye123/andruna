//! Algorithmic darkening on the real WebView2 runtime (ADR 0227), driven
//! as the Java provider drives the host: the view's settings say whether
//! pages prefer a dark scheme and whether they are darkened, and the test
//! reads what the page computes (`prefers-color-scheme`, its colors) and
//! what the window shows (pixels of the view's window, captured with
//! `PrintWindow`). Algorithmic darkening happens when the page is painted,
//! so a darkened page still computes its light colors: only the pixels
//! show it.
//!
//! - Light (the default): the page is white, and a page that supports
//!   both schemes shows its light style, whatever Windows' theme.
//! - Dark theme with darkening allowed: a light-only page is darkened; a
//!   page that declares a dark scheme shows its own dark style, not
//!   darkened (its white box stays white). The change reaches a page
//!   already shown and the next pages.
//! - Dark theme without darkening: the dark page shows its dark style, the
//!   light-only page stays light.
//! - A view created with a dark theme darkens its first page.
//!
//! The view's window stays a top-level window (no compositor here); it
//! must be on an unlocked desktop for the capture.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use andruna_webview::proto::{self, Bounds, Command, Settings};
use andruna_webview::{Config, Host, Parent, configure};
use serde_json::Value;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClientRect, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::w;

/// A page with only a light style: white, with black text.
const LIGHT: &str = r#"<!doctype html><html><head><title>light</title><style>
html, body { margin: 0; height: 100%; background: rgb(255, 255, 255); color: rgb(0, 0, 0); }
</style></head><body><p>Light only</p></body></html>"#;

/// A page that declares both schemes and styles itself for each: in its
/// dark style the background is dark blue and the box white.
const SCHEMES: &str = r#"<!doctype html><html><head><title>schemes</title>
<meta name="color-scheme" content="light dark"><style>
html, body { margin: 0; height: 100%; background: rgb(255, 255, 255); }
#box { position: absolute; left: 200px; top: 100px; width: 120px; height: 120px;
       background: rgb(0, 0, 0); }
@media (prefers-color-scheme: dark) {
  html, body { background: rgb(30, 30, 90); }
  #box { background: rgb(255, 255, 255); }
}
</style></head><body><div id="box"></div></body></html>"#;

/// Where the page's background is sampled, and the box.
const BACKGROUND: (i32, i32) = (40, 300);
const BOX: (i32, i32) = (260, 160);

struct Driver {
    host: &'static Host,
    seen: VecDeque<Value>,
    token: u64,
}

impl Driver {
    fn send(&self, json: &str) {
        let c = proto::parse(json.as_bytes()).unwrap();
        self.host.send(c, Vec::new());
    }

    /// Answers resource requests as the Java side would, until an event
    /// matches.
    fn wait(&mut self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        if let Some(i) = self.seen.iter().position(&f) {
            return self.seen.remove(i).unwrap();
        }
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            let Some(e) = self.host.next_event(Duration::from_millis(200)) else {
                continue;
            };
            eprintln!("event {e}");
            if e["ev"] == "resource" {
                let body = match e["path"].as_str().unwrap() {
                    "/android_asset/light.html" => LIGHT,
                    "/android_asset/schemes.html" => SCHEMES,
                    _ => "",
                };
                let status = if body.is_empty() { 404 } else { 200 };
                let c = serde_json::json!({"op": "resource", "token": e["token"],
                    "status": status, "mime": "text/html"});
                let c = proto::parse(c.to_string().as_bytes()).unwrap();
                self.host.send(c, body.as_bytes().to_vec());
            }
            if f(&e) {
                return e;
            }
            self.seen.push_back(e);
        }
        panic!("no {what} within 60 s; seen {:?}", self.seen);
    }

    fn load(&mut self, page: &str) {
        let url = format!("file:///android_asset/{page}");
        self.send(&serde_json::json!({"op": "load", "id": 1, "url": url}).to_string());
        self.wait(&format!("{page} finished"), |e| {
            e["ev"] == "pageFinished" && e["url"] == url.as_str()
        });
    }

    fn settings(&self, dark_scheme: bool, auto_dark: bool) {
        self.host.send(
            Command::Settings {
                id: 1,
                settings: settings(dark_scheme, auto_dark),
            },
            Vec::new(),
        );
    }

    /// What the page computes: whether it matches a dark scheme, and its
    /// background color.
    fn computed(&mut self) -> (bool, String) {
        self.token += 1;
        let token = self.token;
        let script = "[matchMedia('(prefers-color-scheme: dark)').matches, \
                      getComputedStyle(document.body).backgroundColor]";
        self.send(
            &serde_json::json!({"op": "eval", "id": 1, "token": token, "script": script})
                .to_string(),
        );
        let r = self.wait("evalResult", |e| {
            e["ev"] == "evalResult" && e["token"] == token
        });
        let v: Value = serde_json::from_str(r["result"].as_str().unwrap()).unwrap();
        (v[0].as_bool().unwrap(), v[1].as_str().unwrap().to_string())
    }
}

fn settings(dark_scheme: bool, auto_dark: bool) -> Settings {
    Settings {
        javascript: true,
        scale: 1.0,
        dark_scheme,
        auto_dark,
        ..Default::default()
    }
}

/// The view's window: the visible window of the host's class in this
/// process.
fn view_window() -> HWND {
    let mut after = None;
    loop {
        // SAFETY: plain Win32 queries with a class name that is a literal.
        let h = unsafe { FindWindowExW(None, after, w!("Andruna.WebView"), None) }
            .expect("no view window");
        let mut pid = 0;
        // SAFETY: as above, `pid` lives across the call.
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        // SAFETY: as above.
        if pid == std::process::id() && unsafe { IsWindowVisible(h) }.as_bool() {
            return h;
        }
        after = Some(h);
    }
}

/// The view window's client area as 0x00RRGGBB pixels, with its width.
fn capture(h: HWND) -> (Vec<u32>, i32) {
    let mut r = RECT::default();
    // SAFETY: Win32 GDI calls on objects made and released here; the
    // buffers live across the calls.
    unsafe {
        GetClientRect(h, &mut r).unwrap();
        let (w, ht) = (r.right - r.left, r.bottom - r.top);
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, ht);
        let old = SelectObject(dc, bmp.into());
        // PW_CLIENTONLY | PW_RENDERFULLCONTENT: WebView2's composition
        // content included.
        let ok = PrintWindow(h, dc, PRINT_WINDOW_FLAGS(1 | 2)).as_bool();
        SelectObject(dc, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -ht,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u32; (w * ht) as usize];
        let lines = GetDIBits(
            dc,
            bmp,
            0,
            ht as u32,
            Some(px.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        assert!(ok && lines == ht, "PrintWindow failed");
        (px.into_iter().map(|p| p & 0x00FF_FFFF).collect(), w)
    }
}

fn rgb(p: u32) -> (u8, u8, u8) {
    ((p >> 16) as u8, (p >> 8) as u8, p as u8)
}

fn near(a: (u8, u8, u8), b: (u8, u8, u8)) -> bool {
    a.0.abs_diff(b.0) <= 8 && a.1.abs_diff(b.1) <= 8 && a.2.abs_diff(b.2) <= 8
}

/// Waits until the window shows what `f` accepts at the background and
/// box points (the page repaints after a change); the last sample.
fn shows(
    what: &str,
    f: impl Fn((u8, u8, u8), (u8, u8, u8)) -> bool,
) -> ((u8, u8, u8), (u8, u8, u8)) {
    let h = view_window();
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let (px, w) = capture(h);
        let at = |(x, y): (i32, i32)| rgb(px[(y * w + x) as usize]);
        let (bg, bx) = (at(BACKGROUND), at(BOX));
        if f(bg, bx) {
            return (bg, bx);
        }
        assert!(
            Instant::now() < end,
            "the window does not show {what}: background {bg:?}, box {bx:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

const WHITE: (u8, u8, u8) = (255, 255, 255);
const BLACK: (u8, u8, u8) = (0, 0, 0);
const DARK_BLUE: (u8, u8, u8) = (30, 30, 90);

fn dark(c: (u8, u8, u8)) -> bool {
    c.0 < 80 && c.1 < 80 && c.2 < 80
}

#[test]
fn pages_are_darkened_as_the_apps_theme_and_settings_say() {
    // Pixels as the host's thread sees them (the page's CSS pixels at
    // scale 1), not scaled for a DPI-unaware thread.
    // SAFETY: a setting of this thread only.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let root = std::env::temp_dir().join(format!("andruna-webview-dark-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    assert!(configure(Config {
        user_data: root.join("app_webview"),
        suffixes: true,
        parent: Parent::None,
        proxy: Default::default(),
    }));
    let mut d = Driver {
        host: Host::get(),
        seen: VecDeque::new(),
        token: 0,
    };
    d.host.send(
        Command::Create {
            id: 1,
            bounds: Bounds {
                x: 60,
                y: 60,
                width: 480,
                height: 360,
                visible: true,
                clip: None,
                main: true,
                holes: Vec::new(),
                window: 0,
                surface: 0,
            },
            settings: settings(false, false),
            language: None,
        },
        Vec::new(),
    );
    let created = d.wait("created", |e| e["ev"] == "created");
    assert_eq!(created["ok"], true, "{created}");

    // Light: white, and the two-scheme page in its light style.
    d.load("light.html");
    assert_eq!(d.computed(), (false, "rgb(255, 255, 255)".into()));
    shows("a white page", |bg, _| near(bg, WHITE));
    d.load("schemes.html");
    assert_eq!(d.computed(), (false, "rgb(255, 255, 255)".into()));
    shows("the light style", |bg, bx| {
        near(bg, WHITE) && near(bx, BLACK)
    });

    // The app's theme turns dark with darkening allowed: the page shown
    // takes its own dark style, not darkened (the box stays white).
    d.settings(true, true);
    shows("the page's own dark style", |bg, bx| {
        near(bg, DARK_BLUE) && near(bx, WHITE)
    });
    assert_eq!(d.computed(), (true, "rgb(30, 30, 90)".into()));
    // A light-only page is darkened when it is painted: it still computes
    // white (and prefers a dark scheme, as on Android with a dark theme).
    d.load("light.html");
    assert_eq!(d.computed(), (true, "rgb(255, 255, 255)".into()));
    let (bg, _) = shows("a darkened page", |bg, _| dark(bg));
    eprintln!("darkened white: {bg:?}");

    // Dark theme, darkening not allowed: the light-only page stays light,
    // the two-scheme page is dark in its own style.
    d.settings(true, false);
    shows("the light-only page undarkened", |bg, _| near(bg, WHITE));
    assert_eq!(d.computed(), (true, "rgb(255, 255, 255)".into()));
    d.load("schemes.html");
    assert_eq!(d.computed(), (true, "rgb(30, 30, 90)".into()));
    shows("the page's own dark style", |bg, bx| {
        near(bg, DARK_BLUE) && near(bx, WHITE)
    });

    // Back to a light theme.
    d.settings(false, false);
    shows("the light style again", |bg, bx| {
        near(bg, WHITE) && near(bx, BLACK)
    });
    assert_eq!(d.computed(), (false, "rgb(255, 255, 255)".into()));

    d.send(r#"{"op":"destroy","id":1}"#);

    // A view created dark (the app's theme is dark) darkens its first page.
    d.host.send(
        Command::Create {
            id: 1,
            bounds: Bounds {
                x: 60,
                y: 60,
                width: 480,
                height: 360,
                visible: true,
                clip: None,
                main: true,
                holes: Vec::new(),
                window: 0,
                surface: 0,
            },
            settings: settings(true, true),
            language: None,
        },
        Vec::new(),
    );
    let created = d.wait("created dark", |e| e["ev"] == "created");
    assert_eq!(created["ok"], true, "{created}");
    d.load("light.html");
    assert_eq!(d.computed(), (true, "rgb(255, 255, 255)".into()));
    shows("a darkened first page", |bg, _| dark(bg));
    d.send(r#"{"op":"destroy","id":1}"#);
    let _ = std::fs::remove_dir_all(&root);
}
