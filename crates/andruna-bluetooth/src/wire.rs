//! The Bluetooth messages between the system server and sysd (ADR 0135),
//! carried as bytes by the broker channel (`Call::Bluetooth`,
//! `Reply::Bluetooth`, `Notice::Bluetooth`), as the keystore's are. The
//! system server's codec is `java/services/.../BluetoothWire.java`;
//! `tests/golden/v1-bluetooth.txt` holds the same messages for both.
//!
//! Little endian; a string is `u16` length and UTF-8, bytes are `u32`
//! length and data. A request is its op (`u8`) and fields; a response is
//! `status: i32` (0, or a negative errno: `-ENODEV` without an adapter,
//! `-ENOTCONN` for a connection that is gone, `-EIO` for a failure of
//! Windows), then the op's fields when the status is 0.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// [`Response::Info`].
    Info,
    /// [`Response::Bonded`].
    Bonded,
    /// LE scanning for the system server's scanners: on while any runs.
    Scan {
        on: bool,
    },
    /// Connects connection `conn` (the system server's number) to an LE
    /// device; [`Event::Connection`] follows.
    Connect {
        conn: u32,
        address: u64,
        random: bool,
    },
    Disconnect {
        conn: u32,
    },
    /// [`Response::Services`].
    Discover {
        conn: u32,
    },
    /// [`Response::Read`].
    Read {
        conn: u32,
        handle: u16,
    },
    /// [`Response::Write`].
    Write {
        conn: u32,
        handle: u16,
        with_response: bool,
        value: Vec<u8>,
    },
    /// [`Response::Mtu`].
    Mtu {
        conn: u32,
    },
    /// Classic discovery (ADR 0268): [`Event::Found`] for each device, then
    /// [`Event::DiscoveryDone`]. Nothing follows `on: false`.
    Discovery {
        on: bool,
    },
    /// Pairs with a device; Windows asks the user. [`Event::Bond`] follows.
    /// `-EBUSY` while another waits.
    Pair {
        address: u64,
    },
    /// The services of a device: [`Response::Uuids`] with what Windows
    /// knows, or, `fresh`, the device is asked and [`Event::Uuids`] follows.
    Uuids {
        address: u64,
        fresh: bool,
    },
    /// An RFCOMM socket for the caller: [`Response::Socket`]. `service` or
    /// `channel` is 0.
    SocketConnect {
        address: u64,
        service: u128,
        channel: u8,
        secure: bool,
    },
    /// One that waits for connections. Both may be 0: any channel, and no
    /// service record.
    SocketListen {
        service: u128,
        channel: u8,
        secure: bool,
        name: String,
    },
}

/// The adapter's state.
pub const ABSENT: u8 = 0;
pub const OFF: u8 = 1;
pub const ON: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BondedDevice {
    pub address: u64,
    pub name: String,
    pub low_energy: bool,
    pub class_of_device: u32,
    pub connected: bool,
    /// [`crate::Bonded::audio`].
    pub audio: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireDescriptor {
    pub uuid: String,
    pub handle: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireCharacteristic {
    pub uuid: String,
    pub handle: u16,
    pub properties: u8,
    pub descriptors: Vec<WireDescriptor>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireService {
    pub uuid: String,
    pub handle: u16,
    pub characteristics: Vec<WireCharacteristic>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    /// A failure (`status` < 0), or success without fields.
    Status(i32),
    Info {
        state: u8,
        low_energy: bool,
        classic: bool,
        max_advertisement_len: u32,
        name: String,
    },
    Bonded(Vec<BondedDevice>),
    Services(Vec<WireService>),
    /// The GATT status and the value.
    Read {
        gatt_status: i32,
        value: Vec<u8>,
    },
    Write {
        gatt_status: i32,
    },
    Mtu(u16),
    Uuids(Vec<u128>),
    /// The app's end of the socket's pipe, a handle of the system server.
    Socket(u64),
}

/// sysd's events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Advertisement {
        address: u64,
        random: bool,
        rssi: i16,
        /// `i16::MIN` when the device did not say.
        tx_power: i16,
        connectable: bool,
        record: Vec<u8>,
    },
    Connection {
        conn: u32,
        connected: bool,
    },
    Value {
        conn: u32,
        handle: u16,
        value: Vec<u8>,
    },
    Adapter {
        state: u8,
    },
    /// Classic discovery heard a device.
    Found {
        address: u64,
        name: String,
        class_of_device: u32,
        /// `i16::MIN` when Windows did not say.
        rssi: i16,
    },
    DiscoveryDone,
    /// How a [`Request::Pair`] ended.
    Bond {
        address: u64,
        bonded: bool,
    },
    /// What a device answered; empty when it did not.
    Uuids {
        address: u64,
        uuids: Vec<u128>,
    },
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn bool(&mut self, v: bool) -> &mut Self {
        self.u8(u8::from(v))
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn uuid(&mut self, v: u128) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn uuids(&mut self, l: &[u128]) -> &mut Self {
        self.u32(l.len() as u32);
        for u in l {
            self.uuid(*u);
        }
        self
    }
    fn str(&mut self, s: &str) -> &mut Self {
        let mut n = s.len().min(u16::MAX as usize);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.u16(n as u16);
        self.0.extend_from_slice(&s.as_bytes()[..n]);
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        self
    }
}

/// A malformed message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

struct R<'a>(&'a [u8]);

impl R<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Malformed> {
        if self.0.len() < n {
            return Err(Malformed);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, Malformed> {
        Ok(self.u8()? != 0)
    }
    fn u16(&mut self) -> Result<u16, Malformed> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, Malformed> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64, Malformed> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
    fn uuid(&mut self) -> Result<u128, Malformed> {
        let mut a = [0u8; 16];
        a.copy_from_slice(self.take(16)?);
        Ok(u128::from_be_bytes(a))
    }
    fn uuids(&mut self) -> Result<Vec<u128>, Malformed> {
        let n = self.count(16)?;
        (0..n).map(|_| self.uuid()).collect()
    }
    fn str(&mut self) -> Result<String, Malformed> {
        let n = self.u16()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| Malformed)
    }
    fn bytes(&mut self) -> Result<Vec<u8>, Malformed> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn count(&mut self, min: usize) -> Result<usize, Malformed> {
        let n = self.u32()? as usize;
        if n > self.0.len() / min.max(1) {
            return Err(Malformed);
        }
        Ok(n)
    }
    fn end(&self) -> Result<(), Malformed> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Malformed)
        }
    }
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Self::Info => w.u8(1),
            Self::Bonded => w.u8(2),
            Self::Scan { on } => w.u8(3).bool(*on),
            Self::Connect {
                conn,
                address,
                random,
            } => w.u8(4).u32(*conn).u64(*address).bool(*random),
            Self::Disconnect { conn } => w.u8(5).u32(*conn),
            Self::Discover { conn } => w.u8(6).u32(*conn),
            Self::Read { conn, handle } => w.u8(7).u32(*conn).u16(*handle),
            Self::Write {
                conn,
                handle,
                with_response,
                value,
            } => w
                .u8(8)
                .u32(*conn)
                .u16(*handle)
                .bool(*with_response)
                .bytes(value),
            Self::Mtu { conn } => w.u8(9).u32(*conn),
            Self::Discovery { on } => w.u8(10).bool(*on),
            Self::Pair { address } => w.u8(11).u64(*address),
            Self::Uuids { address, fresh } => w.u8(12).u64(*address).bool(*fresh),
            Self::SocketConnect {
                address,
                service,
                channel,
                secure,
            } => w
                .u8(13)
                .u64(*address)
                .uuid(*service)
                .u8(*channel)
                .bool(*secure),
            Self::SocketListen {
                service,
                channel,
                secure,
                name,
            } => w.u8(14).uuid(*service).u8(*channel).bool(*secure).str(name),
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Request, Malformed> {
        let mut r = R(b);
        let q = match r.u8()? {
            1 => Self::Info,
            2 => Self::Bonded,
            3 => Self::Scan { on: r.bool()? },
            4 => Self::Connect {
                conn: r.u32()?,
                address: r.u64()?,
                random: r.bool()?,
            },
            5 => Self::Disconnect { conn: r.u32()? },
            6 => Self::Discover { conn: r.u32()? },
            7 => Self::Read {
                conn: r.u32()?,
                handle: r.u16()?,
            },
            8 => Self::Write {
                conn: r.u32()?,
                handle: r.u16()?,
                with_response: r.bool()?,
                value: r.bytes()?,
            },
            9 => Self::Mtu { conn: r.u32()? },
            10 => Self::Discovery { on: r.bool()? },
            11 => Self::Pair { address: r.u64()? },
            12 => Self::Uuids {
                address: r.u64()?,
                fresh: r.bool()?,
            },
            13 => Self::SocketConnect {
                address: r.u64()?,
                service: r.uuid()?,
                channel: r.u8()?,
                secure: r.bool()?,
            },
            14 => Self::SocketListen {
                service: r.uuid()?,
                channel: r.u8()?,
                secure: r.bool()?,
                name: r.str()?,
            },
            _ => return Err(Malformed),
        };
        r.end()?;
        Ok(q)
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Self::Status(s) => {
                w.u32(*s as u32);
            }
            Self::Info {
                state,
                low_energy,
                classic,
                max_advertisement_len,
                name,
            } => {
                w.u32(0)
                    .u8(*state)
                    .bool(*low_energy)
                    .bool(*classic)
                    .u32(*max_advertisement_len)
                    .str(name);
            }
            Self::Bonded(list) => {
                w.u32(0).u32(list.len() as u32);
                for d in list {
                    w.u64(d.address)
                        .str(&d.name)
                        .bool(d.low_energy)
                        .u32(d.class_of_device)
                        .bool(d.connected)
                        .u8(d.audio);
                }
            }
            Self::Services(list) => {
                w.u32(0).u32(list.len() as u32);
                for s in list {
                    w.str(&s.uuid)
                        .u16(s.handle)
                        .u32(s.characteristics.len() as u32);
                    for c in &s.characteristics {
                        w.str(&c.uuid)
                            .u16(c.handle)
                            .u8(c.properties)
                            .u32(c.descriptors.len() as u32);
                        for d in &c.descriptors {
                            w.str(&d.uuid).u16(d.handle);
                        }
                    }
                }
            }
            Self::Read { gatt_status, value } => {
                w.u32(0).u32(*gatt_status as u32).bytes(value);
            }
            Self::Write { gatt_status } => {
                w.u32(0).u32(*gatt_status as u32);
            }
            Self::Mtu(m) => {
                w.u32(0).u16(*m);
            }
            Self::Uuids(l) => {
                w.u32(0).uuids(l);
            }
            Self::Socket(h) => {
                w.u32(0).u64(*h);
            }
        }
        w.0
    }

    /// Decodes the response to `request`.
    pub fn decode(request: &Request, b: &[u8]) -> Result<Response, Malformed> {
        let mut r = R(b);
        let status = r.u32()? as i32;
        if status != 0 {
            r.end()?;
            return Ok(Self::Status(status));
        }
        let v = match request {
            Request::Info => Self::Info {
                state: r.u8()?,
                low_energy: r.bool()?,
                classic: r.bool()?,
                max_advertisement_len: r.u32()?,
                name: r.str()?,
            },
            Request::Bonded => {
                let n = r.count(17)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    v.push(BondedDevice {
                        address: r.u64()?,
                        name: r.str()?,
                        low_energy: r.bool()?,
                        class_of_device: r.u32()?,
                        connected: r.bool()?,
                        audio: r.u8()?,
                    });
                }
                Self::Bonded(v)
            }
            Request::Discover { .. } => {
                let n = r.count(8)?;
                let mut v = Vec::with_capacity(n);
                for _ in 0..n {
                    let uuid = r.str()?;
                    let handle = r.u16()?;
                    let nc = r.count(9)?;
                    let mut cs = Vec::with_capacity(nc);
                    for _ in 0..nc {
                        let uuid = r.str()?;
                        let handle = r.u16()?;
                        let properties = r.u8()?;
                        let nd = r.count(4)?;
                        let mut ds = Vec::with_capacity(nd);
                        for _ in 0..nd {
                            ds.push(WireDescriptor {
                                uuid: r.str()?,
                                handle: r.u16()?,
                            });
                        }
                        cs.push(WireCharacteristic {
                            uuid,
                            handle,
                            properties,
                            descriptors: ds,
                        });
                    }
                    v.push(WireService {
                        uuid,
                        handle,
                        characteristics: cs,
                    });
                }
                Self::Services(v)
            }
            Request::Read { .. } => Self::Read {
                gatt_status: r.u32()? as i32,
                value: r.bytes()?,
            },
            Request::Write { .. } => Self::Write {
                gatt_status: r.u32()? as i32,
            },
            Request::Mtu { .. } => Self::Mtu(r.u16()?),
            Request::Uuids { fresh: false, .. } => Self::Uuids(r.uuids()?),
            Request::SocketConnect { .. } | Request::SocketListen { .. } => Self::Socket(r.u64()?),
            _ => Self::Status(0),
        };
        r.end()?;
        Ok(v)
    }
}

impl Event {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Self::Advertisement {
                address,
                random,
                rssi,
                tx_power,
                connectable,
                record,
            } => w
                .u8(1)
                .u64(*address)
                .bool(*random)
                .u16(*rssi as u16)
                .u16(*tx_power as u16)
                .bool(*connectable)
                .bytes(record),
            Self::Connection { conn, connected } => w.u8(2).u32(*conn).bool(*connected),
            Self::Value {
                conn,
                handle,
                value,
            } => w.u8(3).u32(*conn).u16(*handle).bytes(value),
            Self::Adapter { state } => w.u8(4).u8(*state),
            Self::Found {
                address,
                name,
                class_of_device,
                rssi,
            } => w
                .u8(5)
                .u64(*address)
                .str(name)
                .u32(*class_of_device)
                .u16(*rssi as u16),
            Self::DiscoveryDone => w.u8(6),
            Self::Bond { address, bonded } => w.u8(7).u64(*address).bool(*bonded),
            Self::Uuids { address, uuids } => w.u8(8).u64(*address).uuids(uuids),
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Event, Malformed> {
        let mut r = R(b);
        let e = match r.u8()? {
            1 => Self::Advertisement {
                address: r.u64()?,
                random: r.bool()?,
                rssi: r.u16()? as i16,
                tx_power: r.u16()? as i16,
                connectable: r.bool()?,
                record: r.bytes()?,
            },
            2 => Self::Connection {
                conn: r.u32()?,
                connected: r.bool()?,
            },
            3 => Self::Value {
                conn: r.u32()?,
                handle: r.u16()?,
                value: r.bytes()?,
            },
            4 => Self::Adapter { state: r.u8()? },
            5 => Self::Found {
                address: r.u64()?,
                name: r.str()?,
                class_of_device: r.u32()?,
                rssi: r.u16()? as i16,
            },
            6 => Self::DiscoveryDone,
            7 => Self::Bond {
                address: r.u64()?,
                bonded: r.bool()?,
            },
            8 => Self::Uuids {
                address: r.u64()?,
                uuids: r.uuids()?,
            },
            _ => return Err(Malformed),
        };
        r.end()?;
        Ok(e)
    }
}

/// The messages of `tests/golden/v1-bluetooth.txt`: (name, bytes).
pub fn golden() -> Vec<(&'static str, Vec<u8>)> {
    let services = vec![WireService {
        uuid: "0000180f-0000-1000-8000-00805f9b34fb".into(),
        handle: 12,
        characteristics: vec![WireCharacteristic {
            uuid: "00002a19-0000-1000-8000-00805f9b34fb".into(),
            handle: 13,
            properties: 0x12,
            descriptors: vec![WireDescriptor {
                uuid: "00002902-0000-1000-8000-00805f9b34fb".into(),
                handle: 15,
            }],
        }],
    }];
    vec![
        ("request.info", Request::Info.encode()),
        ("request.bonded", Request::Bonded.encode()),
        ("request.scan", Request::Scan { on: true }.encode()),
        (
            "request.connect",
            Request::Connect {
                conn: 7,
                address: 0xccc0_f25d_dc73,
                random: true,
            }
            .encode(),
        ),
        (
            "request.disconnect",
            Request::Disconnect { conn: 7 }.encode(),
        ),
        ("request.discover", Request::Discover { conn: 7 }.encode()),
        (
            "request.read",
            Request::Read {
                conn: 7,
                handle: 13,
            }
            .encode(),
        ),
        (
            "request.write",
            Request::Write {
                conn: 7,
                handle: 15,
                with_response: true,
                value: vec![1, 0],
            }
            .encode(),
        ),
        ("request.mtu", Request::Mtu { conn: 7 }.encode()),
        ("response.status", Response::Status(-19).encode()),
        (
            "response.info",
            Response::Info {
                state: ON,
                low_energy: true,
                classic: true,
                max_advertisement_len: 200,
                name: "\u{5de}\u{5d7}\u{5e9}\u{5d1} PC".into(),
            }
            .encode(),
        ),
        (
            "response.bonded",
            Response::Bonded(vec![BondedDevice {
                address: 0x4045_da41_2088,
                name: "MEGA 2".into(),
                low_energy: false,
                class_of_device: 0x1d0108,
                connected: true,
                audio: 7,
            }])
            .encode(),
        ),
        ("response.services", Response::Services(services).encode()),
        (
            "response.read",
            Response::Read {
                gatt_status: 0,
                value: vec![0x5a],
            }
            .encode(),
        ),
        (
            "response.write",
            Response::Write { gatt_status: 3 }.encode(),
        ),
        ("response.mtu", Response::Mtu(247).encode()),
        (
            "event.advertisement",
            Event::Advertisement {
                address: 0xfce2_5200_6640,
                random: true,
                rssi: -88,
                tx_power: i16::MIN,
                connectable: true,
                record: vec![2, 1, 6, 3, 9, b'M', b'x'],
            }
            .encode(),
        ),
        (
            "event.connection",
            Event::Connection {
                conn: 7,
                connected: true,
            }
            .encode(),
        ),
        (
            "event.value",
            Event::Value {
                conn: 7,
                handle: 13,
                value: vec![0x59],
            }
            .encode(),
        ),
        ("event.adapter", Event::Adapter { state: OFF }.encode()),
        (
            "request.discovery",
            Request::Discovery { on: true }.encode(),
        ),
        (
            "request.pair",
            Request::Pair {
                address: 0x4045_da41_2088,
            }
            .encode(),
        ),
        (
            "request.uuids",
            Request::Uuids {
                address: 0x4045_da41_2088,
                fresh: true,
            }
            .encode(),
        ),
        (
            "request.socket_connect",
            Request::SocketConnect {
                address: 0x4045_da41_2088,
                service: crate::sdp::uuid32(0x1101),
                channel: 0,
                secure: true,
            }
            .encode(),
        ),
        (
            "request.socket_listen",
            Request::SocketListen {
                service: crate::sdp::uuid32(0x1101),
                channel: 0,
                secure: false,
                name: "Chat \u{5e9}".into(),
            }
            .encode(),
        ),
        (
            "response.uuids",
            Response::Uuids(vec![crate::sdp::uuid32(0x1101), crate::sdp::uuid32(0x110b)]).encode(),
        ),
        ("response.socket", Response::Socket(0x1a4).encode()),
        (
            "event.found",
            Event::Found {
                address: 0x4045_da41_2088,
                name: "Scale \u{5de}".into(),
                class_of_device: 0x1f00,
                rssi: -61,
            }
            .encode(),
        ),
        ("event.discovery_done", Event::DiscoveryDone.encode()),
        (
            "event.bond",
            Event::Bond {
                address: 0x4045_da41_2088,
                bonded: true,
            }
            .encode(),
        ),
        (
            "event.uuids",
            Event::Uuids {
                address: 0x4045_da41_2088,
                uuids: vec![crate::sdp::uuid32(0x1101)],
            }
            .encode(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let reqs = [
            Request::Info,
            Request::Bonded,
            Request::Scan { on: false },
            Request::Connect {
                conn: 1,
                address: 0x11_2233_4455,
                random: false,
            },
            Request::Disconnect { conn: 1 },
            Request::Discover { conn: 2 },
            Request::Read { conn: 2, handle: 9 },
            Request::Write {
                conn: 2,
                handle: 9,
                with_response: false,
                value: vec![1, 2, 3],
            },
            Request::Mtu { conn: 3 },
            Request::Discovery { on: false },
            Request::Pair { address: 1 },
            Request::Uuids {
                address: 1,
                fresh: false,
            },
            Request::SocketConnect {
                address: 1,
                service: 0,
                channel: 30,
                secure: false,
            },
            Request::SocketListen {
                service: 2,
                channel: 0,
                secure: true,
                name: String::new(),
            },
        ];
        for q in reqs {
            assert_eq!(Request::decode(&q.encode()), Ok(q));
        }
        for (name, b) in golden() {
            if name.starts_with("event.") {
                assert_eq!(Event::decode(&b).unwrap().encode(), b, "{name}");
            }
        }
        let d = Request::Discover { conn: 7 };
        let (_, b) = golden()
            .into_iter()
            .find(|(n, _)| *n == "response.services")
            .unwrap();
        assert_eq!(Response::decode(&d, &b).unwrap().encode(), b);
        assert_eq!(
            Response::decode(&d, &Response::Status(-19).encode()),
            Ok(Response::Status(-19))
        );
        assert_eq!(Request::decode(&[8, 1]), Err(Malformed));
        assert_eq!(Event::decode(&[9]), Err(Malformed));
    }
}
