//! Phase 3 exit criteria 3.2 and 3.3 in a real window: an Activity in its
//! Windows task window is resized, clicked, touched and typed into through
//! the production path (sysd's supervisor, the compositor, andruna_inputd,
//! the system server, the app's ViewRootImpl).
//!
//! `tests/window-interaction/interact.apk` (`org.andruna.interact`): an
//! EditText at the top and an orange touch target under it; the app reports
//! its configuration, layouts, draws, touches, clicks and the EditText's
//! text in its log at warning level, which sysd logs (`app_output`); the
//! test reads them from sysd's log.
//!
//! 1. Resize: `SetWindowPos` makes the task window 200 by 150 px larger; the
//!    app gets `onConfigurationChanged` (it declares the size changes), lays
//!    out at the new size, draws, and the compositor's next screenshot has
//!    the new size with the app's background at its new edge.
//! 2. Mouse: a click in the middle of the target reaches the target's
//!    `onTouchEvent` at its middle (tool type mouse) and its `onClick`.
//!    Touch: a tap (finger). Both come from the background driver
//!    (ADR 0164), which never touches the desktop; with
//!    `ANDRUNA_TEST_DESKTOP_INPUT=1` they are real input instead
//!    (`SendInput`, a synthetic touch screen).
//! 3. Keyboard: keys posted to the task window type "hi" (US layout), then
//!    "שלום" with the window's thread on the Hebrew layout; a committed
//!    character without a key (WM_CHAR) arrives as text; an IME
//!    composition, when an IME is installed. With `window_owner = "app"`
//!    (`ANDRUNA_WINDOW_OWNER=app`) the app's window drops posted key and
//!    character messages by design (ADR 0172, task T10), so the keys and
//!    the committed characters come from the background driver instead.
//! 4. Paste: text put on the Windows clipboard, Ctrl+V in the EditText.
//!
//! Screenshots of each step go into the test's root. The clipboard needs
//! an interactive desktop where the task window can take the foreground;
//! without one that step reports itself skipped.
//! Needs what tests/window_activity.rs needs.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::compositor::WindowId;
use andruna_compositor::drive::{Gesture, Point};
use andruna_compositor::geom::Rect;
use andruna_compositor::sys::gfx::Image;
use andruna_compositor::sys::{ime, inject, win};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.interact";
/// MainActivity.BACKGROUND.
const BACKGROUND: (u8, u8, u8) = (0x00, 0x89, 0x7B);
/// MotionEvent.TOOL_TYPE_FINGER, TOOL_TYPE_MOUSE.
const TOOL_FINGER: i32 = 1;
const TOOL_MOUSE: i32 = 3;

const WM_KEYDOWN: u32 = 0x100;
const WM_KEYUP: u32 = 0x101;
const WM_CHAR: u32 = 0x102;
const WM_INPUTLANGCHANGE: u32 = 0x51;

/// Switches the keyboard layout as a user's switch would: the layout active
/// in the process (the compositor's thread included), then
/// `WM_INPUTLANGCHANGE` to the task window, on which the compositor gives
/// the input services the layout's key character map.
///
/// With `window_owner = "app"` the compositor's thread is the app's, in
/// another process, which keeps the user's layout: only the user's own
/// switch changes it. There the test gives the input services the
/// layout's key character map itself, as sysd does when the focused app
/// reports a layout from Windows' list (ADR 0172).
fn switch_layout(typist: &Typist, inputd: Option<&InputServices>, hkl: isize) {
    assert!(
        ime::activate_for_process(hkl),
        "layout {hkl:#x} not activated"
    );
    inject::post(typist.hwnd, WM_INPUTLANGCHANGE, 0, hkl).unwrap();
    if typist.driven {
        use andruna_compositor::input::kcm::{self, Mods};
        let kcm = kcm::generate(|scan, mods: Mods| ime::key_output(hkl, scan, mods));
        inputd.expect("andruna_inputd").set_layout(&kcm);
    }
    // The input services load the new map on their own thread.
    std::thread::sleep(Duration::from_millis(500));
}

fn framework_missing(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
}

fn system_root() -> PathBuf {
    std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"))
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn copy_files(from: &Path, to: &Path, ext: &str) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        if e.path().extension().is_some_and(|x| x == ext) {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

/// As tests/window_activity.rs: the graphics libraries, the view natives,
/// the guest GLES libraries and ANGLE where the installed runtime has them.
fn stage_graphics(system: &Path, app_exe: &Path) -> Result<(), String> {
    let hwui = common::repo().join(r"out\guest\x64\hwui\out");
    let lib = system.join("lib64");
    for f in [
        "libhwui.so",
        "libgui.so",
        "libui.so",
        "libnativewindow.so",
        "libnativedisplay.so",
        "libandruna_overlay.so",
        "libandruna_view.so",
    ] {
        if !hwui.join(f).is_file() {
            return Err(format!(
                "{} is missing (the hwui stage)",
                hwui.join(f).display()
            ));
        }
        std::fs::copy(hwui.join(f), lib.join(f)).map_err(|e| e.to_string())?;
    }
    let gles = std::env::var_os("ANDRUNA_GLES_GUEST")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\gles\x64\guest"));
    if !gles.join("libandruna_window.so").is_file() {
        return Err(format!("no guest GLES libraries in {}", gles.display()));
    }
    copy_files(&gles, &app_exe.with_file_name("gles"), "so");
    let angle = std::env::var_os("ANDRUNA_ANGLE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\angle\x64\bin"));
    if !angle.join("libGLESv2.dll").is_file() {
        return Err(format!("no ANGLE in {}", angle.display()));
    }
    copy_files(&angle, &app_exe.with_file_name("angle"), "dll");
    Ok(())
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

/// The app's report lines ("interact: ...") from sysd's log.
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
                // `line="W/Interact(<pid>): interact: ..."` (the app's log).
                let i = l.find("): interact: ")? + "): interact: ".len();
                let v = &l[i..];
                Some(v.strip_suffix('"').unwrap_or(v).to_string())
            })
            .collect()
    }

    /// Waits for a report after the ones already taken that `f` accepts;
    /// the reports up to it are taken.
    fn wait<T>(
        &mut self,
        what: &str,
        timeout: Duration,
        mut f: impl FnMut(&str) -> Option<T>,
    ) -> T {
        let end = Instant::now() + timeout;
        loop {
            let all = self.all();
            for (i, l) in all.iter().enumerate().skip(self.seen) {
                if let Some(v) = f(l) {
                    self.seen = i + 1;
                    return v;
                }
            }
            assert!(
                Instant::now() < end,
                "no report {what} within {timeout:?}; reports: {:?}",
                &all[self.seen.min(all.len())..]
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// [`Reports::wait`] without failing: `None` after `timeout`.
    fn try_wait<T>(
        &mut self,
        timeout: Duration,
        mut f: impl FnMut(&str) -> Option<T>,
    ) -> Option<T> {
        let end = Instant::now() + timeout;
        loop {
            let all = self.all();
            for (i, l) in all.iter().enumerate().skip(self.seen) {
                if let Some(v) = f(l) {
                    self.seen = i + 1;
                    return Some(v);
                }
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Takes every report so far.
    fn skip_all(&mut self) {
        self.seen = self.all().len();
    }
}

fn nums(l: &str, prefix: &str) -> Option<Vec<i32>> {
    let rest = l.strip_prefix(prefix)?;
    rest.split(' ').map(|w| w.parse().ok()).collect()
}

fn text_of(l: &str) -> Option<String> {
    let h = l.strip_prefix("text ")?;
    if h == "-" {
        return Some(String::new());
    }
    let bytes: Option<Vec<u8>> = (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

/// How the test types into the task window.
///
/// Posted (sysd's own task windows): a key goes to the window as the
/// keyboard stack would deliver it after translation: the compositor
/// turns the scan code into the Android key code and the active layout's
/// character map gives the character; a committed character is a
/// `WM_CHAR`.
///
/// Driven (`window_owner = "app"`): the app's window procedure drops
/// posted key and character messages (the input guard, ADR 0172), so the
/// key goes through the background driver (ADR 0164) as its Android key
/// code, from the keyboard device with its scan code and the same
/// character map, and a committed character as committed text.
struct Typist {
    supervisor: Arc<Supervisor>,
    window: WindowId,
    hwnd: win::Hwnd,
    driven: bool,
}

impl Typist {
    fn new(r: &Running) -> Typist {
        let driven = r.supervisor.windows().window_owner() == andruna_sysd::wm::WindowOwner::App;
        Typist {
            supervisor: r.supervisor.clone(),
            window: r.window,
            hwnd: r.hwnd,
            driven,
        }
    }

    fn drive(&self, g: Gesture) {
        self.supervisor
            .windows()
            .drive(self.window, &g)
            .expect("the driver's input");
    }

    /// A key (down and up): its Windows virtual key and scan code, and its
    /// Android key code; `ctrl` held around it.
    fn key(&self, vk: usize, scan: u16, code: i32, ctrl: bool) {
        if self.driven {
            let modifiers = if ctrl {
                vec![keycode::CTRL_LEFT]
            } else {
                vec![]
            };
            self.drive(Gesture::Key { code, modifiers });
            return;
        }
        let ctrl_key = |down: bool| {
            let m = if down { WM_KEYDOWN } else { WM_KEYUP };
            inject::post(self.hwnd, m, 0x11, inject::key_lparam(0x1D, down)).unwrap();
        };
        if ctrl {
            ctrl_key(true);
        }
        inject::post(self.hwnd, WM_KEYDOWN, vk, inject::key_lparam(scan, true)).unwrap();
        inject::post(self.hwnd, WM_KEYUP, vk, inject::key_lparam(scan, false)).unwrap();
        if ctrl {
            ctrl_key(false);
        }
    }

    /// A character committed without a key (as the emoji panel or an IME
    /// commits it).
    fn commit(&self, c: char) {
        if self.driven {
            self.drive(Gesture::Text(c.to_string()));
        } else {
            inject::post(self.hwnd, WM_CHAR, c as usize, 1).unwrap();
        }
    }

    /// Android's window focus for the task window: what Windows' keyboard
    /// focus gives it (`WM_SETFOCUS`, the message Windows sends a window
    /// that gains it), or the driver's focus.
    fn focus(&self) {
        if self.driven {
            self.drive(Gesture::Focus(true));
        } else {
            const WM_SETFOCUS: u32 = 0x0007;
            inject::post(self.hwnd, WM_SETFOCUS, 0, 0).unwrap();
        }
    }
}

fn shot(
    supervisor: &Supervisor,
    window: andruna_compositor::compositor::WindowId,
    root: &Path,
    name: &str,
) -> Image {
    let img = supervisor.windows().screenshot(window).expect("screenshot");
    let p = root.join(format!("{name}.png"));
    write_png(&p, &img);
    eprintln!("screenshot: {}", p.display());
    img
}

/// The interaction app running in its task window; stopped when dropped.
struct Running {
    supervisor: Arc<Supervisor>,
    window: andruna_compositor::compositor::WindowId,
    hwnd: win::Hwnd,
    root: PathBuf,
    reports: Reports,
    /// The first layout's size.
    size: (i32, i32),
    _inputd: Option<Arc<InputServices>>,
    _sm: KillOnDrop,
    _binder: Binder,
    /// The tests share the desktop and the package: one at a time.
    _one: std::sync::MutexGuard<'static, ()>,
}

static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// sysd's log of this process (its first test's root: the log starts once).
static LOG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

impl Drop for Running {
    fn drop(&mut self) {
        self.supervisor.shutdown();
    }
}

/// Installs and starts the app (`None`: a piece is missing and the test is
/// skipped); `name` names the test's root.
fn start(name: &str) -> Option<Running> {
    start_with(name, None)
}

/// [`start`] with the manager's window settings file
/// (`system\window-settings.txt`) written first.
fn start_with(name: &str, window_settings: Option<&str>) -> Option<Running> {
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (art, _) = common::guest()?;
    let system = system_root();
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return None;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return None;
    };
    let sm_cfg = match std::env::var_os("ANDRUNA_SERVICEMANAGER") {
        Some(_) => ServiceManagerConfig::locate(app.parent().unwrap()),
        None => ServiceManagerConfig::in_system_root(
            std::env::var_os("ANDRUNA_ELF")
                .map(PathBuf::from)
                .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
            &system,
        ),
    };
    let Some(sm_cfg) = sm_cfg.filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return None;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let log = LOG
        .get_or_init(|| {
            let _ = andruna_sysd::log::init(&root, "sysd");
            root.join("sysd.log")
        })
        .clone();
    eprintln!("log: {}", log.display());
    if let Some(text) = window_settings {
        std::fs::create_dir_all(root.join("system")).unwrap();
        std::fs::write(root.join(r"system\window-settings.txt"), text).unwrap();
    }
    let layout = Layout::new(root.clone());
    let mut config = common::host_config(&root, &art, true)?;
    if let Err(e) = stage_graphics(&system, &config.exe) {
        framework_missing(&e);
        return None;
    }
    if let Ok(d) = std::env::var("ANDRUNA_GLES_DEVICE") {
        config.environment.push(format!("ANDRUNA_GLES_DEVICE={d}"));
    }
    // The tests' coordinates are physical pixels, like the compositor's.
    win::init_thread();

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.{name}.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let _inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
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
    // As sysd does (lib.rs): IME text and keyboard layout changes of the
    // task windows go to the input services.
    supervisor.windows().set_input_services(_inputd.clone());
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        // ANDRUNA_TEST_LOG_TAG=I keeps the guests' info-level log (debugging).
        std::iter::once("servicemanager.ready=true".to_string())
            .chain(
                std::env::var("ANDRUNA_TEST_LOG_TAG")
                    .ok()
                    .map(|t| format!("log.tag={t}")),
            )
            .collect(),
    ));
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\window-interaction\interact.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);

    let mut reports = Reports { log, seen: 0 };
    // Reports of an earlier test in this process are not this one's.
    reports.skip_all();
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
    let hwnd = win::Hwnd(supervisor.windows().native_window(window).expect("hwnd"));
    let (w0, h0) = reports.wait("first layout", Duration::from_secs(30), |l| {
        nums(l, "layout ").map(|v| (v[0], v[1]))
    });
    reports.wait("first draw", Duration::from_secs(30), |l| {
        l.strip_prefix("draw ").map(|_| ())
    });
    std::thread::sleep(Duration::from_millis(500));
    shot(&supervisor, window, &root, "1-started");

    Some(Running {
        supervisor,
        window,
        hwnd,
        root,
        reports,
        size: (w0, h0),
        _inputd,
        _sm: sm,
        _binder: binder,
        _one: one,
    })
}

#[test]
fn mouse_touch_keyboard_and_paste_reach_the_activity() {
    let Some(mut r) = start("input") else {
        return;
    };
    let (supervisor, window, hwnd, root) = (r.supervisor.clone(), r.window, r.hwnd, r.root.clone());
    let typist = Typist::new(&r);
    let inputd = r._inputd.clone();
    let reports = &mut r.reports;
    // Where the target is on the screen.
    let target = reports_target(reports);
    let screen_of = |x: i32, y: i32| -> (i32, i32) {
        let (ox, oy) = win::client_origin(hwnd);
        let l = supervisor
            .windows()
            .task_state(PACKAGE)
            .and_then(|s| s.0)
            .expect("layout");
        (
            ox + l.content.left + (x as f32 * l.scale).round() as i32,
            oy + l.content.top + (y as f32 * l.scale).round() as i32,
        )
    };

    // The task window's focus: Android gives keys to the focused window only
    // (ViewRootImpl drops other events of a window without focus). On a
    // desktop where this process may take the foreground the window gets it
    // as a user's click would give it; otherwise (a shared desktop, CI) the
    // test gives it Android's focus (`Typist::focus`) and touches no other
    // window. Real pointer input (SendInput, a synthetic touch screen)
    // moves the user's pointer: it runs only with
    // ANDRUNA_TEST_DESKTOP_INPUT=1, which makes the window top-most first;
    // otherwise the background driver clicks and taps.
    let foreground = supervisor.windows().focus_package(PACKAGE) == Some(true);
    let desktop_input = std::env::var("ANDRUNA_TEST_DESKTOP_INPUT").as_deref() == Ok("1");
    // Until the activity reports it: a focus message that arrives while the
    // window is still being set up can be followed by its initial
    // unfocused state, as a user's later click would not be.
    // Another program's window (a Windows dialog an earlier test left open)
    // can take the foreground at once: after a second without the report the
    // test gives Android's focus itself.
    let end = Instant::now() + Duration::from_secs(10);
    let mut given = foreground;
    loop {
        if !given {
            typist.focus();
        }
        given = false;
        if reports
            .try_wait(Duration::from_secs(1), |l| {
                (l == "window-focus 1").then_some(())
            })
            .is_some()
        {
            break;
        }
        assert!(Instant::now() < end, "the activity's window gets the focus");
    }
    eprintln!(
        "focus: {}",
        if foreground {
            "the task window is in the foreground"
        } else {
            "Android's focus given by the test (no foreground)"
        }
    );
    if desktop_input && !foreground {
        win::set_topmost(hwnd, true);
    }

    // --- 2. Keyboard ------------------------------------------------------------
    // The EditText has the focus from the start (requestFocus).
    reports.skip_all();
    // The US layout first (the machine's own may be another): the window's
    // thread switches, the compositor tells the input services, and the
    // app's key character map follows.
    let us = ime::load_layout("00000409").expect("the US layout");
    let users = ime::current_layout();
    switch_layout(&typist, inputd.as_deref(), us);
    typist.key(0x48, 0x23, keycode::H, false);
    typist.key(0x49, 0x17, keycode::I, false);
    reports.wait("text hi", Duration::from_secs(10), |l| {
        (text_of(l)? == "hi").then_some(())
    });
    println!("keyboard: \"hi\" typed");
    // The Hebrew layout on the window's thread: the compositor tells the
    // input services, whose key character map the app's EditText uses.
    match ime::load_layout("0000040D") {
        None => eprintln!("keyboard: no Hebrew layout on this machine; skipped"),
        Some(hkl) => {
            switch_layout(&typist, inputd.as_deref(), hkl);
            for (vk, scan, code) in [
                (0x41, 0x1E, keycode::A),
                (0x4B, 0x25, keycode::K),
                (0x55, 0x16, keycode::U),
                (0x4F, 0x18, keycode::O),
            ] {
                typist.key(vk, scan, code, false); // A K U O: ש ל ו ם
            }
            let got = reports.wait("Hebrew text", Duration::from_secs(10), |l| {
                text_of(l).filter(|t| t.chars().count() >= 6)
            });
            assert_eq!(got, "hiשלום", "Hebrew layout typing");
            println!("keyboard: \"שלום\" typed with the Hebrew layout");
            switch_layout(&typist, inputd.as_deref(), us);
        }
    }
    // Committed text of an app that owns its window goes through sysd's
    // IME broker, which forwards it only while that window is Windows'
    // foreground window, and then gives the input services the layout the
    // app's window reported (the map follows the window that types,
    // ADR 0172).
    if typist.driven && win::foreground_and_cursor().0 != hwnd.0 {
        eprintln!(
            "keyboard: committed text of an app-owned window needs it in the foreground; skipped"
        );
    } else {
        // A character without a key (as the emoji panel or an IME commits
        // it).
        let before = reports_text(reports);
        typist.commit('\u{05D0}'); // א
        let want = format!("{before}א");
        reports.wait("committed character", Duration::from_secs(10), |l| {
            (text_of(l)? == want).then_some(())
        });
        println!("keyboard: a committed character arrived as text");
        // Keys and committed characters interleaved without pauses: they
        // take two paths (the window's channel, the editor's input
        // connection) and still arrive in the order they were typed.
        // Driven, the keys are spaces: the same character in every layout
        // the app's window may report.
        let (a, b) = if typist.driven {
            (
                (0x20, 0x39, keycode::SPACE, ' '),
                (0x20, 0x39, keycode::SPACE, ' '),
            )
        } else {
            ((0x58, 0x2D, keycode::X, 'x'), (0x59, 0x15, keycode::Y, 'y'))
        };
        let before = reports_text(reports);
        for _ in 0..3 {
            typist.key(a.0, a.1, a.2, false);
            typist.commit('\u{05D1}'); // ב
            typist.key(b.0, b.1, b.2, false);
        }
        let want = format!("{before}{}", format!("{}ב{}", a.3, b.3).repeat(3));
        let got = reports.wait("interleaved typing", Duration::from_secs(10), |l| {
            text_of(l).filter(|t| t.chars().count() >= want.chars().count())
        });
        assert_eq!(
            got, want,
            "keys and committed characters in the typed order"
        );
        println!("keyboard: keys and committed characters arrived in the typed order");
    }
    eprintln!(
        "keyboard: IME composition needs an IME (for example Japanese) installed and active; not driven by this test"
    );
    shot(&supervisor, window, &root, "3-typed");
    // This process's layout back to what it was.
    ime::activate_for_process(users);

    // --- 3. Mouse and touch ---------------------------------------------------
    // The background driver's click and tap, in the app's pixels; real
    // pointer input with ANDRUNA_TEST_DESKTOP_INPUT=1 only.
    reports.skip_all();
    let (tx, ty) = (target.2 / 2, target.3 / 2);
    let clicked = if desktop_input {
        let (cx, cy) = screen_of(target.0 + tx, target.1 + ty);
        inject::mouse_click(cx, cy).map_err(|e| format!("SendInput refused ({e})"))
    } else {
        typist.drive(Gesture::Click {
            at: Point::app((target.0 + tx) as f32, (target.1 + ty) as f32),
            secondary: false,
        });
        Ok(())
    };
    match clicked {
        Err(e) => eprintln!("mouse: {e}; skipped"),
        Ok(()) => {
            let down = reports.wait("mouse down in the target", Duration::from_secs(10), |l| {
                nums(l, "touch ").filter(|v| v[0] == 0)
            });
            assert!(
                (down[1] - tx).abs() <= 2 && (down[2] - ty).abs() <= 2,
                "mouse down at {:?} in the target, want ({tx}, {ty})",
                &down[1..3]
            );
            assert_eq!(down[3], TOOL_MOUSE, "tool type");
            reports.wait("onClick (mouse)", Duration::from_secs(10), |l| {
                (l == "click").then_some(())
            });
            println!(
                "mouse: down at ({}, {}) in the target, onClick",
                down[1], down[2]
            );
        }
    }
    let (px, py) = (target.2 / 4, target.3 / 4);
    // The synthetic touch screen stays until the tap is reported.
    let mut _screen = None;
    let tapped = if desktop_input {
        let (sx, sy) = screen_of(target.0 + px, target.1 + py);
        match inject::Touch::new(1) {
            Err(e) => Err(format!("no synthetic touch screen ({e})")),
            Ok(t) => {
                let r = t
                    .frame(&[(1, sx, sy, inject::Phase::Down)])
                    .and_then(|_| t.frame(&[(1, sx, sy, inject::Phase::Up)]))
                    .map_err(|e| format!("injection refused ({e})"));
                _screen = Some(t);
                r
            }
        }
    } else {
        typist.drive(Gesture::Tap {
            at: Point::app((target.0 + px) as f32, (target.1 + py) as f32),
            hold: Duration::ZERO,
        });
        Ok(())
    };
    match tapped {
        Err(e) => eprintln!("touch: {e}; skipped"),
        Ok(()) => {
            let down = reports.wait("touch down in the target", Duration::from_secs(10), |l| {
                nums(l, "touch ").filter(|v| v[0] == 0)
            });
            assert!(
                (down[1] - px).abs() <= 2 && (down[2] - py).abs() <= 2,
                "touch down at {:?}, want ({px}, {py})",
                &down[1..3]
            );
            assert_eq!(down[3], TOOL_FINGER, "tool type");
            reports.wait("onClick (touch)", Duration::from_secs(10), |l| {
                (l == "click").then_some(())
            });
            println!(
                "touch: down at ({}, {}) in the target, onClick",
                down[1], down[2]
            );
        }
    }

    // --- 4. Paste -----------------------------------------------------------------
    // sysd gives the clipboard to the app whose window is in the foreground
    // only (ADR 0073); Android's focus given by the test rightly does not
    // count.
    if supervisor.focused_package().as_deref() != Some(PACKAGE) {
        eprintln!(
            "paste: the clipboard is the foreground app's only and the task window is not in the foreground; skipped"
        );
        return;
    }
    if !common::may_use_the_clipboard() {
        return;
    }
    {
        let clip = "פסטה paste";
        let saved = powershell("Get-Clipboard -Raw");
        powershell(&format!("Set-Clipboard -Value '{clip}'"));
        let before = reports_text(reports);
        reports.skip_all();
        typist.key(0x56, 0x2F, keycode::V, true); // Ctrl+V
        let want = format!("{before}{clip}");
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reports.wait("pasted text", Duration::from_secs(10), |l| {
                (text_of(l)? == want).then_some(())
            })
        }));
        powershell(&format!(
            "Set-Clipboard -Value '{}'",
            saved.replace('\'', "''")
        ));
        r.expect("paste");
        println!("paste: the clipboard's text arrived in the EditText");
        shot(&supervisor, window, &root, "4-pasted");
    }
}

#[test]
#[ignore = "resizing a running activity is p3-window-features' (the system server does not deliver the task-config sysd sends); run with --ignored once it is merged"]
fn resize_reconfigures_relayouts_and_redraws_the_activity() {
    let Some(mut r) = start("resize") else {
        return;
    };
    let (supervisor, window, hwnd, root) = (r.supervisor.clone(), r.window, r.hwnd, r.root.clone());
    let reports = &mut r.reports;
    let (w0, h0) = r.size;
    // --- 1. Resize -------------------------------------------------------------
    reports.skip_all();
    let before = win::window_rect(hwnd);
    let client_before = win::client_size(hwnd);
    let t = Instant::now();
    win::set_window_rect(
        hwnd,
        Rect::new(
            before.left,
            before.top,
            before.right + 200,
            before.bottom + 150,
        ),
    );
    let client_after = win::client_size(hwnd);
    let layout_of = || supervisor.windows().task_state(PACKAGE).and_then(|s| s.0);
    let end = Instant::now() + Duration::from_secs(5);
    while layout_of().is_some_and(|l| l.content.width() < client_after.width - 2)
        && Instant::now() < end
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    eprintln!(
        "resize: client {client_before:?} -> {client_after:?}, compositor content {:?}",
        layout_of().map(|l| l.content)
    );
    let (dw, dh) = (
        client_after.width - client_before.width,
        client_after.height - client_before.height,
    );
    assert!(
        dw > 0 && dh > 0,
        "the window did not grow: {client_before:?} -> {client_after:?}"
    );
    let cfg = reports.wait("onConfigurationChanged", Duration::from_secs(20), |l| {
        nums(l, "config ")
    });
    let (w1, h1) = reports.wait("layout at the new size", Duration::from_secs(20), |l| {
        nums(l, "layout ")
            .map(|v| (v[0], v[1]))
            .filter(|&(w, h)| (w, h) != (w0, h0))
    });
    let (sw, sh) = layout_scale(&supervisor);
    assert_eq!(
        ((w1 - w0) as f32 * sw).round() as i32,
        dw,
        "the layout grew with the window ({w0}x{h0} -> {w1}x{h1}, client {dw}x{dh})"
    );
    assert_eq!(((h1 - h0) as f32 * sh).round() as i32, dh);
    reports.wait("draw at the new size", Duration::from_secs(20), |l| {
        nums(l, "draw ").filter(|v| (v[0], v[1]) == (w1, h1))
    });
    // The compositor shows a frame of the new size, the app's background at
    // its new right edge.
    let end = Instant::now() + Duration::from_secs(10);
    let img = loop {
        let img = supervisor.windows().screenshot(window).expect("screenshot");
        let ok = img.width as i32 >= client_after.width - 2
            && near(rgb(&img, img.width - 4, img.height / 2), BACKGROUND, 16);
        if ok || Instant::now() > end {
            break img;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        near(rgb(&img, img.width - 4, img.height / 2), BACKGROUND, 16),
        "the new edge is not the app's background: {:?}",
        rgb(&img, img.width - 4, img.height / 2)
    );
    write_png(&root.join("2-resized.png"), &img);
    println!(
        "resize: +{dw}x{dh} px, configuration {cfg:?} and layout {w1}x{h1} {:.0} ms after SetWindowPos",
        t.elapsed().as_secs_f64() * 1e3
    );
}

/// The content scale of the package's task window (1.0 unless letterboxed
/// with size compatibility).
fn layout_scale(supervisor: &Supervisor) -> (f32, f32) {
    let s = supervisor
        .windows()
        .task_state(PACKAGE)
        .and_then(|s| s.0)
        .map_or(1.0, |l| l.scale);
    (s, s)
}

/// The target's last reported position and size, in the window, px.
fn reports_target(r: &Reports) -> (i32, i32, i32, i32) {
    let v = r
        .all()
        .iter()
        .rev()
        .find_map(|l| nums(l, "target "))
        .expect("a target report");
    (v[0], v[1], v[2], v[3])
}

/// The EditText's last reported text.
fn reports_text(r: &Reports) -> String {
    r.all()
        .iter()
        .rev()
        .find_map(|l| text_of(l))
        .unwrap_or_default()
}

fn powershell(cmd: &str) -> String {
    let out = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; {cmd}"),
        ])
        .output()
        .expect("powershell");
    String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_string()
}

/// The arrow keys as a touch joystick (ADR 0228), on the production path
/// to the activity: the manager's setting turns it on for the app, the
/// stick center the user chose is applied to the open window when the
/// settings file changes, and the arrow keys reach the target's
/// `onTouchEvent` as a finger (down at the center, moved by the radius,
/// up), with a mouse click while steering as `ACTION_POINTER_DOWN` and
/// `ACTION_POINTER_UP` of the same gesture. The keys come from the
/// background driver (ADR 0164), through the same key path as Windows'
/// keys, so the test needs no unlocked desktop of its own.
#[test]
fn arrow_keys_steer_a_touch_joystick_in_the_activity() {
    let settings = format!("joystick.{PACKAGE}=arrows\n");
    let Some(mut r) = start_with("joystick", Some(&settings)) else {
        return;
    };
    let typist = Typist::new(&r);
    typist.focus();
    let (tx, ty, tw, th) = reports_target(&r.reports);
    let bounds = r
        .supervisor
        .windows()
        .task_state(PACKAGE)
        .and_then(|s| s.0)
        .expect("layout")
        .config
        .window
        .bounds
        .size();
    let (width, height) = (bounds.width as f32, bounds.height as f32);
    // The stick's center: the middle of the target, as "Set stick
    // position" would save it; the manager's file is written again, so
    // sysd applies it to the open window.
    let (cx, cy) = (tx + tw / 2, ty + th / 2);
    let system = r.root.join("system");
    std::fs::create_dir_all(system.join("joystick")).unwrap();
    std::fs::write(
        system.join("joystick").join(format!("{PACKAGE}.txt")),
        format!("x={}\ny={}\n", cx as f32 / width, cy as f32 / height),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    std::fs::write(system.join("window-settings.txt"), &settings).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    r.reports.skip_all();

    let radius = (0.12 * width.min(height)).round() as i32;
    let touch = |l: &str| nums(l, "touch ").filter(|v| v.len() == 4);
    let near = |a: i32, b: i32| (a - b).abs() <= 3;
    typist.drive(Gesture::KeyChange {
        code: keycode::DPAD_RIGHT,
        down: true,
    });
    let down = r
        .reports
        .wait("the stick's down", Duration::from_secs(10), touch);
    assert_eq!(down[0], 0, "ACTION_DOWN first: {down:?}");
    assert_eq!(down[3], TOOL_FINGER, "a finger: {down:?}");
    assert!(
        near(down[1], tw / 2) && near(down[2], th / 2),
        "down at the stick's center ({}, {}): {down:?}",
        tw / 2,
        th / 2
    );
    let moved = r
        .reports
        .wait("the stick's move", Duration::from_secs(10), |l| {
            touch(l).filter(|v| v[0] == 2)
        });
    assert!(
        near(moved[1], tw / 2 + radius) && near(moved[2], th / 2),
        "moved right by the radius {radius}: {moved:?}"
    );

    // A click on the target while steering: a second finger.
    typist.drive(Gesture::Click {
        at: Point::app((tx + 10) as f32, (ty + 10) as f32),
        secondary: false,
    });
    let pointer_down = r
        .reports
        .wait("ACTION_POINTER_DOWN", Duration::from_secs(10), |l| {
            touch(l).filter(|v| v[0] == 5)
        });
    // Pointer 0 is still the stick's finger.
    assert!(near(pointer_down[1], tw / 2 + radius), "{pointer_down:?}");
    r.reports
        .wait("ACTION_POINTER_UP", Duration::from_secs(10), |l| {
            touch(l).filter(|v| v[0] == 6)
        });

    typist.drive(Gesture::KeyChange {
        code: keycode::DPAD_RIGHT,
        down: false,
    });
    let up = r
        .reports
        .wait("the stick's up", Duration::from_secs(10), |l| {
            touch(l).filter(|v| v[0] == 1)
        });
    assert!(near(up[1], tw / 2 + radius), "{up:?}");
    shot(&r.supervisor, r.window, &r.root, "2-joystick");
}
