//! Wi-Fi for apps (ADR 0267), end to end: org.andruna.lamp
//! (tests/wifi-app) reads the PC's network, lists networks, joins a
//! device's own and leads its sockets there, and the PC goes back to its
//! own when the app lets go or dies. org.andruna.lamp.old is the same app
//! for API 28, which may still add networks of its own.
//!
//! The adapter, the air and the PC's networks are played here: the PC's own
//! Wi-Fi is neither read nor touched.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::{DialogBody, choice};
use andruna_sysd::Supervisor;
use andruna_sysd::network::{Adapter, Level, Link, Signal, Snapshot, Source, Transport};
use andruna_sysd::wifi::Link as WifiLink;
use andruna_sysd::wifi_join::{Parts, journal};
use andruna_wifi::ie::describe;
use andruna_wifi::profile::{Kind, is_ours};
use andruna_wifi::radio::{self, AccessPoint, Connection, Join, Listener, Notice, Radio};
use andruna_wifi::session::Timing;

mod common;
use common::app_world::World;

const APP: &str = "org.andruna.lamp";
const OLD: &str = "org.andruna.lamp.old";
const ADAPTER: &str = "{A}";
const LOCATION: &str = "android.permission-group.LOCATION";
const COARSE: &str = "android.permission.ACCESS_COARSE_LOCATION";
const HOME: &str = "ssid=\"HomeNet\" bssid=02:00:00:00:00:01 rssi=-50 mhz=2437";
const REDACTED: &str = "ssid=<unknown ssid> bssid=02:00:00:00:00:00 rssi=-127 mhz=-1 id=-1";

/// An RSN element for WPA2 with a password.
const WPA2: [u8; 22] = [
    48, 20, 1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 4, 1, 0, 0, 0x0f, 0xac, 2, 0, 0,
];

#[derive(Default)]
struct Air {
    radio_on: bool,
    on: Option<Connection>,
    /// Every network the adapter was put on, by profile.
    joined: Vec<String>,
    denied: bool,
    listeners: Vec<Listener>,
    changed: Option<Arc<Signal>>,
}

/// The PC: its Wi-Fi adapter, the air around it and its networks.
struct Pc(Mutex<Air>);

fn home() -> Connection {
    Connection {
        profile: "Home".into(),
        stored: true,
        ssid: b"HomeNet".to_vec(),
        bssid: [2, 0, 0, 0, 0, 1],
        rssi: -50,
        rx_kbps: 72_000,
        tx_kbps: 65_000,
        kind: Some(Kind::Wpa2),
    }
}

fn heard() -> Vec<AccessPoint> {
    let ap = |ssid: &str, n: u8, ies: &[u8], rssi| {
        let (security, capabilities) = describe(ies, !ies.is_empty());
        AccessPoint {
            ssid: ssid.into(),
            bssid: [2, 0, 0, 0, 0, n],
            rssi,
            frequency_mhz: 2437,
            age_ms: 0,
            security,
            capabilities,
            elements: ies.to_vec(),
        }
    };
    vec![
        ap("HomeNet", 1, &WPA2, -50),
        ap("Lamp-1", 2, &[], -60),
        ap("Lamp-2", 3, &[], -40),
        ap("Vacuum", 4, &WPA2, -70),
    ]
}

impl Pc {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(Air {
            radio_on: true,
            on: Some(home()),
            ..Default::default()
        })))
    }

    fn with<R>(&self, f: impl FnOnce(&mut Air) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn tell(&self, n: Notice) {
        let (l, s) = self.with(|a| (a.listeners.clone(), a.changed.clone()));
        for l in l {
            l(n);
        }
        if let Some(s) = s {
            s.raise();
        }
    }

    fn put_on(&self, c: Option<Connection>) {
        self.with(|a| a.on = c);
        self.tell(Notice::Changed);
    }

    fn on(&self) -> Option<String> {
        self.with(|a| {
            a.on.as_ref()
                .map(|c| String::from_utf8_lossy(&c.ssid).into())
        })
    }

    fn joins(&self) -> usize {
        self.with(|a| a.joined.iter().filter(|p| is_ours(p)).count())
    }
}

/// A test's view of the PC.
struct Played(Arc<Pc>);

impl Played {
    fn allowed(&self) -> radio::Result<()> {
        if self.0.with(|a| a.denied) {
            return Err(radio::Error::Denied);
        }
        Ok(())
    }
}

fn between<'a>(x: &'a str, from: &str, to: &str) -> &'a str {
    x.split_once(from)
        .and_then(|(_, r)| r.split_once(to))
        .map_or("", |(v, _)| v)
}

impl Radio for Played {
    fn adapters(&self) -> radio::Result<Vec<radio::Adapter>> {
        Ok(self.0.with(|a| {
            vec![radio::Adapter {
                id: ADAPTER.into(),
                radio_on: a.radio_on,
                connected: a.on.is_some(),
            }]
        }))
    }
    fn consent(&self) -> bool {
        !self.0.with(|a| a.denied)
    }
    fn current(&self, _: &String) -> radio::Result<Option<Connection>> {
        self.allowed()?;
        Ok(self.0.with(|a| a.on.clone()))
    }
    fn scan(&self, _: &String) -> radio::Result<()> {
        self.allowed()?;
        let pc = self.0.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            pc.tell(Notice::ScanDone { ok: true });
        });
        Ok(())
    }
    fn access_points(&self, _: &String) -> radio::Result<Vec<AccessPoint>> {
        self.allowed()?;
        Ok(heard())
    }
    fn has_profile(&self, _: &String, name: &str) -> radio::Result<bool> {
        Ok(name == "Home")
    }
    fn own_profiles(&self, _: &String) -> radio::Result<Vec<String>> {
        Ok(vec![])
    }
    fn watch(&self, l: Listener) -> radio::Result<Box<dyn Send>> {
        self.0.with(|a| a.listeners.push(l));
        Ok(Box::new(()))
    }
    fn join(&self, _: &String, j: &Join) -> radio::Result<()> {
        let name = between(j.profile_xml, "<name>", "</name>").to_string();
        let key = between(j.profile_xml, "<keyMaterial>", "</keyMaterial>");
        let ap = heard().into_iter().find(|p| {
            p.ssid == j.ssid
                && (j.bssids.is_empty() || j.bssids.contains(&p.bssid))
                && (p.security.is_open() || key == "12345678")
        });
        self.0.with(|a| a.joined.push(name.clone()));
        self.0.put_on(ap.map(|p| Connection {
            profile: name,
            stored: false,
            ssid: p.ssid,
            bssid: p.bssid,
            rssi: p.rssi,
            kind: None,
            ..home()
        }));
        Ok(())
    }
    fn rejoin(&self, _: &String, profile: &str) -> radio::Result<()> {
        assert_eq!(profile, "Home");
        self.0.with(|a| a.joined.push(profile.into()));
        self.0.put_on(Some(home()));
        Ok(())
    }
    fn leave(&self, _: &String) -> radio::Result<()> {
        if self.0.with(|a| a.on.as_ref().is_some_and(|c| !c.stored)) {
            self.0.put_on(None);
        }
        Ok(())
    }
    fn delete_own_profile(&self, _: &String, name: &str) -> radio::Result<()> {
        assert!(is_ours(name));
        Ok(())
    }
}

/// A network at an adapter the PC has, the loopback.
fn link(n: u64, transport: Transport, interface: &str, id: &str, address: &str) -> Link {
    Link {
        adapter: n,
        level: Level::Internet,
        metered: false,
        roaming: false,
        transport,
        interface: interface.into(),
        mtu: 1500,
        addresses: vec![(address.parse().unwrap(), 8)],
        gateways: vec![address.parse().unwrap()],
        dns: vec![],
        domain: String::new(),
        id: Adapter {
            id: id.into(),
            name: format!("Adapter {n}"),
            index: 1,
        },
    }
}

impl Source for Played {
    /// A cable, and what the Wi-Fi adapter is on.
    fn read(&self) -> Snapshot {
        let on = self.0.with(|a| a.on.clone());
        let mut s = Snapshot {
            links: vec![link(2, Transport::Ethernet, "eth0", "{E}", "127.0.0.1")],
            ..Default::default()
        };
        s.wifi.link = match on {
            Some(_) => WifiLink::Connected,
            None => WifiLink::Disconnected,
        };
        let mut wifi = link(1, Transport::Wifi, "wlan0", ADAPTER, "127.0.0.1");
        match on {
            Some(c) if c.stored => s.others.push(wifi),
            Some(_) => {
                wifi.gateways.clear();
                wifi.level = Level::Local;
                wifi.id.index = 0x7fff_0000;
                s.dead_ends.push(wifi);
            }
            None => {}
        }
        s
    }

    fn watch(&self, changed: Arc<Signal>) -> std::io::Result<Box<dyn Send>> {
        self.0.with(|a| a.changed = Some(changed));
        Ok(Box::new(()))
    }
}

struct App<'a> {
    world: &'a World,
    sup: &'a Arc<Supervisor>,
    package: &'static str,
    n: Cell<u32>,
    /// The reports of earlier steps.
    seen: Cell<usize>,
}

impl<'a> App<'a> {
    fn start(world: &'a World, sup: &'a Arc<Supervisor>, package: &'static str) -> Self {
        let a = App {
            world,
            sup,
            package,
            n: Cell::new(0),
            seen: Cell::new(world.reports(package, "lamp").len()),
        };
        let dir = world
            .store
            .data_dir(package)
            .join(r"data\user\0")
            .join(package)
            .join("files");
        let _ = std::fs::remove_file(dir.join("command"));
        sup.start(package).expect("start");
        a.says("ready");
        a
    }

    /// Waits for a report that starts with `what`, after the last one that
    /// was waited for.
    fn says(&self, what: &str) -> String {
        let end = Instant::now() + Duration::from_secs(40);
        loop {
            let all: Vec<String> = self
                .world
                .reports(self.package, "lamp")
                .iter()
                .map(|l| l.replace("\\\"", "\""))
                .collect();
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
        let dir = self
            .world
            .store
            .data_dir(self.package)
            .join(r"data\user\0")
            .join(self.package)
            .join("files");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("command"), format!("{n} {command}.")).unwrap();
        n
    }

    /// The answer to `command`.
    fn ask(&self, command: &str) -> String {
        let n = self.send(command);
        let l = self.says(&format!("{n} "));
        l.split_once(' ').unwrap().1.to_string()
    }

    /// Answers the question about joining: its networks' names.
    fn answer(&self, choice: u16) -> Vec<String> {
        let me = std::process::id();
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if let (_, Some(c)) = self.sup.dialogs().wait(me, Duration::from_millis(200)) {
                assert_eq!(c.package, self.package);
                let DialogBody::WifiJoin(d) = &c.body else {
                    panic!("not the Wi-Fi question: {:?}", c.body);
                };
                self.sup.dialogs().shown(me, c.id).unwrap();
                self.sup.dialogs().finish(me, c.id, choice).unwrap();
                return d.networks.iter().map(|n| n.name.clone()).collect();
            }
        }
        panic!("{}: no question", self.package);
    }

    fn no_question(&self) {
        let (_, c) = self
            .sup
            .dialogs()
            .wait(std::process::id(), Duration::from_secs(2));
        assert!(c.is_none(), "{:?}", c.map(|c| c.body));
    }
}

fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn apps_read_and_join_wifi_networks() {
    let Some(world) = World::new("wifi-app") else {
        return;
    };
    assert_eq!(world.install("wifi-app/lamp.apk"), APP);
    assert_eq!(world.install("wifi-app/old.apk"), OLD);
    let sup = world.supervisor();
    let pc = Pc::new();
    sup.set_wifi(Parts {
        radio: Arc::new(Played(pc.clone())),
        watcher: Arc::new(|| Ok(Box::new(()))),
        timing: Timing {
            join: Duration::from_secs(3),
            back: Duration::from_secs(3),
            pause: Duration::from_millis(50),
            tries: 3,
            poll: Duration::from_millis(20),
            lost: Duration::from_millis(200),
            lock: Duration::from_secs(10),
            settle: Duration::from_millis(50),
            again: Duration::from_millis(200),
        },
    });
    sup.set_network_source(Arc::new(Played(pc.clone())));
    let first = choice::wifi_network(0);
    let back = || {
        until("the PC is back on its network", || {
            pc.on().as_deref() == Some("HomeNet") && !journal(&world.root).exists()
        });
    };

    // Coarse location is not enough from API 29 on: redacted.
    world
        .store
        .update_runtime(APP, |s| {
            s.grant(COARSE, false);
            true
        })
        .unwrap();
    let app = App::start(&world, &sup, APP);
    let l = app.ask("state");
    assert!(
        l.starts_with(&format!("enabled=true {REDACTED} ip=100007f")),
        "{l}"
    );
    assert_eq!(app.ask("scan"), "started=false");
    assert_eq!(app.ask("results"), "results=[]");

    // A device's network needs no location permission; the user says no.
    app.ask("request Lamp-1");
    assert_eq!(app.answer(choice::DISMISSED), ["Lamp-1"]);
    app.says("callback unavailable");
    assert_eq!(pc.joins(), 0);

    // With it, everything.
    sup.set_permission(APP, LOCATION, true).unwrap();
    let l = app.ask("state");
    assert!(l.contains(&format!("{HOME} id=-1")), "{l}");
    assert_eq!(app.ask("scan"), "started=true");
    app.says("broadcast scanned=true");
    assert_eq!(
        app.ask("results"),
        "results=[HomeNet/02:00:00:00:00:01/-50/[WPA2-PSK-CCMP][RSN-PSK-CCMP][ESS]/1, \
         Lamp-1/02:00:00:00:00:02/-60/[ESS]/0, Lamp-2/02:00:00:00:00:03/-40/[ESS]/0, \
         Vacuum/02:00:00:00:00:04/-70/[WPA2-PSK-CCMP][RSN-PSK-CCMP][ESS]/1]"
    );

    // A pattern: the strongest first, the user takes the second. The app's
    // sockets go there by both of Android's ways; to others the network does
    // not exist.
    app.ask("request Lamp*");
    assert_eq!(app.answer(choice::wifi_network(1)), ["Lamp-2", "Lamp-1"]);
    let l = app.says("callback available");
    assert!(
        l.contains("internet=false ssid=\"Lamp-1\" bssid=02:00:00:00:00:02 rssi=-60"),
        "{l}"
    );
    assert!(journal(&world.root).exists());
    // The adapter of the played network is nobody's: only sockets that are
    // led there find it unreachable.
    assert_eq!(
        app.ask("sockets"),
        "sockets=ENETUNREACH,true,true,ENETUNREACH,elsewhere"
    );
    let l = app.ask("all");
    assert!(l.starts_with("all=2 active=1"), "{l}");
    let old = App::start(&world, &sup, OLD);
    sup.set_permission(OLD, LOCATION, true).unwrap();
    let l = old.ask("all");
    assert!(l.starts_with("all=1 "), "{l}");
    let l = old.ask("state");
    assert!(!l.contains("Lamp"), "{l}");
    app.ask("release");
    back();

    // A protected one with a wrong password, then the right one; the
    // device goes away.
    app.ask("request Vacuum 87654321");
    app.answer(first);
    app.says("callback unavailable");
    back();
    app.ask("request Vacuum 12345678");
    app.answer(first);
    app.says("callback available");
    pc.put_on(None);
    app.says("callback lost");
    back();

    // The app dies while it has the network.
    app.ask("request Lamp-2");
    app.answer(first);
    app.says("callback available");
    app.send("die");
    back();
    until("the app is gone", || !sup.is_running(APP));

    // API 28: networks of its own; the user's is only named.
    assert_eq!(old.ask("configured"), "configured=[0/\"HomeNet\"/null/0]");
    // A password no message can carry is refused, and ends nothing else.
    let long = "x".repeat(70_000);
    assert_eq!(old.ask(&format!("add Vacuum {long}")), "added=-1");
    assert_eq!(old.ask("add Vacuum 12345678"), "added=1");
    assert_eq!(old.ask("disconnect"), "disconnected=false");
    assert_eq!(old.ask("enable 1"), "enabled=true");
    assert_eq!(old.answer(first), ["Vacuum"]);
    until("on the old app's network", || {
        pc.on().as_deref() == Some("Vacuum")
    });
    until("named", || old.ask("state").contains("ssid=\"Vacuum\""));
    let l = old.ask("configured");
    assert_eq!(l, "configured=[1/\"Vacuum\"/*/0]");
    assert_eq!(old.ask("disconnect"), "disconnected=true");
    back();
    // Its process ends on the network: the app can join it again later.
    let on = || {
        until("on the old app's network", || {
            pc.on().as_deref() == Some("Vacuum")
        });
    };
    assert_eq!(old.ask("enable 1"), "enabled=true");
    old.answer(first);
    on();
    old.send("die");
    back();
    until("the app is gone", || !sup.is_running(OLD));
    let old = App::start(&world, &sup, OLD);
    assert_eq!(old.ask("enable 1"), "enabled=true");
    old.answer(first);
    on();
    assert_eq!(old.ask("disconnect"), "disconnected=true");
    back();

    // From API 29 on there are suggestions: only while the PC is on no
    // network, and a no is a no.
    let app = App::start(&world, &sup, APP);
    let l = app.ask("add Lamp-1");
    assert_eq!(l, "added=-1");
    assert_eq!(app.ask("suggest Lamp-1"), "suggested=0");
    app.no_question();
    pc.put_on(None);
    assert_eq!(app.answer(choice::DISMISSED), ["Lamp-1"]);
    pc.put_on(None);
    app.no_question();
    assert_eq!(app.ask("suggest Lamp-1"), "suggested=0");
    app.answer(first);
    until("on the suggested network", || {
        pc.on().as_deref() == Some("Lamp-1")
    });
    assert_eq!(app.ask("unsuggest"), "removed=0");
    until("off it again", || {
        pc.on().is_none() && !journal(&world.root).exists()
    });

    // The radio goes off.
    pc.with(|a| a.radio_on = false);
    pc.put_on(None);
    app.says("broadcast state=1");
    let l = app.ask("state");
    assert!(l.starts_with("enabled=false"), "{l}");
    app.ask("request Lamp-1");
    app.says("callback unavailable");

    // Nothing of a network or a password is in the log.
    let log = std::fs::read_to_string(world.root.join("sysd.log")).unwrap();
    for l in log.lines().filter(|l| !l.contains("event=app_output")) {
        for secret in ["Lamp-1", "Lamp-2", "Vacuum", "HomeNet", "12345678"] {
            assert!(!l.contains(secret), "{l}");
        }
    }
    sup.shutdown();
}
