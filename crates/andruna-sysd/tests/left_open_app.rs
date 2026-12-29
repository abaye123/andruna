//! What an app leaves open does not outlive it (tests/left-open-app): its
//! unfinished keystore operations end with its process (ADR 0091), a form
//! it neither finished nor cancelled ends with its activity (ADR 0208),
//! and a MediaPlayer that is released or reset inside the `readAt` of its
//! own MediaDataSource stops there (ADR 0150). The clip has no sound.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::time::{Duration, Instant};

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.leftopen";

#[test]
fn what_an_app_leaves_open_ends_with_it() {
    let Some(world) = World::new("left-open") else {
        return;
    };
    assert_eq!(world.install("left-open-app/left_open.apk"), PACKAGE);
    let sup = world.supervisor();
    let operations = || {
        let keystore = sup.keystore().get(Duration::from_secs(10)).unwrap();
        keystore.open_operations(PACKAGE)
    };
    for run in 1..=3 {
        let before = world.reports(PACKAGE, "left").len();
        let (pid, _) = sup.start(PACKAGE).expect("start");
        let got = world.wait_ready(PACKAGE, "left", before);
        eprintln!("run {run}, pid {pid}: {got:#?}");
        // As many as the app may have: the run before left none.
        assert_eq!(got[0], "operations 32", "run {run}");
        for l in got.iter().filter(|l| l.contains(" inside: ")) {
            assert!(l.contains(": back reads after 0"), "{l}");
            assert!(!l.starts_with("reset") || l.ends_with(" again true"), "{l}");
        }
        assert!(got.iter().any(|l| l == "form gone: true"), "{got:#?}");
        // While the process still runs.
        let t = Instant::now();
        let gone = || {
            std::fs::read_to_string(world.root.join("sysd.log"))
                .unwrap_or_default()
                .matches(&format!("of {PACKAGE}: its activity is gone"))
                .count()
        };
        while gone() < run {
            assert!(t.elapsed() < Duration::from_secs(15), "the form is kept");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(operations(), 32);
        sup.stop(PACKAGE).expect("stop");
        assert!(
            sup.wait_exit(PACKAGE, pid, Duration::from_secs(15))
                .is_some()
        );
        // At once, not when the system server collects its garbage.
        let t = Instant::now();
        while operations() > 0 {
            assert!(
                t.elapsed() < Duration::from_secs(3),
                "{} left",
                operations()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    sup.shutdown();
    drop(sup);
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
