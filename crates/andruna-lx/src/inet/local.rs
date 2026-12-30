//! The local network and whether the app may use it (ADR 0247).
//!
//! Android 17 asks for `ACCESS_LOCAL_NETWORK` before an app that targets it
//! reaches devices around the PC. sysd holds the answer. Windows enforces a
//! refusal on networks the user marked private: the process's token then has
//! no `privateNetworkClientServer`. On a network marked public Windows counts
//! those devices as the internet, and the check here is the only one; it
//! covers everything that goes through lx (Java, bionic, the app's own native
//! code), not code that calls Windows itself.
//!
//! What a refused app sees is Android's: a TCP connection times out
//! (`ETIMEDOUT`, here at once), a datagram fails with `EPERM`, and what
//! devices send to the app does not arrive.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::sys::net as os;
use crate::sys::netif::{self, Adapter};
use crate::util::lock;

/// What the app may do on the local network now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Allowed,
    /// Allowed after this process started: Windows gives a process its
    /// network capabilities only at its start, so sysd makes the TCP
    /// connections, and datagrams go only where Windows lets them.
    ThroughHost,
    Refused,
}

/// What to do when the user has not answered yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Nothing: something arrived that the app did not ask for.
    No,
    /// Have the user asked and go on.
    Start,
    /// Have the user asked and wait for the answer.
    Wait,
}

/// Who knows whether the app may use the local network: the host process,
/// which asks sysd.
pub trait Gate: Send + Sync {
    /// The answer now; `None`: there is none yet.
    fn access(&self, ask: Ask) -> Option<Access>;

    /// Connects a TCP socket of a Linux family to a local address outside
    /// the container: as [`super::LoopbackConnector`]'s answer.
    fn connect(&self, family: i32, target: SocketAddr) -> Result<Vec<u8>, i32>;
}

static GATE: OnceLock<Box<dyn Gate>> = OnceLock::new();

/// Installs the process's [`Gate`]; false when it has one.
pub fn set_gate(g: Box<dyn Gate>) -> bool {
    GATE.set(g).is_ok()
}

/// The process's gate.
pub(super) fn gate() -> Option<&'static dyn Gate> {
    GATE.get().map(|g| &**g)
}

/// The app may use the local network. Stays so: taking the permission back
/// ends the process.
static OPEN: AtomicBool = AtomicBool::new(false);

/// Whether an address needs no look: everything is allowed.
pub(super) fn open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

/// Whether something `peer` sent to the app is kept from it.
pub(super) fn drops(peer: &SocketAddr) -> bool {
    !open()
        && is_local(peer)
        && !matches!(access(Ask::No), Some(Access::Allowed | Access::ThroughHost))
}

/// The app's access now. A process without a gate (a program an app started,
/// ADR 0225) has what its token has, and one outside a container everything.
pub(super) fn access(ask: Ask) -> Option<Access> {
    static TOKEN: OnceLock<bool> = OnceLock::new();
    let Some(g) = gate() else {
        // Not kept in `OPEN`: a gate that is installed later decides.
        return Some(
            if *TOKEN.get_or_init(|| os::app_container_private_network().unwrap_or(true)) {
                Access::Allowed
            } else {
                Access::Refused
            },
        );
    };
    let a = g.access(ask);
    if a == Some(Access::Allowed) {
        OPEN.store(true, Ordering::Relaxed);
    }
    a
}

const PORT_DNS: u16 = 53;
const PORT_DNS_TLS: u16 = 853;

fn in_v4(a: Ipv4Addr, net: [u8; 4], prefix: u32) -> bool {
    (u32::from(a) ^ u32::from(Ipv4Addr::from(net))) >> (32 - prefix) == 0
}

fn in_v6(a: Ipv6Addr, net: Ipv6Addr, prefix: u8) -> bool {
    match prefix {
        0 => true,
        p => (u128::from(a) ^ u128::from(net)) >> (128 - u32::from(p.min(128))) == 0,
    }
}

/// Android's IPv4 ranges of the local network: private addresses, carrier
/// NAT, link-local, multicast and the limited broadcast.
fn v4_local(a: Ipv4Addr) -> bool {
    in_v4(a, [10, 0, 0, 0], 8)
        || in_v4(a, [172, 16, 0, 0], 12)
        || in_v4(a, [192, 168, 0, 0], 16)
        || in_v4(a, [100, 64, 0, 0], 10)
        || in_v4(a, [169, 254, 0, 0], 16)
        || in_v4(a, [224, 0, 0, 0], 4)
        || a.is_broadcast()
}

/// Whether `target` is on the local network, with the PC's `adapters`
/// (`None`: they could not be read).
///
/// The PC itself is not (its own addresses and loopback have rules of their
/// own, ADR 0101), and neither are its DNS servers at their ports, as on
/// Android. IPv4 private addresses count also when they are not on a network
/// the PC is connected to: they are behind a device of the home network.
/// IPv6 addresses are local by their kind (link-local, unique local,
/// multicast) or when they are in the network of an adapter; without the
/// adapters nothing says so, and every IPv6 address counts as local.
pub fn is_local_with(target: &SocketAddr, adapters: Option<&[Adapter]>) -> bool {
    let ip = target.ip().to_canonical();
    if ip.is_loopback() || ip.is_unspecified() {
        return false;
    }
    let up = || adapters.unwrap_or_default().iter().filter(|a| a.up);
    let by_kind = match ip {
        IpAddr::V4(a) => v4_local(a),
        IpAddr::V6(a) => {
            a.is_multicast()
                || in_v6(a, Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10)
                || in_v6(a, Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7)
                || adapters.is_none()
        }
    };
    // Also a public address in the network of an adapter, as its devices
    // have with IPv6; not through a gateway, a tunnel or a modem.
    let on_link = || {
        up().filter(|a| !point_to_point(a)).any(|a| {
            a.addresses.iter().any(|&(own, prefix)| match (own, ip) {
                (IpAddr::V6(o), IpAddr::V6(t)) => prefix != 0 && in_v6(t, o, prefix),
                _ => false,
            })
        })
    };
    if !by_kind && !on_link() {
        return false;
    }
    let own = up().any(|a| a.addresses.iter().any(|(o, _)| *o == ip));
    let resolver =
        matches!(target.port(), PORT_DNS | PORT_DNS_TLS) && up().any(|a| a.dns.contains(&ip));
    !own && !resolver
}

/// Whether the adapter is a VPN or a mobile connection, which have no
/// devices around the PC (PPP, proprietary virtual, tunnel, mobile).
fn point_to_point(a: &Adapter) -> bool {
    matches!(a.if_type, 23 | 53 | 131 | 243 | 244)
}

/// How long the list of adapters is used again.
const ADAPTERS_FOR: Duration = Duration::from_secs(1);

/// Calls `f` with the PC's adapters, as they were within [`ADAPTERS_FOR`];
/// `None` when they cannot be read.
fn with_adapters<R>(f: impl FnOnce(Option<&[Adapter]>) -> R) -> R {
    static CACHE: Mutex<Option<(Instant, Vec<Adapter>)>> = Mutex::new(None);
    let mut c = lock(&CACHE);
    if c.as_ref().is_none_or(|(at, _)| at.elapsed() > ADAPTERS_FOR) {
        *c = netif::adapters().ok().map(|a| (Instant::now(), a));
    }
    f(c.as_ref().map(|(_, a)| a.as_slice()))
}

/// [`is_local_with`] the PC's adapters as they are now.
pub fn is_local(target: &SocketAddr) -> bool {
    let ip = target.ip().to_canonical();
    // The common case needs no look at the adapters.
    if let IpAddr::V4(a) = ip
        && !v4_local(a)
    {
        return false;
    }
    with_adapters(|a| is_local_with(target, a))
}

/// [`is_own`] for each packet: the adapters may be a second old.
pub fn is_own_lately(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified() || with_adapters(|l| own_among(ip, l))
}

fn own_among(ip: IpAddr, adapters: Option<&[Adapter]>) -> bool {
    adapters.is_none_or(|l| l.iter().any(|a| a.addresses.iter().any(|(o, _)| *o == ip)))
}

/// Whether `target` is neither this PC nor on its local network, for
/// [`super::through`]: what cannot be known is, unlike in [`is_local`], and
/// so is a name server at its ports.
pub(super) fn beyond(target: &SocketAddr) -> bool {
    with_adapters(|a| beyond_with(target, a.unwrap_or_default()))
}

fn beyond_with(target: &SocketAddr, adapters: &[Adapter]) -> bool {
    if own_among(target.ip(), Some(adapters)) {
        return false;
    }
    matches!(target.port(), PORT_DNS | PORT_DNS_TLS) || !is_local_with(target, Some(adapters))
}

/// Whether `ip` is an address of this PC; an error counts as yes.
pub fn is_own(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified() || own_among(ip, netif::adapters().ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(if_type: u32, addresses: &[(&str, u8)], dns: &[&str]) -> Adapter {
        Adapter {
            index: 1,
            if_type,
            up: true,
            gateway: true,
            multicast: true,
            mtu: 1500,
            addresses: addresses
                .iter()
                .map(|(a, p)| (a.parse().unwrap(), *p))
                .collect(),
            dns: dns.iter().map(|d| d.parse().unwrap()).collect(),
        }
    }

    fn local(target: &str, adapters: Option<&[Adapter]>) -> bool {
        is_local_with(&target.parse().unwrap(), adapters)
    }

    #[test]
    fn the_local_network_is_androids() {
        let home = [
            adapter(
                71,
                &[
                    ("192.168.1.20", 24),
                    ("2001:db8:1::20", 64),
                    ("fe80::20", 64),
                ],
                &["192.168.1.1", "2001:db8:1::1"],
            ),
            adapter(53, &[("10.8.0.2", 24), ("2001:db8:9::2", 64)], &[]),
        ];
        for t in [
            "192.168.1.1:80",
            "192.168.7.7:80",
            "10.0.0.1:443",
            "172.16.0.1:1",
            "172.31.255.255:1",
            "100.64.0.1:1",
            "169.254.3.4:1",
            "224.0.0.251:5353",
            "239.255.255.250:1900",
            "255.255.255.255:9",
            "[fe80::1]:80",
            "[fd00::1]:80",
            "[ff02::fb]:5353",
            "[2001:db8:1::99]:80",
            // An IPv4 address in IPv6 clothes.
            "[::ffff:192.168.1.1]:80",
            "[::ffff:224.0.0.251]:5353",
            // A DNS server at another port.
            "192.168.1.1:5353",
        ] {
            assert!(local(t, Some(&home)), "{t}");
        }
        for t in [
            "8.8.8.8:53",
            "172.32.0.1:1",
            "172.15.0.1:1",
            "100.128.0.1:1",
            "192.169.0.1:1",
            "[2001:db8:2::1]:443",
            "[::ffff:8.8.8.8]:443",
            // Beyond a VPN is not around the PC.
            "[2001:db8:9::7]:80",
            // The PC itself.
            "127.0.0.1:80",
            "[::1]:80",
            "192.168.1.20:80",
            "[::ffff:192.168.1.20]:80",
            "[2001:db8:1::20]:80",
            // Its DNS servers.
            "192.168.1.1:53",
            "192.168.1.1:853",
            "[2001:db8:1::1]:53",
        ] {
            assert!(!local(t, Some(&home)), "{t}");
        }
    }

    /// Adapters that cannot be read make more local, not less.
    #[test]
    fn not_knowing_is_not_allowed() {
        for t in [
            "192.168.1.20:80",
            "192.168.1.1:53",
            "[2001:db8:1::99]:80",
            "[2001:db8:2::1]:443",
        ] {
            assert!(local(t, None), "{t}");
        }
        assert!(!local("8.8.8.8:443", None));
        assert!(!local("127.0.0.1:80", None));
        // No network at all.
        assert!(local("192.168.1.1:80", Some(&[])));
        assert!(!local("[2001:db8:2::1]:443", Some(&[])));
    }

    #[test]
    fn beyond_the_pc_and_its_local_network() {
        let home = [adapter(
            71,
            &[("192.168.1.20", 24), ("2001:db8:1::20", 64)],
            &["192.168.1.1"],
        )];
        let beyond = |t: &str, a: &[Adapter]| beyond_with(&t.parse().unwrap(), a);
        for t in ["192.168.1.20:53", "192.168.1.7:80", "[2001:db8:1::7]:80"] {
            assert!(!beyond(t, &home), "{t}");
        }
        for t in ["192.168.1.1:53", "192.168.1.1:853", "[2001:db8:2::7]:80"] {
            assert!(beyond(t, &home), "{t}");
        }
        // Without the adapters an address in their network is beyond.
        assert!(beyond("[2001:db8:1::7]:80", &[]) && beyond("[2001:db8:1::20]:80", &[]));
    }

    #[test]
    fn this_pcs_own_addresses() {
        assert!(is_own("127.0.0.1".parse().unwrap()));
        assert!(is_own("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_own("192.0.2.1".parse().unwrap()));
        for a in netif::adapters().unwrap() {
            for (ip, _) in a.addresses {
                assert!(is_own(ip));
                assert!(!is_local(&SocketAddr::new(ip, 80)) || !a.up, "{ip}");
            }
        }
    }
}
