//! sysd's Bluetooth service (ADR 0135): answers the system server's
//! [`wire::Request`]s on the radio and sends [`wire::Event`]s.
//!
//! One LE scan runs while the system server has any scanner (it filters
//! and dispatches the advertisements to apps); GATT connections are the
//! system server's, numbered by it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Devices::Bluetooth::BluetoothAdapter;
use windows::Devices::Radios::{Radio, RadioState};
use windows::Foundation::TypedEventHandler;

use crate::classic::{Classic, Discovery, Fail, Offer, Target};
use crate::gatt::{self, Client};
use crate::sockets::{Failed, Keep, Sockets};
use crate::wire::{
    self, BondedDevice, Event, Request, Response, WireCharacteristic, WireDescriptor, WireService,
};
use crate::{Scanner, adapter};

const ENODEV: i32 = -19;
const ENOTCONN: i32 = -107;
const EIO: i32 = -5;
const EINVAL: i32 = -22;
const EBUSY: i32 = -16;
const EMFILE: i32 = -24;
const ENETDOWN: i32 = -100;

type Sink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

/// How long a connection by one address type may take before the other
/// type is tried (ADR 0135). An app that connects by a stored address
/// does not know its type: a device that uses a random address is not
/// reached by the public one, and Windows can still give a device object
/// for it that never connects. The system server waits 30 seconds in all.
const OTHER_TYPE_AFTER: Duration = Duration::from_secs(10);

/// Replaces connection `conn` by one made with the other address type when
/// `first` is still its connection and never came up (`waiting`):
/// `other` makes it (outside the lock). Returns the new connection.
fn replace_if_waiting<C>(
    clients: &Mutex<HashMap<u32, Arc<C>>>,
    conn: u32,
    first: &Arc<C>,
    waiting: impl Fn(&C) -> bool,
    other: impl FnOnce() -> Option<C>,
) -> Option<Arc<C>> {
    let still = |m: &HashMap<u32, Arc<C>>| {
        m.get(&conn).is_some_and(|c| Arc::ptr_eq(c, first)) && waiting(first)
    };
    if !still(&clients.lock().unwrap_or_else(|e| e.into_inner())) {
        return None;
    }
    let next = Arc::new(other()?);
    let mut m = clients.lock().unwrap_or_else(|e| e.into_inner());
    // Disconnected, connected or replaced meanwhile: the new one goes.
    if !still(&m) {
        return None;
    }
    // The first is dropped (disconnected) after the lock.
    let _old = m.insert(conn, next.clone());
    drop(m);
    Some(next)
}

/// The classic radio and the way to give a guest process a handle.
#[derive(Clone)]
pub struct Parts {
    pub classic: Arc<dyn Classic>,
    pub keep: Keep,
    /// Hears of connections that were not made, for the log.
    pub failed: Failed,
}

/// Gives the system server a socket's pipe end; the handle there.
pub type Give<'a> = &'a dyn Fn(&andruna_seqpacket::SeqPacket) -> std::io::Result<u64>;

/// The discovery that runs, and its number.
type Running = Mutex<(u64, Option<Box<dyn Send>>)>;

pub struct Service {
    sink: Sink,
    classic: Arc<dyn Classic>,
    sockets: Sockets,
    discovery: Arc<Running>,
    /// Windows asks the user about one device at a time.
    pairing: Arc<AtomicBool>,
    scanner: Mutex<Option<Scanner>>,
    clients: Mutex<HashMap<u32, Arc<Client>>>,
    /// The radio whose state changes are watched, and the token.
    radio: Mutex<Option<(Radio, i64)>>,
}

/// The name other devices see: the PC's name.
fn local_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Andruna".into())
}

impl Service {
    /// `sink` gets each event's bytes (the broker's `Notice::Bluetooth`).
    pub fn new(parts: Parts, sink: impl Fn(Vec<u8>) + Send + Sync + 'static) -> Arc<Service> {
        Arc::new(Service {
            sink: Arc::new(sink),
            sockets: Sockets::new(parts.classic.clone(), parts.keep, parts.failed),
            classic: parts.classic,
            discovery: Arc::default(),
            pairing: Arc::default(),
            scanner: Mutex::new(None),
            clients: Mutex::default(),
            radio: Mutex::new(None),
        })
    }

    /// Watches the radio's state (once): [`Event::Adapter`] on changes.
    fn watch_radio(&self) {
        let mut g = self.radio.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some() {
            return;
        }
        let Ok(Ok(a)) = BluetoothAdapter::GetDefaultAsync().map(|o| o.join()) else {
            return;
        };
        let Ok(Ok(radio)) = a.GetRadioAsync().map(|o| o.join()) else {
            return;
        };
        let sink = self.sink.clone();
        if let Ok(token) = radio.StateChanged(&TypedEventHandler::new(
            move |r: windows::core::Ref<Radio>, _| {
                if let Ok(r) = r.ok() {
                    let state = if r.State()? == RadioState::On {
                        wire::ON
                    } else {
                        wire::OFF
                    };
                    sink(Event::Adapter { state }.encode());
                }
                Ok(())
            },
        )) {
            *g = Some((radio, token));
        }
    }

    /// The adapter, whose changes from now on are told: watched first, so
    /// that none after the answer is missed.
    fn watched_adapter(&self) -> crate::Result<Option<crate::Adapter>> {
        if self.classic.is_pc() {
            self.watch_radio();
        }
        self.classic.adapter()
    }

    /// Answers one request (its bytes) for an app of `uid`; the response's
    /// bytes. `give` passes a socket on to the system server.
    pub fn handle(self: &Arc<Self>, uid: u32, request: &[u8], give: Give) -> Vec<u8> {
        let Ok(q) = Request::decode(request) else {
            return Response::Status(EINVAL).encode();
        };
        self.answer(uid, q, give).encode()
    }

    fn client(&self, conn: u32) -> Result<Arc<Client>, Response> {
        self.clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&conn)
            .cloned()
            .ok_or(Response::Status(ENOTCONN))
    }

    /// A connection `conn` to `address` by its `random` address type (the
    /// other when Windows knows the device only by that).
    fn connect_as(&self, conn: u32, address: u64, random: bool) -> crate::Result<Arc<Client>> {
        let sink = self.sink.clone();
        Client::connect(address, random, move |e| {
            let ev = match e {
                gatt::Event::Connected(connected) => Event::Connection { conn, connected },
                gatt::Event::Value { handle, value } => Event::Value {
                    conn,
                    handle,
                    value,
                },
            };
            sink(ev.encode());
        })
        .map(Arc::new)
    }

    /// After [`OTHER_TYPE_AFTER`], connects by the other address type when
    /// `first` has not come up and is still the connection `conn`.
    fn other_type_later(self: &Arc<Self>, conn: u32, address: u64, first: Arc<Client>) {
        let me = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("bt-gatt-other-type".into())
            .spawn(move || {
                std::thread::sleep(OTHER_TYPE_AFTER);
                let Some(me) = me.upgrade() else {
                    return;
                };
                let other = !first.random();
                let next = replace_if_waiting(
                    &me.clients,
                    conn,
                    &first,
                    |c| !c.has_connected(),
                    || {
                        me.connect_as(conn, address, other)
                            .ok()
                            .and_then(|c| Arc::try_unwrap(c).ok())
                    },
                );
                drop(first);
                if let Some(c) = next
                    && c.connected()
                {
                    (me.sink)(
                        Event::Connection {
                            conn,
                            connected: true,
                        }
                        .encode(),
                    );
                }
            });
    }

    fn discover(&self, on: bool) -> crate::Result<()> {
        let mut g = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
        g.0 += 1;
        if !on {
            g.1 = None;
            return Ok(());
        }
        let (n, running, sink) = (g.0, self.discovery.clone(), self.sink.clone());
        g.1 = Some(self.classic.discover(Box::new(move |d| {
            // Not of one that another has replaced; the lock keeps that so
            // until it is told.
            let now = running.lock().unwrap_or_else(|e| e.into_inner());
            if now.0 != n {
                return;
            }
            let e = match d {
                Discovery::Found(f) => Event::Found {
                    address: f.address,
                    name: f.name,
                    class_of_device: f.class_of_device,
                    rssi: f.rssi.unwrap_or(i16::MIN),
                },
                Discovery::Done => Event::DiscoveryDone,
            };
            sink(e.encode());
        }))?);
        Ok(())
    }

    fn pair(&self, address: u64) -> i32 {
        if self.pairing.swap(true, Ordering::SeqCst) {
            return EBUSY;
        }
        let (classic, sink) = (self.classic.clone(), self.sink.clone());
        let busy = self.pairing.clone();
        let r = std::thread::Builder::new()
            .name("bt-pair".into())
            .spawn(move || {
                let bonded = classic.pair(address).unwrap_or(false);
                busy.store(false, Ordering::SeqCst);
                sink(Event::Bond { address, bonded }.encode());
            });
        if r.is_err() {
            self.pairing.store(false, Ordering::SeqCst);
            return EIO;
        }
        0
    }

    fn uuids(&self, address: u64, fresh: bool) -> Response {
        if !fresh {
            return self
                .classic
                .services(address, false)
                .map_or(Response::Status(EIO), Response::Uuids);
        }
        let (classic, sink) = (self.classic.clone(), self.sink.clone());
        let r = std::thread::Builder::new()
            .name("bt-sdp".into())
            .spawn(move || {
                let uuids = classic.services(address, true).unwrap_or_default();
                sink(Event::Uuids { address, uuids }.encode());
            });
        Response::Status(if r.is_ok() { 0 } else { EIO })
    }

    fn socket(r: Result<andruna_seqpacket::SeqPacket, Fail>, give: Give) -> Response {
        match r {
            Ok(end) => give(&end).map_or(Response::Status(EIO), Response::Socket),
            Err(Fail::Off) => Response::Status(ENETDOWN),
            Err(Fail::Busy) => Response::Status(EMFILE),
            Err(_) => Response::Status(EIO),
        }
    }

    fn answer(self: &Arc<Self>, uid: u32, q: Request, give: Give) -> Response {
        match q {
            Request::Discovery { on } => match self.discover(on) {
                Ok(()) => Response::Status(0),
                Err(_) => Response::Status(EIO),
            },
            Request::Pair { address } => Response::Status(self.pair(address)),
            Request::Uuids { address, fresh } => self.uuids(address, fresh),
            Request::SocketConnect {
                address,
                service,
                channel,
                secure,
            } => {
                let target = match (service, channel) {
                    (0, 1..=30) => Target::Channel(channel),
                    (s, 0) if s != 0 => Target::Service(s),
                    _ => return Response::Status(EINVAL),
                };
                Self::socket(self.sockets.connect(uid, address, target, secure), give)
            }
            Request::SocketListen {
                service,
                channel,
                secure,
                name,
            } => {
                if channel > 30 {
                    return Response::Status(EINVAL);
                }
                let offer = Offer {
                    service: (service != 0).then_some(service),
                    name,
                    channel: (channel != 0).then_some(channel),
                    secure,
                };
                Self::socket(self.sockets.listen(uid, &offer), give)
            }
            Request::Info => match self.watched_adapter() {
                Ok(Some(a)) => Response::Info {
                    state: if a.on { wire::ON } else { wire::OFF },
                    low_energy: a.low_energy,
                    classic: a.classic,
                    max_advertisement_len: a.max_advertisement_len,
                    name: local_name(),
                },
                Ok(None) => Response::Info {
                    state: wire::ABSENT,
                    low_energy: false,
                    classic: false,
                    max_advertisement_len: 0,
                    name: String::new(),
                },
                Err(_) => Response::Status(EIO),
            },
            Request::Bonded => match self.classic.bonded() {
                Ok(list) => Response::Bonded(
                    list.into_iter()
                        .map(|b| BondedDevice {
                            address: b.address,
                            name: b.name,
                            low_energy: b.low_energy,
                            class_of_device: b.class_of_device,
                            connected: b.connected,
                            audio: b.audio,
                        })
                        .collect(),
                ),
                Err(_) => Response::Status(EIO),
            },
            Request::Scan { on } => {
                let mut g = self.scanner.lock().unwrap_or_else(|e| e.into_inner());
                if !on {
                    *g = None;
                    return Response::Status(0);
                }
                if g.is_some() {
                    return Response::Status(0);
                }
                let sink = self.sink.clone();
                match Scanner::start(move |a| {
                    sink(
                        Event::Advertisement {
                            address: a.address,
                            random: a.random,
                            rssi: a.rssi,
                            tx_power: a.tx_power.unwrap_or(i16::MIN),
                            connectable: a.connectable,
                            record: a.record,
                        }
                        .encode(),
                    )
                }) {
                    Ok(s) => {
                        *g = Some(s);
                        Response::Status(0)
                    }
                    Err(_) => Response::Status(match adapter() {
                        Ok(Some(_)) => EIO,
                        _ => ENODEV,
                    }),
                }
            }
            Request::Connect {
                conn,
                address,
                random,
            } => match self.connect_as(conn, address, random) {
                Ok(c) => {
                    let connected = c.connected();
                    self.clients
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(conn, c.clone());
                    if connected {
                        (self.sink)(Event::Connection { conn, connected }.encode());
                    } else {
                        self.other_type_later(conn, address, c);
                    }
                    Response::Status(0)
                }
                Err(_) => Response::Status(ENODEV),
            },
            Request::Disconnect { conn } => {
                let c = self
                    .clients
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&conn);
                match c {
                    Some(c) => {
                        drop(c);
                        (self.sink)(
                            Event::Connection {
                                conn,
                                connected: false,
                            }
                            .encode(),
                        );
                        Response::Status(0)
                    }
                    None => Response::Status(ENOTCONN),
                }
            }
            Request::Discover { conn } => match self.client(conn) {
                Ok(c) => match c.discover() {
                    Ok(services) => Response::Services(
                        services
                            .into_iter()
                            .map(|s| WireService {
                                uuid: s.uuid,
                                handle: s.handle,
                                characteristics: s
                                    .characteristics
                                    .into_iter()
                                    .map(|c| WireCharacteristic {
                                        uuid: c.uuid,
                                        handle: c.handle,
                                        properties: c.properties,
                                        descriptors: c
                                            .descriptors
                                            .into_iter()
                                            .map(|d| WireDescriptor {
                                                uuid: d.uuid,
                                                handle: d.handle,
                                            })
                                            .collect(),
                                    })
                                    .collect(),
                            })
                            .collect(),
                    ),
                    Err(_) => Response::Status(EIO),
                },
                Err(r) => r,
            },
            Request::Read { conn, handle } => match self.client(conn) {
                Ok(c) => match c.read(handle) {
                    Ok((gatt_status, value)) => Response::Read { gatt_status, value },
                    Err(_) => Response::Read {
                        gatt_status: gatt::GATT_FAILURE,
                        value: Vec::new(),
                    },
                },
                Err(r) => r,
            },
            Request::Write {
                conn,
                handle,
                with_response,
                value,
            } => match self.client(conn) {
                Ok(c) => Response::Write {
                    gatt_status: c
                        .write(handle, &value, with_response)
                        .unwrap_or(gatt::GATT_FAILURE),
                },
                Err(r) => r,
            },
            Request::Mtu { conn } => match self.client(conn) {
                Ok(c) => Response::Mtu(c.mtu()),
                Err(r) => r,
            },
        }
    }

    /// Ends everything: the scan and every connection (the system server
    /// ended).
    pub fn reset(&self) {
        {
            let mut g = self.discovery.lock().unwrap_or_else(|e| e.into_inner());
            g.0 += 1;
            g.1 = None;
        }
        *self.scanner.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.clients
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some((r, t)) = self.radio.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = r.RemoveStateChanged(t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A connection: its address type and whether it came up.
    struct Link {
        random: bool,
        up: AtomicBool,
    }

    fn link(random: bool) -> Arc<Link> {
        Arc::new(Link {
            random,
            up: AtomicBool::new(false),
        })
    }

    fn other_of(l: &Link) -> Option<Link> {
        Some(Link {
            random: !l.random,
            up: AtomicBool::new(false),
        })
    }

    #[test]
    fn a_link_that_never_came_up_is_tried_by_the_other_address_type() {
        let clients = Mutex::new(HashMap::new());
        let first = link(false);
        clients.lock().unwrap().insert(7, first.clone());
        let next = replace_if_waiting(
            &clients,
            7,
            &first,
            |l| !l.up.load(Ordering::SeqCst),
            || other_of(&first),
        )
        .expect("replaced");
        assert!(next.random);
        assert!(Arc::ptr_eq(&clients.lock().unwrap()[&7], &next));
    }

    #[test]
    fn a_link_that_came_up_or_went_is_left_alone() {
        let waiting = |l: &Link| !l.up.load(Ordering::SeqCst);
        // Came up: kept, and no other connection is made.
        let clients = Mutex::new(HashMap::new());
        let first = link(true);
        first.up.store(true, Ordering::SeqCst);
        clients.lock().unwrap().insert(1, first.clone());
        let made = AtomicBool::new(false);
        let r = replace_if_waiting(&clients, 1, &first, waiting, || {
            made.store(true, Ordering::SeqCst);
            other_of(&first)
        });
        assert!(r.is_none() && !made.load(Ordering::SeqCst));
        assert!(Arc::ptr_eq(&clients.lock().unwrap()[&1], &first));
        // Disconnected by the app: nothing is connected again.
        let clients: Mutex<HashMap<u32, Arc<Link>>> = Mutex::new(HashMap::new());
        let first = link(false);
        assert!(replace_if_waiting(&clients, 1, &first, waiting, || other_of(&first)).is_none());
        assert!(clients.lock().unwrap().is_empty());
        // Connected again meanwhile (another connection under the number):
        // that one stays.
        let clients = Mutex::new(HashMap::new());
        let first = link(false);
        let again = link(false);
        clients.lock().unwrap().insert(1, again.clone());
        assert!(replace_if_waiting(&clients, 1, &first, waiting, || other_of(&first)).is_none());
        assert!(Arc::ptr_eq(&clients.lock().unwrap()[&1], &again));
        // The other type finds no device: the first stays.
        let clients = Mutex::new(HashMap::new());
        let first = link(false);
        clients.lock().unwrap().insert(1, first.clone());
        assert!(replace_if_waiting(&clients, 1, &first, waiting, || None).is_none());
        assert!(Arc::ptr_eq(&clients.lock().unwrap()[&1], &first));
    }

    use crate::sdp::uuid32;
    use crate::sockets::tests::fake::{Radio, echo};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    const SCALE: u64 = 0x0011_22aa_bbcc;
    const APP: u32 = 10_100;

    fn service(radio: &Radio) -> (Arc<Service>, Receiver<Event>) {
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let parts = Parts {
            classic: Arc::new(radio.clone()),
            keep: Arc::new(|_, _| Ok((1, Box::new(())))),
            failed: Arc::new(|_| {}),
        };
        let s = Service::new(parts, move |b| {
            let _ = tx.lock().unwrap().send(Event::decode(&b).unwrap());
        });
        (s, rx)
    }

    fn ask(s: &Arc<Service>, q: Request) -> Response {
        let give = |p: &andruna_seqpacket::SeqPacket| {
            // SAFETY: the current process's pseudo handle, not closed.
            let me = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
            p.duplicate_into(me.0, false).map(|h| h as u64)
        };
        Response::decode(&q, &s.handle(APP, &q.encode(), &give)).unwrap()
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn the_state_is_read_each_time() {
        let (s, _rx) = service(&Radio::turned_on_later());
        for want in [wire::OFF, wire::ON, wire::ON] {
            let Response::Info { state, .. } = ask(&s, Request::Info) else {
                panic!("no state");
            };
            assert_eq!(state, want);
        }
    }

    #[test]
    fn discovery_tells_of_devices_and_of_its_end() {
        for n in 0..3u64 {
            let r = Radio::on();
            for d in 0..n {
                r.device(SCALE + d, "Scale", 0x1f00, false, 0);
            }
            let (s, rx) = service(&r);
            assert_eq!(
                ask(&s, Request::Discovery { on: true }),
                Response::Status(0)
            );
            for d in 0..n {
                let Event::Found { address, rssi, .. } = rx.recv_timeout(WAIT).unwrap() else {
                    panic!("no device");
                };
                assert_eq!((address, rssi), (SCALE + d, -55));
            }
            assert_eq!(rx.recv_timeout(WAIT).unwrap(), Event::DiscoveryDone);
        }
    }

    #[test]
    fn a_discovery_that_was_stopped_or_replaced_is_silent() {
        let r = Radio::on();
        let (s, rx) = service(&r);
        for on in [true, false, true] {
            ask(&s, Request::Discovery { on });
        }
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Event::DiscoveryDone);
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "once");
        ask(&s, Request::Discovery { on: true });
        s.reset();
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn pairing_asks_about_one_device_at_a_time() {
        let r = Radio::on();
        r.device(SCALE, "Scale", 0x1f00, false, 0);
        let (s, rx) = service(&r);
        for yes in [false, true] {
            r.accept_pairing(yes);
            let q = Request::Pair { address: SCALE };
            assert_eq!(ask(&s, q.clone()), Response::Status(0));
            assert_eq!(ask(&s, q), Response::Status(EBUSY));
            let bonded = Event::Bond {
                address: SCALE,
                bonded: yes,
            };
            assert_eq!(rx.recv_timeout(WAIT).unwrap(), bonded);
        }
        assert_eq!(r.asked(), [SCALE, SCALE]);
        let Response::Bonded(l) = ask(&s, Request::Bonded) else {
            panic!("no list");
        };
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn services_of_a_device_and_sockets() {
        let r = Radio::on();
        r.device(SCALE, "Scale", 0x1f00, true, 0);
        r.service(SCALE, uuid32(0x1101), 5, echo);
        let (s, rx) = service(&r);
        let uuids = |address, fresh| Request::Uuids { address, fresh };
        let one = vec![uuid32(0x1101)];
        assert_eq!(ask(&s, uuids(SCALE, false)), Response::Uuids(one.clone()));
        assert_eq!(ask(&s, uuids(1, false)), Response::Uuids(vec![]));
        assert_eq!(ask(&s, uuids(SCALE, true)), Response::Status(0));
        let answered = Event::Uuids {
            address: SCALE,
            uuids: one,
        };
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), answered);
        let connect = |service, channel| Request::SocketConnect {
            address: SCALE,
            service,
            channel,
            secure: true,
        };
        // Neither, both, and no channel of RFCOMM.
        for (u, c) in [(0, 0), (uuid32(0x1101), 5), (0, 31)] {
            assert_eq!(ask(&s, connect(u, c)), Response::Status(EINVAL));
        }
        let listen = |channel| Request::SocketListen {
            service: 0,
            channel,
            secure: true,
            name: String::new(),
        };
        assert_eq!(ask(&s, listen(31)), Response::Status(EINVAL));
        for q in [connect(uuid32(0x1101), 0), connect(0, 5), listen(0)] {
            let Response::Socket(h) = ask(&s, q) else {
                panic!("no socket");
            };
            // SAFETY: duplicated for this test, which owns it.
            let h = unsafe {
                std::os::windows::io::FromRawHandle::from_raw_handle(h as usize as *mut _)
            };
            let p = andruna_seqpacket::SeqPacket::from_handle(h).unwrap();
            assert_ne!(p.recv(Some(WAIT)).unwrap()[..5], [0; 5]);
        }
        r.switch(false);
        assert_eq!(ask(&s, listen(0)), Response::Status(ENETDOWN));
    }
}
