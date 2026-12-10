//! `AF_NETLINK` sockets of the `NETLINK_ROUTE` family, with what Android's
//! SELinux policy leaves an app: the address list (`RTM_GETADDR` dumps),
//! which `getifaddrs` and `java.net.NetworkInterface` read (ADR 0185).
//!
//! As for an app on Android 11 and later:
//!
//! - sending `RTM_GETLINK` fails with `EACCES`. bionic then takes names
//!   and flags from the requests in [`crate::inet::ifaces`];
//! - `bind` fails with `EACCES`, so no change events are delivered;
//! - requests that change the network are answered with `EPERM`.
//!
//! Other queries (routes, rules) are answered with `EOPNOTSUPP`, and other
//! netlink families cannot be created (`EPROTONOSUPPORT`, as on a kernel
//! without them).
//!
//! A request is answered while it is sent; the answers wait in the
//! socket's queue.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, FileOps, OpenFile};
use crate::inet::ifaces::{self, Iface};
use crate::linux::errno as le;
use crate::linux::fcntl::{O_NONBLOCK, O_RDWR};
use crate::linux::net::{AF_INET, AF_INET6, AF_UNSPEC};
use crate::linux::poll::*;
use crate::linux::stat::{S_IFSOCK, StatData};
use crate::socket::{
    MSG_DONTWAIT, MSG_OOB, MSG_PEEK, MSG_TRUNC, SO_DOMAIN, SO_ERROR, SO_PROTOCOL, SO_RCVBUF,
    SO_RCVTIMEO, SO_SNDBUF, SO_TYPE, SOCK_CLOEXEC, SOCK_DGRAM, SOCK_NONBLOCK, SOCK_RAW,
    SOCK_TYPE_MASK, SOL_SOCKET,
};
use crate::util::{UserBuf, lock};
use crate::waitq;

pub const AF_NETLINK: i32 = 16;
const NETLINK_ROUTE: i32 = 0;

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
/// The first message type of a family; lower ones are control messages.
const NLMSG_MIN_TYPE: u16 = 0x10;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_MULTI: u16 = 0x2;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_DUMP: u16 = 0x300;

const RTM_GETLINK: u16 = 18;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;

const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_LABEL: u16 = 3;
const IFA_BROADCAST: u16 = 4;
const IFA_FLAGS: u16 = 8;
const IFA_F_PERMANENT: u8 = 0x80;

const RT_SCOPE_UNIVERSE: u8 = 0;
const RT_SCOPE_LINK: u8 = 253;
const RT_SCOPE_HOST: u8 = 254;

/// `sizeof(struct nlmsghdr)`.
const HDR: usize = 16;
/// The most one answer message carries of a dump, as the kernel keeps
/// them below a page.
const DUMP_MAX: usize = 4000;
/// The answers a socket holds before a request fails with `ENOBUFS`.
const QUEUE_MAX: usize = 256 << 10;
/// `net.core.rmem_default` of an Android kernel.
const BUF_DEFAULT: i32 = 212_992;

#[derive(Debug)]
struct State {
    /// The port, 0 before the first send.
    port: u32,
    queue: VecDeque<Vec<u8>>,
    rcvtimeo: Option<i128>,
}

/// A `NETLINK_ROUTE` socket.
#[derive(Debug)]
pub struct Netlink {
    ty: i32,
    ino: u64,
    st: Mutex<State>,
}

/// What a receive gives.
#[derive(Debug, Default)]
pub struct Received {
    pub data: Vec<u8>,
    /// The result of the call: more than `data` with `MSG_TRUNC`.
    pub len: usize,
    pub flags: i32,
}

/// `struct sockaddr_nl` of `port`, in no group.
pub fn sockaddr(port: u32) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[..2].copy_from_slice(&(AF_NETLINK as u16).to_ne_bytes());
    b[4..8].copy_from_slice(&port.to_ne_bytes());
    b
}

/// Checks that `addr` is the kernel's address: an app may not send to
/// other netlink sockets.
fn check_kernel(addr: &[u8]) -> SysResult<()> {
    let b = addr.get(..12).ok_or(Errno::EINVAL)?;
    if b[..2] != (AF_NETLINK as u16).to_ne_bytes() {
        return Err(Errno::EINVAL);
    }
    if b[4..12] != [0u8; 8] {
        return Err(Errno::EPERM);
    }
    Ok(())
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_ne_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn align4(n: usize) -> usize {
    n.next_multiple_of(4)
}

/// One message: header and payload, padded to 4 bytes.
fn message(ty: u16, flags: u16, seq: u32, port: u32, payload: &[u8]) -> Vec<u8> {
    let len = HDR + payload.len();
    let mut m = Vec::with_capacity(align4(len));
    m.extend_from_slice(&(len as u32).to_ne_bytes());
    m.extend_from_slice(&ty.to_ne_bytes());
    m.extend_from_slice(&flags.to_ne_bytes());
    m.extend_from_slice(&seq.to_ne_bytes());
    m.extend_from_slice(&port.to_ne_bytes());
    m.extend_from_slice(payload);
    m.resize(align4(len), 0);
    m
}

fn attribute(out: &mut Vec<u8>, ty: u16, data: &[u8]) {
    out.extend_from_slice(&((4 + data.len()) as u16).to_ne_bytes());
    out.extend_from_slice(&ty.to_ne_bytes());
    out.extend_from_slice(data);
    out.resize(align4(out.len()), 0);
}

/// `struct ifaddrmsg` and its attributes, as `inet_fill_ifaddr` and
/// `inet6_fill_ifaddr` write them.
fn address(i: &Iface, ip: IpAddr, prefix: u8) -> Vec<u8> {
    let (family, scope) = match ip {
        IpAddr::V4(a) if a.is_loopback() => (AF_INET, RT_SCOPE_HOST),
        IpAddr::V4(a) if a.is_link_local() => (AF_INET, RT_SCOPE_LINK),
        IpAddr::V4(_) => (AF_INET, RT_SCOPE_UNIVERSE),
        IpAddr::V6(a) if a.is_loopback() => (AF_INET6, RT_SCOPE_HOST),
        IpAddr::V6(a) if a.is_unicast_link_local() => (AF_INET6, RT_SCOPE_LINK),
        IpAddr::V6(_) => (AF_INET6, RT_SCOPE_UNIVERSE),
    };
    let mut p = vec![family as u8, prefix, IFA_F_PERMANENT, scope];
    p.extend_from_slice(&i.index.to_ne_bytes());
    match ip {
        IpAddr::V4(a) => {
            attribute(&mut p, IFA_ADDRESS, &a.octets());
            attribute(&mut p, IFA_LOCAL, &a.octets());
            if let Some(b) = i.broadcast(a, prefix) {
                attribute(&mut p, IFA_BROADCAST, &b.octets());
            }
            let mut name = i.name.clone().into_bytes();
            name.push(0);
            attribute(&mut p, IFA_LABEL, &name);
        }
        IpAddr::V6(a) => attribute(&mut p, IFA_ADDRESS, &a.octets()),
    }
    let flags = u32::from(IFA_F_PERMANENT).to_ne_bytes();
    attribute(&mut p, IFA_FLAGS, &flags);
    p
}

/// The answer to an `RTM_GETADDR` dump: the addresses of `family` (all
/// for `AF_UNSPEC`), and the end of the dump as a message of its own.
fn dump(ifaces: &[Iface], family: u8, seq: u32, port: u32) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for i in ifaces {
        for &(ip, prefix) in &i.addresses {
            let f = if ip.is_ipv4() { AF_INET } else { AF_INET6 };
            if u16::from(family) != AF_UNSPEC && u16::from(family) != f {
                continue;
            }
            let m = message(RTM_NEWADDR, NLM_F_MULTI, seq, port, &address(i, ip, prefix));
            if !cur.is_empty() && cur.len() + m.len() > DUMP_MAX {
                out.push(core::mem::take(&mut cur));
            }
            cur.extend_from_slice(&m);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.push(message(NLMSG_DONE, NLM_F_MULTI, seq, port, &[0; 4]));
    out
}

/// `NLMSG_ERROR` for `request` (0 acknowledges it).
fn error(request: &[u8], errno: i32, port: u32) -> Vec<u8> {
    let mut p = (-errno).to_ne_bytes().to_vec();
    // The kernel repeats the request when it failed, its header otherwise.
    p.extend_from_slice(if errno != 0 { request } else { &request[..HDR] });
    message(NLMSG_ERROR, 0, u32_at(request, 8), port, &p)
}

/// The requests in `data`, each with its header.
fn requests(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0;
    while data.len() - at >= HDR {
        let len = u32_at(data, at) as usize;
        if len < HDR || len > data.len() - at {
            break;
        }
        out.push(&data[at..at + len]);
        at = (at + align4(len)).min(data.len());
    }
    out
}

impl Netlink {
    /// `send`: answers the requests in `data`.
    pub fn send(&self, data: &[u8], to: Option<&[u8]>, flags: i32) -> SysResult<usize> {
        if flags & MSG_OOB != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        if let Some(a) = to {
            check_kernel(a)?;
        }
        let reqs = requests(data);
        // The policy is checked when the message is sent: the send fails
        // and nothing is answered.
        if reqs.iter().any(|r| u16_at(r, 4) == RTM_GETLINK) {
            return Err(Errno::EACCES);
        }
        let port = self.port();
        let mut answers = Vec::new();
        for r in reqs {
            let (ty, fl, seq) = (u16_at(r, 4), u16_at(r, 6), u32_at(r, 8));
            if fl & NLM_F_REQUEST == 0 {
                continue;
            }
            let errno = if ty < NLMSG_MIN_TYPE {
                0
            } else if (ty - NLMSG_MIN_TYPE) % 4 != 2 {
                // RTM_NEW*, RTM_DEL* and RTM_SET* need CAP_NET_ADMIN.
                le::EPERM
            } else if ty == RTM_GETADDR && fl & NLM_F_DUMP == NLM_F_DUMP {
                let family = r.get(HDR).copied().unwrap_or(0);
                answers.extend(dump(&ifaces::interfaces()?, family, seq, port));
                continue;
            } else {
                le::EOPNOTSUPP
            };
            if errno != 0 || fl & NLM_F_ACK != 0 {
                answers.push(error(r, errno, port));
            }
        }
        if !answers.is_empty() {
            let mut st = lock(&self.st);
            let held: usize = st.queue.iter().map(Vec::len).sum();
            if held > QUEUE_MAX {
                return Err(Errno(le::ENOBUFS));
            }
            st.queue.extend(answers);
            drop(st);
            waitq::notify();
        }
        Ok(data.len())
    }

    /// `recv`: one answer message, cut to `max` bytes.
    pub fn recv(&self, file: &OpenFile, max: usize, flags: i32) -> SysResult<Received> {
        if flags & MSG_OOB != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let nonblock = file.status_flags() & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0;
        let timeout = lock(&self.st).rcvtimeo;
        let r = waitq::wait_until(waitq::deadline_in(timeout), || {
            let mut st = lock(&self.st);
            let m = if flags & MSG_PEEK != 0 {
                st.queue.front().cloned()
            } else {
                st.queue.pop_front()
            };
            if m.is_none() && nonblock {
                return Err(Errno::EAGAIN);
            }
            Ok(m)
        });
        let mut data = match r {
            Err(Errno::ETIMEDOUT) => return Err(Errno::EAGAIN),
            r => r?,
        };
        let whole = data.len();
        let cut = whole > max;
        data.truncate(max);
        Ok(Received {
            len: if flags & MSG_TRUNC != 0 {
                whole
            } else {
                data.len()
            },
            flags: if cut { MSG_TRUNC } else { 0 },
            data,
        })
    }

    /// The port, given at the first use as the kernel does.
    fn port(&self) -> u32 {
        let mut st = lock(&self.st);
        if st.port == 0 {
            st.port = crate::process::getpid() as u32;
        }
        st.port
    }

    pub fn local_addr(&self) -> [u8; 12] {
        sockaddr(lock(&self.st).port)
    }

    /// `connect`: only to the kernel, where messages go anyway.
    pub fn connect(&self, addr: &[u8]) -> SysResult<()> {
        check_kernel(addr)?;
        self.port();
        Ok(())
    }

    pub fn getsockopt(&self, level: i32, opt: i32) -> SysResult<Vec<u8>> {
        if level != SOL_SOCKET {
            return Err(Errno::ENOPROTOOPT);
        }
        let int = |v: i32| Ok(v.to_ne_bytes().to_vec());
        match opt {
            SO_TYPE => int(self.ty),
            SO_DOMAIN => int(AF_NETLINK),
            SO_PROTOCOL => int(NETLINK_ROUTE),
            SO_ERROR => int(0),
            SO_SNDBUF | SO_RCVBUF => int(BUF_DEFAULT),
            SO_RCVTIMEO => {
                let us = lock(&self.st).rcvtimeo.unwrap_or(0) / 1000;
                let mut v = ((us / 1_000_000) as i64).to_ne_bytes().to_vec();
                v.extend_from_slice(&((us % 1_000_000) as i64).to_ne_bytes());
                Ok(v)
            }
            _ => Err(Errno::ENOPROTOOPT),
        }
    }

    pub fn setsockopt(&self, level: i32, opt: i32, val: &[u8]) -> SysResult<()> {
        if level != SOL_SOCKET {
            return Err(Errno::ENOPROTOOPT);
        }
        match opt {
            // The queue's limit is fixed and holds any address list.
            SO_SNDBUF | SO_RCVBUF if val.len() >= 4 => Ok(()),
            SO_RCVTIMEO if val.len() >= 16 => {
                let at = |n: usize| {
                    let mut b = [0u8; 8];
                    b.copy_from_slice(&val[n..n + 8]);
                    i64::from_ne_bytes(b)
                };
                let (s, us) = (at(0), at(8));
                if !(0..1_000_000).contains(&us) {
                    return Err(Errno(le::EDOM));
                }
                let ns = (i128::from(s) * 1_000_000 + i128::from(us)) * 1000;
                lock(&self.st).rcvtimeo = (ns > 0).then_some(ns);
                Ok(())
            }
            SO_SNDBUF | SO_RCVBUF | SO_RCVTIMEO => Err(Errno::EINVAL),
            _ => Err(Errno::ENOPROTOOPT),
        }
    }
}

impl FileOps for Netlink {
    fn read(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let r = self.recv(file, buf.len(), 0)?;
        crate::pipe::copy_to_user(buf, 0, &r.data)?;
        Ok(r.data.len())
    }

    fn write(&self, _file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let data = crate::pipe::copy_from_user(buf, 0, buf.len())?;
        self.send(&data, None, 0)
    }

    fn stat(&self) -> SysResult<StatData> {
        Ok(StatData {
            // sockfs.
            dev: 0x8,
            ino: self.ino,
            mode: S_IFSOCK | 0o777,
            nlink: 1,
            uid: crate::process::uid(),
            gid: crate::process::gid(),
            blksize: 4096,
            ..StatData::default()
        })
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(format!("socket:[{}]", self.ino).into_bytes())
    }

    fn poll(&self) -> u32 {
        let mut ev = POLLOUT | POLLWRNORM;
        if !lock(&self.st).queue.is_empty() {
            ev |= POLLIN | POLLRDNORM;
        }
        ev
    }
}

/// `socket(AF_NETLINK, ty, protocol)`.
pub fn socket(ty: i32, protocol: i32) -> SysResult<i32> {
    if ty & !(SOCK_TYPE_MASK | SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let base = ty & SOCK_TYPE_MASK;
    if base != SOCK_RAW && base != SOCK_DGRAM {
        return Err(Errno::ESOCKTNOSUPPORT);
    }
    if protocol != NETLINK_ROUTE {
        return Err(Errno::EPROTONOSUPPORT);
    }
    let s = Netlink {
        ty: base,
        ino: crate::pipe::next_ino(),
        st: Mutex::new(State {
            port: 0,
            queue: VecDeque::new(),
            rcvtimeo: None,
        }),
    };
    let f = OpenFile::new(Box::new(s), O_RDWR | (ty as u32 & O_NONBLOCK));
    FDS.insert(Arc::new(f), ty & SOCK_CLOEXEC != 0, 0)
}

/// Whether `fd` is a netlink socket.
pub fn is_netlink(fd: i32) -> bool {
    FDS.get(fd).is_ok_and(|f| f.downcast::<Netlink>().is_some())
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::linux::syscall_nr::{NATIVE, Sysno};

    fn sys(s: Sysno, a: [i64; 6]) -> Result<i64, i32> {
        // SAFETY: every caller passes pointers to live buffers of the
        // sizes the call expects.
        let r = unsafe { crate::syscall_without_delivery(NATIVE.number(s).unwrap(), a) };
        if r < 0 {
            Err(crate::errno::errno())
        } else {
            Ok(r)
        }
    }

    fn open(ty: i32) -> i64 {
        let a = [i64::from(AF_NETLINK), i64::from(ty), 0, 0, 0, 0];
        sys(Sysno::Socket, a).unwrap()
    }

    fn send(fd: i64, b: &[u8]) -> Result<i64, i32> {
        let a = [fd, b.as_ptr() as i64, b.len() as i64, 0, 0, 0];
        sys(Sysno::Sendto, a)
    }

    fn recv(fd: i64, flags: i32) -> Result<Vec<u8>, i32> {
        let mut b = vec![0u8; 8192];
        let a = [fd, b.as_mut_ptr() as i64, 8192, i64::from(flags), 0, 0];
        let n = sys(Sysno::Recvfrom, a)?;
        b.truncate(n as usize);
        Ok(b)
    }

    /// What bionic's `NetlinkConnection::SendRequest` sends.
    fn dump_request(ty: u16, family: u8) -> Vec<u8> {
        message(ty, NLM_F_DUMP | NLM_F_REQUEST, 7, 0, &[family, 0, 0, 0])
    }

    /// The messages up to `NLMSG_DONE`, as `ReadResponses` reads them.
    fn read_dump(fd: i64) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let d = recv(fd, 0).unwrap();
            for m in requests(&d) {
                assert_eq!(u32_at(m, 8), 7, "the request's sequence number");
                match u16_at(m, 4) {
                    NLMSG_DONE => return out,
                    t => assert_eq!(t, RTM_NEWADDR),
                }
                out.push(m.to_vec());
            }
        }
    }

    #[test]
    fn the_calls_of_getifaddrs() {
        let fd = open(SOCK_RAW | SOCK_CLOEXEC);
        assert_eq!(send(fd, &dump_request(RTM_GETLINK, 0)), Err(le::EACCES));
        assert_eq!(recv(fd, MSG_DONTWAIT), Err(le::EAGAIN));

        assert_eq!(send(fd, &dump_request(RTM_GETADDR, 0)), Ok(20));
        let all = read_dump(fd);
        let lo = ifaces::interfaces()
            .unwrap()
            .into_iter()
            .find(|i| i.name == "lo")
            .unwrap();
        let m = all
            .iter()
            .find(|m| m[HDR] == AF_INET as u8 && u32_at(m, HDR + 4) == lo.index)
            .expect("the loopback address");
        assert_eq!(m[HDR + 1], 8, "prefix length");
        assert_eq!(m[HDR + 3], RT_SCOPE_HOST);
        // IFA_ADDRESS comes first.
        assert_eq!(u16_at(m, HDR + 10), IFA_ADDRESS);
        assert_eq!(m[HDR + 12..HDR + 16], [127, 0, 0, 1]);

        // Only one family.
        assert_eq!(send(fd, &dump_request(RTM_GETADDR, AF_INET6 as u8)), Ok(20));
        assert!(read_dump(fd).iter().all(|m| m[HDR] == AF_INET6 as u8));
        sys(Sysno::Close, [fd, 0, 0, 0, 0, 0]).unwrap();
    }

    #[test]
    fn what_an_app_may_not_do() {
        let fd = open(SOCK_DGRAM | SOCK_NONBLOCK);
        let addr = sockaddr(0);
        let a = [fd, addr.as_ptr() as i64, 12, 0, 0, 0];
        assert_eq!(sys(Sysno::Bind, a), Err(le::EACCES));
        assert_eq!(sys(Sysno::Connect, a), Ok(0));
        // RTM_NEWADDR changes the network; RTM_GETROUTE is not answered.
        for (ty, want) in [(RTM_NEWADDR, le::EPERM), (26, le::EOPNOTSUPP)] {
            send(fd, &dump_request(ty, 0)).unwrap();
            let r = recv(fd, 0).unwrap();
            assert_eq!(u16_at(&r, 4), NLMSG_ERROR);
            assert_eq!(u32_at(&r, HDR) as i32, -want);
        }
        assert_eq!(recv(fd, 0), Err(le::EAGAIN));
        sys(Sysno::Close, [fd, 0, 0, 0, 0, 0]).unwrap();
        // NETLINK_KOBJECT_UEVENT.
        let a = [i64::from(AF_NETLINK), i64::from(SOCK_RAW), 15, 0, 0, 0];
        assert_eq!(sys(Sysno::Socket, a), Err(le::EPROTONOSUPPORT));
    }

    #[test]
    fn peek_truncate_and_poll() {
        let fd = open(SOCK_RAW);
        let f = FDS.get(fd as i32).unwrap();
        assert_eq!(f.ops().poll() & POLLIN, 0);
        send(fd, &dump_request(26, 0)).unwrap();
        assert_ne!(f.ops().poll() & POLLIN, 0);
        // The size first, as libraries do to choose their buffer.
        let mut b = [0u8; 4];
        let peek = i64::from(MSG_PEEK | MSG_TRUNC);
        let n = sys(Sysno::Recvfrom, [fd, b.as_mut_ptr() as i64, 4, peek, 0, 0]);
        assert_eq!(n, Ok((HDR + 4 + 20) as i64));
        assert_eq!(recv(fd, 0).unwrap().len(), HDR + 4 + 20);
        sys(Sysno::Close, [fd, 0, 0, 0, 0, 0]).unwrap();
    }

    #[test]
    fn long_lists_are_split() {
        let i = Iface {
            name: "eth0".into(),
            index: 3,
            flags: ifaces::IFF_UP | ifaces::IFF_BROADCAST,
            mtu: 1500,
            addresses: (0..200u8)
                .map(|n| (IpAddr::V4(Ipv4Addr::new(10, 0, 0, n)), 24))
                .chain([(IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)), 64)])
                .collect(),
        };
        let d = dump(&[i], 0, 1, 2);
        assert!(d.len() > 2 && d.iter().all(|m| m.len() <= DUMP_MAX));
        let n: usize = d.iter().map(|m| requests(m).len()).sum();
        assert_eq!(n, 202);
    }
}
