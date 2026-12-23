//! A notification that opens its activity at once (ADR 0237), through the
//! real guest: tests/notification-app is neither a clock nor an app for
//! calls, so its full-screen intent waits for the user's switch. Before,
//! Android's client says that it may not, and nothing opens; afterwards the
//! activity opens once, for the new notification of high importance and not
//! for its update or for a quiet one. Taken back, nothing opens again.
//!
//! Needs what tests/notification.rs needs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::PermissionState;
use andruna_pkg::permissions::USE_FULL_SCREEN_INTENT;
use andruna_sysd::Supervisor;

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.notify";

/// Starts the activity that rings; what the app said until `done` lines
/// came, and in the two seconds after.
fn ring(world: &World, sup: &Arc<Supervisor>, done: usize) -> Vec<String> {
    let before = world.reports(PACKAGE, "notify").len();
    sup.start_activity(PACKAGE, "org.andruna.notify.RingActivity")
        .expect("start");
    let end = Instant::now() + Duration::from_secs(150);
    let said = || world.reports(PACKAGE, "notify")[before..].to_vec();
    while said().len() < done {
        assert!(Instant::now() < end, "only {:?}", said());
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_secs(2));
    let mut all = said();
    all.sort();
    all
}

#[test]
fn a_full_screen_intent_opens_once_the_user_allows_it() {
    let Some(world) = World::new("full-screen") else {
        return;
    };
    assert_eq!(
        world.install_notifying("notification-app/notify.apk"),
        PACKAGE
    );
    let supervisor = world.supervisor();
    let state = || {
        supervisor
            .permission_settings(PACKAGE)
            .into_iter()
            .find(|s| s.name == USE_FULL_SCREEN_INTENT)
            .expect("a switch")
            .state
    };
    assert_eq!(state(), PermissionState::Off);
    assert_eq!(ring(&world, &supervisor, 1), ["rang can=false denied=true"]);

    supervisor
        .set_permission(PACKAGE, USE_FULL_SCREEN_INTENT, true)
        .unwrap();
    assert_eq!(state(), PermissionState::On);
    assert_eq!(
        ring(&world, &supervisor, 2),
        ["rang can=true denied=false", "thread ring"]
    );

    supervisor
        .set_permission(PACKAGE, USE_FULL_SCREEN_INTENT, false)
        .unwrap();
    assert_eq!(ring(&world, &supervisor, 1), ["rang can=false denied=true"]);

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
