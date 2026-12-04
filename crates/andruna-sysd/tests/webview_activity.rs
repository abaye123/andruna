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
//! shouldOverrideUrlLoading), goes back, loads a document with
//! loadDataWithBaseURL and sets and reads a cookie. Before and after it
//! creates the WebView it reads the provider package
//! (`WebView.getCurrentWebViewPackage`, `PackageManager.getPackageInfo`) and
//! makes a hybrid framework's minimum version check. The app reports every
//! callback at warning level ("webview: ..."), which sysd logs; the test
//! checks the reports and a screenshot of the task window (the header's
//! color above, the page's below). Then, without the foreground, keys
//! posted to the task window reach the page's field through the focused
//! WebView (Android's input path), Hebrew keys and a committed character
//! (the WebView's InputConnection) follow with right-to-left layout, the
//! back key goes back in the WebView's
//! history, and a features page checks a file input (onShowFileChooser),
//! a download (DownloadListener), a popup (onCreateWindow, onCloseWindow)
//! and denied location and camera requests; a dialog over the WebView is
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
}

impl Reports {
    fn all(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        text.lines()
            .filter(|l| l.contains("event=app_output") && l.contains(PACKAGE))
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
    store: Arc<andruna_pkg::store::Store>,
    supervisor: Arc<Supervisor>,
    _inputd: Option<Arc<InputServices>>,
    _sm: KillOnDrop,
    _binder: Binder,
}

/// Starts what the WebView tests need; `None` (reported) when a part is
/// not built or staged.
fn setup(name: &str) -> Option<Setup> {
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
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = root.join("sysd.log");
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let mut config = common::host_config(&root, &art, true)?;
    common::stage_graphics(&system, &config.exe);
    // The GNU builds open WebView2's loader beside the executable, where
    // the installer puts it (andruna-webview's build script copies it
    // beside the built one); the MSVC builds link it statically.
    let loader = app.with_file_name("WebView2Loader.dll");
    if loader.is_file() {
        std::fs::copy(&loader, config.exe.with_file_name("WebView2Loader.dll")).unwrap();
    }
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
    // Passed to the app's process: its WebView host takes the mouse as
    // pointer messages (the issue #2 experiment in andruna-webview).
    if let Ok(v) = std::env::var("ANDRUNA_MOUSE_IN_POINTER") {
        config
            .environment
            .push(format!("ANDRUNA_MOUSE_IN_POINTER={v}"));
    }
    if let Ok(d) = std::env::var("ANDRUNA_GLES_DEVICE") {
        config.environment.push(format!("ANDRUNA_GLES_DEVICE={d}"));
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
    Some(Setup {
        root,
        log,
        store,
        supervisor,
        _inputd: inputd,
        _sm,
        _binder: binder,
    })
}

#[test]
fn a_webview_shows_an_asset_page_with_script_callbacks_and_an_interface() {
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
    let mut r = Reports { log, seen: 0 };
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
    assert_eq!(
        r.wait("js-call greet ", t),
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

    // The task window shows the header and, below it, the page.
    std::thread::sleep(Duration::from_millis(500));
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    write_png(&root.join("1-page.png"), &img);
    eprintln!("screenshot: {}", root.join("1-page.png").display());
    let (w, h) = (img.width, img.height);
    let page_px = rgb(&img, w / 2, h * 3 / 4);
    assert!(
        near(page_px, PAGE, 12),
        "the page's color below the header: {page_px:?}"
    );
    let header_found = (0..h / 2).any(|y| near(rgb(&img, 8, y), HEADER, 12));
    assert!(header_found, "the header above the page");

    // A link the page follows is offered to shouldOverrideUrlLoading.
    assert_eq!(r.wait("override ", t), "file:///android_asset/second.html");
    assert_eq!(
        r.wait("finished ", t),
        "file:///android_asset/second.html title=Second"
    );
    assert_eq!(r.wait("can-go-back ", t), "true");
    // Back.
    assert_eq!(
        r.wait("finished ", t),
        "file:///android_asset/index.html title=Andruna WebView"
    );
    r.wait("back-done", t);
    // loadDataWithBaseURL: relative URLs resolve against the asset base.
    assert_eq!(
        r.wait("finished ", t),
        "file:///android_asset/ title=Data page"
    );
    // Cookies.
    assert_eq!(r.wait("cookie-set ", t), "true");
    assert_eq!(r.wait("cookie ", t), "flavor=mint");
    r.wait("all-done", t);

    // Keys through Android's input path, as without the foreground: the
    // task window has Windows' keyboard focus (WM_SETFOCUS, the message
    // Windows sends a window that gains it), the WebView has Android's
    // focus, the activity's window delivers the keys to it and the
    // provider passes them to the page.
    let focused = r.wait("focused ", t);
    assert!(focused.starts_with("\"field "), "{focused}");
    assert_eq!(r.wait("android-focus ", t), "true");
    let hwnd = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    use andruna_compositor::sys::{ime, inject};
    const WM_SETFOCUS: u32 = 0x0007;
    const WM_KEYDOWN: u32 = 0x100;
    const WM_KEYUP: u32 = 0x101;
    const WM_SYSKEYDOWN: u32 = 0x104;
    const WM_SYSKEYUP: u32 = 0x105;
    const WM_INPUTLANGCHANGE: u32 = 0x51;
    let end = Instant::now() + Duration::from_secs(10);
    while !r.any("window-focus 1") {
        inject::post(hwnd, WM_SETFOCUS, 0, 0).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(Instant::now() < end, "the activity's window gets the focus");
    }
    // The US layout, so the scan codes type Latin letters.
    let us = ime::load_layout("00000409").expect("the US layout");
    let users = ime::current_layout();
    assert!(ime::activate_for_process(us));
    inject::post(hwnd, WM_INPUTLANGCHANGE, 0, us).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    for (vk, scan) in [(0x48usize, 0x23u16), (0x49, 0x17)] {
        inject::post(hwnd, WM_KEYDOWN, vk, inject::key_lparam(scan, true)).unwrap();
        inject::post(hwnd, WM_KEYUP, vk, inject::key_lparam(scan, false)).unwrap();
    }
    assert_eq!(r.wait_any("js-done typed hi", t), "");
    eprintln!("input: two keys reached the page through the activity's window");
    // Hebrew: the window's thread on the Hebrew layout, keys A K U O type
    // shin, lamed, vav, final mem; the text is laid out right to left.
    match ime::load_layout("0000040D") {
        None => eprintln!("input: no Hebrew layout on this machine; Hebrew keys skipped"),
        Some(he) => {
            assert!(ime::activate_for_process(he));
            inject::post(hwnd, WM_INPUTLANGCHANGE, 0, he).unwrap();
            std::thread::sleep(Duration::from_millis(500));
            for (vk, scan) in [
                (0x41usize, 0x1Eu16),
                (0x4B, 0x25),
                (0x55, 0x16),
                (0x4F, 0x18),
            ] {
                inject::post(hwnd, WM_KEYDOWN, vk, inject::key_lparam(scan, true)).unwrap();
                inject::post(hwnd, WM_KEYUP, vk, inject::key_lparam(scan, false)).unwrap();
            }
            assert_eq!(
                r.wait_any("js-done typed hi\u{5e9}\u{5dc}\u{5d5}\u{5dd}", t),
                ""
            );
            eprintln!("input: Hebrew keys reached the page");
            assert!(ime::activate_for_process(us));
            inject::post(hwnd, WM_INPUTLANGCHANGE, 0, us).unwrap();
        }
    }
    // A committed character without a key (as an IME or the emoji panel
    // commits text): the WebView's InputConnection gives it to the page.
    const WM_CHAR: u32 = 0x102;
    inject::post(hwnd, WM_CHAR, 0x05D0, 1).unwrap();
    let typed = r.wait_any("js-done typed ", t);
    let end = Instant::now() + t;
    let mut typed = typed;
    while !typed.ends_with('\u{5d0}') {
        assert!(Instant::now() < end, "committed text in the field: {typed}");
        std::thread::sleep(Duration::from_millis(100));
        typed = r
            .all()
            .iter()
            .rev()
            .find_map(|l| l.strip_prefix("js-done typed ").map(str::to_string))
            .unwrap_or_default();
    }
    eprintln!("input: committed text reached the page: {typed}");
    // Right to left: the Hebrew part of the text lays out as RTL.
    assert_eq!(r.wait_any("js-done rtl ", t), "true rtl");
    ime::activate_for_process(users);

    // The back key (Alt+Left, Android's back in a task window): the app
    // goes back in the WebView's history.
    inject::post(
        hwnd,
        WM_SYSKEYDOWN,
        0x12,
        inject::key_lparam(0x38, true) | (1 << 29),
    )
    .unwrap();
    inject::post(
        hwnd,
        WM_SYSKEYDOWN,
        0x25,
        inject::key_lparam(0xE04B, true) | (1 << 29),
    )
    .unwrap();
    inject::post(
        hwnd,
        WM_SYSKEYUP,
        0x25,
        inject::key_lparam(0xE04B, false) | (1 << 29),
    )
    .unwrap();
    inject::post(hwnd, WM_KEYUP, 0x12, inject::key_lparam(0x38, false)).unwrap();
    assert_eq!(r.wait_any("back-key ", t), "true");
    r.wait_any("back-key-done", t);

    // The features page: a file input answered by onShowFileChooser, a
    // download given to the DownloadListener, a popup in a WebView of
    // onCreateWindow that the page closes, and location and camera
    // requests denied.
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
    assert_eq!(r.wait_any("js-done geo error ", t), "1");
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
    inject::post(
        hwnd,
        WM_SYSKEYDOWN,
        0x12,
        inject::key_lparam(0x38, true) | (1 << 29),
    )
    .unwrap();
    inject::post(
        hwnd,
        WM_SYSKEYDOWN,
        0x25,
        inject::key_lparam(0xE04B, true) | (1 << 29),
    )
    .unwrap();
    inject::post(
        hwnd,
        WM_SYSKEYUP,
        0x25,
        inject::key_lparam(0xE04B, false) | (1 << 29),
    )
    .unwrap();
    inject::post(hwnd, WM_KEYUP, 0x12, inject::key_lparam(0x38, false)).unwrap();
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
    let task = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    // ANDRUNA_WEBVIEW_POST="x,y": a click posted (no real input) to the
    // window at that point of the task window's client area, as in the
    // screenshots; the windows there are logged, then a screenshot.
    if let Some((x, y)) = std::env::var("ANDRUNA_WEBVIEW_POST")
        .ok()
        .and_then(|v| {
            v.split_once(',')
                .map(|(a, b)| (a.trim().parse::<i32>(), b.trim().parse::<i32>()))
        })
        .and_then(|(a, b)| Some((a.ok()?, b.ok()?)))
    {
        let (ox, oy) = win::client_origin(task);
        let (sx, sy) = (ox + x, oy + y);
        let chain = hit_chain(task, sx, sy);
        eprintln!("post: the windows at {x},{y}: {chain:#?}");
        post_click(chain.last().expect("a window").hwnd, sx, sy);
        std::thread::sleep(Duration::from_secs(3));
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let path = shots.join(format!("{package}-posted.png"));
        write_png(&path, &img);
        eprintln!("screenshot: {}", path.display());
    }
    // ANDRUNA_WEBVIEW_HOLD=seconds: the window stays for a person to click
    // (no input from the test), then a screenshot.
    if let Some(n) = std::env::var("ANDRUNA_WEBVIEW_HOLD")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        let _ = supervisor.windows().focus_package(&package);
        eprintln!("manual: click now task ({n} s)");
        std::thread::sleep(Duration::from_secs(n));
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let path = shots.join(format!("{package}-after-hold.png"));
        write_png(&path, &img);
        eprintln!("screenshot: {}", path.display());
    }
    supervisor.shutdown();
    let _ = std::fs::copy(&env.log, shots.join(format!("{package}-sysd.log")));
}

/// Where the real mouse's buttons went: a low-level mouse hook on a thread
/// of its own logs each press and release with the window under it (the
/// window Windows gives the mouse message to, unless one has the capture).
mod mouse_trace {
    use std::cell::RefCell;
    use std::sync::{Arc, Mutex};

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetClassNameW, GetMessageW, MSG, MSLLHOOKSTRUCT,
        PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_QUIT, WindowFromPoint,
    };

    type Lines = Arc<Mutex<Vec<String>>>;

    thread_local! {
        static LINES: RefCell<Option<Lines>> = const { RefCell::new(None) };
    }

    fn class(h: HWND) -> String {
        let mut b = [0u16; 128];
        // SAFETY: a valid buffer; a stale handle gives an empty name.
        let n = unsafe { GetClassNameW(h, &mut b) };
        String::from_utf16_lossy(&b[..n.max(0) as usize])
    }

    unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let msg = wp.0 as u32;
        if code >= 0 && (msg == WM_LBUTTONDOWN || msg == WM_LBUTTONUP) {
            // SAFETY: for WH_MOUSE_LL, lParam points at an MSLLHOOKSTRUCT.
            let info = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
            let pt = POINT {
                x: info.pt.x,
                y: info.pt.y,
            };
            // SAFETY: no pointers.
            let under = unsafe { WindowFromPoint(pt) };
            let what = if msg == WM_LBUTTONDOWN { "down" } else { "up" };
            let line = format!(
                "mouse {what} at {},{} over {:#x} {} injected={}",
                pt.x,
                pt.y,
                under.0 as isize,
                class(under),
                info.flags & 1
            );
            LINES.with(|l| {
                if let Some(l) = &*l.borrow() {
                    l.lock().unwrap().push(line);
                }
            });
        }
        // SAFETY: passing the hook's arguments on.
        unsafe { CallNextHookEx(None, code, wp, lp) }
    }

    /// The hook runs until this is dropped.
    pub struct Trace {
        pub lines: Lines,
        thread: u32,
    }

    pub fn start() -> Trace {
        let lines: Lines = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = std::sync::mpsc::channel();
        let l = lines.clone();
        std::thread::spawn(move || {
            LINES.with(|c| *c.borrow_mut() = Some(l));
            andruna_compositor::sys::win::init_thread();
            // SAFETY: a global low-level hook with this module's procedure,
            // removed before the thread ends.
            let h = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(hook), None, 0) };
            // SAFETY: no pointers.
            let _ = tx.send(unsafe { GetCurrentThreadId() });
            let mut m = MSG::default();
            // SAFETY: this thread's message loop, which runs the hook.
            while unsafe { GetMessageW(&mut m, None, 0, 0) }.as_bool() {
                // SAFETY: a message this loop received.
                unsafe { DispatchMessageW(&m) };
            }
            if let Ok(h) = h {
                // SAFETY: the hook set above.
                let _ = unsafe { UnhookWindowsHookEx(h) };
            }
        });
        let thread = rx.recv().unwrap();
        Trace { lines, thread }
    }

    impl Drop for Trace {
        fn drop(&mut self) {
            // SAFETY: no pointers.
            let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// The input state of the thread of the window under screen position
/// `(x, y)`: which window has the capture, the focus and the activation
/// (shared by every thread whose windows are parented together).
fn input_state(x: i32, y: i32) -> String {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId, WindowFromPoint,
    };
    // SAFETY: no pointers.
    let under = unsafe { WindowFromPoint(POINT { x, y }) };
    // SAFETY: a window handle; no out pointer.
    let thread = unsafe { GetWindowThreadProcessId(under, None) };
    let mut i = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: a valid, sized out pointer.
    match unsafe { GetGUIThreadInfo(thread, &mut i) } {
        Ok(()) => format!(
            "under={:#x} capture={:#x} focus={:#x} active={:#x} flags={:#x}",
            under.0 as isize,
            i.hwndCapture.0 as isize,
            i.hwndFocus.0 as isize,
            i.hwndActive.0 as isize,
            i.flags.0
        ),
        Err(e) => format!("under={:#x} GetGUIThreadInfo: {e}", under.0 as isize),
    }
}

/// One window on the way from the task window to the button.
#[allow(dead_code)] // Read through Debug.
#[derive(Debug)]
struct Hit {
    hwnd: isize,
    class: String,
    style: u32,
    ex_style: u32,
    /// Its answer to WM_NCHITTEST at the point (1 is HTCLIENT).
    hit: isize,
    disabled: bool,
    transparent: bool,
    layered: bool,
    /// The mandatory integrity level of the window's process (0x1000 low,
    /// 0x2000 medium, 0x3000 high; 0 when it cannot be read).
    integrity: u32,
}

/// The mandatory integrity level of the process that owns window `hwnd`
/// (0 when it cannot be read).
fn integrity_of(hwnd: isize) -> u32 {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY, TokenIntegrityLevel,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    // SAFETY: queries with a window handle, a process handle and a token
    // handle opened here and closed before returning; the buffer outlives
    // the reads of the label it holds.
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return 0;
        };
        let mut t = HANDLE::default();
        let ok = OpenProcessToken(p, TOKEN_QUERY, &mut t).is_ok();
        let _ = CloseHandle(p);
        if !ok {
            return 0;
        }
        let mut buf = [0u8; 128];
        let mut n = 0u32;
        let got = GetTokenInformation(
            t,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            buf.len() as u32,
            &mut n,
        )
        .is_ok();
        let _ = CloseHandle(t);
        if !got {
            return 0;
        }
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        *GetSidSubAuthority(sid, count as u32 - 1)
    }
}

/// The windows from `task` down to the deepest visible child at screen
/// position `(x, y)`, each with its WM_NCHITTEST answer and its styles.
/// Sends no input: WM_NCHITTEST is a query (sent with a timeout, the
/// browser's windows are in another process).
fn hit_chain(task: win::Hwnd, x: i32, y: i32) -> Vec<Hit> {
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{
        CWP_SKIPINVISIBLE, ChildWindowFromPointEx, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
        GetWindowLongW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NCHITTEST, WS_DISABLED,
        WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };
    let mut out = Vec::new();
    let mut h: HWND = task.raw();
    loop {
        let mut b = [0u16; 128];
        let mut r = 0usize;
        let lp = ((y as isize & 0xFFFF) << 16) | (x as isize & 0xFFFF);
        // SAFETY: queries with a window handle and valid out pointers.
        let (n, style, ex) = unsafe {
            let n = GetClassNameW(h, &mut b);
            let _ = SendMessageTimeoutW(
                h,
                WM_NCHITTEST,
                WPARAM(0),
                LPARAM(lp),
                SMTO_ABORTIFHUNG,
                2000,
                Some(&mut r),
            );
            (
                n,
                GetWindowLongW(h, GWL_STYLE) as u32,
                GetWindowLongW(h, GWL_EXSTYLE) as u32,
            )
        };
        out.push(Hit {
            hwnd: h.0 as isize,
            class: String::from_utf16_lossy(&b[..n.max(0) as usize]),
            style,
            ex_style: ex,
            hit: r as isize,
            disabled: style & WS_DISABLED.0 != 0,
            transparent: ex & WS_EX_TRANSPARENT.0 != 0,
            layered: ex & WS_EX_LAYERED.0 != 0,
            integrity: integrity_of(h.0 as isize),
        });
        let mut p = POINT { x, y };
        // SAFETY: a window handle and a valid point.
        let c = unsafe {
            let _ = ScreenToClient(h, &mut p);
            ChildWindowFromPointEx(h, p, CWP_SKIPINVISIBLE)
        };
        if c.0.is_null() || c == h {
            return out;
        }
        h = c;
    }
}

/// What window `hwnd` answers to WM_MOUSEACTIVATE for a left press on its
/// client area in top-level window `top`, as Windows asks it before
/// activating on a press (1 MA_ACTIVATE, 2 MA_ACTIVATEANDEAT,
/// 3 MA_NOACTIVATE, 4 MA_NOACTIVATEANDEAT). A query: nothing is activated.
fn mouse_activate(hwnd: isize, top: isize) -> isize {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_LBUTTONDOWN, WM_MOUSEACTIVATE,
    };
    let mut r = 0usize;
    // SAFETY: a message with plain values, sent with a timeout.
    let _ = unsafe {
        SendMessageTimeoutW(
            HWND(hwnd as *mut _),
            WM_MOUSEACTIVATE,
            WPARAM(top as usize),
            LPARAM(((WM_LBUTTONDOWN as isize) << 16) | 1),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut r),
        )
    };
    r as isize
}

/// The active and focus windows of the input state of `hwnd`'s thread
/// (threads whose input is attached report the same pair).
fn thread_input(hwnd: isize) -> (isize, isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId,
    };
    // SAFETY: a window handle; no out pointer.
    let thread = unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), None) };
    let mut i = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: a valid, sized out pointer.
    let _ = unsafe { GetGUIThreadInfo(thread, &mut i) };
    (i.hwndActive.0 as isize, i.hwndFocus.0 as isize)
}

/// The window under screen position `(x, y)`.
fn window_at(x: i32, y: i32) -> isize {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;
    // SAFETY: no pointers.
    unsafe { WindowFromPoint(POINT { x, y }) }.0 as isize
}

/// Brings the task window to the foreground; whether it is there now.
fn foreground(task: win::Hwnd) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};
    // SAFETY: a window of this process; no pointers.
    unsafe {
        let _ = SetForegroundWindow(task.raw());
        std::thread::sleep(Duration::from_millis(300));
        GetForegroundWindow() == task.raw()
    }
}

/// A left click posted to window `target` at screen position `(x, y)`:
/// the button's messages only, no real input.
fn post_click(target: isize, x: i32, y: i32) {
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP};
    let h = HWND(target as *mut _);
    let mut p = POINT { x, y };
    // SAFETY: a window handle and a valid point; posting to a window.
    unsafe {
        let _ = ScreenToClient(h, &mut p);
        let lp = LPARAM(((p.y as isize & 0xFFFF) << 16) | (p.x as isize & 0xFFFF));
        let _ = PostMessageW(Some(h), WM_LBUTTONDOWN, WPARAM(1), lp);
        std::thread::sleep(Duration::from_millis(80));
        let _ = PostMessageW(Some(h), WM_LBUTTONUP, WPARAM(0), lp);
    }
}

/// The screen rectangle of the task window's WebView host window
/// (`Andruna.WebView`), once the compositor adopted it.
fn webview_rect(task: win::Hwnd) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowRect};
    // SAFETY: a lookup among the task window's children.
    let h = unsafe {
        FindWindowExW(
            Some(task.raw()),
            None,
            windows::core::w!("Andruna.WebView"),
            None,
        )
    }
    .ok()?;
    let mut r = RECT::default();
    // SAFETY: a valid out pointer.
    unsafe { GetWindowRect(h, &mut r) }.ok()?;
    Some((r.left, r.top, r.right, r.bottom))
}

/// Issue #2: a site's HTML overlay with a small close button in an app's
/// WebView must close with a real mouse click. The page reports each event
/// a click brings, then the click. The click is made only when the task
/// window is above the other windows under the button; otherwise the test
/// is skipped (the click never lands in another program). With
/// ANDRUNA_DEBUG_POINTER set, the compositor traces the task window's input
/// messages to standard error and the WebView host logs focus moves; a
/// low-level mouse hook shows which window was under each press and
/// release.
#[test]
fn an_html_button_in_a_webview_takes_a_real_mouse_click() {
    use andruna_compositor::sys::inject;
    let Some(env) = setup("webview-click") else {
        return;
    };
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\webview-activity\webview.apk");
    env.store.install(&[apk]).expect("install");
    let supervisor = env.supervisor.clone();
    supervisor
        .start_activity(PACKAGE, "org.andruna.webview.ClickActivity")
        .expect("start");
    let window = supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window");
    supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    let mut r = Reports {
        log: env.log.clone(),
        seen: 0,
    };
    let pos = r.wait("button ", Duration::from_secs(120));
    let v: Vec<i32> = pos.split(' ').filter_map(|s| s.parse().ok()).collect();
    let (bx, by) = (v[0], v[1]);
    let task = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    let end = Instant::now() + Duration::from_secs(10);
    let rect = loop {
        if let Some(rect) = webview_rect(task) {
            break rect;
        }
        assert!(Instant::now() < end, "no adopted WebView window");
        std::thread::sleep(Duration::from_millis(100));
    };
    let (x, y) = (rect.0 + bx, rect.1 + by);
    // Without input: every window from the task window down to the one
    // that holds the button answers WM_NCHITTEST with HTCLIENT (a
    // transparent or empty answer would send the press elsewhere), and
    // none is disabled, transparent to the mouse or layered.
    let chain = hit_chain(task, x, y);
    // The WebView's host window (in the app's AppContainer process) and
    // the task window (sysd's) must share one input state: otherwise a
    // press on the WebView makes the browser's queue the active one, the
    // task window is deactivated (WA_INACTIVE) and the page drops the press.
    let host_hwnd = chain
        .iter()
        .find(|c| c.class == "Andruna.WebView")
        .expect("the host window")
        .hwnd;
    let (a, b) = (thread_input(task.0), thread_input(host_hwnd));
    eprintln!("click: task window {:#x}", task.0);
    for c in &chain {
        let ma = mouse_activate(c.hwnd, task.0);
        eprintln!(
            "click: WM_MOUSEACTIVATE to {:#x} {} -> {ma}",
            c.hwnd, c.class
        );
    }
    eprintln!("click: input state of the task window's thread {a:?}, of the host's {b:?}");
    assert_eq!(
        a, b,
        "the host's thread does not share the task window's input state"
    );
    eprintln!("click: the windows at {x},{y}: {chain:#?}");
    assert!(
        chain.len() >= 2,
        "no child window holds the button: {chain:?}"
    );
    // Ours: the task window and the WebView's host window (the browser's
    // own windows below them are reported, not judged).
    for c in chain
        .iter()
        .filter(|c| c.class == "Andruna.Window" || c.class == "Andruna.WebView")
    {
        assert_eq!(c.hit, 1, "{c:?} does not answer HTCLIENT");
        assert!(!c.disabled && !c.transparent && !c.layered, "{c:?}");
    }
    // A click posted to the browser's window at the button (no real
    // input): the page gets the whole click.
    let target = chain.last().expect("a window").hwnd;
    post_click(target, x, y);
    for want in ["event pointerdown", "event mousedown", "event click"] {
        r.wait_any(want, Duration::from_secs(10));
    }
    let clicks = |r: &Reports| r.all().iter().filter(|l| *l == "event click").count();
    let posted = clicks(&r);
    // Manual mode: a person clicks the button (no input from the test).
    if std::env::var("ANDRUNA_TEST_MANUAL_CLICK").as_deref() == Ok("1") {
        r.wait("button ", Duration::from_secs(20));
        let _ = foreground(task);
        let from = r.all().len();
        eprintln!("manual: click now task");
        let end = Instant::now() + Duration::from_secs(30);
        let page = |r: &Reports| -> Vec<String> {
            r.all()
                .into_iter()
                .skip(from)
                .filter(|l| l.starts_with("event "))
                .collect()
        };
        while Instant::now() < end
            && !page(&r)
                .iter()
                .any(|e| e == "event click" || e == "event pointerup")
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(500));
        let ev = page(&r);
        let yes = |b: bool| if b { "yes" } else { "no" };
        let down = ev
            .iter()
            .any(|e| e == "event pointerdown" || e == "event mousedown");
        let click = ev.iter().any(|e| e == "event click");
        // The page reports each pointer event's type ("event type mouse").
        let kind = ev
            .iter()
            .find_map(|e| e.strip_prefix("event type "))
            .unwrap_or("unknown");
        let mip = std::env::var("ANDRUNA_MOUSE_IN_POINTER").as_deref() == Ok("1");
        eprintln!(
            "manual-result task{}: pointerType={kind} down={} click={}",
            if mip { "-mip" } else { "" },
            yes(down),
            yes(click)
        );
        eprintln!("manual task: {ev:?}");
        supervisor.shutdown();
        return;
    }
    if std::env::var("ANDRUNA_TEST_REAL_INPUT").as_deref() != Ok("1") {
        eprintln!("skipped: the real click (ANDRUNA_TEST_REAL_INPUT=1 on a clear desktop)");
        supervisor.shutdown();
        return;
    }
    // The page puts its overlay back (it reloads after a click).
    r.wait("button ", Duration::from_secs(20));
    std::thread::sleep(Duration::from_millis(300));
    // One real click, only when the task window took the foreground and is
    // the window under the button: it never lands in another program.
    let fg = foreground(task);
    let under = window_at(x, y);
    if !fg || (under != task.0 && !win::is_descendant(task, under)) {
        eprintln!(
            "skipped: the real click: the task window is not in the foreground ({fg}) or not under the button ({under:#x})"
        );
        supervisor.shutdown();
        return;
    }
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    write_png(&env.root.join("click-before.png"), &img);
    eprintln!("click: the button at {bx},{by} in the WebView {rect:?}, screen {x},{y}");
    let trace = mouse_trace::start();
    eprintln!("click: input state before: {}", input_state(x, y));
    inject::mouse_click(x, y).expect("SendInput");
    std::thread::sleep(Duration::from_millis(100));
    eprintln!("click: input state after: {}", input_state(x, y));
    let end = Instant::now() + Duration::from_secs(5);
    while clicks(&r) == posted && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    let mouse = trace.lines.lock().unwrap().clone();
    drop(trace);
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    write_png(&env.root.join("click-after.png"), &img);
    let page: Vec<String> = r
        .all()
        .into_iter()
        .filter(|l| {
            l.starts_with("event ") || l.starts_with("window-focus") || l.starts_with("title ")
        })
        .collect();
    eprintln!("click: the mouse: {mouse:#?}");
    eprintln!("click: the page: {page:#?}");
    let clicked = clicks(&r) > posted;
    supervisor.shutdown();
    assert!(
        clicked,
        "the button got no click; the mouse: {mouse:?}; the page: {page:?}; log: {}",
        env.log.display()
    );
}
