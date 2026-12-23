//! The PC's network adapters and their addresses
//! (`GetAdaptersAddresses`), for [`crate::inet::ifaces`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_FRIENDLY_NAME,
    GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS,
};

/// One network adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    /// The interface index (the IPv6 one when IPv4 is not bound).
    pub index: u32,
    /// The IANA interface type (`IF_TYPE_*`).
    pub if_type: u32,
    pub up: bool,
    /// Whether it has a default gateway.
    pub gateway: bool,
    pub multicast: bool,
    pub mtu: u32,
    /// Unicast addresses with their prefix lengths.
    pub addresses: Vec<(IpAddr, u8)>,
    /// Its DNS servers.
    pub dns: Vec<IpAddr>,
}

/// # Safety
///
/// `a.lpSockaddr` is NULL or points to a socket address of
/// `iSockaddrLength` bytes.
unsafe fn ip(a: &SOCKET_ADDRESS) -> Option<IpAddr> {
    if a.lpSockaddr.is_null() {
        return None;
    }
    let len = a.iSockaddrLength as usize;
    // SAFETY: the address starts with its family (contract).
    let family = unsafe { (*a.lpSockaddr).sa_family };
    if family == AF_INET && len >= size_of::<SOCKADDR_IN>() {
        // SAFETY: an AF_INET address of at least this size (checked).
        let s = unsafe { *(a.lpSockaddr as *const SOCKADDR_IN) };
        // SAFETY: every bit pattern of the union is an address.
        let v = unsafe { s.sin_addr.S_un.S_addr };
        Some(Ipv4Addr::from(v.to_ne_bytes()).into())
    } else if family == AF_INET6 && len >= size_of::<SOCKADDR_IN6>() {
        // SAFETY: an AF_INET6 address of at least this size (checked).
        let s = unsafe { *(a.lpSockaddr as *const SOCKADDR_IN6) };
        // SAFETY: every bit pattern of the union is an address.
        let v = unsafe { s.sin6_addr.u.Byte };
        Some(Ipv6Addr::from(v).into())
    } else {
        None
    }
}

/// The adapters, or the Win32 error.
pub fn adapters() -> Result<Vec<Adapter>, u32> {
    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_FRIENDLY_NAME
        | GAA_FLAG_INCLUDE_GATEWAYS;
    let mut size = 16u32 << 10;
    // u64 elements: the records need 8-byte alignment.
    let mut buf: Vec<u64> = Vec::new();
    let mut r = ERROR_BUFFER_OVERFLOW.0;
    // The list can grow between two calls.
    for _ in 0..4 {
        buf = vec![0; (size as usize).div_ceil(8)];
        // SAFETY: `buf` is writable and aligned for `size` bytes, and
        // `size` is a valid in and out pointer.
        r = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC.0),
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            )
        };
        if r != ERROR_BUFFER_OVERFLOW.0 {
            break;
        }
    }
    if r == ERROR_NO_DATA.0 {
        return Ok(Vec::new());
    }
    if r != 0 {
        return Err(r);
    }
    let mut out = Vec::new();
    let mut next = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !next.is_null() {
        // SAFETY: the call succeeded, so `next` walks the records it wrote
        // into `buf`, which is alive and not changed here.
        let a = unsafe { &*next };
        next = a.Next;
        // SAFETY: the index view of the header union is always valid.
        let v4 = unsafe { a.Anonymous1.Anonymous.IfIndex };
        // SAFETY: the flags view of the union is always valid.
        let bits = unsafe { a.Anonymous2.Flags };
        let mut addresses = Vec::new();
        let mut u = a.FirstUnicastAddress;
        while !u.is_null() {
            // SAFETY: as for `a`: a record of the same buffer.
            let e = unsafe { &*u };
            u = e.Next;
            // SAFETY: Windows filled in the address and its length.
            if let Some(ip) = unsafe { ip(&e.Address) } {
                addresses.push((ip, e.OnLinkPrefixLength));
            }
        }
        let mut dns = Vec::new();
        let mut d = a.FirstDnsServerAddress;
        while !d.is_null() {
            // SAFETY: as for `a`: a record of the same buffer.
            let e = unsafe { &*d };
            d = e.Next;
            // SAFETY: Windows filled in the address and its length.
            dns.extend(unsafe { ip(&e.Address) });
        }
        out.push(Adapter {
            index: if v4 != 0 { v4 } else { a.Ipv6IfIndex },
            if_type: a.IfType,
            up: a.OperStatus == IfOperStatusUp,
            gateway: !a.FirstGatewayAddress.is_null(),
            // IP_ADAPTER_NO_MULTICAST.
            multicast: bits & 0x10 == 0,
            mtu: a.Mtu,
            addresses,
            dns,
        });
    }
    Ok(out)
}
