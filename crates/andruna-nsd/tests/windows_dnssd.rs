//! sysd's NSD service on Windows' own DNS-SD API, end to end on this PC
//! (ADR 0212): a registration through the service is found by a browse of
//! the service, resolves with its port, host, addresses and attributes,
//! gets a new name when its name is in use, and is lost when withdrawn;
//! a registration left by a run that ended without withdrawing it is
//! withdrawn by the next run.
//!
//! Windows' responder answers the PC's own queries for its own
//! registrations through loopback, so this needs no second machine and no
//! network beyond the PC's interfaces. The registrations are of a type of
//! the test's own (`_andrunatest._tcp`) and live for a few seconds; nothing
//! binds a port and Windows' firewall is not involved (the DNS Client
//! service sends and receives).

use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use andruna_nsd::service::Service;
use andruna_nsd::wire::{Event, Request, Response};

const TYPE: &str = "_andrunatest._tcp";

fn service(ledger: Option<std::path::PathBuf>) -> (std::sync::Arc<Service>, Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let s = Service::new(
        move |b| {
            let _ = tx
                .lock()
                .unwrap()
                .send(Event::decode(&b).expect("an event"));
        },
        ledger,
    );
    (s, rx)
}

/// Waits for an event of browse `id` about `name` that `want` accepts.
fn wait_for(rx: &Receiver<Event>, id: u32, name: &str, found: bool, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(Event::Found { id: i, name: n, .. }) if found && i == id && n == name => {
                return true;
            }
            Ok(Event::Lost { id: i, name: n, .. }) if !found && i == id && n == name => {
                return true;
            }
            Ok(e) => println!("  event {e:?}"),
            Err(_) => break,
        }
    }
    false
}

fn register(s: &Service, id: u32, name: &str, port: u16) -> String {
    match s.answer(Request::Register {
        id,
        name: name.into(),
        service_type: TYPE.into(),
        port,
        txt: vec![
            ("path".into(), Some(b"/andruna".to_vec())),
            ("heb".into(), Some("שלום".as_bytes().to_vec())),
            ("flag".into(), None),
        ],
    }) {
        Response::Registered { name } => name,
        r => panic!("register {name}: {r:?}"),
    }
}

#[test]
fn register_browse_resolve_and_withdraw_on_windows() {
    let name = format!("Andruna test {}", std::process::id());
    let (s, rx) = service(None);
    assert_eq!(
        s.answer(Request::Browse {
            id: 1,
            service_type: format!("{TYPE}."),
            iface: 0,
        }),
        Response::Status(0)
    );
    let got = register(&s, 10, &name, 4242);
    assert_eq!(got, name, "a free name is kept");
    assert!(wait_for(&rx, 1, &name, true, 20), "the browse finds {name}");

    // The same name again: Windows gives it another one.
    let second = register(&s, 11, &name, 4243);
    assert_ne!(second, name);
    assert!(second.starts_with(&name), "{second}");
    assert!(
        wait_for(&rx, 1, &second, true, 20),
        "the browse finds {second}"
    );

    let r = s.answer(Request::Resolve {
        id: 5,
        name: name.clone(),
        service_type: TYPE.into(),
        iface: 0,
    });
    let Response::Resolved(info) = r else {
        panic!("resolve: {r:?}")
    };
    println!("resolved {info:?}");
    assert_eq!(info.name, name);
    assert_eq!(info.service_type, TYPE);
    assert_eq!(info.port, 4242);
    assert_eq!(info.host, andruna_nsd::dnssd::local_host_name());
    assert!(!info.addresses.is_empty(), "the host's addresses");
    assert_eq!(
        info.txt,
        vec![
            ("path".to_string(), Some(b"/andruna".to_vec())),
            ("heb".to_string(), Some("שלום".as_bytes().to_vec())),
            ("flag".to_string(), None),
        ]
    );

    // A name that is not there: no answer, then the resolve is stopped.
    let s2 = s.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        s2.answer(Request::StopResolve { id: 6 })
    });
    let r = s.answer(Request::Resolve {
        id: 6,
        name: format!("Absent {}", std::process::id()),
        service_type: TYPE.into(),
        iface: 0,
    });
    assert_eq!(stopper.join().unwrap(), Response::Status(0));
    assert_eq!(r, Response::Status(-andruna_nsd::wire::ECANCELED));

    // Withdrawn: Windows says goodbye and the browse loses it.
    assert_eq!(
        s.answer(Request::Unregister { id: 10 }),
        Response::Status(0)
    );
    assert!(
        wait_for(&rx, 1, &name, false, 20),
        "the browse loses {name}"
    );

    // A name with a dot is one label: found, resolved and withdrawn by
    // its name. Windows sends no goodbye when it withdraws such a name
    // (measured), so its loss is not awaited here (ADR 0212).
    let dotted = format!("Andruna v1.2 {}", std::process::id());
    assert_eq!(register(&s, 12, &dotted, 4244), dotted);
    assert!(
        wait_for(&rx, 1, &dotted, true, 20),
        "the browse finds {dotted}"
    );
    let r = s.answer(Request::Resolve {
        id: 7,
        name: dotted.clone(),
        service_type: TYPE.into(),
        iface: 0,
    });
    let Response::Resolved(info) = r else {
        panic!("resolve: {r:?}")
    };
    assert_eq!((info.name.as_str(), info.port), (dotted.as_str(), 4244));
    assert_eq!(
        s.answer(Request::Unregister { id: 12 }),
        Response::Status(0)
    );
    s.reset();
    assert!(s.registered().is_empty());

    // Not allowed through Windows: a subtype, a binary value.
    let (t, _rx) = service(None);
    for bad in [
        Request::Register {
            id: 1,
            name: "x".into(),
            service_type: format!("{TYPE},_sub1"),
            port: 1,
            txt: vec![],
        },
        Request::Register {
            id: 2,
            name: "x".into(),
            service_type: TYPE.into(),
            port: 1,
            txt: vec![("k".into(), Some(vec![0xff]))],
        },
        Request::Browse {
            id: 3,
            service_type: "_x._tcp".into(),
            iface: 0,
        },
    ] {
        assert_eq!(t.answer(bad), Response::Status(-andruna_nsd::wire::EINVAL));
    }
    t.reset();
}

#[test]
fn a_registration_left_by_a_crash_is_withdrawn_by_the_next_run() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("nsd-ledger-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ledger = dir.join("nsd-registrations.txt");
    let name = format!("Andruna left {}", std::process::id());

    let (watcher, rx) = service(None);
    assert_eq!(
        watcher.answer(Request::Browse {
            id: 1,
            service_type: TYPE.into(),
            iface: 0,
        }),
        Response::Status(0)
    );
    let (first, _rx1) = service(Some(ledger.clone()));
    let got = register(&first, 1, &name, 4300);
    assert!(wait_for(&rx, 1, &got, true, 20), "found {got}");
    assert!(std::fs::read_to_string(&ledger).unwrap().contains(&got));
    // The run ends without withdrawing (sysd ended): Windows keeps it.
    drop(first);

    let (_second, _rx2) = service(Some(ledger.clone()));
    assert!(
        wait_for(&rx, 1, &got, false, 20),
        "{got} withdrawn by the next run"
    );
    let end = Instant::now() + Duration::from_secs(10);
    while ledger.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!ledger.exists(), "the ledger is empty");
    watcher.reset();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Browses and resolves stopped from other threads while Windows answers
/// them: Windows keeps pointers to each call's cancel handle and request,
/// which must stay where it was given them (a handle moved off the stack
/// let a guest test's process crash when its browses were stopped).
#[test]
fn browses_and_resolves_stopped_while_running() {
    let (s, _rx) = service(None);
    for round in 0..5u32 {
        for id in 0..16u32 {
            assert_eq!(
                s.answer(Request::Browse {
                    id: round * 100 + id,
                    service_type: TYPE.into(),
                    iface: 0,
                }),
                Response::Status(0)
            );
        }
        let resolvers: Vec<_> = (0..8u32)
            .map(|k| {
                let s = s.clone();
                let id = round * 100 + 50 + k;
                std::thread::spawn(move || {
                    s.answer(Request::Resolve {
                        id,
                        name: format!("Absent {id}"),
                        service_type: TYPE.into(),
                        iface: 0,
                    })
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        for k in 0..8u32 {
            s.answer(Request::StopResolve {
                id: round * 100 + 50 + k,
            });
        }
        for id in 0..16u32 {
            s.answer(Request::StopBrowse {
                id: round * 100 + id,
            });
        }
        for r in resolvers {
            let r = r.join().expect("a resolver");
            assert!(matches!(r, Response::Status(e) if e < 0), "{r:?}");
        }
    }
    s.reset();
}
