//! Special app accesses and permissions the user changes, through the real
//! guest (ADR 0203). org.andruna.access (tests/special-access-app) requests
//! drawing over other apps, changing system settings, all files access and
//! the microphone, and holds none of them. The pages it opens for them
//! resolve and ask the user in sysd's dialog (answered here as the manager
//! does); what is allowed takes effect at once: the app writes a system
//! setting and its observer is told. Then the user changes permissions as
//! on the manager's page of the app: the running app sees it, and losing
//! the microphone ends its process with Android's reason. Last, with a new
//! system server, the setting and the app's media store items are there
//! (ADR 0128), without the one whose file it deleted.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_sysd::Supervisor;

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.access";
const OVERLAY: &str = "android.permission.SYSTEM_ALERT_WINDOW";
const WRITE: &str = "android.permission.WRITE_SETTINGS";
const FILES: &str = "android.permission.MANAGE_EXTERNAL_STORAGE";
const MICROPHONE: &str = "android.permission-group.MICROPHONE";

/// Waits until the app said `want` after its first `from` lines; those.
fn wait_for(world: &World, from: usize, want: &str) -> Vec<String> {
    let t = Instant::now();
    loop {
        let got: Vec<String> = world
            .reports(PACKAGE, "access")
            .into_iter()
            .skip(from)
            .collect();
        if got.iter().any(|g| g == want) {
            return got;
        }
        assert!(
            t.elapsed() < Duration::from_secs(150),
            "not within 150 s: {want:?}; said {got:#?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Answers the next dialog, which must ask for `permission`.
fn answer(sup: &Supervisor, permission: &str, with: u16) {
    let me = std::process::id();
    let t = Instant::now();
    loop {
        if let (_, Some(c)) = sup.dialogs().wait(me, Duration::from_millis(500)) {
            assert_eq!(c.package, PACKAGE);
            let DialogBody::Permission(p) = &c.body else {
                panic!("not a permission dialog: {:?}", c.body);
            };
            assert_eq!(p.group, permission);
            assert_eq!(p.permissions, [permission]);
            sup.dialogs().shown(me, c.id).unwrap();
            sup.dialogs().finish(me, c.id, with).unwrap();
            return;
        }
        assert!(
            t.elapsed() < Duration::from_secs(150),
            "no dialog for {permission}"
        );
    }
}

#[test]
fn the_user_allows_and_takes_back_what_an_app_may_do() {
    let Some(world) = World::new("special-access") else {
        return;
    };
    assert_eq!(world.install("special-access-app/access.apk"), PACKAGE);
    let supervisor = world.supervisor();

    supervisor.start(PACKAGE).expect("start");
    answer(&supervisor, OVERLAY, choice::ALLOW);
    answer(&supervisor, WRITE, choice::DENY);
    answer(&supervisor, FILES, choice::ALLOW);
    // Not allowed the first time: the page asks again.
    answer(&supervisor, WRITE, choice::ALLOW);
    let all = wait_for(
        &world,
        0,
        "now overlay=true write=true files=true mic=false",
    );
    eprintln!("{all:#?}");
    // Windows' own switches: Settings > Time & language > Date & time.
    let auto = andruna_sysd::auto_time::current();
    let auto = format!(
        "defaults time {} zone {}",
        u8::from(auto.time),
        u8::from(auto.zone)
    );
    for want in [
        auto.as_str(),
        "defaults setup 1 provisioned 1 airplane 0 accessibility 0 keyboard [] name true animation 1.0",
        "defaults brightness 102 mode 0 font true",
        "defaults location true bluetooth true",
        "unset null -1",
        "timeout 60000",
        "start overlay=false write=false files=false mic=false again=false",
        "resolves overlay true",
        "resolves write true",
        "resolves files true",
        "denied SecurityException",
        "secure SecurityException",
        "page overlay 0 overlay=true write=false files=false mic=false",
        "page write 0 overlay=true write=false files=false mic=false",
        "page files 0 overlay=true write=false files=true mic=false",
        "page write 0 overlay=true write=true files=true mic=false",
        "put screen_off_timeout true",
        "allowed ok",
        "invalid IllegalArgumentException",
        "own IllegalArgumentException",
        "window ok",
        "media kept.jpg 5 image/jpeg note",
        "media deleted gone",
    ] {
        assert!(
            all.iter().any(|l| l == want),
            "{want:?} missing in {all:#?}"
        );
    }
    wait_for(&world, 0, "changed true 120000");
    wait_for(
        &world,
        0,
        "told android:system_alert_window org.andruna.access",
    );
    let once = "told once android:write_settings org.andruna.access";
    wait_for(&world, 0, once);

    // The manager's page of the app: what needs no new process.
    let pid = supervisor.host_pid(PACKAGE).expect("it runs");
    supervisor.set_permission(PACKAGE, WRITE, false).unwrap();
    wait_for(
        &world,
        0,
        "now overlay=true write=false files=true mic=false",
    );
    supervisor
        .set_permission(PACKAGE, MICROPHONE, true)
        .unwrap();
    wait_for(
        &world,
        0,
        "now overlay=true write=false files=true mic=true",
    );
    assert_eq!(supervisor.host_pid(PACKAGE), Some(pid));
    // It stopped watching that op before the second change.
    let said = world.reports(PACKAGE, "access");
    assert_eq!(said.iter().filter(|l| *l == once).count(), 1, "{said:#?}");

    // Taking the microphone back ends the process, as on Android.
    let from = world.reports(PACKAGE, "access").len();
    supervisor
        .set_permission(PACKAGE, MICROPHONE, false)
        .unwrap();
    assert!(
        supervisor
            .wait_exit(PACKAGE, pid, Duration::from_secs(15))
            .is_some(),
        "{PACKAGE} did not end"
    );
    supervisor.start(PACKAGE).expect("start again");
    let got = wait_for(
        &world,
        from,
        "start overlay=true write=false files=true mic=false again=true",
    );
    // ApplicationExitInfo.REASON_PERMISSION_CHANGE.
    assert!(got.contains(&"exit 8".to_string()), "{got:#?}");
    wait_for(&world, from, "watching");

    // A new system server over the same data.
    supervisor.shutdown();
    drop(supervisor);
    let from = world.reports(PACKAGE, "access").len();
    let supervisor = world.supervisor();
    supervisor.start(PACKAGE).expect("start a third time");
    let got = wait_for(&world, from, "watching");
    for want in [
        "timeout 120000",
        "start overlay=true write=false files=true mic=false again=true",
        "media kept.jpg 5 image/jpeg note",
        "media deleted gone",
        "media new id true",
    ] {
        assert!(
            got.iter().any(|l| l == want),
            "{want:?} missing in {got:#?}"
        );
    }

    supervisor.shutdown();
    let root = world.root.clone();
    drop(world);
    let _ = std::fs::remove_dir_all(&root);
}
