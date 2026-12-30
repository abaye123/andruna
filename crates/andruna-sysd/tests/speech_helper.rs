//! Voices in processes of their own (ADR 0287): one that crashes, hangs or
//! never stops costs its utterance and nothing else. The processes here are
//! this test program again, with made-up voices in place of Windows'
//! ([`stand_in`]); what starts, feeds and ends them is the product's. The
//! last test has the product's own process and the PC's voices, into memory:
//! nothing can be heard.

use std::collections::HashSet;
use std::os::windows::io::FromRawHandle;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::broker::{Caller, Reply};
use andruna_ipc::speech::{Frame, MAX_TEXT, Request, Response, Voice};
use andruna_seqpacket::SeqPacket;
use andruna_sysd::speech::helper::{Helpers, Limits, serve};
use andruna_sysd::speech::{Failed, SpeechService, Synthesizer, Utterance};
use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const LIST: &str = "ANDRUNA_TEST_SPEECH_LIST";

/// The sound's rate is the id of the process that made it.
struct StandIn;

fn crash() -> ! {
    // SAFETY: none: the access violation of a broken voice, on purpose, in a
    // process made for it.
    unsafe { std::ptr::null_mut::<u8>().write_volatile(1) };
    unreachable!()
}

fn hang() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

impl Synthesizer for StandIn {
    fn voices(&self) -> Result<(String, Vec<Voice>), Failed> {
        match std::env::var(LIST).as_deref() {
            Ok("crash") => crash(),
            Ok("hang") => hang(),
            Ok("fail") => return Err(Failed(7)),
            _ => {}
        }
        let voices: Vec<_> = (0..100)
            .map(|i| Voice {
                id: format!("v{i}"),
                name: format!("Voice {i}"),
                language: "en-US".into(),
            })
            .collect();
        Ok(("v1".into(), voices))
    }

    fn speak(
        &self,
        u: &Utterance,
        gone: &dyn Fn() -> bool,
        out: &mut dyn FnMut(Frame) -> bool,
    ) -> Result<(), Failed> {
        let t = Instant::now();
        out(Frame::Format {
            rate: std::process::id(),
            channels: 1,
        });
        match u.text.split(' ').next_back() {
            Some("crash") => crash(),
            Some("hang") => hang(),
            Some("fail") => return Err(Failed(5)),
            Some("slow") => {
                while !gone() && t.elapsed() < Duration::from_secs(1) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Some("endless") => {
                while !gone() {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            _ => {}
        }
        for _ in 0..u.text.len() {
            if !out(Frame::Audio(vec![u.rate as u8, u.pitch as u8])) {
                break;
            }
        }
        Ok(())
    }
}

/// Not a test: the process of the other tests' voices.
#[test]
#[ignore = "started by the other tests"]
fn stand_in() {
    std::process::exit(serve(&StandIn));
}

fn limits() -> Limits {
    Limits {
        speaking: 3,
        voices: Duration::from_secs(20),
        speak: Duration::from_secs(20),
        stop: Duration::from_millis(300),
        idle: Duration::from_secs(60),
    }
}

/// Lets a test look at the processes of the service it asks.
struct Shared(Arc<Helpers>);

impl Synthesizer for Shared {
    fn voices(&self) -> Result<(String, Vec<Voice>), Failed> {
        self.0.voices()
    }
    fn has(&self, voice: &str) -> Result<bool, Failed> {
        self.0.has(voice)
    }
    fn speak(
        &self,
        u: &Utterance,
        gone: &dyn Fn() -> bool,
        out: &mut dyn FnMut(Frame) -> bool,
    ) -> Result<(), Failed> {
        self.0.speak(u, gone, out)
    }
}

fn service(limits: Limits, list: &'static str) -> (SpeechService, Arc<Helpers>) {
    let h = Arc::new(Helpers::with(
        Box::new(move || {
            let mut c = Command::new(std::env::current_exe()?);
            c.args(["--exact", "stand_in", "--ignored", "--nocapture"])
                .env(LIST, list);
            Ok(c)
        }),
        limits,
    ));
    let s = SpeechService::with_synthesizer(Arc::new(Shared(h.clone())));
    (s, h)
}

fn ask(s: &SpeechService, package: &str, r: Request) -> Response {
    let caller = Caller {
        uid: 10_001,
        package: package.into(),
        pid: 0,
    };
    // SAFETY: a pseudo handle, always valid.
    let me = unsafe { GetCurrentProcess() };
    match s.answer(&caller, r, me.0) {
        Reply::Speech(b) => Response::decode(b.expose()).unwrap(),
        other => panic!("{other:?}"),
    }
}

fn speak_with(s: &SpeechService, package: &str, voice: &str, text: &str) -> SeqPacket {
    let t = Instant::now();
    let r = loop {
        let r = ask(
            s,
            package,
            Request::Speak {
                voice: voice.into(),
                text: text.into(),
                rate: 200,
                pitch: 100,
            },
        );
        // An utterance gives its place back just after its last frame, which
        // the test may have read already.
        if r != Response::Busy || t.elapsed() > Duration::from_secs(5) {
            break r;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let Response::Speaking { handle } = r else {
        panic!("not speaking: {r:?}");
    };
    // SAFETY: duplicated into this process for this test alone.
    SeqPacket::from_handle(unsafe { FromRawHandle::from_raw_handle(handle as *mut _) }).unwrap()
}

fn speak(s: &SpeechService, package: &str, text: &str) -> SeqPacket {
    speak_with(s, package, "v99", text)
}

fn frames(p: &SeqPacket) -> Vec<Frame> {
    let mut out = Vec::new();
    loop {
        let f = Frame::decode(&p.recv(Some(Duration::from_secs(60))).unwrap()).unwrap();
        let last = matches!(f, Frame::End | Frame::Error);
        out.push(f);
        if last {
            return out;
        }
    }
}

/// An utterance that failed: no sound, and an error as the last.
fn fails(p: &SeqPacket) {
    let f = frames(p);
    assert!(!f.iter().any(|f| matches!(f, Frame::Audio(_))), "{f:?}");
    assert_eq!(f.last(), Some(&Frame::Error));
}

/// The whole of a good utterance; the process that spoke it.
fn spoken(p: &SeqPacket, text: &str) -> u32 {
    let f = frames(p);
    let Frame::Format { rate, channels: 1 } = f[0] else {
        panic!("{f:?}");
    };
    assert_eq!(f.len(), text.len() + 2, "{f:?}");
    assert!(
        f[1..=text.len()]
            .iter()
            .all(|f| *f == Frame::Audio(vec![2, 1]))
    );
    assert_eq!(f.last(), Some(&Frame::End));
    rate
}

fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(30), "not in 30 s: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn runs(pid: u32) -> bool {
    // SAFETY: a query of a process by its id; the handle is closed here.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let r = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(h);
        r
    }
}

#[test]
fn a_crash_is_an_error_of_its_utterance_alone() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("speech-helper-{}", std::process::id()));
    // An earlier run may have had this process id.
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let _ = andruna_sysd::log::init(&root, "sysd");
    let (s, h) = service(limits(), "");
    let Response::Voices { default, voices } = ask(&s, "p", Request::Voices) else {
        panic!("no voices");
    };
    assert_eq!((default.as_str(), voices.len()), ("v1", 100));
    assert_eq!(voices[99].id, "v99");
    for _ in 0..3 {
        let other = speak(&s, "q", "one slow");
        let t = Instant::now();
        fails(&speak(&s, "p", "xyzzy crash"));
        println!("the error came after {:?}", t.elapsed());
        let next = spoken(&speak(&s, "p", "abc"), "abc");
        assert_ne!(spoken(&other, "one slow"), next);
    }
    // A failure is one too.
    fails(&speak(&s, "p", "xyzzy fail"));
    spoken(&speak(&s, "p", "abc"), "abc");
    assert!(h.count().0 <= 3);
    let log = std::fs::read_to_string(root.join("sysd.log")).unwrap();
    // An access violation each. The lists of the other tests crash too.
    let crashes: Vec<_> = log
        .lines()
        .filter(|l| l.contains("event=speech_helper_ended") && l.contains("at=speak"))
        .collect();
    assert_eq!(crashes.len(), 3, "{log}");
    assert!(
        crashes.iter().all(|l| l.contains("code=0xc0000005")),
        "{log}"
    );
    assert!(!log.contains("xyzzy"), "spoken text in the log: {log}");
}

#[test]
fn a_voice_that_hangs_is_given_up() {
    let short = Limits {
        speak: Duration::from_secs(3),
        ..limits()
    };
    let (s, h) = service(short, "");
    let t = Instant::now();
    let p = speak(&s, "p", "a hang");
    // Meanwhile others speak.
    spoken(&speak(&s, "p", "abc"), "abc");
    fails(&p);
    assert!(t.elapsed() >= Duration::from_secs(3));
    spoken(&speak(&s, "p", "abc"), "abc");
    until("no process works", || h.count().0 == h.count().1);

    // Stopped by the app: its process does not stop, and is ended long
    // before the limit. One that does stop stays.
    let (s, h) = service(limits(), "");
    for (text, stays) in [("a hang", 0), ("endless", 1)] {
        let p = speak(&s, "p", text);
        until("it speaks", || h.count() == (1, 0));
        std::thread::sleep(Duration::from_millis(500));
        let t = Instant::now();
        drop(p);
        until(text, || h.count() == (stays, stays));
        println!("{text}: stopped after {:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_secs(10));
    }
    spoken(&speak(&s, "p", "abc"), "abc");
}

#[test]
fn several_at_once_share_a_few_processes() {
    let short = Limits {
        idle: Duration::from_secs(2),
        ..limits()
    };
    let (s, h) = service(short, "");
    // One after another: one process.
    let one: HashSet<u32> = (0..5)
        .map(|_| {
            let pid = spoken(&speak(&s, "p", "abc"), "abc");
            until("it is idle", || h.count().1 == 1);
            pid
        })
        .collect();
    assert_eq!((one.len(), h.count()), (1, (1, 1)));
    // Eight at once, of two apps, in three.
    let texts: Vec<String> = (0..8)
        .map(|i| format!("{} slow", "x".repeat(i + 1)))
        .collect();
    let pipes: Vec<_> = texts
        .iter()
        .enumerate()
        .map(|(i, t)| speak(&s, ["p", "q"][i % 2], t))
        .collect();
    let pids: HashSet<u32> = pipes
        .iter()
        .zip(&texts)
        .map(|(p, t)| spoken(p, t))
        .collect();
    assert_eq!(pids.len(), 3);
    assert_eq!(h.count().0, 3);
    // An app that does not read keeps its own places and no process.
    let long = "x".repeat(MAX_TEXT);
    let held: Vec<_> = (0..4).map(|_| speak(&s, "p", &long)).collect();
    until("no process works", || h.count() == (3, 3));
    spoken(&speak(&s, "q", "abc"), "abc");
    for p in &held {
        spoken(p, &long);
    }
    // Without work they end.
    until("idle processes end", || h.count() == (0, 0));
    until("they are gone", || !pids.iter().any(|p| runs(*p)));
    // And start again.
    let pid = spoken(&speak(&s, "p", "abc"), "abc");
    assert!(!pids.contains(&pid) && runs(pid));
    drop((s, h));
    until("it ends with sysd's part", || !runs(pid));
}

#[test]
fn speech_leaves_the_list_of_voices_its_place() {
    let (s, h) = service(limits(), "");
    let mut held: Vec<_> = (0..3).map(|_| speak(&s, "p", "endless")).collect();
    until("three speak", || h.count() == (3, 0));
    let list = || {
        let t = Instant::now();
        let r = ask(&s, "p", Request::Voices);
        assert!(matches!(r, Response::Voices { .. }), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        until("its process is idle", || h.count() == (4, 1));
    };
    list();
    // A fourth waits, and does not take the list's.
    let next = speak(&s, "q", "a slow");
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(1) {
        assert_eq!(h.count(), (4, 1));
        std::thread::sleep(Duration::from_millis(5));
    }
    list();
    // It speaks when one of the three stops.
    held.pop();
    spoken(&next, "a slow");
    // One that fails gives its place back too.
    for _ in 0..4 {
        fails(&speak(&s, "q", "a fail"));
    }
    spoken(&speak(&s, "q", "abc"), "abc");
    drop(held);
    until("no process works", || h.count().0 == h.count().1);
}

#[test]
fn a_list_of_voices_that_does_not_come_is_unavailable() {
    for list in ["crash", "hang", "fail"] {
        let short = Limits {
            voices: Duration::from_secs(2),
            ..limits()
        };
        let (s, h) = service(short, list);
        let t = Instant::now();
        assert_eq!(ask(&s, "p", Request::Voices), Response::Unavailable);
        assert!(t.elapsed() < Duration::from_secs(20), "{list}");
        until("the process is given up", || h.count() == (0, 0));
    }
    // No program at all.
    let s = SpeechService::windows(std::path::Path::new(r"C:\no\such\andruna-sysd.exe"));
    assert_eq!(ask(&s, "p", Request::Voices), Response::Unavailable);
}

#[test]
fn windows_voices_speak_in_the_products_process() {
    let h = Arc::new(Helpers::of(std::path::Path::new(env!(
        "CARGO_BIN_EXE_andruna-sysd"
    ))));
    let s = SpeechService::with_synthesizer(Arc::new(Shared(h.clone())));
    let t = Instant::now();
    let Response::Voices { default, voices } = ask(&s, "p", Request::Voices) else {
        panic!("no list");
    };
    println!("{} voices after {:?}", voices.len(), t.elapsed());
    assert_eq!(voices.is_empty(), default.is_empty());
    assert_eq!(
        ask(&s, "p", Request::Voices),
        Response::Voices {
            default,
            voices: voices.clone()
        }
    );
    for v in &voices {
        let t = Instant::now();
        let f = frames(&speak_with(&s, "p", &v.id, "One two 3."));
        println!("{}: {:?}", v.name, t.elapsed());
        assert!(matches!(f[0], Frame::Format { .. }));
        assert_eq!(f.last(), Some(&Frame::End));
        let sound: usize = f
            .iter()
            .map(|f| if let Frame::Audio(b) = f { b.len() } else { 0 })
            .sum();
        assert!(sound > 8000, "{sound}");
        assert!(f.iter().any(|f| matches!(f, Frame::Range { start: 0, .. })));
    }
    // One stopped while Windows works on it leaves its process usable.
    if let Some(v) = voices.first() {
        drop(speak_with(&s, "p", &v.id, &"one two ".repeat(MAX_TEXT / 8)));
        until("no process works", || h.count().0 == h.count().1);
        let f = frames(&speak_with(&s, "p", &v.id, "One."));
        assert_eq!(f.last(), Some(&Frame::End));
    }
    assert!(h.count().0 <= 2, "{:?}", h.count());
}
