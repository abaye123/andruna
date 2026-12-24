//! Bluetooth through the real guest (ADR 0135): the test APK
//! (tests/bluetooth-app, targetSdk 36) reports the Bluetooth features and
//! the adapter, is refused bonded devices and scanning without the
//! permissions, asks for BLUETOOTH_SCAN and BLUETOOTH_CONNECT (this test
//! answers sysd's permission dialog as the manager would: allow), then
//! lists the bonded devices, scans for 8 s (and once filtered to one
//! device) and connects to the first bonded LE device.
//!
//! What it can expect follows this PC: with no radio the adapter is null
//! and no feature is declared; the bonded devices are Windows' paired ones
//! (andruna-bluetooth's list); advertisements and a reachable LE device
//! depend on what is nearby, so the scan and GATT lines are reported, and
//! checked when there is something to check.
//!
//! Needs what crates/andruna-sysd/tests/audio_app.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.bluetooth";
const SCAN: &str = "android.permission.BLUETOOTH_SCAN";
const CONNECT: &str = "android.permission.BLUETOOTH_CONNECT";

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

/// The app's events in sysd's log: "bluetooth-app: <event> at <ms> ms".
fn events(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| {
            let s = l.split("bluetooth-app: ").nth(1)?;
            Some(s.split(" at ").next()?.to_string())
        })
        .collect()
}

/// Starts the app, answers its permission dialog with `answer` as the
/// manager would, waits for "done" and stops it; returns the run's events.
fn run(sup: &Arc<Supervisor>, log_file: &Path, answer: u16) -> Vec<String> {
    let before = events(&std::fs::read_to_string(log_file).unwrap_or_default()).len();
    let (pid, _) = sup.start(PACKAGE).expect("start");
    let me = std::process::id();
    let t = Instant::now();
    let mut answered = false;
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(150) {
        if !answered && !seen.iter().any(|e: &String| e == "adapter null") {
            let (_, claimed) = sup.dialogs().wait(me, Duration::from_millis(200));
            if let Some(c) = claimed {
                assert_eq!(c.package, PACKAGE);
                let DialogBody::Permission(p) = &c.body else {
                    panic!("not a permission dialog: {:?}", c.body);
                };
                assert_eq!(p.group, "android.permission-group.NEARBY_DEVICES");
                assert_eq!(p.permissions, vec![SCAN.to_string(), CONNECT.to_string()]);
                assert!(!p.one_time, "nearby devices offer no \"only this time\"");
                sup.dialogs().shown(me, c.id).unwrap();
                sup.dialogs().finish(me, c.id, answer).unwrap();
                answered = true;
            }
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
        let log = std::fs::read_to_string(log_file).unwrap_or_default();
        assert!(
            !log.contains(&format!("event=app_crashed package={PACKAGE}")),
            "the app crashed:\n{log}"
        );
        seen = events(&log).split_off(before);
        if seen.iter().any(|e| e == "done") {
            break;
        }
    }
    for e in &seen {
        println!("  {e}");
    }
    assert!(
        answered || seen.iter().any(|e| e == "adapter null"),
        "no permission dialog within 150 s; seen {seen:?}"
    );
    assert!(seen.iter().any(|e| e == "done"), "no `done`; seen {seen:?}");
    sup.stop(PACKAGE).expect("stop");
    assert!(
        sup.wait_exit(PACKAGE, pid, Duration::from_secs(30))
            .is_some(),
        "the app did not end"
    );
    seen
}

fn find<'a>(seen: &'a [String], prefix: &str) -> &'a str {
    seen.iter()
        .find(|e| e.starts_with(prefix))
        .unwrap_or_else(|| panic!("no `{prefix}`; seen {seen:?}"))
}

/// The number after `key=` in `line`.
fn num(line: &str, key: &str) -> i64 {
    line.split(' ')
        .find_map(|w| w.strip_prefix(&format!("{key}=")))
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no {key}= in `{line}`"))
}

#[test]
fn the_app_uses_the_pcs_bluetooth_after_asking() {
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
    // What this PC has, through the calls sysd makes.
    let radio = andruna_bluetooth::adapter().unwrap();
    let paired = andruna_bluetooth::bonded().unwrap_or_default();
    println!(
        "this PC: adapter {radio:?}, {} paired devices",
        paired.len()
    );

    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-bluetooth-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.bluetooth.{}",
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
    // This test is about the PC's own radio; others have none.
    sup.set_bluetooth(Arc::new(andruna_bluetooth::win::Windows));
    sup.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\bluetooth-app\bluetooth.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    let log_file = root.join("sysd.log");

    let seen = run(&sup, &log_file, choice::ALLOW);
    // The PC's hardware features, as sysd measured them (ADR 0138).
    let hw = andruna_sysd::features::detect(None);
    assert_eq!(
        find(&seen, "hardware "),
        format!(
            "hardware pc=true touchscreen={} faketouch=true microphone={} gps={} camera={}",
            hw.touch_points > 0,
            hw.microphone,
            hw.gnss,
            hw.camera_back || hw.camera_front || hw.camera_external
        )
    );
    let Some(radio) = radio else {
        assert_eq!(
            find(&seen, "features "),
            "features bluetooth=false le=false"
        );
        assert!(seen.iter().any(|e| e == "adapter null"));
        return;
    };
    assert_eq!(
        find(&seen, "features "),
        format!(
            "features bluetooth={} le={}",
            radio.classic, radio.low_energy
        )
    );
    assert_eq!(
        find(&seen, "adapter "),
        format!(
            "adapter state={} enabled={}",
            if radio.on { 12 } else { 10 },
            radio.on
        )
    );
    // Without the permissions: refused, as on Android.
    assert_eq!(
        find(&seen, "bonded before "),
        "bonded before SecurityException"
    );
    if radio.on {
        assert_eq!(find(&seen, "scan before "), "scan before SecurityException");
    }
    assert_eq!(
        find(&seen, "result"),
        "result BLUETOOTH_SCAN=granted BLUETOOTH_CONNECT=granted"
    );
    // The PC's name; the address hidden as Android hides it.
    assert_eq!(find(&seen, "name "), "name true address 02:00:00:00:00:00");
    assert_eq!(
        seen.iter()
            .find_map(|e| e.strip_prefix("bonded ")?.parse::<i64>().ok())
            .expect("the bonded devices after the grant"),
        paired.len() as i64,
        "Windows' paired devices"
    );
    if radio.on {
        // The headphones and speakers among them, by their services and
        // Windows' audio endpoints (ADR 0268).
        for (profile, bit) in [
            ("a2dp", andruna_bluetooth::audio::A2DP),
            ("headset", andruna_bluetooth::audio::HEADSET),
        ] {
            let line = find(&seen, &format!("profile {profile} "));
            assert!(line.ends_with(" agrees=true"), "{line}");
            let with = paired.iter().filter(|b| b.audio & bit != 0);
            assert_eq!(num(line, "devices"), with.clone().count() as i64, "{line}");
            // Some may connect or disconnect while the app runs.
            println!(
                "{line}; connected now: {}",
                with.filter(|b| b.connected).count()
            );
        }
        assert_eq!(
            find(&seen, "gatt_server "),
            // BluetoothGatt.GATT_FAILURE.
            "gatt_server at_once=true added=257"
        );
        let scan = find(&seen, "scan devices=");
        assert_eq!(num(scan, "failed"), 0, "{scan}");
        if num(scan, "devices") > 0 {
            assert!(find(&seen, "filtered ").starts_with("filtered only=true"));
        }
    }
    let rec = store.get(PACKAGE).unwrap();
    assert!(rec.runtime.is_granted(SCAN) && rec.runtime.is_granted(CONNECT));
}
