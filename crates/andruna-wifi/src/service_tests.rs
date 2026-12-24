//! The service's requests and events, on the PC of the session's tests.

use std::sync::mpsc::{Receiver, channel};

use super::*;
use crate::Passphrase;
use crate::session::tests::{Pc, Process, quick, scratch, until};

struct TestHooks {
    /// The user's answer; `None`: says no.
    answer: Mutex<Option<usize>>,
    /// The question stays open until the app lets go.
    slow: AtomicBool,
    asked: Mutex<Vec<(String, usize, bool)>>,
    denied: Mutex<Vec<String>>,
}

impl Hooks for TestHooks {
    fn watcher(&self) -> std::io::Result<()> {
        Ok(())
    }
    fn runs(&self, package: &str) -> bool {
        package != GONE
    }
    fn held(&self, _: Option<&Held>) {}
    fn ask(
        &self,
        package: &str,
        offers: &[Offer],
        leaves: bool,
        wanted: &dyn Fn() -> bool,
    ) -> Option<usize> {
        lock(&self.asked).push((package.into(), offers.len(), leaves));
        while self.slow.load(Ordering::SeqCst) && wanted() {
            std::thread::sleep(Duration::from_millis(2));
        }
        *lock(&self.answer)
    }
    fn denied(&self, package: &str) {
        lock(&self.denied).push(package.into());
    }
    fn log(&self, _: &str) {}
}

struct Bench {
    pc: Pc,
    service: Arc<Service>,
    hooks: Arc<TestHooks>,
    events: Receiver<Vec<u8>>,
}

const LAMP: &str = "com.example.lamp";
const OTHER: &str = "com.example.other";
/// An app without a process.
const GONE: &str = "com.example.gone";

impl Bench {
    fn new() -> Self {
        let pc = Pc::new();
        let hooks = Arc::new(TestHooks {
            answer: Mutex::new(Some(0)),
            slow: AtomicBool::new(false),
            asked: Mutex::default(),
            denied: Mutex::default(),
        });
        let service = Service::new(
            Process::new(&pc, usize::MAX),
            Journal::new(scratch("service")),
            hooks.clone(),
            quick(),
        );
        let (tx, events) = channel();
        service.set_sink(Some(Arc::new(move |e| {
            let _ = tx.send(e);
        })));
        Self {
            pc,
            service,
            hooks,
            events,
        }
    }

    fn ask(&self, package: &str, q: &wire::Request) -> Response {
        let b = q.encode();
        Response::decode(b[0], &self.service.handle(package, &b)).unwrap()
    }

    fn join(&self, package: &str, id: u32) -> Response {
        self.ask(package, &join(id))
    }

    /// The next event but for `Changed`.
    fn event(&self) -> Event {
        loop {
            let b = self.events.recv_timeout(Duration::from_secs(20)).unwrap();
            match Event::decode(&b).unwrap() {
                Event::Changed => {}
                e => return e,
            }
        }
    }

    fn back(&self) {
        until("back", || {
            self.service.sessions.held().is_none()
                && self.pc.network().as_deref() == Some("Home")
                && lock(&self.service.joins).is_empty()
        });
        self.pc.assert_clean();
    }
}

fn join(id: u32) -> wire::Request {
    wire::Request::Join {
        id,
        hidden: false,
        shared: false,
        only_idle: false,
        security: wire::OPEN,
        key: Passphrase::default(),
        networks: vec![(b"Lamp".to_vec(), vec![])],
    }
}

const OK: Response = Response::Status(0);

fn failed(errno: i32) -> Response {
    Response::Status(-errno)
}

#[test]
fn an_app_joins_and_lets_go() {
    let b = Bench::new();
    assert_eq!(b.join(LAMP, 7), OK);
    assert_eq!(b.join(LAMP, 7), failed(wire::EINVAL), "the number is taken");
    assert_eq!(b.event(), Event::Joined { id: 7 });
    assert_eq!(*lock(&b.hooks.asked), [(LAMP.to_string(), 1, true)]);
    // Its network is its own.
    match b.ask(LAMP, &wire::Request::Connection) {
        Response::Connection(Some(c)) => {
            assert_eq!((c.joined, c.ssid.as_slice()), (7, &b"Lamp"[..]));
        }
        r => panic!("{r:?}"),
    }
    let r = b.ask(OTHER, &wire::Request::Connection);
    assert_eq!(r, Response::Connection(None));
    assert_eq!(b.ask(LAMP, &wire::Request::Leave { id: 7 }), OK);
    b.back();
    match b.ask(OTHER, &wire::Request::Connection) {
        Response::Connection(Some(c)) => assert_eq!((c.joined, c.frequency_mhz), (0, 2437)),
        r => panic!("{r:?}"),
    }
}

#[test]
fn an_app_that_ends_is_like_one_that_lets_go() {
    let b = Bench::new();
    b.join(LAMP, 1);
    assert_eq!(b.event(), Event::Joined { id: 1 });
    b.service.app_ended(OTHER);
    assert!(b.service.sessions.held().is_some());
    b.service.app_ended(LAMP);
    // The system server hears it: the app may come back and ask again.
    assert_eq!(b.event(), Event::Lost { id: 1 });
    b.back();
    // While the user is asked.
    b.hooks.slow.store(true, Ordering::SeqCst);
    b.join(LAMP, 2);
    until("asked", || lock(&b.hooks.asked).len() == 2);
    b.service.app_ended(LAMP);
    let reason = Reason::Withdrawn;
    assert_eq!(b.event(), Event::Unavailable { id: 2, reason });
    b.back();
    // The system server ends, with every app.
    b.hooks.slow.store(false, Ordering::SeqCst);
    b.join(LAMP, 3);
    assert_eq!(b.event(), Event::Joined { id: 3 });
    b.service.reset();
    b.back();
    b.join(LAMP, 4);
    assert_eq!(b.event(), Event::Joined { id: 4 });
    b.service.stop();
    b.back();
}

#[test]
fn a_no_and_a_missing_consent() {
    let b = Bench::new();
    *lock(&b.hooks.answer) = None;
    b.join(LAMP, 1);
    let reason = Reason::Refused;
    assert_eq!(b.event(), Event::Unavailable { id: 1, reason });
    // The same number can be used again.
    *lock(&b.hooks.answer) = Some(0);
    assert_eq!(b.join(LAMP, 1), OK);
    assert_eq!(b.event(), Event::Joined { id: 1 });
    b.service.reset();
    b.back();
    b.pc.with(|a| a.denied = true);
    b.join(LAMP, 2);
    let reason = Reason::Denied;
    assert_eq!(b.event(), Event::Unavailable { id: 2, reason });
    until("told", || *lock(&b.hooks.denied) == [LAMP]);
    for q in [
        wire::Request::Connection,
        wire::Request::Results,
        wire::Request::Scan,
    ] {
        assert_eq!(b.ask(LAMP, &q), failed(wire::EACCES), "{q:?}");
    }
    // Whether there is Wi-Fi is no secret.
    let r = b.ask(LAMP, &wire::Request::State);
    assert_eq!(r, Response::State(wire::ON));
}

#[test]
fn two_apps_one_adapter() {
    let b = Bench::new();
    b.join(LAMP, 1);
    assert_eq!(b.event(), Event::Joined { id: 1 });
    b.join(OTHER, 2);
    assert_eq!(b.event(), Event::Lost { id: 1 });
    assert_eq!(b.event(), Event::Joined { id: 2 });
    b.service.app_ended(LAMP);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(b.service.sessions.held().unwrap().id, 2);
    b.service.app_ended(OTHER);
    b.back();
}

#[test]
fn scans() {
    let b = Bench::new();
    match b.ask(LAMP, &wire::Request::Results) {
        Response::Results(l) => {
            assert_eq!(l.len(), 5);
            assert_eq!(l[1].capabilities, "[ESS]");
        }
        r => panic!("{r:?}"),
    }
    // Four in two minutes, for each app.
    for _ in 0..4 {
        assert_eq!(b.ask(LAMP, &wire::Request::Scan), OK);
    }
    assert_eq!(b.ask(LAMP, &wire::Request::Scan), failed(wire::EAGAIN));
    assert_eq!(b.ask(OTHER, &wire::Request::Scan), OK);
    for l in b.pc.with(|a| a.listeners.clone()) {
        l(Notice::ScanDone { ok: true });
    }
    assert_eq!(b.event(), Event::Scanned { ok: true });
}

#[test]
fn the_system_scans_as_often_as_it_needs() {
    let b = Bench::new();
    for _ in 0..3 * SCANS {
        assert_eq!(b.ask(SYSTEM, &wire::Request::Scan), Response::Status(0));
    }
    assert_eq!(b.ask(LAMP, &wire::Request::Scan), Response::Status(0));
}

#[test]
fn an_app_that_does_not_run_joins_nothing() {
    let b = Bench::new();
    assert_eq!(b.join(GONE, 5), failed(wire::EAGAIN));
    assert!(lock(&b.hooks.asked).is_empty());
    // Nothing of it is left: the number can be used.
    assert_eq!(b.join(LAMP, 5), Response::Status(0));
    assert_eq!(b.event(), Event::Joined { id: 5 });
}

#[test]
fn no_wifi() {
    let b = Bench::new();
    b.pc.with(|a| a.adapters[0].radio_on = false);
    let state = |s| assert_eq!(b.ask(LAMP, &wire::Request::State), Response::State(s));
    state(wire::OFF);
    assert_eq!(b.ask(LAMP, &wire::Request::Scan), failed(wire::ENETDOWN));
    b.pc.with(|a| a.adapters.clear());
    state(wire::ABSENT);
    let r = b.ask(LAMP, &wire::Request::Results);
    assert_eq!(r, failed(wire::ENODEV));
    b.join(LAMP, 1);
    let reason = Reason::NoWifi;
    assert_eq!(b.event(), Event::Unavailable { id: 1, reason });
}

#[test]
fn requests_that_make_no_sense() {
    let b = Bench::new();
    let answer = |q: &[u8]| Response::decode(wire::OP_SCAN, &b.service.handle(LAMP, q)).unwrap();
    assert_eq!(answer(&[]), failed(wire::EINVAL));
    assert_eq!(answer(&[99]), failed(wire::EINVAL));
    for (change, n) in [(0u32, 0usize), (1, 65), (2, 1)] {
        let q = wire::Request::Join {
            id: change,
            hidden: false,
            shared: false,
            only_idle: false,
            security: if change == 2 { 9 } else { wire::OPEN },
            key: Passphrase::default(),
            networks: vec![(b"Lamp".to_vec(), vec![]); n],
        };
        assert_eq!(b.ask(LAMP, &q), failed(wire::EINVAL));
    }
    assert_eq!(b.join(LAMP, 0), failed(wire::EINVAL));
    b.hooks.slow.store(true, Ordering::SeqCst);
    for id in 1..=4 {
        assert_eq!(b.join(LAMP, id), OK);
    }
    assert_eq!(b.join(LAMP, 5), failed(wire::EBUSY));
    // One app's many do not keep another's out; all together have an end.
    for id in 6..=17 {
        assert_eq!(b.join(&format!("com.example.app{}", id / 4), id), OK);
    }
    assert_eq!(b.join(OTHER, 18), failed(wire::EBUSY));
    b.service.reset();
    b.back();
    until("their turns end", || lock(&b.service.working).is_empty());
}
