//! Speech recognition without a recogniser, through the real guest: an app
//! is told so at once on every way there is, as on a device without one, and
//! its screen closes with Back. The microphone is never opened.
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
fn without_a_recogniser_an_app_is_told_at_once() {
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
}
