//! The NDK's camera library (libcamera2ndk.so, ADR 0198) from an app
//! (`tests/camera-ndk-app`) on a PC with a back and a front camera: the
//! library loads, lists no camera (they have hardware level LEGACY,
//! ADR 0156), opens none, and reads the characteristics CameraManager
//! gives in Java.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::sync::Arc;

mod common;
use common::app_world::World;
use common::synthetic_camera::SyntheticCameras;

const PACKAGE: &str = "org.andruna.camerandk";

/// Each step and its answer: 0 is ACAMERA_OK, -10001
/// ACAMERA_ERROR_INVALID_PARAMETER, -10004 ACAMERA_ERROR_METADATA_NOT_FOUND.
const STEPS: &[(&str, &str)] = &[
    ("load", "ok"),
    // INFO_SUPPORTED_HARDWARE_LEVEL_LEGACY.
    ("java", "2 of level 2"),
    (
        "ndk",
        "list 0 of 0, callbacks 0 0 0, characteristics -10001 0, open -10001 0",
    ),
    // LENS_FACING_BACK is 1 and FRONT 0; JPEG streams have the NDK's format.
    (
        "metadata 0",
        "facing 1, jpeg 1, blob 0, input 0, tags 1 1, absent -10004",
    ),
    (
        "metadata 1",
        "facing 0, jpeg 1, blob 0, input 0, tags 1 1, absent -10004",
    ),
    ("other object", "false"),
    ("outputs", "failed 0, no request -10001, no window -10001"),
];

#[test]
fn the_ndks_camera_library_loads_and_lists_no_legacy_camera() {
    let Some(world) = World::new("camera-ndk") else {
        return;
    };
    assert_eq!(world.install("camera-ndk-app/camerandk.apk"), PACKAGE);
    let supervisor = world.supervisor();
    supervisor.set_cameras(Arc::new(SyntheticCameras::new()));
    supervisor.start(PACKAGE).expect("start");
    let r = world.wait_ready(PACKAGE, "camerandk", 0);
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
