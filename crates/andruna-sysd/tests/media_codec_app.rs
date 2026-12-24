//! MediaCodec, MediaExtractor, MediaCodecList and MediaPlayer in an app
//! process (ADR 0150): `tests/media-codec-app` decodes assets/clip.mp4 (30 H.264
//! frames at 30 fps whose gray level names the frame, and an AAC 1000 Hz
//! tone, made with Windows' own encoders by `andruna-audio clip`). The video
//! track is decoded in synchronous mode to ByteBuffers and to a
//! SurfaceTexture's Surface (read back with OpenGL ES), the audio track in
//! callback mode; the test checks the frames, their times and levels, the
//! tone, the codec list, the honest failure for a type without a decoder,
//! the extractor on a MediaDataSource, and MediaPlayer: playing to
//! completion, seekTo, looping, a MediaDataSource source, the calls before
//! it is prepared and while it prepares, and one player after another.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs, with this
//! branch's libmedia_jni.so in the framework (cargo xtask guest-dev
//! framework, or the farm); skipped without it unless
//! `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.mediacodec";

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

/// The "mc: " reports of `package` in sysd's log (its app output).
fn reports(log: &Path, package: &str) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let pkg = format!("package={package} ");
    text.lines()
        .filter(|l| l.contains("event=app_output") && l.contains(&pkg))
        .filter_map(|l| {
            let i = l.find("): mc: ")? + "): mc: ".len();
            let v = &l[i..];
            Some(v.strip_suffix('"').unwrap_or(v).to_string())
        })
        .collect()
}

/// Starts `package` and waits until it reports "done"; its reports of this
/// run.
fn run(supervisor: &Arc<Supervisor>, log: &Path, package: &str) -> Vec<String> {
    let before = reports(log, package).len();
    if supervisor.host_pid(package).is_some() {
        supervisor.stop(package).unwrap();
        let t = Instant::now();
        while supervisor.host_pid(package).is_some() {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "{package} did not stop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    supervisor.start(package).expect("start");
    let end = Instant::now() + Duration::from_secs(240);
    loop {
        let r: Vec<String> = reports(log, package).into_iter().skip(before).collect();
        if let Some(f) = r.iter().find(|l| l.starts_with("failed")) {
            panic!("{package}: {f} (reports: {r:?})");
        }
        if r.iter().any(|l| l == "done") {
            return r;
        }
        assert!(Instant::now() < end, "{package} did not finish: {r:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The number after `key` in a report.
fn num(line: &str, key: &str) -> i64 {
    let mut w = line.split(' ');
    while let Some(x) = w.next() {
        if x == key {
            return w.next().and_then(|v| v.parse().ok()).unwrap_or(i64::MIN);
        }
    }
    panic!("{key} missing in {line:?}");
}

#[test]
fn an_app_decodes_and_plays_audio_and_video() {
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
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-mediacodec-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.mediacodec.{}",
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
    let apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\media-codec-app\media_codec.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);

    let t = Instant::now();
    let r = run(&supervisor, &log, PACKAGE);
    println!("media: {:.1} s: {r:#?}", t.elapsed().as_secs_f64());
    let find = |prefix: &str| {
        r.iter()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix:?} missing in {r:?}"))
            .clone()
    };

    // The list has this PC's H.264 and AAC decoders and encoders.
    let list = find("decoders ");
    assert!(list.ends_with(" avc true aac true"), "{list}");
    assert_eq!(find("find avc "), "find avc true");
    assert_eq!(find("encoders "), "encoders video/avc audio/mp4a-latm");
    // Windows' AAC encoder has no 16 kHz.
    assert_eq!(
        find("find encoder "),
        "find encoder c2.andruna.avc.encoder null"
    );
    assert_eq!(find("tracks "), "tracks 2 audio/mp4a-latm video/avc");

    // Every frame, at 1/30 s steps, each at its own gray level.
    let format = find("video format ");
    assert!(format.starts_with("video format 160x120 "), "{format}");
    assert_eq!(num(&format, "color"), 21, "{format}");
    let video = find("video frames ");
    assert_eq!(num(&video, "frames"), 30, "{video}");
    assert_eq!(num(&video, "first"), 0, "{video}");
    assert!(
        (966_000..=967_000).contains(&num(&video, "last")),
        "{video}"
    );
    assert!(video.contains(" times ok "), "{video}");
    // Levels are 5 apart: within 2 names the frame.
    assert!(num(&video, "error") <= 2, "{video}");
    assert_eq!(num(&video, "changes"), 1, "{video}");

    // configure() and start() after stop().
    assert_eq!(find("codec again "), "codec again true");

    // The tone, about 1 s of it, in callback mode.
    let audio = find("audio ");
    assert!(audio.starts_with("audio ended "), "{audio}");
    assert_eq!(num(&audio, "rate"), 48_000, "{audio}");
    assert!(
        (40_000..=56_000).contains(&num(&audio, "samples")),
        "{audio}"
    );
    assert!((980..=1020).contains(&num(&audio, "hz")), "{audio}");
    assert!(audio.ends_with("times ok"), "{audio}");

    // As Android's MediaCodec at the pinned tag: NAME_NOT_FOUND.
    assert_eq!(
        find("unknown type"),
        "unknown type IllegalArgumentException"
    );
    // An encoder without its flag, and an odd width (ADR 0258).
    assert_eq!(
        find("encoder refuses "),
        "encoder refuses IllegalArgumentException CodecException"
    );
    // The first picture and the one asked for are key frames.
    assert_eq!(find("encoded "), "encoded 30 configs 1 keys 0 20 ended");
    // That stream in an MP4 file, and what MediaMuxer does not write.
    assert_eq!(
        find("muxer refuses "),
        "muxer refuses IllegalStateException IllegalArgumentException"
    );
    assert_eq!(find("muxed "), "muxed 30 same rotation 270 keys 0 20");
    assert_eq!(
        find("decoded again "),
        "decoded again 30 times ok color error ok"
    );

    // An encoder's input surface: OpenGL's pictures upright, in their
    // colours and at the times given; only with COLOR_FormatSurface.
    assert_eq!(
        find("input surface "),
        "input surface drawn ok encoded 15 times ok decoded 15 color error ok \
         refuses IllegalStateException"
    );
    assert_eq!(
        find("persistent surface "),
        "persistent surface drawn ok encoded 15 times ok decoded 15 color error ok"
    );

    // MediaRecorder's surface: what is drawn while it is paused, and the
    // paused time, are not in the file.
    assert_eq!(
        find("recorded "),
        "recorded 30 tracks 1 drawn ok ok ok rotation 90 size 160x120 pause out \
         refuses IllegalStateException IOException RuntimeException"
    );

    // Objects released while another thread is inside a method of them: the
    // process lives on.
    // A PC without an audio output (CI's) gives no AudioTrack.
    let silent = std::fs::read_to_string(&log)
        .unwrap()
        .contains("cannot open the audio output (error -19");
    let want = if silent { " without a track" } else { "" };
    assert_eq!(find("releases "), format!("releases in use ok{want}"));

    // MediaPlayer: the size and duration, then the clip at its own pace.
    let p = find("player duration ");
    assert!(p.ends_with(" size 160x120"), "{p}");
    assert!((950..=1100).contains(&num(&p, "duration")), "{p}");
    let done = find("player completed ");
    let ms = num(&done, "after");
    assert!((900..=3000).contains(&ms), "{done}");
    assert!((100..=700).contains(&num(&done, "ms")), "{done}");

    // seekTo after the end. SEEK_CLOSEST: the rest of the clip from 500 ms
    // plays. seekTo(int) (SEEK_PREVIOUS_SYNC): from the sync sample before,
    // the clip's first frame, as Android's player does.
    let seek = find("player seek closest ");
    assert!(seek.starts_with("player seek closest completed "), "{seek}");
    assert!((450..=550).contains(&num(&seek, "position")), "{seek}");
    let after = num(&seek, "after");
    assert!((300..=800).contains(&after), "{seek}");
    // The position 200 ms after the seek. A busy PC starts the remaining
    // 500 ms late, by what the end came later; until then it stays at 500.
    let late = (after - 500).max(0);
    let expected = 500 + (200 - late).max(0);
    let ms = num(&seek, "ms");
    assert!((expected - 100..=expected + 100).contains(&ms), "{seek}");
    let sync = find("player seek sync ");
    assert!(sync.starts_with("player seek sync completed "), "{sync}");
    assert!((100..=300).contains(&num(&sync, "ms")), "{sync}");
    assert!((800..=1500).contains(&num(&sync, "after")), "{sync}");

    // Looping: no completion for 2.5 s of a 1 s clip, one after it is off.
    let looping = find("player looping ");
    assert!(
        looping.starts_with("player looping kept playing playing true "),
        "{looping}"
    );
    assert!((0..=1100).contains(&num(&looping, "position")), "{looping}");
    assert!(looping.ends_with(" then completed"), "{looping}");

    // A MediaDataSource: the extractor sees the same samples as with the
    // file descriptor, and MediaPlayer plays it.
    let ds = find("ds extractor ");
    assert_eq!(num(&ds, "video"), 30, "{ds}");
    let audio_samples = num(&ds, "audio");
    assert!(audio_samples > 40, "{ds}");
    assert!(
        ds.ends_with(&format!("fd video 30 audio {audio_samples}")),
        "{ds}"
    );
    let dsp = find("ds player duration ");
    assert!((950..=1100).contains(&num(&dsp, "duration")), "{dsp}");
    assert!(dsp.ends_with(" size 160x120"), "{dsp}");
    let dsd = find("ds player completed ");
    assert!((900..=3000).contains(&num(&dsd, "after")), "{dsd}");

    // Before a player is prepared start, pause, stop and seekTo throw
    // nothing; the app hears of each through an error event, as Android's
    // player reports INVALID_OPERATION. Only a released player throws.
    let errors = ["error -38/0"; 4].join(", ");
    assert_eq!(find("player idle: "), format!("player idle: {errors}"));
    assert_eq!(
        find("player with a source: "),
        format!("player with a source: {errors}")
    );
    assert_eq!(
        find("player preparing: "),
        "player preparing: calls end, start error -38/0, reset ends, then prepared"
    );
    assert_eq!(
        find("player prepared after a reset: "),
        "player prepared after a reset: given up: prepared"
    );
    assert_eq!(find("player started: "), "player started: completed");
    assert_eq!(
        find("player released: "),
        "player released: thrown, thrown, thrown, thrown, then nothing"
    );

    // The next player starts by itself when the first is at its end, and is
    // told so first; without a next one nothing follows.
    assert_eq!(
        find("next player refuses "),
        "next player refuses IllegalArgumentException IllegalStateException \
         IllegalArgumentException"
    );
    let next = find("next player: ");
    assert!(
        next.starts_with(
            "next player: b info 2, a completed, playing true, b completed, nothing after "
        ),
        "{next}"
    );
    let ms = num(&next, "after");
    assert!((1900..=5000).contains(&ms), "{next}");

    // To a SurfaceTexture's Surface: every frame arrives, at its gray.
    let surface = find("surface ");
    assert_eq!(num(&surface, "frames"), 30, "{surface}");
    assert_eq!(num(&surface, "shown"), 30, "{surface}");
    assert!(num(&surface, "error") <= 5, "{surface}");
    // Gray stays gray (wrong chroma would tint it by tens of levels).
    assert!(num(&surface, "spread") <= 8, "{surface}");
    assert!(surface.ends_with(" buffers null"), "{surface}");

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
}
