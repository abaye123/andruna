//! Audio output through the real guest (ADR 0114): the test APK
//! (tests/audio-app) plays a 440 Hz tone on a streaming AudioTrack, an
//! 880 Hz tone on a static AudioTrack, a 660 Hz tone on a low-latency
//! AAudio stream with a data callback (its native library), DTMF 5 on a
//! ToneGenerator, a 990 Hz WAV file on a SoundPool, a 1210 Hz tone on an
//! OpenSL ES buffer queue player, a 1430 Hz WAV file on a MediaPlayer, an MP3
//! asset on a SoundPool (and an Ogg asset, which plays or fails honestly), a
//! an Ogg Vorbis asset on a MediaPlayer (ADR 0126), alarm tones on an
//! AudioTrack and on AAudio at the alarm stream's gain after a volume
//! change broadcast (ADR 0115), and 6 s media tones on an AudioTrack and on
//! AAudio that are ducked with a ramp while tests/audio-duck-app holds a
//! transient focus that may duck, in
//! an AppContainer through andruna-media's WASAPI
//! streams. The test captures the default output by loopback and checks
//! each tone's frequency and length in order, and the app's reports:
//! AudioManager's output facts and devices, positions, and the latency
//! each stream's timestamps give.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs (the ART root
//! with the framework and andruna-services.jar, the system root,
//! andruna-app) and an active audio output; skipped without them unless
//! `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1` /
//! `ANDRUNA_REQUIRE_AUDIO=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::input::{InputConfig, InputServices, InputSetup};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

use andruna_media::analysis::{self, Loopback};

mod common;

const PACKAGE: &str = "org.andruna.audio";
const DUCK: &str = "org.andruna.audioduck";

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

/// The app's events in sysd's log: "audio-app: <event> at <ms> ms".
fn events(log: &str) -> Vec<(String, u64)> {
    log.lines()
        .filter_map(|l| {
            let s = l.split("audio-app: ").nth(1)?;
            let (what, rest) = s.split_once(" at ")?;
            let ms = rest.split(' ').next()?.parse().ok()?;
            Some((what.to_string(), ms))
        })
        .collect()
}

#[test]
fn the_app_plays_through_audio_track_aaudio_and_tone_generator() {
    let Some((art, _)) = common::guest() else {
        return;
    };
    if andruna_media::devices::default_device(false).is_none() {
        if std::env::var_os("ANDRUNA_REQUIRE_AUDIO").is_some() {
            panic!("no audio output on this machine");
        }
        eprintln!("skipped: no audio output on this machine");
        return;
    }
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
        .join(format!("andruna-sysd-audio-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.audio.{}",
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

    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\audio-app\audio.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    let duck_apk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\audio-duck-app\duck.apk");
    store.install(&[duck_apk]).expect("install the duck app");
    let mut duck_started = false;
    let mut volume_step = false;
    let mut master_before = None;

    let mut lb = Loopback::start().expect("loopback capture of the default output");
    let t = Instant::now();
    supervisor.start(PACKAGE).expect("start");

    let log_file = root.join("sysd.log");
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(180) {
        lb.poll();
        let log = std::fs::read_to_string(&log_file).unwrap_or_default();
        seen = events(&log);
        if !volume_step
            && seen
                .iter()
                .any(|(e, _)| e == "waiting for the music volume")
        {
            // Windows' output volume by one media step (1/15) and back once
            // the app reports the broadcast: the audio service hears it
            // through IAudioEndpointVolumeCallback (ADR 0115).
            if let Some((v, _)) = andruna_media::devices::master(None, None) {
                master_before = Some(v);
                let step = if v > 0.5 { -1.0 / 15.0 } else { 1.0 / 15.0 };
                andruna_media::devices::master(Some(v + step), None);
            }
            volume_step = true;
        }
        if !duck_started && seen.iter().any(|(e, _)| e == "long tone started") {
            // A second app takes a transient focus that may duck.
            std::thread::sleep(Duration::from_millis(1000));
            supervisor.start(DUCK).expect("start the duck app");
            duck_started = true;
        }
        if seen
            .iter()
            .any(|(e, _)| e == "done" || e.starts_with("failed"))
        {
            break;
        }
        assert!(
            !log.contains(&format!("event=app_crashed package={PACKAGE}")),
            "the app crashed:\n{log}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Some(v) = master_before {
        andruna_media::devices::master(Some(v), None);
    }
    lb.record(Duration::from_millis(300));
    for (e, ms) in &seen {
        println!("{ms:>8} ms  {e}");
    }
    let find = |prefix: &str| {
        seen.iter()
            .find(|(e, _)| e.starts_with(prefix))
            .map(|(e, _)| e.clone())
            .unwrap_or_else(|| panic!("no `{prefix}` within 180 s; seen {seen:?}"))
    };
    find("done");
    let out = find("output rate ");
    assert!(!out.contains("null"), "{out}");
    find("output device type ");
    assert!(find("track state ").starts_with("track state 1 "));
    // 0.8 s at 48 kHz (76800 shorts), every frame presented.
    let track = find("track done ");
    assert!(track.contains("wrote 76800 position 38400"), "{track}");
    let stat = find("static done ");
    assert!(stat.contains("wrote 19200 position 19200"), "{stat}");
    let aa = find("aaudio ");
    assert!(aa.contains("start AAUDIO_OK"), "{aa}");
    assert!(aa.contains("performance 12"), "{aa}");
    assert!(find("tone ").ends_with("true"));
    let sp = find("soundpool ");
    assert!(
        sp.starts_with("soundpool loaded true status 0 stream "),
        "{sp}"
    );
    assert!(!sp.ends_with("stream 0"), "{sp}");
    let sl = find("opensl ");
    assert!(sl.starts_with("opensl play 0 callbacks "), "{sl}");
    let mp = find("mediaplayer ");
    assert_eq!(mp, "mediaplayer duration 500 completed true playing false");

    // The tones that reached Windows' mix, in order.
    let s = lb.samples();
    let segs = analysis::segments(s, lb.rate, 0.005, 150);
    let mut stretches = Vec::new();
    for &(a, b) in &segs {
        // The middle of each stretch, clear of its edges.
        let m = (b - a) / 5;
        let part = &s[a + m..b - m];
        let f = analysis::frequency(part, lb.rate);
        println!(
            "stretch {:.3}..{:.3} s: {f:?} Hz, rms {:.4}",
            a as f64 / f64::from(lb.rate),
            b as f64 / f64::from(lb.rate),
            analysis::rms(part)
        );
        stretches.push((f, part.to_vec(), b - a));
    }
    let wanted = [(440.0, 800.0), (880.0, 400.0), (660.0, 800.0)];
    let mut k = 0;
    for (want, ms) in wanted {
        let i = (k..stretches.len())
            .find(|&i| {
                stretches[i]
                    .0
                    .is_some_and(|f| (f - want).abs() < want * 0.01)
            })
            .unwrap_or_else(|| {
                panic!("no {want} Hz tone in the loopback capture after stretch {k}")
            });
        let len_ms = stretches[i].2 as f64 * 1000.0 / f64::from(lb.rate);
        assert!(
            (len_ms - ms).abs() < 60.0,
            "the {want} Hz tone lasted {len_ms:.0} ms, not {ms}"
        );
        assert!(analysis::tone_ratio(&stretches[i].1, lb.rate, want) > 0.8);
        k = i + 1;
    }
    // DTMF 5: 770 Hz and 1336 Hz together.
    let dtmf = (k..stretches.len()).find(|&i| {
        analysis::tone_ratio(&stretches[i].1, lb.rate, 770.0) > 0.2
            && analysis::tone_ratio(&stretches[i].1, lb.rate, 1336.0) > 0.2
    });
    let dtmf = dtmf.expect("no DTMF 5 in the loopback capture");
    // The SoundPool sound: 400 ms of 990 Hz, decoded and resampled from
    // 22050 Hz.
    let i = (dtmf + 1..stretches.len())
        .find(|&i| stretches[i].0.is_some_and(|f| (f - 990.0).abs() < 10.0))
        .expect("no 990 Hz SoundPool sound in the loopback capture");
    let len_ms = stretches[i].2 as f64 * 1000.0 / f64::from(lb.rate);
    assert!(
        (len_ms - 400.0).abs() < 60.0,
        "the SoundPool sound lasted {len_ms:.0} ms"
    );
    // The OpenSL ES player: 1210 Hz for as long as the player says it
    // played. The app stops it 600 ms after the start, and the output's own
    // start, longer on a busy PC, is part of that time.
    let position: f64 = sl
        .split_once("position ")
        .and_then(|(_, p)| p.strip_suffix(" ms")?.parse().ok())
        .unwrap_or_else(|| panic!("no position in {sl}"));
    assert!((200.0..=620.0).contains(&position), "{sl}");
    let j = (i + 1..stretches.len())
        .find(|&j| stretches[j].0.is_some_and(|f| (f - 1210.0).abs() < 12.0))
        .expect("no 1210 Hz OpenSL ES tone in the loopback capture");
    let len_ms = stretches[j].2 as f64 * 1000.0 / f64::from(lb.rate);
    assert!(
        (len_ms - position).abs() < 60.0,
        "the OpenSL ES tone lasted {len_ms:.0} ms, the player says {position}"
    );
    assert!(analysis::tone_ratio(&stretches[j].1, lb.rate, 1210.0) > 0.8);
    // The MediaPlayer: 500 ms of 1430 Hz.
    let k = (j + 1..stretches.len())
        .find(|&k| stretches[k].0.is_some_and(|f| (f - 1430.0).abs() < 14.0))
        .expect("no 1430 Hz MediaPlayer sound in the loopback capture");
    let len_ms = stretches[k].2 as f64 * 1000.0 / f64::from(lb.rate);
    assert!(
        (len_ms - 500.0).abs() < 60.0,
        "the MediaPlayer sound lasted {len_ms:.0} ms"
    );

    let sp = find("mp3 soundpool ");
    assert!(
        sp.starts_with("mp3 soundpool loaded true status 0 stream "),
        "{sp}"
    );
    let ogg = find("ogg ");
    // Decoded in the process (ADR 0126): 0.5 s.
    assert!(
        ogg.starts_with("ogg played duration 50") && ogg.ends_with("completed true"),
        "{ogg}"
    );
    assert_eq!(find("aaudio alarm "), "aaudio alarm 0");
    let mv = find("music volume broadcast ");
    assert!(mv.starts_with("music volume broadcast true from "), "{mv}");
    assert_eq!(
        find("volume broadcast "),
        "volume broadcast true stream 4 value 4"
    );
    // The focus loss the media app was told of, and its return.
    find("focus change -3");
    find("focus change 1");
    let log = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        log.contains("audio-duck: focus 1"),
        "the duck app got no focus"
    );
    assert!(
        log.contains("audio-duck: abandon 1"),
        "the duck app did not abandon"
    );

    // The MP3 from the SoundPool: 400 ms of 1650 Hz.
    let m = (k + 1..stretches.len())
        .find(|&m| stretches[m].0.is_some_and(|f| (f - 1650.0).abs() < 16.0))
        .expect("no 1650 Hz MP3 sound in the loopback capture");
    let len_ms = stretches[m].2 as f64 * 1000.0 / f64::from(lb.rate);
    assert!(
        (len_ms - 400.0).abs() < 80.0,
        "the MP3 sound lasted {len_ms:.0} ms"
    );
    // The Ogg Vorbis asset on the MediaPlayer: 500 ms of 1000 Hz.
    let o = (m + 1..stretches.len())
        .find(|&o| stretches[o].0.is_some_and(|f| (f - 1000.0).abs() < 10.0))
        .expect("no 1000 Hz Ogg sound in the loopback capture");
    let len_ms = stretches[o].2 as f64 * 1000.0 / f64::from(lb.rate);
    assert!(
        (len_ms - 500.0).abs() < 80.0,
        "the Ogg sound lasted {len_ms:.0} ms"
    );
    // The alarm tones: amplitude 0.2 at the alarm stream's gain (4 of 7),
    // on an AudioTrack (600 Hz) and on AAudio (900 Hz, a native player).
    let want = 0.2 * std::f32::consts::FRAC_1_SQRT_2 * 10f32.powf(-40.0 * (3.0 / 7.0) / 20.0);
    let mut after = o;
    for hz in [600.0, 900.0] {
        let a = (after + 1..stretches.len())
            .find(|&a| stretches[a].0.is_some_and(|f| (f - hz).abs() < hz * 0.01))
            .unwrap_or_else(|| panic!("no {hz} Hz alarm tone in the loopback capture"));
        let got = analysis::rms(&stretches[a].1);
        println!("{hz} Hz alarm tone rms {got:.4}, want {want:.4}");
        assert!(
            (got / want - 1.0).abs() < 0.25,
            "{hz} Hz alarm rms {got}, want {want}"
        );
        after = a;
    }
    // The ducked media tones (an AudioTrack at 520 Hz, AAudio at 760 Hz):
    // each one's level in 100 ms windows of the long stretch.
    let (s0, s1) = *segs
        .iter()
        .rev()
        .find(|(x, y)| (y - x) as u32 > lb.rate * 5)
        .expect("no 6 s media tones in the loopback capture");
    let w = lb.rate as usize / 10;
    let full = 0.05 * std::f32::consts::FRAC_1_SQRT_2;
    for hz in [520.0, 760.0] {
        let levels: Vec<f32> = s[s0..s1]
            .chunks(w)
            .filter(|c| c.len() == w)
            .map(|c| analysis::tone_rms(c, lb.rate, hz))
            .collect();
        println!(
            "{hz} Hz levels: {:?}",
            levels
                .iter()
                .map(|l| (l * 1000.0).round() / 1000.0)
                .collect::<Vec<_>>()
        );
        // The levels as measured (the mix may add a little to the tone's own,
        // and the AAudio stream starts a moment later).
        let top = levels.iter().copied().fold(0f32, f32::max);
        let low = levels.iter().copied().fold(f32::MAX, f32::min);
        let lowest = levels.iter().position(|&l| l == low).unwrap();
        assert!(
            top > 0.8 * full,
            "{hz} Hz did not play at full level ({top})"
        );
        assert!(low < 0.3 * top, "{hz} Hz was not ducked (lowest {low})");
        assert!(
            levels[(lowest + 15).min(levels.len() - 1)] > 0.8 * top,
            "{hz} Hz was not restored"
        );
        let full = top;
        // A ramp (250 ms), not a step: windows between the levels on the
        // way down. A step gives one at most (the window it falls in).
        let first_full = levels.iter().position(|&l| l > 0.95 * full).unwrap_or(0);
        let between = levels[first_full..lowest]
            .iter()
            .filter(|&&l| l < 0.95 * full && l > 1.15 * low)
            .count();
        assert!(
            between >= 2,
            "{hz} Hz ducked in a step ({between} windows between)"
        );
    }

    supervisor.shutdown();
    drop(_inputd);
    drop(sm);
    let _ = std::fs::remove_dir_all(&root);
}
