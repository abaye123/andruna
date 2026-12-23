//! The camera and the CAMERA runtime permission through the real guest
//! (ADR 0151): the test APK (tests/camera-app, targetSdk 36) reports the
//! camera features and the cameras the legacy API lists, cannot open a
//! camera without the permission, asks with `requestPermissions`, and this
//! test answers sysd's permission dialog as the manager would. The first
//! run is denied; the second is allowed "only this time" and receives
//! preview frames from the back camera through sysd's camera channel into
//! callback buffers and a TextureView whose pixels it reads back,
//! takes a JPEG picture, saves it through the media store and reads it
//! back, and opens the front camera; when that process
//! ends, the grant ends with it.
//!
//! Then, with an image allowed in place of a camera (ADR 0175), the user
//! chooses an image, uses the camera, and cancels: opening and closing the
//! cameras asks nothing, the first preview asks once, and a Cancel fails
//! that preview and the next camera's without another question.
//!
//! The cameras are synthetic (a back and a front one). With
//! `ANDRUNA_TEST_PC_CAMERA=1` the PC's own are used; when it has none the
//! app lists none and the capture is skipped and says so. Needs what
//! crates/andruna-sysd/tests/audio_app.rs needs; skipped without it unless
//! `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

use common::camera_image::{Asked, Source};
use common::synthetic_camera::{SyntheticCameras, pc_cameras_allowed};

const PACKAGE: &str = "org.andruna.camera";
const CAMERA: &str = "android.permission.CAMERA";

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

/// The app's events in sysd's log: "camera-app: <event> at <ms> ms".
fn events(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| {
            let s = l.split("camera-app: ").nth(1)?;
            Some(s.split(" at ").next()?.to_string())
        })
        .collect()
}

/// Starts the app, answers its permission dialog with `answer` as the
/// manager would, waits for "done" and stops it; returns the run's events.
/// With `source`, the user allows an image in place of a camera (ADR 0175)
/// and answers that whenever asked; the dialogs are counted in `asked`. The
/// app opens and closes every camera first, for which nothing is asked.
fn run(
    sup: &Arc<Supervisor>,
    log_file: &Path,
    answer: u16,
    source: Option<Source<'_>>,
    asked: &mut Asked,
) -> Vec<String> {
    let before = events(&std::fs::read_to_string(log_file).unwrap_or_default()).len();
    let (pid, _) = sup.start(PACKAGE).expect("start");
    let me = std::process::id();
    let t = Instant::now();
    let mut answered = false;
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(600) {
        if !answered || source.is_some() {
            let (_, claimed) = sup.dialogs().wait(me, Duration::from_millis(200));
            if let Some(c) = claimed {
                assert_eq!(c.package, PACKAGE);
                let first = *asked == Asked::default();
                if let Some(s) = source
                    && common::camera_image::answer(sup, me, &c, s, asked)
                {
                    assert!(answered, "asked for the source before the permission");
                    if first {
                        probed(log_file, before);
                    }
                    continue;
                }
                let DialogBody::Permission(p) = &c.body else {
                    panic!("not a permission dialog: {:?}", c.body);
                };
                assert_eq!(p.group, "android.permission-group.CAMERA");
                assert_eq!(p.permissions, vec![CAMERA.to_string()]);
                assert!(p.one_time, "the camera offers \"only this time\"");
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

/// The app had opened and closed every camera when it was first asked for
/// a source: the opens asked nothing.
fn probed(log_file: &Path, before: usize) {
    let t = Instant::now();
    loop {
        let log = std::fs::read_to_string(log_file).unwrap_or_default();
        let seen = events(&log).split_off(before);
        if seen.iter().any(|e| e.starts_with("probe ")) {
            return;
        }
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "asked when a camera was opened; seen {seen:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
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

#[test]
fn camera_is_asked_for_and_captured_through_sysd() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    let real = pc_cameras_allowed();
    let cameras = Arc::new(SyntheticCameras::new());
    // The features are those of the PC's own cameras.
    let pc_camera = !andruna_media::camera::panels().is_empty();
    let has_camera = !real || pc_camera;
    let mut asked = Asked::default();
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
        .join(format!("andruna-sysd-camera-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.camera.{}",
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
    if !real {
        sup.set_cameras(cameras.clone());
    }
    sup.enable_framework(FrameworkRuntime::new(
        binder.server().clone(),
        system
            .join("lib64")
            .is_dir()
            .then(|| std::path::absolute(&system).unwrap()),
        vec!["servicemanager.ready=true".into()],
    ));
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\camera-app\camera.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    assert!(report.record.permissions.iter().any(|p| p == CAMERA));
    let log_file = root.join("sysd.log");

    // Denied: no camera opens, before or after the question.
    println!("first run (Don't allow):");
    let seen = run(&sup, &log_file, choice::DENY, None, &mut asked);
    let features = find(&seen, "features ");
    let legacy = find(&seen, "legacy cameras=");
    if pc_camera {
        assert_eq!(features, "features any=true back=true front=true");
    } else {
        assert_eq!(features, "features any=false back=false front=false");
    }
    if has_camera {
        assert!(
            legacy.starts_with("legacy cameras=2 back:0 front:0"),
            "a PC camera is offered as back and front: {legacy}"
        );
        assert_eq!(
            find(&seen, "open before "),
            "open before threw Fail to connect to camera service"
        );
        assert_eq!(
            find(&seen, "open denied "),
            "open denied threw Fail to connect to camera service"
        );
    } else {
        eprintln!("no camera on this machine: the capture is not tested");
        assert_eq!(legacy, "legacy cameras=0");
    }
    assert_eq!(find(&seen, "permission "), "permission denied");
    assert_eq!(find(&seen, "result "), format!("result 9 {CAMERA}=denied"));
    assert_eq!(find(&seen, "permission after "), "permission after denied");
    let rec = store.get(PACKAGE).unwrap();
    assert!(!rec.runtime.is_granted(CAMERA));
    assert_eq!(rec.runtime.denials(CAMERA), 1);

    // Allowed only this time: frames arrive through sysd.
    println!("second run (Only this time):");
    let seen = run(&sup, &log_file, choice::ALLOW_ONCE, None, &mut asked);
    assert_eq!(find(&seen, "result "), format!("result 9 {CAMERA}=granted"));
    assert_eq!(find(&seen, "permission after "), "permission after granted");
    if has_camera {
        let back = find(&seen, "back ");
        // A camera Media Foundation reads slowly in a dim room (ADR 0151)
        // may give few of the 10 frames the app waits 60 s for; their
        // times still rise.
        assert!(num(back, "frames") >= 2, "frames arrive: {back}");
        assert!(back.contains("increasing=true"), "{back}");
        // A SurfaceHolder without a surface yet (issue 156).
        assert!(back.contains("holder=ok"), "{back}");
        assert!(
            back.contains("format=17 focus="),
            "NV21, a focus mode: {back}"
        );
        assert!(!back.contains("focused=never"), "autoFocus answers: {back}");
        // MediaRecorder with the camera as its source (ADR 0259).
        let video = find(&seen, "recorded ");
        assert!(num(video, "frames") >= 2, "a video: {video}");
        assert!(video.contains(" profiles=true "), "{video}");
        let word = |key: &str| {
            let w = video.split(' ').find_map(|w| w.strip_prefix(key));
            w.unwrap_or_else(|| panic!("no {key} in {video}"))
                .to_string()
        };
        assert_eq!(word("size="), word("profile="), "{video}");
        assert_eq!(
            word("released="),
            "start_failed.,start_called_in_an_invalid_state,",
            "a recording of a released camera: {video}"
        );
        if !real {
            // The 1280x720 preview has the 4:3 picture between black bars;
            // the 4:3 video of it is cropped to the picture, which the
            // 640x480 preview showed.
            assert!(
                (num(video, "luma") - num(back, "luma")).abs() <= 8,
                "the video shows the camera: {video}, {back}"
            );
            assert!(num(video, "preview") < num(video, "luma") - 20, "{video}");
        }
        // A preview frame through YuvImage.compressToJpeg shows the frame.
        assert!(back.contains(" yuv=true,"), "{back}");
        let yuv = back.split(" yuv=true,").nth(1).unwrap();
        let (size, diff) = yuv.split(' ').next().unwrap().split_once(',').unwrap();
        assert!(back.contains(&format!(" size={size} ")), "{back}");
        assert!(diff.parse::<u32>().unwrap() <= 12, "{back}");
        // The preview reaches the screen: the TextureView's pixels, read
        // back by the app, show the camera's picture (a lit scene is not
        // drawn black).
        // What the view shows matches the last frame on an 8x6 grid (the
        // newest frame may differ a little from the last callback's).
        assert!(
            num(back, "diff") <= 24,
            "the preview shows the frames: {back}"
        );
        if num(back, "luma") > 40 {
            assert!(num(back, "lit") >= 50, "the preview is drawn: {back}");
            assert!(num(back, "shown") > 16, "the preview is drawn: {back}");
        } else {
            println!(
                "  the scene is dark (luma {}): the drawn preview is not checked",
                num(back, "luma")
            );
        }
        assert!(back.contains("soi=true"), "a JPEG picture: {back}");
        // The rotation the app asked for, in the picture's EXIF block.
        assert_eq!(num(back, "orientation"), 8, "{back}");
        assert!(num(back, "jpeg") > 1000, "{back}");
        // The picture saved as camera apps save on Android 10 and later
        // (ADR 0128): a pending item in DCIM/Camera, hidden from queries,
        // its file written through the store, published, read back
        // through the store and through its path.
        let saved = find(&seen, "saved ");
        for want in [
            "uri=/external_primary/images/media/N ",
            "hidden=true",
            "pending_seen=true",
            "updated=1",
            "path=/sdcard/DCIM/Camera/IMG_andruna.jpg ",
            "dir=DCIM/Camera/ ",
            "name=IMG_andruna.jpg ",
            "store_same=true",
            "file_same=true",
            "second=IMG_andruna (1).jpg ",
            "deleted=1",
            "gone=true",
        ] {
            assert!(saved.contains(want), "{want}: {saved}");
        }
        assert_eq!(num(saved, "size"), num(back, "jpeg"), "{saved}");
        assert!(num(saved, "listed") >= 1, "{saved}");
        let file = sup
            .user_folders()
            .folder_of(PACKAGE, "DCIM")
            .unwrap()
            .join("Camera/IMG_andruna.jpg");
        let bytes = std::fs::read(&file).expect("the picture is in the app's shared storage");
        assert_eq!(bytes.len() as i64, num(back, "jpeg"));
        assert_eq!(bytes[..2], [0xff, 0xd8]);
        let front = find(&seen, "front ");
        assert!(num(front, "frames") >= 2, "frames arrive: {front}");
        assert!(front.contains("increasing=true"), "{front}");
        if !real {
            // The back camera focuses (ADR 0253): the callback comes once
            // the lens stands still, and stays there.
            assert!(
                back.contains(
                    "focus=auto modes=auto,continuous-picture,continuous-video focused=true"
                ),
                "{back}"
            );
            assert!(num(back, "focus_ms") >= 500, "{back}");
            assert!(
                front.contains("focus=fixed modes=fixed focused=true"),
                "{front}"
            );
            let lens = cameras.lens.lock().unwrap().clone();
            assert!(
                lens.starts_with(&["run".to_string(), "hold 40".to_string()]),
                "{lens:?}"
            );
        }
        // The setting is off: an open opens the device.
        assert!(real || cameras.opened() >= 4, "{}", cameras.opened());
        let log = std::fs::read_to_string(&log_file).unwrap();
        assert!(!log.contains("waits_for_start=true"));
        assert!(log.contains("event=camera_requested package=org.andruna.camera allowed=false"));
        assert!(log.contains("event=camera_requested package=org.andruna.camera allowed=true"));
    } else {
        find(&seen, "no camera");
    }
    // The process ended: so did "only this time".
    let rec = store.get(PACKAGE).unwrap();
    assert!(!rec.runtime.is_granted(CAMERA), "{:?}", rec.runtime);
    assert_eq!(rec.runtime.denials(CAMERA), 0);

    // The user allows an image in place of a camera (ADR 0175) and chooses
    // a test image: the camera "Andruna image" is listed after the PC's
    // cameras, and the app's preview and picture show the image. (The
    // features stay what the system server read when it started.)
    println!("third run (an image in place of the camera):");
    std::fs::create_dir_all(root.join("system")).unwrap();
    let settings = root.join("system").join("camera-settings.txt");
    std::fs::write(&settings, "image_in_place=yes\n").unwrap();
    let outside = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-camera-image-{}", std::process::id()));
    let (image_file, image) = common::camera_image::test_image(&outside);
    let opened = cameras.opened();
    let source = Some(Source::Image(&image_file));
    let seen = run(&sup, &log_file, choice::ALLOW_ONCE, source, &mut asked);
    assert_eq!(find(&seen, "result "), format!("result 9 {CAMERA}=granted"));
    let legacy = find(&seen, "legacy cameras=");
    if has_camera {
        assert!(
            legacy.starts_with("legacy cameras=3 back:0 front:0 back:0"),
            "the image camera after the PC camera: {legacy}"
        );
    } else {
        assert!(
            legacy.starts_with("legacy cameras=1 back:0"),
            "the image camera alone: {legacy}"
        );
    }
    let back = find(&seen, "back ");
    assert!(num(back, "frames") >= 2, "frames arrive: {back}");
    assert!(back.contains("increasing=true"), "{back}");
    assert!(
        num(back, "diff") <= 24,
        "the preview shows the frames: {back}"
    );
    assert!(
        num(back, "lit") >= 50,
        "the preview shows the image: {back}"
    );
    assert!(back.contains("soi=true"), "a JPEG picture: {back}");
    // The rotation the app asked for, in the picture's EXIF block.
    assert_eq!(num(back, "orientation"), 8, "{back}");
    let dir = sup
        .user_folders()
        .folder_of(PACKAGE, "DCIM")
        .unwrap()
        .join("Camera");
    let picture = common::camera_image::newest_file_of_size(&dir, num(back, "jpeg") as u64)
        .expect("the picture is in the app's shared storage");
    common::camera_image::assert_picture_shows(&std::fs::read(&picture).unwrap(), &image, 8);
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log.contains("event=camera_image_chosen package=org.andruna.camera width=800 height=600"),
        "sysd read the chosen image"
    );
    let _ = std::fs::remove_dir_all(&outside);
    if real {
        return;
    }
    assert_eq!(find(&seen, "probe "), "probe 0:read 1:read 2:read");
    // Once for the back camera (its preview and its picture), once for the
    // front one.
    assert_eq!(
        asked,
        Asked {
            questions: 2,
            pickers: 2
        }
    );
    assert_eq!(cameras.opened(), opened, "no PC camera was opened");
    assert!(log.contains("waits_for_start=true"));

    println!("fourth run (Use the camera):");
    asked = Asked::default();
    let source = Some(Source::Camera);
    let seen = run(&sup, &log_file, choice::ALLOW_ONCE, source, &mut asked);
    assert_eq!(find(&seen, "probe "), "probe 0:read 1:read 2:read");
    let back = find(&seen, "back ");
    assert!(num(back, "frames") >= 2, "frames arrive: {back}");
    assert!(back.contains(" size=640x480 "), "{back}");
    assert!(num(back, "diff") <= 24, "{back}");
    assert!(back.contains("soi=true"), "a JPEG picture: {back}");
    // The rotation the app asked for, in the picture's EXIF block.
    assert_eq!(num(back, "orientation"), 8, "{back}");
    let picture = common::camera_image::newest_file_of_size(&dir, num(back, "jpeg") as u64)
        .expect("the picture is in the app's shared storage");
    common::camera_image::assert_picture_shows(
        &std::fs::read(&picture).unwrap(),
        &cameras.picture,
        8,
    );
    assert!(num(find(&seen, "front "), "frames") >= 2);
    assert_eq!(
        asked,
        Asked {
            questions: 2,
            pickers: 0
        }
    );
    // The back camera three times (the preview's size, the picture's, the
    // video), the front one once; none for the probe.
    assert_eq!(cameras.opened(), opened + 4);

    // Cancel: the legacy API's own error, and the fallback to the next
    // camera gets it without another question.
    println!("fifth run (Cancel):");
    asked = Asked::default();
    let start = std::fs::read_to_string(&log_file).unwrap().len();
    let source = Some(Source::Cancel);
    let seen = run(&sup, &log_file, choice::ALLOW_ONCE, source, &mut asked);
    assert_eq!(find(&seen, "probe "), "probe 0:read 1:read 2:read");
    let failed = "threw java.lang.RuntimeException: startPreview failed";
    assert_eq!(find(&seen, "back "), format!("back {failed}"));
    assert_eq!(find(&seen, "front "), format!("front {failed}"));
    assert_eq!(
        asked,
        Asked {
            questions: 1,
            pickers: 0
        }
    );
    // The video's open comes right after the Cancel and is refused with it.
    assert!(find(&seen, "recorded ").contains("Camera initialization failed"));
    assert_eq!(cameras.opened(), opened + 4);
    let log = std::fs::read_to_string(&log_file).unwrap().split_off(start);
    // Three for the probe, then each camera again at the default size and at
    // the preview size the app sets.
    assert_eq!(log.matches("event=camera_opened").count(), 7, "{log}");
    assert_eq!(log.matches("event=camera_not_started").count(), 2);
    assert_eq!(log.matches("event=camera_closed").count(), 7);
    assert_eq!(log.matches("event=camera_started").count(), 0);

    // Each run was stopped while it closed and opened again at once: the
    // system server says nothing more of a process that has ended.
    let log = std::fs::read_to_string(&log_file).unwrap();
    for (at, _) in log.match_indices("event=host_exited package=org.andruna.camera ") {
        let pid = log[at..]
            .split(' ')
            .find_map(|w| w.strip_prefix("pid="))
            .unwrap();
        let late = format!("event=task_empty package=org.andruna.camera pid={pid}");
        assert!(
            !log[at..].lines().any(|l| l.ends_with(&late)),
            "{pid} ended before: {late}"
        );
    }
}
