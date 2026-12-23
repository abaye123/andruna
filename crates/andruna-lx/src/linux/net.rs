//! Internet sockets (`linux/in.h`, `linux/in6.h`, `linux/tcp.h`,
//! `asm-generic/socket.h`): address layouts, protocol numbers and the
//! socket options lx maps to Winsock. Layouts are the same on x86_64 and
//! aarch64.

use core::mem::{offset_of, size_of};

pub const AF_UNSPEC: u16 = 0;
pub const AF_INET: u16 = 2;
pub const AF_INET6: u16 = 10;

pub const IPPROTO_IP: i32 = 0;
pub const IPPROTO_ICMP: i32 = 1;
pub const IPPROTO_TCP: i32 = 6;
pub const IPPROTO_UDP: i32 = 17;
pub const IPPROTO_IPV6: i32 = 41;
pub const IPPROTO_ICMPV6: i32 = 58;

// SOL_SOCKET options not in crate::socket.
pub const SO_BROADCAST: i32 = 6;
pub const SO_OOBINLINE: i32 = 10;
pub const SO_REUSEPORT: i32 = 15;

// IPPROTO_TCP options.
pub const TCP_NODELAY: i32 = 1;
pub const TCP_KEEPIDLE: i32 = 4;
pub const TCP_KEEPINTVL: i32 = 5;
pub const TCP_KEEPCNT: i32 = 6;

// IPPROTO_IP options.
pub const IP_TOS: i32 = 1;
pub const IP_TTL: i32 = 2;
pub const IP_MULTICAST_IF: i32 = 32;
pub const IP_MULTICAST_TTL: i32 = 33;
pub const IP_MULTICAST_LOOP: i32 = 34;
pub const IP_ADD_MEMBERSHIP: i32 = 35;
pub const IP_MULTICAST_ALL: i32 = 49;
/// Of `IPPROTO_IP` and `IPPROTO_IPV6`, with a [`GroupReq`].
pub const MCAST_JOIN_GROUP: i32 = 42;
pub const MCAST_LEAVE_GROUP: i32 = 45;
pub const IP_DROP_MEMBERSHIP: i32 = 36;

// IPPROTO_IPV6 options.
pub const IPV6_UNICAST_HOPS: i32 = 16;
pub const IPV6_MULTICAST_IF: i32 = 17;
pub const IPV6_MULTICAST_HOPS: i32 = 18;
pub const IPV6_MULTICAST_LOOP: i32 = 19;
pub const IPV6_ADD_MEMBERSHIP: i32 = 20;
pub const IPV6_MULTICAST_ALL: i32 = 29;
pub const IPV6_DROP_MEMBERSHIP: i32 = 21;
pub const IPV6_V6ONLY: i32 = 26;

// ioctl requests (`asm-generic/ioctls.h`, `linux/sockios.h`).
pub const FIONREAD: u32 = super::ioctl::FIONREAD;
pub const SIOCINQ: u32 = FIONREAD;
pub const SIOCOUTQ: u32 = super::ioctl::TIOCOUTQ;

/// `struct sockaddr_in`. `port` and `addr` are in network byte order.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SockaddrIn {
    pub family: u16,
    pub port: [u8; 2],
    pub addr: [u8; 4],
    pub zero: [u8; 8],
}

/// `struct sockaddr_in6`. `port` and `flowinfo` are in network byte
/// order, `scope_id` in host order.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SockaddrIn6 {
    pub family: u16,
    pub port: [u8; 2],
    pub flowinfo: [u8; 4],
    pub addr: [u8; 16],
    pub scope_id: u32,
}

/// The shortest `sockaddr_in6` Linux accepts (`SIN6_LEN_RFC2133`, without
/// `sin6_scope_id`).
pub const SIN6_LEN_RFC2133: usize = 24;

/// `struct linger`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Linger {
    pub onoff: i32,
    pub linger: i32,
}

/// `struct ip_mreq`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IpMreq {
    pub multiaddr: [u8; 4],
    pub interface: [u8; 4],
}

/// `struct ip_mreqn`, which Linux also accepts for the membership options.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IpMreqn {
    pub multiaddr: [u8; 4],
    pub address: [u8; 4],
    pub ifindex: i32,
}

/// `struct ipv6_mreq`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ipv6Mreq {
    pub multiaddr: [u8; 16],
    pub ifindex: i32,
}

/// `struct group_req`: the interface, then the group in a
/// `sockaddr_storage`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct GroupReq {
    pub ifindex: u32,
    pub pad: u32,
    pub group: [u8; 128],
}

const _: () = {
    assert!(size_of::<GroupReq>() == 136);
    assert!(offset_of!(GroupReq, group) == 8);
    assert!(size_of::<SockaddrIn>() == 16);
    assert!(offset_of!(SockaddrIn, port) == 2);
    assert!(offset_of!(SockaddrIn, addr) == 4);
    assert!(size_of::<SockaddrIn6>() == 28);
    assert!(offset_of!(SockaddrIn6, port) == 2);
    assert!(offset_of!(SockaddrIn6, flowinfo) == 4);
    assert!(offset_of!(SockaddrIn6, addr) == 8);
    assert!(offset_of!(SockaddrIn6, scope_id) == 24);
    assert!(size_of::<Linger>() == 8);
    assert!(offset_of!(Linger, linger) == 4);
    assert!(size_of::<IpMreq>() == 8);
    assert!(offset_of!(IpMreq, interface) == 4);
    assert!(size_of::<IpMreqn>() == 12);
    assert!(offset_of!(IpMreqn, ifindex) == 8);
    assert!(size_of::<Ipv6Mreq>() == 20);
    assert!(offset_of!(Ipv6Mreq, ifindex) == 16);
};

impl SockaddrIn {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = self.family.to_ne_bytes().to_vec();
        v.extend_from_slice(&self.port);
        v.extend_from_slice(&self.addr);
        v.extend_from_slice(&self.zero);
        v
    }

    /// From at least 16 bytes.
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let b = b.get(..size_of::<Self>())?;
        Some(Self {
            family: u16::from_ne_bytes([b[0], b[1]]),
            port: [b[2], b[3]],
            addr: b[4..8].try_into().ok()?,
            zero: b[8..16].try_into().ok()?,
        })
    }
}

impl SockaddrIn6 {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = self.family.to_ne_bytes().to_vec();
        v.extend_from_slice(&self.port);
        v.extend_from_slice(&self.flowinfo);
        v.extend_from_slice(&self.addr);
        v.extend_from_slice(&self.scope_id.to_ne_bytes());
        v
    }

    /// From at least [`SIN6_LEN_RFC2133`] bytes (a missing scope id is 0).
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < SIN6_LEN_RFC2133 {
            return None;
        }
        let scope_id = match b.get(24..28) {
            Some(s) => u32::from_ne_bytes(s.try_into().ok()?),
            None => 0,
        };
        Some(Self {
            family: u16::from_ne_bytes([b[0], b[1]]),
            port: [b[2], b[3]],
            flowinfo: b[4..8].try_into().ok()?,
            addr: b[8..24].try_into().ok()?,
            scope_id,
        })
    }
}
