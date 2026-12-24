//! Audio capture and the RECORD_AUDIO runtime permission through the real
//! guest (ADR 0134): the test APK (tests/capture-app, targetSdk 36) starts
//! without the permission, so its AudioRecord stays uninitialized, its
//! AAudio input does not open and its OpenSL ES recorder is refused; it
//! asks with `requestPermissions`, and this test answers sysd's permission
//! dialog as the manager would. The first run is denied; the second run is
//! allowed "only this time" and records 500 ms on each of the three
//! through sysd's capture channel, then 2 s of float stereo AudioRecord and
//! 2 s of MediaRecorder into an M4A file (ADR 0176); when that process
//! ends, the grant ends with it. Between the two another app
//! (tests/mute-app) mutes the microphone and ends: its mute ends with it,
//! and the second run records sound (ADR 0273). Without an audio input the second run
//! expects Android's errors (AudioRecord uninitialized, MediaRecorder's
//! prepare throwing IOException), never silence.
//!
//! Needs what crates/andruna-sysd/tests/audio_app.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` /
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`. `ANDRUNA_REQUIRE_AUDIO=1` fails it on a
//! machine without an audio input.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.capture";
/// The app that mutes the microphone and ends.
const MUTER: &str = "org.andruna.mute";
const MIC: &str = "android.permission.RECORD_AUDIO";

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

/// The app's events in sysd's log: "capture-app: <event> at <ms> ms".
fn events(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| {
            let s = l.split("capture-app: ").nth(1)?;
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
    while t.elapsed() < Duration::from_secs(120) {
        if !answered {
            let (_, claimed) = sup.dialogs().wait(me, Duration::from_millis(200));
            if let Some(c) = claimed {
                assert_eq!(c.package, PACKAGE);
                let DialogBody::Permission(p) = &c.body else {
                    panic!("not a permission dialog: {:?}", c.body);
                };
                assert_eq!(p.group, "android.permission-group.MICROPHONE");
                assert_eq!(p.permissions, vec![MIC.to_string()]);
                assert!(p.one_time, "the microphone offers \"only this time\"");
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
    assert!(answered, "no permission dialog within 120 s; seen {seen:?}");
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
        .and_then(|v| v.split(':').next()?.parse().ok())
        .unwrap_or_else(|| panic!("no {key}= in `{line}`"))
}

/// Another app mutes the microphone, for every app, and ends without turning
/// it on again: that ends its mute.
fn muted_by_an_app_that_ends(sup: &Arc<Supervisor>, log_file: &Path) {
    let (pid, _) = sup.start(MUTER).expect("start");
    let t = Instant::now();
    let line = loop {
        let log = std::fs::read_to_string(log_file).unwrap_or_default();
        if let Some((_, l)) = log.split_once("mute-app: ") {
            break l.lines().next().unwrap_or_default().to_string();
        }
        assert!(t.elapsed() < Duration::from_secs(120), "no word of {MUTER}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(line.starts_with("muted false then true"), "{line}");
    let muted = sup
        .system_server()
        .expect("a system server")
        .microphone_muted();
    let becomes = |want: bool| {
        let t = Instant::now();
        while muted.load(Ordering::SeqCst) != want {
            assert!(t.elapsed() < Duration::from_secs(30), "not muted={want}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    becomes(true);
    sup.stop(MUTER).expect("stop");
    assert!(
        sup.wait_exit(MUTER, pid, Duration::from_secs(30)).is_some(),
        "{MUTER} did not end"
    );
    becomes(false);
}

#[test]
fn record_audio_is_asked_for_and_capture_goes_through_sysd() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    // Without a microphone the app still runs: every API must report
    // Android's error, never record silence (ADR 0176).
    let has_input = andruna_media::devices::default_device(true).is_some();
    if !has_input {
        if std::env::var_os("ANDRUNA_REQUIRE_AUDIO").is_some() {
            panic!("no audio input on this machine");
        }
        eprintln!("no audio input on this machine: expecting honest errors");
    }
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
        .join(format!("andruna-sysd-capture-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.capture.{}",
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
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\capture-app\capture.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    assert!(report.record.permissions.iter().any(|p| p == MIC));
    let log_file = root.join("sysd.log");

    // Denied: nothing captures, before or after the question.
    println!("first run (Don't allow):");
    let seen = run(&sup, &log_file, choice::DENY);
    assert_eq!(find(&seen, "permission "), "permission denied");
    assert!(find(&seen, "record before ").starts_with("record before uninitialized"));
    assert_eq!(
        find(&seen, "aaudio before "),
        "aaudio before open AAUDIO_ERROR_UNAVAILABLE"
    );
    assert_eq!(
        find(&seen, "opensl before "),
        "opensl before create result 11"
    );
    assert_eq!(find(&seen, "result "), format!("result 7 {MIC}=denied"));
    assert_eq!(find(&seen, "permission after "), "permission after denied");
    assert!(find(&seen, "record denied ").starts_with("record denied uninitialized"));
    let rec = store.get(PACKAGE).unwrap();
    assert!(!rec.runtime.is_granted(MIC));
    assert_eq!(rec.runtime.denials(MIC), 1);

    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\mute-app\mute.apk");
    assert_eq!(
        store.install(&[apk]).expect("install").record.package,
        MUTER
    );
    muted_by_an_app_that_ends(&sup, &log_file);

    // Allowed only this time: the three APIs record through sysd.
    println!("second run (Only this time):");
    let seen = run(&sup, &log_file, choice::ALLOW_ONCE);
    assert_eq!(find(&seen, "result "), format!("result 7 {MIC}=granted"));
    assert_eq!(find(&seen, "permission after "), "permission after granted");
    if !has_input {
        // Not "record before ", which is there with a microphone too.
        find(&seen, "record uninitialized");
        let float = find(&seen, "float ");
        assert!(
            float == "float min -1" || float == "float uninitialized",
            "{float}"
        );
        assert_eq!(
            find(&seen, "recorder "),
            "recorder prepare threw java.io.IOException"
        );
        let rec = store.get(PACKAGE).unwrap();
        assert!(!rec.runtime.is_granted(MIC), "{:?}", rec.runtime);
        return;
    }
    let record = find(&seen, "record frames=");
    assert!(record.contains("recording=true"), "{record}");
    assert_eq!(num(record, "rate"), 48_000);
    assert!(num(record, "frames") >= 19_200, "{record}");
    assert!(num(record, "min") > 0, "{record}");
    assert_eq!(num(record, "timestamp"), 0, "{record}");
    let aaudio = find(&seen, "aaudio frames=");
    assert!(num(aaudio, "frames") >= 19_200, "{aaudio}");
    let opensl = find(&seen, "opensl callbacks=");
    assert!(num(opensl, "callbacks") >= 30, "{opensl}");
    assert!(num(opensl, "position") >= 300, "{opensl}");
    // 2 s of float stereo at 16 kHz, converted by Windows' engine; a real
    // microphone is never exactly silent.
    let float = find(&seen, "float frames=");
    assert!(num(float, "frames") >= 30_000, "{float}");
    assert_eq!(num(float, "channels"), 2, "{float}");
    assert!(num(float, "rms_ppm") > 0, "{float}");
    // Muted by the app (ADR 0273): every frame comes, and none has sound.
    let muted = find(&seen, "muted frames=");
    assert!(num(muted, "frames") >= 14_000, "{muted}");
    assert_eq!(num(muted, "rms_ppm"), 0, "{muted}");
    let unmuted = find(&seen, "unmuted frames=");
    assert!(num(unmuted, "rms_ppm") > 0, "{unmuted}");
    // 2 s with MediaRecorder: an MPEG-4 file of AAC (about 32 KB at
    // 128 kbit/s; the floor leaves room for a quiet room's smaller frames).
    let recorder = find(&seen, "recorder bytes=");
    assert!(recorder.contains("box=ftyp"), "{recorder}");
    assert!(num(recorder, "bytes") > 4_000, "{recorder}");
    // Written while it is recorded, not at the end (ADR 0235).
    assert!(num(recorder, "during") > 1_000, "{recorder}");
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(log.contains("event=microphone_in_use package=org.andruna.capture active=true"));
    assert!(log.contains("event=microphone_in_use package=org.andruna.capture active=false"));
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(log.contains("event=capture_requested package=org.andruna.capture allowed=false"));
    assert!(log.contains("event=capture_requested package=org.andruna.capture allowed=true"));
    // The process ended: so did "only this time".
    let rec = store.get(PACKAGE).unwrap();
    assert!(!rec.runtime.is_granted(MIC), "{:?}", rec.runtime);
    assert_eq!(rec.runtime.denials(MIC), 0);
}
