//! Clearing an app's data and uninstalling it drop what the system server
//! holds for it (`package-reset`, java/services `Control`): its
//! notifications and channels, alarms, jobs, dynamic shortcuts, pending
//! intents and runtime receivers. `tests/reset-app` leaves one of each; the
//! test clears its data through `pkg` (as the manager's ClearPackageData),
//! reads what the system server answered it dropped, and sees the
//! notification removed from the event stream (the manager removes it from
//! Windows); then it runs the app again and uninstalls it while it runs.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{EventKind, Response};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Context, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.reset";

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

/// The app's "reset: " reports in sysd's log.
fn reports(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let pkg = format!("package={PACKAGE} ");
    text.lines()
        .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
        .filter_map(|l| {
            let i = l.find("): reset: ")? + "): reset: ".len();
            let v = &l[i..];
            Some(v.strip_suffix('"').unwrap_or(v).to_string())
        })
        .collect()
}

/// Starts the app and waits until it left everything behind.
fn run(supervisor: &Arc<Supervisor>, log: &Path) -> Vec<String> {
    let before = reports(log).len();
    supervisor.start(PACKAGE).expect("start");
    let end = Instant::now() + Duration::from_secs(180);
    loop {
        let r: Vec<String> = reports(log).into_iter().skip(before).collect();
        if let Some(f) = r.iter().find(|l| l.starts_with("failed")) {
            panic!("{f} (reports: {r:?})");
        }
        if r.iter().any(|l| l == "ready") {
            return r;
        }
        assert!(Instant::now() < end, "the app did not finish: {r:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `kind=count` words.
fn counts(dropped: &str) -> HashMap<String, u32> {
    dropped
        .split(' ')
        .filter_map(|w| w.split_once('='))
        .map(|(k, v)| (k.to_string(), v.parse().unwrap()))
        .collect()
}

/// Waits for the NotificationRemoved event of the app's notification.
fn wait_removed(events: &andruna_sysd::events::Events, after: &mut u64) -> bool {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        let Response::Events {
            next, events: got, ..
        } = events.wait(events.epoch(), *after, Duration::from_secs(2))
        else {
            panic!("not an events response");
        };
        *after = next;
        if got.iter().any(|e| {
            matches!(&e.kind, EventKind::NotificationRemoved { package, id: 7, .. } if package == PACKAGE)
        }) {
            return true;
        }
    }
    false
}

/// Waits for `done`; a busy disk can hold a write for seconds.
fn wait_for(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "no {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("{what}: {:.1} ms", start.elapsed().as_secs_f64() * 1e3);
}

/// The first file named `name` under `dir`.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_file(&p, name) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
    }
    None
}

#[test]
fn clear_data_and_uninstall_drop_the_apps_state_in_the_system_server() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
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
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-package-reset-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = root.join("sysd.log");
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);
    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.package-reset.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    let _inputd = InputConfig::beside(&sm_cfg).map(|cfg| {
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
    let ctx = Context {
        layout: layout.clone(),
        activity,
        supervisor: supervisor.clone(),
        store: store.clone(),
        started: Instant::now(),
        test_dialogs: false,
        test_automation: false,
        installs: Default::default(),
    };
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\reset-app\reset.apk");
    store.install(&[apk]).expect("install");
    store
        .update_runtime(PACKAGE, |s| {
            s.grant(andruna_pkg::permissions::POST_NOTIFICATIONS, false);
            true
        })
        .expect("allow notifications");
    let events = supervisor.events().clone();
    let mut after = 0;

    // What the app leaves in the system server.
    let r = run(&supervisor, &log);
    println!("reset app: {r:?}");
    for want in [
        "notification, active 1",
        "alarm",
        "job scheduled, pending 1",
        "shortcut, dynamic 1",
        "receiver",
    ] {
        assert!(r.iter().any(|l| l == want), "{want:?} missing in {r:?}");
    }

    // The dynamic shortcut is kept in the system server's data
    // (shortcuts.bin), so it outlives a system server restart.
    let kept = |root: &Path| {
        find_file(root, "shortcuts.bin")
            .and_then(|f| andruna_sysd::state_file::read(&f).ok())
            .is_some_and(|(b, _)| b.windows(PACKAGE.len()).any(|w| w == PACKAGE.as_bytes()))
    };
    // The services' files follow their state (ADR 0204).
    wait_for("the shortcut in shortcuts.bin", || kept(&root));
    let pending = root.join("system").join("pending-resets.txt");
    assert!(!pending.exists(), "a reset is pending before any");

    // The missing-function counters of the app and of another one.
    let diagnostics = layout.diagnostics_dir();
    let count = || {
        for package in [PACKAGE, "org.example.other"] {
            let call = andruna_ipc::MissingFunction {
                name: "lx:x".into(),
                calls: 1,
            };
            andruna_sysd::diagnostics::add(&diagnostics, package, &[call]).unwrap();
        }
    };
    let counted = |package: &str| {
        let writer = andruna_sysd::file_writer::writer();
        assert!(writer.flush_files(Duration::from_secs(60)).is_empty());
        let (_, entries) = andruna_sysd::diagnostics::read(&diagnostics, package).unwrap();
        let file = diagnostics.join(format!("{package}.missing"));
        assert_eq!(file.exists(), !entries.is_empty(), "{}", file.display());
        !entries.is_empty()
    };
    count();
    assert!(counted(PACKAGE));

    // Clearing the cache keeps them.
    assert!(matches!(
        andruna_sysd::pkg::clear_data(&ctx, PACKAGE, true),
        Response::DataCleared { .. }
    ));
    assert!(counted(PACKAGE));

    // Clear data: the system server drops all of it.
    let t = Instant::now();
    assert!(matches!(
        andruna_sysd::pkg::clear_data(&ctx, PACKAGE, false),
        Response::DataCleared { .. }
    ));
    let server = supervisor.system_server().expect("the system server runs");
    let dropped = server
        .wait_package_reset(PACKAGE, Duration::from_secs(10))
        .expect("the system server answered package-reset");
    println!(
        "clear data: {:.1} ms, dropped {dropped}",
        t.elapsed().as_secs_f64() * 1e3
    );
    let c = counts(&dropped);
    for (kind, n) in [
        ("notifications", 1),
        ("channels", 1),
        ("alarms", 1),
        ("jobs", 1),
        ("shortcuts", 1),
    ] {
        assert_eq!(c.get(kind), Some(&n), "{kind} in {dropped}");
    }
    // The alarm's pending intent at least (a content intent may add more).
    assert!(
        c.get("pending_intents").is_some_and(|n| *n >= 1),
        "{dropped}"
    );
    // Runtime receivers go with the stopped process or here.
    assert!(c.contains_key("receivers"), "{dropped}");
    assert!(wait_removed(&events, &mut after), "no NotificationRemoved");
    assert!(!counted(PACKAGE), "its counters stay after clear data");
    assert!(counted("org.example.other"));
    // Once sysd takes the reset off its list, no file has the state.
    wait_for("the reset on disk", || !pending.exists());
    assert!(
        !kept(&root),
        "the shortcut of {PACKAGE} is still in shortcuts.bin after clear data"
    );

    // Again, and the system server ends without a word: what was on disk
    // is there for the next one. Data cleared meanwhile is remembered and
    // dropped by the next one, before the app runs.
    run(&supervisor, &log);
    wait_for("the shortcut in shortcuts.bin again", || kept(&root));
    let pid = supervisor
        .host_pid(andruna_sysd::framework::SYSTEM_PACKAGE)
        .expect("the system server's process");
    let killed = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output()
        .expect("taskkill runs");
    assert!(killed.status.success(), "{killed:?}");
    wait_for("the end of the system server", || {
        supervisor.system_server().is_none()
    });
    assert!(kept(&root), "the killed system server lost the shortcut");
    assert!(matches!(
        andruna_sysd::pkg::clear_data(&ctx, PACKAGE, false),
        Response::DataCleared { .. }
    ));
    assert!(pending.exists(), "the reset is not remembered");

    // Then uninstall while it runs: dropped as well.
    let r = run(&supervisor, &log);
    let server = supervisor.system_server().expect("the system server runs");
    let dropped = server
        .wait_package_reset(PACKAGE, Duration::from_secs(10))
        .expect("the new system server answered package-reset");
    println!("after a kill: dropped {dropped}");
    let c = counts(&dropped);
    for kind in ["channels", "shortcuts"] {
        assert_eq!(c.get(kind), Some(&1), "{kind} in {dropped}");
    }
    wait_for("the remembered reset on disk", || !pending.exists());
    assert!(r.iter().any(|l| l == "job scheduled, pending 1"), "{r:?}");
    count();
    assert_eq!(
        andruna_sysd::pkg::uninstall(&ctx, PACKAGE, false),
        Response::Uninstalled
    );
    let dropped = server
        .wait_package_reset(PACKAGE, Duration::from_secs(10))
        .expect("the system server answered package-reset");
    println!("uninstall: dropped {dropped}");
    let c = counts(&dropped);
    for kind in ["notifications", "alarms", "jobs", "shortcuts"] {
        assert_eq!(c.get(kind), Some(&1), "{kind} in {dropped}");
    }
    assert!(wait_removed(&events, &mut after), "no NotificationRemoved");
    assert!(!counted(PACKAGE), "its counters stay after the uninstall");
    assert!(counted("org.example.other"));
    // Nothing of it fired.
    assert!(
        !reports(&log)
            .iter()
            .any(|l| l == "alarm fired" || l == "job ran"),
        "{:?}",
        reports(&log)
    );

    // The uninstall and the end at once: nothing of the app is left.
    let t = Instant::now();
    supervisor.shutdown();
    println!("shutdown: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    assert!(
        pending.exists() || !kept(&root),
        "the uninstalled app's shortcut would come back"
    );
    drop(_inputd);
    drop(sm);
}
