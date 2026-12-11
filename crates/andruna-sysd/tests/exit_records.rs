//! Exit records and the end of a changed package through the real guest
//! (ADR 0187, stage 5). `tests/exit-app/exits` reports its exit records
//! (`ActivityManager.getHistoricalProcessExitReasons`) at each start and
//! then ends in the way their number says: its own exit, a Java crash, a
//! native crash, a signal to itself. The test ends its next processes: from
//! outside sysd, by a stop, by closing the window, by clearing the data and
//! by ending sysd. A second sysd on the same data then finds all of them
//! recorded. There, `tests/exit-app/watcher` has the app's process started
//! for a broadcast, which ends when idle, and hears
//! `ACTION_PACKAGE_CHANGED` when the app changes its components and
//! disables itself, which ends it. The system server refuses to start the
//! disabled app: its process and window go, and the user is told when there
//! was a window. Uninstalling it drops its records.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs and a desktop (the
//! apps have windows); skipped without it unless `ANDRUNA_REQUIRE_GUEST=1` /
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::sys::win;
use andruna_ipc::{CrashDialog, DialogBody, EventKind, Response};
use andruna_sysd::apps::ExitReport;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::exits::StopCause;
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Context, Layout, Supervisor};

mod common;

const EXITS: &str = "org.andruna.exits";
const FAULTS: &str = "org.andruna.faults";
const WATCHER: &str = "org.andruna.exitwatch";

// ApplicationExitInfo's reasons.
const EXIT_SELF: u32 = 1;
const SIGNALED: u32 = 2;
const LOW_MEMORY: u32 = 3;
const CRASH: u32 = 4;
const CRASH_NATIVE: u32 = 5;
const USER_REQUESTED: u32 = 10;
const OTHER: u32 = 13;
const PACKAGE_STATE_CHANGE: u32 = 15;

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

/// sysd's parts for the framework path, as its `main` puts them together.
/// Dropped in the order of the fields.
struct Sysd {
    ctx: Context,
    supervisor: Arc<Supervisor>,
    log: PathBuf,
    _inputd: Option<InputServices>,
    _sm: KillOnDrop,
    _binder: Binder,
}

impl Sysd {
    fn start(root: &Path, run: u32) -> Option<Self> {
        let (art, _) = common::guest()?;
        let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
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
        let layout = Layout::new(root.to_path_buf());
        let config = common::host_config(root, &art, true)?;
        common::stage_graphics(&system, &config.exe);
        let binder = Binder::start(&format!(
            r"\\.\pipe\Andruna.binder.exit-records.{}.{run}",
            std::process::id()
        ))
        .unwrap();
        let sm = KillOnDrop(
            binder
                .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
                .expect("servicemanager starts"),
        );
        let inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
            InputServices::start(
                &binder,
                &cfg,
                &root.join("inputd-root"),
                &InputSetup::current(),
            )
            .expect("andruna_inputd starts")
        });
        let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
        let activity = Arc::new(Activity::new(Duration::from_secs(3600)));
        let supervisor = Arc::new(
            Supervisor::with(
                config,
                layout.clone(),
                Box::new(DatabaseStore::new(
                    store.clone(),
                    RecordStore::new(layout.clone()),
                )),
                activity.clone(),
            )
            .unwrap(),
        );
        supervisor.enable_framework(FrameworkRuntime::new(
            binder.server().clone(),
            system
                .join("lib64")
                .is_dir()
                .then(|| std::path::absolute(&system).unwrap()),
            vec!["servicemanager.ready=true".into()],
        ));
        Some(Self {
            ctx: Context {
                layout,
                activity,
                supervisor: supervisor.clone(),
                store,
                started: Instant::now(),
                test_dialogs: false,
                test_automation: false,
                installs: Default::default(),
            },
            supervisor,
            log: root.join("sysd.log"),
            _inputd: inputd,
            _sm: sm,
            _binder: binder,
        })
    }

    /// The reports with `prefix` ("exits: ", "watch: ") in sysd's log.
    fn reports(&self, prefix: &str) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let mark = format!("): {prefix}");
        text.lines()
            .filter(|l| l.contains("event=app_output"))
            .filter_map(|l| {
                let v = &l[l.find(&mark)? + mark.len()..];
                Some(v.strip_suffix('"').unwrap_or(v).to_string())
            })
            .collect()
    }

    /// Waits for a report after the first `skip` that `want` accepts.
    fn wait(&self, prefix: &str, skip: usize, what: &str, want: impl Fn(&str) -> bool) {
        let end = Instant::now() + Duration::from_secs(120);
        loop {
            let r = self.reports(prefix);
            if r.iter().skip(skip).any(|l| want(l)) {
                return;
            }
            assert!(
                Instant::now() < end,
                "no {what}; reports: {:?}",
                &r[skip.min(r.len())..]
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Starts the app, which must find `n` exit records, and gives its pid
    /// and the newest record.
    fn run(&self, n: usize) -> (u32, String) {
        let skip = self.reports("exits: ").len();
        let (pid, already) = self.supervisor.start(EXITS).expect("start");
        assert!(!already, "run {n}: the last process still runs");
        self.wait("exits: ", skip, &format!("run {n}"), |l| {
            l.starts_with("run ")
        });
        let r: Vec<_> = self.reports("exits: ").into_iter().skip(skip).collect();
        println!("run {n}: {:?}", r.first());
        assert!(r.contains(&format!("run {n}")), "run {n}: {r:?}");
        (pid, r[0].clone())
    }

    /// [`Self::run`] until the app waits to be ended.
    fn run_waiting(&self, n: usize) -> (u32, String) {
        let skip = self.reports("exits: ").len();
        let r = self.run(n);
        self.wait("exits: ", skip, "waiting", |l| l == "waiting");
        r
    }

    /// What the user was shown about the end of `pid`: the reason in the
    /// dialog sysd queued for the manager, if any; and whether the app was
    /// called crashed, in the log and in the manager's events.
    fn told(&self, pid: u32) -> (Option<String>, bool) {
        let (shown, crashed) = self.told_all(EXITS, pid);
        (shown.map(|s| s.0), crashed)
    }

    /// [`Self::told`] for any package, with the details for a report beside
    /// the reason.
    fn told_all(&self, package: &str, pid: u32) -> (Option<(String, String)>, bool) {
        let me = std::process::id();
        let dialogs = self.supervisor.dialogs();
        let shown = dialogs.wait(me, Duration::from_secs(2)).1.map(|d| {
            dialogs.finish(me, d.id, 1).expect("the dialog closes");
            match d.body {
                DialogBody::Crash(c) => {
                    assert_eq!(c.pid, pid);
                    (c.reason, c.details)
                }
                b => panic!("{b:?}"),
            }
        });
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        let logged = log.contains(&format!("event=app_crashed package={package} pid={pid} "));
        let Response::Events { events, .. } = self.supervisor.events().wait(0, 0, Duration::ZERO)
        else {
            panic!("no events");
        };
        let published = events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::AppCrashed { pid: p, .. } if *p == pid));
        assert_eq!(logged, published, "the log and the events agree");
        (shown, logged)
    }

    /// The next thing the user is told about an app's end, if it comes
    /// within `wait`.
    fn told_next(&self, wait: Duration) -> Option<CrashDialog> {
        let me = std::process::id();
        let dialogs = self.supervisor.dialogs();
        let d = dialogs.wait(me, wait).1?;
        dialogs.finish(me, d.id, 1).expect("the dialog closes");
        match d.body {
            DialogBody::Crash(c) => Some(c),
            b => panic!("{b:?}"),
        }
    }

    /// The process `pid`, once nobody needs it, ends for low memory.
    fn end_cached(&self, pid: u32) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.supervisor.is_cached(EXITS) {
            assert!(Instant::now() < end, "the app is not cached");
            std::thread::sleep(Duration::from_millis(50));
        }
        self.supervisor.set_low_memory(true, 0);
        self.ended(pid);
        self.supervisor.set_low_memory(false, 0);
    }

    fn ended(&self, pid: u32) -> ExitReport {
        self.supervisor
            .wait_exit(EXITS, pid, Duration::from_secs(60))
            .expect("the process ends")
    }
}

/// Native crashes: a report about one names its cause by itself.
fn faults(s: &Sysd, apk: &Path) {
    s.ctx.store.install(&[apk.to_path_buf()]).expect("install");
    let crash = || {
        let (pid, _) = s.supervisor.start(FAULTS).expect("start");
        s.supervisor
            .wait_exit(FAULTS, pid, Duration::from_secs(60))
            .expect("the process ends");
        let (shown, crashed) = s.told_all(FAULTS, pid);
        assert!(crashed);
        let (reason, details) = shown.expect("a crash dialog");
        println!("--- {reason}\n{details}\n---");
        assert!(
            details.starts_with("Version: 2.5 (41)\nABI: none\nTarget SDK: "),
            "{details}"
        );
        assert!(details.contains("\nSplits: none\n"), "{details}");
        assert!(details.contains("\nmemory: private "), "{details}");
        // Native frames with the module, its build id and its file.
        let frames = details.lines().filter(|l| l.starts_with('#')).count();
        assert!(frames > 1, "{details}");
        assert!(details.contains(" build-id="), "{details}");
        (reason, details)
    };
    // fdsan: who adopted the descriptor a second time is in the stack of
    // the abort, who closed and opened it in its history.
    let (reason, details) = crash();
    assert!(
        reason.contains("failed to exchange ownership of file descriptor: fd 0 is owned by"),
        "{reason}"
    );
    assert!(details.contains("\nguest abort (signal 6) on thread "));
    assert!(details.contains("(_ZL11fdsan_errorPKcz+"), "{details}");
    // PixelCopy.ERROR_SOURCE_NO_DATA, with descriptor 0 still open after it
    // (issue 81: the failed copy closed it).
    assert_eq!(s.reports("faults: copy "), ["3 input /dev/null"]);
    // Descriptor 0 is /dev/null, and its number went neither to the file nor
    // to the socket opened after it was closed (issue 81, ADR 0201).
    assert_eq!(
        s.reports("faults: input "),
        ["/dev/null read 0 file true socket true"]
    );
    let log = std::fs::read_to_string(&s.log).unwrap_or_default();
    assert!(log.contains("standard descriptor 0 ("), "no closer told");
    for (op, by) in [("closed", "close"), ("opened", "dup")] {
        let at = details
            .rfind(&format!("\ndescriptor 0: {op} "))
            .unwrap_or_else(|| panic!("no {op}: {details}"));
        let stack: Vec<_> = details[at + 1..]
            .lines()
            .skip(1)
            .take_while(|l| l.starts_with("  at "))
            .collect();
        assert!(stack.iter().any(|l| l.contains(by)), "{op}: {stack:?}");
    }
    // A fault at an address that is a Windows status says so.
    let (reason, details) = crash();
    assert!(reason.starts_with("guest fault 0xc0000005"), "{reason}");
    assert!(
        details.contains("write to address 0xffffffffc0000005\nthe address is a Windows status"),
        "{details}"
    );
}

/// Checks the newest record a run reported; `text` ends its description (the
/// subreason comes before it).
fn check(record: &str, pid: u32, reason: u32, status: i32, text: &str) {
    // After its window closed the process is an empty one; the other ends
    // come while an activity shows.
    let importance = if text == "low memory" { 400 } else { 100 };
    let want =
        format!("record 0 reason={reason} status={status} pid={pid} importance={importance} ");
    assert!(record.starts_with(&want), "{record}, not {want}");
    assert!(record.contains(" own_uid=true "), "{record}");
    assert!(record.contains(&format!("process={EXITS} ")), "{record}");
    let got = record.split_once(" text=").unwrap().1;
    assert!(got.ends_with(text), "{got:?}, not {text:?}");
}

/// The file the system server keeps the records in.
fn exits_bin(dir: &Path) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = exits_bin(&p) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == "exits.bin") {
            return Some(p);
        }
    }
    None
}

/// How often `what` is in the records' file.
fn kept(root: &Path, what: &str) -> usize {
    let b = exits_bin(root)
        .and_then(|f| andruna_sysd::state_file::read(&f).ok())
        .unwrap_or_default()
        .0;
    b.windows(what.len())
        .filter(|w| *w == what.as_bytes())
        .count()
}

#[test]
fn every_end_of_a_process_is_recorded_and_outlives_sysd() {
    // Inside the build tree, never outside the repository.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-exit-records-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    eprintln!("log: {}", root.join("sysd.log").display());
    let Some(s) = Sysd::start(&root, 1) else {
        return;
    };
    let apks = common::repo().join(r"tests\exit-app");
    for apk in ["exits.apk", "watcher.apk"] {
        s.ctx.store.install(&[apks.join(apk)]).expect("install");
    }

    // It ends itself.
    let (pid, _) = s.run(0);
    s.ended(pid);
    // Right after it opened: not a crash, but the user is told.
    let (shown, crashed) = s.told(pid);
    println!("exit status 3 at the start: {shown:?}, crashed={crashed}");
    assert!(!crashed, "an exit of its own is called a crash");
    let shown = shown.expect("the user is told that it closed");
    assert!(shown.contains("closed itself"), "{shown}");
    let (next, r) = s.run(1);
    check(&r, pid, EXIT_SELF, 3, "");
    let pid = next;
    s.ended(pid);
    // An uncaught exception, however much the app logged after it.
    let (shown, crashed) = s.told(pid);
    println!("uncaught exception: {shown:?}, crashed={crashed}");
    assert!(crashed);
    let shown = shown.expect("a crash dialog");
    assert!(
        shown.starts_with("java.lang.IllegalStateException: thrown by the test"),
        "{shown}"
    );
    let (next, r) = s.run(2);
    check(&r, pid, CRASH, 0, "");
    assert!(r.contains("thrown by the test"), "{r}");
    let pid = next;
    s.ended(pid);
    let (shown, crashed) = s.told(pid);
    println!("signal 11: {shown:?}, crashed={crashed}");
    assert!(crashed && shown.is_some());
    let (next, r) = s.run(3);
    check(&r, pid, CRASH_NATIVE, 11, "");
    let pid = next;
    s.ended(pid);
    // Process.killProcess(Process.myPid()) after the user had seen it: an
    // ordinary exit, as on a device.
    let (shown, crashed) = s.told(pid);
    println!("signal 9 to itself: {shown:?}, crashed={crashed}");
    assert!(!crashed, "an exit of its own is called a crash");
    assert_eq!(shown, None);
    let (next, r) = s.run_waiting(4);
    check(&r, pid, SIGNALED, 9, "");

    // Others end it: the Task Manager,
    let pid = next;
    let killed = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output()
        .unwrap();
    assert!(killed.status.success());
    s.ended(pid);
    let (next, r) = s.run_waiting(5);
    check(&r, pid, SIGNALED, 9, "");
    // a stop,
    let pid = next;
    s.supervisor.stop(EXITS).unwrap();
    s.ended(pid);
    let (next, r) = s.run_waiting(6);
    check(&r, pid, USER_REQUESTED, 0, "stop org.andruna.exits");
    // the end of its process for memory after its window's close button,
    let pid = next;
    let wm = s.supervisor.windows();
    let hwnd = wm
        .window_of(EXITS)
        .and_then(|w| wm.native_window(w))
        .expect("the app has a window");
    win::post(win::Hwnd(hwnd), 0x0010 /* WM_CLOSE */);
    s.end_cached(pid);
    let (next, r) = s.run_waiting(7);
    check(&r, pid, LOW_MEMORY, 0, "low memory");
    // and clearing its data, which keeps the records.
    let pid = next;
    assert!(matches!(
        andruna_sysd::pkg::clear_data(&s.ctx, EXITS, false),
        Response::DataCleared { .. }
    ));
    let (last, r) = s.run_waiting(8);
    check(
        &r,
        pid,
        USER_REQUESTED,
        0,
        "stop org.andruna.exits due to clear data",
    );

    faults(&s, &apks.join("faults.apk"));

    // sysd ends with the app running.
    let t = Instant::now();
    s.supervisor.shutdown();
    println!("shutdown: {:?}", t.elapsed());
    assert_eq!(kept(&root, "the system stopped"), 1, "written at shutdown");
    drop(s);
    let s = Sysd::start(&root, 2).unwrap();

    // A process without a window, for the watcher's broadcast: it is kept
    // until memory is low.
    let skip = s.reports("exits: ").len();
    s.supervisor.start(WATCHER).expect("start");
    s.wait("exits: ", skip, "wake", |l| l == "wake received");
    let idle = s.supervisor.host_pid(EXITS).expect("the app runs");
    assert!(s.supervisor.runs_in_background(EXITS));
    s.end_cached(idle);
    let skip = s.reports("exits: ").len();
    let (pid, r) = s.run(10);
    check(&r, idle, LOW_MEMORY, 0, "low memory");
    let run: Vec<_> = s.reports("exits: ").into_iter().skip(skip).collect();
    check(
        &run[1].replacen("record 1 ", "record 0 ", 1),
        last,
        OTHER,
        0,
        "the system stopped",
    );
    assert!(
        run[9].starts_with(&format!("record 9 reason={EXIT_SELF} status=3 ")),
        "the first run's record: {run:?}"
    );

    // It changes components: with DONT_KILL_APP it lives on and hears of
    // both, the watcher only of the exported one. Without it, it ends.
    let open = format!("{EXITS}.OpenReceiver");
    let hidden = format!("{EXITS}.HiddenReceiver");
    s.ended(pid);
    let own: Vec<_> = s.reports("exits: ").into_iter().skip(skip).collect();
    for want in [
        "states 2 2".to_string(),
        format!("changed [{open}] dont_kill=true"),
        format!("changed [{hidden}] dont_kill=true"),
    ] {
        assert!(own.contains(&want), "no {want:?}: {own:?}");
    }
    let (next, r) = s.run(11);
    check(&r, pid, PACKAGE_STATE_CHANGE, 0, "change org.andruna.exits");
    // Two in one call.
    let pid = next;
    s.ended(pid);
    let (next, r) = s.run(12);
    check(&r, pid, PACKAGE_STATE_CHANGE, 0, "change org.andruna.exits");
    // The whole package.
    s.ended(next);
    let changed =
        |names: &str, dont_kill: bool| format!("changed {EXITS} [{names}] dont_kill={dont_kill}");
    s.wait("watch: ", 0, "change of the package", |l| {
        l == changed(EXITS, false)
    });
    assert_eq!(
        s.reports("watch: "),
        [
            "ready".to_string(),
            changed(&open, true),
            changed(&open, false),
            changed(&open, false),
            changed(EXITS, false),
        ]
    );
    let skip = s.reports("exits: ").len();
    // The ends before were told of already.
    while s.told_next(Duration::ZERO).is_some() {}
    // The system server refuses it: its window closes, its process ends and
    // the user is told.
    let (pid, _) = s.supervisor.start(EXITS).expect("the process starts");
    let end = s.ended(pid);
    println!("start of the disabled app: ended after {:?}", end.run_time);
    assert_eq!(end.stop, Some(StopCause::StartFailed));
    let told = s.told_next(Duration::from_secs(10));
    println!("{told:?}");
    let told = told.expect("the user is told that it did not open");
    assert!(told.not_opened && told.closed && told.pid == pid);
    assert_eq!(told.reason, "the app was not started: the app is disabled");
    assert!(told.details.starts_with("Version: "), "{}", told.details);
    let windows = || s.supervisor.windows().windows_of(EXITS).len();
    assert_eq!(windows(), 0);
    // A process for background work runs, and nobody is told of anything.
    // Opened, it gets a window, which closes when no activity can show
    // there; the user is told and the process goes on.
    let (pid, _) = s
        .supervisor
        .start_background(EXITS, "broadcast")
        .expect("the process starts");
    assert_eq!(s.told_next(Duration::from_secs(5)), None);
    assert_eq!(s.supervisor.start(EXITS), Ok((pid, false)));
    let told = s.told_next(Duration::from_secs(10));
    println!("{told:?}");
    assert!(told.is_some_and(|t| t.not_opened));
    let end = Instant::now() + Duration::from_secs(10);
    while windows() > 0 {
        assert!(Instant::now() < end, "the empty window stays open");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(s.supervisor.host_pid(EXITS), Some(pid));
    assert_eq!(
        s.reports("exits: ").len(),
        skip,
        "the disabled app's activity ran"
    );

    // Uninstalled: its records go, also those of its last processes.
    assert_eq!(
        andruna_sysd::pkg::uninstall(&s.ctx, EXITS, false),
        Response::Uninstalled
    );
    s.supervisor
        .system_server()
        .unwrap()
        .wait_package_reset(EXITS, Duration::from_secs(10))
        .expect("the system server answered package-reset");
    s.supervisor.shutdown();
    assert!(exits_bin(&root).is_some());
    assert_eq!(kept(&root, EXITS), 0, "records of the uninstalled app");
}
