//! Symbolic links in an app's own directory, end to end from an app
//! (`tests/links-app`): made by `Os.symlink` and `java.nio.file`, followed
//! by files and directories, in the app's container and without any right
//! of the user's.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.links";

/// Each step and what Android answers.
const STEPS: &[(&str, &str)] = &[
    ("make", "ok"),
    ("read", "first by v1 and current/lib/data"),
    // The size of a link is its target's length.
    ("kind", "true true true false 2"),
    ("canonical", "true"),
    (
        "walk",
        "current data v1 v1/lib v1/lib/data | current current/lib current/lib/data data v1 \
         v1/lib v1/lib/data",
    ),
    ("switch", "second true"),
    ("dangling", "false true"),
    ("again", "EEXIST"),
    ("circle", "ELOOP"),
    ("shared storage", "EPERM"),
    ("delete", "true true"),
];

#[test]
fn an_app_makes_and_follows_links() {
    let Some(world) = World::new("links") else {
        return;
    };
    assert_eq!(world.install("links-app/links.apk"), PACKAGE);
    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start");
    let r = world.wait_ready(PACKAGE, "links", 0);
    println!("{r:#?}");
    let wrong: Vec<_> = STEPS
        .iter()
        .filter(|(step, answer)| !r.contains(&format!("{step}: {answer}")))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?} missing in {r:#?}");

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
