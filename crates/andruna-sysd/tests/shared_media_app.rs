//! Shared storage between apps through the real guest (ADR 0255, ADR 0256).
//! org.andruna.mediaowner (tests/shared-media-app/owner) has pictures and a
//! text in shared storage; org.andruna.mediaviewer, with another
//! certificate, says what it reaches of them: nothing without a permission,
//! the pictures with "photos and videos", which it changes and deletes only
//! as the user answers, everything with all files access, and nothing again
//! when the user takes it back. The owner's files stay when it is
//! uninstalled.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::DialogBody;
use andruna_ipc::choice;
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Context, Layout, Supervisor};

mod common;

const OWNER: &str = "org.andruna.mediaowner";
const VIEWER: &str = "org.andruna.mediaviewer";
const PHOTOS: &str = "android.permission-group.READ_MEDIA_VISUAL";
const ALL_FILES: &str = "android.permission.MANAGE_EXTERNAL_STORAGE";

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

/// Starts `package` and waits until it said `done`; answers each question
/// about files as `answers` says, in order. What it said in this run.
fn run(
    sup: &Arc<Supervisor>,
    log: &Path,
    package: &str,
    answers: &[(u8, u32, u16)],
    watching: impl Fn(),
) -> Vec<String> {
    let prefix = format!("media-{}: ", package.rsplit("media").next().unwrap());
    let read = || said(&std::fs::read_to_string(log).unwrap_or_default(), &prefix);
    let before = read().len();
    if let Some(pid) = sup.host_pid(package) {
        sup.stop(package).expect("stop");
        assert!(
            sup.wait_exit(package, pid, Duration::from_secs(15))
                .is_some()
        );
    }
    sup.start(package).expect("start");
    let me = std::process::id();
    let mut answers = answers.iter();
    let mut watched = false;
    let t = Instant::now();
    loop {
        if let (_, Some(c)) = sup.dialogs().wait(me, Duration::from_millis(200)) {
            let DialogBody::MediaRequest(d) = &c.body else {
                panic!("not the question about files: {:?}", c.body);
            };
            assert_eq!(c.package, package);
            let (action, count, answer) = answers.next().expect("one question too many");
            assert_eq!((d.action, d.count), (*action, *count), "{d:?}");
            sup.dialogs().shown(me, c.id).unwrap();
            sup.dialogs().finish(me, c.id, *answer).unwrap();
        }
        let got = read()[before..].to_vec();
        if !watched && got.iter().any(|l| l == "watching") {
            watched = true;
            watching();
        }
        if got.iter().any(|l| l == "done") {
            eprintln!("{prefix}{got:#?}");
            assert!(!got.iter().any(|l| l.starts_with("FAILED")), "{got:#?}");
            assert_eq!(answers.next(), None, "a question that was not asked");
            return got;
        }
        assert!(
            t.elapsed() < Duration::from_secs(240),
            "{prefix}not done within 240 s; said {got:#?}; log {}",
            log.display()
        );
    }
}

/// Each of `want` was said, in this order.
fn expect(got: &[String], want: &[&str]) {
    let mut rest = got.iter();
    for w in want {
        assert!(rest.any(|g| g == w), "no {w:?} (in its place) in {got:#?}");
    }
}

#[test]
fn apps_reach_each_others_files_as_the_user_allows() {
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
        .join(format!("andruna-sysd-shared-media-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.shared-media.{}",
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

    let apks = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\shared-media-app");
    for (apk, package) in [("owner.apk", OWNER), ("viewer.apk", VIEWER)] {
        let report = store.install(&[apks.join(apk)]).expect("install");
        assert_eq!(report.record.package, package);
    }
    let log = root.join("sysd.log");
    let nothing = || {};
    let view =
        |answers: &[_], watching: &dyn Fn()| run(&supervisor, &log, VIEWER, answers, watching);
    run(&supervisor, &log, OWNER, &[], nothing);
    let pictures = root.join(r"user-folders\Pictures\Andruna");
    let trip = pictures.join(r"Media owner\Trip");
    // It says where it was taken, as a camera's picture does.
    let pic = trip.join("pic.jpg");
    let jpeg = std::fs::read(&pic).expect("the owner's picture");
    let xmp = b"http://ns.adobe.com/xap/1.0/\0<x exif:GPSLatitude='31.7767N'/>";
    let length = (xmp.len() as u16 + 2).to_be_bytes();
    std::fs::write(
        &pic,
        [&jpeg[..2], &[0xFF, 0xE1], &length, xmp, &jpeg[2..]].concat(),
    )
    .unwrap();

    // Without a permission: its own.
    let without = [
        "manager false",
        "images: own.jpg",
        "files: own.jpg",
        "tree: none",
        "root lists it: false",
        "plan by path: FileNotFoundException ENOENT",
    ];
    let got = view(&[], &nothing);
    // First, at its first start only, changes to several items of its own.
    let bad = "bad selection: IllegalArgumentException";
    expect(
        &got,
        &[
            "batch: 7 2 1 true",
            "batch rows: b1.jpg=x,b2.jpg=x,b3.jpg=y",
            "batch refused: OperationApplicationException",
            "with a size: b1.jpg=5",
            "trashed: 1 b2.jpg=0,b3.jpg=0",
            "trash emptied: 1",
            "not trashed: b2.jpg=0,b3.jpg=0",
            "with a limit: IllegalArgumentException",
            bad,
            bad,
            bad,
            bad,
            "deep query: 0",
            "deleted: 1 1",
            "files left: 0",
        ],
    );
    expect(&got, &without);
    expect(&got, &["nothing of others"]);

    // Photos and videos.
    supervisor.set_permission(VIEWER, PHOTOS, true).unwrap();
    let added = || {
        std::fs::copy(trip.join("renamed.jpg"), trip.join("added.jpg")).unwrap();
    };
    let got = view(
        &[
            (5, 2, choice::DENY),
            (0, 1, choice::ALLOW),
            (5, 1, choice::ALLOW),
        ],
        &added,
    );
    expect(
        &got,
        &[
            "manager false",
            "images: cam.jpg,own.jpg,pic.jpg",
            "files: cam.jpg,own.jpg,pic.jpg",
            "tree: Media owner,Media viewer",
            "root lists it: true",
            "plan by path: FileNotFoundException ENOENT",
            "pic path /sdcard/Andruna/Media owner/Pictures/Trip/pic.jpg",
            "pic columns: 40x30 Pictures/Trip/ Trip image/jpeg",
            "pic by address: jpeg",
            "pic by path: jpeg",
            // It does not ask for ACCESS_MEDIA_LOCATION.
            "place by address: false",
            "place by path: false",
            "the original: UnsupportedOperationException",
            "thumbnail: true",
            "write by address: ask, true",
            "write by path: FileNotFoundException EACCES",
            "rename by path: false",
            "delete refused: 0",
            "images: cam.jpg,own.jpg,pic.jpg",
            "write allowed: -1",
            "write by address: written",
            "write another: ask, true",
            "rename by address: 1",
            "delete allowed: -1",
            "images after: own.jpg,renamed.jpg",
            "observed added.jpg",
        ],
    );
    assert!(
        !pictures
            .join(r"Media owner - Camera\Camera\cam.jpg")
            .exists()
    );
    assert!(!trip.join("pic.jpg").exists());

    // Taken back while it runs: its process ends, and all is as before,
    // also for the addresses and paths it kept.
    let pid = supervisor.host_pid(VIEWER).expect("the viewer runs");
    supervisor.set_permission(VIEWER, PHOTOS, false).unwrap();
    assert!(
        supervisor
            .wait_exit(VIEWER, pid, Duration::from_secs(15))
            .is_some()
    );
    let got = view(&[], &nothing);
    expect(&got, &without);
    expect(
        &got,
        &[
            "pic columns: no row",
            "pic by address: FileNotFoundException",
            "pic by path: FileNotFoundException ENOENT",
            "write by address: FileNotFoundException",
        ],
    );

    // All files: also the text, and to change without a question. The
    // owner's app is gone, its files are not.
    assert_eq!(
        andruna_sysd::pkg::uninstall(&ctx, OWNER, true),
        andruna_ipc::Response::Uninstalled
    );
    supervisor.set_permission(VIEWER, ALL_FILES, true).unwrap();
    let got = view(&[], &nothing);
    expect(
        &got,
        &[
            "manager true",
            "images: added.jpg,own.jpg,renamed.jpg",
            "files: added.jpg,own.jpg,plan.txt,renamed.jpg",
            "plan by path: plan",
            "delete by path: true",
            "files then: added.jpg,own.jpg,renamed.jpg",
        ],
    );
    assert!(trip.join("renamed.jpg").is_file());

    drop(ctx);
    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}
