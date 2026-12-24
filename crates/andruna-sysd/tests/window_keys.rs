//! Keys reach an activity without a text editor, in the task window of the
//! default owner (the app's own process, ADR 0172).
//!
//! `tests/key-app/keys.apk` (`org.andruna.keys`) has a GLSurfaceView that
//! draws all the time, as a game does, a plain View and a dialog, and
//! reports every key and every focus change in its log. It also asks what
//! libraries and games ask about the input devices and the input methods.
//! The test checks these answers (andruna_inputd gives them, ADR 0054), and
//! that the focus the window got while the app was still starting reaches
//! the activity, that keys reach the GLSurfaceView, the plain View and the
//! dialog (each only while it has the focus), and that they arrive again
//! after the window lost the focus and got it back. The NativeActivity of
//! `tests/native-app` (its input queue read by native code) gets its keys
//! the same way.
//!
//! The app's own window must also drop keys that another process posts to
//! it (the input guard, ADR 0172).
//!
//! Keys and focus come from `common::keyboard`: the background driver, or
//! real input with `ANDRUNA_TEST_DESKTOP_INPUT=1`, as CI runs it. Needs
//! what tests/window_activity.rs needs.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::sys::inject;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::wm::WindowOwner;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

use common::keyboard::Keyboard;

const WAIT: Duration = Duration::from_secs(20);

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

/// The tests share the desktop and the process's log: one at a time.
static ONE: Mutex<()> = Mutex::new(());
static LOG: OnceLock<PathBuf> = OnceLock::new();

/// An app's report lines from sysd's log.
struct Reports {
    log: PathBuf,
    package: &'static str,
    /// What a report starts with, after the log's tag.
    prefix: &'static str,
    /// The reports already taken.
    seen: usize,
}

impl Reports {
    fn all(&self) -> Vec<String> {
        let log = std::fs::read(&self.log).unwrap_or_default();
        String::from_utf8_lossy(&log)
            .lines()
            .filter(|l| l.contains(&format!("event=app_output package={} ", self.package)))
            .filter_map(|l| {
                let (_, v) = l.split_once(&format!("): {}", self.prefix))?;
                Some(v.trim_end().trim_end_matches('"').to_string())
            })
            .collect()
    }

    /// Waits for `want` after the reports already taken, takes the reports
    /// up to it and returns the ones before it.
    fn wait(&mut self, want: &str, timeout: Duration) -> Vec<String> {
        let end = Instant::now() + timeout;
        loop {
            let all = self.all();
            let new = &all[self.seen.min(all.len())..];
            if let Some(i) = new.iter().position(|l| l == want) {
                let before = new[..i].to_vec();
                self.seen += i + 1;
                return before;
            }
            assert!(
                Instant::now() < end,
                "no report `{want}` within {timeout:?}; all reports: {all:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Installs `apk` (from tests/), starts it (`activity`, or its launcher
/// activity) and runs `check`.
fn with_app(
    apk: &str,
    package: &'static str,
    activity: Option<&str>,
    prefix: &'static str,
    check: impl FnOnce(&mut Keyboard, &mut Reports, WindowOwner),
) {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = system_root();
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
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
        return;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "andruna-sysd-keys-{package}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // The process has one log, in the first test's directory.
    let log = LOG
        .get_or_init(|| {
            let _ = andruna_sysd::log::init(&root, "sysd");
            root.join("sysd.log")
        })
        .clone();
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let Some(mut config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);
    if let Ok(d) = std::env::var("ANDRUNA_GLES_DEVICE") {
        config.environment.push(format!("ANDRUNA_GLES_DEVICE={d}"));
    }

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.keys.{package}.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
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
        vec!["servicemanager.ready=true".into()],
    ));
    let owner = supervisor.windows().window_owner();
    println!("window owner: {owner:?}");

    let apk = common::repo().join("tests").join(apk);
    store.install(&[apk]).expect("install");
    match activity {
        Some(a) => supervisor.start_activity(package, a),
        None => supervisor.start(package),
    }
    .expect("start");
    let window = supervisor
        .windows()
        .window_of(package)
        .expect("a task window");
    let mut keyboard = Keyboard::new(&supervisor, window);
    let mut reports = Reports {
        log,
        package,
        prefix,
        seen: 0,
    };
    check(&mut keyboard, &mut reports, owner);
    for l in reports.all() {
        println!("  {l}");
    }

    supervisor.shutdown();
    drop(inputd);
    drop(sm);
}

#[test]
fn keys_reach_an_activity_without_an_editor() {
    with_app(
        r"key-app\keys.apk",
        "org.andruna.keys",
        None,
        "keys: ",
        check_views,
    );
}

/// Started by itself: the app's MainActivity needs a Wi-Fi adapter
/// (tests/native_app.rs).
#[test]
fn keys_reach_a_native_activity() {
    with_app(
        r"native-app\native.apk",
        "org.andruna.nativeapp",
        Some("android.app.NativeActivity"),
        "native-activity: ",
        |keyboard, reports, _| {
            keyboard.focus();
            reports.wait("focus 1", Duration::from_secs(180));
            keyboard.press(keycode::A);
            reports.wait("key 29 down (1)", WAIT);
            keyboard.unfocus();
            reports.wait("focus 0", WAIT);
            keyboard.focus();
            reports.wait("focus 1", WAIT);
            keyboard.press(keycode::B);
            reports.wait("key 30 down (2)", WAIT);
        },
    );
}

/// What the app was told about the input devices and input methods before
/// it showed anything: an answer to each question, never an exception.
fn check_input_answers(reports: &Reports) {
    let all = reports.all();
    for line in [
        "back-key true",
        // Back, Enter and a game controller's A.
        "keyboard [true, true, false] Q=45 vibrators=0 lights=0",
        "mouse [false, false, false] Q=0 vibrators=0 lights=0",
        // Text comes from the Windows input method (ADR 0054).
        "input-methods 0 enabled 0 subtypes 0 current null last null pen false",
        "picker asked",
        "own-key sent",
    ] {
        assert!(all.iter().any(|l| l == line), "{line:?} missing in {all:?}");
    }
}

fn check_views(keyboard: &mut Keyboard, reports: &mut Reports, owner: WindowOwner) {
    // The window gets the focus once: by the driver before the activity has
    // its window, by Windows when the window first shows. The activity
    // hears of it all the same.
    keyboard.focus();
    assert!(
        keyboard.is_real() || !reports.all().iter().any(|l| l == "resumed"),
        "the window got the focus only after the activity resumed"
    );
    reports.wait("window-focus 1", Duration::from_secs(180));
    if !reports.all().iter().any(|l| l == "drawn") {
        reports.wait("drawn", Duration::from_secs(60));
    }
    check_input_answers(reports);

    // A GLSurfaceView, then a plain View.
    keyboard.press(keycode::A);
    reports.wait("gl 29", WAIT);
    keyboard.press(keycode::V);
    reports.wait("gl 50", WAIT);
    keyboard.press(keycode::A);
    let before = reports.wait("view 29", WAIT);
    assert_eq!(before, Vec::<String>::new(), "the key reached one view");

    // A dialog is a window of its own: keys go to it while it is open,
    // then to the activity again.
    keyboard.press(keycode::D);
    reports.wait("view 32", WAIT);
    reports.wait("dialog-focus 1", WAIT);
    keyboard.press(keycode::A);
    let before = reports.wait("dialog 29", WAIT);
    assert!(
        !before.iter().any(|l| l.starts_with("view ")),
        "the key reached the activity behind the dialog: {before:?}"
    );
    keyboard.press(keycode::X);
    reports.wait("dialog 52", WAIT);
    reports.wait("window-focus 1", WAIT);
    keyboard.press(keycode::A);
    reports.wait("view 29", WAIT);

    // The window loses the focus and gets it back.
    keyboard.unfocus();
    reports.wait("window-focus 0", WAIT);
    keyboard.focus();
    reports.wait("window-focus 1", WAIT);

    // Another process posts a key to the window (this one; 'B', scan code
    // 0x30): the app's own window drops it, sysd's has no guard.
    const WM_KEYDOWN: u32 = 0x100;
    const WM_KEYUP: u32 = 0x101;
    if owner == WindowOwner::App {
        let h = keyboard.hwnd();
        inject::post(h, WM_KEYDOWN, 0x42, inject::key_lparam(0x30, true)).unwrap();
        inject::post(h, WM_KEYUP, 0x42, inject::key_lparam(0x30, false)).unwrap();
        std::thread::sleep(Duration::from_millis(500));
    }
    keyboard.press(keycode::A);
    let before = reports.wait("view 29", WAIT);
    assert!(
        !before.iter().any(|l| l == "view 30"),
        "a posted key reached the app: {before:?}"
    );
}
