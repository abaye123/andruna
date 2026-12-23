//! A change of Windows' languages reaches running apps (ADR 0139): the
//! system server's default locale list, the app's process, its activity
//! (created again, as it does not handle the change) and
//! ACTION_LOCALE_CHANGED (`tests/locales-app`). The test hands the
//! supervisor the new list, as sysd's watch of Windows' settings does, and
//! leaves the PC's languages alone.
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

const PACKAGE: &str = "org.andruna.locales";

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

/// The app's "loc: " reports in sysd's log.
fn reports(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let pkg = format!("package={PACKAGE} ");
    text.lines()
        .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
        .filter_map(|l| {
            let v = &l[l.find("): loc: ")? + "): loc: ".len()..];
            Some(v.strip_suffix('"').unwrap_or(v).to_string())
        })
        .collect()
}

/// The reports after the first `from` ones, once there are `n`, and a while
/// later so that one too many is seen. Sorted: the configuration comes from
/// one binder object and the broadcast from another.
fn next(log: &Path, from: usize, n: usize) -> Vec<String> {
    let end = Instant::now() + Duration::from_secs(120);
    while reports(log).len() < from + n && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(700));
    let mut r = reports(log).split_off(from);
    r.sort();
    r
}

#[test]
fn a_language_change_reaches_running_apps() {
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
    Layout::forbid_current_user();
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-live-locales-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.live-locales.{}",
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
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\locales-app\locales.apk");
    store.install(&[apk]).expect("install");
    supervisor.start(PACKAGE).expect("start");
    let said = |what: &str, tags: &str, dir: &str| {
        let first = tags.split(',').next().unwrap();
        format!("{what} config={tags} default={tags} java={first} {dir}")
    };

    // The PC's languages at first.
    let own = andruna_sysd::locales::current().join(",");
    let r = next(&log, 0, 1);
    assert!(
        r.len() == 1 && r[0].starts_with(&format!("activity config={own} default={own} ")),
        "{r:?}"
    );

    // French first, then Arabic, which is written from right to left.
    let mut seen = 1;
    for (tags, dir) in [("fr-FR,en-US", "ltr"), ("ar-EG,fr-FR", "rtl")] {
        let list: Vec<String> = tags.split(',').map(str::to_string).collect();
        let t = Instant::now();
        supervisor.locales_changed(&list);
        let want = [
            said("activity", tags, dir),
            "broadcast".to_string(),
            said("process", tags, dir),
        ];
        let r = next(&log, seen, want.len());
        println!("{tags}: within {:?}", t.elapsed());
        assert_eq!(r, want);
        seen += want.len();
        // The same list again is no change.
        supervisor.locales_changed(&list);
        assert_eq!(next(&log, seen, 0), [""; 0]);
    }

    // Windows' clock, and a week the user made start on Monday: Arabic
    // (Egypt) starts it on Saturday.
    supervisor.locales_changed(&["ar-EG-u-fw-mon".to_string()]);
    seen += next(&log, seen, 3).len();
    // The other clock than the PC's, then the PC's.
    let own = andruna_sysd::locales::clock().unwrap();
    for day24 in [!own, own] {
        let pattern = if day24 { "HH:mm" } else { "h:mm a" };
        supervisor.clock_changed(Some(day24));
        let r = next(&log, seen, 1);
        assert_eq!(r, [format!("clock {day24} {pattern} monday=true")]);
        seen += 1;
        // The same clock again is no change.
        supervisor.clock_changed(Some(day24));
        assert_eq!(next(&log, seen, 0), [""; 0]);
    }

    supervisor.shutdown();
    drop(inputd);
    drop(sm);
}
