//! The messages between the system server's NsdService and sysd's
//! service (ADR 0212), carried in the broker channel's `Nsd` call, reply
//! and notice. The system server's Java codec (`NsdWire.java`) is tested
//! against the same bytes: `tests/golden/v1-nsd.txt` holds them.
//!
//! Little endian; a string is `u16` length and UTF-8, bytes are `u32`
//! length and data. A request is its op (`u8`) and fields; a response is
//! `status: i32` (0, or a negative errno: `-EINVAL` for a type, name or
//! attribute that cannot be used, `-EBUSY` for an id in use, `-ETIMEDOUT`,
//! `-ECANCELED` for a resolve stopped by its owner, `-ENOSYS` without
//! Windows' DNS-SD API, `-EIO` for another failure of Windows), then the
//! op's fields when the status is 0. Ids are the system server's, one
//! space per kind (browse, resolve, registration).

use crate::records::{Address, ServiceInfo, Txt};

pub const OP_BROWSE: u8 = 1;
pub const OP_STOP_BROWSE: u8 = 2;
pub const OP_RESOLVE: u8 = 3;
pub const OP_STOP_RESOLVE: u8 = 4;
pub const OP_REGISTER: u8 = 5;
pub const OP_UNREGISTER: u8 = 6;

pub const EV_FOUND: u8 = 1;
pub const EV_LOST: u8 = 2;

/// The package may not use the local network (ADR 0247).
pub const EPERM: i32 = 1;
pub const EINVAL: i32 = 22;
pub const EBUSY: i32 = 16;
pub const ENOSYS: i32 = 38;
pub const EIO: i32 = 5;
pub const ETIMEDOUT: i32 = 110;
pub const ECANCELED: i32 = 125;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Starts browsing `service_type` (as the app gave it) on interface
    /// `iface` (0: all); [`Event::Found`] and [`Event::Lost`] follow.
    Browse {
        id: u32,
        service_type: String,
        iface: u32,
    },
    StopBrowse {
        id: u32,
    },
    /// Resolves instance `name` of `service_type`; answered with
    /// [`Response::Resolved`] when it resolves.
    Resolve {
        id: u32,
        name: String,
        service_type: String,
        iface: u32,
    },
    /// Ends the [`Request::Resolve`] with `id`, which then answers
    /// `-ECANCELED`.
    StopResolve {
        id: u32,
    },
    /// Advertises a service on Windows' mDNS responder; answered with
    /// [`Response::Registered`] and the name it got (Windows renames a
    /// name in use).
    Register {
        id: u32,
        name: String,
        service_type: String,
        port: u16,
        txt: Txt,
    },
    Unregister {
        id: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    /// A status alone: any failure, and success of the ops without fields.
    Status(i32),
    Resolved(ServiceInfo),
    Registered {
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Browse `id` found instance `name` of `service_type` (`_http._tcp`).
    Found {
        id: u32,
        name: String,
        service_type: String,
        iface: u32,
    },
    /// The instance said goodbye or its record expired.
    Lost {
        id: u32,
        name: String,
        service_type: String,
        iface: u32,
    },
}

/// Why bytes could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Malformed;

#[derive(Default)]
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
    fn str(&mut self, s: &str) -> &mut Self {
        // Longer strings are cut at a character boundary.
        let mut end = s.len().min(usize::from(u16::MAX));
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.u16(end as u16);
        self.0.extend_from_slice(&s.as_bytes()[..end]);
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        self
    }
    fn txt(&mut self, txt: &Txt) -> &mut Self {
        self.u32(txt.len() as u32);
        for (k, v) in txt {
            self.str(k);
            match v {
                Some(v) => self.u8(1).bytes(v),
                None => self.u8(0),
            };
        }
        self
    }
}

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
    fn u16(&mut self) -> Result<u16, Malformed> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().map_err(|_| Malformed)?,
        ))
    }
    fn u32(&mut self) -> Result<u32, Malformed> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| Malformed)?,
        ))
    }
    fn i32(&mut self) -> Result<i32, Malformed> {
        Ok(i32::from_le_bytes(
            self.take(4)?.try_into().map_err(|_| Malformed)?,
        ))
    }
    fn str(&mut self) -> Result<String, Malformed> {
        let n = usize::from(self.u16()?);
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| Malformed)
    }
    fn bytes(&mut self) -> Result<Vec<u8>, Malformed> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    /// A count of items of at least `min` bytes each, checked against
    /// what is left.
    fn count(&mut self, min: usize) -> Result<usize, Malformed> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min) > self.0.len() {
            return Err(Malformed);
        }
        Ok(n)
    }
    fn txt(&mut self) -> Result<Txt, Malformed> {
        let n = self.count(3)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let k = self.str()?;
            let v = match self.u8()? {
                0 => None,
                1 => Some(self.bytes()?),
                _ => return Err(Malformed),
            };
            out.push((k, v));
        }
        Ok(out)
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
            Self::Browse {
                id,
                service_type,
                iface,
            } => w.u8(OP_BROWSE).u32(*id).str(service_type).u32(*iface),
            Self::StopBrowse { id } => w.u8(OP_STOP_BROWSE).u32(*id),
            Self::Resolve {
                id,
                name,
                service_type,
                iface,
            } => w
                .u8(OP_RESOLVE)
                .u32(*id)
                .str(name)
                .str(service_type)
                .u32(*iface),
            Self::StopResolve { id } => w.u8(OP_STOP_RESOLVE).u32(*id),
            Self::Register {
                id,
                name,
                service_type,
                port,
                txt,
            } => w
                .u8(OP_REGISTER)
                .u32(*id)
                .str(name)
                .str(service_type)
                .u16(*port)
                .txt(txt),
            Self::Unregister { id } => w.u8(OP_UNREGISTER).u32(*id),
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let req = match r.u8()? {
            OP_BROWSE => Self::Browse {
                id: r.u32()?,
                service_type: r.str()?,
                iface: r.u32()?,
            },
            OP_STOP_BROWSE => Self::StopBrowse { id: r.u32()? },
            OP_RESOLVE => Self::Resolve {
                id: r.u32()?,
                name: r.str()?,
                service_type: r.str()?,
                iface: r.u32()?,
            },
            OP_STOP_RESOLVE => Self::StopResolve { id: r.u32()? },
            OP_REGISTER => Self::Register {
                id: r.u32()?,
                name: r.str()?,
                service_type: r.str()?,
                port: r.u16()?,
                txt: r.txt()?,
            },
            OP_UNREGISTER => Self::Unregister { id: r.u32()? },
            _ => return Err(Malformed),
        };
        r.end()?;
        Ok(req)
    }

    pub fn op(&self) -> u8 {
        match self {
            Self::Browse { .. } => OP_BROWSE,
            Self::StopBrowse { .. } => OP_STOP_BROWSE,
            Self::Resolve { .. } => OP_RESOLVE,
            Self::StopResolve { .. } => OP_STOP_RESOLVE,
            Self::Register { .. } => OP_REGISTER,
            Self::Unregister { .. } => OP_UNREGISTER,
        }
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Self::Status(s) => {
                w.i32(*s);
            }
            Self::Resolved(i) => {
                w.i32(0)
                    .str(&i.name)
                    .str(&i.service_type)
                    .str(&i.host)
                    .u16(i.port)
                    .u32(i.addresses.len() as u32);
                for a in &i.addresses {
                    w.bytes(&a.bytes).u32(a.scope);
                }
                w.txt(&i.txt).u32(i.iface);
            }
            Self::Registered { name } => {
                w.i32(0).str(name);
            }
        }
        w.0
    }

    /// Decodes the response to a request of `op`.
    pub fn decode(op: u8, b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let status = r.i32()?;
        let resp = if status != 0 {
            Self::Status(status)
        } else {
            match op {
                OP_RESOLVE => {
                    let name = r.str()?;
                    let service_type = r.str()?;
                    let host = r.str()?;
                    let port = r.u16()?;
                    let n = r.count(8)?;
                    let mut addresses = Vec::with_capacity(n);
                    for _ in 0..n {
                        let bytes = r.bytes()?;
                        if bytes.len() != 4 && bytes.len() != 16 {
                            return Err(Malformed);
                        }
                        addresses.push(Address {
                            bytes,
                            scope: r.u32()?,
                        });
                    }
                    Self::Resolved(ServiceInfo {
                        name,
                        service_type,
                        host,
                        port,
                        addresses,
                        txt: r.txt()?,
                        iface: r.u32()?,
                    })
                }
                OP_REGISTER => Self::Registered { name: r.str()? },
                _ => Self::Status(0),
            }
        };
        r.end()?;
        Ok(resp)
    }
}

impl Event {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        let (ev, id, name, service_type, iface) = match self {
            Self::Found {
                id,
                name,
                service_type,
                iface,
            } => (EV_FOUND, id, name, service_type, iface),
            Self::Lost {
                id,
                name,
                service_type,
                iface,
            } => (EV_LOST, id, name, service_type, iface),
        };
        w.u8(ev).u32(*id).str(name).str(service_type).u32(*iface);
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let ev = r.u8()?;
        let (id, name, service_type, iface) = (r.u32()?, r.str()?, r.str()?, r.u32()?);
        r.end()?;
        match ev {
            EV_FOUND => Ok(Self::Found {
                id,
                name,
                service_type,
                iface,
            }),
            EV_LOST => Ok(Self::Lost {
                id,
                name,
                service_type,
                iface,
            }),
            _ => Err(Malformed),
        }
    }
}

/// The messages of `tests/golden/v1-nsd.txt`: (name, bytes).
pub fn golden() -> Vec<(&'static str, Vec<u8>)> {
    let mut ll = [0u8; 16];
    ll[0] = 0xfe;
    ll[1] = 0x80;
    ll[15] = 0x2a;
    vec![
        (
            "request.browse",
            Request::Browse {
                id: 7,
                service_type: "_ipp._tcp,_universal".into(),
                iface: 0,
            }
            .encode(),
        ),
        (
            "request.stop_browse",
            Request::StopBrowse { id: 7 }.encode(),
        ),
        (
            "request.resolve",
            Request::Resolve {
                id: 9,
                name: "מדפסת.2".into(),
                service_type: "_ipp._tcp".into(),
                iface: 12,
            }
            .encode(),
        ),
        (
            "request.stop_resolve",
            Request::StopResolve { id: 9 }.encode(),
        ),
        (
            "request.register",
            Request::Register {
                id: 3,
                name: "Chat".into(),
                service_type: "_nsdchat._tcp".into(),
                port: 4242,
                txt: vec![("v".into(), Some(b"1".to_vec())), ("flag".into(), None)],
            }
            .encode(),
        ),
        ("request.unregister", Request::Unregister { id: 3 }.encode()),
        ("response.status", Response::Status(-EINVAL).encode()),
        ("response.ok", Response::Status(0).encode()),
        (
            "response.resolved",
            Response::Resolved(ServiceInfo {
                name: "מדפסת.2".into(),
                service_type: "_ipp._tcp".into(),
                host: "printer.local".into(),
                port: 631,
                addresses: vec![Address::v4([192, 168, 1, 20]), Address::v6(ll, 12)],
                txt: vec![
                    ("rp".into(), Some(b"ipp/print".to_vec())),
                    ("color".into(), None),
                ],
                iface: 12,
            })
            .encode(),
        ),
        (
            "response.registered",
            Response::Registered {
                name: "Chat(1)".into(),
            }
            .encode(),
        ),
        (
            "event.found",
            Event::Found {
                id: 7,
                name: "Office".into(),
                service_type: "_ipp._tcp".into(),
                iface: 12,
            }
            .encode(),
        ),
        (
            "event.lost",
            Event::Lost {
                id: 7,
                name: "Office".into(),
                service_type: "_ipp._tcp".into(),
                iface: 0,
            }
            .encode(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        for (name, b) in golden() {
            if name.starts_with("request.") {
                let r = Request::decode(&b).unwrap();
                assert_eq!(r.encode(), b, "{name}");
            }
        }
    }

    #[test]
    fn responses_and_events_round_trip() {
        let g: std::collections::HashMap<_, _> = golden().into_iter().collect();
        let r = Response::decode(OP_RESOLVE, &g["response.resolved"]).unwrap();
        let Response::Resolved(i) = &r else {
            panic!("{r:?}")
        };
        assert_eq!(i.name, "מדפסת.2");
        assert_eq!(i.addresses[1].scope, 12);
        assert_eq!(r.encode(), g["response.resolved"]);
        assert_eq!(
            Response::decode(OP_REGISTER, &g["response.registered"]).unwrap(),
            Response::Registered {
                name: "Chat(1)".into()
            }
        );
        assert_eq!(
            Response::decode(OP_RESOLVE, &g["response.status"]).unwrap(),
            Response::Status(-EINVAL)
        );
        assert_eq!(
            Response::decode(OP_BROWSE, &g["response.ok"]).unwrap(),
            Response::Status(0)
        );
        for n in ["event.found", "event.lost"] {
            assert_eq!(Event::decode(&g[n]).unwrap().encode(), g[n]);
        }
    }

    #[test]
    fn malformed_bytes_are_refused() {
        assert_eq!(Request::decode(&[]), Err(Malformed));
        assert_eq!(Request::decode(&[99, 0, 0, 0, 0]), Err(Malformed));
        let mut b = Request::StopBrowse { id: 1 }.encode();
        b.push(0);
        assert_eq!(Request::decode(&b), Err(Malformed));
        // A TXT count larger than the bytes left.
        let mut reg = Request::Register {
            id: 1,
            name: "n".into(),
            service_type: "_a1._tcp".into(),
            port: 1,
            txt: vec![],
        }
        .encode();
        let n = reg.len();
        reg[n - 4..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Request::decode(&reg), Err(Malformed));
        assert_eq!(
            Event::decode(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            Err(Malformed)
        );
        // A resolved address of another length.
        let mut bad = Response::Resolved(ServiceInfo {
            addresses: vec![Address::v4([1, 2, 3, 4])],
            ..Default::default()
        })
        .encode();
        // status, name, type, host, port, count: the address length follows.
        let at = 4 + 2 + 2 + 2 + 2 + 4;
        bad[at..at + 4].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(Response::decode(OP_RESOLVE, &bad), Err(Malformed));
    }
}
