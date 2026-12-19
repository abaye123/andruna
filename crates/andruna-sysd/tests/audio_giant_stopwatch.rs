//! Giant Stopwatch's tones through the production path (ADR 0114): the app
//! sweep's `omegacentauri.mobi.simplestopwatch` 1.31 (MIT) in its task
//! window. The app builds static AudioTracks (2000 Hz, 22050 Hz mono) in
//! onResume. With the window's focus, Volume Down (`common::keyboard`) sets
//! a 3 s start delay, Volume Up starts the stopwatch: after the countdown
//! the app plays its 600 ms start tone
//! (`stop(); reloadStaticData(); play()`). The test captures the default
//! output by loopback and checks the tone's frequency and length.
//!
//! Needs what tests/window_interaction.rs needs, the APK in the app
//! sweep's cache (`ANDRUNA_SWEEP_CACHE`, default `.cache/app-sweep`) and an
//! active audio output; skipped without them unless
//! `ANDRUNA_REQUIRE_AUDIO=1`. It opens a window on the desktop and plays a
//! short tone.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::android::keycode;
use andruna_compositor::sys::win;
use andruna_media::analysis::{self, Loopback};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

use common::keyboard::Keyboard;

const PACKAGE: &str = "omegacentauri.mobi.simplestopwatch";
const APK: &str = "omegacentauri.mobi.simplestopwatch_31.apk";
const SHA256: &str = "a3634375d4455dc6dbb8f5347970f7e0362d52bc3da1a92d4f4ecf7f13a18e1f";

fn skip(what: &str) {
    if std::env::var_os("ANDRUNA_REQUIRE_AUDIO").is_some() {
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

fn sha256(p: &Path) -> String {
    use std::process::Command;
    let o = Command::new("certutil")
        .args(["-hashfile", &p.display().to_string(), "SHA256"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase())
        .unwrap_or_default();
    o.lines().nth(1).unwrap_or("").replace(' ', "")
}

#[test]
fn giant_stopwatch_plays_its_start_tone() {
    let apk = std::env::var_os("ANDRUNA_SWEEP_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(".cache").join("app-sweep"))
        .join(APK);
    if !apk.is_file() || sha256(&apk) != SHA256 {
        skip(&format!(
            "{} is not in the app sweep's cache",
            apk.display()
        ));
        return;
    }
    if andruna_media::devices::default_device(false).is_none() {
        skip("no audio output on this machine");
        return;
    }
    let Some((art, _)) = common::guest() else {
        return;
    };
    let system = std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"));
    if let Err(e) = andruna_sysd::framework_files(&art) {
        skip(&format!("the framework is not staged: {e}"));
        return;
    }
    let Some(app) = common::app_exe_quiet() else {
        common::missing("andruna-app.exe");
        return;
    };
    let Some(sm_cfg) =
        ServiceManagerConfig::in_system_root(app.with_file_name("andruna-elf.exe"), &system)
            .filter(|c| c.elf_runner.is_file())
    else {
        skip("servicemanager or andruna-elf is not built");
        return;
    };
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-stopwatch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    eprintln!("log: {}", root.join("sysd.log").display());
    let layout = Layout::new(root.clone());
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);
    win::init_thread();

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.stopwatch.{}",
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
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);

    supervisor.start(PACKAGE).expect("start");
    let window = supervisor
        .windows()
        .window_of(PACKAGE)
        .expect("a task window");
    supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    supervisor
        .windows()
        .first_frame(window, Duration::from_secs(60))
        .expect("the first frame");
    // At its start the app shows a hint in a dialog for 5 seconds. As on
    // Android the dialog has the focus while it is up and takes the keys,
    // so they are pressed once its window is gone.
    let hint_gone = || {
        std::fs::read_to_string(root.join("sysd.log"))
            .is_ok_and(|l| l.contains(&format!("@andruna surface-remove {PACKAGE}")))
    };
    let shown = Instant::now();
    while !hint_gone() {
        assert!(
            shown.elapsed() < Duration::from_secs(20),
            "the app's hint dialog did not close"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // Android gives keys to the focused window only.
    let mut keyboard = Keyboard::new(&supervisor, window);
    keyboard.focus();
    std::thread::sleep(Duration::from_millis(500));

    let mut lb = Loopback::start().expect("loopback capture of the default output");
    lb.record(Duration::from_millis(300));
    // Idle: Volume Down cycles the start delay to 3 s; Volume Up starts.
    keyboard.press(keycode::VOLUME_DOWN);
    std::thread::sleep(Duration::from_millis(500));
    let t = Instant::now();
    keyboard.press(keycode::VOLUME_UP);
    lb.record(Duration::from_millis(5500));
    // Stop the stopwatch.
    keyboard.press(keycode::VOLUME_UP);
    println!("captured {} ms after the start", t.elapsed().as_millis());

    let log = std::fs::read_to_string(root.join("sysd.log")).unwrap_or_default();
    assert!(
        !log.contains(&format!("event=app_crashed package={PACKAGE}")),
        "the app crashed:\n{log}"
    );
    assert!(
        !log.contains("no audio output on this device"),
        "an AudioTrack was not created"
    );
    let s = lb.samples();
    let segs = analysis::segments(s, lb.rate, 0.005, 40);
    let mut start_tone = false;
    for &(a, b) in &segs {
        let part = &s[a..b];
        let f = analysis::frequency(part, lb.rate);
        let ms = (b - a) as f64 * 1000.0 / f64::from(lb.rate);
        println!(
            "sound at {:.3} s for {ms:.0} ms: {f:?} Hz, rms {:.4}",
            a as f64 / f64::from(lb.rate),
            analysis::rms(part)
        );
        if f.is_some_and(|f| (f - 2000.0).abs() < 20.0) && (ms - 600.0).abs() < 60.0 {
            start_tone = true;
        }
    }
    assert!(
        start_tone,
        "no 600 ms 2000 Hz start tone in the loopback capture"
    );

    supervisor.shutdown();
    drop(inputd);
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}
