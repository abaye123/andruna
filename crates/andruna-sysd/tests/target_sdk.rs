//! An app's target SDK reaches its process, end to end
//! (`tests/target-sdk-app`, built for API 28 and for API 37): what ART lets
//! reflection write and which files the app may execute depend on it. And a
//! shell the app keeps open answers it (ADR 0226), whatever the target.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
use common::app_world::World;

#[test]
fn an_app_gets_the_rules_of_its_target_sdk() {
    let Some(world) = World::new("target-sdk") else {
        return;
    };
    let supervisor = world.supervisor();
    for (apk, package, want) in [
        (
            "target-sdk-app/old.apk",
            "org.andruna.targetsdk.old",
            [
                "platform field set",
                "own field set",
                "own program ended 5",
                "kept shell Started|b|token 0|",
                "ready",
            ],
        ),
        (
            "target-sdk-app/current.apk",
            "org.andruna.targetsdk.current",
            [
                "platform field threw java.lang.IllegalAccessException",
                "own field threw java.lang.IllegalAccessException",
                "own program refused",
                "kept shell Started|b|token 0|",
                "ready",
            ],
        ),
    ] {
        assert_eq!(world.install(apk), package);
        supervisor.start(package).expect("start");
        assert_eq!(world.wait_ready(package, "target", 0), want, "{package}");
    }

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
