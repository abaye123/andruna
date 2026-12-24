//! Windows' DNS client (`DnsQuery_UTF8`) for the proxy's `resnsend`
//! command ([`crate::inet::dns`], ADR 0065).
//!
//! Windows gives records, not the server's message, and gives them parsed
//! for the types it knows. This module turns each into the parts of its
//! data in a message. The UTF-8 variant leaves the bytes of TXT strings as
//! they are; the wide one would make text of them.

use core::ptr::addr_of;
use std::time::{Duration, Instant};

use windows::Win32::NetworkManagement::Dns as wd;
use windows::core::{PCSTR, PSTR};

use crate::inet::dnsmsg::{Part, Record, Section};

/// A Windows error code of a query (`DNS_ERROR_*`, `ERROR_*`).
pub type DnsError = u32;

/// `ERROR_TIMEOUT`.
pub const TIMEOUT: DnsError = 1460;
/// `ERROR_INVALID_NAME`.
pub const INVALID_NAME: DnsError = 123;

/// No message holds more records: each has at least 11 bytes.
const RECORDS_MAX: usize = 6000;

/// Whether Windows parses records of this type in a way [`data`] does not
/// undo (or, for NULL, drops them). Such a query cannot be answered.
pub fn unsupported(rtype: u16) -> bool {
    matches!(
        rtype,
        // NULL, WKS, SIG, KEY, NXT, ATMA, OPT, RRSIG, NSEC, DNSKEY, DHCID,
        // NSEC3, NSEC3PARAM, TKEY, TSIG, IXFR, AXFR; Windows' own WINS and
        // WINSR.
        10 | 11 | 24 | 25 | 30 | 34 | 41 | 46..=51 | 249..=252 | 0xff01 | 0xff02
    )
}

/// The bytes of a string of a record.
///
/// # Safety
/// `s` is NULL or a NUL-terminated string.
unsafe fn bytes(s: PSTR) -> Option<Vec<u8>> {
    if s.is_null() {
        return None;
    }
    // SAFETY: the caller's promise.
    Some(unsafe { s.as_bytes() }.to_vec())
}

/// `n` bytes at `p`.
///
/// # Safety
/// `p` is readable for `n` bytes.
unsafe fn raw(p: *const u8, n: usize) -> Part {
    // SAFETY: the caller's promise.
    Part::Bytes(unsafe { core::slice::from_raw_parts(p, n) }.to_vec())
}

fn numbers(v: &[u16]) -> Part {
    Part::Bytes(v.iter().flat_map(|n| n.to_be_bytes()).collect())
}

/// Appends a character string (RFC 1035, section 3.3).
fn string(out: &mut Vec<u8>, s: &[u8]) -> Option<()> {
    out.push(u8::try_from(s.len()).ok()?);
    out.extend_from_slice(s);
    Some(())
}

/// The data of `r` as in a message; None for what cannot be given back.
///
/// # Safety
/// `r` is a record Windows returned in UTF-8 form and that is not freed.
unsafe fn data(r: *const wd::DNS_RECORDA) -> Option<Vec<Part>> {
    // SAFETY: a live record (the caller's promise); reads its header.
    let (rtype, len) = unsafe { ((*r).wType, usize::from((*r).wDataLength)) };
    // SAFETY: only computes the address of the data.
    let d = unsafe { addr_of!((*r).Data) };
    let name = |s: PSTR| {
        // SAFETY: a name of this record, NUL-terminated.
        unsafe { bytes(s) }.map(Part::Name)
    };
    let whole = |s: PSTR| {
        // SAFETY: as above.
        unsafe { bytes(s) }.map(Part::WholeName)
    };
    // SAFETY: Windows filled the member of the union that belongs to the
    // record's type; the arrays at the end of a structure have the length
    // it names, and data Windows does not parse has `wDataLength` bytes.
    // Every pointer comes from `d`, so it reaches past the declared arrays.
    unsafe {
        Some(match rtype {
            // A and AAAA, in network order.
            1 if len == 4 => vec![raw(d.cast(), 4)],
            28 if len == 16 => vec![raw(d.cast(), 16)],
            1 | 28 => return None,
            // NS, MD, MF, CNAME, MB, MG, MR, PTR.
            2..=5 | 7..=9 | 12 => vec![name((*d).PTR.pNameHost)?],
            // DNAME.
            39 => vec![whole((*d).DNAME.pNameHost)?],
            // SOA.
            6 => {
                let s = (*d).SOA;
                let n = [
                    s.dwSerialNo,
                    s.dwRefresh,
                    s.dwRetry,
                    s.dwExpire,
                    s.dwDefaultTtl,
                ];
                vec![
                    name(s.pNamePrimaryServer)?,
                    name(s.pNameAdministrator)?,
                    Part::Bytes(n.iter().flat_map(|v| v.to_be_bytes()).collect()),
                ]
            }
            // MINFO; RP.
            14 | 17 => {
                let s = (*d).MINFO;
                let p = if rtype == 14 { name } else { whole };
                vec![p(s.pNameMailbox)?, p(s.pNameErrorsMailbox)?]
            }
            // MX; AFSDB, RT.
            15 | 18 | 21 => {
                let s = (*d).MX;
                let p = if rtype == 15 { name } else { whole };
                vec![numbers(&[s.wPreference]), p(s.pNameExchange)?]
            }
            // HINFO, TXT, X25, ISDN.
            13 | 16 | 19 | 20 => {
                let list = addr_of!((*d).TXT.pStringArray).cast::<PSTR>();
                let mut out = Vec::new();
                for i in 0..(*d).TXT.dwStringCount as usize {
                    string(&mut out, &bytes(list.add(i).read())?)?;
                }
                vec![Part::Bytes(out)]
            }
            // SRV.
            33 => {
                let s = (*d).SRV;
                vec![
                    numbers(&[s.wPriority, s.wWeight, s.wPort]),
                    whole(s.pNameTarget)?,
                ]
            }
            // NAPTR.
            35 => {
                let s = (*d).NAPTR;
                let mut out = Vec::new();
                for t in [s.pFlags, s.pService, s.pRegularExpression] {
                    string(&mut out, &bytes(t)?)?;
                }
                vec![
                    numbers(&[s.wOrder, s.wPreference]),
                    Part::Bytes(out),
                    whole(s.pReplacement)?,
                ]
            }
            // DS.
            43 => {
                let p = addr_of!((*d).DS);
                vec![
                    numbers(&[(*p).wKeyTag]),
                    Part::Bytes(vec![(*p).chAlgorithm, (*p).chDigestType]),
                    raw(addr_of!((*p).Digest).cast(), (*p).wDigestLength.into()),
                ]
            }
            // TLSA.
            52 => {
                let p = addr_of!((*d).TLSA);
                vec![
                    Part::Bytes(vec![(*p).bCertUsage, (*p).bSelector, (*p).bMatchingType]),
                    raw(
                        addr_of!((*p).bCertificateAssociationData).cast(),
                        (*p).bCertificateAssociationDataLength.into(),
                    ),
                ]
            }
            t if unsupported(t) => return None,
            // SVCB, HTTPS, CAA and every other type: the bytes the server
            // sent.
            _ => vec![raw(d.cast(), len)],
        })
    }
}

/// The records of a list Windows returned, without those that cannot be
/// given back.
///
/// # Safety
/// `list` is NULL or a list of records in UTF-8 form that is not freed.
unsafe fn records(list: *const wd::DNS_RECORDA) -> Vec<Record> {
    let mut out = Vec::new();
    let mut at = list;
    while !at.is_null() && out.len() < RECORDS_MAX {
        // SAFETY: a record of the list (the caller's promise).
        let (r, name, data) = unsafe { (&*at, bytes((*at).pName), data(at)) };
        if let (Some(name), Some(data)) = (name, data) {
            out.push(Record {
                // SAFETY: both members of the union are the same 32 bits.
                section: match unsafe { r.Flags.DW } & 3 {
                    2 => Section::Authority,
                    3 => Section::Additional,
                    // Also a name Windows knows itself (0): this PC's, a
                    // literal address.
                    _ => Section::Answer,
                },
                name,
                rtype: r.wType,
                ttl: r.dwTtl,
                data,
            });
        }
        at = r.pNext;
    }
    out
}

windows::core::link!("kernel32.dll" "system" fn IdnToAscii(flags: u32, name: *const u16, len: i32, out: *mut u16, size: i32) -> i32);

/// `name` as `GetAddrInfoW` sends it: a name that is not ASCII in its IDNA
/// form, which `DnsQuery_UTF8` does not make by itself.
fn ascii(name: &str) -> Option<String> {
    if name.is_ascii() {
        return Some(name.to_string());
    }
    let wide: Vec<u16> = name.encode_utf16().collect();
    let mut out = [0u16; 256];
    // SAFETY: both buffers have the lengths given; neither is kept.
    let n = unsafe {
        IdnToAscii(
            0,
            wide.as_ptr(),
            i32::try_from(wide.len()).ok()?,
            out.as_mut_ptr(),
            out.len() as i32,
        )
    };
    let out = out.get(..usize::try_from(n).ok()?)?;
    (n > 0).then(|| String::from_utf16_lossy(out))
}

fn query_once(name: &[u8], rtype: u16, bypass: bool) -> Result<Vec<Record>, DnsError> {
    let options = if bypass {
        wd::DNS_QUERY_BYPASS_CACHE
    } else {
        wd::DNS_QUERY_STANDARD
    };
    let mut list: *mut wd::DNS_RECORDA = core::ptr::null_mut();
    // SAFETY: `name` ends in a NUL; `list` receives the records, which are
    // freed below.
    let r = unsafe {
        wd::DnsQuery_UTF8(
            PCSTR(name.as_ptr()),
            wd::DNS_TYPE(rtype),
            options,
            None,
            &mut list,
            None,
        )
    };
    let out = if r.0 == 0 {
        // SAFETY: the list Windows just returned.
        Ok(unsafe { records(list) })
    } else {
        Err(r.0)
    };
    // SAFETY: the list returned above (or NULL), freed once; nothing of it
    // is kept.
    unsafe { wd::DnsFree(Some(list as *const _), wd::DnsFreeRecordList) };
    out
}

/// Asks Windows for the records of `name` (with dots, no last one) and
/// waits for the answer. `bypass` passes Windows' cache by; its hosts file
/// is read either way.
pub fn query(name: &str, rtype: u16, bypass: bool) -> Result<Vec<Record>, DnsError> {
    let mut n = ascii(name).ok_or(INVALID_NAME)?.into_bytes();
    // An address is looked up as getaddrinfo does, with the PC's suffixes
    // for a short name. Everything else is the name as it stands, which a
    // last dot says (DNS_QUERY_TREAT_AS_FQDN would say it too).
    if !matches!(rtype, 1 | 28) || n.is_empty() {
        n.push(b'.');
    }
    n.push(0);
    let start = Instant::now();
    match query_once(&n, rtype, bypass) {
        // From its cache Windows gives "no such name" as a timeout, at
        // once. The real answer is the server's.
        Err(TIMEOUT) if !bypass && start.elapsed() < Duration::from_secs(1) => {
            query_once(&n, rtype, true)
        }
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inet::dnsmsg::{self, Query, tests as msg};

    /// Windows' records for a message with one record of type `rtype` and
    /// data `rd`: what `DnsQuery_UTF8` gives, without a network.
    fn through_windows(rtype: u16, rd: &[u8]) -> Vec<Record> {
        let mut m = msg::query(1, "a.example", rtype);
        // An answer with one record; the header is in the PC's byte order.
        m[2] = 0x80;
        m[4..8].copy_from_slice(&[1, 0, 1, 0]);
        m.extend_from_slice(&[0xc0, 12]);
        m.extend_from_slice(&rtype.to_be_bytes());
        m.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
        m.extend_from_slice(&(rd.len() as u16).to_be_bytes());
        m.extend_from_slice(rd);
        let mut aligned = vec![0u64; m.len().div_ceil(8)];
        for (i, b) in m.iter().enumerate() {
            aligned[i / 8] |= u64::from(*b) << (8 * (i % 8));
        }
        let mut list = core::ptr::null_mut();
        // SAFETY: a message of the given length in an aligned buffer; the
        // list is freed below.
        let e = unsafe {
            wd::DnsExtractRecordsFromMessage_UTF8(
                aligned.as_ptr().cast(),
                m.len() as u16,
                &mut list,
            )
        };
        assert_eq!(e, 0, "type {rtype}");
        // SAFETY: the list Windows returned, freed once after its use.
        unsafe {
            let out = records(list);
            wd::DnsFree(Some(list as *const _), wd::DnsFreeRecordList);
            out
        }
    }

    /// Each type: out of a message through Windows' structures and back
    /// into a message, byte for byte.
    #[test]
    fn record_data_survives_windows() {
        let q = Query::parse(&msg::query(1, "a.example", 1)).unwrap();
        let cases: &[(u16, &[u8])] = &[
            (1, &[1, 2, 3, 4]),
            (28, &[0x20, 1, 13, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9]),
            (2, b"\x02ns\x01b\0"),
            (5, b"\x03cdn\x01b\0"),
            (12, b"\x04host\x01b\0"),
            (39, b"\x01d\x01b\0"),
            (
                6,
                b"\x01m\0\x01h\0\0\0\0\x01\0\0\0\x02\0\0\0\x03\0\0\0\x04\0\0\0\x05",
            ),
            (14, b"\x01m\0\x01e\0"),
            (17, b"\x01m\0\x01t\0"),
            (15, b"\0\x0a\x02mx\x01b\0"),
            (18, b"\0\x01\x02db\x01b\0"),
            (13, b"\x03cpu\x02os"),
            // Bytes that are no text, and an empty string.
            (16, b"\x03a\xffb\0\x05v=1 x"),
            (33, b"\0\x01\0\x02\x01\xbb\x03srv\x01b\0"),
            (35, b"\0\x01\0\x02\x01S\x03SIP\x03!a!\x01r\0"),
            (43, b"\0\x01\x08\x02abcd"),
            (52, b"\x03\x01\x01abcd"),
            // Not parsed: HTTPS with ALPN and port, its alias form, SVCB,
            // CAA, and a type nobody has.
            (65, b"\0\x01\0\0\x01\0\x03\x02h2\0\x03\0\x02\x01\xbb"),
            (65, b"\0\0\x01c\0"),
            (64, b"\0\x01\0"),
            (257, b"\0\x05issueca.test"),
            (4000, b"hello"),
        ];
        for (rtype, rd) in cases {
            let r = through_windows(*rtype, rd);
            assert_eq!(r.len(), 1, "type {rtype}");
            let m = dnsmsg::answer(&q, 0, &r, dnsmsg::MESSAGE_MAX);
            let back = msg::read(&m);
            let (section, name, t, ttl, at) = &back.records[0];
            assert_eq!(
                (*section, name.as_str(), t, *ttl),
                (Section::Answer, "a.example", rtype, 60)
            );
            assert_eq!(&m[at.clone()], *rd, "type {rtype}");
        }
        assert!(through_windows(48, &[1, 0, 3, 8, 1, 2, 3]).is_empty());
        assert!(unsupported(48));
    }

    /// Names Windows resolves without a network.
    #[test]
    fn names_of_this_pc() {
        for bypass in [false, true] {
            let r = query("localhost", 1, bypass).unwrap();
            assert_eq!(r[0].data, [Part::Bytes(vec![127, 0, 0, 1])]);
        }
        assert_eq!(query("a b", 1, false), Err(9560));
        assert_eq!(
            ascii("b\u{fc}cher.example").unwrap(),
            "xn--bcher-kva.example"
        );
        assert_eq!(ascii(&"\u{fc}".repeat(300)), None);
    }
}
