//! Network interfaces as Linux shows them, from the PC's adapters
//! (ADR 0185): names, indexes, flags, addresses and the `SIOCGIF*`
//! requests of `linux/sockios.h` on internet sockets. The address list of
//! `getifaddrs` comes from [`crate::netlink`].
//!
//! The index is Windows' interface index (what `sin6_scope_id` holds on
//! both systems). Names are Android's for the kind of adapter: `lo`,
//! `wlan<n>`, `eth<n>`, `rmnet<n>` (mobile broadband) and `tun<n>` (VPNs
//! and tunnels). Numbers start at 0 with the adapters that have a default
//! gateway, then those that are connected, and a name stays with its
//! adapter for the life of the process. Hardware addresses are not given
//! (`EACCES`), as Android gives apps none.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;

use crate::errno::{Errno, SysResult};
use crate::linux::errno as le;
use crate::linux::net::AF_INET;
use crate::sys::netif::{self, Adapter};
use crate::util::{UserBuf, lock};

pub const IFF_UP: u32 = 0x1;
pub const IFF_BROADCAST: u32 = 0x2;
pub const IFF_LOOPBACK: u32 = 0x8;
pub const IFF_POINTOPOINT: u32 = 0x10;
pub const IFF_RUNNING: u32 = 0x40;
pub const IFF_MULTICAST: u32 = 0x1000;

const SIOCGIFNAME: u32 = 0x8910;
const SIOCGIFCONF: u32 = 0x8912;
const SIOCGIFFLAGS: u32 = 0x8913;
const SIOCGIFADDR: u32 = 0x8915;
const SIOCGIFBRDADDR: u32 = 0x8919;
const SIOCGIFNETMASK: u32 = 0x891b;
const SIOCGIFMTU: u32 = 0x8921;
const SIOCGIFHWADDR: u32 = 0x8927;
const SIOCGIFINDEX: u32 = 0x8933;

/// `IFNAMSIZ`.
const IFNAMSIZ: usize = 16;
/// `sizeof(struct ifreq)`: the name, then a 24-byte union.
const IFREQ: usize = 40;

// IF_TYPE_* (ipifcons.h).
const IF_TYPE_ETHERNET: u32 = 6;
const IF_TYPE_PPP: u32 = 23;
const IF_TYPE_LOOPBACK: u32 = 24;
const IF_TYPE_PROP_VIRTUAL: u32 = 53;
const IF_TYPE_WIFI: u32 = 71;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_TYPE_WWAN: u32 = 243;
const IF_TYPE_WWAN2: u32 = 244;

/// A connected network interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Iface {
    pub name: String,
    pub index: u32,
    pub flags: u32,
    pub mtu: u32,
    /// Addresses with their prefix lengths.
    pub addresses: Vec<(IpAddr, u8)>,
}

impl Iface {
    /// The broadcast address of an IPv4 address of this interface.
    pub fn broadcast(&self, a: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
        (self.flags & IFF_BROADCAST != 0 && prefix < 31)
            .then(|| Ipv4Addr::from(u32::from(a) | !mask(prefix)))
    }

    fn ipv4(&self) -> Option<(Ipv4Addr, u8)> {
        self.addresses.iter().find_map(|&(a, p)| match a {
            IpAddr::V4(a) => Some((a, p)),
            IpAddr::V6(_) => None,
        })
    }
}

fn mask(prefix: u8) -> u32 {
    u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0)
}

/// The name prefix of an adapter type.
fn prefix(if_type: u32) -> &'static str {
    match if_type {
        IF_TYPE_LOOPBACK => "lo",
        IF_TYPE_WIFI => "wlan",
        IF_TYPE_WWAN | IF_TYPE_WWAN2 => "rmnet",
        IF_TYPE_PPP | IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL => "tun",
        _ => "eth",
    }
}

/// Names given so far in this process, by interface index.
type Names = Vec<(u32, String)>;

/// Names every adapter without a name, and returns the connected ones as
/// interfaces, in index order.
fn interfaces_of(mut adapters: Vec<Adapter>, names: &mut Names) -> Vec<Iface> {
    adapters.retain(|a| a.index != 0);
    adapters.sort_by_key(|a| (!(a.up && a.gateway), !a.up, a.index));
    for a in &adapters {
        if names.iter().any(|(i, _)| *i == a.index) {
            continue;
        }
        let p = prefix(a.if_type);
        let name = if p == "lo" && !names.iter().any(|(_, n)| n == p) {
            p.to_owned()
        } else {
            (0..)
                .map(|n| format!("{p}{n}"))
                .find(|c| !names.iter().any(|(_, n)| n == c))
                .expect("an unused number")
        };
        names.push((a.index, name));
    }
    adapters.retain(|a| a.up);
    adapters.sort_by_key(|a| a.index);
    adapters
        .into_iter()
        .map(|a| {
            let kind = match a.if_type {
                IF_TYPE_LOOPBACK => IFF_LOOPBACK,
                IF_TYPE_PPP | IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL => IFF_POINTOPOINT,
                IF_TYPE_ETHERNET | IF_TYPE_WIFI => IFF_BROADCAST,
                _ => 0,
            };
            // Linux's loopback interface has no multicast flag.
            let multicast = if a.multicast && kind != IFF_LOOPBACK {
                IFF_MULTICAST
            } else {
                0
            };
            Iface {
                name: names
                    .iter()
                    .find(|(i, _)| *i == a.index)
                    .map(|(_, n)| n.clone())
                    .unwrap_or_default(),
                index: a.index,
                flags: IFF_UP | IFF_RUNNING | kind | multicast,
                mtu: match a.mtu {
                    // Windows' loopback has no limit; Linux's is 65536.
                    u32::MAX => 65536,
                    m => m,
                },
                addresses: a.addresses,
            }
        })
        .collect()
}

/// The connected interfaces.
pub fn interfaces() -> SysResult<Vec<Iface>> {
    static NAMES: Mutex<Names> = Mutex::new(Vec::new());
    let adapters = netif::adapters().map_err(Errno::from_win32)?;
    Ok(interfaces_of(adapters, &mut lock(&NAMES)))
}

/// `struct sockaddr_in` with port 0.
fn sockaddr(a: Ipv4Addr) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..2].copy_from_slice(&AF_INET.to_ne_bytes());
    b[4..8].copy_from_slice(&a.octets());
    b
}

/// Answers an interface request, or `None` for any other request. `arg`
/// is the caller's `struct ifreq` (`struct ifconf` for `SIOCGIFCONF`).
pub fn ioctl(cmd: u32, arg: usize) -> Option<SysResult<i64>> {
    match cmd {
        SIOCGIFNAME | SIOCGIFFLAGS | SIOCGIFADDR | SIOCGIFBRDADDR | SIOCGIFNETMASK | SIOCGIFMTU
        | SIOCGIFINDEX => Some(request(cmd, arg)),
        SIOCGIFCONF => Some(conf(arg)),
        // Android's policy: apps do not read hardware addresses.
        SIOCGIFHWADDR => Some(Err(Errno::EACCES)),
        _ => None,
    }
}

fn read(at: usize, n: usize) -> SysResult<Vec<u8>> {
    if at == 0 {
        return Err(Errno::EFAULT);
    }
    // SAFETY: the caller's structure (the request's contract); lx reads it
    // as bytes, without forming a reference.
    crate::pipe::copy_from_user(unsafe { UserBuf::new(at as *mut u8, n) }, 0, n)
}

fn write(at: usize, b: &[u8]) -> SysResult<()> {
    // SAFETY: as in `read`, writable.
    crate::pipe::copy_to_user(unsafe { UserBuf::new(at as *mut u8, b.len()) }, 0, b)
}

fn request(cmd: u32, arg: usize) -> SysResult<i64> {
    let req = read(arg, IFNAMSIZ + 4)?;
    let all = interfaces()?;
    if cmd == SIOCGIFNAME {
        let index = u32::from_ne_bytes([req[16], req[17], req[18], req[19]]);
        let i = all.iter().find(|i| i.index == index).ok_or(Errno::ENODEV)?;
        let mut name = [0u8; IFNAMSIZ];
        name[..i.name.len()].copy_from_slice(i.name.as_bytes());
        write(arg, &name)?;
        return Ok(0);
    }
    let end = req[..IFNAMSIZ]
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(IFNAMSIZ - 1);
    let i = all
        .iter()
        .find(|i| i.name.as_bytes() == &req[..end])
        .ok_or(Errno::ENODEV)?;
    let v4 = || i.ipv4().ok_or(Errno(le::EADDRNOTAVAIL));
    let value: Vec<u8> = match cmd {
        SIOCGIFFLAGS => (i.flags as u16).to_ne_bytes().to_vec(),
        SIOCGIFMTU => i.mtu.to_ne_bytes().to_vec(),
        SIOCGIFINDEX => i.index.to_ne_bytes().to_vec(),
        SIOCGIFADDR => sockaddr(v4()?.0).to_vec(),
        SIOCGIFNETMASK => sockaddr(Ipv4Addr::from(mask(v4()?.1))).to_vec(),
        SIOCGIFBRDADDR => {
            let (a, p) = v4()?;
            sockaddr(i.broadcast(a, p).unwrap_or(Ipv4Addr::UNSPECIFIED)).to_vec()
        }
        _ => return Err(Errno::EINVAL),
    };
    write(arg + IFNAMSIZ, &value)?;
    Ok(0)
}

/// `SIOCGIFCONF`: `struct ifconf` is the buffer's length (`int`) and its
/// address; a NULL buffer asks for the length needed. The records are the
/// interfaces with an IPv4 address.
fn conf(arg: usize) -> SysResult<i64> {
    let c = read(arg, 16)?;
    let len = i32::from_ne_bytes([c[0], c[1], c[2], c[3]]);
    let mut ptr = [0u8; 8];
    ptr.copy_from_slice(&c[8..16]);
    let buf = u64::from_ne_bytes(ptr) as usize;
    let mut out = Vec::new();
    for i in interfaces()? {
        let Some((a, _)) = i.ipv4() else { continue };
        let mut r = [0u8; IFREQ];
        r[..i.name.len()].copy_from_slice(i.name.as_bytes());
        r[IFNAMSIZ..IFNAMSIZ + 16].copy_from_slice(&sockaddr(a));
        out.extend_from_slice(&r);
    }
    if buf != 0 {
        let whole = usize::try_from(len).map_err(|_| Errno::EINVAL)? / IFREQ * IFREQ;
        out.truncate(whole);
        if !out.is_empty() {
            write(buf, &out)?;
        }
    }
    write(arg, &(out.len() as i32).to_ne_bytes())?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(index: u32, if_type: u32, up: bool, gateway: bool) -> Adapter {
        Adapter {
            index,
            if_type,
            up,
            gateway,
            multicast: true,
            mtu: 1500,
            addresses: vec![(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 7)), 24)],
            dns: vec![],
        }
    }

    #[test]
    fn names_follow_the_kind_and_stay() {
        let mut names = Names::new();
        // A disconnected virtual Wi-Fi adapter has a lower index than the
        // one in use.
        let all = vec![
            adapter(1, IF_TYPE_LOOPBACK, true, false),
            adapter(4, IF_TYPE_WIFI, false, false),
            adapter(9, IF_TYPE_WIFI, true, true),
            adapter(12, IF_TYPE_ETHERNET, true, false),
            adapter(15, IF_TYPE_PROP_VIRTUAL, true, false),
        ];
        let got = interfaces_of(all, &mut names);
        let n: Vec<(u32, &str)> = got.iter().map(|i| (i.index, i.name.as_str())).collect();
        assert_eq!(n, [(1, "lo"), (9, "wlan0"), (12, "eth0"), (15, "tun0")]);
        assert_eq!(got[0].flags, IFF_UP | IFF_RUNNING | IFF_LOOPBACK);
        assert_eq!(
            got[1].flags,
            IFF_UP | IFF_RUNNING | IFF_BROADCAST | IFF_MULTICAST
        );
        // The other Wi-Fi adapter takes over: each keeps its name.
        let all = vec![
            adapter(4, IF_TYPE_WIFI, true, true),
            adapter(9, IF_TYPE_WIFI, true, false),
        ];
        let got = interfaces_of(all, &mut names);
        let n: Vec<(u32, &str)> = got.iter().map(|i| (i.index, i.name.as_str())).collect();
        assert_eq!(n, [(4, "wlan1"), (9, "wlan0")]);
    }

    #[test]
    fn masks_and_broadcast() {
        assert_eq!(mask(0), 0);
        assert_eq!(mask(24), 0xffff_ff00);
        assert_eq!(mask(32), u32::MAX);
        let i = &interfaces_of(
            vec![adapter(3, IF_TYPE_ETHERNET, true, true)],
            &mut Names::new(),
        )[0];
        let a = Ipv4Addr::new(192, 168, 1, 7);
        assert_eq!(i.broadcast(a, 24), Some(Ipv4Addr::new(192, 168, 1, 255)));
        assert_eq!(i.broadcast(a, 32), None);
    }

    #[test]
    fn requests_by_name_and_index() {
        let lo = interfaces()
            .unwrap()
            .into_iter()
            .find(|i| i.name == "lo")
            .expect("a loopback interface");
        let ifreq = |name: &str| {
            let mut r = [0u8; IFREQ];
            r[..name.len()].copy_from_slice(name.as_bytes());
            r
        };
        let call = |cmd: u32, r: &mut [u8; IFREQ]| ioctl(cmd, r.as_mut_ptr() as usize).unwrap();

        let mut r = ifreq("lo");
        assert_eq!(call(SIOCGIFINDEX, &mut r), Ok(0));
        assert_eq!(r[16..20], lo.index.to_ne_bytes());
        // The index is still in the union: back to the name.
        r[..IFNAMSIZ].fill(0);
        assert_eq!(call(SIOCGIFNAME, &mut r), Ok(0));
        assert_eq!(&r[..3], b"lo\0");

        let mut r = ifreq("lo");
        assert_eq!(call(SIOCGIFFLAGS, &mut r), Ok(0));
        let flags = u32::from(u16::from_ne_bytes([r[16], r[17]]));
        assert_eq!(flags, IFF_UP | IFF_RUNNING | IFF_LOOPBACK);
        let mut r = ifreq("lo");
        assert_eq!(call(SIOCGIFADDR, &mut r), Ok(0));
        assert_eq!(r[16..18], AF_INET.to_ne_bytes());
        assert_eq!(r[20..24], [127, 0, 0, 1]);
        let mut r = ifreq("lo");
        assert_eq!(call(SIOCGIFNETMASK, &mut r), Ok(0));
        assert_eq!(r[20..24], [255, 0, 0, 0]);

        assert_eq!(
            call(SIOCGIFFLAGS, &mut ifreq("nosuch0")),
            Err(Errno::ENODEV)
        );
        assert_eq!(call(SIOCGIFHWADDR, &mut ifreq("lo")), Err(Errno::EACCES));
        assert!(ioctl(0x5401, 0).is_none());

        // SIOCGIFCONF: the length first, then the records.
        let mut c = [0u64; 2];
        let at = c.as_mut_ptr() as usize;
        assert_eq!(ioctl(SIOCGIFCONF, at), Some(Ok(0)));
        let need = c[0] as u32 as usize;
        assert!(need >= IFREQ && need.is_multiple_of(IFREQ));
        let mut buf = vec![0u8; need];
        c = [need as u64, buf.as_mut_ptr() as u64];
        let at = c.as_mut_ptr() as usize;
        assert_eq!(ioctl(SIOCGIFCONF, at), Some(Ok(0)));
        assert!(
            buf.chunks(IFREQ)
                .any(|r| r.starts_with(b"lo\0") && r[20..24] == [127, 0, 0, 1])
        );
    }
}
