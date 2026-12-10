//! Back, finishing activities and the root activity in a real task window
//! (docs/plan/activity-process-model.md, stage 1), through the production
//! path: sysd starts the app, whose activities leave Back to Android's
//! default, and the test presses keys with the background driver (ADR
//! 0164), never through Windows' input.
//!
//! `tests/tasks-app/tasks.apk` (`org.andruna.tasks`): a splash that starts
//! the home screen and finishes, a detail screen with a result, a login
//! screen in the middle of the stack that finishes, and a started service.
//! The app reports its callbacks ("tasks: home#2 resume"), which sysd logs.
//!
//! Both window owners (ADR 0172) run the same steps.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::compositor::WindowId;
use andruna_compositor::drive::Gesture;
use andruna_compositor::sys::win;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.tasks";
const HOME: &str = "org.andruna.tasks.HomeActivity";
/// How long an ordinary step may take.
const STEP: Duration = Duration::from_secs(20);
/// How long a window may stay open after its last activity finished.
const CLOSE_LIMIT: Duration = Duration::from_secs(1);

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

/// sysd's log is set up once per process, in the data root of the first
/// test; the tests run one at a time and skip the lines of earlier ones.
static SYSD_LOG: OnceLock<PathBuf> = OnceLock::new();
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

struct Env {
    log: PathBuf,
    base: usize,
    /// App reports already looked at.
    seen: usize,
    supervisor: Arc<Supervisor>,
    _inputd: Option<Arc<InputServices>>,
    _sm: KillOnDrop,
    _binder: Binder,
    _turn: MutexGuard<'static, ()>,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.supervisor.shutdown();
    }
}

fn setup(owner: &str) -> Option<Env> {
    let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (art, _) = common::guest()?;
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        framework_missing(&format!("the framework is not staged: {e}"));
        return None;
    }
    let app = common::app_exe()?;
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
    // Inside the build tree, never outside the repository.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-tasks-{owner}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("system")).unwrap();
    std::fs::write(
        root.join("system").join("window-settings.txt"),
        format!("window_owner={owner}\n"),
    )
    .unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = SYSD_LOG.get_or_init(|| root.join("sysd.log")).clone();
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let config = common::host_config(&root, &art, true)?;
    common::stage_graphics(&system, &config.exe);
    win::init_thread();

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.tasks-{owner}.{}",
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
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\tasks-app\tasks.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    let base = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .count();
    Some(Env {
        log,
        base,
        seen: 0,
        supervisor,
        _inputd: inputd,
        _sm: sm,
        _binder: binder,
        _turn: turn,
    })
}

impl Env {
    fn log_lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .skip(self.base)
            .map(str::to_string)
            .collect()
    }

    /// The app's reports so far.
    fn reports(&self) -> Vec<String> {
        self.log_lines()
            .iter()
            .filter(|l| l.contains("event=app_output"))
            .filter_map(|l| {
                let i = l.find("): tasks: ")? + "): tasks: ".len();
                Some(l[i..].trim_end_matches('"').to_string())
            })
            .collect()
    }

    /// Waits for the next report of an activity of `class` ("home") that
    /// says `what`; reports up to it count as seen. Returns the instance
    /// ("home#2").
    fn wait(&mut self, class: &str, what: &str) -> String {
        let end = Instant::now() + STEP;
        loop {
            let all = self.reports();
            for (i, l) in all.iter().enumerate().skip(self.seen) {
                if let Some((name, said)) = l.split_once(' ')
                    && name.starts_with(&format!("{class}#"))
                    && said == what
                {
                    self.seen = i + 1;
                    return name.to_string();
                }
            }
            assert!(
                Instant::now() < end,
                "no `{class} {what}` within {STEP:?}; reports after the last match: {:?}",
                &all[self.seen.min(all.len())..]
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Starts the package (or `activity`) and waits for `class`'s window
    /// focus, so that keys reach it.
    fn open(&mut self, activity: Option<&str>, class: &str) -> (WindowId, u32, String) {
        let s = self.supervisor.clone();
        let (pid, _) = match activity {
            Some(a) => s.start_activity(PACKAGE, a),
            None => s.start(PACKAGE),
        }
        .expect("start");
        let window = s.windows().window_of(PACKAGE).expect("a task window");
        s.wait_resumed(PACKAGE, Duration::from_secs(180))
            .expect("the activity resumed");
        s.windows()
            .first_frame(window, Duration::from_secs(60))
            .expect("the first frame");
        let name = self.wait(class, "resume");
        self.focus(window);
        (window, pid, name)
    }

    /// Android's window focus, without Windows' (ADR 0164).
    fn focus(&self, window: WindowId) {
        self.supervisor
            .windows()
            .drive(window, &Gesture::Focus(true))
            .expect("focus");
    }

    fn key(&self, window: WindowId, code: i32) {
        self.press(window, code).expect("key");
    }

    /// A key that ends the app's last activity: the window may be gone
    /// before the key is up.
    fn last_key(&self, window: WindowId, code: i32) {
        if let Err(e) = self.press(window, code) {
            eprintln!("the window closed during the key: {e}");
        }
    }

    fn press(&self, window: WindowId, code: i32) -> std::io::Result<()> {
        self.supervisor
            .windows()
            .wait_idle(window, Duration::from_millis(150), STEP)
            .expect("the window is idle");
        self.supervisor
            .windows()
            .drive(
                window,
                &Gesture::Key {
                    code,
                    modifiers: vec![],
                },
            )
    }

    /// Waits for the window to go after the last activity finished;
    /// `class` is that activity.
    fn closes(&mut self, window: WindowId, class: &str) {
        self.wait(class, "destroy finishing=true");
        assert!(
            self.supervisor.windows().wait_closed(window, CLOSE_LIMIT),
            "the window is still open {CLOSE_LIMIT:?} after its last activity was destroyed"
        );
    }

    /// Whether `window` becomes minimized (or not) in time.
    fn minimized(&self, window: WindowId, want: bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let h = self
                .supervisor
                .windows()
                .native_window(window)
                .expect("the window exists");
            if win::is_minimized(win::Hwnd(h)) == want {
                return true;
            }
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Restores a minimized window as the taskbar does, but without
    /// activating it: someone may be using the PC.
    fn restore(&self, window: WindowId) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindowAsync};
        let h = self
            .supervisor
            .windows()
            .native_window(window)
            .expect("the window exists");
        // SAFETY: shows a window by handle; a stale handle only fails.
        let _ = unsafe { ShowWindowAsync(HWND(h as *mut _), SW_SHOWNOACTIVATE) };
        assert!(self.minimized(window, false), "the window is restored");
        self.focus(window);
    }

    fn assert_healthy(&self) {
        let mut emptied = std::collections::HashSet::new();
        for l in self.log_lines() {
            if l.contains("event=task_empty ") {
                let pid = l.rsplit("pid=").next().unwrap_or_default().to_string();
                assert!(emptied.insert(pid), "a window given up twice: {l}");
            }
            assert!(!l.contains("event=app_crashed"), "a crash: {l}");
            for m in [
                "onBackPressed",
                "getTaskForActivity",
                "moveActivityTaskToBack",
                "finishActivityAffinity",
            ] {
                assert!(
                    !l.contains(&format!("activity_task.client.{m}")),
                    "{m} is counted as missing: {l}"
                );
            }
        }
    }
}

/// Every step of stage 1 in one run: starting the framework takes most of
/// the time.
fn back_and_finish(owner: &str) {
    let Some(mut t) = setup(owner) else {
        return;
    };

    // A launcher activity that stays: the root of its task.
    let (w, pid, home) = t.open(Some(HOME), "home");
    t.key(w, keycode::R);
    t.wait("home", "root true task true");

    // Back from a second activity, which left Back to Android: the first
    // one resumes with the result, the same instance.
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    t.key(w, keycode::R);
    t.wait("detail", "root false task true");
    t.key(w, keycode::BACK);
    assert_eq!(t.wait("home", "result 5 7 detail"), home);
    assert_eq!(t.wait("home", "resume"), home);

    // A screen in the middle that finishes: Back goes to the one below it.
    t.key(w, keycode::L);
    t.wait("detail", "resume");
    t.key(w, keycode::BACK);
    t.wait("detail", "pause");
    assert_eq!(t.wait("home", "resume"), home);

    // moveTaskToBack(false) works from the root only, (true) from any.
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    t.key(w, keycode::B);
    t.wait("detail", "moved false");
    t.key(w, keycode::M);
    t.wait("detail", "moved true");
    assert!(t.minimized(w, true), "moveTaskToBack minimizes the window");
    t.restore(w);
    t.key(w, keycode::BACK);
    assert_eq!(t.wait("home", "resume"), home);

    // Back at the launcher's root: the window is minimized, the activity
    // stays, and a restore shows the same one.
    t.key(w, keycode::BACK);
    assert!(
        t.minimized(w, true),
        "Back at the root minimizes the window"
    );
    t.restore(w);
    t.key(w, keycode::R);
    assert_eq!(t.wait("home", "root true task true"), home);
    assert_eq!(t.supervisor.host_pid(PACKAGE), Some(pid));

    // An activity that finishes and then starts the next: the new one is
    // the root, in the same window.
    t.key(w, keycode::N);
    assert_eq!(t.wait("home", "destroy finishing=true"), home);
    let next = t.wait("home", "resume");
    assert_ne!(next, home);
    t.key(w, keycode::R);
    assert_eq!(t.wait("home", "root true task true"), next);

    // finishAffinity: the whole stack goes, and the window with it. The
    // started service keeps the process and goes on counting.
    t.key(w, keycode::S);
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    t.last_key(w, keycode::A);
    let end = Instant::now() + STEP;
    while t
        .reports()
        .iter()
        .skip(t.seen)
        .filter(|l| l.ends_with(" destroy finishing=true"))
        .count()
        < 2
    {
        assert!(Instant::now() < end, "both activities are destroyed");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        t.supervisor.windows().wait_closed(w, CLOSE_LIMIT),
        "the window closes after finishAffinity"
    );
    let ticks = |t: &Env| {
        t.reports()
            .iter()
            .filter(|l| l.starts_with("tick "))
            .count()
    };
    let before = ticks(&t);
    let end = Instant::now() + STEP;
    while ticks(&t) < before + 3 {
        assert!(
            Instant::now() < end,
            "the service goes on after the window closed"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(t.supervisor.host_pid(PACKAGE), Some(pid));
    assert!(t.supervisor.runs_in_background(PACKAGE));

    // Opening the app again: a window, the splash, the home screen. The
    // splash finished, so the home screen is the root; Back there finishes
    // it, as on Android, where only the task's first activity goes to the
    // back.
    let (w, pid, _) = t.open(None, "home");
    t.key(w, keycode::R);
    t.wait("home", "root true task true");
    t.last_key(w, keycode::BACK);
    t.closes(w, "home");
    assert_eq!(
        t.supervisor.host_pid(PACKAGE),
        Some(pid),
        "the process outlives its window"
    );

    // finishAndRemoveTask at the root, and finish of the only activity.
    for code in [keycode::T, keycode::F] {
        let (w, _, _) = t.open(Some(HOME), "home");
        t.last_key(w, code);
        t.closes(w, "home");
    }

    // A process that dies takes its activities along: the next start has
    // a task of its own.
    let (w, pid, _) = t.open(Some(HOME), "home");
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    t.supervisor.stop(PACKAGE).expect("stop");
    assert!(t.supervisor.wait_exit(PACKAGE, pid, STEP).is_some());
    let (w, pid, _) = t.open(Some(HOME), "home");
    t.key(w, keycode::R);
    t.wait("home", "root true task true");
    t.last_key(w, keycode::F);
    t.closes(w, "home");

    // Without a window and without work the process ends after its idle
    // time, as any background process does.
    assert!(
        t.supervisor
            .wait_exit(PACKAGE, pid, Duration::from_secs(60))
            .is_some(),
        "the idle process ends"
    );
    t.assert_healthy();
}

#[test]
fn back_and_finish_in_an_app_owned_window() {
    back_and_finish("app");
}

#[test]
fn back_and_finish_in_a_sysd_window() {
    back_and_finish("sysd");
}
