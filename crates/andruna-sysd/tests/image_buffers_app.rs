//! HardwareBuffer, ImageReader, ImageWriter and the NDK's AImageReader in an
//! app process (ADR 0278): `tests/image-buffers-app` draws one picture, whose
//! corners have different colors, with every kind of producer (a canvas in
//! software and in hardware, OpenGL ES, a video decoder, an ImageWriter) and
//! reads it in memory, as a Bitmap and as a texture.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs, with this
//! branch's libandruna_view.so and libmediandk.so (cargo xtask guest-dev hwui
//! and framework, or the farm); skipped without it unless
//! `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.imagebuffers";

/// Each step and its answer.
const STEPS: &[(&str, &str)] = &[
    (
        "buffer",
        "64x48 format 1 layers 1 usage 103 closed false true IllegalStateException, \
         yuv true, yuv for the GPU false, protected false",
    ),
    ("parcel", "64x48 format 4 same"),
    ("canvas", "red green blue white"),
    ("hardware canvas", "64x48 red green blue white"),
    (
        "wrapped",
        "red green blue white, drawn red green blue white",
    ),
    ("hardware bitmap", "64x48 format 1"),
    ("writer", "red green blue white at 77"),
    ("yuv writer", "format 35 planes 3 wrong 0"),
    ("passed on", "red green blue white same"),
    ("limit", "IllegalStateException, then red green blue white"),
    ("latest", "listener true, image 2, then null"),
    (
        "video in memory",
        "30 frames, of the size 30, at another time 0, gray",
    ),
    (
        "video in buffers",
        "30 frames, of the size 30, at another time 0, gray",
    ),
    (
        "player limits",
        "refused 4 of 4 pitch 1.5, prepared refused 4 of 4 pitch 1.5 playing false",
    ),
    ("player held up", "completes, answers at once"),
    ("load", "ok"),
    ("opengl", "red green blue white at 1234567"),
    ("sampled", "red green blue white"),
    ("ndk buffer", "64x48 format 1 usage 3 same"),
    ("ndk planes", "0 planes 3 wrong 0"),
    (
        "ndk reader",
        "red green blue white at 5000, sampled red green blue white, removed 64",
    ),
];

#[test]
fn every_producer_fills_an_image_reader() {
    let Some(world) = World::new("image-buffers") else {
        return;
    };
    let supervisor = world.supervisor();
    assert_eq!(
        world.install("image-buffers-app/image_buffers.apk"),
        PACKAGE
    );
    supervisor.start(PACKAGE).expect("start");
    let r = world.wait_ready(PACKAGE, "images", 0);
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
