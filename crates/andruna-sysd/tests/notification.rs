//! An app posts notifications through the real guest (ADR 0096, 0200): the
//! test APK (tests/notification-app) creates channels and posts
//! notifications with icons of each kind, a picture and progress; the
//! system server's `notification` service writes them on the control
//! channel and sysd publishes NotificationPosted with the drawn logo. Then
//! the system server starts again: the channels are there, and the app can
//! cancel a notification from before. Last, the system server ends while the
//! disk holds up the replacement of its file, and the next one has the last
//! change (ADR 0204).
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs (the ART root
//! with the framework and andruna-services.jar, the system root, andruna-app);
//! skipped without them unless `ANDRUNA_REQUIRE_GUEST=1` /
//! `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use andruna_pkg::testkit::disk::HeldFile;

use andruna_ipc::{EventKind, Notification, Progress, Response};
use andruna_sysd::events::Events;

mod common;
use common::app_world::{World, png_pixel};

const PACKAGE: &str = "org.andruna.notify";
const NOTIFICATIONS: &str = "android.permission-group.NOTIFICATIONS";

/// The file of the system server's notification service.
fn state_file(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find_map(|p| {
            if p.is_dir() {
                state_file(&p)
            } else {
                (p.file_name()? == "notifications.bin").then_some(p)
            }
        })
}

/// Reads events until `done` says so for what came so far.
fn events_until(events: &Events, mut done: impl FnMut(&EventKind) -> bool) {
    let end = Instant::now() + Duration::from_secs(180);
    let mut after = 0;
    while Instant::now() < end {
        let Response::Events {
            next, events: got, ..
        } = events.wait(events.epoch(), after, Duration::from_secs(5))
        else {
            panic!("not an events response");
        };
        after = next;
        for e in got {
            if let EventKind::AppCrashed {
                package, reason, ..
            } = &e.kind
                && package == PACKAGE
            {
                panic!("the app crashed: {reason}");
            }
            if done(&e.kind) {
                return;
            }
        }
    }
    panic!("the events did not come within 180 s");
}

#[test]
fn app_notifications_are_published_and_outlive_the_system_server() {
    let Some(world) = World::new("notify") else {
        return;
    };
    assert_eq!(
        world.install_notifying("notification-app/notify.apk"),
        PACKAGE
    );

    let supervisor = world.supervisor();
    let t = Instant::now();
    supervisor.start(PACKAGE).expect("start");
    let mut posted: HashMap<i32, Notification> = HashMap::new();
    events_until(supervisor.events(), |e| {
        if let EventKind::NotificationPosted(n) = e
            && n.package == PACKAGE
        {
            if posted.is_empty() {
                println!(
                    "notification: start to NotificationPosted {:.1} ms",
                    t.elapsed().as_secs_f64() * 1000.0
                );
            }
            posted.insert(n.id, n.clone());
        }
        posted.len() == 4
    });

    let first = &posted[&42];
    assert_eq!(
        *first,
        Notification {
            package: PACKAGE.into(),
            id: 42,
            tag: "chat".into(),
            channel: "messages".into(),
            title: "Hello".into(),
            text: "From Andruna, all of it".into(),
            // NotificationManager.IMPORTANCE_HIGH, the channel's.
            importance: 4,
            activity: "org.andruna.notify.ThreadActivity".into(),
            icon_png: first.icon_png.clone(),
            sub_text: String::new(),
            picture: Vec::new(),
            progress: None,
            alert_once: false,
            actions: Vec::new(),
        }
    );
    // The PNG is one red pixel: an icon with colors is shown as it is.
    let ([r, g, b, a], size) = png_pixel(&first.icon_png, 500, 500);
    assert_eq!(size, (96, 96));
    assert!(r > 200 && g < 60 && b < 60 && a == 255, "{r} {g} {b} {a}");

    let copying = &posted[&2];
    assert_eq!(copying.progress, Some(Progress::PerMille(425)));
    assert_eq!(copying.sub_text, "Files");
    assert_eq!(copying.text, "3 of 7");
    assert!(copying.alert_once);
    assert_eq!(copying.importance, 2);
    // The white vector from the app's resources on the color it set.
    assert_eq!(png_pixel(&copying.icon_png, 500, 500).0, [255; 4]);
    assert_eq!(
        png_pixel(&copying.icon_png, 500, 80).0,
        [0x00, 0x55, 0xaa, 255]
    );

    let photo = &posted[&3];
    // The large icon its provider gives.
    let ([r, g, b, _], _) = png_pixel(&photo.icon_png, 300, 300);
    assert!(r < 60 && g > 200 && b < 60, "{r} {g} {b}");
    assert!(
        photo.picture.starts_with(&[0xff, 0xd8, 0xff]) || photo.picture.starts_with(b"\x89PNG"),
        "no picture: {} bytes",
        photo.picture.len()
    );
    assert_eq!(posted[&5].progress, Some(Progress::Busy));

    let r = world.wait_ready(PACKAGE, "notify", 0);
    println!("first run: {r:?}");
    assert!(r.contains(&"delegate null".to_string()), "{r:?}");
    assert!(r.contains(&format!("delegate {PACKAGE}")), "{r:?}");
    // The service collects changes before it writes them.
    std::thread::sleep(Duration::from_secs(2));
    supervisor.shutdown();
    drop(supervisor);

    // A new system server over the same data.
    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start again");
    let file = state_file(&world.root).expect("notifications.bin");
    let mut held = None;
    let mut removed = Vec::new();
    events_until(supervisor.events(), |e| {
        if let EventKind::NotificationRemoved { package, id, tag } = e
            && package == PACKAGE
        {
            removed.push((*id, tag.clone()));
            // The server has read the file, and the app is yet to come.
            held.get_or_insert_with(|| HeldFile::hold(&file).expect("hold"));
        }
        removed.len() == 2
    });
    // The ongoing one ended with the process that posted it, then the app
    // cancels the one it names.
    assert_eq!(removed, [(5, String::new()), (42, "chat".into())]);
    let again = world.wait_ready(PACKAGE, "notify", r.len());
    println!("second run: {again:?}");
    assert_eq!(
        again[0],
        format!("again: channels 2, messages Messages 4, active 0, delegate {PACKAGE}")
    );
    assert_eq!(again[1], "again: now Chat 3");

    // Andruna closes soon after the change, and the file cannot be replaced
    // yet: what the app changed is there for the next system server.
    let held = held.expect("held");
    assert!(held.wait_asked(Duration::from_secs(60)));
    let t = Instant::now();
    supervisor.shutdown();
    println!(
        "notification: the end with a held file took {:.1} ms",
        t.elapsed().as_secs_f64() * 1000.0
    );
    drop(supervisor);
    let log = std::fs::read_to_string(world.root.join("sysd.log")).unwrap();
    assert!(!log.contains("are not on disk"), "the end gave up a change");
    let before = world.reports(PACKAGE, "notify").len();
    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start a third time");
    let third = world.wait_ready(PACKAGE, "notify", before);
    println!("third run: {third:?}");
    assert_eq!(
        third[0],
        format!("again: channels 2, messages Chat 3, active 0, delegate {PACKAGE}")
    );
    // The file gets its state once the disk answers.
    drop(held);
    let left = || {
        std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .filter(|n| n.starts_with("notifications.bin."))
            .collect::<Vec<_>>()
    };
    let end = Instant::now() + Duration::from_secs(60);
    while !left().is_empty() {
        assert!(Instant::now() < end, "left beside the file: {:?}", left());
        std::thread::sleep(Duration::from_millis(50));
    }

    // The user turns the app's notifications off: those Windows still shows
    // from the first run go.
    supervisor
        .set_permission(PACKAGE, NOTIFICATIONS, false)
        .unwrap();
    let mut removed = Vec::new();
    events_until(supervisor.events(), |e| {
        if let EventKind::NotificationRemoved { package, id, .. } = e
            && package == PACKAGE
            && *id != 42
        {
            removed.push(*id);
        }
        removed.len() == 2
    });
    removed.sort();
    assert_eq!(removed, [2, 3]);
    // What it posts now is not shown, but the controls of what it plays are.
    let before = world.reports(PACKAGE, "notify").len();
    if supervisor.host_pid(PACKAGE).is_some() {
        supervisor.stop(PACKAGE).expect("stop");
    }
    supervisor.start(PACKAGE).expect("start with them off");
    events_until(supervisor.events(), |e| {
        if let EventKind::NotificationPosted(n) = e {
            assert_eq!((n.id, n.title.as_str()), (9, "Playing"));
            return true;
        }
        false
    });
    let off = world.wait_ready(PACKAGE, "notify", before);
    assert!(off.contains(&"off: active 1".to_string()), "{off:?}");

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
