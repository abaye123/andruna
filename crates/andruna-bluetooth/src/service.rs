//! sysd's Bluetooth service (ADR 0135): answers the system server's
//! [`wire::Request`]s on the radio and sends [`wire::Event`]s.
//!
//! One LE scan runs while the system server has any scanner (it filters
//! and dispatches the advertisements to apps); GATT connections are the
//! system server's, numbered by it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Devices::Bluetooth::BluetoothAdapter;
use windows::Devices::Radios::{Radio, RadioState};
use windows::Foundation::TypedEventHandler;

use crate::gatt::{self, Client};
use crate::wire::{
    self, BondedDevice, Event, Request, Response, WireCharacteristic, WireDescriptor, WireService,
};
use crate::{Scanner, adapter, bonded};

const ENODEV: i32 = -19;
const ENOTCONN: i32 = -107;
const EIO: i32 = -5;
const EINVAL: i32 = -22;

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

pub struct Service {
    sink: Sink,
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
    pub fn new(sink: impl Fn(Vec<u8>) + Send + Sync + 'static) -> Arc<Service> {
        Arc::new(Service {
            sink: Arc::new(sink),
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

    /// Answers one request (its bytes); the response's bytes.
    pub fn handle(self: &Arc<Self>, request: &[u8]) -> Vec<u8> {
        let Ok(q) = Request::decode(request) else {
            return Response::Status(EINVAL).encode();
        };
        self.answer(q).encode()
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

    fn answer(self: &Arc<Self>, q: Request) -> Response {
        match q {
            Request::Info => match adapter() {
                Ok(Some(a)) => {
                    self.watch_radio();
                    Response::Info {
                        state: if a.on { wire::ON } else { wire::OFF },
                        low_energy: a.low_energy,
                        classic: a.classic,
                        max_advertisement_len: a.max_advertisement_len,
                        name: local_name(),
                    }
                }
                Ok(None) => Response::Info {
                    state: wire::ABSENT,
                    low_energy: false,
                    classic: false,
                    max_advertisement_len: 0,
                    name: String::new(),
                },
                Err(_) => Response::Status(EIO),
            },
            Request::Bonded => match bonded() {
                Ok(list) => Response::Bonded(
                    list.into_iter()
                        .map(|b| BondedDevice {
                            address: b.address,
                            name: b.name,
                            low_energy: b.low_energy,
                            class_of_device: b.class_of_device,
                            connected: b.connected,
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
}
