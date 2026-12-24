//! The clipboard and the file picker from an app process (ADR 0073, ADR
//! 0074, ADR 0090): `tests/clipboard-files/clipfiles.apk` is installed
//! through sysd's store and started through the supervisor; its activity
//! copies Hebrew text with ClipboardManager and pastes it back (the system
//! server's `clipboard` service, sysd's broker, the Windows clipboard), then
//! asks for a document with ACTION_OPEN_DOCUMENT. The system server asks
//! sysd for a picker, which this test answers through sysd's dialog queue
//! as the manager would; the activity gets the document's URI in
//! onActivityResult and reads the file through the documents provider (the
//! handle sysd opened, adopted in the system server and passed by Binder).
//! Then it picks two documents at once (their result is ClipData only, as
//! DocumentsUI answers) and pictures with Android's photo picker (one, then
//! at most two of the three chosen) and with `ACTION_PICK`, asks for a role and to become a device
//! administrator, which Andruna declines without a screen (ADR 0215).
//!
//! The app shows no window, so the focus rule of the clipboard is given the
//! package here (a test stand-in for its window having the focus).
//!
//! Needs what `tests/headless.rs` needs (the framework in the ART root, the
//! system server's services jar, servicemanager); skipped without it unless
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`. Without an unlocked desktop Windows
//! refuses the clipboard; the paste is then checked only when
//! `ANDRUNA_REQUIRE_CLIPBOARD=1`. On a user's PC the test runs only with
//! `ANDRUNA_TEST_CLIPBOARD=1`: it replaces what the user copied.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.clipfiles";
const HEBREW: &str = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}, \u{5e2}\u{5d5}\u{5dc}\u{5dd}";
const DOCUMENT: &str =
    "\u{5de}\u{5e1}\u{5de}\u{5da} \u{5de}\u{5d4}\u{5d1}\u{5d3}\u{5d9}\u{5e7}\u{5d4}";
/// The second document of the picker of several.
const SECOND: &str = "second";
/// What the pictures hold (their type goes by the name).
const PICTURE: &str = "picture";

/// A picker the app opens: the types, whether it takes several, and what
/// the user chooses.
type Pick = (&'static [&'static str], bool, Vec<String>);

fn framework_missing(what: &str) -> bool {
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{what}");
    }
    eprintln!("skipped: {what}");
    true
}

fn system_root() -> PathBuf {
    std::env::var_os("ANDRUNA_SYSTEM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| common::repo().join(r"out\guest\x64\system-root"))
}

fn apk() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\clipboard-files\clipfiles.apk")
}

/// A red picture of 640 x 480, as the camera window writes one.
fn red_jpeg() -> Vec<u8> {
    let (width, height) = (640, 480);
    let image = andruna_media::camera_image::Image {
        width,
        height,
        bgra: [0, 0, 255, 255].repeat((width * height) as usize),
    };
    let nv12 = andruna_media::camera_image::letterbox_nv12(&image, width, height);
    andruna_media::camera::jpeg(&nv12, width, height, 90).unwrap()
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The app's lines ("clipfiles: ...") in sysd's log so far.
fn app_lines(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .filter_map(|l| l.find("clipfiles: ").map(|i| l[i + 11..].to_string()))
        .map(|l| l.trim_end_matches('"').to_string())
        .collect()
}

/// Waits for an app line starting with `prefix`.
fn wait_line(log: &Path, prefix: &str, timeout: Duration) -> String {
    let end = Instant::now() + timeout;
    loop {
        if let Some(l) = app_lines(log).into_iter().find(|l| l.starts_with(prefix)) {
            return l;
        }
        assert!(
            Instant::now() < end,
            "no `{prefix}` from the app; its lines: {:?}",
            app_lines(log)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn copy_paste_and_open_a_document_from_an_app() {
    if !common::may_use_the_clipboard() {
        return;
    }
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
        .join(format!("andruna-sysd-clipfiles-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let log = root.join("sysd.log");
    eprintln!("log: {}", log.display());
    let layout = Layout::new(root.clone());
    // The camera window also without a camera on this PC (ADR 0175).
    let settings = root.join("system").join("camera-settings.txt");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "image_in_place=yes\n").unwrap();
    let Some(config) = common::host_config(&root, &art, true) else {
        return;
    };
    common::stage_graphics(&system, &config.exe);
    let docs = root.join("user-files");
    std::fs::create_dir_all(&docs).unwrap();
    let file = docs.join("\u{5de}\u{5e1}\u{5de}\u{5da}.txt");
    std::fs::write(&file, DOCUMENT).unwrap();

    let binder = Binder::start(&format!(
        r"\\.\pipe\Andruna.binder.clipfiles.{}",
        std::process::id()
    ))
    .unwrap();
    let sm = KillOnDrop(
        binder
            .start_servicemanager(&sm_cfg, &root.join("servicemanager-root"))
            .expect("servicemanager starts"),
    );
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
    // The app has no window: its package is the focused one for the
    // clipboard's read rule.
    supervisor.clipboard().set_focus(Box::new(|p| p == PACKAGE));

    let second = docs.join("second.txt");
    std::fs::write(&second, SECOND).unwrap();

    // The manager: answers the app's picker with the document, its picker
    // of several documents with both, then the pickers of pictures.
    let dialogs = supervisor.dialogs().clone();
    let path = file.display().to_string();
    let path2 = second.display().to_string();
    let pictures: Vec<String> = ["1.png", "2.png", "3.png"]
        .iter()
        .map(|n| {
            let p = docs.join(n);
            std::fs::write(&p, PICTURE).unwrap();
            p.display().to_string()
        })
        .collect();
    let one = vec![pictures[0].clone()];
    let picks: Vec<Pick> = vec![
        (&["text/plain"], false, vec![path.clone()]),
        (&["text/plain"], true, vec![path, path2]),
        (&["image/*", "video/*"], false, one.clone()),
        (&["image/*"], true, pictures),
        (&["image/*"], false, one.clone()),
    ];
    let picture = red_jpeg();
    let picture_len = picture.len();
    let manager = std::thread::spawn(move || {
        let me = std::process::id();
        let end = Instant::now() + Duration::from_secs(240);
        for (types, multiple, answer) in picks {
            // Other dialogs (a crash report) are not the manager's test here.
            let claimed = loop {
                let left = end.saturating_duration_since(Instant::now());
                let (_, claimed) = dialogs.wait(me, left);
                let claimed = claimed.expect("the app's picker reached the dialog queue");
                if matches!(claimed.body, DialogBody::FilePicker(_)) {
                    break claimed;
                }
                eprintln!("not a picker: {:?}", claimed.body);
            };
            let DialogBody::FilePicker(p) = &claimed.body else {
                unreachable!()
            };
            assert_eq!(claimed.package, PACKAGE);
            assert_eq!(p.mime_types, types);
            assert_eq!(p.multiple, multiple);
            let pattern = if types[0] == "text/plain" {
                "*.txt"
            } else {
                "*.png"
            };
            assert!(
                p.patterns.contains(&pattern.to_string()),
                "{:?}",
                p.patterns
            );
            dialogs
                .finish_picked(me, claimed.id, answer)
                .expect("picker answered");
        }
        // The camera window (ADR 0240): a picture for the result, none, and
        // pictures for the app's own file and the media store.
        let next = || {
            let left = end.saturating_duration_since(Instant::now());
            let c = dialogs.wait(me, left).1.expect("a dialog");
            assert_eq!(c.package, PACKAGE);
            c
        };
        let take = |c: &andruna_sysd::dialogs::Claimed, picture: Option<&[u8]>| {
            let DialogBody::TakePicture(d) = &c.body else {
                panic!("not the camera window: {:?}", c.body);
            };
            assert!(d.image);
            dialogs.shown(me, c.id).unwrap();
            match picture {
                Some(p) => {
                    let path = Path::new(&d.folder).join("picture.jpg");
                    std::fs::write(&path, p).unwrap();
                    dialogs
                        .finish_picked(me, c.id, vec![path.display().to_string()])
                        .unwrap();
                }
                None => {
                    dialogs.finish(me, c.id, choice::DISMISSED).unwrap();
                }
            }
        };
        for taken in [true, false, true, true] {
            take(&next(), taken.then_some(picture.as_slice()));
        }
        // A chooser with the camera beside a file: each once.
        for camera in [true, false] {
            let c = next();
            let DialogBody::Chooser(d) = &c.body else {
                panic!("not the chooser: {:?}", c.body);
            };
            let offered: Vec<&str> = d.targets.iter().map(|t| t.activity.as_str()).collect();
            assert_eq!(
                offered,
                [andruna_sysd::chooser::CAMERA, andruna_sysd::chooser::FILES]
            );
            assert_eq!(d.title, "Upload");
            dialogs
                .finish(me, c.id, choice::chooser_target(u16::from(!camera)))
                .unwrap();
            let c = next();
            if camera {
                take(&c, Some(&picture));
            } else {
                assert!(matches!(c.body, DialogBody::FilePicker(_)), "{:?}", c.body);
                dialogs.finish_picked(me, c.id, one.clone()).unwrap();
            }
        }
    });

    store.install(&[apk()]).expect("install");
    let t = Instant::now();
    supervisor.start(PACKAGE).expect("start");
    let resumed = supervisor
        .wait_resumed(PACKAGE, Duration::from_secs(180))
        .expect("the activity resumed");
    eprintln!(
        "start to onResume: {:.1} ms",
        resumed.at.duration_since(t).as_secs_f64() * 1000.0
    );

    assert_eq!(
        wait_line(&log, "clip set", Duration::from_secs(30)),
        "clip set"
    );
    let got = wait_line(&log, "clip got ", Duration::from_secs(30));
    if got != format!("clip got {HEBREW}") {
        // Windows refuses the clipboard while the session is locked or on
        // a service desktop; the system server then reports it empty.
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_CLIPBOARD").is_none(),
            "pasted: {got}"
        );
        eprintln!("the clipboard was not available: {got}");
    }
    assert_eq!(
        wait_line(&log, "picker started", Duration::from_secs(30)),
        "picker started"
    );
    if manager.join().is_err() {
        panic!("the app's lines: {:?}", app_lines(&log));
    }
    let result = wait_line(&log, "picker result ", Duration::from_secs(60));
    assert!(
        result.starts_with("picker result 7 -1 content://org.andruna.documents/document/"),
        "{result}"
    );
    assert_eq!(
        wait_line(&log, "document", Duration::from_secs(60)),
        format!("document {DOCUMENT}")
    );
    // Several documents: ClipData only, no data, as DocumentsUI answers.
    assert_eq!(
        wait_line(&log, "many result ", Duration::from_secs(60)),
        format!("many result -1 data - clip 2 {DOCUMENT} {SECOND}")
    );
    // Something picks files and pictures, and says so when asked; nothing
    // here picks a contact.
    assert_eq!(
        wait_line(&log, "resolves ", Duration::from_secs(60)),
        "resolves true true 1 contacts false"
    );
    // One picture: the data and the ClipData, as PhotoPicker answers, to
    // read only. Several: the ClipData, no more than the app takes.
    for (request, data, count) in [
        ("photo", true, 1),
        ("photos", false, 2),
        ("gallery", true, 1),
    ] {
        assert_eq!(
            wait_line(&log, &format!("{request} result "), Duration::from_secs(60)),
            format!("{request} result -1 data {data} clip {count} image/png {PICTURE} read-only")
        );
    }
    assert_eq!(
        wait_line(&log, "limit result ", Duration::from_secs(60)),
        "limit result 0"
    );
    // A role and a device administrator: declined without a screen
    // (ADR 0215), as on a device that offers neither.
    assert_eq!(
        wait_line(&log, "role result ", Duration::from_secs(60)),
        "role result 0"
    );
    assert_eq!(
        wait_line(&log, "admin result ", Duration::from_secs(60)),
        "admin result 0"
    );
    // The camera app's side of ACTION_IMAGE_CAPTURE.
    for (prefix, line) in [
        ("camera resolves", "camera resolves true 1".to_string()),
        ("camera foreign", "camera foreign refused".into()),
        // 640 x 480 brought to the 50 x 1024 pixels of a result.
        ("camera small", "camera small -1 261x195 red".into()),
        ("camera closed", "camera closed 0 false".into()),
        (
            "camera file",
            format!("camera file -1 false {picture_len} 640x480 red"),
        ),
        (
            "camera media",
            format!("camera media -1 {picture_len} 640x480 red"),
        ),
        (
            "camera chosen",
            format!("camera chosen -1 false {picture_len} 640x480 red"),
        ),
        ("file chosen", format!("file chosen -1 {PICTURE}")),
    ] {
        assert_eq!(wait_line(&log, prefix, Duration::from_secs(60)), line);
    }
    assert!(
        !app_lines(&log).iter().any(|l| l.starts_with("request ")),
        "{:?}",
        app_lines(&log)
    );
    wait_line(&log, "onDestroy", Duration::from_secs(60));
    supervisor.shutdown();
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}

/// The test APK installs through sysd's store (parse, signature, records).
#[test]
fn clipfiles_apk_installs() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "andruna-sysd-clipfiles-install-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let layout = Layout::new(root.clone());
    let store = andruna_sysd::open_store(&layout, false).unwrap();
    let report = store.install(&[apk()]).expect("install");
    let r = &report.record;
    assert_eq!(r.package, PACKAGE);
    assert_eq!(r.target_sdk, 22);
    assert!(r.has_code);
    drop(store);
    let _ = std::fs::remove_dir_all(&root);
}
