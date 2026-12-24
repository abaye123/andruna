//! Public classes of the platform with native methods of their own, end to
//! end from an app (`tests/class-natives-app`): the audio effects, which a
//! voice call library asks for before it records (none here, and that is the
//! answer), local sockets with a descriptor sent through them and the peer's
//! credentials, memory files, fences, the motion predictor and SELinux.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.natives";

#[test]
fn public_classes_have_their_native_methods() {
    let Some(world) = World::new("class-natives") else {
        return;
    };
    assert_eq!(
        world.install("class-natives-app/class-natives.apk"),
        PACKAGE
    );
    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start");
    let r = world.wait_ready(PACKAGE, "natives", 0);
    println!("{r:#?}");
    let r: Vec<&str> = r.iter().map(String::as_str).collect();
    let socket = concat!(
        "got hello descriptors 1 file end -1 peer true true",
        " answer ok"
    );
    assert_eq!(
        r,
        [
            "effects listed 0 echo false noise false gain false",
            // As an effect that a device's audio server does not find.
            concat!(
                "equalizer threw java.lang.RuntimeException: Cannot initialize effect engine",
                " for type: 0bed4300-ddd6-11db-8f34-0002a5d5c51b Error: -3"
            ),
            concat!(
                "visualizer sizes 128 to 1024 rate 20000",
                " Cannot initialize Visualizer engine, error: -3"
            ),
            &format!("abstract socket {socket}"),
            &format!("file socket {socket}"),
            "no socket Connection refused",
            "memory file read 8 [0, 0, 0, 0, 1, 2, 3, 0] purging false true",
            "fence valid true early false signaled true time -1 closed false",
            "predictor available false predicted null",
            "selinux enabled false enforced false context null",
            "ready"
        ]
    );

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
