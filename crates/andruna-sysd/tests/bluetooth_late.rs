//! Bluetooth that the user turns on after Andruna started: apps see it on
//! (org.andruna.chat, tests/bluetooth-classic-app). In a process of its
//! own, beside bluetooth_classic.rs, which uses the same app.
//!
//! The radio is made up (andruna-bluetooth's tests/fake): the PC's own
//! radio is neither read nor touched.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_bluetooth::audio::A2DP;

#[path = "../../andruna-bluetooth/tests/fake/mod.rs"]
#[allow(dead_code)]
mod fake;
use fake::Radio;

mod common;
use common::app_world::World;

const APP: &str = "org.andruna.chat";
const NEARBY: &str = "android.permission-group.NEARBY_DEVICES";

#[test]
fn a_radio_turned_on_later_is_on_for_apps() {
    let Some(world) = World::new("bluetooth-late") else {
        return;
    };
    assert_eq!(world.install("bluetooth-classic-app/chat.apk"), APP);
    let radio = Radio::turned_on_later();
    radio.device(0x0011_22aa_bb02, "Speaker", 0x24_0414, true, A2DP);
    let sup = world.supervisor();
    sup.set_bluetooth(Arc::new(radio));
    sup.start(APP).expect("start");
    let end = Instant::now() + Duration::from_secs(60);
    let wait = |what: &str| {
        while !world.reports(APP, "chat").iter().any(|l| l.contains(what)) {
            let all = world.reports(APP, "chat");
            assert!(Instant::now() < end, "want {what:?}, got {all:#?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait("ready");
    sup.set_permission(APP, NEARBY, true).unwrap();
    let files = world.store.data_dir(APP).join(r"data\user\0").join(APP);
    let files = files.join("files");
    std::fs::create_dir_all(&files).unwrap();
    // The framework gives no paired devices while the adapter is off.
    let on = Instant::now() + Duration::from_secs(10);
    for n in 1.. {
        std::fs::write(files.join("command"), format!("{n} bonded.")).unwrap();
        wait(&format!("{n} bonded="));
        if world
            .reports(APP, "chat")
            .iter()
            .any(|l| l.contains("Speaker"))
        {
            break;
        }
        assert!(Instant::now() < on, "the adapter stays off for the app");
        std::thread::sleep(Duration::from_millis(200));
    }
}
