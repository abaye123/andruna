//! The messages between the system server's Wi-Fi services and sysd's
//! (ADR 0267), carried in the broker channel's `Wifi` call, reply and
//! notice. The system server's Java codec (`WifiWire.java`) is tested
//! against the same bytes: `tests/golden/v1-wifi.txt` holds them.
//!
//! Little endian; a string is `u16` length and UTF-8, bytes are `u16`
//! length and data, a list is a `u16` count and its items. A request is its
//! op (`u8`) and fields; a response is `status: i32` (0, or a negative
//! errno), then the op's fields when the status is 0. Ids are the system
//! server's.

use crate::Passphrase;

pub const OP_STATE: u8 = 1;
pub const OP_CONNECTION: u8 = 2;
pub const OP_SCAN: u8 = 3;
pub const OP_RESULTS: u8 = 4;
pub const OP_JOIN: u8 = 5;
pub const OP_LEAVE: u8 = 6;

pub const EV_JOINED: u8 = 1;
pub const EV_UNAVAILABLE: u8 = 2;
pub const EV_LOST: u8 = 3;
pub const EV_SCANNED: u8 = 4;
pub const EV_CHANGED: u8 = 5;

pub const ABSENT: u8 = 0;
pub const OFF: u8 = 1;
pub const ON: u8 = 2;

pub const OPEN: u8 = 0;
pub const OWE: u8 = 1;
pub const WPA2: u8 = 2;
pub const WPA3: u8 = 3;
/// Another security (accounts, WEP), or not known.
pub const OTHER: u8 = 255;

const HIDDEN: u8 = 1;
const SHARED: u8 = 2;
const ONLY_IDLE: u8 = 4;

pub const EIO: i32 = 5;
/// Too many scans (Android's throttle).
pub const EAGAIN: i32 = 11;
/// Windows' location consent is missing.
pub const EACCES: i32 = 13;
pub const EBUSY: i32 = 16;
pub const ENODEV: i32 = 19;
pub const EINVAL: i32 = 22;
/// The radio is off.
pub const ENETDOWN: i32 = 100;

/// Why a network was not joined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reason {
    NoWifi = 1,
    Denied = 2,
    NotFound = 3,
    Invalid = 4,
    Refused = 5,
    Withdrawn = 6,
    Failed = 7,
    NoWayBack = 8,
    NotSafe = 9,
}

impl Reason {
    fn of(v: u8) -> Option<Self> {
        use Reason::*;
        [
            NoWifi, Denied, NotFound, Invalid, Refused, Withdrawn, Failed, NoWayBack, NotSafe,
        ]
        .into_iter()
        .find(|r| *r as u8 == v)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    State,
    Connection,
    Scan,
    Results,
    Join {
        id: u32,
        hidden: bool,
        shared: bool,
        only_idle: bool,
        /// [`OPEN`], [`OWE`], [`WPA2`] or [`WPA3`].
        security: u8,
        key: Passphrase,
        /// Names, with the access points that may be used (none: any).
        networks: Vec<(Vec<u8>, Vec<[u8; 6]>)>,
    },
    Leave {
        id: u32,
    },
}

/// The network the adapter is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Current {
    /// The [`Request::Join`] it comes from; 0 for the PC's own network.
    pub joined: u32,
    pub ssid: Vec<u8>,
    pub bssid: [u8; 6],
    pub rssi: i32,
    /// 0 when not known.
    pub frequency_mhz: u32,
    pub rx_kbps: u32,
    pub tx_kbps: u32,
    pub security: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heard {
    pub ssid: Vec<u8>,
    pub bssid: [u8; 6],
    pub rssi: i32,
    pub frequency_mhz: u32,
    pub age_ms: u32,
    pub capabilities: String,
    /// The information elements as they were received.
    pub elements: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    Status(i32),
    State(u8),
    Connection(Option<Current>),
    Results(Vec<Heard>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The PC is on the network of join `id`.
    Joined {
        id: u32,
    },
    Unavailable {
        id: u32,
        reason: Reason,
    },
    /// The network of join `id` ended without a [`Request::Leave`].
    Lost {
        id: u32,
    },
    Scanned {
        ok: bool,
    },
    /// The adapter connected, disconnected, came or went.
    Changed,
}

/// Why bytes could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Malformed;

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    /// Longer ones are cut; none that is sent is.
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        let b = &b[..b.len().min(usize::from(u16::MAX))];
        self.u16(b.len() as u16);
        self.0.extend_from_slice(b);
        self
    }
    fn mac(&mut self, b: &[u8; 6]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Malformed> {
        let (a, b) = self.0.split_at_checked(n).ok_or(Malformed)?;
        self.0 = b;
        Ok(a)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], Malformed> {
        self.take(N)?.try_into().map_err(|_| Malformed)
    }
    fn u8(&mut self) -> Result<u8, Malformed> {
        Ok(self.array::<1>()?[0])
    }
    fn bool(&mut self) -> Result<bool, Malformed> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Malformed),
        }
    }
    fn u16(&mut self) -> Result<u16, Malformed> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32, Malformed> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn i32(&mut self) -> Result<i32, Malformed> {
        Ok(i32::from_le_bytes(self.array()?))
    }
    fn bytes(&mut self) -> Result<Vec<u8>, Malformed> {
        let n = self.u16()?;
        Ok(self.take(usize::from(n))?.to_vec())
    }
    fn str(&mut self) -> Result<String, Malformed> {
        String::from_utf8(self.bytes()?).map_err(|_| Malformed)
    }
    fn list<T>(
        &mut self,
        mut item: impl FnMut(&mut Self) -> Result<T, Malformed>,
    ) -> Result<Vec<T>, Malformed> {
        // Grows with what is there, not with the count.
        let n = self.u16()?;
        (0..n).map(|_| item(self)).collect()
    }
    fn end<T>(self, v: T) -> Result<T, Malformed> {
        if self.0.is_empty() {
            Ok(v)
        } else {
            Err(Malformed)
        }
    }
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(256));
        match self {
            Self::State => w.u8(OP_STATE),
            Self::Connection => w.u8(OP_CONNECTION),
            Self::Scan => w.u8(OP_SCAN),
            Self::Results => w.u8(OP_RESULTS),
            Self::Leave { id } => w.u8(OP_LEAVE).u32(*id),
            Self::Join {
                id,
                hidden,
                shared,
                only_idle,
                security,
                key,
                networks,
            } => {
                let flags = if *hidden { HIDDEN } else { 0 }
                    | if *shared { SHARED } else { 0 }
                    | if *only_idle { ONLY_IDLE } else { 0 };
                w.u8(OP_JOIN).u32(*id).u8(flags).u8(*security);
                w.bytes(key.expose().as_bytes()).u16(networks.len() as u16);
                for (ssid, bssids) in networks {
                    w.bytes(ssid).u16(bssids.len() as u16);
                    for b in bssids {
                        w.mac(b);
                    }
                }
                &mut w
            }
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let q = match r.u8()? {
            OP_STATE => Self::State,
            OP_CONNECTION => Self::Connection,
            OP_SCAN => Self::Scan,
            OP_RESULTS => Self::Results,
            OP_JOIN => {
                let id = r.u32()?;
                let flags = r.u8()?;
                if flags & !(HIDDEN | SHARED | ONLY_IDLE) != 0 {
                    return Err(Malformed);
                }
                Self::Join {
                    id,
                    hidden: flags & HIDDEN != 0,
                    shared: flags & SHARED != 0,
                    only_idle: flags & ONLY_IDLE != 0,
                    security: r.u8()?,
                    key: Passphrase::new(r.str()?),
                    networks: r.list(|r| Ok((r.bytes()?, r.list(|r| r.array())?)))?,
                }
            }
            OP_LEAVE => Self::Leave { id: r.u32()? },
            _ => return Err(Malformed),
        };
        r.end(q)
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match self {
            Self::Status(s) => {
                w.i32(*s);
            }
            Self::State(s) => {
                w.i32(0).u8(*s);
            }
            Self::Connection(None) => {
                w.i32(0).u8(0);
            }
            Self::Connection(Some(c)) => {
                w.i32(0).u8(1).u32(c.joined).bytes(&c.ssid).mac(&c.bssid);
                w.i32(c.rssi)
                    .u32(c.frequency_mhz)
                    .u32(c.rx_kbps)
                    .u32(c.tx_kbps)
                    .u8(c.security);
            }
            Self::Results(l) => {
                w.i32(0).u16(l.len() as u16);
                for h in l {
                    w.bytes(&h.ssid)
                        .mac(&h.bssid)
                        .i32(h.rssi)
                        .u32(h.frequency_mhz)
                        .u32(h.age_ms)
                        .bytes(h.capabilities.as_bytes())
                        .bytes(&h.elements);
                }
            }
        }
        w.0
    }

    /// The response to a request with `op`.
    pub fn decode(op: u8, b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let status = r.i32()?;
        if status != 0 {
            return r.end(Self::Status(status));
        }
        let v = match op {
            OP_STATE => Self::State(r.u8()?),
            OP_CONNECTION => Self::Connection(if r.bool()? {
                Some(Current {
                    joined: r.u32()?,
                    ssid: r.bytes()?,
                    bssid: r.array()?,
                    rssi: r.i32()?,
                    frequency_mhz: r.u32()?,
                    rx_kbps: r.u32()?,
                    tx_kbps: r.u32()?,
                    security: r.u8()?,
                })
            } else {
                None
            }),
            OP_RESULTS => Self::Results(r.list(|r| {
                Ok(Heard {
                    ssid: r.bytes()?,
                    bssid: r.array()?,
                    rssi: r.i32()?,
                    frequency_mhz: r.u32()?,
                    age_ms: r.u32()?,
                    capabilities: r.str()?,
                    elements: r.bytes()?,
                })
            })?),
            _ => Self::Status(0),
        };
        r.end(v)
    }
}

impl Event {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match self {
            Self::Joined { id } => w.u8(EV_JOINED).u32(*id),
            Self::Unavailable { id, reason } => w.u8(EV_UNAVAILABLE).u32(*id).u8(*reason as u8),
            Self::Lost { id } => w.u8(EV_LOST).u32(*id),
            Self::Scanned { ok } => w.u8(EV_SCANNED).u8(u8::from(*ok)),
            Self::Changed => w.u8(EV_CHANGED),
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let e = match r.u8()? {
            EV_JOINED => Self::Joined { id: r.u32()? },
            EV_UNAVAILABLE => Self::Unavailable {
                id: r.u32()?,
                reason: Reason::of(r.u8()?).ok_or(Malformed)?,
            },
            EV_LOST => Self::Lost { id: r.u32()? },
            EV_SCANNED => Self::Scanned { ok: r.bool()? },
            EV_CHANGED => Self::Changed,
            _ => return Err(Malformed),
        };
        r.end(e)
    }
}

/// Messages of every kind, named, for the golden file.
pub fn golden() -> Vec<(&'static str, Vec<u8>)> {
    let heard = |ssid: &[u8], n: u8, capabilities: &str, elements: &[u8]| Heard {
        ssid: ssid.to_vec(),
        bssid: [2, 0, 0, 0, 0xab, n],
        rssi: -61,
        frequency_mhz: 5180,
        age_ms: 1200,
        capabilities: capabilities.into(),
        elements: elements.to_vec(),
    };
    vec![
        ("request.state", Request::State.encode()),
        ("request.connection", Request::Connection.encode()),
        ("request.scan", Request::Scan.encode()),
        ("request.results", Request::Results.encode()),
        (
            "request.join",
            Request::Join {
                id: 7,
                hidden: false,
                shared: false,
                only_idle: false,
                security: WPA2,
                key: Passphrase::new("p<ss word"),
                networks: vec![
                    ("\u{5de}\u{5e0}\u{5d5}\u{5e8}\u{5d4}".into(), vec![]),
                    (
                        b"Lamp-1".to_vec(),
                        vec![[2, 0, 0, 0, 0, 1], [2, 0, 0, 0, 0, 0xfe]],
                    ),
                ],
            }
            .encode(),
        ),
        (
            "request.join_hidden",
            Request::Join {
                id: 0xffff_fffe,
                hidden: true,
                shared: true,
                only_idle: true,
                security: OPEN,
                key: Passphrase::default(),
                networks: vec![(vec![0xff, 0], vec![])],
            }
            .encode(),
        ),
        ("request.leave", Request::Leave { id: 7 }.encode()),
        ("response.denied", Response::Status(-EACCES).encode()),
        ("response.done", Response::Status(0).encode()),
        ("response.state", Response::State(ON).encode()),
        (
            "response.connection_none",
            Response::Connection(None).encode(),
        ),
        (
            "response.connection",
            Response::Connection(Some(Current {
                joined: 7,
                ssid: b"Lamp-1".to_vec(),
                bssid: [2, 0, 0, 0, 0, 1],
                rssi: -55,
                frequency_mhz: 2412,
                rx_kbps: 72_200,
                tx_kbps: 65_000,
                security: WPA2,
            }))
            .encode(),
        ),
        ("response.results_none", Response::Results(vec![]).encode()),
        (
            "response.results",
            Response::Results(vec![
                heard(b"Lamp-1", 1, "[ESS]", &[]),
                heard(b"", 2, "[WPA2-PSK-CCMP][RSN-PSK-CCMP][ESS]", &[1, 1, 0x82]),
            ])
            .encode(),
        ),
        ("event.joined", Event::Joined { id: 7 }.encode()),
        (
            "event.unavailable",
            Event::Unavailable {
                id: 7,
                reason: Reason::Refused,
            }
            .encode(),
        ),
        ("event.lost", Event::Lost { id: 7 }.encode()),
        ("event.scanned", Event::Scanned { ok: true }.encode()),
        ("event.changed", Event::Changed.encode()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_reads_back_and_no_part_of_it_does() {
        for (name, b) in golden() {
            let again = |b: &[u8]| match name.split_once('.').unwrap() {
                ("request", _) => Request::decode(b).map(|q| q.encode()),
                ("event", _) => Event::decode(b).map(|e| e.encode()),
                (_, "state") => Response::decode(OP_STATE, b).map(|r| r.encode()),
                (_, "connection" | "connection_none") => {
                    Response::decode(OP_CONNECTION, b).map(|r| r.encode())
                }
                (_, "results" | "results_none") => {
                    Response::decode(OP_RESULTS, b).map(|r| r.encode())
                }
                _ => Response::decode(OP_SCAN, b).map(|r| r.encode()),
            };
            assert_eq!(again(&b), Ok(b.clone()), "{name}");
            for n in 0..b.len() {
                assert_eq!(again(&b[..n]), Err(Malformed), "{name} cut at {n}");
            }
            let longer: Vec<u8> = b.iter().copied().chain([0]).collect();
            assert_eq!(again(&longer), Err(Malformed), "{name} with more");
        }
    }

    #[test]
    fn counts_that_lie() {
        let mut b = vec![OP_JOIN, 1, 0, 0, 0, 0, OPEN, 0, 0];
        b.extend([0xff, 0xff]);
        assert_eq!(Request::decode(&b), Err(Malformed));
        assert_eq!(
            Response::decode(OP_RESULTS, &[0, 0, 0, 0, 0xff, 0xff]),
            Err(Malformed)
        );
    }
}
