//! All of an app's connections through the proxy the user gave it
//! (ADR 0289).
//!
//! Turned on once, before any guest code runs ([`require`]), and never off
//! again: sysd ends the app's processes when the user changes the choice.
//! From then on nothing leaves this PC past the proxy through lx:
//!
//! - A TCP connection is made by the host process's [`Way`] and put behind
//!   the app's descriptor when it is there. The app sees an ordinary
//!   connection in progress, and as its peer the address it asked for.
//! - What a proxy cannot carry is refused as without a route
//!   (`ENETUNREACH`): datagrams. What others send to the app is dropped,
//!   and their connections are closed.
//! - Names are not looked up. Each gets an address made up for it
//!   ([`Names`]), and a connection to that address goes to the proxy by the
//!   name.
//!
//! The app's own loopback, this PC's own addresses and, where the app may use
//! it (ADR 0247), the local network are reached as ever, but no name server
//! there: ports 53 and 853 are the proxy's too.
//!
//! This is no boundary against the app: code that calls Windows itself does
//! not come through here.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use super::local;
use crate::errno::{Errno, SysResult};
use crate::linux::errno as le;
use crate::util::lock;

/// Where a connection leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    Ip(IpAddr),
    /// The proxy looks it up.
    Name(String),
}

/// What was refused, for the log: never where it should have gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A datagram, or a datagram socket's connection.
    Datagram,
    /// Something from outside this PC and its local network.
    Incoming,
    /// A question to the resolver for something else than addresses.
    Lookup,
}

/// The host process's way through the proxy.
pub trait Way: Send + Sync {
    /// Connects a TCP socket of a Linux family, as
    /// [`super::LoopbackConnector`]'s answer. May wait.
    fn connect(&self, family: i32, host: &Host, port: u16) -> Result<Vec<u8>, i32>;

    /// Hears of each kind of refusal once.
    fn refused(&self, what: Refused);
}

static ON: AtomicBool = AtomicBool::new(false);
static WAY: OnceLock<Box<dyn Way>> = OnceLock::new();
static TOLD: AtomicU32 = AtomicU32::new(0);

/// Everything goes through the proxy from now on. Without a [`Way`] (a
/// program the app started) nothing connects.
pub fn require() {
    ON.store(true, Ordering::SeqCst);
}

/// Installs the process's [`Way`]; false when it has one.
pub fn set_way(w: Box<dyn Way>) -> bool {
    WAY.set(w).is_ok()
}

/// Whether everything goes through the proxy.
pub fn required() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Notes a refusal and gives its errno.
pub(super) fn refuse(what: Refused) -> Errno {
    let bit = 1 << what as u32;
    if TOLD.fetch_or(bit, Ordering::Relaxed) & bit == 0
        && let Some(w) = WAY.get()
    {
        w.refused(what);
    }
    Errno(le::ENETUNREACH)
}

/// Whether `target` is the proxy's to reach.
pub(super) fn takes(target: &SocketAddr) -> bool {
    required() && beyond(target)
}

/// Whether something `peer` sent to the app is kept from it.
pub(super) fn drops(peer: &SocketAddr) -> bool {
    let d = takes(peer);
    if d {
        refuse(Refused::Incoming);
    }
    d
}

/// Whether `target` is neither this PC nor on its local network. What
/// cannot be known counts as beyond.
fn beyond(target: &SocketAddr) -> bool {
    let ip = target.ip().to_canonical();
    if made_up(ip).is_some() {
        return true;
    }
    if ip.is_loopback() || ip.is_unspecified() {
        return false;
    }
    local::beyond(&SocketAddr::new(ip, target.port()))
}

/// Has the proxy lead a socket of `family` to `target`.
pub(super) fn connect(family: i32, target: &SocketAddr) -> Result<Vec<u8>, i32> {
    let ip = target.ip().to_canonical();
    let host = match made_up(ip) {
        // One that this process gave to no name: from an earlier run.
        Some(a) => Host::Name(lock(names()).name_of(a).ok_or(le::ENETUNREACH)?.into()),
        None => Host::Ip(ip),
    };
    WAY.get()
        .ok_or(le::ENETUNREACH)?
        .connect(family, &host, target.port())
}

// ---- names -------------------------------------------------------------------

/// 198.18.0.0/15, for tests between networks (RFC 2544): no host on the
/// internet has such an address.
const FIRST: u32 = 0xc612_0000;
const SIZE: u32 = 1 << 17;
/// The most names of a process. An address is never given to another name.
const NAMES_MAX: usize = 50_000;

fn made_up(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(a) if u32::from(a) & !(SIZE - 1) == FIRST => Some(a),
        _ => None,
    }
}

/// The names the app asked for and the addresses made up for them.
#[derive(Default)]
pub(super) struct Names {
    of_name: HashMap<String, Ipv4Addr>,
    of_address: HashMap<Ipv4Addr, String>,
}

pub(super) fn names() -> &'static Mutex<Names> {
    static NAMES: OnceLock<Mutex<Names>> = OnceLock::new();
    NAMES.get_or_init(Mutex::default)
}

/// What a name to be looked up is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    /// An address in some form, or this PC: no resolver is needed.
    Here,
    /// The proxy's to look up, as it is given to it.
    There(String),
    /// Nothing: no name of a host, or one of the local network (`.local`),
    /// which no proxy knows.
    Nowhere,
}

pub(super) fn asked(name: &str) -> Asked {
    let n = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
    let last = n.rsplit('.').next().unwrap_or("");
    let number = !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit());
    if n.contains(':') || number || last.starts_with("0x") || n == "localhost" {
        return Asked::Here;
    }
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    if n.len() > 253 || !n.split('.').all(label) || matches!(last, "local" | "localhost") {
        return Asked::Nowhere;
    }
    Asked::There(n)
}

impl Names {
    /// The address of `name` (as [`Asked::There`] has it). A name has the
    /// same one in the app's next run too, but for rare collisions: an
    /// address an app kept does not lead to another host. `None`: too many.
    pub fn address_of(&mut self, name: &str) -> Option<Ipv4Addr> {
        if let Some(a) = self.of_name.get(name) {
            return Some(*a);
        }
        if self.of_name.len() >= NAMES_MAX {
            return None;
        }
        // FNV-1a.
        let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        });
        let start = (hash ^ (hash >> 32)) as u32;
        // More addresses than names: one is free.
        let a = (0..SIZE)
            .map(|i| Ipv4Addr::from(FIRST | (start.wrapping_add(i) & (SIZE - 1))))
            .find(|a| !matches!(a.octets()[3], 0 | 255) && !self.of_address.contains_key(a))?;
        self.of_name.insert(name.into(), a);
        self.of_address.insert(a, name.into());
        Some(a)
    }

    pub fn name_of(&self, a: Ipv4Addr) -> Option<&str> {
        self.of_address.get(&a).map(String::as_str)
    }
}

/// The address made up for `name`, for the resolver.
pub(super) fn address_of(name: &str) -> Option<Ipv4Addr> {
    lock(names()).address_of(name)
}

/// The name an address was made up for.
pub(super) fn name_of(ip: IpAddr) -> Option<String> {
    let a = made_up(ip.to_canonical())?;
    lock(names()).name_of(a).map(String::from)
}

/// [`refuse`] as a system call's result.
pub(super) fn check_datagram(target: &SocketAddr) -> SysResult<()> {
    if takes(target) {
        return Err(refuse(Refused::Datagram));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_keeps_its_address_and_no_two_have_one() {
        let mut n = Names::default();
        let mut seen = std::collections::HashSet::new();
        for i in 0..NAMES_MAX {
            let name = format!("host{i}.example");
            let a = n.address_of(&name).unwrap();
            assert_eq!(made_up(a.into()), Some(a));
            assert!(seen.insert(a), "{name}");
            assert_eq!(n.name_of(a), Some(name.as_str()));
        }
        assert_eq!(n.address_of("one.more.example"), None);
        let first = n.address_of("host0.example").unwrap();
        // Another run, another order.
        let mut again = Names::default();
        again.address_of("else.example").unwrap();
        assert_eq!(again.address_of("host0.example"), Some(first));
        assert_eq!(again.name_of(Ipv4Addr::new(198, 18, 0, 0)), None);
    }

    #[test]
    fn what_is_looked_up_where() {
        for here in [
            "127.0.0.1",
            "127.1",
            "2130706433",
            "0x7f000001",
            "a.0x1",
            "::1",
            "fe80::1%3",
            "localhost",
            "LocalHost.",
            "1.2.3.4",
        ] {
            assert_eq!(asked(here), Asked::Here, "{here}");
        }
        for nowhere in [
            "",
            ".",
            "a..b",
            "a b",
            "printer.local",
            "a.localhost",
            "-a.example",
            "é.example",
            "a/b",
        ] {
            assert_eq!(asked(nowhere), Asked::Nowhere, "{nowhere}");
        }
        for (name, there) in [
            ("Site.Example.", "site.example"),
            ("router", "router"),
            ("_a.b-c.1x", "_a.b-c.1x"),
        ] {
            assert_eq!(asked(name), Asked::There(there.into()), "{name}");
        }
        // 253 characters are the most.
        assert!(matches!(asked(&"a.".repeat(127)), Asked::There(_)));
        assert_eq!(asked(&"a.".repeat(128)), Asked::Nowhere);
    }

    #[test]
    fn beyond_is_what_is_not_known_to_be_here() {
        let b = |t: &str| beyond(&t.parse().unwrap());
        for t in [
            "127.0.0.1:80",
            "[::1]:80",
            "[::ffff:127.0.0.1]:53",
            "0.0.0.0:1",
        ] {
            assert!(!b(t), "{t}");
        }
        for t in [
            "10.255.255.1:80",
            "[::ffff:192.168.77.1]:80",
            "224.0.0.251:5353",
        ] {
            assert!(!b(t), "{t}");
        }
        for t in [
            "192.0.2.1:80",
            "[2001:db8:ffff::1]:80",
            "198.18.0.1:80",
            "[::ffff:198.19.9.9]:80",
            // Name servers, wherever they are.
            "10.255.255.1:53",
            "192.168.77.1:853",
        ] {
            assert!(b(t), "{t}");
        }
    }
}
