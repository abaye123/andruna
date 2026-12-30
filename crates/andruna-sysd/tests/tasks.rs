//! Back, finishing activities and the root activity in a real task window
//! (docs/plan/activity-process-model.md, stage 1), through the production
//! path: sysd starts the app, whose activities leave Back to Android's
//! default, and the test presses keys with the background driver (ADR
//! 0164), never through Windows' input.
//!
//! `tests/tasks-app/tasks.apk` (`org.andruna.tasks`): a splash that starts
//! the home screen and finishes, a detail screen with a result, a login
//! screen in the middle of the stack that finishes, a detail screen whose
//! Up goes to the home screen (`parentActivityName`), a started service,
//! and the device's home screen, which moves the task to the back (ADR 0233).
//! The app reports its callbacks ("tasks: home#2 resume"), which sysd logs.
//!
//! And stage 2, the states that follow the window: stopped when it is
//! minimized or covered, paused below a translucent screen and for Windows'
//! own handler, a new instance from the saved state, a window that changes
//! while an activity starts, and closing in order.
//!
//! And stage 3, one way to start an activity: a click on a notification
//! with the app running, minimized and closed, opening the running app, a
//! screen of another app (`tests/tasks-app/other.apk`) with its result, and
//! the starts that are refused.
//!
//! And stage 4, the chooser: sharing a word and an image with the other
//! app, where both apps take them, with the dialog answered as the manager
//! answers it; "Always"; and closing the dialog. And Windows' share sheet
//! (ADR 0229) beside and without them, up to the sheet itself: a stand-in
//! here notes what sysd would show and answers, as nobody is at the PC.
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
use andruna_ipc::{ChooserDialog, DialogBody, choice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::share::{Content, Outcome, Sheet};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.tasks";
const HOME: &str = "org.andruna.tasks.HomeActivity";
/// The second app, whose screens the first one opens.
const OTHER: &str = "org.andruna.other";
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

/// sysd's whole log: all tests write one, which is longer than a file of it,
/// so the rotated files (`sysd.1.log` is the newest) come first.
fn read_log(log: &Path) -> String {
    let rotated = || {
        (1..)
            .map(|n| log.with_file_name(format!("sysd.{n}.log")))
            .take_while(|p| p.is_file())
            .collect::<Vec<_>>()
    };
    loop {
        let files = rotated();
        let newest = files.first().and_then(|p| std::fs::read(p).ok());
        let mut all = String::new();
        for f in files.iter().rev().map(PathBuf::as_path).chain([log]) {
            all.push_str(&std::fs::read_to_string(f).unwrap_or_default());
        }
        // Not while a file was rotated in between.
        if rotated() == files && files.first().and_then(|p| std::fs::read(p).ok()) == newest {
            return all;
        }
    }
}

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

fn setup(test: &str, owner: &str) -> Option<Env> {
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
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "andruna-sysd-tasks-{test}-{owner}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("system")).unwrap();
    std::fs::write(
        root.join("system").join("window-settings.txt"),
        format!("window_owner={owner}\n"),
    )
    .unwrap();
    // Set up and noted in one step: another test may do the same now.
    let log = SYSD_LOG
        .get_or_init(|| {
            let _ = andruna_sysd::log::init(&root, "sysd");
            root.join("sysd.log")
        })
        .clone();
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let config = common::host_config(&root, &art, true)?;
    common::stage_graphics(&system, &config.exe);
    win::init_thread();

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.tasks-{test}-{owner}.{}",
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
    for (apk, package) in [("tasks.apk", PACKAGE), ("other.apk", OTHER)] {
        let apk = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(r"..\..\tests\tasks-app")
            .join(apk);
        let report = store.install(&[apk]).expect("install");
        assert_eq!(report.record.package, package);
        store
            .update_runtime(package, |s| {
                s.grant(andruna_pkg::permissions::POST_NOTIFICATIONS, false);
                true
            })
            .expect("allow notifications");
    }
    let base = read_log(&log).lines().count();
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
        read_log(&self.log)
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

    /// Waits until an activity of `class` resumed and its window has the
    /// focus: the finished one above it keeps that until it is destroyed.
    fn back_in(&mut self, class: &str) -> String {
        let name = self.wait(class, "resume");
        self.wait(class, "focus true");
        name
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

    /// The app's process `pid` is kept without a use, and ends when memory
    /// is low.
    fn end_kept(&self, pid: u32) {
        let s = &self.supervisor;
        let end = Instant::now() + STEP;
        while !s.is_cached(PACKAGE) {
            assert!(Instant::now() < end, "the process is not cached");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(s.host_pid(PACKAGE), Some(pid), "another process");
        s.set_low_memory(true, 0);
        let exit = s.wait_exit(PACKAGE, pid, STEP);
        s.set_low_memory(false, 0);
        assert!(exit.is_some(), "the kept process survives low memory");
    }

    /// The user clicks the app's notification, on the path the launcher
    /// takes.
    fn click_notification(&self) -> (u32, bool) {
        self.supervisor
            .click_notification(PACKAGE, 42, "chat", None)
            .expect("click")
    }

    /// Waits for the window of `package` and its first frame.
    fn window(&self, package: &str) -> WindowId {
        let windows = self.supervisor.windows();
        let end = Instant::now() + Duration::from_secs(60);
        let w = loop {
            if let Some(w) = windows.window_of(package) {
                break w;
            }
            assert!(Instant::now() < end, "{package} gets no window");
            std::thread::sleep(Duration::from_millis(20));
        };
        windows
            .first_frame(w, Duration::from_secs(60))
            .expect("the first frame");
        w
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
        self.supervisor.windows().drive(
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

    fn hwnd(&self, window: WindowId) -> win::Hwnd {
        win::Hwnd(
            self.supervisor
                .windows()
                .native_window(window)
                .expect("the window exists"),
        )
    }

    /// Waits until the window's picture stays the same.
    fn idle(&self, window: WindowId) {
        self.supervisor
            .windows()
            .wait_idle(window, Duration::from_millis(500), STEP)
            .expect("the window is idle");
    }

    /// Minimizes a window without activating another one.
    fn minimize(&self, window: WindowId) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, ShowWindowAsync};
        let h = HWND(self.hwnd(window).0 as *mut _);
        // SAFETY: shows a window by handle; a stale handle only fails.
        let _ = unsafe { ShowWindowAsync(h, SW_SHOWMINNOACTIVE) };
        assert!(self.minimized(window, true), "the window is minimized");
    }

    /// The user's click on the window's close button.
    fn click_close(&self, window: WindowId) {
        win::post(self.hwnd(window), 0x0010 /* WM_CLOSE */);
    }

    /// Waits for reports that come in any order, from different apps:
    /// each a class and what it says.
    fn wait_all(&mut self, wanted: &[(&str, &str)]) {
        let end = Instant::now() + STEP;
        loop {
            let all = self.reports();
            let found: Vec<Option<usize>> = wanted
                .iter()
                .map(|(class, what)| {
                    (self.seen..all.len()).find(|i| {
                        all[*i].split_once(' ').is_some_and(|(name, said)| {
                            name.starts_with(&format!("{class}#")) && said == *what
                        })
                    })
                })
                .collect();
            if found.iter().all(Option::is_some) {
                self.seen = found
                    .into_iter()
                    .flatten()
                    .max()
                    .map_or(self.seen, |i| i + 1);
                return;
            }
            assert!(
                Instant::now() < end,
                "{found:?} of {wanted:?} within {STEP:?}; reports: {:?}",
                &all[self.seen..]
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Takes the chooser as the manager does: its id and what it asks.
    fn chooser(&self) -> (u64, ChooserDialog) {
        let dialogs = self.supervisor.dialogs();
        let me = std::process::id();
        let end = Instant::now() + STEP;
        while Instant::now() < end {
            if let Some(c) = dialogs.wait(me, Duration::from_secs(1)).1 {
                assert_eq!(c.package, PACKAGE);
                let DialogBody::Chooser(d) = c.body else {
                    panic!("not a chooser: {c:?}");
                };
                dialogs.shown(me, c.id).unwrap();
                return (c.id, d);
            }
        }
        panic!("no chooser within {STEP:?}; reports: {:?}", self.reports());
    }

    fn choose(&self, id: u64, choice: u16) {
        self.supervisor
            .dialogs()
            .finish(std::process::id(), id, choice)
            .unwrap();
    }

    /// Nobody is asked anything.
    fn no_dialog(&self) {
        let (_, d) = self
            .supervisor
            .dialogs()
            .wait(std::process::id(), Duration::ZERO);
        assert_eq!(d, None);
    }

    /// Presses F in the other app's window, which finishes its screen, and
    /// waits for that window to close.
    fn answer(&self) {
        let other = self.window(OTHER);
        self.focus(other);
        self.last_key(other, keycode::F);
        assert!(self.supervisor.windows().wait_closed(other, STEP));
    }

    /// What instance `name` said from report `from` on, but for the window
    /// focus.
    fn said_by(&self, name: &str, from: usize) -> Vec<String> {
        self.reports()
            .iter()
            .skip(from)
            .filter_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
            .filter(|s| !s.starts_with("focus "))
            .map(str::to_string)
            .collect()
    }

    /// Waits until the last configuration an activity of `class` resumed
    /// with is `want`.
    fn configured(&self, class: &str, from: usize, want: &str) {
        let end = Instant::now() + STEP;
        loop {
            let all = self.reports();
            let last = all
                .iter()
                .skip(from)
                .filter(|l| l.starts_with(&format!("{class}#")))
                .filter_map(|l| l.split_once(" config ").map(|(_, c)| c.to_string()))
                .next_back();
            if last.as_deref() == Some(want) {
                return;
            }
            assert!(
                Instant::now() < end,
                "{class} resumed with {last:?}, not {want}: {:?}",
                &all[from..]
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits a while for `window` not to be the foreground window, and for
    /// sysd to know; one that stays in the foreground is fine too.
    fn leave_foreground(&self, window: WindowId) {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        let h = self.hwnd(window).0;
        let end = Instant::now() + Duration::from_secs(5);
        // SAFETY: the call takes nothing and only reads the desktop's state.
        while unsafe { GetForegroundWindow() }.0 as isize == h && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(500));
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
        // A process gives up each window it had once.
        let mut emptied = std::collections::HashSet::new();
        for l in self.log_lines() {
            if let Some((_, rest)) = l.split_once("event=window_given ")
                && let Some(pid) = rest.split(' ').find_map(|w| w.strip_prefix("pid="))
            {
                emptied.remove(pid);
            }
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
                "navigateUpTo",
                "shouldUpRecreateTask",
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
    let Some(mut t) = setup("back", owner) else {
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
    assert_eq!(t.back_in("home"), home);

    // A screen in the middle that finishes: Back goes to the one below it.
    t.key(w, keycode::L);
    t.wait("detail", "resume");
    t.key(w, keycode::BACK);
    t.wait("detail", "pause");
    assert_eq!(t.back_in("home"), home);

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
    assert_eq!(t.back_in("home"), home);

    // The home screen, which apps that go there on Back ask for (ADR
    // 0233): Windows' desktop, so the task goes to the back and stops, and
    // the app goes on. No activity resolves for it.
    t.key(w, keycode::NUM_4);
    t.wait("home", "home resolves false");
    t.wait("home", "went home");
    assert!(t.minimized(w, true), "the home screen minimizes the window");
    assert_eq!(t.wait("home", "stop"), home);
    t.restore(w);
    assert_eq!(t.wait("home", "restart"), home);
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

    // Up from a screen whose parent (parentActivityName) is below it in
    // its task: it finishes, and a new instance of the parent replaces the
    // old one (standard launch mode), as Task.navigateUpTo does.
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    t.key(w, keycode::NUM_9);
    t.wait("detail", "up recreate false");
    t.wait("detail", "up true");
    let from = t.seen;
    t.wait_all(&[
        ("home", "create"),
        ("home", "destroy finishing=true"),
        ("detail", "destroy finishing=true"),
        ("home", "focus true"),
    ]);
    assert!(
        t.said_by(&next, from)
            .contains(&"destroy finishing=true".to_string()),
        "the old parent finished: {:?}",
        t.said_by(&next, from)
    );
    t.key(w, keycode::R);
    let up = t.wait("home", "root true task true");
    assert_ne!(up, next, "a new instance of the parent");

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
    // Its window does not wait for an activity that is slow to be destroyed,
    // and the process does not count as used for it either.
    t.key(w, keycode::NUM_1);
    t.wait("home", "slow to destroy");
    t.last_key(w, keycode::F);
    t.closes(w, "home");

    // Without a window and without work the process is kept until the PC
    // needs its memory.
    t.end_kept(pid);
    t.assert_healthy();
}

/// Every step of stage 3 in one run.
fn one_start_path(owner: &str) {
    let Some(mut t) = setup("start", owner) else {
        return;
    };
    let (w, pid, home) = t.open(Some(HOME), "home");
    t.key(w, keycode::P);
    t.wait("home", "posted 1");

    // A click with the app running: the content intent's activity, with the
    // intent's extras. Back leaves it for the screen that was open.
    assert_eq!(t.click_notification(), (pid, true));
    let thread = t.wait("thread", "word hello there");
    t.wait("thread", "resume");

    // The same click with that screen on top: the same instance gets the
    // intent.
    t.click_notification();
    assert_eq!(t.wait("thread", "new hello there"), thread);
    assert_eq!(t.wait("thread", "resume"), thread);

    // With the window minimized it also comes back.
    t.idle(w);
    t.minimize(w);
    t.wait("thread", "stop");
    t.click_notification();
    assert_eq!(t.wait("thread", "new hello there"), thread);
    assert_eq!(t.wait("thread", "resume"), thread);
    assert!(t.minimized(w, false), "the click restores the window");
    t.focus(w);

    // Opening the running app shows its task as it is.
    let seen = t.reports().len();
    assert_eq!(t.supervisor.start(PACKAGE).expect("start"), (pid, true));
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        !t.reports()[seen..].iter().any(|l| l.ends_with(" create")),
        "{:?}",
        &t.reports()[seen..]
    );
    t.key(w, keycode::BACK);
    assert_eq!(t.back_in("home"), home);

    // A screen of another app, in its own window, with a result.
    t.key(w, keycode::E);
    t.wait("answer", "asked question by org.andruna.tasks");
    t.wait("answer", "resume");
    let other = t.window(OTHER);
    assert_ne!(other, w);
    t.focus(other);
    t.last_key(other, keycode::F);
    assert_eq!(t.wait("home", "result 6 9 other"), home);
    t.focus(w);

    // The same again, its process now without a window: it gets a new one.
    assert!(t.supervisor.windows().wait_closed(other, CLOSE_LIMIT));
    t.key(w, keycode::E);
    t.wait("answer", "resume");
    let other = t.window(OTHER);
    t.focus(other);
    // Closing that window is an answer too.
    t.click_close(other);
    assert_eq!(t.wait("home", "result 6 0 -"), home);
    t.focus(w);

    // Back to the other app with one of its own addresses: there is nothing
    // to grant, and what the address is the app learns from the system (it
    // may not open the provider).
    assert!(t.supervisor.windows().wait_closed(other, CLOSE_LIMIT));
    t.key(w, keycode::U);
    t.wait("home", "type text/plain");
    t.wait("reader", "reads secret of other");
    t.wait("reader", "resume");
    let other = t.window(OTHER);
    t.focus(other);
    t.last_key(other, keycode::F);
    t.wait("home", "resume");
    t.focus(w);

    // An address the other app may read only with a grant (ADR 0196). Here
    // the grant comes with a second intent for the open screen
    // (onNewIntent). The answer grants one of the other app's.
    assert!(t.supervisor.windows().wait_closed(other, CLOSE_LIMIT));
    t.key(w, keycode::V);
    let reader = t.wait("reader", "reads denied");
    t.wait("reader", "resume");
    let other = t.window(OTHER);
    assert_eq!(t.wait("reader", "new reads lunch of tasks"), reader);
    t.focus(other);
    t.last_key(other, keycode::F);
    assert_eq!(t.wait("home", "result 7 9 other"), home);
    assert_eq!(t.wait("home", "reads reply of other"), home);
    t.focus(w);

    // A screen that is not exported.
    t.key(w, keycode::X);
    t.wait("home", "private refused");

    // An app in the background opens nothing over what the user does.
    assert!(t.supervisor.windows().wait_closed(other, STEP));
    t.key(w, keycode::K);
    assert!(t.minimized(w, true), "the window is minimized");
    t.wait("home", "started behind");
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        t.supervisor.windows().window_of(OTHER).is_none(),
        "a start from the background opened a window"
    );

    // The app closed and its process gone: the notification stays, and a
    // click starts the app with the same intent.
    t.restore(w);
    t.click_close(w);
    t.end_kept(pid);
    t.click_notification();
    t.wait("thread", "word hello there");
    t.wait("thread", "resume");
    let w = t.window(PACKAGE);
    assert_ne!(t.supervisor.host_pid(PACKAGE), Some(pid));
    t.focus(w);
    t.key(w, keycode::R);
    t.wait("thread", "root true task true");

    // The app's own tasks (ActivityManager.AppTask).
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    t.key(w, keycode::I);
    t.wait("detail", "tasks 1 .DetailActivity .ThreadActivity 2 true");
    t.last_key(w, keycode::J);
    assert!(
        t.supervisor.windows().wait_closed(w, STEP),
        "finishAndRemoveTask closes the window"
    );
    t.assert_healthy();
}

/// The number of the other app in the dialog `d`, which offers both apps
/// and, last, Windows' share sheet.
fn the_other(d: &ChooserDialog) -> u16 {
    let mut packages: Vec<&str> = d.targets.iter().map(|t| t.package.as_str()).collect();
    let i = packages.iter().position(|p| *p == OTHER).expect("offered");
    windows_share(d);
    packages.pop();
    packages.sort_unstable();
    assert_eq!(packages, [OTHER, PACKAGE]);
    choice::chooser_target(i as u16)
}

/// The number of Windows' share sheet in `d`, which offers it last.
fn windows_share(d: &ChooserDialog) -> u16 {
    let last = d.targets.last().expect("targets");
    assert_eq!(last.package, "");
    assert_eq!(last.activity, andruna_sysd::share::ACTIVITY);
    choice::chooser_target(d.targets.len() as u16 - 1)
}

/// What was shown: the window, the content, and the files' names and bytes.
type Shown = (isize, Content, Vec<(String, Vec<u8>)>);

/// Windows' share sheet without a person: notes what it is asked to show
/// and answers with the next of `answers`.
#[derive(Clone, Default)]
struct NotedSheet {
    shown: Arc<Mutex<Vec<Shown>>>,
    answers: Arc<Mutex<Vec<Outcome>>>,
}

impl Sheet for NotedSheet {
    fn show(&self, hwnd: isize, content: &Content) -> Result<Outcome, String> {
        let files = content
            .files
            .iter()
            .map(|f| {
                (
                    f.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read(f).expect("a shared file"),
                )
            })
            .collect();
        self.shown
            .lock()
            .unwrap()
            .push((hwnd, content.clone(), files));
        Ok(self.answers.lock().unwrap().remove(0))
    }
}

fn sharing_with_windows(owner: &str) {
    let Some(mut t) = setup("windows-share", owner) else {
        return;
    };
    let sheet = NotedSheet::default();
    sheet.answers.lock().unwrap().extend([
        Outcome::Closed,
        Outcome::Shared("Mail".into()),
        Outcome::Shared(String::new()),
    ]);
    t.supervisor.share().set_sheet(Box::new(sheet.clone()));
    let (w, _, _) = t.open(Some(HOME), "home");
    let hwnd = t.supervisor.windows().native_window(w).expect("a window");

    // A word from the chooser; the sheet is closed, and the app is told of
    // no choice.
    t.key(w, keycode::Y);
    let (id, d) = t.chooser();
    let from = t.reports().len();
    t.choose(id, windows_share(&d));
    t.wait("home", "result 8 0 -");
    t.wait("home", "resume");
    assert!(
        !t.reports()[from..].iter().any(|r| r.contains(" chose ")),
        "{:?}",
        t.reports()
    );
    let (at, content, files) = sheet.shown.lock().unwrap().remove(0);
    assert_eq!(at, hwnd, "over the app's window");
    assert_eq!(content.text, "a shared word");
    assert_eq!(content.title, "a shared word");
    assert!(files.is_empty());

    // The same, shared: the app hears that Windows took it.
    t.key(w, keycode::Y);
    let (id, d) = t.chooser();
    t.choose(id, windows_share(&d));
    t.wait_all(&[
        ("home", "chose org.andruna.windowshandlers"),
        ("home", "result 8 0 -"),
        ("home", "resume"),
    ]);
    assert_eq!(
        sheet.shown.lock().unwrap().remove(0).1.text,
        "a shared word"
    );

    // Files of the app's own provider, which no app may take: without a
    // question. They arrive with their names and bytes.
    t.key(w, keycode::NUM_2);
    t.wait_all(&[
        ("home", "chose org.andruna.windowshandlers"),
        ("home", "result 11 0 -"),
        ("home", "resume"),
    ]);
    t.no_dialog();
    let (_, content, files) = sheet.shown.lock().unwrap().remove(0);
    assert_eq!(content.title, "two notes");
    assert_eq!(content.text, "with a text");
    assert_eq!(files.len(), 2);
    assert_eq!(files[0], ("lunch.txt".into(), b"lunch of tasks".to_vec()));
    assert_eq!(files[1].0, "picture.png");
    let png = png::Decoder::new(std::io::Cursor::new(&files[1].1))
        .read_info()
        .expect("a PNG");
    assert_eq!((png.info().width, png.info().height), (6, 4));

    // A file of the other app that the app may not read is not shared.
    t.key(w, keycode::NUM_3);
    t.wait("home", "secret refused");
    t.no_dialog();
    assert!(sheet.shown.lock().unwrap().is_empty());
    t.assert_healthy();
}

fn sharing(owner: &str) {
    let Some(mut t) = setup("share", owner) else {
        return;
    };
    let (w, _, _) = t.open(Some(HOME), "home");

    // The chooser of an app, closed without a choice. The activity it
    // suggests is not offered: it has no permission to start it.
    t.key(w, keycode::Y);
    let (id, d) = t.chooser();
    assert_eq!((d.title.as_str(), d.offer_always), ("Share a word", false));
    the_other(&d);
    t.wait("home", "pause");
    t.choose(id, choice::DISMISSED);
    t.wait("home", "result 8 0 -");
    t.wait("home", "resume");

    // A word for the other app, which answers. The app hears what was
    // chosen.
    t.key(w, keycode::Y);
    let (id, d) = t.chooser();
    t.choose(id, the_other(&d));
    t.wait("share", "text a shared word");
    t.wait("share", "resume");
    t.answer();
    t.wait_all(&[
        ("home", "chose org.andruna.other"),
        ("home", "result 8 9 other"),
        ("home", "resume"),
    ]);
    t.focus(w);

    // An image, with its address granted. One app is left to take it, and
    // Windows.
    t.key(w, keycode::Z);
    let (id, d) = t.chooser();
    let packages: Vec<&str> = d.targets.iter().map(|t| t.package.as_str()).collect();
    assert_eq!(packages, [OTHER, ""]);
    windows_share(&d);
    t.choose(id, choice::chooser_target(0));
    t.wait("share", "image 6x4");
    t.wait("share", "resume");
    t.no_dialog();
    t.answer();
    t.focus(w);

    // The same word without a chooser: both apps take it, so the system
    // asks, and keeps the answer.
    t.key(w, keycode::Q);
    t.wait(
        "home",
        "resolves to com.android.internal.app.ResolverActivity",
    );
    let (id, d) = t.chooser();
    assert_eq!((d.title.as_str(), d.offer_always), ("", true));
    t.choose(id, the_other(&d) | choice::CHOOSER_ALWAYS);
    t.wait("share", "text a shared word");
    t.wait("share", "resume");
    t.answer();
    t.wait("home", "result 10 9 other");
    t.focus(w);

    t.key(w, keycode::Q);
    t.wait("share", "text a shared word");
    t.wait("share", "resume");
    t.no_dialog();
    t.answer();
    t.wait("home", "result 10 9 other");
    t.focus(w);

    // Until the user clears it.
    t.supervisor.defaults().forget(OTHER).unwrap();
    t.key(w, keycode::Q);
    let (id, _) = t.chooser();
    t.choose(id, choice::DISMISSED);
    t.wait("home", "result 10 0 -");
    t.wait("home", "resume");
    t.assert_healthy();
}

#[test]
fn sharing_with_windows_from_app_owned_windows() {
    sharing_with_windows("app");
}

#[test]
fn sharing_with_windows_from_sysd_windows() {
    sharing_with_windows("sysd");
}

#[test]
fn sharing_in_app_owned_windows() {
    sharing("app");
}

#[test]
fn sharing_in_sysd_windows() {
    sharing("sysd");
}

#[test]
fn one_start_path_in_app_owned_windows() {
    one_start_path("app");
}

#[test]
fn one_start_path_in_sysd_windows() {
    one_start_path("sysd");
}

#[test]
fn back_and_finish_in_an_app_owned_window() {
    back_and_finish("app");
}

#[test]
fn back_and_finish_in_a_sysd_window() {
    back_and_finish("sysd");
}

/// The process ends or its window closes at a moment the system server does
/// not expect.
fn ends_in_between(owner: &str) {
    let Some(mut t) = setup("between", owner) else {
        return;
    };
    // Stopped while its last activity is being destroyed, and opened again
    // at once: the system server has nothing more to say of the old process,
    // and the new one keeps its window.
    let (w, old, _) = t.open(Some(HOME), "home");
    t.key(w, keycode::NUM_1);
    t.wait("home", "slow to destroy");
    t.last_key(w, keycode::F);
    t.wait("home", "destroy finishing=true");
    t.supervisor.stop(PACKAGE).expect("stop");
    assert!(t.supervisor.wait_exit(PACKAGE, old, STEP).is_some());
    let (w, pid, _) = t.open(Some(HOME), "home");
    assert_ne!(pid, old);
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        !t.log_lines()
            .iter()
            .any(|l| l.contains("event=task_empty ") && l.ends_with(&format!("pid={old}"))),
        "an ended process gave up its window"
    );
    assert_eq!(t.supervisor.windows().window_of(PACKAGE), Some(w));

    // The window goes while the activity is created: it is added without
    // one, which is no reason to crash.
    t.supervisor.stop(PACKAGE).expect("stop");
    assert!(t.supervisor.wait_exit(PACKAGE, pid, STEP).is_some());
    let (pid, _) = t
        .supervisor
        .start_activity(PACKAGE, "org.andruna.tasks.SlowActivity")
        .expect("start");
    t.wait("slow", "create");
    let w = t.supervisor.windows().window_of(PACKAGE).expect("a window");
    t.supervisor.windows().close(w);
    t.wait("slow", "resume");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(t.supervisor.host_pid(PACKAGE), Some(pid));
    t.assert_healthy();
}

#[test]
fn ends_in_between_in_an_app_owned_window() {
    ends_in_between("app");
}

#[test]
fn ends_in_between_in_a_sysd_window() {
    ends_in_between("sysd");
}

/// Whether the window is shown; false when it is gone.
fn visible(h: win::Hwnd) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    // SAFETY: a query of a window by handle; false for a stale one.
    unsafe { IsWindowVisible(HWND(h.0 as *mut _)) }.as_bool()
}

/// Stage 2 in one run.
fn states_follow_the_window(owner: &str) {
    let Some(mut t) = setup("states", owner) else {
        return;
    };
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let opened = opened.clone();
        t.supervisor
            .uri_handoff()
            .set_opener(Arc::new(move |uri: &str| {
                opened.lock().unwrap().push(uri.to_string());
                Ok(())
            }));
    }

    // A screen below another one stops, after that one resumed.
    let (w, pid, home) = t.open(Some(HOME), "home");
    let from = t.seen;
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    assert_eq!(t.wait("home", "stop"), home);
    assert_eq!(t.said_by(&home, from), ["pause", "stop"]);

    // Its instance is released: the same screen comes back as a new
    // instance with what the old one saved, and gets the result. The app
    // tells the system server of the stop only after its onStop.
    t.idle(w);
    t.key(w, keycode::G);
    t.wait("detail", "released true");
    assert_eq!(t.wait("home", "destroy finishing=false"), home);
    t.key(w, keycode::BACK);
    let again = t.wait("home", &format!("restored {home}"));
    assert_ne!(again, home);
    assert_eq!(t.wait("home", "result 5 7 detail"), again);
    assert_eq!(t.wait("home", "resume"), again);
    let home = again;

    // Below a translucent screen it stays visible: paused, not stopped.
    let from = t.seen;
    t.key(w, keycode::O);
    t.wait("overlay", "resume");
    std::thread::sleep(Duration::from_secs(3));
    t.key(w, keycode::BACK);
    t.wait("overlay", "destroy finishing=true");
    let said = t.said_by(&home, from);
    assert!(
        said.contains(&"pause".to_string())
            && said.contains(&"resume".to_string())
            && !said.contains(&"stop".to_string()),
        "{said:?}"
    );
    t.seen = t.reports().len();

    // Minimized: stopped, while its service goes on; restored: the same
    // instance resumes and shows what it showed.
    t.key(w, keycode::R);
    t.wait("home", "root true task true");
    t.idle(w);
    let before = t.supervisor.windows().screenshot(w).expect("a picture");
    t.key(w, keycode::S);
    t.minimize(w);
    assert_eq!(t.wait("home", "pause"), home);
    assert_eq!(t.wait("home", "stop"), home);
    let ticks = |t: &Env| {
        t.reports()
            .iter()
            .filter(|l| l.starts_with("tick "))
            .count()
    };
    let at = ticks(&t);
    let end = Instant::now() + STEP;
    while ticks(&t) < at + 3 {
        assert!(
            Instant::now() < end,
            "the service goes on while the window is minimized"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    t.restore(w);
    assert_eq!(t.wait("home", "restart"), home);
    assert_eq!(t.wait("home", "resume"), home);
    t.idle(w);
    let after = t.supervisor.windows().screenshot(w).expect("a picture");
    let differ = before
        .bgra
        .chunks(4)
        .zip(after.bgra.chunks(4))
        .filter(|(a, b)| a[..3].iter().zip(&b[..3]).any(|(x, y)| x.abs_diff(*y) > 16))
        .count();
    assert!(
        before.bgra.len() == after.bgra.len() && differ * 50 < before.bgra.len() / 4,
        "the window shows the screen again: {differ} pixels differ"
    );

    // Windows' handler for a link: paused, then resumed, never stopped. A
    // window that loses the focus meanwhile rightly waits for it to come
    // back, so one that Windows activated gets time to lose it before.
    t.leave_foreground(w);
    let from = t.seen;
    t.key(w, keycode::W);
    assert_eq!(t.wait("home", "pause"), home);
    assert_eq!(t.wait("home", "resume"), home);
    assert!(!t.said_by(&home, from).contains(&"stop".to_string()));
    assert_eq!(*opened.lock().unwrap(), ["https://example.com/"]);

    // The languages and the window's size change while an activity is being
    // created: it ends up with both, and so does the stopped one below it
    // when it comes back.
    let current = andruna_sysd::locales::current();
    t.key(w, keycode::C);
    t.wait("slow", "create");
    let from = t.seen;
    t.supervisor.locales_changed(&["fr-FR".to_string()]);
    {
        let _physical = win::PhysicalPixels::enter();
        win::set_client_size(
            t.hwnd(w),
            andruna_compositor::geom::Size {
                width: 900,
                height: 620,
            },
        );
    }
    std::thread::sleep(Duration::from_millis(500));
    let layout = t
        .supervisor
        .windows()
        .surface_of(w)
        .expect("the window has a layout")
        .1;
    let want = format!(
        "fr {}x{}",
        layout.config.screen_width_dp, layout.config.screen_height_dp
    );
    assert!(
        !t.reports()[from..].iter().any(|l| l.ends_with(" resume")),
        "the changes came while it was created"
    );
    t.configured("slow", from, &want);
    let from = t.reports().len();
    t.key(w, keycode::BACK);
    t.configured("home", from, &want);
    let from = t.reports().len();
    t.supervisor.locales_changed(&current);
    let language = current[0].split('-').next().unwrap();
    t.configured("home", from, &want.replace("fr ", &format!("{language} ")));

    // Closing: every callback, then the window is gone; the process stays
    // for the next start (ADR 0187, stage 8).
    t.idle(w);
    let from = t.reports().len();
    let at = Instant::now();
    t.click_close(w);
    assert!(t.supervisor.windows().wait_closed(w, STEP));
    println!("{owner}: closed in {:?}", at.elapsed());
    assert!(at.elapsed() < Duration::from_secs(3));
    assert_eq!(t.supervisor.host_pid(PACKAGE), Some(pid), "it runs on");
    let all = t.reports();
    let said: Vec<&str> = all[from..]
        .iter()
        .filter_map(|l| l.split_once(' ').map(|(_, s)| s))
        .filter(|s| !s.starts_with("focus"))
        .collect();
    assert_eq!(said, ["pause", "stop", "destroy finishing=true"]);
    let pauses = all.iter().filter(|l| l.ends_with(" pause")).count();
    t.seen = all.len();
    let (w, pid, _) = t.open(Some(HOME), "home");
    let kept = t
        .reports()
        .iter()
        .filter_map(|l| l.split_once(" pauses ")?.1.parse::<usize>().ok())
        .next_back();
    assert_eq!(kept, Some(pauses), "what onPause wrote last was kept");

    // An app that hangs: its window is gone at once, and a start meanwhile
    // waits for the end of the old process.
    t.last_key(w, keycode::H);
    t.wait("home", "hangs");
    let h = t.hwnd(w);
    let at = Instant::now();
    t.click_close(w);
    while visible(h) {
        assert!(at.elapsed() < STEP, "the window hides");
        std::thread::sleep(Duration::from_millis(5));
    }
    let hidden = at.elapsed();
    println!("{owner}: a hung app's window hidden in {hidden:?}");
    assert!(hidden < Duration::from_secs(1), "{hidden:?}");
    let (w, next, _) = t.open(Some(HOME), "home");
    assert_ne!(next, pid);

    // Its process ends in time.
    t.last_key(w, keycode::H);
    t.wait("home", "hangs");
    let at = Instant::now();
    t.click_close(w);
    let exit = t
        .supervisor
        .wait_exit(PACKAGE, next, STEP)
        .expect("the process ends");
    println!("{owner}: a hung app ended in {:?}", at.elapsed());
    assert!(
        at.elapsed() < Duration::from_millis(3500),
        "{:?}",
        at.elapsed()
    );
    assert_eq!(exit.stop.map(|c| c.word()), Some("window-closed"));
    t.assert_healthy();
}

#[test]
fn states_follow_an_app_owned_window() {
    states_follow_the_window("app");
}

#[test]
fn states_follow_a_sysd_window() {
    states_follow_the_window("sysd");
}

/// A translucent screen above a home screen that took the place of another
/// one: that one had the task window's main surface and is gone, and the
/// home screen has a surface above it. The translucent screen has the focus,
/// so it has to be seen.
fn translucent_above_a_replaced_screen(owner: &str) {
    let Some(mut t) = setup("translucent", owner) else {
        return;
    };
    let (w, _, _) = t.open(Some(HOME), "home");
    t.wait("home", "focus true");
    t.key(w, keycode::NUM_6);
    t.wait("home", "focus true");
    t.wait("home", "destroy finishing=true");
    // The share of the picture that is the band's magenta, and of white.
    let shares = |t: &Env| {
        t.idle(w);
        let shot = t.supervisor.windows().screenshot(w).expect("a picture");
        let of = |f: fn(&[u8]) -> bool| {
            shot.bgra.chunks_exact(4).filter(|p| f(p)).count() as f64
                / (shot.width * shot.height) as f64
        };
        (
            of(|p| p[2] > 230 && p[1] < 24 && p[0] > 230),
            of(|p| p[..3].iter().all(|c| *c > 230)),
        )
    };
    let (band, below) = shares(&t);
    assert!(band == 0.0 && below > 0.5, "home alone: {band} {below}");

    t.key(w, keycode::O);
    t.wait("overlay", "resume");
    t.wait("overlay", "focus true");
    let (band, below) = shares(&t);
    assert!(
        band > 0.05,
        "the screen with the focus is not seen: {band:.3} of the picture"
    );
    assert!(
        below > 0.3,
        "the home screen does not show through: {below:.3} of the picture"
    );
    t.key(w, keycode::BACK);
    t.wait("overlay", "destroy finishing=true");
    let (band, _) = shares(&t);
    assert!(band == 0.0, "the overlay is still shown: {band:.3}");

    // The same when both come back from the taskbar, in whichever order
    // they ask for their surfaces.
    t.key(w, keycode::O);
    t.wait("overlay", "resume");
    t.minimize(w);
    t.wait_all(&[("overlay", "stop"), ("home", "stop")]);
    t.restore(w);
    t.wait("overlay", "resume");
    let end = Instant::now() + STEP;
    loop {
        let (band, below) = shares(&t);
        if band > 0.05 && below > 0.3 {
            break;
        }
        assert!(
            Instant::now() < end,
            "after minimizing: {band:.3} of the overlay, {below:.3} of the home screen"
        );
    }
}

#[test]
fn translucent_above_a_replaced_screen_in_an_app_owned_window() {
    translucent_above_a_replaced_screen("app");
}

#[test]
fn translucent_above_a_replaced_screen_in_a_sysd_window() {
    translucent_above_a_replaced_screen("sysd");
}

/// The picture of the test app's `NoticeActivity` and its blue dialog.
struct Notice {
    /// The share of the picture that is the screen's green.
    green: f64,
    /// Blue pixels in the middle column, and those below the lowest one.
    blue: usize,
    under: usize,
    /// Blue pixels of the widest row that are missing to the whole width.
    beside: usize,
}

impl Env {
    fn notice(&self, w: WindowId) -> Notice {
        self.idle(w);
        let shot = self.supervisor.windows().screenshot(w).expect("a picture");
        let (width, height) = (shot.width as usize, shot.height as usize);
        let is_blue = |x: usize, y: usize| {
            let p = &shot.bgra[(y * width + x) * 4..][..4];
            p[0] > 230 && p[1] < 24 && p[2] < 24
        };
        let green = shot
            .bgra
            .chunks_exact(4)
            .filter(|p| p[1] > 230 && p[0] < 24 && p[2] < 24)
            .count();
        let column: Vec<usize> = (0..height).filter(|y| is_blue(width / 2, *y)).collect();
        let widest = (0..height)
            .map(|y| (0..width).filter(|x| is_blue(*x, y)).count())
            .max()
            .unwrap_or(0);
        Notice {
            green: green as f64 / (width * height) as f64,
            blue: column.len(),
            under: column.last().map_or(height, |y| height - 1 - y),
            beside: width - widest,
        }
    }

    /// Makes the window wider and lower, as a user's resize would.
    fn resize(&self, w: WindowId, owner: &str) {
        let size = win::client_size(self.hwnd(w));
        let other = andruna_compositor::geom::Size::new(size.width + 160, size.height - 240);
        if owner == "app" {
            let _physical = win::PhysicalPixels::enter();
            win::set_client_size(self.hwnd(w), other);
        } else {
            self.supervisor
                .windows()
                .compositor()
                .expect("compositor")
                .set_client_size(w, other)
                .expect("resized");
        }
    }

    /// Waits until the notice's picture is as `f` wants it.
    fn notice_is(&self, w: WindowId, what: &str, f: impl Fn(&Notice) -> bool) -> Notice {
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let n = self.notice(w);
            if f(&n) {
                return n;
            }
            assert!(
                Instant::now() < end,
                "{what}: green {:.3}, blue {} high, {} below it, {} beside it",
                n.green,
                n.blue,
                n.under,
                n.beside
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// A notice above a home screen that replaced the first one: no window
    /// has the task window's main surface.
    fn open_notice(&mut self) -> WindowId {
        let (w, _, _) = self.open(Some(HOME), "home");
        self.wait("home", "focus true");
        self.key(w, keycode::NUM_6);
        self.wait("home", "focus true");
        self.wait("home", "destroy finishing=true");
        self.key(w, keycode::NUM_7);
        self.wait("notice", "resume");
        w
    }
}

/// A dialog shown in onCreate is laid out before the window of its activity
/// and is above it all the same, though that one gets a surface later.
fn dialog_of_on_create(owner: &str) {
    let Some(mut t) = setup("notice", owner) else {
        return;
    };
    let w = t.open_notice();
    t.notice_is(w, "the dialog and its screen", |n| {
        n.green > 0.3 && n.blue > 50
    });
}

#[test]
fn dialog_of_on_create_in_an_app_owned_window() {
    dialog_of_on_create("app");
}

#[test]
fn dialog_of_on_create_in_a_sysd_window() {
    dialog_of_on_create("sysd");
}

/// The dialog follows a resize of the task window when no window has its
/// main surface.
fn dialog_follows_a_resize(owner: &str) {
    let Some(mut t) = setup("notice-resize", owner) else {
        return;
    };
    let w = t.open_notice();
    let before = t.notice_is(w, "the dialog", |n| n.blue > 50);
    t.resize(w, owner);
    // In sysd's window its picture can keep the old width: the app may draw
    // before its surface has the new size (docs/plan/quality-debt.md, "A
    // still window keeps the old size after a resize").
    let wide = |n: &Notice| owner == "sysd" || n.beside.abs_diff(before.beside) < 8;
    t.notice_is(w, "the dialog after the resize", |n| {
        n.blue > 50 && n.under.abs_diff(before.under) < 8 && wide(n)
    });
}

#[test]
fn dialog_follows_a_resize_of_an_app_owned_window() {
    dialog_follows_a_resize("app");
}

#[test]
fn dialog_follows_a_resize_of_a_sysd_window() {
    dialog_follows_a_resize("sysd");
}

/// A screen above one with an open dialog covers the dialog, also when it
/// comes back from the taskbar and asks for a surface alone.
fn screen_above_a_dialog(owner: &str) {
    let Some(mut t) = setup("notice-below", owner) else {
        return;
    };
    let w = t.open_notice();
    t.notice_is(w, "the dialog", |n| n.blue > 50);
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    t.wait("notice", "stop");
    let covered = |n: &Notice| n.blue == 0 && n.green == 0.0;
    t.notice_is(w, "the screen above", covered);
    t.minimize(w);
    t.wait("detail", "stop");
    t.restore(w);
    t.wait("detail", "resume");
    // Its window is laid out, wherever it went.
    std::thread::sleep(Duration::from_secs(2));
    t.notice_is(w, "the screen above, back from the taskbar", covered);
    // The keys are for the screen that is seen; the dialog's again when it
    // is seen.
    t.key(w, keycode::BACK);
    t.wait("notice", "resume");
    t.notice_is(w, "the dialog again", |n| n.green > 0.3 && n.blue > 50);
    t.key(w, keycode::BACK);
    t.notice_is(w, "without the dialog", |n| n.green > 0.3 && n.blue == 0);
}

/// A dialog that a covered screen shows late stays below the screen above,
/// which came back from the taskbar alone, and leaves it the keys.
fn late_dialog_of_a_covered_screen(owner: &str) {
    let Some(mut t) = setup("late-dialog", owner) else {
        return;
    };
    let (w, _, _) = t.open(Some(HOME), "home");
    t.wait("home", "focus true");
    t.key(w, keycode::NUM_6);
    t.wait("home", "focus true");
    t.wait("home", "destroy finishing=true");
    t.key(w, keycode::NUM_0);
    t.key(w, keycode::D);
    t.wait("detail", "resume");
    t.wait("home", "stop");
    t.minimize(w);
    t.wait("detail", "stop");
    t.restore(w);
    t.wait("detail", "resume");
    t.wait("home", "late dialog");
    std::thread::sleep(Duration::from_secs(2));
    t.notice_is(w, "the screen above", |n| n.blue == 0);
    t.key(w, keycode::BACK);
    t.wait("detail", "destroy finishing=true");
    t.notice_is(w, "the late dialog", |n| n.blue > 50);
}

#[test]
fn late_dialog_of_a_covered_screen_in_an_app_owned_window() {
    late_dialog_of_a_covered_screen("app");
}

#[test]
fn late_dialog_of_a_covered_screen_in_a_sysd_window() {
    late_dialog_of_a_covered_screen("sysd");
}

#[test]
fn screen_above_a_dialog_in_an_app_owned_window() {
    screen_above_a_dialog("app");
}

#[test]
fn screen_above_a_dialog_in_a_sysd_window() {
    screen_above_a_dialog("sysd");
}
