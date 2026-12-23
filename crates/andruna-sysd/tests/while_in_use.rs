//! The camera, the microphone and the location are for an app in use (ADR
//! 0248), through the real guest. org.andruna.inuse (tests/in-use-app) holds
//! all three "while using the app". While its activity is up it has them;
//! once the activity finished, its foreground service of the microphone type
//! keeps the microphone and nothing else: the running camera is taken away,
//! another does not open, and there is no location and no error for it. When
//! the service stopped, nothing is left, and the app cannot start such a
//! service again from the background. The permissions stay granted
//! throughout. "All the time" gives the location back, and the activity
//! everything.
//!
//! The cameras are made here (common/synthetic_camera.rs), the location is
//! one chosen by hand, and the microphone is not opened: what sysd would
//! give of it is asked of the supervisor.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, ManualLocation, choice};
use andruna_pkg::permissions as rt;
use andruna_sysd::Supervisor;
use andruna_sysd::apps::in_use::Uses;

mod common;
use common::app_world::World;
use common::synthetic_camera::SyntheticCameras;

const PACKAGE: &str = "org.andruna.inuse";
/// Its activity stays.
const OTHER: &str = "org.andruna.locales";
/// What the app says of each of its three, as Android's modes: 0 allowed, 1
/// ignored, 4 foreground.
const ALL: &str = "now microphone=0 raw=4 held=0 camera=0 location=true open=yes";
const MICROPHONE: &str = "now microphone=0 raw=4 held=0 camera=1 location=false open=";
const NOTHING: &str = "now microphone=1 raw=4 held=0 camera=1 location=false open=";
const ALWAYS: &str = "now microphone=1 raw=4 held=0 camera=1 location=true open=";

/// Waits until the app says a line with `start` after its first `from`
/// lines, answering the camera's question; the number of its lines then.
fn wait_for(world: &World, sup: &Supervisor, from: usize, start: &str) -> usize {
    let me = std::process::id();
    let t = Instant::now();
    loop {
        let all = world.reports(PACKAGE, "inuse");
        if let Some(i) = all.iter().skip(from).position(|l| l.starts_with(start)) {
            println!("  {}", all[from + i]);
            return from + i + 1;
        }
        let new = &all[from.min(all.len())..];
        assert!(!new.iter().any(|l| l.starts_with("failed")), "{new:#?}");
        assert!(
            t.elapsed() < Duration::from_secs(150),
            "not within 150 s: {start}; said {new:#?}"
        );
        if let (_, Some(c)) = sup.dialogs().wait(me, Duration::from_millis(100)) {
            let DialogBody::CameraSource(_) = &c.body else {
                panic!("asked: {:?}", c.body);
            };
            sup.dialogs().shown(me, c.id).unwrap();
            sup.dialogs().finish(me, c.id, choice::CAMERA_USE).unwrap();
        }
    }
}

#[test]
fn the_camera_the_microphone_and_the_location_are_for_an_app_in_use() {
    let Some(world) = World::new("while-in-use") else {
        return;
    };
    assert_eq!(world.install("in-use-app/inuse.apk"), PACKAGE);
    assert_eq!(world.install("locales-app/locales.apk"), OTHER);
    world
        .store
        .update_runtime(PACKAGE, |s| {
            for p in [
                "android.permission.CAMERA",
                "android.permission.RECORD_AUDIO",
                rt::FINE_LOCATION,
                rt::COARSE_LOCATION,
            ] {
                s.grant(p, false);
            }
            true
        })
        .unwrap();
    let sup = world.supervisor();
    sup.set_cameras(Arc::new(SyntheticCameras::new()));
    let haifa = ManualLocation::from_degrees(32.7940, 34.9896, 3_000, "Haifa, Israel").unwrap();
    sup.location().set_manual(PACKAGE, Some(haifa)).unwrap();

    println!("the activity:");
    let (pid, _) = sup.start(PACKAGE).expect("start");
    wait_for(&world, &sup, 0, ALL);
    let shows = wait_for(&world, &sup, 0, "camera shows");
    assert_eq!(sup.uses_now(PACKAGE), Some(Uses::ALL));
    wait_for(&world, &sup, 0, "service 128");

    println!("its microphone service alone:");
    let finished = wait_for(&world, &sup, shows, "finish");
    // Another app in use changes nothing for it.
    sup.start(OTHER).expect("start the other app");
    wait_for(&world, &sup, finished, "camera taken away");
    wait_for(
        &world,
        &sup,
        finished,
        "told android:camera org.andruna.inuse",
    );
    let at = wait_for(&world, &sup, finished, MICROPHONE);
    let refused = |at: usize| {
        let l = world.reports(PACKAGE, "inuse")[at - 1].clone();
        let open = l.rsplit("open=").next().unwrap().to_string();
        assert!(open != "yes" && open != "nothing", "the camera opened: {l}");
    };
    refused(at);
    let microphone = Uses {
        microphone: true,
        ..Uses::default()
    };
    assert_eq!(sup.uses_now(PACKAGE), Some(microphone));

    println!("without a service:");
    let stopped = wait_for(&world, &sup, at, "stopped");
    let at = wait_for(&world, &sup, stopped, NOTHING);
    refused(at);
    assert_eq!(sup.uses_now(PACKAGE), Some(Uses::default()));
    assert_ne!(sup.uses_now(OTHER), Some(Uses::default()));
    // Started in the background, it does not get the microphone.
    let at = wait_for(&world, &sup, at, "service 128 refused");
    assert_eq!(sup.uses_now(PACKAGE), Some(Uses::default()));

    println!("the location all the time:");
    sup.set_permission(PACKAGE, rt::BACKGROUND_LOCATION_GROUP, true)
        .unwrap();
    let at = wait_for(&world, &sup, at, ALWAYS);
    refused(at);

    println!("the activity again:");
    assert_eq!(sup.host_pid(PACKAGE), Some(pid), "the process went on");
    sup.start(PACKAGE).expect("bring it back");
    wait_for(&world, &sup, at, ALL);
    assert_eq!(sup.uses_now(PACKAGE), Some(Uses::ALL));
    assert_eq!(sup.host_pid(PACKAGE), Some(pid));
}
