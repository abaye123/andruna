//! The home network's permission (ADR 0247) through the real guest.
//! org.andruna.lan (tests/local-network-app) targets Android 17: it asks for
//! ACCESS_LOCAL_NETWORK and connects to a private address from two threads at
//! the same time, which is one question. Refused, every way to the local
//! network fails with Android's error, also after a restart and an update,
//! and nobody is asked again. The switch on the app's page takes effect in
//! the running process, and turning it off ends the process. A second app,
//! from before Android 17, has the permission until its own switch is off.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`. The
//! addresses are of nobody: no device of the network is needed or reached.

use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, PermissionState, choice};
use andruna_sysd::Supervisor;

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.lan";
const GROUP: &str = "android.permission-group.LOCAL_NETWORK";
const REFUSED: &str = "now held=false tcp=refused udp=EPERM group=EPERM os=EPERM nsd=failed";

fn said(world: &World, from: usize) -> Vec<String> {
    world
        .reports(PACKAGE, "lan")
        .into_iter()
        .skip(from)
        .collect()
}

/// Waits until the app said something `ok` accepts after its first `from`
/// lines.
fn wait_for(world: &World, from: usize, what: &str, ok: impl Fn(&str) -> bool) -> String {
    let t = Instant::now();
    loop {
        let got = said(world, from);
        if let Some(l) = got.iter().find(|l| ok(l)) {
            return l.clone();
        }
        assert!(
            t.elapsed() < Duration::from_secs(150),
            "not within 150 s: {what}; said {got:#?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Waits for the question about [`PACKAGE`] and answers "Don't allow".
fn refuse_when_asked(sup: &Supervisor) {
    let me = std::process::id();
    let t = Instant::now();
    loop {
        assert!(t.elapsed() < Duration::from_secs(150), "no question");
        if let (_, Some(c)) = sup.dialogs().wait(me, Duration::from_millis(500)) {
            assert_eq!(c.package, PACKAGE);
            let DialogBody::Permission(p) = &c.body else {
                panic!("not a permission dialog: {:?}", c.body);
            };
            assert_eq!(p.group, GROUP);
            assert!(!p.one_time);
            sup.dialogs().shown(me, c.id).unwrap();
            sup.dialogs().finish(me, c.id, choice::DENY).unwrap();
            return;
        }
    }
}

fn no_dialog(sup: &Supervisor, during: Duration) {
    let t = Instant::now();
    while t.elapsed() < during {
        if let (_, Some(c)) = sup
            .dialogs()
            .wait(std::process::id(), Duration::from_millis(200))
        {
            panic!("asked again: {:?}", c.body);
        }
    }
}

fn state(sup: &Supervisor, package: &str) -> Option<PermissionState> {
    sup.permission_settings(package)
        .into_iter()
        .find(|s| s.name == GROUP)
        .map(|s| s.state)
}

/// What an app that may use the local network says: nobody answers its
/// connection, and nothing is refused.
fn allowed(l: &str) -> bool {
    l.starts_with("now held=true tcp=slow") && !l.contains("EPERM") && l.ends_with("nsd=started")
}

#[test]
fn the_home_network_is_asked_for_once_and_refused_on_every_path() {
    let Some(world) = World::new("local-network") else {
        return;
    };
    assert_eq!(world.install("local-network-app/lan.apk"), PACKAGE);
    let other = world.install("net-app/net.apk");
    let sup = world.supervisor();
    // From before Android 17: on, without a question.
    assert_eq!(state(&sup, &other), Some(PermissionState::On));
    assert_eq!(state(&sup, PACKAGE), Some(PermissionState::Off));

    // The request and two connections at once are one question.
    sup.start(PACKAGE).expect("start");
    refuse_when_asked(&sup);
    let refused = |l: &str| l.starts_with(REFUSED);
    wait_for(&world, 0, REFUSED, refused);
    no_dialog(&sup, Duration::from_secs(3));
    // The connections that waited for the answer failed too.
    let first = |l: &str| l == "first refused" || l == "first slow";
    wait_for(&world, 0, "first", first);
    assert!(!said(&world, 0).iter().any(|l| l == "first connected"));

    // One app's answer is not another's.
    assert_eq!(state(&sup, &other), Some(PermissionState::On));
    assert!(sup.holds_local_network(&other) && !sup.holds_local_network(PACKAGE));

    // The switch: in the running process.
    let pid = sup.host_pid(PACKAGE).expect("it runs");
    let from = said(&world, 0).len();
    sup.set_permission(PACKAGE, GROUP, true).unwrap();
    wait_for(&world, from, "allowed", allowed);
    assert_eq!(sup.host_pid(PACKAGE), Some(pid));
    // And with a new process, whose token has the capability.
    sup.stop(PACKAGE).unwrap();
    sup.wait_exit(PACKAGE, pid, Duration::from_secs(15));
    let from = said(&world, 0).len();
    sup.start(PACKAGE).expect("start again");
    wait_for(&world, from, "allowed at the start", allowed);

    // Off ends the process; the next one is refused and nobody is asked.
    let pid = sup.host_pid(PACKAGE).expect("it runs");
    let from = said(&world, 0).len();
    sup.set_permission(PACKAGE, GROUP, false).unwrap();
    assert!(
        sup.wait_exit(PACKAGE, pid, Duration::from_secs(15))
            .is_some(),
        "{PACKAGE} did not end"
    );
    assert_eq!(state(&sup, PACKAGE), Some(PermissionState::Off));

    // An update keeps the answer.
    assert_eq!(world.install("local-network-app/lan.apk"), PACKAGE);
    assert_eq!(state(&sup, PACKAGE), Some(PermissionState::Off));
    assert!(!sup.use_local_network(PACKAGE), "refused, and not asked");
    assert!(sup.start(PACKAGE).is_ok());
    wait_for(&world, from, "start false", |l| l == "start false");

    // The other app's switch is its own.
    sup.set_permission(&other, GROUP, false).unwrap();
    assert!(!sup.holds_local_network(&other));
    sup.set_permission(PACKAGE, GROUP, true).unwrap();
    assert!(!sup.holds_local_network(&other) && sup.holds_local_network(PACKAGE));

    // An uninstall ends the answer, a yes too: the user is asked again.
    for keep_data in [true, false] {
        if let Some(pid) = sup.host_pid(PACKAGE) {
            sup.stop(PACKAGE).unwrap();
            sup.wait_exit(PACKAGE, pid, Duration::from_secs(15));
        }
        sup.set_permission(PACKAGE, GROUP, true).unwrap();
        world.store.uninstall(PACKAGE, keep_data).unwrap();
        assert!(!sup.holds_local_network(PACKAGE), "not installed");
        assert_eq!(world.install("local-network-app/lan.apk"), PACKAGE);
        assert_eq!(state(&sup, PACKAGE), Some(PermissionState::Off));
        sup.start(PACKAGE).expect("start after the install");
        refuse_when_asked(&sup);
    }
}
