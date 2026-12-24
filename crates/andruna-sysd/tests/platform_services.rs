//! What music, video and media apps ask of the platform at start (ADR
//! 0128), end to end from an app (`tests/platform-app`): the storage cache
//! quota (StorageManager.getCacheQuotaBytes, Android's default), a default
//! network callback (onAvailable, then unregistered), the media store
//! (an empty MediaStore.Audio, its version, a picture saved as a pending
//! item, published, read back and deleted), the platform package `android` with its
//! one signature, and a MediaSession whose controller reaches its callback
//! and sees its metadata. Also: the boot class path loaded by path (a
//! read-only file of the system), the permission metadata a permission
//! screen shows (framework-res's and the app's own declarations), and a
//! launch by package, which opens the app's MAIN/INFO activity first. And
//! the system's libraries by path at `/system/lib64` (ADR 0219), the
//! process's name in `/proc/<pid>/cmdline` (issue 97), a protected
//! broadcast of the platform refused to the app, RenderScript's blur
//! intrinsic (ADR 0222), and the system's shared libraries and features
//! as a store app reads them.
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

const PACKAGE: &str = "org.andruna.platform";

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

/// The app's "platform: " reports in sysd's log.
fn reports(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let pkg = format!("package={PACKAGE} ");
    text.lines()
        .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
        .filter_map(|l| {
            let i = l.find("): platform: ")? + "): platform: ".len();
            let v = &l[i..];
            Some(v.strip_suffix('"').unwrap_or(v).to_string())
        })
        .collect()
}

#[test]
fn media_apps_get_what_they_ask_at_start() {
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
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "andruna-sysd-platform-services-{}",
        std::process::id()
    ));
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
        r"\\.\pipe\Andruna.binder.platform-services.{}",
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
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\platform-app\platform.apk");
    store.install(&[apk]).expect("install");

    let t = Instant::now();
    supervisor.start(PACKAGE).expect("start");
    let end = Instant::now() + Duration::from_secs(180);
    let r = loop {
        let r = reports(&log);
        if r.iter().any(|l| l == "done") {
            break r;
        }
        assert!(Instant::now() < end, "the app did not finish: {r:?}");
        std::thread::sleep(Duration::from_millis(50));
    };
    println!(
        "platform services: {:.1} ms: {r:?}",
        t.elapsed().as_secs_f64() * 1e3
    );
    for want in [
        // StorageStatsService.DEFAULT_QUOTA.
        "quota 67108864",
        "callback available true unregistered",
        // The three columns asked for, no rows.
        "mediastore rows 0 columns 3",
        "mediastore version true",
        // An item of the app's own, in its shared storage (ADR 0128).
        concat!(
            "mediastore image hidden true updated 1 path /sdcard/Pictures/Probe/probe.jpg",
            " size true same true file true refused yes deleted 1 gone true"
        ),
        // FileChannel.transferTo, FileUtils.copy from a pipe, fallocate.
        "files channel true pipe true space 1048576",
        "platform uid 1000 signatures 1 signers 1",
        "session play true metadata true title Song state 2 listed 1",
        // A launch by package opens the MAIN/INFO activity first.
        "opened InfoActivity info true",
        "launch .InfoActivity info true launcher .MainActivity",
        // The system's shared libraries and features, the OpenGL ES
        // version as getDeviceConfigurationInfo gives it.
        "system libraries [org.apache.http.legacy] webview true gles 30000 same true",
        // The touchscreen, keyboard and navigation of a process without a
        // window: finger or none as the PC has it, never undefined.
        "system input touch true same true navigation 1 keyboard 2",
        // The boot class path is the system's: readable, not writable, so
        // ART loads it by path for an app of target 36.
        "bootpath /apex/com.android.art/javalib/core-oj.jar readable true writable false loader true",
        // The system's libraries at their Android path (ADR 0219).
        concat!(
            "systemlibs libc.so true libdl.so true libm.so true liblog.so true",
            " libz.so true libandroid.so true libjnigraphics.so true libEGL.so true",
            " libGLESv2.so true dir true"
        ),
        // The process's name in /proc/<pid>/cmdline, as the framework set
        // it (issue 97).
        "process org.andruna.platform main true application org.andruna.platform",
        // RenderScript's blur on the CPU reference driver; BLAS is not
        // built (ADR 0222).
        "renderscript blur true blas unavailable",
        // ICU's character data (issue 154): Alef is right to left (1).
        "characters mirror )a directions 0 1",
        // Permission metadata from framework-res and the app's manifest.
        "permission camera android label true description true dangerous true group android.permission-group.UNDEFINED",
        "permission group android label true icon true all true own true",
        concat!(
            "permission own org.andruna.platform label Probe permission signature true",
            " group org.andruna.platform.group.PROBE members 1 unknown not found"
        ),
        // framework-res's protected broadcasts are refused to an app.
        "protected boot refused yes own sent true",
    ] {
        assert!(r.iter().any(|l| l == want), "{want:?} missing in {r:?}");
    }
    assert!(!r.iter().any(|l| l.contains(" failed ")), "{r:?}");
    // The platform package is described, never parsed: the legacy parser
    // refuses framework-res, and an app's broadcast once made it try (and
    // log the refusal) on every broadcast.
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !text.contains("cannot parse /system/framework/framework-res.apk"),
        "the system server parsed framework-res"
    );

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
}
