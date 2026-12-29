//! What an app may ask of any Android device, asked through the real guest:
//! the test APK (tests/answers-app) asks for the space it can allocate, the
//! volume of a path, uids and targets of packages, the reasons its jobs
//! wait, whether the network is active and more, and logs the answers. An
//! unanswered call reads as 0, false or an empty list in the app, which for
//! these is a wrong answer and not a missing one.
//!
//! Needs what crates/andruna-sysd/tests/audio_app.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.answers";

/// Every question and Android's answer.
const ANSWERS: &[(&str, &str)] = &[
    ("volume of internal storage", "true"),
    ("volume of shared storage", "true"),
    ("allocatable", "free space"),
    ("allocate 1 MiB", "ok"),
    ("allocate more than there is", "IOException"),
    ("allocate a file", "1048576"),
    // Sizes are not measured (docs/plan/quality-debt.md).
    ("cache size", "IOException"),
    ("own uid", "true"),
    ("platform uid", "1000"),
    ("uid of no package", "NameNotFoundException"),
    ("own target", "true"),
    ("target of no package", "NameNotFoundException"),
    ("own groups", "[]"),
    ("groups of no package", "NameNotFoundException"),
    ("versioned", PACKAGE),
    ("own providers", "SecondProvider,FirstProvider"),
    ("another uid's providers", "none"),
    (
        "all providers",
        "SecondProvider,FirstProvider,OtherProcessProvider",
    ),
    ("sees the platform", "true"),
    ("sees no package", "NameNotFoundException"),
    (
        "canonical",
        "[org.andruna.answers, org.andruna.not.installed]",
    ),
    ("current", "[org.andruna.answers]"),
    ("schedule", "1 1 1"),
    // JobScheduler.PENDING_JOB_REASON_CONSTRAINT_MINIMUM_LATENCY (9),
    // _CONSTRAINT_DEVICE_IDLE (8) and _INVALID_JOB_ID (-2).
    ("reason", "9"),
    ("reasons", "[9, 8]"),
    ("reasons of no job", "[-2]"),
    ("jobs by namespace", "{null=2, other=1}"),
    ("network active", "true"),
    ("network activity listener", "ok"),
    ("connection owner", "true"),
    ("multipath", "true"),
    ("signal levels", "0 0 1 2 3 4 4 of 4"),
    ("2.4 GHz", "true"),
    ("user in the foreground", "true"),
    ("administrator", "true"),
    ("user running", "true"),
    // SurfaceFlinger's rates and the framework's velocity mapping.
    ("suggested frame rates", "60.0 90.0"),
    ("frame rates of velocities", "3"),
    ("input transfer token", "true"),
    ("a provider not created yet", "own"),
    ("bind a native service", "false"),
    ("start a native service", "null"),
    ("bind an isolated service", "true"),
    ("turn the freezer off", "SecurityException"),
    ("schedule a triggered job", "1"),
    ("runs without a change", "0"),
    ("runs after a change", "1"),
    (
        "told",
        "content://org.andruna.answers.first/items/7 org.andruna.answers.first",
    ),
];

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

/// The app's lines in sysd's log: "answers-app: <question>: <answer>".
fn answers(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| Some(l.split("answers-app: ").nth(1)?.trim_end()))
        // The end of the log's quoted value.
        .map(|l| l.strip_suffix('"').unwrap_or(l).to_string())
        .collect()
}

#[test]
fn an_app_gets_androids_answers() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system: PathBuf = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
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
    let Some(sm_cfg) = ServiceManagerConfig::in_system_root(
        std::env::var_os("ANDRUNA_ELF")
            .map(PathBuf::from)
            .unwrap_or_else(|| app.with_file_name("andruna-elf.exe")),
        &system,
    )
    .filter(|c| c.elf_runner.is_file()) else {
        framework_missing("servicemanager or andruna-elf is not built");
        return;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-answers-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.answers.{}",
        std::process::id()
    ))
    .unwrap();
    let _sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
    assert!(binder.servicemanager_ready());
    let store = Arc::new(andruna_sysd::open_store(&layout, false).unwrap());
    let sup = Arc::new(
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
    sup.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\answers-app\answers.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    let log_file = root.join("sysd.log");

    let (pid, _) = sup.start(PACKAGE).expect("start");
    let t = Instant::now();
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(150) {
        std::thread::sleep(Duration::from_millis(200));
        let log = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert!(
            !log.contains(&format!("event=app_crashed package={PACKAGE}")),
            "the app crashed:\n{log}"
        );
        seen = answers(&log);
        if seen.iter().any(|e| e == "done") {
            break;
        }
    }
    for e in &seen {
        println!("  {e}");
    }
    assert!(seen.iter().any(|e| e == "done"), "no `done`; seen {seen:?}");
    sup.stop(PACKAGE).expect("stop");
    assert!(
        sup.wait_exit(PACKAGE, pid, Duration::from_secs(30))
            .is_some(),
        "the app did not end"
    );

    let wrong: Vec<String> = ANSWERS
        .iter()
        .filter(|(question, answer)| !seen.contains(&format!("{question}: {answer}")))
        .map(|(question, answer)| {
            let got = seen
                .iter()
                .find_map(|s| s.strip_prefix(&format!("{question}: ")))
                .unwrap_or("(not asked)");
            format!("  {question}: {got} instead of {answer}")
        })
        .collect();
    assert!(wrong.is_empty(), "wrong answers:\n{}", wrong.join("\n"));
}
