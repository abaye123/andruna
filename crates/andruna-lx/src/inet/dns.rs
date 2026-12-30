//! The resolver: netd's DNS proxy protocol at `/dev/socket/dnsproxyd`,
//! answered from Windows' resolver (`GetAddrInfoW`, `GetNameInfoW`).
//! ADR 0065.
//!
//! bionic sends `getaddrinfo`, `gethostbyname` and `gethostbyaddr` to the
//! proxy when its netd client library gives it the proxy's descriptor
//! (`dnsOpenProxy`): one command of space-separated words ending in a NUL
//! byte, then it reads the answer until the connection closes:
//!
//! - `getaddrinfo <host> <service> <flags> <family> <socktype> <protocol>
//!   [<netid>]` (`^` for a missing host or service, `-1` for no hint):
//!   `222\0`, then per address the big-endian 32-bit values 1, flags,
//!   family, socket type, protocol, the `sockaddr` length and bytes, the
//!   canonical name's length (with its NUL, 0 for none) and bytes, and a
//!   final 0.
//! - `gethostbyname <netid> <name> <family>` and
//!   `gethostbyaddr <address> <length> <family> <netid>`: `222\0` and a
//!   serialized `hostent` (name, aliases, address type, address length,
//!   addresses; strings and lists as big-endian lengths and bytes, each
//!   list ended by a 0 length).
//!
//! - `resnsend <netid> <flags> <base64>` (`android.net.DnsResolver`,
//!   `android_res_nsend`): a DNS query message. The answer has no status
//!   text: a big-endian 32-bit value, a negative errno or the response
//!   code, and after a response code the big-endian length and bytes of the
//!   answer message ([`resnsend`]).
//!
//! A failure of the others is `401\0`, a big-endian length 4 and the `EAI_*` (or
//! `h_errno`) value; bionic reports `EAI_NODATA` / `HOST_NOT_FOUND`
//! whatever the value.
//!
//! With all connections through the user's proxy (ADR 0289) no name goes to
//! Windows' resolver: a host has one address, made up for its name
//! ([`through`]), and other questions are refused.
//!
//! A process without network access (an app without `INTERNET`, whose
//! AppContainer has no `internetClient` capability) cannot connect to the
//! proxy: the connection fails with `EACCES`, as netd's socket refuses an
//! app outside the `inet` group. bionic then falls back to its own
//! resolver, which finds names in `/system/etc/hosts` (`localhost`) and
//! fails for the rest (no name server is configured, and it could not
//! open an internet socket anyway): the app sees `EAI_NODATA` (Java's `UnknownHostException`), as on Android
//! (ADR 0100).

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::dnsmsg::{self, Query, Record, Section};
use super::through::{self, Asked};
use super::{from_win, linux_sockaddr};
use crate::errno::SysResult;
use crate::fd::OpenFile;
use crate::linux::errno::{
    EACCES, EBUSY, ECONNREFUSED, EILSEQ, EINVAL, EIO, EMSGSIZE, ENETUNREACH, ENOMEM, ESRCH,
    ETIMEDOUT,
};
use crate::linux::fcntl::O_RDWR;
use crate::socket::{MSG_NOSIGNAL, SendAnc, Socket};
use crate::sys::dns::{self as windns, DnsError};
use crate::sys::net as os;

/// Where bionic's netd client connects.
pub const PROXY_PATH: &str = "/dev/socket/dnsproxyd";

/// Serves the proxy at [`PROXY_PATH`] in this process. The host calls it
/// once at start-up. As netd's socket (owned by the `inet` group), it
/// refuses a process without network access with `EACCES`
/// ([`super::check_access`], ADR 0100).
pub fn register() -> SysResult<()> {
    crate::socket::register_restricted_service(PROXY_PATH, serve, super::check_access)
}

const QUERY_RESULT: &[u8; 4] = b"222\0";
const OPERATION_FAILED: &[u8; 4] = b"401\0";
const COMMAND_NOT_RECOGNIZED: &[u8; 4] = b"500\0";

// bionic's netdb.h.
const AI_MASK: i32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x100 | 0x400 | 0x800;
const EAI_AGAIN: i32 = 2;
const EAI_BADFLAGS: i32 = 3;
const EAI_FAIL: i32 = 4;
const EAI_FAMILY: i32 = 5;
const EAI_MEMORY: i32 = 6;
const EAI_NODATA: i32 = 7;
const EAI_NONAME: i32 = 8;
const EAI_SERVICE: i32 = 9;
const EAI_SOCKTYPE: i32 = 10;
const HOST_NOT_FOUND: i32 = 1;

const AF_UNSPEC: i32 = 0;
const AF_INET: i32 = 2;
const AF_INET6: i32 = 10;
const WIN_AF_INET6: i32 = 23;

/// The longest command, as netd's listener reads it.
const COMMAND_MAX: usize = 4096;

/// Asks for the records of a name and type; the flag passes the cache by.
pub(super) type Ask = fn(&str, u16, bool) -> Result<Vec<Record>, DnsError>;

/// One connection: reads the command, writes the answer, closes.
fn serve(conn: Socket) {
    serve_with(conn, windns::query);
}

pub(super) fn serve_with(conn: Socket, ask: Ask) {
    let file = OpenFile::new(Box::new(conn), O_RDWR);
    let Some(s) = file.downcast::<Socket>() else {
        return;
    };
    let mut cmd = Vec::new();
    while !cmd.contains(&0) && cmd.len() < COMMAND_MAX {
        match s.recv(&file, COMMAND_MAX, 0) {
            Ok(r) if !r.data.is_empty() => cmd.extend_from_slice(&r.data),
            _ => return,
        }
    }
    let end = cmd.iter().position(|&b| b == 0);
    let reply = match cmd.strip_prefix(b"resnsend ") {
        Some(_) if end.is_none() => (-EMSGSIZE).to_be_bytes().to_vec(),
        Some(args) => resnsend(&args[..end.unwrap_or(0) - 9], ask),
        None => answer(&cmd[..end.unwrap_or(cmd.len())]),
    };
    let _ = s.send(&file, &reply, SendAnc::default(), None, MSG_NOSIGNAL);
}

fn be(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn failed(code: i32) -> Vec<u8> {
    let mut v = OPERATION_FAILED.to_vec();
    be(&mut v, 4);
    v.extend_from_slice(&code.to_ne_bytes());
    v
}

/// The `EAI_*` value of a `GetAddrInfoW` failure.
fn eai_of(e: i32) -> i32 {
    match e {
        // WSAHOST_NOT_FOUND
        11001 => EAI_NONAME,
        // WSATRY_AGAIN
        11002 => EAI_AGAIN,
        // WSANO_RECOVERY
        11003 => EAI_FAIL,
        // WSANO_DATA
        11004 => EAI_NODATA,
        // WSAEAFNOSUPPORT
        10047 => EAI_FAMILY,
        // WSAESOCKTNOSUPPORT
        10044 => EAI_SOCKTYPE,
        // WSATYPE_NOT_FOUND
        10109 => EAI_SERVICE,
        // WSAEINVAL
        10022 => EAI_BADFLAGS,
        // WSA_NOT_ENOUGH_MEMORY
        8 => EAI_MEMORY,
        _ => EAI_FAIL,
    }
}

fn win_family(linux: i32) -> Option<i32> {
    match linux {
        -1 | AF_UNSPEC => Some(0),
        AF_INET => Some(2),
        AF_INET6 => Some(WIN_AF_INET6),
        _ => None,
    }
}

fn arg<'a>(words: &[&'a str], i: usize) -> Option<&'a str> {
    words.get(i).copied().filter(|w| *w != "^")
}

fn num(words: &[&str], i: usize) -> Option<i32> {
    words.get(i)?.parse().ok()
}

/// The answer to one proxy command (without its NUL) other than
/// `resnsend`.
pub fn answer(cmd: &[u8]) -> Vec<u8> {
    let Ok(text) = core::str::from_utf8(cmd) else {
        return COMMAND_NOT_RECOGNIZED.to_vec();
    };
    let words: Vec<&str> = text.split(' ').collect();
    match words.first().copied() {
        Some("getaddrinfo") => getaddrinfo(&words).unwrap_or_else(|| failed(EAI_FAIL)),
        Some("gethostbyname") => gethostbyname(&words).unwrap_or_else(|| failed(HOST_NOT_FOUND)),
        Some("gethostbyaddr") => gethostbyaddr(&words).unwrap_or_else(|| failed(HOST_NOT_FOUND)),
        _ => COMMAND_NOT_RECOGNIZED.to_vec(),
    }
}

fn getaddrinfo(w: &[&str]) -> Option<Vec<u8>> {
    let (host, service) = (arg(w, 1), arg(w, 2));
    let (flags, family, socktype, protocol) = (num(w, 3)?, num(w, 4)?, num(w, 5)?, num(w, 6)?);
    let flags = if flags == -1 { 0 } else { flags };
    if flags & !AI_MASK != 0 {
        return Some(failed(EAI_BADFLAGS));
    }
    let Some(wfam) = win_family(family) else {
        return Some(failed(EAI_FAMILY));
    };
    let hints = (flags, wfam, socktype.max(0), protocol.max(0));
    let list = match addresses(host, service, hints) {
        Ok(l) => l,
        Err(e) => return Some(failed(e)),
    };
    let mut out = QUERY_RESULT.to_vec();
    let mut canon_sent = false;
    for ai in list {
        let Some(addr) = from_win(&ai.addr) else {
            continue;
        };
        let sa = linux_sockaddr(&addr);
        be(&mut out, 1);
        be(&mut out, flags);
        be(&mut out, if addr.is_ipv4() { AF_INET } else { AF_INET6 });
        be(&mut out, ai.socktype);
        be(&mut out, ai.protocol);
        be(&mut out, sa.len() as i32);
        out.extend_from_slice(&sa);
        // The canonical name comes with the first address, as Linux.
        match ai.canonname.filter(|_| !canon_sent) {
            Some(c) => {
                canon_sent = true;
                be(&mut out, c.len() as i32 + 1);
                out.extend_from_slice(c.as_bytes());
                out.push(0);
            }
            None => be(&mut out, 0),
        }
    }
    be(&mut out, 0);
    Some(out)
}

/// The addresses of `host`, or the `EAI_*` value. With all connections
/// through the proxy Windows only reads and writes numbers.
fn addresses(
    host: Option<&str>,
    service: Option<&str>,
    mut hints: (i32, i32, i32, i32),
) -> Result<Vec<os::AddrInfo>, i32> {
    const AI_NUMERICHOST: i32 = 0x4;
    let ask = |h, hints| os::getaddrinfo(h, service, hints).map_err(eai_of);
    let Some(name) = host.filter(|_| through::required()) else {
        return ask(host, hints);
    };
    let there = match through::asked(name) {
        // Windows answers it by itself.
        Asked::Here if name.trim_end_matches('.').eq_ignore_ascii_case("localhost") => {
            return ask(host, hints);
        }
        Asked::There(n) if hints.0 & AI_NUMERICHOST == 0 => n,
        Asked::Nowhere => return Err(EAI_NONAME),
        Asked::Here | Asked::There(_) => {
            hints.0 |= AI_NUMERICHOST;
            return ask(host, hints);
        }
    };
    let a = through::address_of(&there).ok_or(EAI_AGAIN)?;
    hints.0 |= AI_NUMERICHOST;
    let mut list = ask(Some(&a.to_string()), hints)?;
    for ai in &mut list {
        if let Some(c) = &mut ai.canonname {
            c.clone_from(&there);
        }
    }
    Ok(list)
}

/// A serialized `hostent`.
fn hostent(name: &str, family: i32, addrs: &[IpAddr]) -> Vec<u8> {
    let mut out = QUERY_RESULT.to_vec();
    be(&mut out, name.len() as i32 + 1);
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    // No aliases.
    be(&mut out, 0);
    be(&mut out, family);
    be(&mut out, if family == AF_INET { 4 } else { 16 });
    for a in addrs {
        let b = match a {
            IpAddr::V4(v) => v.octets().to_vec(),
            IpAddr::V6(v) => v.octets().to_vec(),
        };
        be(&mut out, b.len() as i32);
        out.extend_from_slice(&b);
    }
    be(&mut out, 0);
    out
}

fn gethostbyname(w: &[&str]) -> Option<Vec<u8>> {
    let name = arg(w, 2)?;
    let family = num(w, 3)?;
    if family != AF_INET && family != AF_INET6 {
        return None;
    }
    // AI_CANONNAME; one socket type so that each address comes once.
    let hints = (0x2, win_family(family)?, 1, 0);
    let list = addresses(Some(name), None, hints).ok()?;
    let canon = list.iter().find_map(|a| a.canonname.clone());
    let mut addrs: Vec<IpAddr> = Vec::new();
    for ai in &list {
        if let Some(a) = from_win(&ai.addr).map(|a| a.ip())
            && !addrs.contains(&a)
        {
            addrs.push(a);
        }
    }
    if addrs.is_empty() {
        return None;
    }
    Some(hostent(canon.as_deref().unwrap_or(name), family, &addrs))
}

fn gethostbyaddr(w: &[&str]) -> Option<Vec<u8>> {
    let ip: IpAddr = arg(w, 1)?.parse().ok()?;
    let family = num(w, 3)?;
    let ok = matches!(
        (ip, family),
        (IpAddr::V4(_), AF_INET) | (IpAddr::V6(_), AF_INET6)
    );
    if !ok {
        return None;
    }
    if through::required() && !ip.to_canonical().is_loopback() {
        return Some(hostent(&through::name_of(ip)?, family, &[ip]));
    }
    let sa = super::win_sockaddr(&SocketAddr::new(ip, 0));
    let name = os::host_name_of(&sa).ok()?;
    Some(hostent(&name, family, &[ip]))
}

// ---- resnsend ----------------------------------------------------------------

// android/multinetwork.h's ResNsendFlags. A query is sent as Windows sends
// it: there is no way to ask for one try only (ANDROID_RESOLV_NO_RETRY, 1),
// nor to keep an answer out of Windows' cache; ANDROID_RESOLV_NO_CACHE_STORE
// has only the other half of its meaning, not to look there.
const NO_CACHE_STORE: u32 = 1 << 1;
const NO_CACHE_LOOKUP: u32 = 1 << 2;

/// The most queries of one app at a time, as netd's limit for a user id.
/// It also bounds the threads of queries an app gave up: Windows' call
/// cannot be ended early, its thread stays until Windows answers.
pub(super) const QUERIES_MAX: usize = 256;

pub(super) static QUERIES: AtomicUsize = AtomicUsize::new(0);

/// A query under way.
pub(super) struct Slot(&'static AtomicUsize);

impl Slot {
    pub(super) fn take(count: &'static AtomicUsize) -> Option<Self> {
        let slot = Self(count);
        // Given back by the drop when there was none left.
        (count.fetch_add(1, Ordering::Relaxed) < QUERIES_MAX).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Base64 (RFC 4648) with its padding, as bionic's `b64_ntop` writes it.
pub(super) fn base64(text: &[u8]) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let pad = text.iter().rev().take_while(|&&b| b == b'=').count();
    let digits = &text[..text.len() - pad];
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut have) = (0u32, 0);
    for &b in digits {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6 | u32::from(v)) & 0xffff;
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    // One "=" for two bytes left over, two for one; the bits after them
    // are zero.
    let whole = pad <= 2 && have == 2 * pad && bits & ((1 << have) - 1) == 0;
    whole.then_some(out)
}

/// What a query that Windows could not answer with records comes to: the
/// server's response code, or the errno.
pub(super) fn failure(e: DnsError) -> Result<u8, i32> {
    match e {
        // DNS_ERROR_RCODE_*: FORMERR to NOTZONE.
        9001..=9010 => Ok((e - 9000) as u8),
        // DNS_INFO_NO_RECORDS: the name exists, not with this type.
        9501 => Ok(0),
        windns::TIMEOUT | 10060 => Err(ETIMEDOUT),
        // DNS_ERROR_NO_DNS_SERVERS: netd's answer without a name server.
        9852 => Err(ESRCH),
        // ERROR_NETWORK_UNREACHABLE, ERROR_HOST_UNREACHABLE, WSAENETDOWN,
        // WSAENETUNREACH, WSAEHOSTUNREACH.
        1231 | 1232 | 10050 | 10051 | 10065 => Err(ENETUNREACH),
        // ERROR_CONNECTION_REFUSED, WSAECONNREFUSED; RPC_S_SERVER_UNAVAILABLE
        // and EPT_S_NOT_REGISTERED: Windows' DNS client does not run.
        1225 | 10061 | 1722 | 1753 => Err(ECONNREFUSED),
        // A name or query Windows does not send: ERROR_INVALID_PARAMETER,
        // DNS_ERROR_INVALID_NAME, DNS_ERROR_INVALID_NAME_CHAR.
        windns::INVALID_NAME | 87 | 9552 | 9560 => Err(EINVAL),
        // ERROR_ACCESS_DENIED, WSAEACCES.
        5 | 10013 => Err(EACCES),
        // ERROR_NOT_ENOUGH_MEMORY, ERROR_OUTOFMEMORY.
        8 | 14 => Err(ENOMEM),
        _ => Err(EIO),
    }
}

/// Windows found the addresses of a short name with a suffix of the PC, or
/// of a name in its IDNA form: they are the answer for the name that was
/// asked, as from `getaddrinfo`.
fn own_name(q: &Query, records: &mut [Record]) {
    let same = |r: &Record| {
        let n = r.name.strip_suffix(b".").unwrap_or(&r.name);
        n.eq_ignore_ascii_case(q.name.as_bytes())
    };
    let answers = || records.iter().filter(|r| r.section == Section::Answer);
    if !matches!(q.qtype, dnsmsg::TYPE_A | dnsmsg::TYPE_AAAA) || answers().any(same) {
        return;
    }
    let Some(first) = answers().next().map(|r| r.name.clone()) else {
        return;
    };
    for r in records {
        if r.section == Section::Answer && r.name.eq_ignore_ascii_case(&first) {
            r.name = q.name.clone().into_bytes();
        }
    }
}

/// The response code and the records for a query that no resolver gets
/// (ADR 0289); `None` for this PC itself, which Windows answers.
fn made_up(q: &Query) -> Option<(u8, Vec<Record>)> {
    const NXDOMAIN: u8 = 3;
    const REFUSED: u8 = 5;
    let address = matches!(q.qtype, dnsmsg::TYPE_A | dnsmsg::TYPE_AAAA);
    let name = match through::asked(&q.name) {
        Asked::Here
            if address
                && q.name
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case("localhost") =>
        {
            return None;
        }
        _ if !address => {
            through::refuse(through::Refused::Lookup);
            return Some((REFUSED, Vec::new()));
        }
        Asked::There(n) => n,
        Asked::Here | Asked::Nowhere => return Some((NXDOMAIN, Vec::new())),
    };
    // Every host has an IPv4 address and no other.
    if q.qtype == dnsmsg::TYPE_AAAA {
        return Some((0, Vec::new()));
    }
    let Some(a) = through::address_of(&name) else {
        return Some((REFUSED, Vec::new()));
    };
    Some((
        0,
        vec![Record {
            section: Section::Answer,
            name: q.name.clone().into_bytes(),
            rtype: dnsmsg::TYPE_A,
            ttl: 60,
            data: vec![dnsmsg::Part::Bytes(a.octets().to_vec())],
        }],
    ))
}

/// The response code and the answer message for a query message.
fn resolve(message: &[u8], flags: u32, ask: Ask) -> Result<(u8, Vec<u8>), i32> {
    let q = Query::parse(message).map_err(|_| EINVAL)?;
    if through::required()
        && q.qclass == dnsmsg::CLASS_IN
        && let Some((rcode, records)) = made_up(&q)
    {
        let m = dnsmsg::answer(&q, rcode, &records, dnsmsg::MESSAGE_MAX);
        return Ok((rcode, m));
    }
    let (rcode, records) = if q.qclass != dnsmsg::CLASS_IN || windns::unsupported(q.qtype) {
        (dnsmsg::RCODE_NOTIMP, Vec::new())
    } else {
        let _slot = Slot::take(&QUERIES).ok_or(EBUSY)?;
        match ask(
            &q.name,
            q.qtype,
            flags & (NO_CACHE_LOOKUP | NO_CACHE_STORE) != 0,
        ) {
            Ok(mut records) => {
                own_name(&q, &mut records);
                (0, records)
            }
            Err(e) => (failure(e)?, Vec::new()),
        }
    };
    Ok((
        rcode,
        dnsmsg::answer(&q, rcode, &records, dnsmsg::MESSAGE_MAX),
    ))
}

/// The answer to `resnsend` with the words `args`. The network id is not
/// used: the guest checked that the network exists, and Windows resolves
/// for all of them alike.
pub(super) fn resnsend(args: &[u8], ask: Ask) -> Vec<u8> {
    let run = || {
        let text = core::str::from_utf8(args).map_err(|_| EINVAL)?;
        let words: Vec<&str> = text.split(' ').collect();
        let [netid, flags, message] = words[..] else {
            return Err(EINVAL);
        };
        netid.parse::<u32>().map_err(|_| EINVAL)?;
        let flags = flags.parse::<u32>().map_err(|_| EINVAL)?;
        resolve(&base64(message.as_bytes()).ok_or(EILSEQ)?, flags, ask)
    };
    let mut out = Vec::new();
    match run() {
        Ok((rcode, message)) => {
            be(&mut out, i32::from(rcode));
            be(&mut out, message.len() as i32);
            out.extend_from_slice(&message);
        }
        Err(e) => be(&mut out, -e),
    }
    out
}
