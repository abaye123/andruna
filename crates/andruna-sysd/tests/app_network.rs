//! An app's own proxy and adapter (ADR 0250), end to end: the user's choice
//! goes to the running app and nobody else. org.andruna.way
//! (tests/app-network-app) says which proxy and network it has and what its
//! connections do; org.andruna.way.other is the same app without a choice.
//!
//! The proxy is this test's, on the loopback, and the PC's networks are
//! played: the PC's own settings are neither read for the result nor
//! touched, and no address outside the PC is reached.
//!
//! Needs what crates/andruna-sysd/tests/headless.rs needs; skipped without
//! it unless `ANDRUNA_REQUIRE_GUEST=1` / `ANDRUNA_REQUIRE_FRAMEWORK=1`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::{ProxyKind, ProxyMode};
use andruna_sysd::app_network::{Chosen, Password};
use andruna_sysd::network::{Adapter, Level, Link, Signal, Snapshot, Source, Transport};

mod common;
use common::app_world::World;

const APP: &str = "org.andruna.way";
const OTHER: &str = "org.andruna.way.other";
const OWN: &str = "127.83.0.1:3128";

/// The PC's network as the test says it is.
#[derive(Default)]
struct Script {
    state: Mutex<Snapshot>,
    changed: Mutex<Option<Arc<Signal>>>,
}

impl Source for Script {
    fn read(&self) -> Snapshot {
        self.state.lock().unwrap().clone()
    }

    fn watch(&self, changed: Arc<Signal>) -> std::io::Result<Box<dyn Send>> {
        *self.changed.lock().unwrap() = Some(changed);
        Ok(Box::new(()))
    }
}

impl Script {
    fn set(&self, default: &Link, others: &[&Link]) {
        *self.state.lock().unwrap() = Snapshot {
            links: vec![default.clone()],
            others: others.iter().map(|l| (*l).clone()).collect(),
            ..Default::default()
        };
        if let Some(s) = self.changed.lock().unwrap().as_ref() {
            s.raise();
        }
    }
}

/// A network at an adapter the PC has, the loopback: Windows leads nothing
/// out of it.
fn link(n: u64, transport: Transport, interface: &str) -> Link {
    Link {
        adapter: n,
        level: Level::Internet,
        metered: false,
        roaming: false,
        transport,
        interface: interface.into(),
        mtu: 1500,
        addresses: vec![("127.0.0.1".parse().unwrap(), 8)],
        gateways: vec!["127.0.0.1".parse().unwrap()],
        dns: vec![],
        domain: String::new(),
        id: Adapter {
            id: format!("{{{n}}}"),
            name: format!("Adapter {n}"),
            // The cable's is the loopback's; the Wi-Fi's is nobody's.
            index: if n == 2 { 1 } else { 0x7fff_0000 },
        },
    }
}

/// A proxy that wants a login: answers "proxied" to a request with it, and
/// keeps the heads.
fn proxy(heads: Arc<Mutex<Vec<String>>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let heads = heads.clone();
            std::thread::spawn(move || {
                let (mut got, mut b) = (Vec::new(), [0u8; 4096]);
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut b) {
                        Ok(n) if n > 0 => got.extend_from_slice(&b[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&got).into_owned();
                // "me:s3cret"
                let known = head.contains("Proxy-Authorization: Basic bWU6czNjcmV0\r\n");
                heads.lock().unwrap().push(head);
                let _ = s.write_all(if known {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nproxied"
                } else {
                    b"HTTP/1.1 407 Who\r\nContent-Length: 0\r\n\r\n"
                });
            });
        }
    });
    port
}

struct App<'a> {
    world: &'a World,
    package: &'static str,
}

impl App<'_> {
    fn said(&self) -> Vec<String> {
        self.world.reports(self.package, "way")
    }

    /// Waits until the last thing the app said has every one of `want`.
    fn comes_to(&self, want: &[&str]) -> String {
        let end = Instant::now() + Duration::from_secs(120);
        loop {
            let said = self.said();
            if let Some(l) = said.last()
                && want
                    .iter()
                    .all(|w| format!("{l} ").contains(&format!(" {w} ")))
            {
                return l.clone();
            }
            assert!(
                Instant::now() < end,
                "{}: want {want:?}, got {:#?}",
                self.package,
                said.iter().rev().take(8).collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn an_app_has_the_proxy_and_the_adapter_the_user_chose() {
    let Some(world) = World::new("app-network") else {
        return;
    };
    assert_eq!(world.install("app-network-app/way.apk"), APP);
    assert_eq!(world.install("app-network-app/other.apk"), OTHER);
    let sup = world.supervisor();
    let (wifi, cable) = (
        link(1, Transport::Wifi, "wlan0"),
        link(2, Transport::Ethernet, "eth0"),
    );
    let pc = Arc::new(Script::default());
    pc.set(&wifi, &[]);
    sup.set_network_source(pc.clone());
    let heads = Arc::new(Mutex::new(Vec::new()));
    let port = proxy(heads.clone());

    // No choice: the PC's network, and no proxy of the app's own.
    let (app, other) = (
        App {
            world: &world,
            package: APP,
        },
        App {
            world: &world,
            package: OTHER,
        },
    );
    sup.start(APP).expect("start");
    sup.start(OTHER).expect("start the other");
    let pid = sup.host_pid(APP).unwrap();
    let l = app.comes_to(&["net=100", "requested=none", "all=1", "bind=ok"]);
    assert!(!l.contains(OWN), "{l}");
    other.comes_to(&["net=100"]);

    // A proxy with a login, in the running app.
    let n = sup.app_networks();
    let own = |package: &str, port| {
        n.set_proxy(
            package,
            &Chosen {
                mode: ProxyMode::Own,
                kind: Some((ProxyKind::Http, false)),
                host: "127.0.0.1",
                port,
                user: "me",
                password: Password::Set("s3cret".into()),
            },
        )
        .unwrap();
        sup.app_network_changed(package);
    };
    own(APP, port);
    let (p, l, t) = (
        format!("proxy={OWN}"),
        format!("link={OWN}"),
        format!("told={OWN}"),
    );
    let shown = [
        p.as_str(),
        l.as_str(),
        t.as_str(),
        "property=127.83.0.1",
        "http=proxied",
    ];
    app.comes_to(&shown);
    assert_eq!(sup.host_pid(APP), Some(pid));
    let head = heads.lock().unwrap()[0].clone();
    assert!(
        head.starts_with("GET http://site.invalid/x HTTP/1.1\r\n"),
        "{head}"
    );
    // The other app has no part in it.
    assert!(!other.said().iter().any(|l| l.contains(OWN)));

    // Gone: a connection fails and nothing goes past the proxy.
    let dead = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    own(APP, dead);
    app.comes_to(&[&p, "http=failed"]);
    // None.
    n.set_proxy(APP, &Chosen::plain(ProxyMode::None)).unwrap();
    sup.app_network_changed(APP);
    app.comes_to(&["proxy=none", "link=none", "property=null", "told=none"]);

    // A cable beside Wi-Fi: only a request for one finds it.
    pc.set(&wifi, &[&cable]);
    app.comes_to(&["net=100", "requested=101", "all=2", "bind=ok,ok"]);
    other.comes_to(&["net=100", "requested=101"]);
    // The user ties the app to it.
    n.set_adapter(APP, Some(("{2}", "Adapter 2")), false)
        .unwrap();
    sup.app_network_changed(APP);
    app.comes_to(&["net=101", "requested=101", "all=1", "bind=ok"]);
    other.comes_to(&["net=100", "requested=101"]);
    // Unplugged: no network, though the PC has one, and no connection.
    pc.set(&wifi, &[]);
    app.comes_to(&[
        "net=null",
        "requested=lost",
        "all=0",
        "tcp=ENETUNREACH",
        "udp=ENETUNREACH",
    ]);
    other.comes_to(&["net=100", "requested=lost"]);
    let l = other.said().pop().unwrap();
    assert!(!l.contains("tcp=ENETUNREACH"), "{l}");
    // The user allows another one meanwhile.
    n.set_adapter(APP, Some(("{2}", "Adapter 2")), true)
        .unwrap();
    sup.app_network_changed(APP);
    app.comes_to(&["net=100", "all=1"]);
    // Plugged in again: a new network, the app's only one.
    pc.set(&wifi, &[&cable]);
    app.comes_to(&["net=102", "all=1"]);

    // The choices hold for the next process and after an update, and end
    // with the app.
    own(APP, port);
    app.comes_to(&shown);
    sup.stop(APP).unwrap();
    sup.wait_exit(APP, pid, Duration::from_secs(15));
    world.install("app-network-app/way.apk");
    let before = app.said().len();
    sup.start(APP).expect("start again");
    while app.said().len() == before {
        assert!(sup.host_pid(APP).is_some(), "it ended");
        std::thread::sleep(Duration::from_millis(50));
    }
    let first = app.said()[before].clone();
    assert!(
        first.contains(&p) && first.contains("net=102"),
        "from the first moment: {first}"
    );
    app.comes_to(&["http=proxied"]);

    // A change while the process starts is not lost: the last one holds.
    let pid = sup.host_pid(APP).unwrap();
    sup.stop(APP).unwrap();
    sup.wait_exit(APP, pid, Duration::from_secs(15));
    let started = std::thread::spawn({
        let sup = sup.clone();
        move || sup.start(APP).expect("start while it is changed")
    });
    let mut gone = false;
    while !started.is_finished() || !gone {
        gone = !gone;
        let id = if gone { "{9}" } else { "{2}" };
        n.set_adapter(APP, Some((id, "Adapter")), false).unwrap();
        sup.app_network_changed(APP);
        std::thread::sleep(Duration::from_millis(20));
    }
    started.join().unwrap();
    app.comes_to(&["net=null", "all=0", "tcp=ENETUNREACH", "udp=ENETUNREACH"]);

    // All connections through the proxy (ADR 0289): the running app ends, and
    // from its next start its own sockets go there too, or nowhere.
    n.set_adapter(APP, None, false).unwrap();
    let mut c = Chosen {
        mode: ProxyMode::Own,
        kind: Some((ProxyKind::Http, true)),
        host: "127.0.0.1",
        port,
        user: "me",
        password: Password::Set("s3cret".into()),
    };
    for all in [true, false] {
        let pid = sup.host_pid(APP).unwrap();
        c.kind = Some((ProxyKind::Http, all));
        sup.set_app_proxy(APP, &c).unwrap();
        sup.wait_exit(APP, pid, Duration::from_secs(15));
        heads.lock().unwrap().clear();
        sup.start(APP).expect("start after the switch");
        let l = app.comes_to(&if all {
            ["http=proxied", "tcp=connected", "udp=ENETUNREACH"]
        } else {
            ["http=proxied", "udp=sent", "net=100"]
        });
        let connects = heads
            .lock()
            .unwrap()
            .iter()
            .filter(|h| h.starts_with("CONNECT 192.0.2.1:9 HTTP/1.1\r\n"))
            .count();
        assert_eq!(connects > 0, all, "{l}");
        // Another proxy, and the app goes on.
        let pid = sup.host_pid(APP).unwrap();
        sup.set_app_proxy(APP, &c).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(sup.host_pid(APP), Some(pid));
    }
    assert!(!other.said().iter().any(|l| l.contains("tcp=connected")));

    // The password is nowhere: not in the log, not in the file.
    let log = std::fs::read_to_string(world.root.join("sysd.log")).unwrap();
    assert!(!log.contains("s3cret") && !log.contains("bWU6czNjcmV0"));
    let file = world
        .root
        .join("system")
        .join("network")
        .join(format!("{APP}.json"));
    assert!(!std::fs::read_to_string(&file).unwrap().contains("s3cret"));
    assert!(matches!(
        andruna_sysd::pkg::uninstall_with(&world.store, &sup, &world.root, APP, false),
        andruna_ipc::Response::Uninstalled
    ));
    assert!(!file.exists());
    assert_eq!(n.proxy(APP), andruna_sysd::app_network::Proxy::Windows);
}
