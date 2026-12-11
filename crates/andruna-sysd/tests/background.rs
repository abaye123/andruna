//! Background work in another app's process through the real guest (ADR
//! 0104 amendment): the sender (tests/background-app/sender) sends an
//! ordered broadcast to the target's (tests/background-app/target)
//! manifest receiver while the target does not run. The system server asks
//! sysd for the target's process (`start-process`), sysd starts it without
//! a task window, and the receiver's result reaches the sender. The sender
//! then starts and binds the target's exported service in that process,
//! unbinds and stops it, and is refused its service that is not exported.
//! The target's process is cached then, and while memory is low the system
//! server has sysd end it (`kill-process`, ADR 0187, stage 8). Last, the sender's persisted job, due
//! after the test has stopped the sender, makes the job scheduler start the
//! sender's process again without a window (`start-process <package> job`).
//! The target's content provider asks for Choreographer while its
//! application is bound, as androidx's InitializationProvider does, and
//! gets a frame although the process has no window (ADR 0087, amendment
//! of 2026-12-06).
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs (the ART root
//! with the framework and andruna-services.jar, the system root, andruna-app);
//! skipped without them unless `ANDRUNA_REQUIRE_GUEST=1` /
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const SENDER: &str = "org.andruna.bgsender";
const TARGET: &str = "org.andruna.bgtarget";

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

/// An app's events in sysd's log: "<prefix>: <event> [pid=<pid>] at <ms> ms".
fn events(log: &str, prefix: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| {
            let s = l.split(prefix).nth(1)?;
            let (what, _) = s.split_once(" at ")?;
            Some(what.split(" pid=").next().unwrap_or(what).to_string())
        })
        .collect()
}

#[test]
fn broadcasts_and_services_start_another_apps_process() {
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
    // Inside the build tree, never outside the repository.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-background-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    eprintln!("log: {}", root.join("sysd.log").display());
    let layout = Layout::new(root.clone());
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.background.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    assert!(binder.servicemanager_ready());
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
    supervisor.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));

    let apks = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\background-app");
    for (apk, package) in [
        ("background-target.apk", TARGET),
        ("background-sender.apk", SENDER),
    ] {
        let report = store.install(&[apks.join(apk)]).expect("install");
        assert_eq!(report.record.package, package);
    }

    let t = Instant::now();
    supervisor.start(SENDER).expect("start");

    let sender_want = [
        "broadcast sent",
        "job scheduled true",
        "broadcast result 42 pong",
        "startService org.andruna.bgtarget.EchoService",
        "bindService true",
        "connected org.andruna.bgtarget.EchoService true",
        "stopService true",
        "by action org.andruna.bgtarget.EchoService",
        "by action stopped true",
        "no match null false",
        "private refused",
        "done",
    ];
    let target_want = [
        "choreographer",
        "frame",
        "receiver",
        "service created",
        "service started",
        "service bound",
        "service destroyed",
    ];
    let log_file = root.join("sysd.log");
    let mut log = String::new();
    let (mut sent, mut got) = (Vec::new(), Vec::new());
    while t.elapsed() < Duration::from_secs(180) {
        log = std::fs::read_to_string(&log_file).unwrap_or_default();
        sent = events(&log, "bg-sender: ");
        got = events(&log, "bg-target: ");
        if sender_want.iter().all(|w| sent.iter().any(|e| e == w))
            && target_want.iter().all(|w| got.iter().any(|e| e == w))
        {
            break;
        }
        for p in [SENDER, TARGET] {
            assert!(
                !log.contains(&format!("event=app_crashed package={p}")),
                "{p} crashed:\n{log}"
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    for w in sender_want {
        assert!(
            sent.iter().any(|e| e == w),
            "sender: no `{w}` within 180 s; seen {sent:?}"
        );
    }
    for w in target_want {
        assert!(
            got.iter().any(|e| e == w),
            "target: no `{w}` within 180 s; seen {got:?}"
        );
    }
    // The sender's process ends before its job is due (20 s after it was
    // scheduled): the job scheduler has to have it started again.
    let sender_pid = supervisor.host_pid(SENDER).expect("the sender runs");
    supervisor.stop(SENDER).expect("stop the sender");
    assert!(
        supervisor
            .wait_exit(SENDER, sender_pid, Duration::from_secs(15))
            .is_some(),
        "the sender did not end"
    );
    assert!(
        !sent.iter().any(|e| e == "job ran 7"),
        "the job ran before the sender was stopped; the test is too slow"
    );

    // The target ran only for its receiver and service: one process, no
    // activity, no window; its private service was never created.
    assert!(!got.iter().any(|e| e == "activity"), "{got:?}");
    assert!(
        !got.iter().any(|e| e == "private service created"),
        "{got:?}"
    );
    assert!(
        log.contains(&format!(
            "event=background_start package={TARGET} reason=broadcast"
        )),
        "no background start of {TARGET}"
    );
    assert!(
        log.contains(&format!(
            "level=info pid={} event=start_request package={TARGET} activity=\"\" source=system_server:broadcast client_pid=\"\" background=true",
            std::process::id()
        )),
        "no start request of {TARGET}"
    );
    assert_eq!(
        log.lines()
            .filter(|l| l.contains("event=host_started") && l.contains(&format!("package={TARGET}")))
            .count(),
        1,
        "the target started once"
    );
    let started = log
        .lines()
        .find(|l| l.contains("event=host_started") && l.contains(&format!("package={TARGET}")))
        .unwrap();
    assert!(started.contains("activity=(background)"), "{started}");
    let target_pid = supervisor.host_pid(TARGET).expect("the target runs");
    assert!(supervisor.runs_in_background(TARGET));

    // No receiver, its service stopped and unbound: it is cached, and ends
    // when the PC needs the memory.
    let cached = Instant::now();
    while !supervisor.is_cached(TARGET) {
        assert!(
            cached.elapsed() < Duration::from_secs(20),
            "a process with nothing to do is not cached"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    supervisor.set_low_memory(true, 0);
    let low = Instant::now();
    while supervisor.host_pid(TARGET) == Some(target_pid) {
        assert!(
            low.elapsed() < Duration::from_secs(20),
            "low memory did not end a cached process"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    supervisor.set_low_memory(false, 0);
    let log = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        log.contains(&format!(
            "event=kill_process package={TARGET} pid={target_pid} reason=memory"
        )),
        "no kill_process for {TARGET}"
    );
    println!("the cached process ended after {:?}", low.elapsed());

    // The job ran in a process sysd started for it, without a window.
    let job = Instant::now();
    let log = loop {
        let log = std::fs::read_to_string(&log_file).unwrap_or_default();
        if events(&log, "bg-sender: ").iter().any(|e| e == "job ran 7") {
            break log;
        }
        assert!(
            job.elapsed() < Duration::from_secs(90),
            "the job did not run; seen {:?}",
            events(&log, "bg-sender: ")
        );
        std::thread::sleep(Duration::from_millis(500));
    };
    assert!(
        log.contains(&format!(
            "event=background_start package={SENDER} reason=job"
        )),
        "no background start of {SENDER} for its job"
    );
    assert!(
        log.lines().any(|l| l.contains("event=host_started")
            && l.contains(&format!("package={SENDER}"))
            && l.contains("activity=(background)")),
        "the sender was not started without a window"
    );
    assert_ne!(supervisor.host_pid(SENDER), Some(sender_pid));

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}
