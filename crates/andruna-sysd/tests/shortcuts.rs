//! An app's own shortcuts in its jump list (ADR 0251): those of its
//! resources and those it sets, their icons, and what the user's choice
//! opens. The test APK is tests/shortcut-app. This instance keeps the lists
//! as shell links in its own folder, not in Windows' jump lists; their
//! arguments are what the launcher is run with.
//!
//! Needs what tests/notification.rs needs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_pkg::desktop::shortcut_arguments;
use andruna_pkg::sys::{Shortcut, read_shortcut};
use andruna_sysd::Supervisor;

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.shortcuts";
const WAIT: Duration = Duration::from_secs(120);
const DANA: &str = "chat \u{5d3}\u{5e0}\u{5d4}";

struct Test {
    world: World,
    supervisor: Arc<Supervisor>,
}

impl Test {
    fn list(&self) -> Vec<Shortcut> {
        let dir = self
            .world
            .root
            .join(r"start-menu\.jump-lists\Andruna.App.org.andruna.shortcuts");
        (0..)
            .map_while(|i| read_shortcut(&dir.join(format!("{i}.lnk"))).ok())
            .collect()
    }

    /// Waits until the list has the shortcuts `ids`, in this order.
    fn shown(&self, ids: &[&str]) -> Vec<Shortcut> {
        let want: Vec<String> = ids.iter().map(|i| shortcut_arguments(PACKAGE, i)).collect();
        let end = Instant::now() + WAIT;
        loop {
            let list = self.list();
            if list.iter().map(|s| &s.arguments).eq(&want) {
                return list;
            }
            assert!(Instant::now() < end, "not {ids:?}: {list:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn reports(&self) -> Vec<String> {
        self.world.reports(PACKAGE, "shortcuts")
    }

    /// Waits for the `n`th line `want` from the app.
    fn report(&self, want: &str, n: usize) {
        let end = Instant::now() + WAIT;
        while self.reports().iter().filter(|l| *l == want).count() < n {
            assert!(
                Instant::now() < end,
                "no {n} x `{want}`: {:?}",
                self.reports()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn open(&self, id: &str) {
        self.supervisor
            .open_shortcut(PACKAGE, id, None)
            .expect("open");
    }

    fn stop(&self) {
        let pid = self.supervisor.host_pid(PACKAGE).expect("the app runs");
        self.supervisor.stop(PACKAGE).expect("stop");
        assert!(
            self.supervisor
                .wait_exit(PACKAGE, pid, Duration::from_secs(30))
                .is_some(),
            "the app did not end"
        );
    }
}

#[test]
fn an_apps_shortcuts_are_shown_and_open() {
    let Some(world) = World::new("shortcuts") else {
        return;
    };
    assert_eq!(world.install("shortcut-app/shortcuts.apk"), PACKAGE);
    let supervisor = world.supervisor();
    let mut t = Test { world, supervisor };
    t.supervisor.start(PACKAGE).expect("start");
    t.report("manifest [compose]", 1);
    t.report("a manifest shortcut stays", 1);
    t.report("ready", 1);

    // The manifest's first, then the app's by rank.
    let list = t.shown(&["compose", DANA, "chat 2"]);
    assert_eq!(list[1].description, "Dana");
    assert_eq!(list[2].description, "Later");
    assert!(
        ["Compose", "\u{5db}\u{5ea}\u{5d9}\u{5d1}\u{5d4}"].contains(&&*list[0].description),
        "{:?}",
        list[0].description
    );
    // The icons are the app's drawable, its bitmap, and none.
    let icons = t.world.root.join("shortcuts");
    let icon = |s: &Shortcut| s.icon.clone().filter(|p| p.starts_with(&icons));
    let red = icon(&list[1]).expect("a bitmap icon");
    assert!(red.is_file() && icon(&list[0]).expect("a drawable icon").is_file());
    assert_eq!(icon(&list[2]), None);

    // Into the running app: a stack of two, the last one on top.
    t.open(DANA);
    t.report("opened shortcut:dana 7 root=false", 1);
    // An activity only the app may start, and the process starts for it.
    t.stop();
    t.open("compose");
    t.report("opened shortcut:compose 0 root=true", 1);

    // After a start of Andruna: what was kept, with its icon.
    t.supervisor.shutdown();
    t.supervisor = t.world.supervisor();
    t.open("chat 2");
    t.report("opened shortcut:later 7 root=true", 1);
    // The app removed that one now.
    let list = t.shown(&["compose", DANA]);
    assert_eq!(icon(&list[1]), Some(red.clone()));
    assert!(red.is_file());
    // Chosen from a list that was still open: the app opens.
    t.stop();
    let main = t.reports().iter().filter(|l| *l == "main resumed").count();
    t.open("chat 2");
    t.report("main resumed", main + 1);

    // Ids and labels are the app's business.
    let log = std::fs::read_to_string(t.world.root.join("sysd.log")).unwrap();
    assert!(
        !log.lines()
            .any(|l| (l.contains("chat") || l.contains("Dana")) && !l.contains("event=app_output")),
        "a shortcut is in the log"
    );
    // Nor as the system server tells it, in hex.
    let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    assert!(log.contains("@andruna shortcuts "));
    assert!(!log.contains(&hex(DANA)) && !log.contains(&hex("chat 2")));
    assert!(t.supervisor.open_shortcut(PACKAGE, "", None).is_err());

    // Updated: read again from the new files, they stay.
    t.stop();
    assert_eq!(t.world.install("shortcut-app/shortcuts.apk"), PACKAGE);
    assert!(t.supervisor.package_installed(PACKAGE));
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        t.shown(&["compose", DANA]);
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = std::fs::read_to_string(t.world.root.join("sysd.log")).unwrap();
    assert!(!log.contains("cannot parse /data/app"));

    // Uninstalled, nothing is left of them.
    t.world.store.uninstall(PACKAGE, false).expect("uninstall");
    assert!(t.list().is_empty());
    assert!(
        t.supervisor
            .open_shortcut(PACKAGE, "compose", None)
            .is_err()
    );
}
