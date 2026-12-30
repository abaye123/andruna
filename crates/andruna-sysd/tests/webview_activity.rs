//! android.webkit.WebView on WebView2 in a real task window (ADR 0116),
//! through the production path: sysd's supervisor starts the app in its
//! AppContainer, the activity creates a WebView, the framework's
//! WebViewFactory loads Andruna's provider (andruna-webkit.jar), whose
//! host (andruna-webview in andruna-app) creates a WebView2 view in a
//! window that the compositor adopts into the task window.
//!
//! `tests/webview-activity/webview.apk` (`org.andruna.webview`): a header
//! and a WebView that loads `file:///android_asset/index.html`. The page
//! styles itself from an asset, logs to the console, calls the
//! `Android` interface and shows its answer; the activity then runs
//! evaluateJavascript, lets the page follow a link (offered to
//! shouldOverrideUrlLoading), goes back (reading copyBackForwardList
//! before and after), loads a document with
//! loadDataWithBaseURL and sets and reads a cookie. Before and after it
//! creates the WebView it reads the provider package
//! (`WebView.getCurrentWebViewPackage`, `PackageManager.getPackageInfo`) and
//! makes a hybrid framework's minimum version check, and it looks up the
//! provider's androidx.webkit factory as androidx does and sets algorithmic
//! darkening through it. The app reports every
//! callback at warning level ("webview: ..."), which sysd logs; the test
//! checks the reports and a screenshot of the task window (the header's
//! color above, the page's below). Then, without the foreground, keys
//! given by the background driver (ADR 0164) reach the page's field
//! through the focused WebView (Android's input path), committed Hebrew
//! text (the WebView's InputConnection) follows with right-to-left
//! layout, the back key goes back in the WebView's
//! history, and a features page checks a file input (onShowFileChooser),
//! a download (DownloadListener), a popup (onCreateWindow, onCloseWindow),
//! a location request the app allows (onGeolocationPermissionsShowPrompt)
//! answered with the location chosen for the app, and a denied camera
//! request; a dialog over the WebView is
//! drawn above the page (the occluder cut). The app's WebViewClient
//! overrides shouldInterceptRequest and onLoadResource: every request is
//! offered to it off the UI thread; its local server serves
//! `https://localhost/` and `https://appassets.androidplatform.net/` from
//! assets and generated responses (headers, a 404, a POST, 3 MB), the
//! origin keeps cookies and storage and registers a service worker whose
//! request reaches the ServiceWorkerClient; a page with 50 subresources
//! measures the cost, and a page the app does not serve loads from the
//! network. Last, the window grows and the page follows.
//!
//! Needs what tests/window_activity.rs needs, plus `andruna-webkit.jar`
//! in the ART root's framework directory (`python java/webkit/build.py
//! --stage out/guest/x64/art-root`), framework.jar with
//! `patches/frameworks/base/0008` and `libandruna_webview.so` with the
//! guest GLES libraries.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::win;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;
use common::printer::{H, TestPrinter, W};

const PACKAGE: &str = "org.andruna.webview";
/// MainActivity.HEADER.
const HEADER: (u8, u8, u8) = (0x00, 0x89, 0x7B);
/// style.css's body background.
const PAGE: (u8, u8, u8) = (0xFF, 0x88, 0x00);

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn rgb(img: &Image, x: u32, y: u32) -> (u8, u8, u8) {
    let i = ((y * img.width + x) * 4) as usize;
    (img.bgra[i + 2], img.bgra[i + 1], img.bgra[i])
}

fn near(a: (u8, u8, u8), b: (u8, u8, u8), tol: u8) -> bool {
    a.0.abs_diff(b.0) <= tol && a.1.abs_diff(b.1) <= tol && a.2.abs_diff(b.2) <= tol
}

fn write_png(path: &Path, img: &Image) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), img.width, img.height);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().unwrap();
    let rgb: Vec<u8> = img
        .bgra
        .chunks_exact(4)
        .flat_map(|p| [p[2], p[1], p[0]])
        .collect();
    w.write_image_data(&rgb).unwrap();
}

/// The app's reports ("webview: ...") from sysd's log.
struct Reports {
    log: PathBuf,
    seen: usize,
    /// The log's lines of earlier tests of this process (see [`SYSD_LOG`]).
    base: usize,
    /// The app's package.
    package: &'static str,
}

impl Reports {
    fn all(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let package = format!("package={} ", self.package);
        text.lines()
            .skip(self.base)
            .filter(|l| l.contains("event=app_output") && l.contains(&package))
            .filter_map(|l| {
                let i = l.find("): webview: ")? + "): webview: ".len();
                let v = &l[i..];
                // sysd's log quotes the line: \" stands for \".
                Some(v.strip_suffix('"').unwrap_or(v).replace("\\\"", "\""))
            })
            .collect()
    }

    /// Waits for the next report that starts with `prefix`; the reports up
    /// to it are taken. Returns the rest of the line.
    fn wait(&mut self, prefix: &str, timeout: Duration) -> String {
        let end = Instant::now() + timeout;
        loop {
            let all = self.all();
            for (i, l) in all.iter().enumerate().skip(self.seen) {
                if let Some(rest) = l.strip_prefix(prefix) {
                    self.seen = i + 1;
                    return rest.trim().to_string();
                }
            }
            assert!(
                Instant::now() < end,
                "no report \"{prefix}\" within {timeout:?}; reports: {:?}",
                &all[self.seen.min(all.len())..]
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The rest of a report that starts with `prefix`, in any order (for
    /// reports of independent page events), waiting up to `timeout`.
    fn wait_any(&self, prefix: &str, timeout: Duration) -> String {
        let end = Instant::now() + timeout;
        loop {
            if let Some(l) = self
                .all()
                .iter()
                .find_map(|l| l.strip_prefix(prefix).map(str::to_string))
            {
                return l.trim().to_string();
            }
            assert!(
                Instant::now() < end,
                "no report \"{prefix}\" within {timeout:?}; reports: {:?}",
                self.all()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether any report so far starts with `prefix`.
    fn any(&self, prefix: &str) -> bool {
        self.all().iter().any(|l| l.starts_with(prefix))
    }
}

/// The value of a top-level field of a flat JSON object (strings without
/// their quotes and escapes); empty when it is missing.
fn json_field(json: &str, key: &str) -> String {
    let Some(i) = json.find(&format!("\"{key}\":")) else {
        return String::new();
    };
    let rest = &json[i + key.len() + 3..];
    match rest.strip_prefix('"') {
        Some(q) => q[..q.find('"').unwrap_or(q.len())].to_string(),
        None => rest[..rest.find([',', '}']).unwrap_or(rest.len())].to_string(),
    }
}

/// sysd's supervisor with the framework, in a data root of its own.
struct Setup {
    root: PathBuf,
    log: PathBuf,
    /// The log's lines before this test's (see [`SYSD_LOG`]).
    base: usize,
    store: Arc<andruna_pkg::store::Store>,
    supervisor: Arc<Supervisor>,
    _inputd: Option<Arc<InputServices>>,
    _sm: KillOnDrop,
    _binder: Binder,
}

/// A test that fails does not leave its apps running for the next test
/// of the binary (shutting down twice is harmless).
impl Drop for Setup {
    fn drop(&mut self) {
        self.supervisor.shutdown();
    }
}

/// sysd's log of this process: sysd's log is set up once per process, in
/// the data root of the first test that starts sysd, and the later tests
/// of the binary write to it too.
static SYSD_LOG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Held by the long tests of `org.andruna.webview` for their whole run:
/// two sysd instances that run the package at once share its container;
/// with both running, the first test's page location request was refused
/// (CI run 49051746118), most likely answered by the other instance,
/// which grants the package no location.
static LONG_RUN: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Starts what the WebView tests need; `None` (reported) when a part is
/// not built or staged.
fn setup(name: &str) -> Option<Setup> {
    setup_with(name, None)
}

/// As [`setup`], with `window_owner` (ADR 0172) written to the window
/// settings file when given.
fn setup_with(name: &str, window_owner: Option<&str>) -> Option<Setup> {
    let (art, _) = common::guest()?;
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return None;
    }
    if !art.join(r"framework\andruna-webkit.jar").is_file() {
        framework_missing("andruna-webkit.jar is not staged (java/webkit/build.py --stage)");
        return None;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return None;
    };
    let sm_cfg = ServiceManagerConfig::in_system_root(
        std::env::var_os("ANDRUNA_ELF")
            .map(PathBuf::from)
            .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
        &system,
    );
    let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return None;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    if let Some(owner) = window_owner {
        std::fs::create_dir_all(root.join("system")).unwrap();
        std::fs::write(
            root.join("system").join("window-settings.txt"),
            format!("window_owner={owner}\n"),
        )
        .unwrap();
    }
    // Set up and noted in one step: another test may do the same now.
    let log = SYSD_LOG
        .get_or_init(|| {
            let _ = andruna_sysd::log::init(&root, "sysd");
            root.join("sysd.log")
        })
        .clone();
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let mut config = common::host_config(&root, &art, true)?;
    common::stage_graphics(&system, &config.exe);
    if !config
        .exe
        .with_file_name("gles")
        .join("libandruna_webview.so")
        .is_file()
    {
        framework_missing(
            "libandruna_webview.so is not built (crates/andruna-gles/tools/build_guest.py)",
        );
        return None;
    }
    if let Ok(d) = std::env::var("ANDRUNA_GLES_DEVICE") {
        config.environment.push(format!("ANDRUNA_GLES_DEVICE={d}"));
    }
    if name == "webview-messages" {
        // Fake devices of the browser: no camera or microphone is opened.
        config.environment.push(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--use-fake-device-for-media-stream".into(),
        );
    }
    win::init_thread();

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.{name}.{}",
        std::process::id()
    ))
    .unwrap();
    let _sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
        Arc::new(
            InputServices::start(
                &binder,
                &cfg,
                &root.join("inputd-root"),
                &InputSetup::current(),
            )
            .expect("andruna_inputd starts"),
        )
    });
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let supervisor = Arc::new(
        Supervisor::with(
            config,
            layout.clone(),
            Box::new(DatabaseStore::new(
                store.clone(),
                RecordStore::new(layout.clone()),
            )),
            Arc::new(Activity::new(Duration::from_secs(3600))),
        )
        .unwrap(),
    );
    supervisor.windows().set_input_services(inputd.clone());
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        std::iter::once("servicemanager.ready=true".to_string())
            .chain(
                std::env::var("ANDRUNA_TEST_LOG_TAG")
                    .ok()
                    .map(|t| format!("log.tag={t}")),
            )
            .collect(),
    ));
    let base = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .count();
    Some(Setup {
        root,
        log,
        base,
        store,
        supervisor,
        _inputd: inputd,
        _sm,
        _binder: binder,
    })
}

#[test]
fn a_webview_shows_an_asset_page_with_script_callbacks_and_an_interface() {
    let _run = LONG_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(env) = setup("webview") else {
        return;
    };
    let (root, log, store, supervisor) = (
        env.root.clone(),
        env.log.clone(),
        env.store.clone(),
        env.supervisor.clone(),
    );
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    // The features page's location: the app holds the permission and a
    // location is chosen for it (CI runners have no position of their own).
    supervisor
        .set_permission(PACKAGE, "android.permission-group.LOCATION", true)
        .expect("location allowed");
    supervisor
        .location()
        .set_manual(
            PACKAGE,
            Some(
                andruna_ipc::ManualLocation::from_degrees(
                    32.0853,
                    34.7818,
                    500,
                    "Tel Aviv-Yafo, Israel",
                )
                .unwrap(),
            ),
        )
        .unwrap();

    let start = Instant::now();
    supervisor.start(PACKAGE).expect("start");
    let window = supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window");
    supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    supervisor
        .windows()
        .first_frame(window, Duration::from_secs(60))
        .expect("the first frame");
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    write_png(&root.join("0-first-frame.png"), &img);
    let mut r = Reports {
        log,
        seen: 0,
        base: env.base,
        package: PACKAGE,
    };
    let t = Duration::from_secs(60);

    // The provider's user agent: Android WebView's, with WebView2's version.
    let ua = r.wait("user-agent ", t);
    assert!(ua.contains("; wv) ") && ua.contains(" Chrome/"), "{ua}");
    let chrome = ua
        .split(" Chrome/")
        .nth(1)
        .and_then(|v| v.split(' ').next())
        .unwrap_or_default()
        .to_string();
    // androidx.webkit finds the provider's factory and only the features
    // the provider implements; algorithmic darkening is kept per WebView
    // through it and through the framework's WebSettings alike (the app's
    // theme is light: its pages stay light, ADR 0227).
    assert_eq!(
        r.wait("androidx ", t),
        "features=ALGORITHMIC_DARKENING,FORCE_DARK,FORCE_DARK_BEHAVIOR darkening=false,true,true"
    );

    // The provider package (ADR 0144): before and after the WebView loads,
    // WebView.getCurrentWebViewPackage names it with WebView2's version,
    // the user agent's; the package manager knows it as an installed,
    // enabled system package; a hybrid framework's minimum version check
    // passes.
    let before = r.wait_any("package-before ", t);
    let loaded = r.wait_any("package ", t);
    assert_eq!(
        before, loaded,
        "the update service and the loaded package agree"
    );
    let fields: Vec<&str> = loaded.split(' ').collect();
    assert_eq!(fields.len(), 3, "{loaded}");
    assert_eq!(fields[0], "org.andruna.webkit", "{loaded}");
    assert_eq!(fields[1], chrome, "versionName is the user agent's version");
    let parts: Vec<u64> = chrome.split('.').map(|p| p.parse().unwrap()).collect();
    assert_eq!(parts.len(), 4, "{chrome}");
    assert_eq!(
        fields[2].parse::<u64>().unwrap(),
        parts[2] * 100_000 + parts[3].min(999) * 100,
        "the version code follows Chromium's scheme"
    );
    assert_eq!(
        r.wait_any("pm-package ", t),
        format!("org.andruna.webkit {chrome} system=true installed=true enabled=true")
    );
    assert_eq!(
        r.wait_any("minimum-webview ", t),
        format!("ok major={}", parts[0])
    );

    // The asset page: started, styled from an asset, its script's console
    // message and interface call (on the JavaBridge thread), its title.
    assert_eq!(r.wait("started ", t), "file:///android_asset/index.html");
    // The call is on a thread of its own: it can be reported before the
    // page's start is, and the page is loaded again later.
    assert_eq!(
        r.wait_any("js-call greet ", t),
        "WebView 2 on JavaBridge",
        "the interface method runs on the JavaBridge thread"
    );
    let finished = r.wait("finished ", t);
    let load_ms = start.elapsed().as_millis();
    assert_eq!(
        finished,
        "file:///android_asset/index.html title=Andruna WebView"
    );
    assert!(r.any("console LOG page ready 2 @"), "{:?}", r.all());
    assert!(r.any("title Andruna WebView"), "{:?}", r.all());
    assert!(r.any("js-done script"), "{:?}", r.all());
    // evaluateJavascript: the interface's answer is on the page, the
    // asset's style applied, the unannotated method is not exposed.
    assert_eq!(
        r.wait("eval ", t),
        "\"Hello WebView x2|rgb(255, 136, 0)|undefined\""
    );

    // The task window shows the header and, below it, the page. The app
    // goes on to other pages by itself, so this looks until it shows.
    let end = Instant::now() + Duration::from_secs(15);
    let (w, h) = loop {
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let (w, h) = (img.width, img.height);
        let page_px = rgb(&img, w / 2, h * 3 / 4);
        let header_found = (0..h / 2).any(|y| near(rgb(&img, 8, y), HEADER, 12));
        let shown = near(page_px, PAGE, 12) && header_found;
        if shown || Instant::now() > end {
            write_png(&root.join("1-page.png"), &img);
            eprintln!("screenshot: {}", root.join("1-page.png").display());
            assert!(
                shown,
                "the page's color below the header: {page_px:?}, the header found: {header_found}"
            );
            break (w, h);
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // A link the page follows is offered to shouldOverrideUrlLoading.
    assert_eq!(r.wait("override ", t), "file:///android_asset/second.html");
    assert_eq!(
        r.wait("finished ", t),
        "file:///android_asset/second.html title=Second"
    );
    assert_eq!(r.wait("can-go-back ", t), "true");
    // copyBackForwardList: both pages, the second shown.
    assert_eq!(
        r.wait("history ", t),
        "2 1 file:///android_asset/second.html"
    );
    // Back.
    assert_eq!(
        r.wait("finished ", t),
        "file:///android_asset/index.html title=Andruna WebView"
    );
    r.wait("back-done", t);
    assert_eq!(
        r.wait("history ", t),
        "2 0 file:///android_asset/index.html"
    );
    // loadDataWithBaseURL: relative URLs resolve against the asset base.
    assert_eq!(
        r.wait("finished ", t),
        "file:///android_asset/ title=Data page"
    );
    // Cookies.
    assert_eq!(r.wait("cookie-set ", t), "true");
    assert_eq!(r.wait("cookie ", t), "flavor=mint");
    r.wait("all-done", t);

    // Keys through Android's input path, with the background driver (ADR
    // 0164): the task window gets Android's window focus without Windows'
    // foreground or keyboard focus, the WebView has Android's focus, the
    // activity's window delivers the keys to it and the provider passes
    // them to the page.
    let focused = r.wait("focused ", t);
    assert!(focused.starts_with("\"field "), "{focused}");
    assert_eq!(r.wait("android-focus ", t), "true");
    use andruna_compositor::android::keycode;
    use andruna_compositor::drive::Gesture;
    let wm = supervisor.windows();
    let key = |code: i32, modifiers: Vec<i32>| {
        wm.drive(window, &Gesture::Key { code, modifiers }).unwrap();
    };
    wm.drive(window, &Gesture::Focus(true)).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while !r.any("window-focus 1") {
        std::thread::sleep(Duration::from_millis(100));
        assert!(Instant::now() < end, "the activity's window gets the focus");
    }
    // Keys type the characters of the active Windows layout, as a
    // keyboard does: the US layout for this process (the compositor's
    // thread), so H and I type Latin letters. With `window_owner = "app"`
    // the compositor's thread is the app's, in another process, which
    // keeps the user's layout; there the test gives the input services
    // the layout's key character map itself, as sysd does when the
    // focused app reports a layout from Windows' list (ADR 0172).
    use andruna_compositor::sys::{ime, inject};
    let hwnd = win::Hwnd(wm.native_window(window).expect("hwnd"));
    const WM_INPUTLANGCHANGE: u32 = 0x51;
    let app_owned = wm.window_owner() == andruna_sysd::wm::WindowOwner::App;
    let switch_layout = |hkl: isize| {
        if app_owned {
            use andruna_compositor::input::kcm::{self, Mods};
            let kcm = kcm::generate(|scan, mods: Mods| ime::key_output(hkl, scan, mods));
            env._inputd
                .as_ref()
                .expect("andruna_inputd")
                .set_layout(&kcm);
        } else {
            inject::post(hwnd, WM_INPUTLANGCHANGE, 0, hkl).unwrap();
        }
    };
    let us = ime::load_layout("00000409").expect("the US layout");
    let users = ime::current_layout();
    assert!(ime::activate_for_process(us));
    switch_layout(us);
    std::thread::sleep(Duration::from_millis(500));
    key(keycode::H, vec![]);
    key(keycode::I, vec![]);
    assert_eq!(r.wait_any("js-done typed hi", t), "");
    ime::activate_for_process(users);
    switch_layout(users);
    eprintln!("input: two keys reached the page through the activity's window");
    // Hebrew text committed as an IME commits it: the WebView's
    // InputConnection gives it to the page; it lays out right to left.
    // With `window_owner = "app"` the commit comes back from the app's
    // window, and sysd forwards IME text only while that window has the
    // foreground (ADR 0172): there the window takes it, as a user's click
    // gives it, and the step is skipped where it cannot (a shared desktop).
    let commit = !app_owned || {
        wm.focus_package(PACKAGE);
        // Windows may refuse the foreground (the user works in another
        // window): only the window's real foreground counts.
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            // SAFETY: no arguments; returns a window handle or null.
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            if fg.0 as isize == hwnd.0 {
                break true;
            }
            if Instant::now() > end {
                break false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    if commit {
        wm.drive(
            window,
            &Gesture::Text("\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into()),
        )
        .unwrap();
        let end = Instant::now() + t;
        let mut typed = String::new();
        while typed != "hi\u{5e9}\u{5dc}\u{5d5}\u{5dd}" {
            assert!(Instant::now() < end, "committed text in the field: {typed}");
            std::thread::sleep(Duration::from_millis(100));
            typed = r
                .all()
                .iter()
                .rev()
                .find_map(|l| l.strip_prefix("js-done typed ").map(str::to_string))
                .unwrap_or_default();
        }
        eprintln!("input: committed Hebrew text reached the page: {typed}");
        // Right to left: the Hebrew part of the text lays out as RTL.
        assert_eq!(r.wait_any("js-done rtl ", t), "true rtl");
    } else {
        eprintln!("input: committed text skipped: the app's window cannot take the foreground");
    }

    // The back key (Alt+Left, Android's back in a task window): the app
    // goes back in the WebView's history.
    key(keycode::BACK, vec![]);
    assert_eq!(r.wait_any("back-key ", t), "true");
    r.wait_any("back-key-done", t);

    // The features page: a file input answered by onShowFileChooser, a
    // download given to the DownloadListener, a popup in a WebView of
    // onCreateWindow that the page closes, a location request the app
    // allows, answered by its own LocationManager (the location chosen for
    // it, never Windows' through WebView2), and a camera request denied.
    assert_eq!(r.wait_any("chooser ", t), "text/plain mode 0");
    assert_eq!(r.wait_any("js-done file ", t), "pick.txt 11 picked text");
    assert_eq!(
        r.wait_any("download ", t),
        "file:///android_asset/note.txt text/plain"
    );
    // A script the app runs counts as a user gesture in WebView2.
    r.wait_any("create-window gesture=", t);
    assert_eq!(
        r.wait_any("child finished ", t),
        "file:///android_asset/popup.html title=Popup"
    );
    assert_eq!(r.wait_any("close-window ", t), "true");
    assert_eq!(r.wait_any("geo-prompt ", t), "file:///");
    assert_eq!(r.wait_any("js-done geo ", t), "32.09 34.78");
    // Denied, or no camera at all (CI runners): WebView2 reports a missing
    // device before it asks for permission. Both are honest answers.
    let camera = r.wait_any("js-done camera error ", t);
    assert!(
        camera == "NotAllowedError" || camera == "NotFoundError",
        "camera error {camera}"
    );

    // A dialog over the WebView: the WebView's window is cut where the
    // dialog's surface is, so the dialog shows above the page.
    r.wait_any("dialog shown", t);
    std::thread::sleep(Duration::from_millis(800));
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    write_png(&root.join("3-dialog.png"), &img);
    let mid = rgb(&img, img.width / 2, img.height / 2);
    assert!(
        !near(mid, PAGE, 12),
        "the dialog, not the page, in the middle of the window: {mid:?}"
    );
    // Back dismisses the dialog; the page shows there again.
    key(keycode::BACK, vec![]);
    r.wait_any("dialog dismissed", t);
    let end = Instant::now() + Duration::from_secs(10);
    let mid = loop {
        std::thread::sleep(Duration::from_millis(250));
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let mid = rgb(&img, img.width / 2, img.height / 2);
        if near(mid, PAGE, 12) || Instant::now() > end {
            write_png(&root.join("4-dialog-gone.png"), &img);
            break mid;
        }
    };
    assert!(
        near(mid, PAGE, 12),
        "the page again after the dialog: {mid:?}"
    );

    // shouldInterceptRequest: the app's client set before the first load
    // was offered every request, file:// ones through the deprecated
    // String overload (WebViewClient's default), off the UI thread.
    assert_eq!(
        r.wait_any("intercept-string ", t),
        "file:///android_asset/index.html ui=false"
    );
    // The app's local server at https://localhost/: the document (the main
    // frame), its stylesheet and script, fetches and an XHR it answers
    // (custom headers, a reason phrase, a 404, a POST with a request
    // header, a 3 MB body), the origin's cookies, storage and a service
    // worker whose own request goes to the ServiceWorkerClient.
    assert_eq!(
        r.wait_any("intercept GET https://localhost/ ", t),
        "main-frame=true ui=false"
    );
    assert_eq!(
        r.wait_any("intercept GET https://localhost/style.css ", t),
        "main-frame=false ui=false"
    );
    assert_eq!(
        r.wait_any("load-resource https://localhost/style.css ", t),
        "ui=true"
    );
    let local = r.wait_any("js-done local ", t);
    let v = |k: &str| json_field(&local, k);
    assert_eq!(v("error"), "", "{local}");
    assert_eq!(v("h"), "served", "{local}");
    assert_eq!(v("bg"), "rgb(255, 136, 0)", "{local}");
    assert_eq!(v("secure"), "true", "https://localhost is a secure origin");
    assert_eq!(v("origin"), "https://localhost");
    assert_eq!(
        v("fetch"),
        "200 Fine generated application/json; charset=utf-8 42"
    );
    assert_eq!(v("xhr"), "404 nothing here");
    assert_eq!(v("post"), "201 created");
    assert_eq!(r.wait_any("echo ", t), "POST x-req=r1");
    assert_eq!(v("big"), format!("{} 1 9", 3 << 20));
    assert_eq!(v("cookie"), "k=v1");
    assert_eq!(v("storage"), "v2");
    assert_eq!(v("sw"), "https://localhost/");
    assert_eq!(
        r.wait_any("sw-intercept https://localhost/sw-probe ", t),
        "ui=false"
    );
    // androidx's asset loader host.
    assert_eq!(
        r.wait_any("js-done appassets ", t),
        "a note https://appassets.androidplatform.net"
    );
    // The cost: a page with 50 subresources from the assets, with every
    // request offered to the app (which passes them) and without, and from
    // the app's local server (load event time, as the page measures it).
    let mut runs: std::collections::BTreeMap<String, Vec<u64>> = Default::default();
    for _ in 0..9 {
        let b = r.wait("js-done bench ", t);
        let f: Vec<&str> = b.split(' ').collect();
        assert_eq!(f.get(2), Some(&"25"), "the bench page's scripts ran: {b}");
        runs.entry(f[0].to_string())
            .or_default()
            .push(f[1].parse().unwrap());
    }
    for (mode, ms) in &mut runs {
        ms.sort();
        eprintln!(
            "bench {mode}: median {} ms of {ms:?} (50 subresources)",
            ms[ms.len() / 2]
        );
    }
    // A page the app does not serve loads from the network (or fails
    // offline, also when the app passes it).
    let external = r.wait_any("finished https://example.com/ ", t);
    if r.any("error ") && r.all().iter().any(|l| l.ends_with(" https://example.com/")) {
        eprintln!("https://example.com/ not reached (offline?)");
    } else {
        assert_eq!(external, "title=Example Domain");
    }
    r.wait_any("intercept-done", t);
    std::thread::sleep(Duration::from_millis(500));
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    write_png(&root.join("5-localhost.png"), &img);
    let mid = rgb(&img, img.width / 2, img.height * 3 / 4);
    assert!(near(mid, PAGE, 12), "the local page's color: {mid:?}");

    // A larger window: the WebView follows its new frame.
    let hwnd = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    let before = win::window_rect(hwnd);
    win::set_window_rect(
        hwnd,
        andruna_compositor::geom::Rect {
            left: before.left,
            top: before.top,
            right: before.right + 200,
            bottom: before.bottom + 150,
        },
    );
    // The activity lays out at the new size, the WebView's frame follows.
    let end = Instant::now() + Duration::from_secs(15);
    let (img, px) = loop {
        std::thread::sleep(Duration::from_millis(250));
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        // Above the task window's bottom bar (48 px).
        let px = rgb(&img, img.width - 40, img.height - 100);
        if near(px, PAGE, 12) || Instant::now() > end {
            break (img, px);
        }
    };
    write_png(&root.join("2-resized.png"), &img);
    assert!(img.width > w && img.height > h, "the window grew");
    assert!(
        near(px, PAGE, 12),
        "the page fills the larger window: {px:?} at the bottom right"
    );

    eprintln!("webview activity: start to the first page finished {load_ms} ms");
    supervisor.shutdown();
}

const HTCAPTION: isize = 2;
const HTMINBUTTON: isize = 8;
const HTMAXBUTTON: isize = 9;
const HTCLOSE: isize = 20;

/// A WebView from the very top of a full-screen, immersive activity
/// (`TopActivity`: edge to edge, system bars hidden, a status bar color
/// the title bar takes, ADR 0166) leaves the task window's title bar
/// whole (ADR 0163): no child window covers the caption, the caption
/// moves the window and Windows' minimize, maximize and close buttons
/// answer the hit test. Before the fix the WebView's window was placed at
/// the app window's coordinates as if they were the task window's, over
/// the whole title bar.
#[test]
fn a_webview_at_the_top_of_an_immersive_activity_leaves_the_title_bar() {
    let Some(env) = setup("webview-top") else {
        return;
    };
    let (root, log, store, supervisor) = (
        env.root.clone(),
        env.log.clone(),
        env.store.clone(),
        env.supervisor.clone(),
    );
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    supervisor
        .start_activity(PACKAGE, "org.andruna.webview.TopActivity")
        .expect("start");
    let window = supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window");
    supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    supervisor
        .windows()
        .first_frame(window, Duration::from_secs(60))
        .expect("the first frame");
    let mut r = Reports {
        log,
        seen: 0,
        base: env.base,
        package: PACKAGE,
    };
    r.wait("top-finished ", Duration::from_secs(60));
    let h = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    let dpi = win::dpi(h);
    let caption =
        andruna_compositor::config::dip_to_px(andruna_compositor::config::CAPTION_HEIGHT_DIP, dpi);
    let client = win::client_to_screen(
        h,
        andruna_compositor::geom::Rect::from_size(0, 0, win::client_size(h)),
    );
    let title_bottom = client.top + caption;
    // The WebView's window is shown, entirely below the title bar.
    let end = Instant::now() + Duration::from_secs(15);
    let children = loop {
        let c = win::shown_child_rects(h);
        if !c.is_empty() || Instant::now() > end {
            break c;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    write_png(&root.join("top.png"), &img);
    eprintln!("screenshot: {}", root.join("top.png").display());
    assert!(!children.is_empty(), "the WebView's window is not shown");
    for c in &children {
        assert!(
            c.top >= title_bottom && c.bottom <= client.bottom,
            "a child window {c:?} covers the title bar (client {client:?}, caption {caption} px)"
        );
    }
    // The caption moves the window; the buttons are Windows' own.
    // (On a small screen the buttons reach to the middle of the window.)
    let b = win::client_to_screen(h, win::caption_button_bounds(h).expect("caption buttons"));
    // Between them and the free part is "Report a problem" (ADR 0261).
    let report =
        andruna_compositor::config::dip_to_px(andruna_compositor::chrome::REPORT_WIDTH_DIP, dpi);
    let beside = if win::caption_mirrored(h) {
        b.right + report + 8
    } else {
        b.left - report - 8
    };
    assert_eq!(
        win::nc_hit_test(h, beside, client.top + caption / 2),
        HTCAPTION,
        "caption at {beside}, buttons {b:?}"
    );
    let third = b.width() / 3;
    let mut order = [HTMINBUTTON, HTMAXBUTTON, HTCLOSE];
    if win::caption_mirrored(h) {
        order.reverse();
    }
    for (i, want) in order.into_iter().enumerate() {
        let (x, y) = (
            b.left + third * i as i32 + third / 2,
            b.top + b.height() / 2,
        );
        assert!(y < title_bottom, "button {i} below the title bar");
        assert_eq!(win::nc_hit_test(h, x, y), want, "button {i} at ({x}, {y})");
    }
    supervisor.shutdown();
}

/// What a page's server asks of the browser goes to the app (ADR 0214),
/// against the app's own servers on the loopback (`AuthActivity`,
/// `AuthServers`): a navigation that becomes a download reaches the
/// DownloadListener with its content disposition and no error; HTTP Basic
/// authentication reaches onReceivedHttpAuthRequest (canceled: the
/// server's 401 page; then the credentials the app stored in
/// WebViewDatabase, read back through the WebView, sign in); a certificate
/// WebView2 does not trust reaches onReceivedSslError (canceled: no
/// error; then proceed); a server asking for a client certificate reaches
/// onReceivedClientCertRequest with its certificate authorities, and
/// canceled, the page loads without one. No dialog of WebView2's opens:
/// every step goes on only through the app's answers.
#[test]
fn a_webview_asks_the_app_about_downloads_credentials_and_certificates() {
    let _run = LONG_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(env) = setup("webview-auth") else {
        return;
    };
    let (log, store, supervisor) = (env.log.clone(), env.store.clone(), env.supervisor.clone());
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    supervisor
        .start_activity(PACKAGE, "org.andruna.webview.AuthActivity")
        .expect("start");
    supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    let mut r = Reports {
        log,
        seen: 0,
        base: env.base,
        package: PACKAGE,
    };
    let t = Duration::from_secs(60);
    let servers = r.wait("auth-servers ", t);
    let ports: Vec<&str> = servers.split(' ').collect();
    assert_eq!(ports.len(), 2, "the app's servers: {servers}");
    let http = format!("http://127.0.0.1:{}", ports[0]);
    let tls = format!("https://127.0.0.1:{}", ports[1]);

    // The download: the listener, no error, the page it was on stays.
    assert_eq!(r.wait("auth-finished ", t), format!("{http}/start"));
    assert_eq!(
        r.wait("auth-download ", t),
        format!(
            "{http}/report.bin application/octet-stream 4096 attachment; filename=\"report.bin\""
        )
    );

    // HTTP Basic: asked; canceled, the 401 page loads as an HTTP error.
    assert_eq!(
        r.wait("auth-request ", t),
        "127.0.0.1 Andruna Basic use-stored=true"
    );
    assert_eq!(r.wait("auth-http-error ", t), format!("401 {http}/basic"));
    assert_eq!(r.wait("auth-finished ", t), format!("{http}/basic"));
    assert_eq!(r.wait("auth-page ", t), "\"Refused\"");
    assert_eq!(r.wait("auth-stored ", t), "true");
    // Asked again; the stored credentials sign in.
    assert_eq!(
        r.wait("auth-request ", t),
        "127.0.0.1 Andruna Basic use-stored=true"
    );
    assert_eq!(r.wait("auth-proceed ", t), "andruna");
    assert_eq!(r.wait("auth-finished ", t), format!("{http}/basic?again=1"));
    assert_eq!(r.wait("auth-page ", t), "\"Signed in\"");

    // The untrusted certificate: canceled (no error), then let through;
    // the client certificate request names the test root and is canceled.
    assert_eq!(
        r.wait("ssl-error ", t),
        format!("3 {tls}/tls issued-to=localhost")
    );
    assert_eq!(
        r.wait("ssl-error ", t),
        format!("3 {tls}/tls?again=1 issued-to=localhost")
    );
    assert_eq!(
        r.wait("client-cert ", t),
        format!(
            "127.0.0.1 {} CN=Andruna Test Root CA,O=Andruna Tests",
            ports[1]
        )
    );
    assert_eq!(r.wait("auth-finished ", t), format!("{tls}/tls?again=1"));
    assert_eq!(r.wait("auth-page ", t), "\"TLS client=none\"");
    r.wait("auth-done", t);

    // No error was reported for the download or the canceled certificate.
    let errors: Vec<String> = r
        .all()
        .into_iter()
        .filter(|l| l.starts_with("auth-error "))
        .collect();
    assert!(errors.is_empty(), "errors reported: {errors:?}");
    supervisor.shutdown();
}

/// postUrl, web message ports and a page's camera and microphone requests
/// (`MessageActivity`, ADR 0117): the server gets the POST body; a message
/// for another origin does not reach the page; ports work both ways, also
/// one the page sent, with Android's refusals; a page captures only when
/// the app grants everything it asked for and holds `CAMERA` and
/// `RECORD_AUDIO` itself, and never without `onPermissionRequest`. What it
/// captures ends when the app is left.
#[test]
fn a_webview_posts_exchanges_messages_and_captures_with_the_apps_consent() {
    let _run = LONG_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(env) = setup("webview-messages") else {
        return;
    };
    let (log, store, supervisor) = (env.log.clone(), env.store.clone(), env.supervisor.clone());
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    store.install(&[apk]).expect("install");
    supervisor
        .start_activity(PACKAGE, "org.andruna.webview.MessageActivity")
        .expect("start");
    supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    let mut r = Reports {
        log,
        seen: 0,
        base: env.base,
        package: PACKAGE,
    };
    let t = Duration::from_secs(60);
    assert_eq!(
        r.wait("msg-post ", t),
        "\"POST application/x-www-form-urlencoded a=1&b=%D7%A9\""
    );
    assert_eq!(
        r.wait_any("msg-own ", t),
        "early on msg-port ports=false",
        "a channel inside the app"
    );
    for (what, message) in [
        ("source", "Source port cannot be transferred"),
        ("started", "Port is already started"),
        ("transferred", "Port is already closed or transferred"),
    ] {
        assert_eq!(r.wait_any(&format!("msg-refused {what}: "), t), message);
    }
    assert_eq!(r.wait("msg-port ", t), "echo before");
    assert_eq!(r.wait("msg-port ", t), "take ports=1");
    assert_eq!(r.wait("msg-sent-port ", t), "heard hello");
    assert_eq!(
        r.wait("msg-refused closed: ", t),
        "Port is already closed or transferred"
    );
    assert_eq!(
        r.wait("msg-got ", t),
        r#"["port","before","channel"]"#,
        "the page got the messages for it, in order, and no other"
    );

    // The app grants, but does not hold the permissions.
    let both = "android.webkit.resource.AUDIO_CAPTURE,android.webkit.resource.VIDEO_CAPTURE";
    let asked = r.wait("msg-permission unheld ", t);
    let (origin, resources) = asked.split_once(' ').expect("origin and resources");
    assert!(
        origin.starts_with("http://127.0.0.1:") && origin.ends_with('/'),
        "{asked}"
    );
    assert_eq!(resources, both);
    assert_eq!(
        r.wait("msg-refused again: ", t),
        "Either grant() or deny() has been already called."
    );
    assert_eq!(r.wait("msg-capture unheld ", t), "NotAllowedError");
    for group in ["CAMERA", "MICROPHONE"] {
        supervisor
            .set_permission(PACKAGE, &format!("android.permission-group.{group}"), true)
            .expect("allowed");
    }
    assert_eq!(r.wait("msg-capture held ", t), "audio,video");
    // One of the two devices granted, a denial, and no handler.
    for what in ["part", "denied", "default"] {
        assert_eq!(
            r.wait(&format!("msg-capture {what} "), t),
            "NotAllowedError",
            "{what}"
        );
    }
    // A capture that goes on ends once the app is left, not before (ADR
    // 0248), and there can be another when it is back.
    assert_eq!(r.wait("msg-capture kept ", t), "audio,video");
    assert_eq!(r.wait("msg-leaves ", t), "true");
    let mut ended = [r.wait("msg-ended ", t), r.wait("msg-ended ", t)];
    ended.sort();
    assert_eq!(ended, ["audio left=true", "video left=true"]);
    assert_eq!(
        supervisor.uses_now(PACKAGE),
        Some(andruna_sysd::apps::in_use::Uses::default())
    );
    supervisor.start(PACKAGE).expect("bring it back");
    assert_eq!(r.wait("msg-capture back ", t), "audio,video");
    r.wait("msg-done", t);
    supervisor.shutdown();
}

#[test]
fn a_page_of_a_webview_is_printed() {
    let _run = LONG_RUN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(env) = setup("webview-print") else {
        return;
    };
    let printer = TestPrinter::default();
    env.supervisor
        .print()
        .set_printer(Box::new(printer.clone()));
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    env.store.install(&[apk]).expect("install");
    env.supervisor
        .start_activity(PACKAGE, "org.andruna.webview.PrintActivity")
        .expect("start");
    let mut r = Reports {
        log: env.log.clone(),
        seen: 0,
        base: env.base,
        package: PACKAGE,
    };
    assert_eq!(
        r.wait("print-done ", Duration::from_secs(120)),
        "completed=true"
    );
    // Sheets 1 and 3 of the page's three were chosen: red and blue, as
    // blue, green and red bytes, within the printer's margins or without.
    let p = printer.0.lock().unwrap();
    assert_eq!(p.asked.len(), 1);
    assert_eq!(p.asked[0].title, "sheets");
    assert_eq!(p.pages.len(), 2);
    let middle = ((H / 2 * W + W / 2) * 4) as usize;
    for (page, color) in p.pages.iter().zip([[0, 0, 255], [255, 0, 0]]) {
        assert_eq!(page[middle..middle + 3], color);
    }
    assert_eq!(p.ended, [true]);
}

/// The first window of class `class` among the descendants of `parent`.
fn find_descendant(parent: win::Hwnd, class: &str) -> Option<win::Hwnd> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW};
    use windows::core::BOOL;
    struct Search {
        class: Vec<u16>,
        found: Option<isize>,
    }
    extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the `Search` passed below, alive for the whole
        // enumeration; the class name buffer has the size passed.
        unsafe {
            let s = &mut *(lp.0 as *mut Search);
            let mut buf = [0u16; 128];
            let n = GetClassNameW(h, &mut buf) as usize;
            if buf[..n] == s.class[..] {
                s.found = Some(h.0 as isize);
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut s = Search {
        class: class.encode_utf16().collect(),
        found: None,
    };
    // SAFETY: the callback only uses `s` during the call.
    unsafe {
        let _ = EnumChildWindows(
            Some(HWND(parent.0 as *mut _)),
            Some(each),
            LPARAM(&mut s as *mut _ as isize),
        );
    }
    s.found.map(win::Hwnd)
}

/// The process of window `h`.
fn pid_of(h: win::Hwnd) -> u32 {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    // SAFETY: a window query with a valid out pointer.
    let _ = unsafe { GetWindowThreadProcessId(HWND(h.0 as *mut _), Some(&mut pid)) };
    pid
}

/// The top-level window that `h` is a child of.
fn root_of(h: win::Hwnd) -> win::Hwnd {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};
    // SAFETY: a window query; no pointers.
    win::Hwnd(unsafe { GetAncestor(HWND(h.0 as *mut _), GA_ROOT) }.0 as isize)
}

/// Whether the point is in the part of window `h` that is shown and takes
/// the mouse (its window region, or all of it without one).
fn in_region(h: win::Hwnd, x: i32, y: i32) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        CreateRectRgn, DeleteObject, GetWindowRgn, PtInRegion, RGN_ERROR,
    };
    // SAFETY: the region is this function's own; the window is only read.
    unsafe {
        let r = CreateRectRgn(0, 0, 0, 0);
        let none = GetWindowRgn(HWND(h.0 as *mut _), r) == RGN_ERROR;
        let inside = none || PtInRegion(r, x, y).as_bool();
        let _ = DeleteObject(r.into());
        inside
    }
}

/// Waits until `ClickActivity`'s page is seen, and checks that the view's
/// window `host` is there for a real press: a posted one reaches a window
/// that is cut away, too. The picture.
fn shows_its_page(
    supervisor: &Supervisor,
    window: andruna_compositor::compositor::WindowId,
    host: win::Hwnd,
) -> Image {
    let end = Instant::now() + Duration::from_secs(10);
    let img = loop {
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let green = img
            .bgra
            .chunks_exact(4)
            .filter(|p| near((p[2], p[1], p[0]), (51, 204, 51), 8))
            .count() as f64
            / (img.width * img.height) as f64;
        if green > 0.7 {
            break img;
        }
        assert!(
            Instant::now() < end,
            "the page is {green:.3} of the picture"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let size = win::client_size(host);
    assert!(
        in_region(host, size.width / 2, size.height / 2),
        "the middle of the view's window is cut away"
    );
    img
}

/// How the press on the page is made.
#[derive(Clone, Copy, PartialEq)]
enum Press {
    /// `WM_LBUTTONDOWN` and `WM_LBUTTONUP` posted to the page's window:
    /// no input on the desktop, runs anywhere.
    Posted,
    /// A real mouse click: `SendInput` with `ANDRUNA_TEST_DESKTOP_INPUT=1`
    /// (moves the pointer), else by the person at the PC.
    Real,
}

/// `ClickActivity` (a page that is one big button) in the task window the
/// app process owns (`window_owner = "app"`, ADR 0172): the WebView's
/// windows belong to the app's own top-level window, never to a window
/// of sysd's process (this test's), and a press on the page reaches it.
/// `first` is the activity to start: that one, or one that opens it.
fn click_in_a_webview_activity(name: &str, first: &str, press: Press) {
    use andruna_sysd::wm::WindowOwner;
    if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
        eprintln!("skipped: ANDRUNA_WINDOW_OWNER chooses sysd's task windows");
        return;
    }
    let Some(env) = setup_with(name, Some("app")) else {
        return;
    };
    let (root, log, store, supervisor) = (
        env.root.clone(),
        env.log.clone(),
        env.store.clone(),
        env.supervisor.clone(),
    );
    assert_eq!(
        supervisor.windows().window_owner(),
        andruna_sysd::wm::WindowOwner::App
    );
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    let (pid, _) = supervisor
        .start_activity(PACKAGE, &format!("org.andruna.webview.{first}"))
        .expect("start");
    let window = supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window");
    supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    supervisor
        .windows()
        .first_frame(window, Duration::from_secs(60))
        .expect("the first frame");
    let mut r = Reports {
        log,
        seen: 0,
        base: env.base,
        package: PACKAGE,
    };
    r.wait("click-finished ", Duration::from_secs(60));
    r.wait_any("click-console press ready", Duration::from_secs(30));
    let h = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    assert!(win::is_window_of(h, pid), "the task window is the app's");

    // The page's own window (in WebView2's browser process), under the
    // view's host window in the app's task window.
    let end = Instant::now() + Duration::from_secs(20);
    let page = loop {
        if let Some(p) = find_descendant(h, "Chrome_RenderWidgetHostHWND") {
            break p;
        }
        assert!(Instant::now() < end, "the page's window did not appear");
        std::thread::sleep(Duration::from_millis(50));
    };
    let host = find_descendant(h, "Andruna.WebView").expect("the view's host window");
    assert_eq!(pid_of(host), pid, "the view's host window is the app's");
    assert_eq!(root_of(page).0, h.0, "the page is in the app's task window");
    assert_ne!(
        pid_of(root_of(page)),
        std::process::id(),
        "the page's top-level window belongs to sysd's process"
    );
    std::thread::sleep(Duration::from_millis(500));
    if first != "ClickActivity" {
        // Its window gets another surface when it comes back.
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, ShowWindowAsync,
        };
        shows_its_page(&supervisor, window, host);
        for show in [SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE] {
            // SAFETY: shows a window by handle; a stale one only fails.
            let _ = unsafe { ShowWindowAsync(HWND(h.0 as *mut _), show) };
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    let img = shows_its_page(&supervisor, window, host);
    write_png(&root.join("click.png"), &img);
    eprintln!("screenshot: {}", root.join("click.png").display());

    let page_size = win::client_size(page);
    let (cx, cy) = (page_size.width / 2, page_size.height / 2);
    match press {
        Press::Posted => {
            use andruna_compositor::sys::inject;
            const WM_LBUTTONDOWN: u32 = 0x0201;
            const WM_LBUTTONUP: u32 = 0x0202;
            let at = ((cy as isize) << 16) | cx as isize;
            // wParam: MK_LBUTTON.
            inject::post(page, WM_LBUTTONDOWN, 1, at).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            inject::post(page, WM_LBUTTONUP, 0, at).unwrap();
        }
        Press::Real => {
            let at = win::client_to_screen(
                page,
                andruna_compositor::geom::Rect::from_size(cx, cy, Default::default()),
            );
            if std::env::var("ANDRUNA_TEST_DESKTOP_INPUT").as_deref() == Ok("1") {
                supervisor.windows().focus_package(PACKAGE);
                std::thread::sleep(Duration::from_millis(300));
                andruna_compositor::sys::inject::mouse_click(at.left, at.top).expect("SendInput");
            } else {
                eprintln!("== Click the green X button in the window 'WebView test'");
                eprintln!("== with the MOUSE (not the touch screen), within 50 s.");
            }
        }
    }
    let wait = if press == Press::Real && std::env::var_os("ANDRUNA_TEST_DESKTOP_INPUT").is_none() {
        Duration::from_secs(50)
    } else {
        Duration::from_secs(20)
    };
    r.wait("click-console press click ", wait);
    let got: Vec<String> = r
        .all()
        .into_iter()
        .filter_map(|l| l.strip_prefix("click-console press ").map(str::to_string))
        .collect();
    for want in ["pointerdown", "mousedown", "click"] {
        assert!(
            got.iter().any(|g| g.starts_with(want)),
            "no {want} reached the page: {got:?}"
        );
    }
    println!(
        "webview click ({}): {got:?}",
        if press == Press::Real {
            "real"
        } else {
            "posted"
        }
    );
    supervisor.shutdown();
}

/// A press on the page of an app's WebView activity reaches the page with
/// the app's own task window (ADR 0172; the reason for the change: a
/// WebView2 host adopted into sysd's task window lost real mouse presses).
/// Posted to the page's window, so it touches nothing on the desktop.
#[test]
fn a_click_reaches_the_page_of_a_webview_activity_in_the_apps_own_window() {
    click_in_a_webview_activity("webview-click", "ClickActivity", Press::Posted);
}

/// The same for a page's screen opened from another one: its window has a
/// surface of its own above the first one's, which does not cut the page.
#[test]
fn a_webview_activity_above_another_one_shows_its_page() {
    click_in_a_webview_activity("webview-above", "OpenerActivity", Press::Posted);
}

/// The same in a task window of sysd's, whose compositor names the surfaces.
#[test]
fn a_webview_activity_above_another_one_shows_its_page_in_sysds_window() {
    let Some(env) = setup_with("webview-above-sysd", Some("sysd")) else {
        return;
    };
    let supervisor = env.supervisor.clone();
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    env.store.install(&[apk]).expect("install");
    supervisor
        .start_activity(PACKAGE, "org.andruna.webview.OpenerActivity")
        .expect("start");
    let window = supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window");
    let mut r = Reports {
        log: env.log.clone(),
        seen: 0,
        base: env.base,
        package: PACKAGE,
    };
    r.wait("click-finished ", Duration::from_secs(180));
    let h = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    let end = Instant::now() + Duration::from_secs(20);
    let host = loop {
        if let Some(w) = find_descendant(h, "Andruna.WebView") {
            break w;
        }
        assert!(Instant::now() < end, "the view's window did not appear");
        std::thread::sleep(Duration::from_millis(50));
    };
    let img = shows_its_page(&supervisor, window, host);
    write_png(&env.root.join("page.png"), &img);
}

/// And after a start screen that is gone.
#[test]
fn a_webview_activity_after_a_start_screen_shows_its_page() {
    click_in_a_webview_activity("webview-start", "StartScreenActivity", Press::Posted);
}

/// The same with a real mouse click, which is what the adopted WebView
/// lost. Needs a desktop: by the person at the PC, or with
/// `ANDRUNA_TEST_DESKTOP_INPUT=1` through `SendInput` (moves the pointer;
/// only on a machine nobody uses, such as a CI runner with a desktop):
/// `cargo test -p andruna-sysd --test webview_activity -- --ignored
/// a_real_mouse_click --nocapture`.
#[test]
#[ignore = "needs real mouse input on a desktop"]
fn a_real_mouse_click_reaches_the_page_of_a_webview_activity_in_the_apps_own_window() {
    click_in_a_webview_activity("webview-real-click", "ClickActivity", Press::Real);
}

/// An app's WebView, for checking an app that is not in the repository:
/// `ANDRUNA_WEBVIEW_APK` names its APK, `ANDRUNA_WEBVIEW_SHOTS` a directory
/// for the screenshots and the log (default: the test's data root). The
/// app is installed and started in a data root of its own; after its first
/// frame, screenshots are taken at 10, 20 and 30 s. Skipped without the
/// variable.
#[test]
fn an_apk_given_in_the_environment_shows_its_window() {
    let Some(apk) = std::env::var_os("ANDRUNA_WEBVIEW_APK").map(PathBuf::from) else {
        eprintln!("skipped: ANDRUNA_WEBVIEW_APK is not set");
        return;
    };
    let Some(env) = setup("webview-apk") else {
        return;
    };
    let shots = std::env::var_os("ANDRUNA_WEBVIEW_SHOTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| env.root.clone());
    std::fs::create_dir_all(&shots).unwrap();
    let report = env.store.install(&[apk]).expect("install");
    let package = report.record.package.clone();
    let supervisor = env.supervisor.clone();
    let start = Instant::now();
    supervisor.start(&package).expect("start");
    let window = supervisor
        .windows()
        .window_of(&package)
        .expect("a task window");
    supervisor
        .wait_resumed(&package, Duration::from_secs(180))
        .expect("the activity resumed");
    supervisor
        .windows()
        .first_frame(window, Duration::from_secs(60))
        .expect("the first frame");
    eprintln!("{package}: first frame {} ms", start.elapsed().as_millis());
    for s in [10u64, 20, 30] {
        let at = start + Duration::from_secs(s);
        if let Some(d) = at.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let path = shots.join(format!("{package}-{s}s.png"));
        write_png(&path, &img);
        eprintln!("screenshot: {}", path.display());
    }
    supervisor.shutdown();
    let _ = std::fs::copy(&env.log, shots.join(format!("{package}-sysd.log")));
}

/// DialogActivity's colors (webview_dialog.apk).
const DIALOG_BACKGROUND: (u8, u8, u8) = (0x00, 0x89, 0x7B);
const DIALOG_CLOSE: (u8, u8, u8) = (0xE5, 0x39, 0x35);
const DIALOG_IMAGE: (u8, u8, u8) = (0x1E, 0x88, 0xE5);
/// The dialog's panel, seen through the page's transparent top strip.
const DIALOG_PANEL: (u8, u8, u8) = (0x8E, 0x24, 0xAA);
/// The dialog window's dimAmount.
const DIALOG_DIM: f32 = 0.6;

/// The bounding box (left, top, right, bottom; exclusive) of the pixels
/// near `color`, if there are at least 100 of them.
fn find_box(img: &Image, color: (u8, u8, u8)) -> Option<(u32, u32, u32, u32)> {
    find_box_near(img, color, 12)
}

fn find_box_near(img: &Image, color: (u8, u8, u8), tol: u8) -> Option<(u32, u32, u32, u32)> {
    let (mut l, mut t, mut r, mut b, mut n) = (u32::MAX, u32::MAX, 0, 0, 0u32);
    for y in 0..img.height {
        for x in 0..img.width {
            if near(rgb(img, x, y), color, tol) {
                l = l.min(x);
                t = t.min(y);
                r = r.max(x + 1);
                b = b.max(y + 1);
                n += 1;
            }
        }
    }
    (n >= 100).then_some((l, t, r, b))
}

/// What the screenshot shows of DialogActivity's banner: the page, the
/// close button over its top right corner, the image below it, and the
/// activity dimmed around it. `Err` says what is wrong.
fn check_banner(img: &Image) -> Result<(u32, u32, u32, u32), String> {
    let page = find_box(img, PAGE).ok_or("no page")?;
    let close = find_box(img, DIALOG_CLOSE).ok_or("no close button over the page")?;
    let image = find_box(img, DIALOG_IMAGE).ok_or("no image")?;
    // The page is where the dialog is: centered horizontally in the app
    // area, not at the task window's corner.
    let cx = (page.0 + page.2) / 2;
    if cx.abs_diff(img.width / 2) > 6 {
        return Err(format!("page {page:?} not centered in {}", img.width));
    }
    // Above the orange block, the page is transparent (the WebView's
    // background color): the dialog's panel shows there, and the close
    // button over the WebView's top right corner (its window is cut
    // there).
    // WebView2 blends what shows through a transparent page a little
    // darker (about 12%), hence the wider tolerance.
    let panel = find_box_near(img, DIALOG_PANEL, 32).ok_or("the page is not transparent")?;
    if panel.0.abs_diff(page.0) > 3 || panel.3.abs_diff(page.1) > 3 {
        return Err(format!("panel {panel:?} not above page {page:?}"));
    }
    if close.2.abs_diff(page.2) > 3 || close.1.abs_diff(panel.1) > 3 {
        return Err(format!(
            "close {close:?} not at the top right of the WebView {panel:?} {page:?}"
        ));
    }
    // The image is right below the page, as wide.
    if image.0.abs_diff(page.0) > 3 || image.2.abs_diff(page.2) > 3 || image.1.abs_diff(page.3) > 3
    {
        return Err(format!("image {image:?} not below page {page:?}"));
    }
    // Around the dialog: the activity, dimmed by the dialog's dimAmount.
    // Above the dialog always; beside it when the window is wider than the
    // dialog (a window narrower than the dialog, such as the phone preset
    // on a 1024x768 display at 96 DPI, has the dialog across its width).
    let dimmed = |c: u8| (c as f32 * (1.0 - DIALOG_DIM)).round() as u8;
    let want = (
        dimmed(DIALOG_BACKGROUND.0),
        dimmed(DIALOG_BACKGROUND.1),
        dimmed(DIALOG_BACKGROUND.2),
    );
    let mut at = vec![(cx, panel.1.saturating_sub(12))];
    if page.0 >= 16 {
        at.push((page.0 / 2, (page.1 + page.3) / 2));
    }
    for at in at {
        let got = rgb(img, at.0, at.1);
        if !near(got, want, 10) {
            return Err(format!(
                "{got:?} at {at:?} around the dialog, not the dimmed activity {want:?}"
            ));
        }
    }
    Ok(page)
}

/// A dialog that dims the activity below it and holds a WebView with a
/// close button drawn over it, a transparent layer over all of it, and an
/// image below it (an app's promotional banner): the dim layer shows
/// (FLAG_DIM_BEHIND), the WebView's window sits where the WebView is in
/// the dialog (not at the task window's corner), is cut where the close
/// button is but not where the transparent layer is (the page shows
/// through it), and follows
/// the dialog when the task window grows, when it is maximized and when
/// it is narrower than the dialog (the window manager lays the dialog out
/// again).
#[test]
fn a_webview_in_a_dimming_dialog_follows_the_dialog() {
    let Some(env) = setup("webview-dialog") else {
        return;
    };
    let (root, log, supervisor) = (env.root.clone(), env.log.clone(), env.supervisor.clone());
    let apk = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(r"..\..\tests\webview-activity\webview_dialog.apk");
    let report = env.store.install(&[apk]).expect("install");
    let package = report.record.package.clone();
    assert_eq!(package, "org.andruna.webview.dialog");
    let mut r = Reports {
        log,
        seen: 0,
        base: env.base,
        package: "org.andruna.webview.dialog",
    };
    supervisor.start(&package).expect("start");
    let window = supervisor
        .windows()
        .window_of(&package)
        .expect("a task window");
    let t = Duration::from_secs(120);
    supervisor.wait_resumed(&package, t).expect("resumed");
    r.wait("dialog-web shown", t);
    r.wait("dialog-web finished", t);
    eprintln!("placed: {}", r.wait_any("dialog-web at ", t));

    let settle = |name: &str| -> Image {
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let img = supervisor.windows().screenshot(window).expect("screenshot");
            let ok = check_banner(&img);
            if ok.is_ok() || Instant::now() > end {
                let path = root.join(format!("{name}.png"));
                write_png(&path, &img);
                if let Err(e) = ok {
                    panic!("{name}: {e} ({})", path.display());
                }
                return img;
            }
        }
    };
    let first = settle("1-banner");

    // A larger window: the dialog is laid out again in the middle of the
    // new size; the WebView's window follows it.
    let hwnd = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    let before = win::window_rect(hwnd);
    win::set_window_rect(
        hwnd,
        andruna_compositor::geom::Rect {
            left: before.left,
            top: before.top,
            right: before.right + 240,
            bottom: before.bottom + 160,
        },
    );
    let grown = settle("2-grown");
    assert!(grown.width > first.width, "the window grew");

    // Maximized: the same again.
    win::maximize(hwnd);
    let max = settle("3-maximized");
    assert!(max.width >= grown.width, "the window is maximized");

    // Narrower than the dialog (as the phone preset is on a small display
    // at 96 DPI): the dialog spans the window, cut at its right edge, and
    // the WebView's window still follows it. The window keeps a part of
    // the close button.
    let page = check_banner(&max).expect("banner");
    let dialog = (page.2 - page.0) as i32;
    win::restore(hwnd);
    std::thread::sleep(Duration::from_millis(500));
    let restored = win::window_rect(hwnd);
    let shot = supervisor.windows().screenshot(window).expect("screenshot");
    let frame = restored.width() - shot.width as i32;
    win::set_window_rect(
        hwnd,
        andruna_compositor::geom::Rect {
            left: restored.left,
            top: restored.top,
            right: restored.left + frame + dialog - dialog / 20,
            bottom: restored.bottom,
        },
    );
    let narrow = settle("4-narrow");
    assert!(
        (narrow.width as i32) < dialog,
        "the window is narrower than the dialog"
    );
    supervisor.shutdown();
}
