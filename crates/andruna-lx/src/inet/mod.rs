//! Internet sockets (`AF_INET`, `AF_INET6`): TCP (`SOCK_STREAM`) and UDP
//! (`SOCK_DGRAM`) on Winsock, and the resolver the guest's `getaddrinfo`
//! reaches through netd's proxy protocol ([`dns`], ADR 0065).
//!
//! # Design
//!
//! Every lx socket owns one Winsock socket, always non-blocking underneath.
//! Blocking calls are lx's: the call tries the non-blocking Winsock
//! operation, and while it would block it sleeps in
//! [`crate::waitq::wait_until`], so `O_NONBLOCK` / `MSG_DONTWAIT` give
//! `EAGAIN`, `SO_RCVTIMEO` / `SO_SNDTIMEO` bound the wait and a signal
//! ends it with `EINTR`, as for every other lx object.
//!
//! Readiness comes from Windows through one watcher thread: every socket
//! is associated (`WSAEventSelect`) with one process-wide event for
//! `FD_READ`, `FD_WRITE`, `FD_ACCEPT`, `FD_CONNECT` and `FD_CLOSE`. The
//! thread waits on the event, collects the recorded events of each socket
//! (`WSAEnumNetworkEvents`), records connection results and closes, bumps
//! the socket's event generation (for `EPOLLET`) and calls
//! [`crate::waitq::notify`], which wakes blocked calls, `poll`, `select`
//! and `epoll` to re-check. Winsock records an event again only after the
//! operation that consumes it (a receive re-enables `FD_READ`, a send that
//! would block enables `FD_WRITE`, an accept `FD_ACCEPT`), so the thread
//! does not wake for a socket nobody reads.
//!
//! [`FileOps::poll`] computes the Linux events from the socket's state and
//! a zero-timeout `WSAPoll` of the one socket, with Linux's rules for TCP:
//! a socket that is not connected reports `POLLOUT | POLLHUP`, a refused
//! or reset connection `POLLERR | POLLHUP | POLLIN | POLLRDHUP | POLLOUT`,
//! a peer's FIN `POLLIN | POLLRDHUP`.
//!
//! # Network access in the AppContainer
//!
//! Apps run in an AppContainer (ADR 0007, 0036) whose capabilities follow
//! the package's permissions (ADR 0100): `android.permission.INTERNET`
//! gives `internetClient` (the internet) and `privateNetworkClientServer`
//! (the local network, both directions). lx reads the token once
//! ([`network_allowed`]): in a container without `internetClient`, an
//! internet socket fails with `EACCES` at creation and so does a
//! connection to the resolver ([`dns`]), as Android refuses both to an
//! app without `INTERNET`. Without this, Windows would let the socket be
//! created and then fail TCP connections with `EACCES` but drop UDP
//! datagrams silently, so a receive would wait for its timeout.
//!
//! Loopback follows Windows' AppContainer rules (ADR 0101): a process
//! reaches listening sockets of its own package's processes on
//! `127.0.0.1` and `::1`, but not those of other packages or of programs
//! outside any container, and they cannot reach its listening sockets.
//! Such a connection is dropped by Windows; the guest sees `ETIMEDOUT`
//! after about a second (Windows' loopback retry), not `ECONNREFUSED`.
//!
//! One exception (ADR 0148): a loopback endpoint the host names through
//! [`set_loopback_connector`] (the proxy Windows is configured to use,
//! when it runs on this PC) is reached through a connection sysd makes
//! outside the container and duplicates into this process. The socket
//! behind the guest's descriptor is replaced by that one and the guest
//! sees an ordinary connected TCP socket. Every other loopback endpoint
//! stays as above.
//!
//! The local network has a permission of its own (ADR 0247, [`local`]):
//! before the user allowed it, connections to it time out, datagrams fail
//! with `EPERM`, and what its devices send is dropped.
//!
//! With all connections through the user's proxy ([`through`], ADR 0289),
//! every connection that leaves this PC and its local network is one that
//! sysd makes, datagrams fail with `ENETUNREACH`, and names are not looked
//! up.
//!
//! # Deviations from Linux
//!
//! - Address reuse follows Windows for TCP: `SO_REUSEADDR` is recorded
//!   (and reported) but not passed to Windows, whose meaning differs
//!   (it would let another socket take a port in use). A port whose
//!   connections are in `TIME_WAIT` can be bound again, and a specific
//!   address can be bound beside a wildcard bind of the same port.
//!   `SO_REUSEPORT` is supported for UDP (as Windows `SO_REUSEADDR`) and
//!   gives `ENOPROTOOPT` for TCP.
//! - `EPOLLET` reports a socket again when Windows records a new network
//!   event; a second datagram arriving before the first is read is not a
//!   new edge (Winsock records `FD_READ` again only after a receive).
//! - `SHUT_RD` is kept in lx (receives return end of file); Windows'
//!   `SD_RECEIVE` would reset the connection when more data arrives.
//! - Errors of a connected UDP socket caused by ICMP messages are not
//!   reported (Linux gives `ECONNREFUSED`); unconnected sockets behave as
//!   on Linux.
//! - `IP_TOS` is passed to Windows, which ignores it unless a policy
//!   allows it.
//! - `SIOCOUTQ` reports the bytes sent and not acknowledged (Windows'
//!   `BytesInFlight`), not counting data still in Winsock's send buffer.
//! - Options without a Windows equivalent (`IP_PKTINFO`, `IP_RECVERR`,
//!   `IP_MTU_DISCOVER`, `TCP_INFO`, `SO_BINDTODEVICE`, ...) give
//!   `ENOPROTOOPT`; control messages in `sendmsg` give `EINVAL`, and
//!   `recvmsg` returns none. Raw sockets give `EPERM` (an app has no
//!   `CAP_NET_RAW`), ICMP datagram sockets `EPROTONOSUPPORT`.
//! - A socket gets the datagrams of the multicast groups it joined itself,
//!   as Linux does with `IP_MULTICAST_ALL` (`IPV6_MULTICAST_ALL`) off;
//!   turning it on gives `ENOPROTOOPT`.
//! - Binding a port below 1024 needs uid 0 (`EACCES` otherwise), as
//!   Android's kernel requires, although Windows would allow it.

pub mod dns;
pub mod dnsmsg;
pub mod ifaces;
pub mod local;
pub mod route;
pub mod through;

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, FileOps, OpenFile};
use crate::linux::errno as le;
use crate::linux::fcntl::{O_NONBLOCK, O_RDWR};
use crate::linux::net::*;
use crate::linux::poll::*;
use crate::linux::stat::{S_IFSOCK, StatData};
use crate::pipe::raise_sigpipe;
use crate::socket::{
    MSG_DONTWAIT, MSG_NOSIGNAL, MSG_OOB, MSG_PEEK, MSG_TRUNC, MSG_WAITALL, SHUT_RD, SHUT_RDWR,
    SHUT_WR, SO_ACCEPTCONN, SO_BINDTOIFINDEX, SO_DOMAIN, SO_ERROR, SO_KEEPALIVE, SO_LINGER,
    SO_PROCESS_BINDTOIFINDEX, SO_PROTOCOL, SO_RCVBUF, SO_RCVBUFFORCE, SO_RCVLOWAT, SO_RCVTIMEO,
    SO_REUSEADDR, SO_SNDBUF, SO_SNDBUFFORCE, SO_SNDLOWAT, SO_SNDTIMEO, SO_TYPE, SOCK_CLOEXEC,
    SOCK_DGRAM, SOCK_NONBLOCK, SOCK_RAW, SOCK_STREAM, SOCK_TYPE_MASK, SOL_SOCKET,
};
use crate::sys::OwnedHandle;
use crate::sys::net::{self as os, Sock, WOULDBLOCK, WsaError, fd as fdev, pollbits};
use crate::util::{UserBuf, lock};
use crate::waitq;

/// `MSG_DONTROUTE`, the same value in Winsock.
const MSG_DONTROUTE: i32 = 0x4;
/// `MSG_ERRQUEUE`: lx keeps no error queue.
const MSG_ERRQUEUE: i32 = 0x2000;
/// The most a stream receive takes from Windows at once.
const STREAM_CHUNK: usize = 256 << 10;
/// Larger than any UDP datagram.
const DGRAM_MAX: usize = 65536;

/// Windows numbers.
mod win {
    pub const AF_INET: u16 = 2;
    pub const AF_INET6: u16 = 23;
    pub const SOL_SOCKET: i32 = 0xffff;
    pub const SO_REUSEADDR: i32 = 0x4;
    pub const SO_KEEPALIVE: i32 = 0x8;
    pub const SO_BROADCAST: i32 = 0x20;
    pub const SO_LINGER: i32 = 0x80;
    pub const SO_OOBINLINE: i32 = 0x100;
    pub const SO_SNDBUF: i32 = 0x1001;
    pub const SO_RCVBUF: i32 = 0x1002;
    pub const SO_ERROR: i32 = 0x1007;
    pub const TCP_NODELAY: i32 = 1;
    pub const TCP_KEEPIDLE: i32 = 3;
    pub const TCP_KEEPCNT: i32 = 16;
    pub const TCP_KEEPINTVL: i32 = 17;
    pub const IP_TOS: i32 = 3;
    pub const IP_TTL: i32 = 4;
    pub const IP_MULTICAST_IF: i32 = 9;
    pub const IP_MULTICAST_TTL: i32 = 10;
    pub const IP_MULTICAST_LOOP: i32 = 11;
    pub const IP_ADD_MEMBERSHIP: i32 = 12;
    pub const IP_DROP_MEMBERSHIP: i32 = 13;
    pub const IPV6_UNICAST_HOPS: i32 = 4;
    pub const IPV6_MULTICAST_IF: i32 = 9;
    pub const IPV6_MULTICAST_HOPS: i32 = 10;
    pub const IPV6_MULTICAST_LOOP: i32 = 11;
    pub const IPV6_ADD_MEMBERSHIP: i32 = 12;
    pub const IPV6_DROP_MEMBERSHIP: i32 = 13;
    pub const IPV6_V6ONLY: i32 = 27;
    /// Windows' default hop limit.
    pub const DEFAULT_TTL: i32 = 128;
}

/// Maps a Winsock error to the Linux error of the same condition.
pub fn errno_of(e: WsaError) -> Errno {
    let n = match e {
        8 => le::ENOMEM,
        10004 => le::EINTR,
        10009 => le::EBADF,
        10013 => le::EACCES,
        10014 => le::EFAULT,
        10022 => le::EINVAL,
        10024 => le::EMFILE,
        10035 => le::EAGAIN,
        10036 => le::EINPROGRESS,
        10037 => le::EALREADY,
        10038 => le::ENOTSOCK,
        10039 => le::EDESTADDRREQ,
        10040 => le::EMSGSIZE,
        10041 => le::EPROTOTYPE,
        10042 => le::ENOPROTOOPT,
        10043 => le::EPROTONOSUPPORT,
        10044 => le::ESOCKTNOSUPPORT,
        10045 => le::EOPNOTSUPP,
        10046 | 10047 => le::EAFNOSUPPORT,
        10048 => le::EADDRINUSE,
        10049 => le::EADDRNOTAVAIL,
        10050 => le::ENETDOWN,
        10051 => le::ENETUNREACH,
        10052 => le::ENETRESET,
        10053 => le::ECONNABORTED,
        10054 => le::ECONNRESET,
        10055 => le::ENOBUFS,
        10056 => le::EISCONN,
        10057 => le::ENOTCONN,
        10058 => le::EPIPE,
        10060 => le::ETIMEDOUT,
        10061 => le::ECONNREFUSED,
        10064 => le::EHOSTDOWN,
        10065 => le::EHOSTUNREACH,
        _ => le::EIO,
    };
    Errno(n)
}

const WSAEINVAL: WsaError = 10022;
const WSAEMSGSIZE: WsaError = 10040;
const WSAECONNABORTED: WsaError = 10053;
const WSAECONNRESET: WsaError = 10054;
const WSAENOTCONN: WsaError = 10057;
const WSAESHUTDOWN: WsaError = 10058;

// ---- addresses ---------------------------------------------------------------

/// The Linux `sockaddr` bytes of an address.
pub fn linux_sockaddr(a: &SocketAddr) -> Vec<u8> {
    match a {
        SocketAddr::V4(v) => SockaddrIn {
            family: AF_INET,
            port: v.port().to_be_bytes(),
            addr: v.ip().octets(),
            zero: [0; 8],
        }
        .to_bytes(),
        SocketAddr::V6(v) => SockaddrIn6 {
            family: AF_INET6,
            port: v.port().to_be_bytes(),
            flowinfo: v.flowinfo().to_be_bytes(),
            addr: v.ip().octets(),
            scope_id: v.scope_id(),
        }
        .to_bytes(),
    }
}

/// The Windows `SOCKADDR` bytes of an address: the same layouts with
/// Windows' family numbers.
fn win_sockaddr(a: &SocketAddr) -> Vec<u8> {
    let mut b = linux_sockaddr(a);
    let fam = if a.is_ipv4() {
        win::AF_INET
    } else {
        win::AF_INET6
    };
    b[..2].copy_from_slice(&fam.to_ne_bytes());
    b
}

/// An address from Windows `SOCKADDR` bytes.
fn from_win(b: &[u8]) -> Option<SocketAddr> {
    let fam = u16::from_ne_bytes([*b.first()?, *b.get(1)?]);
    let mut l = b.to_vec();
    match fam {
        win::AF_INET => {
            l[..2].copy_from_slice(&AF_INET.to_ne_bytes());
            from_linux(&l)
        }
        win::AF_INET6 => {
            l[..2].copy_from_slice(&AF_INET6.to_ne_bytes());
            from_linux(&l)
        }
        _ => None,
    }
}

fn from_linux(b: &[u8]) -> Option<SocketAddr> {
    let fam = u16::from_ne_bytes([*b.first()?, *b.get(1)?]);
    match fam {
        AF_INET => {
            let s = SockaddrIn::from_bytes(b)?;
            Some(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(s.addr),
                u16::from_be_bytes(s.port),
            )))
        }
        AF_INET6 => {
            let s = SockaddrIn6::from_bytes(b)?;
            Some(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(s.addr),
                u16::from_be_bytes(s.port),
                u32::from_be_bytes(s.flowinfo),
                s.scope_id,
            )))
        }
        _ => None,
    }
}

/// What an address passed by the caller is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Bind,
    Connect,
    SendTo,
}

// ---- the watcher -------------------------------------------------------------

#[derive(Debug)]
struct Watcher {
    event: OwnedHandle,
    socks: Mutex<Vec<Weak<Inner>>>,
}

static WATCHER: OnceLock<Option<Watcher>> = OnceLock::new();
static STARTED: OnceLock<bool> = OnceLock::new();

/// The watcher, started on first use; `None` if Windows refused an event
/// or a thread.
fn watcher() -> Option<&'static Watcher> {
    let w = WATCHER
        .get_or_init(|| {
            Some(Watcher {
                event: crate::sys::sync::create_event()?,
                socks: Mutex::new(Vec::new()),
            })
        })
        .as_ref()?;
    let started = *STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("lx-inet-watch".into())
            .spawn(watch_loop)
            .is_ok()
    });
    started.then_some(w)
}

fn watch_loop() {
    let Some(Some(w)) = WATCHER.get() else {
        return;
    };
    loop {
        os::wait(&w.event);
        let list: Vec<Arc<Inner>> = lock(&w.socks).iter().filter_map(Weak::upgrade).collect();
        for s in &list {
            if let Some((bits, errs)) = s.sock.enum_events()
                && bits != 0
            {
                s.on_events(bits, &errs);
            }
        }
        // Sockets whose last reference was here close outside the lock.
        drop(list);
        waitq::notify();
    }
}

// ---- sockets -----------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// Not connected, not listening.
    #[default]
    Idle,
    /// A TCP connection waits for the user's answer ([`local`]) or for sysd
    /// (also [`through`]); Windows knows nothing of it.
    Asking,
    /// A TCP connection in progress.
    Connecting,
    Connected,
    /// The connection attempt failed or the connection was reset: Linux's
    /// `TCP_CLOSE` state after a connection.
    Failed,
    Listening,
}

#[derive(Debug, Default)]
struct State {
    phase: Phase,
    /// The pending error `SO_ERROR` reports (a Linux number, 0: none).
    so_error: i32,
    /// The peer closed or reset the connection (`FD_CLOSE`).
    peer_closed: bool,
    /// The connection was reset.
    reset: bool,
    /// `ECONNRESET` was returned once; later calls see end of file or
    /// `EPIPE`, as on Linux.
    reset_reported: bool,
    shut_rd: bool,
    shut_wr: bool,
    /// A UDP socket with a default destination.
    udp_peer: bool,
    /// That destination.
    udp_to: Option<SocketAddr>,
    rcvtimeo: Option<i128>,
    sndtimeo: Option<i128>,
    reuseaddr: bool,
    reuseport: bool,
    /// `SO_SNDBUF` / `SO_RCVBUF` as set (Linux's doubled values).
    sndbuf: Option<i32>,
    rcvbuf: Option<i32>,
    /// `SO_BINDTOIFINDEX`, 0 for none.
    bound_if: u32,
    /// The adapter the Windows socket is pointed at ([`route`]).
    set_if: u32,
    /// Where a connection through the proxy leads: the Windows socket's own
    /// peer is sysd.
    peer: Option<SocketAddr>,
}

/// The connection sysd duplicated into this process (the
/// `WSAPROTOCOL_INFOW` bytes), for the host process's own use.
pub fn stream_of(info: &[u8]) -> Option<std::net::TcpStream> {
    Sock::from_protocol_info(info).ok().map(Sock::into_stream)
}

/// Closes a connection nobody waits for any more. Windows keeps a
/// duplicated socket until the process it is for has opened it.
pub fn discard(info: &[u8]) {
    drop(Sock::from_protocol_info(info));
}

/// Why a connection did not start.
enum Failed {
    /// Its adapter is gone.
    Route(Errno),
    Windows(WsaError),
}

#[derive(Debug)]
struct Inner {
    sock: Sock,
    /// `AF_INET` or `AF_INET6`.
    family: u16,
    ty: i32,
    protocol: i32,
    ino: u64,
    /// Event generation for edge-triggered epoll.
    events: AtomicU64,
    st: Mutex<State>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(Some(w)) = WATCHER.get() {
            lock(&w.socks).retain(|s| s.strong_count() > 0);
        }
    }
}

impl Inner {
    fn new(sock: Sock, family: u16, ty: i32, protocol: i32, phase: Phase) -> SysResult<Arc<Self>> {
        let w = watcher().ok_or(Errno(le::ENOBUFS))?;
        sock.event_select(&w.event, fdev::ALL).map_err(errno_of)?;
        let me = Arc::new(Self {
            sock,
            family,
            ty,
            protocol,
            ino: crate::pipe::next_ino(),
            events: AtomicU64::new(0),
            st: Mutex::new(State {
                phase,
                ..State::default()
            }),
        });
        let mut socks = lock(&w.socks);
        socks.retain(|s| s.strong_count() > 0);
        socks.push(Arc::downgrade(&me));
        drop(socks);
        // Events recorded before the socket was listed are seen on the
        // next wake-up; make sure there is one.
        crate::sys::sync::set_event(&w.event);
        Ok(me)
    }

    fn changed(&self) {
        self.events.fetch_add(1, Ordering::SeqCst);
    }

    /// Records network events (watcher thread).
    fn on_events(&self, bits: i32, errs: &[i32; 10]) {
        let mut st = lock(&self.st);
        if bits & fdev::CONNECT != 0 && st.phase == Phase::Connecting {
            match errs[fdev::CONNECT_BIT] {
                0 => st.phase = Phase::Connected,
                e => {
                    st.phase = Phase::Failed;
                    st.so_error = errno_of(e).0;
                }
            }
        }
        if bits & fdev::CLOSE != 0 {
            st.peer_closed = true;
            match errs[fdev::CLOSE_BIT] {
                0 => {}
                e => {
                    st.reset = true;
                    // A reset already returned by recv or send is not
                    // reported again: a late close event must not make the
                    // next send fail with ECONNRESET instead of EPIPE.
                    if st.so_error == 0 && !st.reset_reported {
                        st.so_error = match e {
                            WSAECONNABORTED => le::ECONNRESET,
                            e => errno_of(e).0,
                        };
                    }
                }
            }
        }
        drop(st);
        self.changed();
    }

    /// Completes a connection in progress if Windows says it is done.
    fn refresh(&self, st: &mut State) {
        if st.phase != Phase::Connecting {
            return;
        }
        // A failed attempt can be reported writable as well; the error
        // decides.
        let r = self.sock.poll(pollbits::WRNORM);
        if r & (pollbits::ERR | pollbits::HUP) == 0 {
            if r & pollbits::WRNORM != 0 {
                st.phase = Phase::Connected;
            }
        } else {
            let mut b = [0u8; 4];
            let e = match self.sock.getsockopt(win::SOL_SOCKET, win::SO_ERROR, &mut b) {
                Ok(_) if i32::from_ne_bytes(b) != 0 => errno_of(i32::from_ne_bytes(b)).0,
                _ => le::ECONNREFUSED,
            };
            st.phase = Phase::Failed;
            st.so_error = e;
        }
    }

    fn stream(&self) -> bool {
        self.ty == SOCK_STREAM
    }

    /// Replaces the Winsock socket by the connected one sysd duplicated into
    /// this process, unless the socket left the phases `from` meanwhile.
    fn take_over(&self, info: &[u8], from: &[Phase], peer: Option<SocketAddr>) -> SysResult<()> {
        let new = Sock::from_protocol_info(info).map_err(errno_of)?;
        let w = watcher().ok_or(Errno(le::ENOBUFS))?;
        new.event_select(&w.event, fdev::ALL).map_err(errno_of)?;
        // Options the guest set before connecting.
        for (level, opt) in [
            (IPPROTO_TCP, win::TCP_NODELAY),
            (win::SOL_SOCKET, win::SO_KEEPALIVE),
        ] {
            let mut b = [0u8; 4];
            if self.sock.getsockopt(level, opt, &mut b).is_ok() {
                let _ = new.setsockopt(level, opt, &b);
            }
        }
        let mut st = lock(&self.st);
        if !from.contains(&st.phase) {
            // Another thread connected it meanwhile.
            return Err(Errno::EISCONN);
        }
        self.sock.adopt(new);
        st.phase = Phase::Connected;
        st.peer = peer;
        st.so_error = 0;
        st.peer_closed = false;
        st.reset = false;
        st.reset_reported = false;
        drop(st);
        self.changed();
        waitq::notify();
        Ok(())
    }

    /// Points the socket at the adapter for `target` ([`route`]).
    fn route(&self, st: &mut State, target: &SocketAddr) -> SysResult<()> {
        route::apply(&self.sock, st.bound_if, &mut st.set_if, target)
    }

    fn connect_routed(&self, st: &mut State, target: &SocketAddr) -> Result<(), Failed> {
        self.route(st, target).map_err(Failed::Route)?;
        self.sock
            .connect(&win_sockaddr(target))
            .map_err(Failed::Windows)
    }

    /// Connects to the local network when the user or sysd has answered, or
    /// through the user's proxy when sysd has; the connection is in progress
    /// until then.
    fn connect_later(self: &Arc<Self>, target: SocketAddr) -> SysResult<()> {
        let through = through::takes(&target);
        {
            let mut st = lock(&self.st);
            match st.phase {
                Phase::Connecting | Phase::Asking => return Err(Errno(le::EALREADY)),
                Phase::Connected | Phase::Listening => return Err(Errno::EISCONN),
                Phase::Idle | Phase::Failed => {}
            }
            st.phase = Phase::Asking;
            st.so_error = 0;
            st.peer_closed = false;
            st.reset = false;
            st.reset_reported = false;
        }
        // A socket the app closes meanwhile is gone.
        let me = Arc::downgrade(self);
        let family = i32::from(self.family);
        let started = std::thread::Builder::new()
            .name("lx-inet-ask".into())
            .spawn(move || {
                let r = match (!through)
                    .then(|| local::access(local::Ask::Wait))
                    .flatten()
                {
                    _ if through => through::connect(family, &target).map(Some),
                    Some(local::Access::Allowed) => Ok(None),
                    Some(local::Access::ThroughHost) if me.strong_count() > 0 => local::gate()
                        .ok_or(le::ETIMEDOUT)
                        .and_then(|g| g.connect(family, target))
                        .map(Some),
                    _ => Err(le::ETIMEDOUT),
                };
                match (me.upgrade(), r) {
                    (Some(i), r) => i.answered(&target, through, r),
                    (None, Ok(Some(info))) => discard(&info),
                    (None, _) => {}
                }
            });
        if started.is_err() {
            lock(&self.st).phase = Phase::Idle;
            return Err(Errno(le::ENOBUFS));
        }
        Ok(())
    }

    /// Goes on with [`Self::connect_later`]: connects (`None`), takes sysd's
    /// socket, or fails.
    fn answered(&self, target: &SocketAddr, through: bool, r: Result<Option<Vec<u8>>, i32>) {
        let peer = through.then_some(*target);
        let failed = match r {
            Ok(Some(info)) => self.take_over(&info, &[Phase::Asking], peer).err(),
            Ok(None) => {
                let mut st = lock(&self.st);
                if st.phase != Phase::Asking {
                    return;
                }
                match self.connect_routed(&mut st, target) {
                    Ok(()) => {
                        st.phase = Phase::Connected;
                        None
                    }
                    Err(Failed::Windows(WOULDBLOCK)) => {
                        st.phase = Phase::Connecting;
                        None
                    }
                    Err(Failed::Route(e)) => Some(e),
                    Err(Failed::Windows(e)) => Some(errno_of(e)),
                }
            }
            Err(e) => Some(Errno(e)),
        };
        if let Some(e) = failed {
            let mut st = lock(&self.st);
            if st.phase == Phase::Asking {
                st.phase = Phase::Failed;
                st.so_error = e.0;
            }
        }
        self.changed();
        waitq::notify();
    }

    /// Validates and converts an address the caller passed for this
    /// socket. `None`: `AF_UNSPEC` (dissolve the association).
    fn addr_for(&self, b: &[u8], u: Use) -> SysResult<Option<SocketAddr>> {
        if b.len() < 2 {
            return Err(Errno::EINVAL);
        }
        let fam = u16::from_ne_bytes([b[0], b[1]]);
        let a = match fam {
            AF_INET => {
                if b.len() < size_of::<SockaddrIn>() {
                    return Err(Errno::EINVAL);
                }
                let a = from_linux(b).ok_or(Errno::EINVAL)?;
                if self.family == AF_INET6 {
                    // A dual-stack socket reaches IPv4 peers through
                    // v4-mapped addresses (sendto); bind and TCP connect
                    // take only AF_INET6 addresses, as on Linux.
                    if u == Use::Bind || self.stream() {
                        return Err(Errno::EAFNOSUPPORT);
                    }
                    let SocketAddr::V4(v) = a else {
                        return Err(Errno::EINVAL);
                    };
                    SocketAddr::V6(SocketAddrV6::new(v.ip().to_ipv6_mapped(), v.port(), 0, 0))
                } else {
                    a
                }
            }
            AF_INET6 => {
                if b.len() < SIN6_LEN_RFC2133 {
                    return Err(Errno::EINVAL);
                }
                if self.family != AF_INET6 {
                    return Err(Errno::EAFNOSUPPORT);
                }
                from_linux(b).ok_or(Errno::EINVAL)?
            }
            AF_UNSPEC => {
                // Linux binds an AF_INET socket to AF_UNSPEC with
                // INADDR_ANY, for old programs.
                if u == Use::Bind {
                    let s = SockaddrIn::from_bytes(b).ok_or(Errno::EINVAL)?;
                    if self.family != AF_INET || s.addr != [0; 4] {
                        return Err(Errno::EAFNOSUPPORT);
                    }
                    let port = u16::from_be_bytes(s.port);
                    return Ok(Some(SocketAddr::V4(SocketAddrV4::new(
                        Ipv4Addr::UNSPECIFIED,
                        port,
                    ))));
                }
                return Ok(None);
            }
            _ => return Err(Errno::EAFNOSUPPORT),
        };
        Ok(Some(if u == Use::Bind {
            a
        } else {
            // Linux connects and sends to the unspecified address on the
            // loopback interface; Windows refuses it.
            match a {
                SocketAddr::V4(v) if v.ip().is_unspecified() => {
                    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, v.port()))
                }
                SocketAddr::V6(v) if v.ip().is_unspecified() => SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::LOCALHOST,
                    v.port(),
                    v.flowinfo(),
                    v.scope_id(),
                )),
                a => a,
            }
        }))
    }

    fn any_addr(&self) -> SocketAddr {
        if self.family == AF_INET6 {
            SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0))
        } else {
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        }
    }
}

/// Connects a TCP socket to a loopback endpoint outside the container
/// (ADR 0148): called with the socket's Linux family (`AF_INET` or
/// `AF_INET6`) and the target, it answers `None` when the endpoint is not
/// one the host connects for (the connection then goes the usual way),
/// or the `WSAPROTOCOL_INFOW` bytes of a socket of that family already
/// connected to the target and duplicated into this process, or the
/// Linux errno of the failure.
pub type LoopbackConnector = dyn Fn(i32, SocketAddr) -> Option<Result<Vec<u8>, i32>> + Send + Sync;

static LOOPBACK_CONNECTOR: OnceLock<Box<LoopbackConnector>> = OnceLock::new();

/// Installs the process's [`LoopbackConnector`]; false when one is
/// already installed.
pub fn set_loopback_connector(f: Box<LoopbackConnector>) -> bool {
    LOOPBACK_CONNECTOR.set(f).is_ok()
}

/// The connector's answer for a TCP connection to `target`.
fn loopback_connect(family: u16, target: &SocketAddr) -> Option<Result<Vec<u8>, i32>> {
    if !target.ip().to_canonical().is_loopback() {
        return None;
    }
    let f = LOOPBACK_CONNECTOR.get()?;
    f(i32::from(family), *target)
}

/// An `AF_INET` or `AF_INET6` socket descriptor's object.
#[derive(Debug)]
pub struct InetSocket {
    inner: Arc<Inner>,
}

/// The result of a receive.
#[derive(Debug, Default)]
pub struct InetReceived {
    pub data: Vec<u8>,
    /// The value `recvmsg` returns (the datagram length with `MSG_TRUNC`).
    pub len: usize,
    /// `msg_flags` (`MSG_TRUNC`).
    pub flags: i32,
    /// The sender's Linux `sockaddr` (datagrams).
    pub from: Option<Vec<u8>>,
}

fn nonblock(file: &OpenFile, flags: i32) -> bool {
    file.status_flags() & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0
}

/// `ETIMEDOUT` of a receive or send timeout is `EAGAIN` on Linux.
fn timeout_is_eagain(e: Errno) -> Errno {
    if e == Errno::ETIMEDOUT {
        Errno::EAGAIN
    } else {
        e
    }
}

impl InetSocket {
    pub fn family(&self) -> i32 {
        i32::from(self.inner.family)
    }

    pub fn ty(&self) -> i32 {
        self.inner.ty
    }

    /// The socket's inode number.
    pub fn ino(&self) -> u64 {
        self.inner.ino
    }

    /// `bind` to a Linux `sockaddr`.
    pub fn bind(&self, addr: &[u8]) -> SysResult<()> {
        let a = self.inner.addr_for(addr, Use::Bind)?.ok_or(Errno::EINVAL)?;
        if (1..1024).contains(&a.port()) && crate::process::uid() != 0 {
            return Err(Errno::EACCES);
        }
        self.inner.sock.bind(&win_sockaddr(&a)).map_err(errno_of)
    }

    /// `listen`.
    pub fn listen(&self, backlog: i32) -> SysResult<()> {
        let i = &self.inner;
        if !i.stream() {
            return Err(Errno::EOPNOTSUPP);
        }
        let mut st = lock(&i.st);
        i.refresh(&mut st);
        if matches!(
            st.phase,
            Phase::Connected | Phase::Connecting | Phase::Asking
        ) {
            return Err(Errno::EINVAL);
        }
        // Linux binds an unbound socket to an ephemeral port; Windows
        // needs the bind.
        if i.sock.sockname().is_err() {
            i.sock
                .bind(&win_sockaddr(&i.any_addr()))
                .map_err(errno_of)?;
        }
        let n = if backlog < 0 {
            4096
        } else {
            backlog.clamp(1, 4096)
        };
        i.sock.listen(n).map_err(errno_of)?;
        st.phase = Phase::Listening;
        drop(st);
        i.changed();
        waitq::notify();
        Ok(())
    }

    /// `connect` to a Linux `sockaddr`.
    pub fn connect(&self, file: &OpenFile, addr: &[u8]) -> SysResult<()> {
        let i = &self.inner;
        let target = i.addr_for(addr, Use::Connect)?;
        if !i.stream() {
            let mut st = lock(&i.st);
            match target {
                Some(a) => {
                    through::check_datagram(&a)?;
                    i.route(&mut st, &a)?;
                    i.sock.connect(&win_sockaddr(&a)).map_err(errno_of)?;
                    st.udp_peer = true;
                    st.udp_to = Some(a);
                }
                None => {
                    // An all-zero address dissolves the association.
                    let _ = i.sock.connect(&win_sockaddr(&i.any_addr()));
                    st.udp_peer = false;
                    st.udp_to = None;
                }
            }
            drop(st);
            i.changed();
            return Ok(());
        }
        let Some(target) = target else {
            // Disconnecting a TCP socket: nothing to do for one that is
            // not connected; Windows cannot do it for one that is.
            let st = lock(&i.st);
            return match st.phase {
                Phase::Idle | Phase::Failed => Ok(()),
                _ => Err(Errno::EOPNOTSUPP),
            };
        };
        // A local proxy (ADR 0148): sysd connects; the wait for it holds
        // no lock the watcher thread needs.
        let brokered = {
            let mut st = lock(&i.st);
            i.refresh(&mut st);
            match st.phase {
                Phase::Connecting | Phase::Asking => return Err(Errno(le::EALREADY)),
                Phase::Connected | Phase::Listening => return Err(Errno::EISCONN),
                Phase::Idle | Phase::Failed => {}
            }
            drop(st);
            loopback_connect(i.family, &target)
        };
        if let Some(r) = brokered {
            return i.take_over(&r.map_err(Errno)?, &[Phase::Idle, Phase::Failed], None);
        }
        let mut later = false;
        if through::takes(&target) {
            i.connect_later(target)?;
            later = true;
        } else if !local::open() && local::is_local(&target) {
            match local::access(local::Ask::Start) {
                Some(local::Access::Allowed) => {}
                // Android drops the packets, and the attempt times out.
                Some(local::Access::Refused) => return Err(Errno::ETIMEDOUT),
                Some(local::Access::ThroughHost) | None => {
                    i.connect_later(target)?;
                    later = true;
                }
            }
        }
        if !later {
            let mut st = lock(&i.st);
            i.refresh(&mut st);
            match st.phase {
                Phase::Connecting | Phase::Asking => return Err(Errno(le::EALREADY)),
                Phase::Connected | Phase::Listening => return Err(Errno::EISCONN),
                Phase::Idle | Phase::Failed => {}
            }
            st.peer = None;
            if target.ip().is_loopback() {
                // Best effort: without it a refused loopback connection
                // takes Windows' SYN retries (seconds).
                let _ = i.sock.no_syn_retransmissions();
            }
            match i.connect_routed(&mut st, &target) {
                Ok(()) => {
                    st.phase = Phase::Connected;
                    drop(st);
                    i.changed();
                    waitq::notify();
                    return Ok(());
                }
                Err(Failed::Windows(WOULDBLOCK)) => {
                    st.phase = Phase::Connecting;
                    st.so_error = 0;
                    st.peer_closed = false;
                    st.reset = false;
                    st.reset_reported = false;
                }
                Err(Failed::Route(e)) => return Err(e),
                Err(Failed::Windows(e)) => return Err(errno_of(e)),
            }
        }
        i.changed();
        waitq::notify();
        if file.status_flags() & O_NONBLOCK != 0 {
            return Err(Errno(le::EINPROGRESS));
        }
        let timeout = lock(&i.st).sndtimeo;
        let r = waitq::wait_until(waitq::deadline_in(timeout), || {
            let mut st = lock(&i.st);
            i.refresh(&mut st);
            Ok(match st.phase {
                Phase::Connected => Some(Ok(())),
                Phase::Failed => {
                    let e = core::mem::take(&mut st.so_error);
                    Some(Err(Errno(if e == 0 { le::ECONNREFUSED } else { e })))
                }
                _ => None,
            })
        });
        match r {
            Ok(r) => r,
            // The connection goes on in the background, as on Linux.
            Err(Errno::ETIMEDOUT) => Err(Errno(le::EINPROGRESS)),
            Err(e) => Err(e),
        }
    }

    /// `accept4`: the new connection and the peer's Linux `sockaddr`.
    pub fn accept(&self, file: &OpenFile) -> SysResult<(InetSocket, Vec<u8>)> {
        let i = &self.inner;
        if !i.stream() {
            return Err(Errno::EOPNOTSUPP);
        }
        if lock(&i.st).phase != Phase::Listening {
            return Err(Errno::EINVAL);
        }
        let timeout = lock(&i.st).rcvtimeo;
        let (s, from) = waitq::wait_until(waitq::deadline_in(timeout), || {
            match i.sock.accept() {
                // Closed here: the app never sees it.
                Ok((_, from))
                    if from_win(&from).is_some_and(|a| local::drops(&a) || through::drops(&a)) =>
                {
                    if file.status_flags() & O_NONBLOCK != 0 {
                        Err(Errno::EAGAIN)
                    } else {
                        Ok(None)
                    }
                }
                Ok(x) => Ok(Some(x)),
                // A connection reset before it was accepted is skipped, as
                // Linux never queues it.
                Err(WOULDBLOCK) | Err(WSAECONNRESET) => {
                    if file.status_flags() & O_NONBLOCK != 0 {
                        Err(Errno::EAGAIN)
                    } else {
                        Ok(None)
                    }
                }
                Err(e) => Err(errno_of(e)),
            }
        })
        .map_err(timeout_is_eagain)?;
        let inner = Inner::new(s, i.family, i.ty, i.protocol, Phase::Connected)?;
        let peer = from_win(&from)
            .map(|a| linux_sockaddr(&a))
            .unwrap_or_default();
        Ok((InetSocket { inner }, peer))
    }

    /// `getsockname`: a Linux `sockaddr` (the unspecified address before
    /// a bind, as Linux).
    pub fn local_addr(&self) -> Vec<u8> {
        let a = self
            .inner
            .sock
            .sockname()
            .ok()
            .and_then(|b| from_win(&b))
            .unwrap_or_else(|| self.inner.any_addr());
        linux_sockaddr(&a)
    }

    /// `getpeername`.
    pub fn peer_addr(&self) -> SysResult<Vec<u8>> {
        let i = &self.inner;
        {
            let mut st = lock(&i.st);
            i.refresh(&mut st);
            let connected = if i.stream() {
                st.phase == Phase::Connected
            } else {
                st.udp_peer
            };
            if !connected {
                return Err(Errno::ENOTCONN);
            }
            if let Some(p) = &st.peer {
                return Ok(linux_sockaddr(p));
            }
        }
        let b = i.sock.peername().map_err(errno_of)?;
        from_win(&b)
            .map(|a| linux_sockaddr(&a))
            .ok_or(Errno::ENOTCONN)
    }

    /// `sendmsg`: returns the bytes sent. `to` is a Linux `sockaddr`.
    pub fn send(
        &self,
        file: &OpenFile,
        data: &[u8],
        to: Option<&[u8]>,
        flags: i32,
    ) -> SysResult<usize> {
        let r = self.send_inner(file, data, to, flags);
        if r == Err(Errno::EPIPE) && flags & MSG_NOSIGNAL == 0 {
            raise_sigpipe();
        }
        r
    }

    fn send_error(&self, e: WsaError) -> Errno {
        let mut st = lock(&self.inner.st);
        match e {
            WSAESHUTDOWN | WSAENOTCONN => Errno::EPIPE,
            WSAECONNRESET | WSAECONNABORTED if self.inner.stream() => {
                st.phase = Phase::Failed;
                st.reset = true;
                st.so_error = 0;
                if core::mem::replace(&mut st.reset_reported, true) {
                    Errno::EPIPE
                } else {
                    Errno::ECONNRESET
                }
            }
            e => errno_of(e),
        }
    }

    fn send_inner(
        &self,
        file: &OpenFile,
        data: &[u8],
        to: Option<&[u8]>,
        flags: i32,
    ) -> SysResult<usize> {
        let i = &self.inner;
        let wflags = flags & (MSG_OOB | MSG_DONTROUTE);
        let nb = nonblock(file, flags);
        let timeout = lock(&i.st).sndtimeo;
        let deadline = waitq::deadline_in(timeout);
        if !i.stream() {
            let dest = match to {
                Some(b) => i.addr_for(b, Use::SendTo)?,
                None => None,
            };
            let peer = {
                let st = lock(&i.st);
                if st.shut_wr {
                    return Err(Errno::EPIPE);
                }
                if dest.is_none() && !st.udp_peer {
                    return Err(Errno::EDESTADDRREQ);
                }
                dest.or(st.udp_to)
            };
            if let Some(a) = &peer {
                through::check_datagram(a)?;
            }
            // A datagram does not wait for the user's answer.
            if !local::open()
                && peer.is_some_and(|a| local::is_local(&a))
                && !matches!(
                    local::access(local::Ask::Start),
                    Some(local::Access::Allowed | local::Access::ThroughHost)
                )
            {
                return Err(Errno::EPERM);
            }
            if let Some(a) = &peer {
                i.route(&mut lock(&i.st), a)?;
            }
            let to = dest.map(|a| win_sockaddr(&a));
            return waitq::wait_until(deadline, || {
                let r = match &to {
                    Some(t) => i.sock.sendto(data, wflags, t),
                    None => i.sock.send(data, wflags),
                };
                match r {
                    Ok(n) => Ok(Some(n)),
                    Err(WOULDBLOCK) if nb => Err(Errno::EAGAIN),
                    Err(WOULDBLOCK) => Ok(None),
                    Err(e) => Err(errno_of(e)),
                }
            })
            .map_err(timeout_is_eagain);
        }
        // A stream socket must be connected (a connection in progress is
        // waited for, as Linux).
        waitq::wait_until(deadline, || {
            let mut st = lock(&i.st);
            i.refresh(&mut st);
            if st.shut_wr {
                return Err(Errno::EPIPE);
            }
            match st.phase {
                Phase::Connected => Ok(Some(())),
                Phase::Connecting | Phase::Asking if nb => Err(Errno::EAGAIN),
                Phase::Connecting | Phase::Asking => Ok(None),
                Phase::Failed if st.so_error != 0 => Err(Errno(core::mem::take(&mut st.so_error))),
                _ => Err(Errno::EPIPE),
            }
        })
        .map_err(timeout_is_eagain)?;
        let mut done = 0usize;
        let r = waitq::wait_until(deadline, || {
            loop {
                match i.sock.send(&data[done..], wflags) {
                    Ok(n) => {
                        done += n;
                        // After a short send, one more try: either more
                        // goes, or Winsock reports would-block and arms
                        // FD_WRITE for the wait.
                        if done == data.len() {
                            return Ok(Some(()));
                        }
                    }
                    Err(WOULDBLOCK) => {
                        if nb {
                            return if done > 0 {
                                Ok(Some(()))
                            } else {
                                Err(Errno::EAGAIN)
                            };
                        }
                        return Ok(None);
                    }
                    Err(_) if done > 0 => return Ok(Some(())),
                    Err(e) => return Err(self.send_error(e)),
                }
            }
        });
        match r {
            Ok(()) => Ok(done),
            Err(_) if done > 0 => Ok(done),
            Err(e) => Err(timeout_is_eagain(e)),
        }
    }

    fn recv_error(&self, e: WsaError) -> SysResult<()> {
        if self.inner.stream() && matches!(e, WSAECONNRESET | WSAECONNABORTED) {
            let mut st = lock(&self.inner.st);
            st.phase = Phase::Failed;
            st.reset = true;
            st.so_error = 0;
            if core::mem::replace(&mut st.reset_reported, true) {
                // Linux reports the reset once, then end of file.
                return Ok(());
            }
            return Err(Errno::ECONNRESET);
        }
        Err(errno_of(e))
    }

    /// `recvmsg` of up to `max` bytes.
    pub fn recv(&self, file: &OpenFile, max: usize, flags: i32) -> SysResult<InetReceived> {
        let i = &self.inner;
        if flags & MSG_ERRQUEUE != 0 {
            return Err(Errno::EAGAIN);
        }
        let wflags = flags & (MSG_PEEK | MSG_OOB);
        let nb = nonblock(file, flags);
        let timeout = lock(&i.st).rcvtimeo;
        let deadline = waitq::deadline_in(timeout);
        if !i.stream() {
            let mut buf = vec![0u8; DGRAM_MAX.max(max.min(DGRAM_MAX))];
            let (n, from) = waitq::wait_until(deadline, || {
                let mut r = i.sock.recvfrom(&mut buf, wflags);
                // What the local network may not send to the app is taken
                // off the queue and forgotten.
                while let Ok((_, from)) = &r
                    && from_win(from).is_some_and(|a| local::drops(&a) || through::drops(&a))
                {
                    if wflags & MSG_PEEK != 0 {
                        let _ = i.sock.recvfrom(&mut buf, 0);
                    }
                    r = i.sock.recvfrom(&mut buf, wflags);
                }
                match r {
                    Ok(x) => Ok(Some(x)),
                    // Unbound: nothing can arrive until it is bound.
                    Err(WOULDBLOCK) | Err(WSAEINVAL) => {
                        if lock(&i.st).shut_rd {
                            Ok(Some((0, Vec::new())))
                        } else if nb {
                            Err(Errno::EAGAIN)
                        } else {
                            Ok(None)
                        }
                    }
                    Err(WSAEMSGSIZE) => Err(Errno::EMSGSIZE),
                    Err(e) => Err(errno_of(e)),
                }
            })
            .map_err(timeout_is_eagain)?;
            let k = n.min(max);
            return Ok(InetReceived {
                data: buf[..k].to_vec(),
                len: if flags & MSG_TRUNC != 0 { n } else { k },
                flags: if n > max { MSG_TRUNC } else { 0 },
                from: from_win(&from).map(|a| linux_sockaddr(&a)),
            });
        }
        {
            let mut st = lock(&i.st);
            i.refresh(&mut st);
            match st.phase {
                Phase::Connected | Phase::Connecting | Phase::Asking => {}
                Phase::Failed if st.so_error != 0 => {
                    return Err(Errno(core::mem::take(&mut st.so_error)));
                }
                Phase::Failed if st.reset => {
                    return Ok(InetReceived::default());
                }
                _ => return Err(Errno::ENOTCONN),
            }
        }
        if max == 0 {
            return Ok(InetReceived::default());
        }
        let waitall = flags & MSG_WAITALL != 0 && flags & MSG_PEEK == 0;
        let cap = if waitall { max } else { max.min(STREAM_CHUNK) };
        let mut buf = vec![0u8; cap];
        let mut got = 0usize;
        let r = waitq::wait_until(deadline, || {
            {
                let mut st = lock(&i.st);
                i.refresh(&mut st);
                if matches!(st.phase, Phase::Connecting | Phase::Asking) {
                    return if nb { Err(Errno::EAGAIN) } else { Ok(None) };
                }
            }
            loop {
                match i.sock.recv(&mut buf[got..], wflags) {
                    Ok(0) => {
                        // The peer's FIN; poll reports it from now on even
                        // before the watcher sees FD_CLOSE.
                        if wflags & MSG_PEEK == 0 {
                            lock(&i.st).peer_closed = true;
                        }
                        return Ok(Some(()));
                    }
                    Ok(n) => {
                        got += n;
                        if !waitall || got == cap {
                            return Ok(Some(()));
                        }
                    }
                    Err(WOULDBLOCK) => {
                        if lock(&i.st).shut_rd || (got > 0 && nb) {
                            return Ok(Some(()));
                        }
                        if nb {
                            return Err(Errno::EAGAIN);
                        }
                        return Ok(None);
                    }
                    Err(WSAESHUTDOWN) => return Ok(Some(())),
                    Err(_) if got > 0 => return Ok(Some(())),
                    Err(e) => return self.recv_error(e).map(Some),
                }
            }
        });
        match r {
            Ok(()) => {}
            Err(_) if got > 0 => {}
            Err(e) => return Err(timeout_is_eagain(e)),
        }
        buf.truncate(got);
        Ok(InetReceived {
            len: got,
            data: buf,
            flags: 0,
            from: None,
        })
    }

    /// `shutdown`.
    pub fn shutdown(&self, how: i32) -> SysResult<()> {
        if !(SHUT_RD..=SHUT_RDWR).contains(&how) {
            return Err(Errno::EINVAL);
        }
        let i = &self.inner;
        let mut st = lock(&i.st);
        i.refresh(&mut st);
        let connected = match st.phase {
            Phase::Connected | Phase::Listening => true,
            _ => !i.stream() && st.udp_peer,
        };
        if !connected {
            return Err(Errno::ENOTCONN);
        }
        if how != SHUT_WR {
            st.shut_rd = true;
        }
        if how != SHUT_RD && !st.shut_wr {
            st.shut_wr = true;
            if i.stream() && st.phase == Phase::Connected {
                i.sock.shutdown_send().map_err(errno_of)?;
            }
        }
        drop(st);
        i.changed();
        waitq::notify();
        Ok(())
    }
}

// ---- options -----------------------------------------------------------------

fn int_bytes(v: i32) -> Vec<u8> {
    v.to_ne_bytes().to_vec()
}

/// An integer option value; options that Linux also takes as one byte
/// accept that.
fn int_arg(val: &[u8], byte_ok: bool) -> SysResult<i32> {
    match val.len() {
        n if n >= 4 => Ok(i32::from_ne_bytes([val[0], val[1], val[2], val[3]])),
        n if n >= 1 && byte_ok => Ok(i32::from(val[0])),
        _ => Err(Errno::EINVAL),
    }
}

fn timeval_bytes(t: Option<i128>) -> Vec<u8> {
    let us = t.unwrap_or(0) / 1000;
    let mut v = ((us / 1_000_000) as i64).to_ne_bytes().to_vec();
    v.extend_from_slice(&((us % 1_000_000) as i64).to_ne_bytes());
    v
}

fn timeval_arg(val: &[u8]) -> SysResult<Option<i128>> {
    let b = val.get(..16).ok_or(Errno::EINVAL)?;
    let s = i64::from_ne_bytes(b[..8].try_into().map_err(|_| Errno::EINVAL)?);
    let us = i64::from_ne_bytes(b[8..].try_into().map_err(|_| Errno::EINVAL)?);
    if !(0..1_000_000).contains(&us) {
        return Err(Errno(le::EDOM));
    }
    let ns = (i128::from(s) * 1_000_000 + i128::from(us)) * 1000;
    Ok(if ns <= 0 { None } else { Some(ns) })
}

/// How an option maps to Windows.
#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Int,
    /// A hop limit: -1 is the default; 0 only where `zero_ok`.
    Hops {
        default: i32,
        zero_ok: bool,
    },
}

impl InetSocket {
    /// The Windows level and option of a Linux option that maps directly.
    fn mapped(&self, level: i32, opt: i32) -> Option<(i32, i32, Kind, bool)> {
        let stream = self.inner.stream();
        let v6 = self.inner.family == AF_INET6;
        // (Windows level, option, kind, Linux accepts a byte)
        Some(match (level, opt) {
            (SOL_SOCKET, SO_KEEPALIVE) => (win::SOL_SOCKET, win::SO_KEEPALIVE, Kind::Bool, false),
            (SOL_SOCKET, SO_BROADCAST) => (win::SOL_SOCKET, win::SO_BROADCAST, Kind::Bool, false),
            (SOL_SOCKET, SO_OOBINLINE) => (win::SOL_SOCKET, win::SO_OOBINLINE, Kind::Bool, false),
            (IPPROTO_TCP, TCP_NODELAY) if stream => {
                (IPPROTO_TCP, win::TCP_NODELAY, Kind::Bool, false)
            }
            (IPPROTO_TCP, TCP_KEEPIDLE) if stream => {
                (IPPROTO_TCP, win::TCP_KEEPIDLE, Kind::Int, false)
            }
            (IPPROTO_TCP, TCP_KEEPINTVL) if stream => {
                (IPPROTO_TCP, win::TCP_KEEPINTVL, Kind::Int, false)
            }
            (IPPROTO_TCP, TCP_KEEPCNT) if stream => {
                (IPPROTO_TCP, win::TCP_KEEPCNT, Kind::Int, false)
            }
            (IPPROTO_IP, IP_TOS) => (IPPROTO_IP, win::IP_TOS, Kind::Int, true),
            (IPPROTO_IP, IP_TTL) => (
                IPPROTO_IP,
                win::IP_TTL,
                Kind::Hops {
                    default: win::DEFAULT_TTL,
                    zero_ok: false,
                },
                true,
            ),
            (IPPROTO_IP, IP_MULTICAST_TTL) if !stream => (
                IPPROTO_IP,
                win::IP_MULTICAST_TTL,
                Kind::Hops {
                    default: 1,
                    zero_ok: true,
                },
                true,
            ),
            (IPPROTO_IP, IP_MULTICAST_LOOP) if !stream => {
                (IPPROTO_IP, win::IP_MULTICAST_LOOP, Kind::Bool, true)
            }
            (IPPROTO_IPV6, IPV6_V6ONLY) if v6 => {
                (IPPROTO_IPV6, win::IPV6_V6ONLY, Kind::Bool, false)
            }
            (IPPROTO_IPV6, IPV6_UNICAST_HOPS) if v6 => (
                IPPROTO_IPV6,
                win::IPV6_UNICAST_HOPS,
                Kind::Hops {
                    default: win::DEFAULT_TTL,
                    zero_ok: true,
                },
                false,
            ),
            (IPPROTO_IPV6, IPV6_MULTICAST_IF) if v6 && !stream => {
                (IPPROTO_IPV6, win::IPV6_MULTICAST_IF, Kind::Int, false)
            }
            (IPPROTO_IPV6, IPV6_MULTICAST_HOPS) if v6 && !stream => (
                IPPROTO_IPV6,
                win::IPV6_MULTICAST_HOPS,
                Kind::Hops {
                    default: 1,
                    zero_ok: true,
                },
                false,
            ),
            (IPPROTO_IPV6, IPV6_MULTICAST_LOOP) if v6 && !stream => {
                (IPPROTO_IPV6, win::IPV6_MULTICAST_LOOP, Kind::Bool, false)
            }
            _ => return None,
        })
    }

    fn win_int(&self, level: i32, opt: i32) -> SysResult<i32> {
        let mut b = [0u8; 4];
        self.inner
            .sock
            .getsockopt(level, opt, &mut b)
            .map_err(errno_of)?;
        Ok(i32::from_ne_bytes(b))
    }

    fn set_win_int(&self, level: i32, opt: i32, v: i32) -> SysResult<()> {
        self.inner
            .sock
            .setsockopt(level, opt, &v.to_ne_bytes())
            .map_err(errno_of)
    }

    /// `getsockopt`: the option's bytes.
    pub fn getsockopt(&self, level: i32, opt: i32) -> SysResult<Vec<u8>> {
        let i = &self.inner;
        if let Some((wl, wo, kind, _)) = self.mapped(level, opt) {
            let v = self.win_int(wl, wo)?;
            return Ok(int_bytes(match kind {
                Kind::Bool => i32::from(v & 0xff != 0),
                _ => v,
            }));
        }
        let mut st = lock(&i.st);
        match (level, opt) {
            (SOL_SOCKET, SO_TYPE) => Ok(int_bytes(i.ty)),
            (SOL_SOCKET, SO_DOMAIN) => Ok(int_bytes(i32::from(i.family))),
            (SOL_SOCKET, SO_PROTOCOL) => Ok(int_bytes(i.protocol)),
            (SOL_SOCKET, SO_ACCEPTCONN) => Ok(int_bytes(i32::from(st.phase == Phase::Listening))),
            (SOL_SOCKET, SO_ERROR) => {
                i.refresh(&mut st);
                // lx records every error Linux would report here
                // (connection results and resets); Windows' own SO_ERROR
                // is not cleared by reading it.
                Ok(int_bytes(core::mem::take(&mut st.so_error)))
            }
            (SOL_SOCKET, SO_REUSEADDR) => Ok(int_bytes(i32::from(st.reuseaddr))),
            (SOL_SOCKET, SO_REUSEPORT) if !i.stream() => Ok(int_bytes(i32::from(st.reuseport))),
            (SOL_SOCKET, SO_SNDBUF) => match st.sndbuf {
                Some(v) => Ok(int_bytes(v)),
                None => {
                    drop(st);
                    Ok(int_bytes(self.win_int(win::SOL_SOCKET, win::SO_SNDBUF)?))
                }
            },
            (SOL_SOCKET, SO_RCVBUF) => match st.rcvbuf {
                Some(v) => Ok(int_bytes(v)),
                None => {
                    drop(st);
                    Ok(int_bytes(self.win_int(win::SOL_SOCKET, win::SO_RCVBUF)?))
                }
            },
            (SOL_SOCKET, SO_LINGER) => {
                drop(st);
                let mut b = [0u8; 4];
                i.sock
                    .getsockopt(win::SOL_SOCKET, win::SO_LINGER, &mut b)
                    .map_err(errno_of)?;
                let l = Linger {
                    onoff: i32::from(u16::from_ne_bytes([b[0], b[1]]) != 0),
                    linger: i32::from(u16::from_ne_bytes([b[2], b[3]])),
                };
                let mut v = l.onoff.to_ne_bytes().to_vec();
                v.extend_from_slice(&l.linger.to_ne_bytes());
                Ok(v)
            }
            (SOL_SOCKET, SO_RCVTIMEO) => Ok(timeval_bytes(st.rcvtimeo)),
            (SOL_SOCKET, SO_SNDTIMEO) => Ok(timeval_bytes(st.sndtimeo)),
            (SOL_SOCKET, SO_BINDTOIFINDEX) => Ok(int_bytes(st.bound_if as i32)),
            (SOL_SOCKET, SO_RCVLOWAT | SO_SNDLOWAT) => Ok(int_bytes(1)),
            (IPPROTO_IP, IP_MULTICAST_IF) if !i.stream() => {
                drop(st);
                let mut b = [0u8; 4];
                i.sock
                    .getsockopt(IPPROTO_IP, win::IP_MULTICAST_IF, &mut b)
                    .map_err(errno_of)?;
                Ok(b.to_vec())
            }
            // See `setsockopt`.
            (IPPROTO_IP, IP_MULTICAST_ALL) | (IPPROTO_IPV6, IPV6_MULTICAST_ALL) if !i.stream() => {
                Ok(int_bytes(0))
            }
            _ => Err(Errno::ENOPROTOOPT),
        }
    }

    /// Joins or leaves an IPv4 multicast group.
    fn group_v4(&self, join: bool, group: [u8; 4], interface: [u8; 4]) -> SysResult<()> {
        let opt = if join {
            win::IP_ADD_MEMBERSHIP
        } else {
            win::IP_DROP_MEMBERSHIP
        };
        let mut b = group.to_vec();
        b.extend_from_slice(&interface);
        self.inner
            .sock
            .setsockopt(IPPROTO_IP, opt, &b)
            .map_err(errno_of)
    }

    /// Joins or leaves an IPv6 multicast group.
    fn group_v6(&self, join: bool, group: [u8; 16], index: u32) -> SysResult<()> {
        let opt = if join {
            win::IPV6_ADD_MEMBERSHIP
        } else {
            win::IPV6_DROP_MEMBERSHIP
        };
        let mut b = group.to_vec();
        b.extend_from_slice(&index.to_ne_bytes());
        self.inner
            .sock
            .setsockopt(IPPROTO_IPV6, opt, &b)
            .map_err(errno_of)
    }

    /// `setsockopt`.
    pub fn setsockopt(&self, level: i32, opt: i32, val: &[u8]) -> SysResult<()> {
        let i = &self.inner;
        if let Some((wl, wo, kind, byte_ok)) = self.mapped(level, opt) {
            let v = int_arg(val, byte_ok)?;
            let v = match kind {
                Kind::Bool => i32::from(v != 0),
                Kind::Int => v,
                Kind::Hops { default, zero_ok } => match v {
                    -1 => default,
                    0 if !zero_ok => return Err(Errno::EINVAL),
                    0..=255 => v,
                    _ => return Err(Errno::EINVAL),
                },
            };
            return self.set_win_int(wl, wo, v);
        }
        match (level, opt) {
            (SOL_SOCKET, SO_REUSEADDR) => {
                let on = int_arg(val, false)? != 0;
                let mut st = lock(&i.st);
                st.reuseaddr = on;
                if !i.stream() {
                    let w = i32::from(st.reuseaddr || st.reuseport);
                    drop(st);
                    self.set_win_int(win::SOL_SOCKET, win::SO_REUSEADDR, w)?;
                }
                Ok(())
            }
            (SOL_SOCKET, SO_REUSEPORT) if !i.stream() => {
                let on = int_arg(val, false)? != 0;
                let mut st = lock(&i.st);
                st.reuseport = on;
                let w = i32::from(st.reuseaddr || st.reuseport);
                drop(st);
                self.set_win_int(win::SOL_SOCKET, win::SO_REUSEADDR, w)
            }
            (SOL_SOCKET, SO_SNDBUF | SO_SNDBUFFORCE | SO_RCVBUF | SO_RCVBUFFORCE) => {
                // Linux doubles the value for its bookkeeping and reports
                // the doubled value; Windows gets the value asked for.
                let v = int_arg(val, false)?.clamp(2304, i32::MAX / 2);
                let snd = matches!(opt, SO_SNDBUF | SO_SNDBUFFORCE);
                let wo = if snd { win::SO_SNDBUF } else { win::SO_RCVBUF };
                self.set_win_int(win::SOL_SOCKET, wo, v)?;
                let mut st = lock(&i.st);
                if snd {
                    st.sndbuf = Some(v * 2);
                } else {
                    st.rcvbuf = Some(v * 2);
                }
                Ok(())
            }
            (SOL_SOCKET, SO_LINGER) => {
                let on = int_arg(val, false)?;
                let secs = int_arg(val.get(4..).ok_or(Errno::EINVAL)?, false)?;
                let mut b = u16::from(on != 0).to_ne_bytes().to_vec();
                b.extend_from_slice(&(secs.clamp(0, i32::from(u16::MAX)) as u16).to_ne_bytes());
                i.sock
                    .setsockopt(win::SOL_SOCKET, win::SO_LINGER, &b)
                    .map_err(errno_of)
            }
            (SOL_SOCKET, SO_RCVTIMEO) => {
                lock(&i.st).rcvtimeo = timeval_arg(val)?;
                Ok(())
            }
            (SOL_SOCKET, SO_SNDTIMEO) => {
                lock(&i.st).sndtimeo = timeval_arg(val)?;
                Ok(())
            }
            (SOL_SOCKET, SO_BINDTOIFINDEX | SO_PROCESS_BINDTOIFINDEX) => {
                let v = u32::try_from(int_arg(val, false)?).map_err(|_| Errno::EINVAL)?;
                if v != 0
                    && !crate::sys::netif::adapters().is_ok_and(|l| l.iter().any(|a| a.index == v))
                {
                    return Err(Errno(le::ENODEV));
                }
                if opt == SO_BINDTOIFINDEX {
                    lock(&i.st).bound_if = v;
                } else {
                    route::set_process(v);
                }
                Ok(())
            }
            (SOL_SOCKET, SO_RCVLOWAT) => match int_arg(val, false)? {
                // Only the value Windows has.
                0 | 1 => Ok(()),
                _ => Err(Errno::ENOPROTOOPT),
            },
            (IPPROTO_IP, IP_MULTICAST_IF) if !i.stream() => {
                // An in_addr, ip_mreq or ip_mreqn: the interface address,
                // or the interface index in Windows' 0.0.0.x form.
                let addr: [u8; 4] = match val.len() {
                    4..=7 => val[..4].try_into().map_err(|_| Errno::EINVAL)?,
                    8..=11 => val[4..8].try_into().map_err(|_| Errno::EINVAL)?,
                    n if n >= 12 => {
                        let m = IpMreqn {
                            multiaddr: [0; 4],
                            address: val[4..8].try_into().map_err(|_| Errno::EINVAL)?,
                            ifindex: i32::from_ne_bytes(
                                val[8..12].try_into().map_err(|_| Errno::EINVAL)?,
                            ),
                        };
                        if m.address == [0; 4] && m.ifindex > 0 {
                            (m.ifindex as u32).to_be_bytes()
                        } else {
                            m.address
                        }
                    }
                    _ => return Err(Errno::EINVAL),
                };
                i.sock
                    .setsockopt(IPPROTO_IP, win::IP_MULTICAST_IF, &addr)
                    .map_err(errno_of)
            }
            (IPPROTO_IP, IP_ADD_MEMBERSHIP | IP_DROP_MEMBERSHIP) if !i.stream() => {
                // An ip_mreqn or ip_mreq.
                let four = |at: usize| -> SysResult<[u8; 4]> {
                    let b = val.get(at..at + 4).ok_or(Errno::EINVAL)?;
                    b.try_into().map_err(|_| Errno::EINVAL)
                };
                let (group, address) = (four(0)?, four(4)?);
                let index = if val.len() >= size_of::<IpMreqn>() {
                    i32::from_ne_bytes(four(8)?)
                } else {
                    0
                };
                let interface = if address == [0; 4] && index > 0 {
                    interface_v4(index as u32)
                } else {
                    address
                };
                self.group_v4(opt == IP_ADD_MEMBERSHIP, group, interface)
            }
            (IPPROTO_IPV6, IPV6_ADD_MEMBERSHIP | IPV6_DROP_MEMBERSHIP)
                if !i.stream() && i.family == AF_INET6 =>
            {
                if val.len() < size_of::<Ipv6Mreq>() {
                    return Err(Errno::EINVAL);
                }
                let group = val[..16].try_into().map_err(|_| Errno::EINVAL)?;
                let index = val[16..20].try_into().map_err(|_| Errno::EINVAL)?;
                self.group_v6(opt == IPV6_ADD_MEMBERSHIP, group, u32::from_ne_bytes(index))
            }
            // As `java.net.MulticastSocket` joins.
            (IPPROTO_IP | IPPROTO_IPV6, MCAST_JOIN_GROUP | MCAST_LEAVE_GROUP) if !i.stream() => {
                if val.len() < size_of::<GroupReq>() {
                    return Err(Errno::EINVAL);
                }
                let index = u32::from_ne_bytes(val[..4].try_into().map_err(|_| Errno::EINVAL)?);
                let join = opt == MCAST_JOIN_GROUP;
                match (
                    level,
                    from_linux(&val[core::mem::offset_of!(GroupReq, group)..]),
                ) {
                    (IPPROTO_IP, Some(SocketAddr::V4(a))) => {
                        self.group_v4(join, a.ip().octets(), interface_v4(index))
                    }
                    (IPPROTO_IPV6, Some(SocketAddr::V6(a))) if i.family == AF_INET6 => {
                        self.group_v6(join, a.ip().octets(), index)
                    }
                    _ => Err(Errno::EINVAL),
                }
            }
            // Windows gives a socket the groups it joined itself, which is
            // what turning these off asks for.
            (IPPROTO_IP, IP_MULTICAST_ALL) | (IPPROTO_IPV6, IPV6_MULTICAST_ALL) if !i.stream() => {
                match int_arg(val, level == IPPROTO_IP)? {
                    0 => Ok(()),
                    1 => Err(Errno::ENOPROTOOPT),
                    _ => Err(Errno::EINVAL),
                }
            }
            _ => Err(Errno::ENOPROTOOPT),
        }
    }
}

/// Windows' form of an interface index where it takes an IPv4 address:
/// 0.0.0.x, and 0.0.0.0 for none.
fn interface_v4(index: u32) -> [u8; 4] {
    index.to_be_bytes()
}

// ---- the descriptor ----------------------------------------------------------

impl FileOps for InetSocket {
    fn read(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let r = self.recv(file, buf.len(), 0)?;
        crate::pipe::copy_to_user(buf, 0, &r.data)?;
        Ok(r.data.len())
    }

    fn write(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let data = crate::pipe::copy_from_user(buf, 0, buf.len())?;
        self.send(file, &data, None, 0)
    }

    fn stat(&self) -> SysResult<StatData> {
        Ok(StatData {
            // sockfs.
            dev: 0x8,
            ino: self.inner.ino,
            mode: S_IFSOCK | 0o777,
            nlink: 1,
            uid: crate::process::uid(),
            gid: crate::process::gid(),
            blksize: 4096,
            ..StatData::default()
        })
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(format!("socket:[{}]", self.inner.ino).into_bytes())
    }

    fn poll_generation(&self) -> u64 {
        self.inner.events.load(Ordering::SeqCst)
    }

    fn poll(&self) -> u32 {
        let i = &self.inner;
        let mut st = lock(&i.st);
        i.refresh(&mut st);
        let err = if st.so_error != 0 { POLLERR } else { 0 };
        let probe = |ev| i.sock.poll(ev);
        if !i.stream() {
            let p = probe(pollbits::RDNORM | pollbits::WRNORM);
            let mut ev = err;
            if p & pollbits::RDNORM != 0 || st.shut_rd {
                ev |= POLLIN | POLLRDNORM;
            }
            if p & pollbits::WRNORM != 0 || st.shut_wr {
                ev |= POLLOUT | POLLWRNORM;
            }
            if st.shut_rd && st.shut_wr {
                ev |= POLLHUP;
            }
            return ev;
        }
        let closed = POLLIN | POLLRDNORM | POLLRDHUP | POLLOUT | POLLWRNORM | POLLHUP;
        match st.phase {
            Phase::Listening => {
                if probe(pollbits::RDNORM) & pollbits::RDNORM != 0 {
                    POLLIN | POLLRDNORM
                } else {
                    0
                }
            }
            Phase::Connecting | Phase::Asking => 0,
            Phase::Idle => POLLOUT | POLLWRNORM | POLLHUP,
            Phase::Failed => closed | err,
            Phase::Connected => {
                let p = probe(pollbits::RDNORM | pollbits::WRNORM);
                if st.reset || p & pollbits::ERR != 0 {
                    return closed | err;
                }
                let mut ev = err;
                if p & pollbits::RDNORM != 0 {
                    ev |= POLLIN | POLLRDNORM;
                }
                let rd_closed = st.peer_closed || p & pollbits::HUP != 0 || st.shut_rd;
                if rd_closed {
                    ev |= POLLIN | POLLRDNORM | POLLRDHUP;
                }
                if p & pollbits::WRNORM != 0 || st.shut_wr {
                    ev |= POLLOUT | POLLWRNORM;
                }
                if (st.peer_closed || st.shut_rd) && st.shut_wr {
                    ev |= POLLHUP;
                }
                ev
            }
        }
    }

    fn ioctl(&self, _file: &OpenFile, cmd: u32, arg: usize) -> SysResult<i64> {
        let i = &self.inner;
        match cmd {
            SIOCINQ => {
                if lock(&i.st).phase == Phase::Listening {
                    return Err(Errno::EINVAL);
                }
                let n = if i.stream() {
                    i.sock.nread().map_err(errno_of)?
                } else {
                    // The size of the next datagram, as Linux.
                    let mut buf = vec![0u8; DGRAM_MAX];
                    match i.sock.recvfrom(&mut buf, MSG_PEEK) {
                        Ok((n, _)) => n as u32,
                        Err(_) => 0,
                    }
                };
                crate::fd::put_int(arg, n.min(i32::MAX as u32) as i32)
            }
            SIOCOUTQ => {
                if lock(&i.st).phase == Phase::Listening {
                    return Err(Errno::EINVAL);
                }
                let n = if i.stream() && lock(&i.st).phase == Phase::Connected {
                    i.sock.tcp_unacked().unwrap_or(0)
                } else {
                    0
                };
                crate::fd::put_int(arg, n.min(i32::MAX as u32) as i32)
            }
            _ => ifaces::ioctl(cmd, arg).unwrap_or(Err(Errno::ENOTTY)),
        }
    }
}

fn check_args(domain: i32, ty: i32, protocol: i32) -> SysResult<(u16, i32, i32)> {
    if ty & !(SOCK_TYPE_MASK | SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let family = match domain {
        2 => AF_INET,
        10 => AF_INET6,
        _ => return Err(Errno::EAFNOSUPPORT),
    };
    // As Android's kernel, before the type and protocol are looked at.
    check_access()?;
    let base = ty & SOCK_TYPE_MASK;
    let protocol = match (base, protocol) {
        (SOCK_STREAM, 0 | IPPROTO_TCP) => IPPROTO_TCP,
        (SOCK_DGRAM, 0 | IPPROTO_UDP) => IPPROTO_UDP,
        (SOCK_STREAM | SOCK_DGRAM, _) => return Err(Errno::EPROTONOSUPPORT),
        // An app has no CAP_NET_RAW.
        (SOCK_RAW, _) => return Err(Errno::EPERM),
        _ => return Err(Errno::ESOCKTNOSUPPORT),
    };
    Ok((family, base, protocol))
}

fn new_socket(family: u16, base: i32, protocol: i32) -> SysResult<InetSocket> {
    let wfam = if family == AF_INET6 {
        win::AF_INET6
    } else {
        win::AF_INET
    };
    let sock = Sock::new(i32::from(wfam), base, protocol).map_err(errno_of)?;
    if family == AF_INET6 {
        // Linux's default (net.ipv6.bindv6only = 0): dual-stack.
        sock.setsockopt(IPPROTO_IPV6, win::IPV6_V6ONLY, &0i32.to_ne_bytes())
            .map_err(errno_of)?;
    }
    if base == SOCK_DGRAM {
        let _ = sock.no_udp_connreset();
    }
    Ok(InetSocket {
        inner: Inner::new(sock, family, base, protocol, Phase::Idle)?,
    })
}

fn install(s: InetSocket, flags: i32) -> SysResult<i32> {
    let f = Arc::new(OpenFile::new(
        Box::new(s),
        O_RDWR | (flags as u32 & O_NONBLOCK),
    ));
    FDS.insert(f, flags & SOCK_CLOEXEC != 0, 0)
}

/// `socket` for `AF_INET` and `AF_INET6`.
pub fn socket(domain: i32, ty: i32, protocol: i32) -> SysResult<i32> {
    let (family, base, protocol) = check_args(domain, ty, protocol)?;
    install(new_socket(family, base, protocol)?, ty)
}

/// Whether this process may use the network as an app holding Android's
/// `INTERNET` permission: always outside an AppContainer, and inside one
/// when the token has the `internetClient` capability, which sysd grants
/// for that permission (ADR 0100). Read once from the token, which cannot
/// change while the process runs.
pub fn network_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| os::app_container_internet().unwrap_or(true))
}

/// `EACCES` unless [`network_allowed`]: what Android gives an app without
/// `INTERNET` (it is not in the `inet` group) for an internet socket and
/// for a connection to netd's resolver socket.
pub fn check_access() -> SysResult<()> {
    if network_allowed() {
        Ok(())
    } else {
        Err(Errno::EACCES)
    }
}

/// The internet socket behind `fd`, with its description.
pub fn inet_of(fd: i32) -> SysResult<Arc<OpenFile>> {
    let f = FDS.get(fd)?;
    if f.downcast::<InetSocket>().is_none() {
        return Err(Errno::ENOTSOCK);
    }
    Ok(f)
}

/// Whether `fd` is an internet socket.
pub fn is_inet(fd: i32) -> bool {
    FDS.get(fd)
        .is_ok_and(|f| f.downcast::<InetSocket>().is_some())
}

/// `accept4`: the new descriptor and the peer's Linux `sockaddr`.
pub fn accept4(fd: i32, flags: i32) -> SysResult<(i32, Vec<u8>)> {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let f = inet_of(fd)?;
    let s = f.downcast::<InetSocket>().ok_or(Errno::ENOTSOCK)?;
    let (c, peer) = s.accept(&f)?;
    Ok((install(c, flags)?, peer))
}

/// Starts Winsock and the watcher thread now instead of at the first
/// socket (for a host that wants failures at start-up).
pub fn init() -> SysResult<()> {
    os::startup();
    watcher().map(|_| ()).ok_or(Errno(le::ENOBUFS))
}

#[cfg(test)]
mod tests;
