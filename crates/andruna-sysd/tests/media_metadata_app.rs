//! MediaMetadataRetriever in an app process (ADR 0269):
//! `tests/media-metadata-app` asks an MP4 and an MP3 file what they say of
//! themselves, for their covers and for pictures by time and by index (each
//! picture's gray level names it), from every kind of data source, and what
//! Android refuses; ThumbnailUtils, which is built on it, makes thumbnails.
//!
//! Needs what crates/andruna-sysd/tests/window_activity.rs needs, with this
//! branch's libmedia_jni.so in the framework (cargo xtask guest-dev
//! framework, or the farm); skipped without it unless
//! `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.mediametadata";

/// The number after `key` in a list of "; key value".
fn number(list: &str, key: &str) -> i64 {
    list.split("; ")
        .find_map(|x| x.strip_prefix(key)?.strip_prefix(' ')?.parse().ok())
        .unwrap_or_else(|| panic!("{key} missing in {list:?}"))
}

/// The list without the values that depend on when and how Windows' encoders
/// made the clip.
fn without(list: &str, keys: &[&str]) -> String {
    let left: Vec<_> = list
        .split("; ")
        .filter(|x| !keys.iter().any(|k| x.starts_with(&format!("{k} "))))
        .collect();
    left.join("; ")
}

#[test]
fn an_app_reads_texts_covers_and_pictures() {
    let Some(world) = World::new("media-metadata") else {
        return;
    };
    let supervisor = world.supervisor();
    assert_eq!(
        world.install("media-metadata-app/media_metadata.apk"),
        PACKAGE
    );
    supervisor.start(PACKAGE).expect("start");
    let r = world.wait_ready(PACKAGE, "mr", 0);
    println!("{r:#?}");
    let find = |prefix: &str| {
        r.iter()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix:?} missing in {r:#?}"))
            .clone()
    };

    let clip = find("clip; ");
    assert_eq!(
        without(&clip, &["duration", "bitrate", "date"]),
        "clip; track 3/12; album The album; artist The artist; composer The composer; \
         genre Test; title Caf<233> clip; year 2026; tracks 2; mime video/mp4; \
         albumartist The band; disc 1/2; has-audio yes; has-video yes; width 160; height 120"
    );
    let ms = number(&clip, "duration");
    assert!((950..=1100).contains(&ms), "{clip}");
    assert!(number(&clip, "bitrate") > 0, "{clip}");
    // When it was made: 20261224T030908.000Z.
    let date = clip.split("; ").find_map(|x| x.strip_prefix("date "));
    assert!(
        date.is_some_and(|d| d.len() == 20 && d.starts_with("20") && d.ends_with(".000Z")),
        "{clip}"
    );
    assert_eq!(
        find("clip more "),
        "clip more rotation 0 pictures 30 rate 48000 place null image null"
    );
    assert_eq!(find("clip cover "), "clip cover same 16x16 blue");

    assert_eq!(find("all "), "all 30");
    // The clip has one sync sample, its first: there is no next one.
    assert_eq!(find("at any time "), "at any time 160x120 #0");
    assert_eq!(
        find("at 0.5 s "),
        "at 0.5 s sync 160x120 #0 closest 160x120 #15 next null"
    );
    assert_eq!(find("after the end "), "after the end 160x120 #29");
    assert_eq!(find("scaled "), "scaled 80x60 ok");
    assert_eq!(find("by index "), "by index 160x120 #7 last 160x120 #29");
    assert_eq!(
        find("four of them "),
        "four of them 160x120 #3 160x120 #4 160x120 #5 160x120 #6"
    );
    assert_eq!(
        find("configuration "),
        "configuration RGB_565 RGB_565 160x120 ok"
    );

    // The file says genre (17); the class makes it a name.
    let song = find("song; ");
    assert_eq!(
        without(&song, &["duration", "bitrate"]),
        "song; track 7/9; album The record; artist The singer; genre Rock; \
         title Caf<233> song; year 2025; tracks 1; mime audio/mpeg; \
         albumartist The choir; has-audio yes"
    );
    let ms = number(&song, "duration");
    assert!((2500..=2700).contains(&ms), "{song}");
    assert_eq!(number(&song, "bitrate"), 128_000, "{song}");
    assert_eq!(
        find("song cover "),
        "song cover same 16x16 blue picture null"
    );

    // A path, a file: URI, a MediaDataSource, a descriptor, a URI with
    // headers.
    assert_eq!(
        find("sources "),
        format!("sources{}", " same 160x120 ok".repeat(5))
    );
    // Upright, so with its sides exchanged.
    assert_eq!(
        find("turned "),
        "turned rotation 90 size 160x120 place +48.8584-002.2945/ cover none picture 120x160 ok"
    );
    assert_eq!(find("thumbnails "), "thumbnails 72x96 ok 16x16 blue");

    assert_eq!(
        find("without a source "),
        "without a source null null null IllegalStateException"
    );
    assert_eq!(
        find("not media "),
        "not media RuntimeException IllegalArgumentException IllegalArgumentException"
    );
    assert_eq!(
        find("not there "),
        "not there IllegalArgumentException IllegalArgumentException IllegalStateException \
         IllegalArgumentException"
    );
    assert_eq!(
        find("released "),
        "released IllegalStateException IllegalStateException"
    );

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
