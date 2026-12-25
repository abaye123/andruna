//! Speech recognition by an installed app through the real guest (ADR
//! 0285). Without a recogniser an app is told so on every way there is, as
//! on a device without one, and its screen closes with Back. With
//! org.andruna.recognizer (tests/recognizer-app), which answers with a fixed
//! text and never opens a microphone, an app gets results; it, a second one
//! and one that is not for others are asked by name; its process ends; the
//! app has too many. Both need the microphone's permission, and the
//! recogniser has the microphone while the app that asks is in use.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_compositor::drive::Gesture;
use andruna_ipc::{DialogBody, choice};
use andruna_sysd::Supervisor;

mod common;
use common::app_world::World;

const CLIENT: &str = "org.andruna.speechclient";
const RECOGNIZER: &str = "org.andruna.recognizer";
const SECOND: &str = "org.andruna.recognizer.second";
const RECORD: &str = "android.permission.RECORD_AUDIO";

fn allow(world: &World, package: &str, may: bool) {
    world
        .store
        .update_runtime(package, |s| {
            if may {
                s.grant(RECORD, false);
            } else {
                s.revoke(RECORD);
            }
            true
        })
        .unwrap();
}

/// Runs the client's `activity`; what it said.
fn run(world: &World, sup: &Arc<Supervisor>, activity: &str) -> Vec<String> {
    let before = world.reports(CLIENT, "speech").len();
    sup.start_activity(CLIENT, &format!("{CLIENT}.{activity}"))
        .expect("start");
    let me = std::process::id();
    let t = Instant::now();
    loop {
        let r = world.reports(CLIENT, "speech")[before..].to_vec();
        if let Some(i) = r.iter().position(|l| l == "ready") {
            println!("{activity}: {:#?}", &r[..i]);
            assert!(!r.iter().any(|l| l.starts_with("failed")), "{r:#?}");
            return r[..i].to_vec();
        }
        assert!(t.elapsed() < Duration::from_secs(300), "{activity}: {r:#?}");
        if let (_, Some(c)) = sup.dialogs().wait(me, Duration::from_millis(100)) {
            // The recogniser that ends its own process.
            let DialogBody::Crash(_) = &c.body else {
                panic!("asked: {:?}", c.body);
            };
            sup.dialogs().shown(me, c.id).unwrap();
            let closed = choice::CRASH_CLOSE;
            sup.dialogs().finish(me, c.id, closed).unwrap();
        }
    }
}

fn wait(what: &str, seconds: u64, mut done: impl FnMut() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed() < Duration::from_secs(seconds), "not {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn an_app_gets_speech_recognised_by_an_installed_one() {
    andruna_compositor::sys::win::init_thread();
    let Some(world) = World::new("recognizer") else {
        return;
    };
    assert_eq!(world.install("recognizer-app/client.apk"), CLIENT);
    allow(&world, CLIENT, true);

    // None is installed.
    let sup = world.supervisor();
    assert_eq!(
        run(&world, &sup, "NoneActivity"),
        [
            "available false, on the device false",
            "default null",
            "no speech activity",
            "listener: error 5",
            "listener set later: nothing",
            "started again: error 5",
            "a named one: error 5",
            "on the device: UnsupportedOperationException",
        ]
    );
    // Its screen above that listens is told too, and Back closes it.
    wait("listening", 20, || {
        let r = world.reports(CLIENT, "speech");
        r.iter().any(|l| l == "screen: error 5")
    });
    let window = sup.windows().window_of(CLIENT).expect("its window");
    const BACK: i32 = 4;
    for gesture in [
        Gesture::Focus(true),
        Gesture::Key {
            code: BACK,
            modifiers: vec![],
        },
    ] {
        sup.windows().drive(window, &gesture).expect("input");
    }
    wait("closed by Back", 20, || {
        let r = world.reports(CLIENT, "speech");
        r.iter().any(|l| l == "back") && r.iter().any(|l| l == "closed")
    });
    sup.shutdown();

    // Two: the one installed first is the default.
    assert_eq!(world.install("recognizer-app/recognizer.apk"), RECOGNIZER);
    allow(&world, RECOGNIZER, true);
    let sup = world.supervisor();
    let only = run(&world, &sup, "MainActivity");
    let none = "the second: error 5".to_string();
    assert!(only.contains(&none), "{only:#?}");
    sup.shutdown();
    assert_eq!(world.install("recognizer-app/second.apk"), SECOND);
    allow(&world, SECOND, true);
    let sup = world.supervisor();
    let want = [
        "available true, on the device false",
        "default org.andruna.recognizer/.FixedService",
        "speech activity: -1 [fixed text of org.andruna.recognizer]",
        "default: listens [fixed text of org.andruna.recognizer]",
        "again: listens [fixed text of org.andruna.recognizer]",
        "stopped: listens [fixed text of org.andruna.recognizer]",
        "twice: listens error 5",
        "canceled: nothing",
        "its process ends: listens error 11",
        "its process ends: listens error 11",
        "after that: listens [fixed text of org.andruna.recognizer]",
        "asked and started: support 14 listens [fixed text of org.andruna.recognizer]",
        "the second: listens [fixed text of org.andruna.recognizer.second]",
        "a hidden one: error 5",
        "an eleventh: error 10",
        "after they closed: listens [fixed text of org.andruna.recognizer]",
        "open: listens",
        "in the background: error 9",
        "started there: error 9",
    ];
    let both = run(&world, &sup, "MainActivity");
    assert_eq!(both, want);
    let with_one: Vec<String> = want
        .iter()
        .map(|l| match l.starts_with("the second") {
            true => none.clone(),
            false => l.to_string(),
        })
        .collect();
    assert_eq!(only, with_one);
    // The recogniser knew who asked, had the microphone, heard the cancel
    // and the end, and is not kept once nobody asks.
    let heard = world.reports(RECOGNIZER, "recognizer");
    println!("{heard:#?}");
    assert!(heard.contains(&format!("start ok for {CLIENT} microphone=0")));
    assert!(
        heard
            .iter()
            .filter(|l| l.starts_with("start "))
            .all(|l| l.ends_with(&format!(" for {CLIENT} microphone=0")))
    );
    // The canceled one, in each run.
    assert_eq!(heard.iter().filter(|l| *l == "cancel").count(), 2);
    // Seen by the user, and in the background.
    let stops = |m: u8| {
        let l = format!("stop microphone={m}");
        heard.iter().filter(|h| **h == l).count()
    };
    assert_eq!((stops(0), stops(1)), (2 * 13, 2));
    wait("destroyed", 20, || {
        world.reports(RECOGNIZER, "recognizer").last().unwrap() == "destroyed"
    });
    // Nobody asks: it has the microphone no more.
    wait("without the microphone", 30, || {
        sup.uses_now(RECOGNIZER).is_none_or(|u| !u.microphone)
    });
    sup.shutdown();

    // One of the two may not record.
    for (app, recognizer) in [(false, true), (true, false)] {
        allow(&world, CLIENT, app);
        allow(&world, RECOGNIZER, recognizer);
        let sup = world.supervisor();
        let before = world.reports(RECOGNIZER, "recognizer").len();
        assert_eq!(run(&world, &sup, "RefusedActivity"), ["refused: error 9"]);
        let after = world.reports(RECOGNIZER, "recognizer");
        assert!(!after[before..].iter().any(|l| l.starts_with("start")));
        sup.shutdown();
    }
}
