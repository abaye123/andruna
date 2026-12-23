//! Text to speech through the real guest (ADR 0239): the test APK
//! (tests/speech-app) looks for the engine, its languages and voices, speaks,
//! queues, stops and writes files as apps do. The voices are made up and
//! given to sysd in place of Windows' (`SpeechService::set_synthesizer`), so
//! the test does not depend on the PC's and nothing can be heard; everything
//! from sysd's pipe to the app's events is the product's.
//!
//! 1. No voice: the engine is there and says that data is missing; what it
//!    is told to speak is an error, not another voice.
//! 2. One voice, Hebrew: English stays missing.
//! 3. Several voices.
//!
//! Each time also: objects shut down before they are connected, and an engine
//! that is an Android app (the test app's own).
//!
//! Needs what crates/andruna-sysd/tests/audio_app.rs needs, except an audio
//! output; skipped without it unless `ANDRUNA_REQUIRE_GUEST=1` /
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::speech::{Frame, MAX_AUDIO, Voice};
use andruna_sysd::apps::store::{DatabaseStore, RecordStore};
use andruna_sysd::binder::{Binder, ServiceManagerConfig};
use andruna_sysd::speech::{Failed, Synthesizer, Utterance};
use andruna_sysd::supervisor::FrameworkRuntime;
use andruna_sysd::{Activity, Layout, Supervisor};

mod common;

const PACKAGE: &str = "org.andruna.speechapp";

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

/// Made-up voices. Each word is 3200 sound frames at the normal rate,
/// "long" 160000; "fail" fails; "slow" takes a second, and as the worst of
/// voices does not notice that it was stopped. The sound is not audible: its samples are
/// ten times the voice's number and twice the pitch.
struct MadeUp(Vec<Voice>);

impl MadeUp {
    fn new(voices: &[(&str, &str)]) -> Arc<Self> {
        Arc::new(Self(
            voices
                .iter()
                .enumerate()
                .map(|(i, (name, language))| Voice {
                    id: format!("made-up-{i}"),
                    name: (*name).into(),
                    language: (*language).into(),
                })
                .collect(),
        ))
    }
}

impl Synthesizer for MadeUp {
    fn voices(&self) -> Result<(String, Vec<Voice>), Failed> {
        let last = self.0.last().map(|v| v.id.clone()).unwrap_or_default();
        Ok((last, self.0.clone()))
    }

    fn speak(
        &self,
        u: &Utterance,
        _gone: &dyn Fn() -> bool,
        out: &mut dyn FnMut(Frame) -> bool,
    ) -> Result<(), Failed> {
        if u.text == "fail" {
            return Err(Failed(5));
        }
        if u.text == "slow" {
            std::thread::sleep(Duration::from_secs(1));
        }
        let voice = self.0.iter().position(|v| v.id == u.voice).unwrap();
        let sample = (10 * (voice + 1)) as i16 + (u.pitch * 2.0) as i16;
        let (mut at, mut start) = (0u32, 0u32);
        let mut frames = vec![Frame::Format {
            rate: 16_000,
            channels: 1,
        }];
        for word in u.text.split(' ') {
            let end = start + word.len() as u32;
            if !word.is_empty() {
                frames.push(Frame::Range {
                    frame: at,
                    start,
                    end,
                });
                let n = if word == "long" { 160_000.0 } else { 3_200.0 };
                at += (n / u.rate) as u32;
            }
            start = end + 1;
        }
        let sound: Vec<u8> = (0..at).flat_map(|_| sample.to_le_bytes()).collect();
        frames.extend(sound.chunks(MAX_AUDIO).map(|c| Frame::Audio(c.to_vec())));
        for f in frames {
            if !out(f) {
                break;
            }
        }
        Ok(())
    }
}

/// The app's events in sysd's log: "speech-app: <event> at <ms> ms".
fn events(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|l| {
            let s = l.split("speech-app: ").nth(1)?;
            Some(s.rsplit_once(" at ")?.0.to_string())
        })
        .collect()
}

/// Runs the app with these voices until it is done; its events.
fn run(sup: &Arc<Supervisor>, log_file: &Path, voices: &[(&str, &str)]) -> Vec<String> {
    println!("with {} voices:", voices.len());
    sup.speech().set_synthesizer(MadeUp::new(voices));
    // The system server knows the voices for 3 s.
    std::thread::sleep(Duration::from_millis(3500));
    let before = events(&std::fs::read_to_string(log_file).unwrap_or_default()).len();
    let (pid, _) = sup.start(PACKAGE).expect("start");
    let t = Instant::now();
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(360) && !seen.iter().any(|e| e == "done") {
        std::thread::sleep(Duration::from_millis(100));
        let log = std::fs::read_to_string(log_file).unwrap_or_default();
        assert!(
            !log.contains(&format!("event=app_crashed package={PACKAGE}")),
            "the app crashed:\n{log}"
        );
        seen = events(&log).split_off(before);
    }
    for e in &seen {
        println!("  {e}");
    }
    assert!(seen.iter().any(|e| e == "done"), "no `done`; seen {seen:?}");
    sup.stop(PACKAGE).expect("stop");
    assert!(
        sup.wait_exit(PACKAGE, pid, Duration::from_secs(30))
            .is_some(),
        "the app did not end"
    );
    seen
}

fn expect(seen: &[String], want: &[&str]) {
    let missing: Vec<_> = want
        .iter()
        .filter(|w| !seen.iter().any(|e| e == *w))
        .collect();
    assert!(missing.is_empty(), "missing {missing:#?} in {seen:#?}");
}

/// What is the same whatever voices there are.
const ENGINE: &[&str] = &[
    "check by org.andruna.speech",
    "init 0",
    "engines org.andruna.speech|Windows voices org.andruna.speechapp|Own engine default \
     org.andruna.speech",
    "third init 0",
    "default language the system's",
    "shut down early leaves 1 synthesis and 1 event threads",
    "own engine without a binder -1",
    "own engine 0",
    "after shutdown -1",
];

/// What the app hears of its utterances with any voice.
const SPEECH: &[&str] = &[
    "fail [error -3]",
    "silence [start, done]",
    "too long refused -1",
    "second init 0",
    "no voice -1",
];

/// And with a sound output.
const PLAYED: &[&str] = &[
    "speak [begin 16000/2/1, start, range 0-3@0, range 4-7@3200, range 8-13@6400, done]",
    "blank [begin 16000/2/1, start, done]",
    "queue [q1, q2, q3]",
    "flushed stop true, stop false, done",
    "typed stop, stop, [begin 16000/2/1, start, range 0-3@0, done]",
    "other speaking=true",
    "stop 0 stop true soon=true",
    "own engine speaks [begin 16000/2/1, start, done]",
];

/// Without one, as on CI: each utterance ends with ERROR_OUTPUT, and the
/// next one is spoken.
const NOT_PLAYED: &[&str] = &[
    "speak [begin 16000/2/1, start, error -5]",
    "blank [begin 16000/2/1, start, error -5]",
    "queue [q1, q2, q3] [begin 16000/2/1, start, error -5]",
    "typed stop, stop, [begin 16000/2/1, start, error -5]",
    "own engine speaks [begin 16000/2/1, start, error -5]",
];

fn expect_speech(seen: &[String]) {
    expect(seen, SPEECH);
    let output = seen.iter().any(|e| e == "sound output true");
    expect(seen, if output { PLAYED } else { NOT_PLAYED });
}

#[test]
fn apps_speak_with_the_installed_voices() {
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
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("andruna-sysd-speech-{}", std::process::id()));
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
        r"\\.\pipe\Andruna.binder.speech.{}",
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
    let apk = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\tests\speech-app\speech.apk");
    let report = store.install(&[apk]).expect("install");
    assert_eq!(report.record.package, PACKAGE);
    let log_file = root.join("sysd.log");

    let seen = run(&sup, &log_file, &[]);
    expect(&seen, ENGINE);
    expect(
        &seen,
        &[
            "check 0 [] missing 35",
            "languages en-US=-1 en-AU=-1 en=-1 he-IL=-1 ja-JP=-1 sw-KE=-2",
            "voices []",
            "set en-US -1 unchanged",
            "nothing speaks [error -9]",
            "silence [start, done]",
        ],
    );

    let seen = run(&sup, &log_file, &[("Asaf", "he-IL")]);
    expect(&seen, ENGINE);
    expect_speech(&seen);
    expect(
        &seen,
        &[
            "check 1 [heb-ISR] missing 34",
            "languages en-US=-1 en-AU=-1 en=-1 he-IL=1 ja-JP=-1 sw-KE=-2",
            "voices [Asaf|he-IL|false]",
            "set en-US -1 unchanged",
            "set he-IL 1 Asaf",
            "set ja-JP -1 unchanged",
            "file [begin 16000/2/1, start, done] 16000 Hz 6400 frames 6400 sample 12",
            "fast file [begin 16000/2/1, start, done] 16000 Hz 3200 frames 3200 sample 11",
            "voice Asaf 0 [begin 16000/2/1, start, done] 16000 Hz 3200 frames 3200 sample 12",
        ],
    );

    let seen = run(
        &sup,
        &log_file,
        &[
            ("David", "en-US"),
            ("Zira", "en-US"),
            ("Hazel", "en-GB"),
            ("Asaf", "he-IL"),
        ],
    );
    expect(&seen, ENGINE);
    expect_speech(&seen);
    expect(
        &seen,
        &[
            "check 1 [eng-GBR, eng-USA, heb-ISR] missing 33",
            "languages en-US=1 en-AU=0 en=0 he-IL=1 ja-JP=-1 sw-KE=-2",
            "voices [Asaf|he-IL|false, David|en-US|false, Hazel|en-GB|false, Zira|en-US|false]",
            "set en-US 1 David",
            "set he-IL 1 Asaf",
            "set ja-JP -1 unchanged",
            "file [begin 16000/2/1, start, done] 16000 Hz 6400 frames 6400 sample 42",
            "fast file [begin 16000/2/1, start, done] 16000 Hz 3200 frames 3200 sample 41",
            "voice Zira 0 [begin 16000/2/1, start, done] 16000 Hz 3200 frames 3200 sample 22",
            "voice Hazel 0 [begin 16000/2/1, start, done] 16000 Hz 3200 frames 3200 sample 32",
        ],
    );

    // What the app says is in nobody's log.
    let log = std::fs::read_to_string(&log_file).unwrap();
    for l in log.lines() {
        assert!(!l.contains("xyzzy"), "spoken text in the log: {l}");
    }
}
