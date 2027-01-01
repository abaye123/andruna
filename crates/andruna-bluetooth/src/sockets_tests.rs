//! Sockets with a radio made up here; the tests hold the app's end.

use super::*;
use crate::classic::Classic;
use crate::sdp::uuid32;
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "../tests/fake/mod.rs"]
pub(crate) mod fake;
use fake::{Radio, echo};

const HEADSET: u64 = 0x0011_22aa_bbcc;
const FAR: u64 = 0x0011_22aa_bbdd;
const APP: u32 = 10_100;
const OTHER: u32 = 10_101;
const WAIT: Option<Duration> = Some(Duration::from_secs(5));

type Kept = Arc<Mutex<Vec<(OwnedHandle, u32)>>>;

/// Gives up the kept handle `.1`, unless a test took it.
struct Forget(Kept, usize);

impl Drop for Forget {
    fn drop(&mut self) {
        let other = SeqPacket::pair().unwrap().0.into_handle();
        self.0.lock().unwrap()[self.1] = (other, 0);
    }
}

fn sockets(radio: &Radio) -> (Sockets, Kept) {
    sockets_telling(radio, Arc::new(|_| {}))
}

fn sockets_telling(radio: &Radio, failed: Failed) -> (Sockets, Kept) {
    let kept = Kept::default();
    let (k, all) = (kept.clone(), kept.clone());
    let keep: Keep = Arc::new(move |h, uid| {
        let mut k = k.lock().unwrap();
        k.push((h, uid));
        let forget = Forget(all.clone(), k.len() - 1);
        Ok((k.len() as u128, Box::new(forget)))
    });
    (Sockets::new(Arc::new(radio.clone()), keep, failed), kept)
}

fn radio() -> Radio {
    let r = Radio::on();
    r.device(HEADSET, "Scale", 0x1f00, true, 0);
    r.service(HEADSET, uuid32(0x1101), 5, echo);
    r
}

/// The app's end as a stream: what came until it is `n` bytes.
fn read(p: &SeqPacket, n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < n {
        let m = p.recv(WAIT).expect("data");
        assert_eq!(m[0], BYTES);
        out.extend(&m[1..]);
    }
    assert_eq!(out.len(), n);
    out
}

fn ended(p: &SeqPacket) -> bool {
    matches!(p.recv(WAIT), Err(Error::Closed))
}

fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(10), "not in time: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn spp(s: &Sockets, uid: u32) -> SeqPacket {
    let to = Target::Service(uuid32(0x1101));
    s.connect(uid, HEADSET, to, true).unwrap()
}

#[test]
fn a_socket_connects_and_carries_bytes() {
    let r = radio();
    let (s, _) = sockets(&r);
    let p = spp(&s, APP);
    assert_eq!(read(&p, 4), 5i32.to_le_bytes());
    let signal = read(&p, SIGNAL);
    assert_eq!(signal[..2], [28, 0]);
    assert_eq!(signal[2..8], [0, 0x11, 0x22, 0xaa, 0xbb, 0xcc]);
    assert_eq!(signal[8..16], [5, 0, 0, 0, 0, 0, 0, 0]);
    // More than one packet of the radio and of the pipe.
    let data: Vec<u8> = (0..200_000u32).map(|n| (n * 7) as u8).collect();
    std::thread::scope(|t| {
        t.spawn(|| {
            for m in data.chunks(30_000) {
                p.send(m, How::Block).unwrap();
            }
        });
        assert!(read(&p, data.len()) == data);
    });
    drop(p);
    until("the socket is gone", || s.count() == 0);
}

#[test]
fn the_device_that_goes_ends_the_stream_after_its_bytes() {
    let r = radio();
    r.service(HEADSET, uuid32(0x1234), 6, |w| {
        let _ = w.say(b"bye");
    });
    let (s, _) = sockets(&r);
    let p = s.connect(APP, HEADSET, Target::Channel(6), false).unwrap();
    read(&p, 4 + SIGNAL);
    assert_eq!(read(&p, 3), b"bye");
    assert!(ended(&p));
    until("the socket is gone", || s.count() == 0);
}

#[test]
fn a_failure_says_why() {
    let r = radio();
    r.device(FAR, "Unpaired", 0, false, 0);
    r.service(FAR, uuid32(0x1101), 1, echo);
    let told = Arc::new(Mutex::new(Vec::new()));
    let t = told.clone();
    let (s, _) = sockets_telling(
        &r,
        Arc::new(move |f: Failure| t.lock().unwrap().push((f.uid, f.target, f.secure, f.why))),
    );
    let code = |p: SeqPacket| {
        let b = read(&p, 5);
        assert_eq!(b[..4], [0; 4]);
        assert!(ended(&p));
        b[4]
    };
    let spp = Target::Service(uuid32(0x1101));
    let none = Target::Service(uuid32(0x9999));
    assert_eq!(
        code(s.connect(APP, HEADSET, none, true).unwrap()),
        CONNECTION_FAILURE
    );
    // Not paired: only without security.
    assert_eq!(
        code(s.connect(APP, FAR, spp, true).unwrap()),
        SECURITY_FAILURE
    );
    let p = s.connect(APP, FAR, spp, false).unwrap();
    assert_eq!(read(&p, 4), 1i32.to_le_bytes());
    r.switch(false);
    assert_eq!(code(s.connect(APP, HEADSET, spp, true).unwrap()), OFF);
    drop(p);
    assert_eq!(
        *told.lock().unwrap(),
        [
            (APP, none, true, Fail::Unreachable(0)),
            (APP, spp, true, Fail::Security),
            (APP, spp, true, Fail::Off),
        ]
    );
    until("all are gone", || s.count() == 0);
}

#[test]
fn closing_ends_a_connect_that_waits() {
    let r = radio();
    let (s, _) = sockets(&r);
    // Nobody there: it waits.
    let to = Target::Service(uuid32(0x1101));
    let p = s.connect(APP, 0x99, to, false).unwrap();
    assert!(matches!(
        p.recv(Some(Duration::from_millis(50))),
        Err(Error::Timeout)
    ));
    assert_eq!(s.count(), 1);
    drop(p);
    until("the attempt ends", || s.count() == 0);
}

#[test]
fn a_service_takes_connections_until_it_closes() {
    let r = radio();
    let (s, kept) = sockets(&r);
    let chat = uuid32(0x4242);
    let offer = Offer {
        service: Some(chat),
        name: "Chat".into(),
        channel: None,
        secure: true,
    };
    assert!(r.arrive(HEADSET, chat).is_none());
    let p = s.listen(APP, &offer).unwrap();
    assert_eq!(read(&p, 4), 1i32.to_le_bytes());
    assert_eq!(r.offers(), std::slice::from_ref(&offer));
    let mut open = Vec::new();
    for (n, from) in [(1u128, HEADSET), (2, FAR)] {
        // What `accept` writes means nothing here.
        p.send(&[1, 0, 0, 0], How::Block).unwrap();
        let device = r.arrive(from, chat).unwrap();
        let m = p.recv(WAIT).unwrap();
        assert_eq!((m[0], m.len()), (PASSED, 1 + 16 + SIGNAL));
        assert_eq!(m[1..17], n.to_le_bytes());
        assert_eq!(m[19..25], from.to_be_bytes()[2..]);
        let (h, uid) = {
            let mut k = kept.lock().unwrap();
            let other = SeqPacket::pair().unwrap().0.into_handle();
            std::mem::replace(k.last_mut().unwrap(), (other, 0))
        };
        assert_eq!(uid, APP, "only this app may fetch it");
        let conn = SeqPacket::from_handle(h).unwrap();
        device.say(b"hi").unwrap();
        assert_eq!(read(&conn, 2), b"hi");
        open.push((conn, device));
    }
    // Closed: no record any more, but what it took goes on.
    drop(p);
    until("the record is gone", || r.offers().is_empty());
    assert!(r.arrive(HEADSET, chat).is_none());
    for (conn, device) in open {
        conn.send(b"still", How::Block).unwrap();
        let mut b = [0; 16];
        assert_eq!(device.recv(&mut b).unwrap(), 5);
        drop(conn);
        assert_eq!(device.recv(&mut b).unwrap(), 0, "the device hears it");
    }
    until("all are gone", || s.count() == 0);
}

#[test]
fn an_app_has_so_many_and_leaves_room_for_others() {
    let r = radio();
    let (s, _) = sockets(&r);
    let mut open: Vec<_> = (0..MAX_OF_APP).map(|_| spp(&s, APP)).collect();
    let to = Target::Service(uuid32(0x1101));
    assert_eq!(s.connect(APP, HEADSET, to, true).err(), Some(Fail::Busy));
    let other = spp(&s, OTHER);
    assert_eq!(read(&other, 4), 5i32.to_le_bytes());
    open.pop();
    until("one is gone", || s.count() == MAX_OF_APP);
    let again = spp(&s, APP);
    assert_eq!(read(&again, 4), 5i32.to_le_bytes());
    drop((open, other, again));
    until("all are gone", || s.count() == 0);
}

#[test]
fn a_listener_that_cannot_be_leaves_nothing() {
    let r = radio();
    let (s, _) = sockets(&r);
    let offer = |channel| Offer {
        service: None,
        name: String::new(),
        channel,
        secure: false,
    };
    let p = s.listen(APP, &offer(Some(7))).unwrap();
    assert_eq!(s.listen(APP, &offer(Some(7))).err(), Some(Fail::Busy));
    r.switch(false);
    assert_eq!(s.listen(APP, &offer(None)).err(), Some(Fail::Off));
    assert_eq!(s.count(), 1);
    drop(p);
    until("all are gone", || s.count() == 0);
    assert!(r.adapter().is_ok());
}

#[test]
fn what_an_app_wrote_before_it_closed_arrives() {
    let r = radio();
    let got = Arc::new(Mutex::new(Vec::new()));
    let g = got.clone();
    let started = Arc::new(AtomicBool::new(false));
    let go = started.clone();
    // Talks all the time, and is slow to listen.
    r.service(HEADSET, uuid32(0x7777), 7, move |w| {
        w.hold(true);
        go.store(true, Ordering::SeqCst);
        let talker = w.clone();
        std::thread::spawn(move || {
            while talker.say(b"status").is_ok() {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        std::thread::sleep(Duration::from_millis(500));
        w.hold(false);
        let mut b = [0; 4096];
        while let Ok(n @ 1..) = w.recv(&mut b) {
            g.lock().unwrap().extend_from_slice(&b[..n]);
        }
    });
    let (s, _) = sockets(&r);
    let p = s.connect(APP, HEADSET, Target::Channel(7), true).unwrap();
    read_at_least(&p, 4 + SIGNAL);
    until("it is slow", || started.load(Ordering::SeqCst));
    let page: Vec<u8> = (0..30_000u32).map(|n| (n * 7) as u8).collect();
    for m in page.chunks(5_000) {
        p.send(m, How::Block).unwrap();
    }
    drop(p);
    until("the socket is gone", || s.count() == 0);
    assert!(*got.lock().unwrap() == page, "all of the page");
}

fn read_at_least(p: &SeqPacket, n: usize) {
    let mut got = 0;
    while got < n {
        got += p.recv(WAIT).expect("data").len() - 1;
    }
}

#[test]
fn a_device_that_takes_nothing_does_not_keep_a_closed_socket() {
    let r = radio();
    let held = Arc::new(Mutex::new(None));
    let h = held.clone();
    r.service(HEADSET, uuid32(0x7777), 7, move |w| {
        w.hold(true);
        *h.lock().unwrap() = Some(w.clone());
        std::thread::sleep(Duration::from_secs(8));
    });
    let (s, _) = sockets(&r);
    let p = s.connect(APP, HEADSET, Target::Channel(7), true).unwrap();
    read_at_least(&p, 4 + SIGNAL);
    until("it takes nothing", || held.lock().unwrap().is_some());
    p.send(b"a page", How::Block).unwrap();
    // As long as the app waits, so does the socket.
    std::thread::sleep(DRAIN + Duration::from_millis(500));
    assert_eq!(s.count(), 1);
    let t = Instant::now();
    drop(p);
    until("the socket is gone", || s.count() == 0);
    let took = t.elapsed();
    assert!(took >= DRAIN && took < DRAIN * 3, "{took:?}");
    let device = held.lock().unwrap().take().unwrap();
    assert_eq!(device.recv(&mut [0; 8]).unwrap(), 0, "it hears the end");
}

#[test]
fn a_connection_that_nobody_fetches_ends() {
    let r = radio();
    let (s, kept) = sockets(&r);
    let chat = uuid32(0x4242);
    let offer = Offer {
        service: Some(chat),
        name: "Chat".into(),
        channel: None,
        secure: false,
    };
    for close in [true, false] {
        let p = s.listen(APP, &offer).unwrap();
        let n = kept.lock().unwrap().len();
        let device = r.arrive(FAR, chat).unwrap();
        until("it is kept", || kept.lock().unwrap().len() > n);
        // With the listener, or after a while.
        if close {
            drop(p);
            until("all are gone", || s.count() == 0);
        } else {
            until("the connection is gone", || s.count() == 1);
            drop(p);
        }
        assert_eq!(device.recv(&mut [0; 8]).unwrap(), 0);
    }
    until("all are gone", || s.count() == 0);
}
