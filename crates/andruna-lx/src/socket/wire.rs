//! What two processes of an app say to each other about their sockets
//! (ADR 0272): the greeting at the door of a name, and the frames of a
//! connection. Integers are little-endian. Whatever comes in is untrusted:
//! a message that is not exactly one of these is refused as a whole.

use super::{Name, SCM_MAX_FD, WINDOW};

/// The version of both, the first byte of a greeting.
const VERSION: u8 = 1;
/// The largest frame, header included.
pub(super) const MAX_FRAME: usize = andruna_seqpacket::MAX_MESSAGE;
/// The longest path of a name (`PATH_MAX`).
const MAX_PATH: usize = 4096;
/// The longest abstract name: `sun_path` without its first byte.
const MAX_ABSTRACT: usize = 107;

/// Why a door did not let someone in, or that it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Welcome = 0,
    /// The socket does not listen (`ECONNREFUSED`).
    Refused = 1,
    /// It is a socket of another type (`EPROTOTYPE`).
    Type = 2,
    /// Its queue is full just now.
    Full = 3,
}

impl Answer {
    pub(super) fn parse(b: &[u8]) -> Option<Answer> {
        [Answer::Welcome, Answer::Refused, Answer::Type, Answer::Full]
            .into_iter()
            .find(|a| b == [*a as u8])
    }
}

/// What a socket says at the door of a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hello {
    /// `SOCK_STREAM` and so on.
    pub ty: i32,
    /// Names the pipe for the connection, made by who says hello.
    pub nonce: [u8; 16],
    /// The name of the socket that says it.
    pub from: Option<Name>,
}

/// A passed descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fd {
    /// [`crate::passed::kind`].
    pub kind: u8,
    /// Its handle in the process that receives it.
    pub handle: u64,
    /// `fcntl(F_GETFL)`.
    pub flags: u32,
    /// The position of a file.
    pub pos: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Frame<'a> {
    /// The start of a message, or all of it.
    Data {
        more: bool,
        from: Option<Name>,
        fds: Vec<Fd>,
        /// The size of what comes before the bytes.
        head: usize,
        data: &'a [u8],
    },
    /// More of the message before.
    Rest { more: bool, data: &'a [u8] },
    /// So much of what came was read.
    Read(u32),
    /// `shutdown(SHUT_WR)`: no message follows.
    Fin,
    /// `shutdown(SHUT_RD)`: nobody reads what is sent from now on.
    Deaf,
}

const DATA: u8 = 0;
const REST: u8 = 1;
const READ: u8 = 2;
const FIN: u8 = 3;
const DEAF: u8 = 4;

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        self.array().map(|[b]| b)
    }
    fn flag(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn name(&mut self) -> Option<Option<Name>> {
        let kind = self.u8()?;
        if kind == 0 {
            return Some(None);
        }
        let n = usize::from(u16::from_le_bytes(self.array()?));
        let b = self.take(n)?.to_vec();
        match kind {
            1 if n <= MAX_PATH && b.first() == Some(&b'/') && !b.contains(&0) => {
                Some(Some(Name::Path(b)))
            }
            2 if n <= MAX_ABSTRACT => Some(Some(Name::Abstract(b))),
            _ => None,
        }
    }
}

fn put_name(v: &mut Vec<u8>, name: Option<&Name>) {
    let (kind, b) = match name {
        None => return v.push(0),
        Some(Name::Path(p)) => (1, &p[..p.len().min(MAX_PATH)]),
        Some(Name::Abstract(a)) => (2, &a[..a.len().min(MAX_ABSTRACT)]),
    };
    v.push(kind);
    v.extend_from_slice(&(b.len() as u16).to_le_bytes());
    v.extend_from_slice(b);
}

impl Hello {
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut v = vec![VERSION, self.ty as u8];
        v.extend_from_slice(&self.nonce);
        put_name(&mut v, self.from.as_ref());
        v
    }

    pub(super) fn parse(b: &[u8]) -> Option<Hello> {
        let mut r = R(b);
        if r.u8()? != VERSION {
            return None;
        }
        let ty = i32::from(r.u8()?);
        let h = Hello {
            ty,
            nonce: r.array()?,
            from: r.name()?,
        };
        r.0.is_empty().then_some(h)
    }
}

/// What comes before the bytes of a message.
pub(super) fn head(from: Option<&Name>, fds: &[Fd]) -> Vec<u8> {
    // The flag is set when the frame is made.
    let mut v = vec![DATA, 0];
    put_name(&mut v, from);
    v.push(fds.len() as u8);
    for f in fds {
        v.push(f.kind);
        v.extend_from_slice(&f.handle.to_le_bytes());
        v.extend_from_slice(&f.flags.to_le_bytes());
        v.extend_from_slice(&f.pos.to_le_bytes());
    }
    v
}

/// Gives `send` the frames of a message that starts with `head`, until it
/// says no.
pub(super) fn frames(head: Vec<u8>, data: &[u8], mut send: impl FnMut(&[u8]) -> bool) -> bool {
    let mut frame = head;
    let mut left = data;
    loop {
        let n = left.len().min(MAX_FRAME - frame.len());
        let (now, later) = left.split_at(n);
        frame[1] = u8::from(!later.is_empty());
        frame.extend_from_slice(now);
        if !send(&frame) {
            return false;
        }
        if later.is_empty() {
            return true;
        }
        left = later;
        frame.clear();
        frame.extend_from_slice(&[REST, 0]);
    }
}

impl Frame<'_> {
    /// The frames without a message.
    pub(super) fn encode(&self) -> Vec<u8> {
        match self {
            Frame::Read(n) => {
                let mut v = vec![READ];
                v.extend_from_slice(&n.to_le_bytes());
                v
            }
            Frame::Fin => vec![FIN],
            Frame::Deaf => vec![DEAF],
            Frame::Data { .. } | Frame::Rest { .. } => unreachable!("made by `frames`"),
        }
    }

    pub(super) fn parse(b: &[u8]) -> Option<Frame<'_>> {
        let mut r = R(b);
        let f = match r.u8()? {
            DATA => {
                let more = r.flag()?;
                let from = r.name()?;
                let n = usize::from(r.u8()?);
                if n > SCM_MAX_FD {
                    return None;
                }
                let mut fds = Vec::with_capacity(n);
                for _ in 0..n {
                    fds.push(Fd {
                        kind: r.u8()?,
                        handle: u64::from_le_bytes(r.array()?),
                        flags: u32::from_le_bytes(r.array()?),
                        pos: u64::from_le_bytes(r.array()?),
                    });
                }
                let data = std::mem::take(&mut r.0);
                Frame::Data {
                    more,
                    from,
                    fds,
                    head: b.len() - data.len(),
                    data,
                }
            }
            REST => Frame::Rest {
                more: r.flag()?,
                data: std::mem::take(&mut r.0),
            },
            READ => Frame::Read(u32::from_le_bytes(r.array()?)),
            FIN => Frame::Fin,
            DEAF => Frame::Deaf,
            _ => return None,
        };
        r.0.is_empty().then_some(f)
    }
}

/// The least a message counts for in the window: many small ones would
/// otherwise take much more memory than they say.
const LEAST: usize = 512;

/// What a message counts for besides its bytes.
pub(super) fn overhead(head: usize) -> usize {
    head.max(LEAST)
}

/// The most that can be on its way in one direction: the window, or one
/// message alone with the longest name and all the descriptors it can have.
pub(super) const MOST: usize = WINDOW + 16 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    fn message(from: Option<&Name>, fds: &[Fd], data: &[u8]) -> Vec<Vec<u8>> {
        let mut all = Vec::new();
        assert!(frames(head(from, fds), data, |f| {
            all.push(f.to_vec());
            true
        }));
        all
    }

    fn fd(n: u64) -> Fd {
        Fd {
            kind: 1,
            handle: 0x100 + n,
            flags: 2,
            pos: n << 33,
        }
    }

    #[test]
    fn hellos_round_trip() {
        for from in [
            None,
            Some(Name::Abstract(vec![])),
            Some(Name::Abstract(vec![0; 107])),
            Some(Name::Path(b"/data/s".to_vec())),
        ] {
            let h = Hello {
                ty: 5,
                nonce: [7; 16],
                from,
            };
            assert_eq!(Hello::parse(&h.encode()), Some(h.clone()));
            let mut long = h.encode();
            long.push(0);
            assert_eq!(Hello::parse(&long), None);
            for n in 0..h.encode().len() {
                assert_eq!(Hello::parse(&h.encode()[..n]), None, "{n}");
            }
        }
        for a in [Answer::Welcome, Answer::Refused, Answer::Type, Answer::Full] {
            assert_eq!(Answer::parse(&[a as u8]), Some(a));
        }
        assert_eq!(Answer::parse(&[]), None);
        assert_eq!(Answer::parse(&[0, 0]), None);
        assert_eq!(Answer::parse(&[9]), None);
    }

    #[test]
    fn messages_of_any_size_come_back_whole() {
        let name = Name::Path(vec![b'/'; MAX_PATH]);
        for (from, fds) in [(None, 0), (Some(&name), 1), (Some(&name), SCM_MAX_FD)] {
            let fds: Vec<Fd> = (0..fds as u64).map(fd).collect();
            for len in [0, 1, MAX_FRAME, WINDOW] {
                let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
                let all = message(from, &fds, &data);
                let mut got = Vec::new();
                for (i, f) in all.iter().enumerate() {
                    assert!(f.len() <= MAX_FRAME);
                    let last = i + 1 == all.len();
                    match Frame::parse(f).unwrap() {
                        Frame::Data {
                            more,
                            from: n,
                            fds: d,
                            data,
                            ..
                        } => {
                            assert_eq!((i, more), (0, !last));
                            assert_eq!((n.as_ref(), &d), (from, &fds));
                            got.extend_from_slice(data);
                        }
                        Frame::Rest { more, data } => {
                            assert!(i > 0 && more != last);
                            got.extend_from_slice(data);
                        }
                        f => panic!("{f:?}"),
                    }
                }
                assert!(got == data, "{len}");
            }
        }
        for f in [Frame::Read(70_000), Frame::Fin, Frame::Deaf] {
            assert_eq!(Frame::parse(&f.encode()), Some(f));
        }
    }

    /// A small deterministic generator (xorshift) stands in for a fuzzer;
    /// `ANDRUNA_FUZZ_ITERATIONS` makes it run longer.
    #[test]
    fn fuzz_what_another_process_says() {
        let rounds = std::env::var("ANDRUNA_FUZZ_ITERATIONS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20_000u32);
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as usize
        };
        let name = Name::Abstract(b"name".to_vec());
        let mut seeds = message(Some(&name), &[fd(1), fd(2)], b"some data");
        seeds.push(
            Hello {
                ty: 1,
                nonce: [3; 16],
                from: Some(name),
            }
            .encode(),
        );
        seeds.extend([Frame::Read(5).encode(), vec![REST, 1, 2, 3], vec![]]);
        for _ in 0..rounds {
            let mut b = seeds[next() % seeds.len()].clone();
            for _ in 0..next() % 5 {
                match next() % 3 {
                    0 if !b.is_empty() => {
                        let i = next() % b.len();
                        b[i] = next() as u8;
                    }
                    1 => b.truncate(next() % (b.len() + 1)),
                    _ => b.insert(next() % (b.len() + 1), next() as u8),
                }
            }
            if let Some(h) = Hello::parse(&b) {
                assert_eq!(h.encode(), b, "one spelling only");
            }
            match Frame::parse(&b) {
                Some(Frame::Data {
                    fds, head, data, ..
                }) => {
                    assert!(fds.len() <= SCM_MAX_FD);
                    assert_eq!(head + data.len(), b.len());
                }
                Some(Frame::Rest { data, .. }) => assert_eq!(data.len() + 2, b.len()),
                Some(f) => assert_eq!(f.encode(), b),
                None => {}
            }
        }
    }
}
