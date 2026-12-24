//! DNS messages (RFC 1035) for the proxy's `resnsend` command
//! ([`super::dns`], ADR 0065): reading an app's query and writing the
//! answer to it. No I/O and no Windows in here.

use std::collections::HashMap;

pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_OPT: u16 = 41;
pub const CLASS_IN: u16 = 1;

pub const RCODE_NOTIMP: u8 = 4;

/// The largest DNS message.
pub const MESSAGE_MAX: usize = 65535;

const HEADER: usize = 12;
/// The most bytes a name has in a message, and a label of it.
const NAME_MAX: usize = 255;
const LABEL_MAX: usize = 63;

const FLAG_QR: u16 = 0x8000;
const FLAG_TC: u16 = 0x0200;
const FLAG_RD: u16 = 0x0100;
const FLAG_RA: u16 = 0x0080;
const FLAG_CD: u16 = 0x0010;
const OPCODE: u16 = 0x7800;

/// The one question of a query, and what its answer repeats.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub id: u16,
    /// The query's flag word.
    flags: u16,
    /// The name with dots, without the last one; empty for the root.
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
    /// The question as the query has it.
    question: Vec<u8>,
    /// Whether the query has an EDNS record (RFC 6891).
    edns: bool,
}

/// The message is not a query with one question that can be asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

fn u16_at(m: &[u8], at: usize) -> Result<u16, Malformed> {
    let b = m.get(at..at + 2).ok_or(Malformed)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}

/// The offset after the name at `at`. A compressed name ends at its
/// pointer, which must point back.
fn skip_name(m: &[u8], mut at: usize) -> Result<usize, Malformed> {
    let start = at;
    loop {
        let n = usize::from(*m.get(at).ok_or(Malformed)?);
        match n >> 6 {
            0 => {
                at += 1 + n;
                if at - start > NAME_MAX {
                    return Err(Malformed);
                }
                if n == 0 {
                    return Ok(at);
                }
            }
            3 => {
                let to = usize::from(u16_at(m, at)? & 0x3fff);
                return if to < start {
                    Ok(at + 2)
                } else {
                    Err(Malformed)
                };
            }
            _ => return Err(Malformed),
        }
    }
}

impl Query {
    /// Reads a standard query with exactly one question. Every record after
    /// it must be whole and nothing may follow the last one.
    pub fn parse(m: &[u8]) -> Result<Self, Malformed> {
        if m.len() > MESSAGE_MAX {
            return Err(Malformed);
        }
        let id = u16_at(m, 0)?;
        let flags = u16_at(m, 2)?;
        if flags & (FLAG_QR | OPCODE) != 0 || u16_at(m, 4)? != 1 {
            return Err(Malformed);
        }
        let mut records = 0;
        for at in [6, 8, 10] {
            records += usize::from(u16_at(m, at)?);
        }
        let mut name = String::new();
        let mut at = HEADER;
        loop {
            let n = usize::from(*m.get(at).ok_or(Malformed)?);
            // Nothing is there yet that a pointer could mean.
            if n > LABEL_MAX || at + 1 + n - HEADER > NAME_MAX {
                return Err(Malformed);
            }
            let label = m.get(at + 1..at + 1 + n).ok_or(Malformed)?;
            at += 1 + n;
            if n == 0 {
                break;
            }
            // Windows takes names as text: a label with a dot in it would
            // be asked for as two.
            if label.iter().any(|b| matches!(b, 0 | b'.')) {
                return Err(Malformed);
            }
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(core::str::from_utf8(label).map_err(|_| Malformed)?);
        }
        let (qtype, qclass) = (u16_at(m, at)?, u16_at(m, at + 2)?);
        at += 4;
        let question = m[HEADER..at].to_vec();
        let mut edns = false;
        for _ in 0..records {
            at = skip_name(m, at)?;
            edns |= u16_at(m, at)? == TYPE_OPT;
            at += 10 + usize::from(u16_at(m, at + 8)?);
            if at > m.len() {
                return Err(Malformed);
            }
        }
        if at != m.len() {
            return Err(Malformed);
        }
        Ok(Self {
            id,
            flags,
            name,
            qtype,
            qclass,
            question,
            edns,
        })
    }
}

/// Where a record stands in the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Answer,
    Authority,
    Additional,
}

/// A part of a record's data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Bytes(Vec<u8>),
    /// A name that may be compressed: only in the types of RFC 1035
    /// (RFC 3597, section 4).
    Name(Vec<u8>),
    /// A name written out.
    WholeName(Vec<u8>),
}

/// A resource record of class IN. Names are bytes with dots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub section: Section,
    pub name: Vec<u8>,
    pub rtype: u16,
    pub ttl: u32,
    pub data: Vec<Part>,
}

/// The record cannot be written: a name out of bounds, or no room.
struct Unwritable;

struct Writer {
    out: Vec<u8>,
    /// Where each name written so far (lower case, in label form, without
    /// its end) starts.
    names: HashMap<Vec<u8>, u16>,
}

impl Writer {
    fn u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    fn name(&mut self, name: &[u8], compress: bool) -> Result<(), Unwritable> {
        let name = name.strip_suffix(b".").unwrap_or(name);
        let mut wire = Vec::with_capacity(name.len() + 1);
        if !name.is_empty() {
            for label in name.split(|&b| b == b'.') {
                if label.is_empty() || label.len() > LABEL_MAX {
                    return Err(Unwritable);
                }
                wire.push(label.len() as u8);
                wire.extend_from_slice(label);
            }
        }
        if wire.len() + 1 > NAME_MAX {
            return Err(Unwritable);
        }
        // A label's length is below any upper case letter.
        let key = wire.to_ascii_lowercase();
        let mut at = 0;
        while at < wire.len() {
            if compress && let Some(&to) = self.names.get(&key[at..]) {
                self.u16(0xc000 | to);
                return Ok(());
            }
            if let Ok(here) = u16::try_from(self.out.len())
                && here < 0x4000
            {
                self.names.entry(key[at..].to_vec()).or_insert(here);
            }
            let next = at + 1 + usize::from(wire[at]);
            self.out.extend_from_slice(&wire[at..next]);
            at = next;
        }
        self.out.push(0);
        Ok(())
    }

    fn record(&mut self, r: &Record) -> Result<(), Unwritable> {
        self.name(&r.name, true)?;
        self.u16(r.rtype);
        self.u16(CLASS_IN);
        self.out.extend_from_slice(&r.ttl.to_be_bytes());
        let len_at = self.out.len();
        self.u16(0);
        for p in &r.data {
            match p {
                Part::Bytes(b) => self.out.extend_from_slice(b),
                Part::Name(n) => self.name(n, true)?,
                Part::WholeName(n) => self.name(n, false)?,
            }
        }
        let len = u16::try_from(self.out.len() - len_at - 2).map_err(|_| Unwritable)?;
        self.out[len_at..len_at + 2].copy_from_slice(&len.to_be_bytes());
        Ok(())
    }
}

/// The answer to `q`: its id and question, `rcode` and the records in the
/// order of their sections. An answer that would be longer than `max` ends
/// before the first record that has no room, with the truncation flag.
pub fn answer(q: &Query, rcode: u8, records: &[Record], max: usize) -> Vec<u8> {
    let mut flags = FLAG_QR | FLAG_RA | (q.flags & (FLAG_RD | FLAG_CD)) | u16::from(rcode & 0xf);
    let mut w = Writer {
        out: Vec::with_capacity(512),
        names: HashMap::new(),
    };
    w.out.resize(HEADER, 0);
    // The question's name is the first a record can point to.
    let mut at = 0;
    while q.question[at] != 0 {
        let end = q.question.len() - 5;
        w.names.insert(
            q.question[at..end].to_ascii_lowercase(),
            (HEADER + at) as u16,
        );
        at += 1 + usize::from(q.question[at]);
    }
    w.out.extend_from_slice(&q.question);
    // The EDNS record of the answer: this resolver takes any size, and no
    // DNSSEC records come from it.
    let opt = [0, 0, TYPE_OPT as u8, 0xff, 0xff, 0, 0, 0, 0, 0, 0];
    let room = max.min(MESSAGE_MAX) - if q.edns { opt.len() } else { 0 };
    let mut counts = [0u16; 3];
    let mut sorted: Vec<&Record> = records.iter().collect();
    sorted.sort_by_key(|r| r.section);
    for r in sorted {
        let before = w.out.len();
        let written = w.record(r);
        if written.is_err() || w.out.len() > room {
            w.out.truncate(before);
            // A record that cannot be written is missing from the answer,
            // which is what the flag says.
            flags |= FLAG_TC;
            break;
        }
        counts[r.section as usize] += 1;
    }
    if q.edns {
        w.out.extend_from_slice(&opt);
        counts[2] += 1;
    }
    w.out[..2].copy_from_slice(&q.id.to_be_bytes());
    w.out[2..4].copy_from_slice(&flags.to_be_bytes());
    w.out[4..6].copy_from_slice(&1u16.to_be_bytes());
    for (i, n) in counts.iter().enumerate() {
        w.out[6 + 2 * i..8 + 2 * i].copy_from_slice(&n.to_be_bytes());
    }
    w.out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A query as bionic's `res_mkquery` writes it.
    pub fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut m = id.to_be_bytes().to_vec();
        m.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        for l in name.split('.').filter(|l| !l.is_empty()) {
            m.push(l.len() as u8);
            m.extend_from_slice(l.as_bytes());
        }
        m.push(0);
        m.extend_from_slice(&qtype.to_be_bytes());
        m.extend_from_slice(&[0, 1]);
        m
    }

    /// A message read back: id, flags, and per record its section, name,
    /// type, TTL and where its data is.
    pub struct Read {
        pub id: u16,
        pub flags: u16,
        pub records: Vec<(Section, String, u16, u32, core::ops::Range<usize>)>,
    }

    /// The name at `at` with its pointers followed, and the offset after it.
    pub fn name_at(m: &[u8], mut at: usize) -> (String, usize) {
        let (mut name, mut end, mut hops) = (String::new(), None, 0);
        loop {
            let n = usize::from(m[at]);
            if n >= 0xc0 {
                end.get_or_insert(at + 2);
                let to = usize::from(u16_at(m, at).unwrap() & 0x3fff);
                assert!(to < at, "a pointer forward");
                at = to;
                hops += 1;
                assert!(hops < 128);
                continue;
            }
            at += 1;
            if n == 0 {
                return (name, end.unwrap_or(at));
            }
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(core::str::from_utf8(&m[at..at + n]).unwrap());
            at += n;
        }
    }

    pub fn read(m: &[u8]) -> Read {
        let count = |i| u16_at(m, i).unwrap();
        assert_eq!(count(4), 1);
        let (_, end) = name_at(m, HEADER);
        let mut at = end + 4;
        let mut records = Vec::new();
        for (i, section) in [Section::Answer, Section::Authority, Section::Additional]
            .into_iter()
            .enumerate()
        {
            for _ in 0..count(6 + 2 * i) {
                let (name, end) = name_at(m, at);
                let ttl = u32::from_be_bytes(m[end + 4..end + 8].try_into().unwrap());
                let data = end + 10..end + 10 + usize::from(count(end + 8));
                at = data.end;
                records.push((section, name, count(end), ttl, data));
            }
        }
        assert_eq!(at, m.len());
        Read {
            id: count(0),
            flags: count(2),
            records,
        }
    }

    pub fn a(name: &str, ip: [u8; 4]) -> Record {
        Record {
            section: Section::Answer,
            name: name.into(),
            rtype: TYPE_A,
            ttl: 60,
            data: vec![Part::Bytes(ip.to_vec())],
        }
    }

    #[test]
    fn a_query_is_read() {
        let q = Query::parse(&query(0x1234, "rt.Example.com", TYPE_AAAA)).unwrap();
        assert_eq!(
            (q.id, q.name.as_str(), q.qtype, q.qclass, q.edns),
            (0x1234, "rt.Example.com", TYPE_AAAA, CLASS_IN, false)
        );
        // The root.
        assert_eq!(Query::parse(&query(1, "", 2)).unwrap().name, "");
        // With an EDNS record.
        let mut m = query(1, "a.b", 1);
        m[11] = 1;
        m.extend_from_slice(&[0, 0, 41, 4, 0xd0, 0, 0, 0, 0, 0, 3, 1, 2, 3]);
        assert!(Query::parse(&m).unwrap().edns);
    }

    #[test]
    fn a_malformed_query_is_refused() {
        let good = query(7, "www.example.com", 1);
        assert!(Query::parse(&good).is_ok());
        // Cut anywhere, or with something after it.
        for n in 0..good.len() {
            assert_eq!(Query::parse(&good[..n]), Err(Malformed), "{n}");
        }
        let with = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut m = good.clone();
            f(&mut m);
            Query::parse(&m)
        };
        assert!(with(&|m| m.push(0)).is_err());
        // An answer, another opcode, no question, two questions, records
        // that are not there.
        assert!(with(&|m| m[2] |= 0x80).is_err());
        assert!(with(&|m| m[2] |= 0x28).is_err());
        assert!(with(&|m| m[5] = 0).is_err());
        assert!(with(&|m| m[5] = 2).is_err());
        assert!(with(&|m| m[7] = 1).is_err());
        assert!(with(&|m| m[10] = 0xff).is_err());
        // A pointer (to itself), a reserved label kind, a dot or a NUL in a
        // label, bytes that are no text.
        assert!(with(&|m| m[12..14].copy_from_slice(&[0xc0, 12])).is_err());
        assert!(with(&|m| m[12] = 0x43).is_err());
        assert!(with(&|m| m[13] = b'.').is_err());
        assert!(with(&|m| m[13] = 0).is_err());
        assert!(with(&|m| m[13] = 0xff).is_err());
        // A record whose name points forward, and one longer than the rest.
        for tail in [
            &[0xc0, 0x40, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0][..],
            &[0, 0, 1, 0, 1, 0, 0, 0, 0, 0xff, 0xff, 1],
        ] {
            assert!(
                with(&|m| {
                    m[11] = 1;
                    m.extend_from_slice(tail);
                })
                .is_err()
            );
        }
        assert!(Query::parse(&vec![0; MESSAGE_MAX + 1]).is_err());
    }

    #[test]
    fn long_names() {
        let l = "a".repeat(63);
        // 255 bytes in the message: the longest there is.
        let longest = format!("{l}.{l}.{l}.{}", "b".repeat(61));
        let q = Query::parse(&query(1, &longest, 1)).unwrap();
        assert_eq!(q.name, longest);
        let m = answer(&q, 0, &[a(&longest, [1, 2, 3, 4])], MESSAGE_MAX);
        assert_eq!(read(&m).records[0].1, longest);
        let over = format!("{l}.{l}.{l}.{}", "b".repeat(62));
        assert!(Query::parse(&query(1, &over, 1)).is_err());
        assert!(Query::parse(&query(1, &"c".repeat(64), 1)).is_err());
        // An answer does not carry one either.
        let q = Query::parse(&query(1, "x.y", 1)).unwrap();
        for bad in [&over, &"c".repeat(64), "x..y"] {
            let r = read(&answer(&q, 0, &[a(bad, [1, 2, 3, 4])], MESSAGE_MAX));
            assert!(r.records.is_empty());
            assert_ne!(r.flags & FLAG_TC, 0);
        }
    }

    #[test]
    fn answers_without_records() {
        let q = Query::parse(&query(0xbeef, "no.example.com", 1)).unwrap();
        for rcode in [0, 3] {
            let m = answer(&q, rcode, &[], MESSAGE_MAX);
            let r = read(&m);
            assert_eq!((r.id, r.flags), (0xbeef, 0x8180 | u16::from(rcode)));
            assert!(r.records.is_empty());
            assert_eq!(m[12..], query(0, "no.example.com", 1)[12..]);
        }
        // EDNS in the query, EDNS in the answer.
        let mut m = query(1, "a.b", 1);
        m[11] = 1;
        m.extend_from_slice(&[0, 0, 41, 4, 0xd0, 0, 0, 0, 0, 0, 0]);
        let r = read(&answer(&Query::parse(&m).unwrap(), 0, &[], MESSAGE_MAX));
        assert_eq!((r.records.len(), r.records[0].2), (1, TYPE_OPT));
    }

    #[test]
    fn records_with_compressed_names() {
        let q = Query::parse(&query(5, "WWW.example.com", 1)).unwrap();
        let name = |rtype, name: &str, part: Part| Record {
            rtype,
            data: vec![part],
            ..a(name, [0; 4])
        };
        let records = [
            // Out of order: the authority section comes second.
            Record {
                section: Section::Authority,
                ..name(2, "example.com", Part::Name(b"ns.example.com".to_vec()))
            },
            name(
                5,
                "www.example.com",
                Part::Name(b"cdn.example.net.".to_vec()),
            ),
            a("cdn.example.net", [1, 2, 3, 4]),
            name(
                39,
                "cdn.example.net",
                Part::WholeName(b"example.com".to_vec()),
            ),
        ];
        let m = answer(&q, 0, &records, MESSAGE_MAX);
        let r = read(&m);
        let got: Vec<_> = r
            .records
            .iter()
            .map(|(s, n, t, _, _)| (*s, n.to_ascii_lowercase(), *t))
            .collect();
        assert_eq!(
            got,
            [
                (Section::Answer, "www.example.com".into(), 5),
                (Section::Answer, "cdn.example.net".into(), 1),
                (Section::Answer, "cdn.example.net".into(), 39),
                (Section::Authority, "example.com".into(), 2),
            ]
        );
        let data = |i: usize| r.records[i].4.clone();
        assert_eq!(name_at(&m, data(0).start).0, "cdn.example.net");
        assert_eq!(m[data(1)], [1, 2, 3, 4]);
        assert_eq!(
            name_at(&m, data(3).start),
            ("ns.example.com".into(), data(3).end)
        );
        // The first owner is the question's name: a pointer to it.
        let first = 12 + 17 + 4;
        assert_eq!(m[first..first + 2], [0xc0, 12]);
        // A whole name stays whole.
        assert_eq!(m[data(2)], *b"\x07example\x03com\0");
        assert_eq!(data(3).len(), 5);
    }

    #[test]
    fn many_records_and_no_more_than_fit() {
        let q = Query::parse(&query(5, "many.example.com", 1)).unwrap();
        let all: Vec<_> = (0..300u32)
            .map(|i| a("many.example.com", i.to_be_bytes()))
            .collect();
        let r = read(&answer(&q, 0, &all, MESSAGE_MAX));
        assert_eq!((r.records.len(), r.flags & FLAG_TC), (300, 0));
        let m = answer(&q, 0, &all, 512);
        let r = read(&m);
        assert!(m.len() <= 512 && r.records.len() == (512 - 34) / 16);
        assert_ne!(r.flags & FLAG_TC, 0);
        // Names past the reach of a pointer are written out.
        let far: Vec<_> = (0..2000)
            .map(|i| a(&format!("n{i}.example.org"), [1, 2, 3, 4]))
            .collect();
        let m = answer(&q, 0, &far, MESSAGE_MAX);
        let r = read(&m);
        assert!(m.len() > 0x4000);
        for (i, x) in r.records.iter().enumerate() {
            assert_eq!(x.1, format!("n{i}.example.org"));
        }
        // More than the largest message.
        let big = Record {
            rtype: 16,
            data: vec![Part::Bytes(vec![7; 60000])],
            ..a("many.example.com", [0; 4])
        };
        let m = answer(&q, 0, &[big.clone(), big], MESSAGE_MAX);
        assert!(m.len() < MESSAGE_MAX && read(&m).records.len() == 1);
    }
}
