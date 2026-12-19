//! The NFC messages between the system server and sysd (ADR 0230),
//! carried as bytes by the broker channel (`Call::Nfc`, `Reply::Nfc`,
//! `Notice::Nfc`). The system server's codec is
//! `java/services/.../NfcWire.java`; `tests/golden/v1-nfc.txt` holds the
//! same messages for both.
//!
//! Little endian; bytes are `u32` length and data. A request is its op
//! (`u8`) and fields; a response is `status: i32` (0 or a negative errno:
//! `-ENODEV` when the card is gone, `-ETIMEDOUT`, `-ENOENT` for a tag
//! sysd does not have, `-EIO` for a failure of the reader), then the op's
//! fields when the status is 0.

/// A message that does not decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// How many contactless readers are connected ([`Response::Readers`]);
    /// the first one starts watching them.
    Info,
    /// Looks for cards: [`Event::Tag`] for the card on a reader now, and
    /// for every one put on it after. Off: no more. A card announced
    /// before and still there stays the tag it was, unless `again`: then
    /// it is connected anew and announced as a new tag.
    Poll { on: bool, again: bool },
    /// Sends a command to a card ([`Response::Data`]).
    Transceive {
        tag: u32,
        timeout_ms: u32,
        data: Vec<u8>,
    },
    /// Resets a card, as Android does when an app ends its connection.
    Reset { tag: u32 },
    /// Whether a card is still on the reader (status 0).
    Present { tag: u32 },
}

pub const OP_INFO: u8 = 1;
pub const OP_POLL: u8 = 2;
pub const OP_TRANSCEIVE: u8 = 3;
pub const OP_RESET: u8 = 4;
pub const OP_PRESENT: u8 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    /// A failure (`status` < 0), or success without fields.
    Status(i32),
    Readers(u32),
    Data(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The number of contactless readers changed.
    Readers(u32),
    Tag(TagInfo),
    /// The card is gone.
    Removed {
        tag: u32,
    },
}

const EV_READERS: u8 = 1;
const EV_TAG: u8 = 2;
const EV_REMOVED: u8 = 3;

/// A card found ([`crate::atr::Description`] and its UID).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagInfo {
    pub tag: u32,
    /// [`crate::atr::Kind`].
    pub kind: u8,
    pub iso_dep: bool,
    pub uid: Vec<u8>,
    pub historical: Vec<u8>,
    pub app_data: Vec<u8>,
    pub prot_info: Vec<u8>,
}

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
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
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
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
    fn flag(&mut self) -> Result<bool, Malformed> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Malformed),
        }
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
    fn bytes(&mut self) -> Result<Vec<u8>, Malformed> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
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
            Self::Info => w.u8(OP_INFO),
            Self::Poll { on, again } => w.u8(OP_POLL).u8(u8::from(*on)).u8(u8::from(*again)),
            Self::Transceive {
                tag,
                timeout_ms,
                data,
            } => w.u8(OP_TRANSCEIVE).u32(*tag).u32(*timeout_ms).bytes(data),
            Self::Reset { tag } => w.u8(OP_RESET).u32(*tag),
            Self::Present { tag } => w.u8(OP_PRESENT).u32(*tag),
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let req = match r.u8()? {
            OP_INFO => Self::Info,
            OP_POLL => Self::Poll {
                on: r.flag()?,
                again: r.flag()?,
            },
            OP_TRANSCEIVE => Self::Transceive {
                tag: r.u32()?,
                timeout_ms: r.u32()?,
                data: r.bytes()?,
            },
            OP_RESET => Self::Reset { tag: r.u32()? },
            OP_PRESENT => Self::Present { tag: r.u32()? },
            _ => return Err(Malformed),
        };
        r.end()?;
        Ok(req)
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Self::Status(s) => w.i32(*s),
            Self::Readers(n) => w.i32(0).u32(*n),
            Self::Data(d) => w.i32(0).bytes(d),
        };
        w.0
    }

    /// Decodes the response to a request of `op`.
    pub fn decode(op: u8, b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let status = r.i32()?;
        let resp = match (status, op) {
            (0, OP_INFO) => Self::Readers(r.u32()?),
            (0, OP_TRANSCEIVE) => Self::Data(r.bytes()?),
            _ => Self::Status(status),
        };
        r.end()?;
        Ok(resp)
    }
}

impl Event {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W::default();
        match self {
            Self::Readers(n) => w.u8(EV_READERS).u32(*n),
            Self::Tag(t) => w
                .u8(EV_TAG)
                .u32(t.tag)
                .u8(t.kind)
                .u8(u8::from(t.iso_dep))
                .bytes(&t.uid)
                .bytes(&t.historical)
                .bytes(&t.app_data)
                .bytes(&t.prot_info),
            Self::Removed { tag } => w.u8(EV_REMOVED).u32(*tag),
        };
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, Malformed> {
        let mut r = R(b);
        let e = match r.u8()? {
            EV_READERS => Self::Readers(r.u32()?),
            EV_TAG => Self::Tag(TagInfo {
                tag: r.u32()?,
                kind: r.u8()?,
                iso_dep: r.flag()?,
                uid: r.bytes()?,
                historical: r.bytes()?,
                app_data: r.bytes()?,
                prot_info: r.bytes()?,
            }),
            EV_REMOVED => Self::Removed { tag: r.u32()? },
            _ => return Err(Malformed),
        };
        r.end()?;
        Ok(e)
    }
}

/// The golden messages, by name (`tests/golden/v1-nfc.txt`).
pub fn golden() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("request.info", Request::Info.encode()),
        (
            "request.poll",
            Request::Poll {
                on: true,
                again: false,
            }
            .encode(),
        ),
        (
            "request.transceive",
            Request::Transceive {
                tag: 7,
                timeout_ms: 1000,
                data: vec![0x00, 0xa4, 0x04, 0x00, 0x02, 0xf0, 0x01, 0x00],
            }
            .encode(),
        ),
        ("request.reset", Request::Reset { tag: 7 }.encode()),
        ("request.present", Request::Present { tag: 7 }.encode()),
        ("response.status", Response::Status(-19).encode()),
        ("response.readers", Response::Readers(2).encode()),
        (
            "response.data",
            Response::Data(vec![0x6f, 0x00, 0x90, 0x00]).encode(),
        ),
        ("event.readers", Event::Readers(1).encode()),
        (
            "event.tag_a",
            Event::Tag(TagInfo {
                tag: 7,
                kind: 1,
                iso_dep: true,
                uid: vec![0x08, 0x11, 0x22, 0x33],
                historical: vec![0x80],
                app_data: vec![],
                prot_info: vec![],
            })
            .encode(),
        ),
        (
            "event.tag_b",
            Event::Tag(TagInfo {
                tag: 8,
                kind: 2,
                iso_dep: true,
                uid: vec![1, 2, 3, 4],
                historical: vec![],
                app_data: vec![5, 6, 7, 8],
                prot_info: vec![0x77, 0x81, 0x81],
            })
            .encode(),
        ),
        ("event.removed", Event::Removed { tag: 7 }.encode()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for (name, b) in golden() {
            match name.split_once('.').unwrap() {
                ("request", _) => assert_eq!(Request::decode(&b).unwrap().encode(), b, "{name}"),
                ("event", _) => assert_eq!(Event::decode(&b).unwrap().encode(), b, "{name}"),
                (_, op) => {
                    let op = match op {
                        "readers" => OP_INFO,
                        "data" => OP_TRANSCEIVE,
                        _ => OP_RESET,
                    };
                    assert_eq!(Response::decode(op, &b).unwrap().encode(), b, "{name}");
                }
            }
            // Every cut message is refused, and so is one with more bytes.
            for n in 0..b.len() {
                assert!(
                    Request::decode(&b[..n]).is_err() || !name.starts_with("request"),
                    "{name} cut at {n}"
                );
                assert!(
                    Event::decode(&b[..n]).is_err() || !name.starts_with("event"),
                    "{name} cut at {n}"
                );
            }
        }
        assert_eq!(Request::decode(&[OP_POLL, 2, 0]), Err(Malformed));
        assert_eq!(Request::decode(&[OP_INFO, 0]), Err(Malformed));
    }
}
