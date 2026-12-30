//! Classic Bluetooth for apps (ADR 0268), end to end: org.andruna.chat
//! (tests/bluetooth-classic-app) finds and pairs devices, reads what they
//! offer, and talks with them over RFCOMM as client and as server.
//! org.andruna.chat.old is the same app for API 30, before the Bluetooth
//! runtime permissions, and org.andruna.chat.none has none of these either.
//!
//! The radio and the devices are made up (andruna-bluetooth's
//! tests/fake): the PC's own radio is neither read nor touched.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use andruna_bluetooth::audio::{A2DP, A2DP_CONNECTED, HEADSET};
use andruna_bluetooth::classic::Link;
use andruna_bluetooth::sdp::{Uuid, uuid32};
use andruna_sysd::Supervisor;

#[path = "../../andruna-bluetooth/tests/fake/mod.rs"]
#[allow(dead_code)]
mod fake;
use fake::{Radio, Wire, echo};

mod common;
use common::app_world::World;

const APP: &str = "org.andruna.chat";
const OLD: &str = "org.andruna.chat.old";
const NONE: &str = "org.andruna.chat.none";
const NEARBY: &str = "android.permission-group.NEARBY_DEVICES";
const LOCATION: &str = "android.permission-group.LOCATION";

const SCALE: u64 = 0x0011_22aa_bb01;
const SPEAKER: u64 = 0x0011_22aa_bb02;
const PHONE: u64 = 0x0011_22aa_bb03;
const SCALE_A: &str = "00:11:22:AA:BB:01";
const PHONE_A: &str = "00:11:22:AA:BB:03";
/// Out of range: it never answers.
const AWAY_A: &str = "00:11:22:AA:BB:99";
const SPP: &str = "00001101-0000-1000-8000-00805f9b34fb";
const BYE: &str = "00004444-0000-1000-8000-00805f9b34fb";
const CHAT: &str = "fa87c0d0-afac-11de-8a39-0800200c9a66";
const CHAT_ID: Uuid = 0xfa87c0d0_afac_11de_8a39_0800200c9a66;

struct App<'a> {
    world: &'a World,
    package: &'static str,
    n: Cell<u32>,
    /// The reports of earlier steps.
    seen: Cell<usize>,
}

impl<'a> App<'a> {
    fn start(world: &'a World, sup: &Arc<Supervisor>, package: &'static str) -> Self {
        let a = App {
            world,
            package,
            n: Cell::new(0),
            seen: Cell::new(world.reports(package, "chat").len()),
        };
        let _ = std::fs::remove_file(a.files().join("command"));
        sup.start(package).expect("start");
        a.says("ready");
        a
    }

    fn files(&self) -> std::path::PathBuf {
        let data = self.world.store.data_dir(self.package);
        data.join(r"data\user\0").join(self.package).join("files")
    }

    /// Waits for a report that starts with `what`, after the last one that
    /// was waited for.
    fn says(&self, what: &str) -> String {
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let all = self.world.reports(self.package, "chat");
            let new = all.iter().enumerate().skip(self.seen.get());
            if let Some((i, l)) = new.into_iter().find(|(_, l)| l.starts_with(what)) {
                self.seen.set(i + 1);
                return l.clone();
            }
            assert!(
                Instant::now() < end,
                "{}: want {what:?}, got {:#?}",
                self.package,
                &all[self.seen.get().min(all.len())..]
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn send(&self, command: &str) -> u32 {
        let n = self.n.get() + 1;
        self.n.set(n);
        std::fs::create_dir_all(self.files()).unwrap();
        std::fs::write(self.files().join("command"), format!("{n} {command}.")).unwrap();
        n
    }

    fn answers(&self, n: u32) -> String {
        let l = self.says(&format!("{n} "));
        l.split_once(' ').unwrap().1.to_string()
    }

    fn ask(&self, command: &str) -> String {
        self.answers(self.send(command))
    }

    /// How often anything that starts with `what` was said so far.
    fn said(&self, what: &str) -> usize {
        let all = self.world.reports(self.package, "chat");
        all.iter().filter(|l| l.starts_with(what)).count()
    }

    /// Waits until the broadcast was heard `n` times in all: it comes
    /// before or after the answer to what caused it.
    fn hears(&self, broadcast: &str, n: usize) {
        let what = format!("broadcast {broadcast}");
        until(&format!("{}: {what}", self.package), || {
            self.said(&what) >= n
        });
        assert_eq!(self.said(&what), n, "{what}");
    }
}

fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn hear(w: &Wire) -> String {
    let mut b = [0; 64];
    let n = w.recv(&mut b).unwrap();
    String::from_utf8_lossy(&b[..n]).into()
}

#[test]
fn apps_find_pair_and_talk_with_devices() {
    let Some(world) = World::new("bluetooth-classic") else {
        return;
    };
    assert_eq!(world.install("bluetooth-classic-app/chat.apk"), APP);
    assert_eq!(world.install("bluetooth-classic-app/old.apk"), OLD);
    assert_eq!(world.install("bluetooth-classic-app/none.apk"), NONE);
    let radio = Radio::on();
    radio.device(
        SPEAKER,
        "Speaker",
        0x24_0414,
        true,
        A2DP | A2DP_CONNECTED | HEADSET,
    );
    radio.device(SCALE, "Scale", 0x1f00, false, 0);
    radio.device(PHONE, "Phone", 0x5a_020c, false, 0);
    radio.service(SPEAKER, uuid32(0x110b), 3, |_| {});
    radio.service(SCALE, uuid32(0x1101), 5, echo);
    radio.service(SCALE, uuid32(0x4444), 6, |w| {
        let _ = w.say(b"bye");
    });
    let sup = world.supervisor();
    sup.set_bluetooth(Arc::new(radio.clone()));

    // Without the permission: nothing.
    let app = App::start(&world, &sup, APP);
    for command in [
        "bonded",
        "discover",
        &format!("bond {SCALE_A}"),
        &format!("connect {SCALE_A} {SPP} secure"),
        &format!("listen {CHAT} secure"),
    ] {
        assert_eq!(app.ask(command), "threw SecurityException", "{command}");
    }
    assert!(radio.asked().is_empty() && radio.offers().is_empty());
    sup.set_permission(APP, NEARBY, true).unwrap();

    // What is paired, and which profiles are connected: the headset's is not.
    assert_eq!(
        app.ask("bonded"),
        "bonded=[Speaker/00:11:22:AA:BB:02/1/414/12/[110b]]"
    );
    assert_eq!(
        app.ask("profiles"),
        "a2dp=2[Speaker][Speaker:2] headset=0[][Speaker:0]"
    );

    // Discovery. The old app may scan but hears of devices only with
    // location.
    let old = App::start(&world, &sup, OLD);
    sup.set_permission(NONE, LOCATION, true).unwrap();
    let none = App::start(&world, &sup, NONE);
    // An app that starts anew gets a new one.
    assert_eq!(app.ask("discover-again"), "started=true true true");
    app.hears("DISCOVERY_STARTED", 2);
    until("found by the second", || {
        app.said(&format!("broadcast found {PHONE_A} Phone 20c -55")) >= 1
            && app.said(&format!("broadcast found {SCALE_A} Scale 1f00 -55")) >= 1
    });
    assert_eq!(app.ask("cancel"), "cancelled=true");
    app.hears("DISCOVERY_FINISHED", 2);
    old.hears("DISCOVERY_FINISHED", 2);
    assert_eq!(old.said("broadcast found"), 0);
    sup.set_permission(OLD, LOCATION, true).unwrap();
    assert_eq!(old.ask("discover"), "started=true true");
    old.hears("found", 2);
    old.hears("DISCOVERY_FINISHED", 3);
    app.hears("DISCOVERY_FINISHED", 3);
    assert_eq!(none.ask("discover"), "threw SecurityException");
    assert_eq!(none.said("broadcast"), 0);
    let known = format!("Scale/{SCALE_A}/1/1f00/10/[]");
    assert_eq!(app.ask(&format!("device {SCALE_A}")), known);

    // Not paired: a secure socket is refused. The user says no, then yes.
    let spp = |how: &str| format!("connect {SCALE_A} {SPP} {how}");
    let l = app.ask(&spp("secure"));
    assert!(l.starts_with("refused "), "{l}");
    for (yes, state) in [(false, 10), (true, 12)] {
        radio.accept_pairing(yes);
        let l = app.ask(&format!("bond {SCALE_A}"));
        assert_eq!(l, "bonding=true");
        app.hears(&format!("bond {SCALE_A} 10->11"), 1 + usize::from(yes));
        app.hears(&format!("bond {SCALE_A} 11->{state}"), 1);
    }
    assert_eq!(radio.asked(), [SCALE, SCALE]);
    assert_eq!(app.ask(&format!("bond {SCALE_A}")), "bonding=false");
    let l = app.ask(&format!("device {SCALE_A}"));
    assert_eq!(l, format!("Scale/{SCALE_A}/1/1f00/12/[1101, 4444]"));
    app.ask(&format!("fetch {SCALE_A}"));
    app.hears(&format!("uuids {SCALE_A} 2"), 1);

    // A client: much data both ways, the end from there, from here, and
    // from another thread.
    let up = format!("peer={SCALE_A} connected=true type=1 max=990");
    assert_eq!(app.ask(&spp("secure")), up);
    assert_eq!(app.ask("echo 300000"), "echoed");
    app.ask("close");
    let l = app.ask(&format!("connect-channel {SCALE_A} 5"));
    assert_eq!(l, up);
    assert_eq!(app.ask("echo 5000"), "echoed");
    assert_eq!(app.ask("read-close"), "ended connected=false");
    assert_eq!(app.ask(&format!("connect {SCALE_A} {BYE} insecure")), up);
    assert_eq!(app.ask("read"), "read=bye");
    let l = app.ask("read");
    assert!(l == "read=end" || l == "read=ended", "{l}");
    app.ask("close");
    let l = app.ask(&format!("connect {SCALE_A} {CHAT} secure"));
    assert!(l.starts_with("refused "), "no such service: {l}");
    assert_eq!(app.ask(&format!("connect-close {AWAY_A} {SPP}")), "ended");

    // A server: nobody comes, then two do, one after the other.
    assert!(radio.arrive(PHONE, CHAT_ID).is_none());
    assert_eq!(app.ask(&format!("listen {CHAT} secure")), "listening");
    let offers = radio.offers();
    assert_eq!(offers.len(), 1);
    assert!(offers[0].secure && offers[0].name == "Chat");
    assert_eq!(app.ask("accept 300"), "nobody");
    for from in [PHONE, SCALE] {
        let n = app.send("accept 20000");
        let far = radio.arrive(from, CHAT_ID).unwrap();
        let l = app.answers(n);
        let who = if from == PHONE { PHONE_A } else { SCALE_A };
        assert!(l.starts_with(&format!("peer={who} connected=true")), "{l}");
        far.say(b"hello").unwrap();
        assert_eq!(app.ask("read"), "read=hello");
        assert_eq!(app.ask("write back"), "written");
        assert_eq!(hear(&far), "back");
        app.ask("close");
        assert_eq!(hear(&far), "", "the device hears of the end");
    }
    assert_eq!(app.ask("accept-close"), "ended");
    until("the service is gone", || radio.offers().is_empty());

    // The old app needs no runtime permission. Its process ends with a
    // service and a connection open: both go.
    assert_eq!(old.ask(&spp("secure")), up);
    assert_eq!(old.ask("echo 5000"), "echoed");
    assert_eq!(old.ask(&format!("listen {CHAT} insecure")), "listening");
    let n = old.send("accept 20000");
    let far = radio.arrive(PHONE, CHAT_ID).unwrap();
    old.answers(n);
    old.send("die");
    assert_eq!(hear(&far), "", "the device hears of the end");
    until("the service is gone", || radio.offers().is_empty());
    assert_eq!(app.said("failed"), 0);
    sup.shutdown();
}
