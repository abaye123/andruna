//! The actions of an app's notification (ADR 0207): the buttons the event
//! names, and presses on them the way the launcher passes them on. The test
//! APK (tests/notification-app) reports what reaches its receiver, service
//! and activity. Nothing is shown: the test reads sysd's events, as the
//! manager does.
//!
//! Needs what tests/notification.rs needs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_ipc::{EventKind, Notification, NotificationAction, Response};
use andruna_sysd::Supervisor;
use andruna_sysd::framework::ActionPress;

mod common;
use common::app_world::World;

const PACKAGE: &str = "org.andruna.notify";
const WAIT: Duration = Duration::from_secs(120);

/// How long an app counts as seen after its activity (SEEN_MS of the
/// activity service), and a little more.
const SEEN: Duration = Duration::from_secs(12);

struct Test {
    world: World,
    supervisor: Arc<Supervisor>,
}

impl Test {
    /// The notification, once it has the title `title`.
    fn posted(&self, title: &str) -> Notification {
        let events = self.supervisor.events();
        let end = Instant::now() + WAIT;
        let mut after = 0;
        while Instant::now() < end {
            let Response::Events {
                next, events: got, ..
            } = events.wait(events.epoch(), after, Duration::from_secs(2))
            else {
                panic!("not an events response");
            };
            after = next;
            for e in got {
                match e.kind {
                    EventKind::NotificationPosted(n) if n.title == title => return n,
                    EventKind::AppCrashed { reason, .. } => panic!("the app crashed: {reason}"),
                    _ => {}
                }
            }
        }
        panic!("no notification `{title}`");
    }

    fn reports(&self) -> Vec<String> {
        self.world.reports(PACKAGE, "notify")
    }

    /// Waits for the line `want` from the app.
    fn report(&self, want: &str) {
        let end = Instant::now() + WAIT;
        while !self.reports().iter().any(|l| l == want) {
            assert!(
                Instant::now() < end,
                "no `{want}` from the app: {:?}",
                self.reports()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The user presses the button `title` of `n`, as shown there.
    fn press(&self, n: &Notification, title: &str, text: &str) {
        self.supervisor
            .press_notification_action(PACKAGE, &press_of(n, title, text), None)
            .expect("press");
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

fn press_of<'a>(n: &'a Notification, title: &str, text: &'a str) -> ActionPress<'a> {
    let a: &NotificationAction = n
        .actions
        .iter()
        .find(|a| a.title == title)
        .unwrap_or_else(|| panic!("no button `{title}`: {:?}", n.actions));
    ActionPress {
        id: n.id,
        tag: &n.tag,
        index: a.index,
        key: a.key,
        text,
    }
}

fn buttons(n: &Notification) -> Vec<(u8, &str, Option<&str>)> {
    n.actions
        .iter()
        .map(|a| (a.index, a.title.as_str(), a.reply.as_deref()))
        .collect()
}

#[test]
fn a_press_sends_the_actions_intent() {
    let Some(world) = World::new("notify-actions") else {
        return;
    };
    assert_eq!(
        world.install_notifying("notification-app/notify.apk"),
        PACKAGE
    );
    let supervisor = world.supervisor();
    let t = Test { world, supervisor };
    t.supervisor
        .start_activity(PACKAGE, "org.andruna.notify.ActionsActivity")
        .expect("start");
    let dana = t.posted("Dana");
    let once = t.posted("Once");
    let posted = Instant::now();
    // Android's three, without the one that has no title, then the
    // suggested one.
    assert_eq!(
        buttons(&dana),
        [
            (0, "Reply", Some("Message Dana")),
            (2, "Open", None),
            (3, "Save", None),
            (5, "Map", None),
        ]
    );
    t.press(&dana, "Save", "");
    t.report("service save");

    // An action that needs an unlocked device is not sent from a locked
    // session, whatever state this PC is in.
    let server = t.supervisor.system_server().expect("a system server");
    let map = press_of(&dana, "Map", "");
    server
        .notification_action(PACKAGE, &map, true)
        .expect("send");
    std::thread::sleep(Duration::from_secs(2));
    assert!(!t.reports().iter().any(|l| l.starts_with("action map")));
    server
        .notification_action(PACKAGE, &map, false)
        .expect("send");
    // Nothing is added to an immutable intent, not even the priority.
    t.report("action map");
    // A reply without its text is none.
    t.press(&dana, "Reply", "");

    // The app's process ended: the reply starts it.
    t.stop();
    let start = Instant::now();
    t.press(&dana, "Reply", "on my way; \u{5e9}\u{5dc}\u{5d5}\u{5dd}");
    // RemoteInput.SOURCE_FREE_FORM_INPUT is 0.
    t.report("action reply [on my way; \u{5e9}\u{5dc}\u{5d5}\u{5dd}] source 0 foreground");
    println!(
        "notification: a reply reached the ended app after {:.1} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(
        t.reports()
            .iter()
            .filter(|l| l.starts_with("action reply"))
            .count(),
        1
    );
    let sent = t.posted("Sent");
    assert_eq!(
        buttons(&sent),
        [(0, "Undo", None), (1, "Jump", None), (2, "Open", None)]
    );

    // The receiver may start no activity once the app was not seen for a
    // while (Android blocks a notification trampoline).
    std::thread::sleep(SEEN.saturating_sub(posted.elapsed()));
    t.press(&sent, "Jump", "");
    t.report("jumped");
    // The activity an action names starts.
    t.press(&sent, "Open", "");
    t.report("thread open");
    assert!(
        !t.reports().iter().any(|l| l == "thread jump"),
        "{:?}",
        t.reports()
    );

    // The button of the notification before the update: its place has
    // another action now, which is not sent. The app is opened.
    t.press(&dana, "Reply", "late");
    t.report("ready");
    assert!(!t.reports().iter().any(|l| l.starts_with("action undo")));

    // What the user typed is in no line of sysd's own.
    let log = std::fs::read_to_string(t.world.root.join("sysd.log")).unwrap();
    assert!(
        !log.lines()
            .any(|l| l.contains("on my way") && !l.contains("event=app_output")),
        "the reply is in the log"
    );

    // Andruna stopped with the notification in Windows: a reply, a button
    // and a click start it and send what the app gave them.
    let count = |t: &Test, l: &str| t.reports().iter().filter(|r| *r == l).count();
    let until = |t: &Test, l: &str, n: usize| {
        let end = Instant::now() + WAIT;
        while count(t, l) < n {
            assert!(Instant::now() < end, "no {n} x `{l}`: {:?}", t.reports());
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let again = |t: &mut Test| {
        let n = count(t, "posted");
        t.supervisor
            .start_activity(PACKAGE, "org.andruna.notify.ActionsActivity")
            .expect("start");
        until(t, "posted", n + 1);
        // The state is written soon after.
        std::thread::sleep(Duration::from_secs(3));
        t.supervisor.shutdown();
        t.supervisor = t.world.supervisor();
        assert!(t.supervisor.system_server().is_none());
    };
    let mut t = t;
    again(&mut t);
    t.press(&dana, "Reply", "after a restart");
    t.report("action reply [after a restart] source 0 foreground");
    let _ = t.posted("Sent");
    again(&mut t);
    t.press(&dana, "Save", "");
    until(&t, "service save", 2);
    let click = |t: &Test| {
        t.supervisor
            .click_notification(PACKAGE, dana.id, &dana.tag, None)
            .expect("click")
    };
    // A one-shot intent is sent once, also when Andruna ends right after:
    // the second press only opens the app.
    let ready = count(&t, "ready");
    t.press(&once, "Pay", "");
    t.report("action once");
    t.supervisor.shutdown();
    t.supervisor = t.world.supervisor();
    t.press(&once, "Pay", "");
    until(&t, "ready", ready + 1);
    assert_eq!(count(&t, "action once"), 1);

    let ready = count(&t, "ready");
    click(&t);
    t.report("thread content");
    // It went with the click; another one only opens the app.
    click(&t);
    until(&t, "ready", ready + 1);
    assert_eq!(count(&t, "thread content"), 1);

    t.supervisor.shutdown();
    let root = t.world.root.clone();
    drop(t);
    let _ = std::fs::remove_dir_all(&root);
}
