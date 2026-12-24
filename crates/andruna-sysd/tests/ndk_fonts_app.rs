//! The system fonts of the NDK's libandroid.so and its permission check
//! (ADR 0113) from an app (`tests/ndk-fonts-app`): the library loads, lists
//! the fonts `SystemFonts` lists in Java, matches a text to the font Java
//! draws it with, and gets `checkPermission`'s answers. Once with an x86_64
//! library and, on an x64 PC, once with an arm64 one (ADR 0118).
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
use common::app_world::World;

/// Each step and its answer. A match: the font, its weight, how many UTF-16
/// units of the text it is for. A permission: the call's status (0 is
/// PERMISSION_MANAGER_STATUS_OK) and its result (0 granted, -1 denied).
const STEPS: &[(&str, &str)] = &[
    ("load", "ok"),
    ("listed", "as in Java, more than one true, absent 0"),
    ("latin", "as in Java, 400 5"),
    ("bold", "as in Java, 700 5"),
    ("serif", "as in Java, 400 5"),
    ("no family", "as in Java, 400 5"),
    ("hebrew", "as in Java, 400 4"),
    ("emoji", "as in Java, 400 1"),
    ("granted", "0 0"),
    ("not asked for", "0 -1"),
    ("unknown", "0 -1"),
];

#[test]
fn the_ndks_fonts_are_javas() {
    let Some(world) = World::new("ndk-fonts") else {
        return;
    };
    let mut apps = vec![("ndk-fonts-app/ndkfonts.apk", "org.andruna.ndkfonts")];
    if cfg!(target_arch = "x86_64") {
        apps.push((
            "ndk-fonts-app/ndkfonts-arm64.apk",
            "org.andruna.ndkfonts.arm64",
        ));
    }
    let supervisor = world.supervisor();
    for (apk, package) in apps {
        assert_eq!(world.install(apk), package);
        supervisor.start(package).expect("start");
        let r = world.wait_ready(package, "ndkfonts", 0);
        println!("{package}: {r:#?}");
        let wrong: Vec<_> = STEPS
            .iter()
            .filter(|(step, answer)| !r.contains(&format!("{step}: {answer}")))
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?} missing in {r:#?}");
    }

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
