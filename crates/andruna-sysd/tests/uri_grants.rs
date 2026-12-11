//! Grants of content addresses between apps through the real guest (ADR
//! 0196). org.andruna.grantowner (tests/uri-grants-app/owner) has a
//! provider that is not exported, as androidx's FileProvider, and shares
//! its files with org.andruna.grantclient, which has another certificate:
//! with grantUriPermission (one address, a prefix, persistable), with the
//! intent of a service start (a shared file in the clip data; EXTRA_OUTPUT,
//! into which the client writes a picture) and of an activity start (a
//! package to install). The client reaches what it was granted, in the mode
//! it was granted, until the activity or the service start that received it
//! ends or the owner revokes it, and nothing else; a signature permission
//! of the owner it requests is not its. Last, with the owner's process
//! ended, the client reads through its persisted grant: the system server
//! has the owner's process started for its provider.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const OWNER: &str = "org.andruna.grantowner";
const CLIENT: &str = "org.andruna.grantclient";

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

/// What an app said after `prefix` in sysd's log.
fn said(log: &str, prefix: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| Some(l.split(prefix).nth(1)?.trim_end_matches('"').to_string()))
        .collect()
}

/// Waits until an app said each of `want`; everything it said.
fn wait_for(log: &Path, prefix: &str, want: &[&str]) -> Vec<String> {
    let t = Instant::now();
    loop {
        let all = std::fs::read_to_string(log).unwrap_or_default();
        let got = said(&all, prefix);
        if want.iter().all(|w| got.iter().any(|g| g == w)) {
            return got;
        }
        for p in [OWNER, CLIENT] {
            assert!(
                !all.contains(&format!("event=app_crashed package={p}")),
                "{p} crashed; see {}",
                log.display()
            );
        }
        assert!(
            t.elapsed() < Duration::from_secs(150),
            "{prefix}not within 150 s: {:?}; said {got:#?}; log {}",
            want.iter()
                .filter(|w| !got.iter().any(|g| g == *w))
                .collect::<Vec<_>>(),
            log.display()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn apps_reach_only_the_addresses_they_are_granted() {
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
        .join(format!("andruna-sysd-uri-grants-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.uri-grants.{}",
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

    let apks = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\uri-grants-app");
    for (apk, package) in [("owner.apk", OWNER), ("client.apk", CLIENT)] {
        let report = store.install(&[apks.join(apk)]).expect("install");
        assert_eq!(report.record.package, package);
    }
    let private = "org.andruna.grantowner.PRIVATE".to_string();
    assert_eq!(store.refused(CLIENT), [private]);
    assert_eq!(
        store.refused(OWNER),
        [
            "android.permission.SYSTEM_ALERT_WINDOW",
            "android.permission.WRITE_SETTINGS"
        ]
    );

    let log = root.join("sysd.log");
    supervisor.start(OWNER).expect("start");
    let owner = wait_for(&log, "grant-owner: ", &["done"]);
    let failed: Vec<_> = owner.iter().filter(|s| s.starts_with("FAILED")).collect();
    assert!(failed.is_empty(), "{failed:#?}");
    assert!(
        owner.iter().filter(|s| s.starts_with("ok ")).count() >= 21,
        "{owner:#?}"
    );
    // The activity (also stopped, and with its instance released), the one
    // it passed a photo on to, which gets another as a result, and after
    // both.
    let client = wait_for(
        &log,
        "grant-client: ",
        &[
            "activity package update.apk:PK package",
            "activity photo one.jpg:one",
            "activity revoked denied",
            "stopped package update.apk:PK package",
            "released true",
            "released package update.apk:PK package",
            "second photo one.jpg:one",
            "second package denied",
            "second result three.jpg:three",
            "after both denied",
            "after the result denied",
        ],
    );
    eprintln!("{owner:#?}\n{client:#?}");

    // The owner does not run: its provider has it started.
    for p in [OWNER, CLIENT] {
        if let Some(pid) = supervisor.host_pid(p) {
            supervisor.stop(p).expect("stop");
            assert!(
                supervisor
                    .wait_exit(p, pid, Duration::from_secs(15))
                    .is_some(),
                "{p} did not end"
            );
        }
    }
    supervisor.start(CLIENT).expect("start the client");
    wait_for(
        &log,
        "grant-client: ",
        &["later kept list.txt:kept", "later photo denied"],
    );
    let all = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        all.contains(&format!(
            "event=background_start package={OWNER} reason=provider"
        )),
        "{OWNER} was not started for its provider"
    );
    // While the client uses the provider, the owner's process is needed: it
    // is not one that is only kept, and low memory does not end it. Once
    // released it is kept, and ends for memory.
    let pid = supervisor.host_pid(OWNER).expect("the owner runs");
    assert!(
        !supervisor.is_cached(OWNER),
        "{OWNER} is only kept while its provider is used"
    );
    supervisor.set_low_memory(true, 0);
    assert!(
        supervisor
            .wait_exit(OWNER, pid, Duration::from_secs(4))
            .is_none(),
        "{OWNER} ended while its provider was used"
    );
    supervisor.set_low_memory(false, 0);
    wait_for(
        &log,
        "grant-client: ",
        &["later still list.txt", "later released"],
    );
    assert_eq!(supervisor.host_pid(OWNER), Some(pid));
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while !supervisor.is_cached(OWNER) {
        assert!(
            std::time::Instant::now() < end,
            "{OWNER} still counts as used after its provider was released"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    supervisor.set_low_memory(true, 0);
    assert!(
        supervisor
            .wait_exit(OWNER, pid, Duration::from_secs(15))
            .is_some(),
        "{OWNER} did not end once nobody used its provider"
    );
    supervisor.set_low_memory(false, 0);

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}
