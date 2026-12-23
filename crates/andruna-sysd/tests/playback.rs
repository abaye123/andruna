//! What an app plays takes its time, end to end from an app
//! (`tests/playback-app`), which plays silence on an AudioTrack, a
//! MediaPlayer, a SoundPool and a ToneGenerator. It is the same on a PC
//! without an output, as CI's are: the sound plays into nothing (ADR 0114).
//! What is heard is checked by audio_app.rs, which needs an output.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs; skipped
//! without it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.playback";

/// `line` up to its last word, and that word as a number.
fn time(line: &str) -> (&str, i64) {
    let (what, ms) = line.rsplit_once(' ').expect("a time at the end");
    (what, ms.parse().expect("a number"))
}

#[test]
fn what_an_app_plays_takes_its_time() {
    let Some(world) = World::new("playback") else {
        return;
    };
    assert_eq!(world.install("playback-app/playback.apk"), PACKAGE);
    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start");
    let r = world.wait_ready(PACKAGE, "playback", 0);
    println!("{r:#?}");
    let find = |prefix: &str| -> &str {
        r.iter()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix:?} missing in {r:?}"))
    };
    assert!(!r.iter().any(|l| l.starts_with("failed")), "{r:?}");

    assert_eq!(find("output "), "output rate true frames true native true");
    // One second, on a busy PC some more.
    let (what, ms) = time(find("streaming "));
    assert_eq!(what, "streaming state 1 wrote 44100 played 22050 after");
    assert!((900..=3000).contains(&ms), "{ms} ms");
    let (what, ms) = time(find("static "));
    assert_eq!(what, "static played 11025 after");
    assert!((400..=2500).contains(&ms), "{ms} ms");
    let (what, ms) = time(find("player "));
    assert_eq!(what, "player duration 1000 completed true after");
    assert!((900..=3000).contains(&ms), "{ms} ms");
    assert_eq!(find("pool "), "pool plays true");
    assert_eq!(find("tone "), "tone starts true");

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
