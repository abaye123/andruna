//! Internet socket tests, through the system call dispatch (the path
//! guest code takes) on loopback.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use super::*;
use crate::linux::errno::*;
use crate::linux::syscall_nr::{NATIVE, Sysno};

/// `struct msghdr` (LP64).
#[repr(C)]
#[derive(Default)]
struct MsgHdr {
    name: u64,
    namelen: u32,
    _pad: u32,
    iov: u64,
    iovlen: u64,
    control: u64,
    controllen: u64,
    flags: i32,
    _pad2: u32,
}

const _: () = assert!(size_of::<MsgHdr>() == 56);

fn sys(s: Sysno, a: [i64; 6]) -> Result<i64, i32> {
    // SAFETY: every caller passes pointers to live buffers of the sizes
    // the call expects.
    let r = unsafe { crate::syscall_without_delivery(NATIVE.number(s).unwrap(), a) };
    if r < 0 {
        Err(crate::errno::errno())
    } else {
        Ok(r)
    }
}

fn p<T>(v: &T) -> i64 {
    v as *const T as i64
}

fn pm<T>(v: &mut T) -> i64 {
    v as *mut T as i64
}

fn socket(domain: i32, ty: i32) -> i32 {
    sys(
        Sysno::Socket,
        [i64::from(domain), i64::from(ty), 0, 0, 0, 0],
    )
    .unwrap() as i32
}

fn close(fd: i32) {
    sys(Sysno::Close, [i64::from(fd), 0, 0, 0, 0, 0]).unwrap();
}

fn v4(ip: [u8; 4], port: u16) -> Vec<u8> {
    linux_sockaddr(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(ip), port)))
}

fn v6(ip: Ipv6Addr, port: u16) -> Vec<u8> {
    linux_sockaddr(&SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0)))
}

fn bind(fd: i32, a: &[u8]) -> Result<i64, i32> {
    sys(
        Sysno::Bind,
        [i64::from(fd), a.as_ptr() as i64, a.len() as i64, 0, 0, 0],
    )
}

fn connect(fd: i32, a: &[u8]) -> Result<i64, i32> {
    sys(
        Sysno::Connect,
        [i64::from(fd), a.as_ptr() as i64, a.len() as i64, 0, 0, 0],
    )
}

fn name(fd: i32, peer: bool) -> Result<SocketAddr, i32> {
    let mut b = [0u8; 128];
    let mut len = 128i32;
    let s = if peer {
        Sysno::Getpeername
    } else {
        Sysno::Getsockname
    };
    sys(s, [i64::from(fd), pm(&mut b), pm(&mut len), 0, 0, 0])?;
    Ok(from_linux(&b[..len as usize]).unwrap())
}

fn send(fd: i32, data: &[u8], flags: i32) -> Result<i64, i32> {
    sys(
        Sysno::Sendto,
        [
            i64::from(fd),
            data.as_ptr() as i64,
            data.len() as i64,
            i64::from(flags),
            0,
            0,
        ],
    )
}

fn sendto(fd: i32, data: &[u8], to: &[u8]) -> Result<i64, i32> {
    sys(
        Sysno::Sendto,
        [
            i64::from(fd),
            data.as_ptr() as i64,
            data.len() as i64,
            0,
            to.as_ptr() as i64,
            to.len() as i64,
        ],
    )
}

fn recv(fd: i32, max: usize, flags: i32) -> Result<Vec<u8>, i32> {
    let mut b = vec![0u8; max];
    let n = sys(
        Sysno::Recvfrom,
        [
            i64::from(fd),
            b.as_mut_ptr() as i64,
            max as i64,
            i64::from(flags),
            0,
            0,
        ],
    )?;
    b.truncate(n as usize);
    Ok(b)
}

fn recvfrom(fd: i32, max: usize, flags: i32) -> Result<(Vec<u8>, i64, SocketAddr), i32> {
    let mut b = vec![0u8; max];
    let mut a = [0u8; 128];
    let mut len = 128i32;
    let n = sys(
        Sysno::Recvfrom,
        [
            i64::from(fd),
            b.as_mut_ptr() as i64,
            max as i64,
            i64::from(flags),
            pm(&mut a),
            pm(&mut len),
        ],
    )?;
    b.truncate((n as usize).min(max));
    Ok((b, n, from_linux(&a[..len as usize]).unwrap()))
}

fn getopt(fd: i32, level: i32, opt: i32) -> Result<i32, i32> {
    let mut v = 0i32;
    let mut len = 4i32;
    sys(
        Sysno::Getsockopt,
        [
            i64::from(fd),
            i64::from(level),
            i64::from(opt),
            pm(&mut v),
            pm(&mut len),
            0,
        ],
    )?;
    Ok(v)
}

fn setopt(fd: i32, level: i32, opt: i32, v: i32) -> Result<i64, i32> {
    sys(
        Sysno::Setsockopt,
        [i64::from(fd), i64::from(level), i64::from(opt), p(&v), 4, 0],
    )
}

fn ioctl_int(fd: i32, cmd: u32) -> Result<i32, i32> {
    let mut v = -1i32;
    sys(
        Sysno::Ioctl,
        [i64::from(fd), i64::from(cmd), pm(&mut v), 0, 0, 0],
    )?;
    Ok(v)
}

fn poll1(fd: i32, events: u32, ms: i32) -> u32 {
    let mut fds = [PollFd {
        fd,
        events: events as i16,
        revents: 0,
    }];
    // ppoll: arm64 has no poll.
    let ts = crate::linux::time::Timespec {
        tv_sec: i64::from(ms / 1000),
        tv_nsec: i64::from(ms % 1000) * 1_000_000,
    };
    let tp = if ms < 0 { 0 } else { p(&ts) };
    sys(Sysno::Ppoll, [pm(&mut fds), 1, tp, 0, 8, 0]).unwrap();
    fds[0].revents as u16 as u32
}

/// A listening TCP socket on the loopback address and its port.
fn listener(family: i32) -> (i32, u16) {
    let l = socket(family, SOCK_STREAM | SOCK_CLOEXEC);
    let a = if family == 2 {
        v4([127, 0, 0, 1], 0)
    } else {
        v6(Ipv6Addr::LOCALHOST, 0)
    };
    bind(l, &a).unwrap();
    sys(Sysno::Listen, [i64::from(l), 8, 0, 0, 0, 0]).unwrap();
    let port = name(l, false).unwrap().port();
    assert_ne!(port, 0);
    (l, port)
}

fn accept(l: i32, flags: i32) -> Result<(i32, SocketAddr), i32> {
    let mut a = [0u8; 128];
    let mut len = 128i32;
    let fd = sys(
        Sysno::Accept4,
        [
            i64::from(l),
            pm(&mut a),
            pm(&mut len),
            i64::from(flags),
            0,
            0,
        ],
    )?;
    Ok((fd as i32, from_linux(&a[..len as usize]).unwrap()))
}

/// A connected TCP pair over loopback (client, server).
fn tcp_pair(family: i32) -> (i32, i32) {
    let (l, port) = listener(family);
    let c = socket(family, SOCK_STREAM);
    let a = if family == 2 {
        v4([127, 0, 0, 1], port)
    } else {
        v6(Ipv6Addr::LOCALHOST, port)
    };
    connect(c, &a).unwrap();
    let (s, _) = accept(l, 0).unwrap();
    close(l);
    (c, s)
}

#[test]
fn tcp_loopback_blocking() {
    let (l, port) = listener(2);
    assert_eq!(getopt(l, SOL_SOCKET, SO_ACCEPTCONN), Ok(1));
    let t = std::thread::spawn(move || {
        let c = socket(2, SOCK_STREAM);
        connect(c, &v4([127, 0, 0, 1], port)).unwrap();
        assert_eq!(send(c, b"hello", 0), Ok(5));
        // The server's reply, then its FIN.
        let r = recv(c, 16, MSG_WAITALL).unwrap();
        assert_eq!(r, b"world");
        assert_eq!(recv(c, 16, 0), Ok(Vec::new()));
        let local = name(c, false).unwrap();
        close(c);
        local
    });
    let (s, peer) = accept(l, SOCK_CLOEXEC).unwrap();
    assert_eq!(peer.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    // Wait until the data is there, then look at it without taking it.
    assert_ne!(poll1(s, POLLIN, 5000) & POLLIN, 0);
    assert_eq!(ioctl_int(s, SIOCINQ), Ok(5));
    assert_eq!(recv(s, 2, MSG_PEEK), Ok(b"he".to_vec()));
    assert_eq!(recv(s, 16, 0), Ok(b"hello".to_vec()));
    assert_eq!(name(s, true).unwrap(), peer);
    // write/read on the descriptor work as send/recv.
    let w = sys(
        Sysno::Write,
        [i64::from(s), b"world".as_ptr() as i64, 5, 0, 0, 0],
    );
    assert_eq!(w, Ok(5));
    sys(
        Sysno::Shutdown,
        [i64::from(s), i64::from(SHUT_WR), 0, 0, 0, 0],
    )
    .unwrap();
    // Send after shutdown: EPIPE (MSG_NOSIGNAL: no SIGPIPE).
    assert_eq!(send(s, b"x", MSG_NOSIGNAL), Err(EPIPE));
    let local = t.join().unwrap();
    assert_eq!(local, peer);
    // The client is gone: end of file, and poll reports the hang-up.
    assert_eq!(recv(s, 16, 0), Ok(Vec::new()));
    let ev = poll1(s, POLLIN | POLLRDHUP, 1000);
    assert_ne!(ev & POLLRDHUP, 0, "{ev:#x}");
    assert_ne!(ev & POLLHUP, 0, "{ev:#x}");
    close(s);
    close(l);
}

#[test]
fn tcp_nonblocking_connect_and_poll() {
    let (l, port) = listener(2);
    let c = socket(2, SOCK_STREAM | SOCK_NONBLOCK);
    // Not connected yet: Linux reports POLLOUT | POLLHUP.
    assert_eq!(poll1(c, POLLIN | POLLOUT, 0), POLLOUT | POLLHUP);
    match connect(c, &v4([127, 0, 0, 1], port)) {
        Err(EINPROGRESS) => {
            // Still in progress, or already done on loopback.
            let again = connect(c, &v4([127, 0, 0, 1], port));
            assert!(matches!(again, Err(EALREADY) | Err(EISCONN)), "{again:?}");
        }
        r => assert_eq!(r, Ok(0)),
    }
    let ev = poll1(c, POLLOUT, 5000);
    assert_eq!(ev & (POLLOUT | POLLERR), POLLOUT, "{ev:#x}");
    assert_eq!(getopt(c, SOL_SOCKET, SO_ERROR), Ok(0));
    assert_eq!(connect(c, &v4([127, 0, 0, 1], port)), Err(EISCONN));
    let (s, _) = accept(l, SOCK_NONBLOCK).unwrap();
    // Nothing to read yet.
    assert_eq!(recv(s, 16, 0), Err(EAGAIN));
    assert_eq!(recv(c, 16, MSG_DONTWAIT), Err(EAGAIN));
    assert_eq!(poll1(s, POLLIN, 0) & POLLIN, 0);
    // The listener has nothing pending.
    let fl = sys(Sysno::Fcntl, [i64::from(l), 3, 0, 0, 0, 0]).unwrap();
    sys(
        Sysno::Fcntl,
        [i64::from(l), 4, fl | i64::from(O_NONBLOCK), 0, 0, 0],
    )
    .unwrap();
    assert_eq!(accept(l, 0).map(|_| ()), Err(EAGAIN));
    assert_eq!(send(c, b"abc", 0), Ok(3));
    assert_ne!(poll1(s, POLLIN, 5000) & POLLIN, 0);
    assert_eq!(recv(s, 16, 0), Ok(b"abc".to_vec()));
    for fd in [c, s, l] {
        close(fd);
    }
}

#[test]
fn tcp_refused_connection() {
    // A port bound but not listening refuses connections. (A port bound
    // and closed again can be the client's own next ephemeral port, and a
    // TCP connection to itself succeeds.)
    let tmp = socket(2, SOCK_STREAM);
    bind(tmp, &v4([127, 0, 0, 1], 0)).unwrap();
    let port = name(tmp, false).unwrap().port();
    let to = v4([127, 0, 0, 1], port);

    let c = socket(2, SOCK_STREAM);
    let t0 = Instant::now();
    assert_eq!(connect(c, &to), Err(ECONNREFUSED));
    let took = t0.elapsed();
    // Windows retries SYNs on a reset for about two seconds unless told
    // not to (`SIO_TCP_INITIAL_RTO`).
    assert!(took < Duration::from_millis(1500), "{took:?}");
    close(c);

    let c = socket(2, SOCK_STREAM | SOCK_NONBLOCK);
    assert_eq!(connect(c, &to), Err(EINPROGRESS));
    let ev = poll1(c, POLLOUT, 5000);
    assert_ne!(ev & POLLERR, 0, "{ev:#x}");
    assert_ne!(ev & POLLHUP, 0, "{ev:#x}");
    assert_eq!(getopt(c, SOL_SOCKET, SO_ERROR), Ok(ECONNREFUSED));
    // Read once.
    assert_eq!(getopt(c, SOL_SOCKET, SO_ERROR), Ok(0));
    close(c);
    close(tmp);
}

/// A gate the test answers for (ADR 0247).
struct TestGate;

static GATE: std::sync::Mutex<(Option<local::Access>, Option<SocketAddr>)> =
    std::sync::Mutex::new((None, None));

impl local::Gate for TestGate {
    fn access(&self, ask: local::Ask) -> Option<local::Access> {
        loop {
            let a = GATE.lock().unwrap().0;
            if a.is_some() || ask != local::Ask::Wait {
                return a;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// As sysd's connector: a connected socket, here to a server of the test.
    fn connect(&self, family: i32, _: SocketAddr) -> Result<Vec<u8>, i32> {
        assert_eq!(family, 2);
        let to = GATE.lock().unwrap().1.ok_or(ETIMEDOUT)?;
        let s = std::net::TcpStream::connect(to).map_err(|_| ECONNREFUSED)?;
        Ok(duplicate_for_test(&s))
    }
}

fn duplicate_for_test(s: &std::net::TcpStream) -> Vec<u8> {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock as ws;
    let mut info = ws::WSAPROTOCOL_INFOW::default();
    // SAFETY: a live socket, this process, a valid out structure.
    let r = unsafe {
        ws::WSADuplicateSocketW(
            ws::SOCKET(s.as_raw_socket() as usize),
            std::process::id(),
            &mut info,
        )
    };
    assert_eq!(r, 0);
    // SAFETY: a plain-data structure viewed as its bytes.
    unsafe {
        std::slice::from_raw_parts(
            &info as *const ws::WSAPROTOCOL_INFOW as *const u8,
            size_of::<ws::WSAPROTOCOL_INFOW>(),
        )
    }
    .to_vec()
}

/// The local network's permission on every path of a socket: refused, not
/// answered yet, and allowed after the process started. The address is of
/// nobody: nothing may be sent to it.
#[test]
fn the_local_network_needs_an_answer() {
    let _turn = lock(&PROCESS_WIDE);
    assert!(local::set_gate(Box::new(TestGate)));
    let answer = |a| GATE.lock().unwrap().0 = a;
    let lan: SocketAddr = "10.255.255.1:9".parse().unwrap();
    let to = v4([10, 255, 255, 1], 9);
    let mapped = linux_sockaddr(&"[::ffff:10.255.255.1]:9".parse().unwrap());
    let group = v4([239, 255, 255, 250], 1900);

    // Refused: as if every packet was dropped, but at once.
    answer(Some(local::Access::Refused));
    let t0 = Instant::now();
    for (domain, a) in [(2, &to), (10, &mapped)] {
        for flags in [0, SOCK_NONBLOCK] {
            let c = socket(domain, SOCK_STREAM | flags);
            assert_eq!(connect(c, a), Err(ETIMEDOUT));
            close(c);
        }
        let u = socket(domain, SOCK_DGRAM);
        assert_eq!(sendto(u, b"x", a), Err(EPERM));
        // Connecting a datagram socket sends nothing.
        assert_eq!(connect(u, a), Ok(0));
        assert_eq!(send(u, b"x", 0), Err(EPERM));
        close(u);
    }
    let u = socket(2, SOCK_DGRAM);
    assert_eq!(sendto(u, b"x", &group), Err(EPERM));
    close(u);
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert!(local::drops(&lan));
    assert!(!local::drops(&"8.8.8.8:53".parse().unwrap()));
    assert!(!local::drops(&"127.0.0.1:53".parse().unwrap()));

    // Not answered: in progress until the user says no.
    answer(None);
    assert!(local::drops(&lan));
    let u = socket(2, SOCK_DGRAM);
    assert_eq!(sendto(u, b"x", &to), Err(EPERM));
    close(u);
    let c = socket(2, SOCK_STREAM | SOCK_NONBLOCK);
    assert_eq!(connect(c, &to), Err(EINPROGRESS));
    assert_eq!(connect(c, &to), Err(EALREADY));
    assert_eq!(poll1(c, POLLOUT, 100), 0);
    answer(Some(local::Access::Refused));
    assert_ne!(poll1(c, POLLOUT, 5000) & POLLERR, 0);
    assert_eq!(getopt(c, SOL_SOCKET, SO_ERROR), Ok(ETIMEDOUT));
    close(c);
    answer(None);
    let blocked = std::thread::spawn(move || {
        let c = socket(2, SOCK_STREAM);
        let r = connect(c, &v4([10, 255, 255, 1], 9));
        close(c);
        r
    });
    std::thread::sleep(Duration::from_millis(100));
    assert!(!blocked.is_finished());
    // A socket closed while the user is asked is gone.
    let c = socket(2, SOCK_STREAM | SOCK_NONBLOCK);
    assert_eq!(connect(c, &to), Err(EINPROGRESS));
    close(c);
    answer(Some(local::Access::Refused));
    assert_eq!(blocked.join().unwrap(), Err(ETIMEDOUT));

    // Allowed after the start: the host's socket becomes the app's.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    GATE.lock().unwrap().1 = Some(server.local_addr().unwrap());
    for flags in [0, SOCK_NONBLOCK] {
        answer(None);
        let c = socket(2, SOCK_STREAM | flags);
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            GATE.lock().unwrap().0 = Some(local::Access::ThroughHost);
        });
        let r = connect(c, &to);
        if flags == 0 {
            assert_eq!(r, Ok(0));
        } else {
            assert_eq!(r, Err(EINPROGRESS));
            assert_ne!(poll1(c, POLLOUT, 5000) & POLLOUT, 0);
            assert_eq!(getopt(c, SOL_SOCKET, SO_ERROR), Ok(0));
        }
        later.join().unwrap();
        let (mut s, _) = server.accept().unwrap();
        send(c, b"hi", 0).unwrap();
        let mut b = [0u8; 2];
        std::io::Read::read_exact(&mut s, &mut b).unwrap();
        assert_eq!(&b, b"hi");
        close(c);
    }
    assert!(!local::drops(&lan));
    // sysd could not connect.
    GATE.lock().unwrap().1 = None;
    let c = socket(2, SOCK_STREAM);
    assert_eq!(connect(c, &to), Err(ETIMEDOUT));
    close(c);
    answer(Some(local::Access::Refused));
}

#[test]
fn udp_loopback() {
    let a = socket(2, SOCK_DGRAM);
    let b = socket(2, SOCK_DGRAM | SOCK_NONBLOCK);
    bind(a, &v4([127, 0, 0, 1], 0)).unwrap();
    bind(b, &v4([0, 0, 0, 0], 0)).unwrap();
    let pa = name(a, false).unwrap().port();
    let pb = name(b, false).unwrap().port();
    assert_eq!(getopt(a, SOL_SOCKET, SO_TYPE), Ok(SOCK_DGRAM));
    assert_eq!(getopt(a, SOL_SOCKET, SO_PROTOCOL), Ok(IPPROTO_UDP));
    // Unconnected without an address.
    assert_eq!(send(a, b"x", 0), Err(EDESTADDRREQ));
    assert_eq!(recv(b, 16, 0), Err(EAGAIN));
    // To 0.0.0.0, which Linux sends to on loopback.
    assert_eq!(sendto(a, b"datagram", &v4([0, 0, 0, 0], pb)), Ok(8));
    assert_ne!(poll1(b, POLLIN, 5000) & POLLIN, 0);
    assert_eq!(ioctl_int(b, SIOCINQ), Ok(8));
    // Truncated, with the real length on request.
    let (d, n, from) = recvfrom(b, 4, MSG_TRUNC).unwrap();
    assert_eq!((d.as_slice(), n), (b"data".as_slice(), 8));
    assert_eq!(
        from,
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, pa))
    );
    // A connected socket sends without an address; an empty datagram.
    connect(b, &v4([127, 0, 0, 1], pa)).unwrap();
    assert_eq!(name(b, true).unwrap().port(), pa);
    assert_eq!(send(b, b"", 0), Ok(0));
    assert_eq!(send(b, b"two", 0), Ok(3));
    assert_eq!(recv(a, 16, 0), Ok(Vec::new()));
    // recvmsg into two buffers.
    let mut x = [0u8; 2];
    let mut y = [0u8; 8];
    let iov = [[x.as_mut_ptr() as u64, 2], [y.as_mut_ptr() as u64, 8]];
    let mut nb = [0u8; 128];
    let mut m = MsgHdr {
        name: nb.as_mut_ptr() as u64,
        namelen: 128,
        iov: iov.as_ptr() as u64,
        iovlen: 2,
        ..MsgHdr::default()
    };
    let r = sys(Sysno::Recvmsg, [i64::from(a), pm(&mut m), 0, 0, 0, 0]);
    assert_eq!(r, Ok(3));
    assert_eq!((&x, &y[..1]), (b"tw", b"o".as_slice()));
    assert_eq!(from_linux(&nb[..m.namelen as usize]).unwrap().port(), pb);
    close(a);
    close(b);
}

#[test]
fn ipv6_and_dual_stack() {
    let (c, s) = tcp_pair(10);
    assert_eq!(getopt(c, SOL_SOCKET, SO_DOMAIN), Ok(10));
    assert_eq!(name(s, true).unwrap().ip(), IpAddr::V6(Ipv6Addr::LOCALHOST));
    assert_eq!(send(c, b"v6", 0), Ok(2));
    assert_eq!(recv(s, 8, 0), Ok(b"v6".to_vec()));
    close(c);
    close(s);

    // Linux's default is dual-stack: an AF_INET6 socket on :: accepts
    // IPv4 clients, seen as v4-mapped addresses.
    let l = socket(10, SOCK_STREAM);
    assert_eq!(getopt(l, IPPROTO_IPV6, IPV6_V6ONLY), Ok(0));
    bind(l, &v6(Ipv6Addr::UNSPECIFIED, 0)).unwrap();
    sys(Sysno::Listen, [i64::from(l), 4, 0, 0, 0, 0]).unwrap();
    let port = name(l, false).unwrap().port();
    let c = socket(2, SOCK_STREAM);
    connect(c, &v4([127, 0, 0, 1], port)).unwrap();
    let (s, peer) = accept(l, 0).unwrap();
    let mapped = Ipv4Addr::LOCALHOST.to_ipv6_mapped();
    assert_eq!(peer.ip(), IpAddr::V6(mapped));
    // A v6 socket takes only AF_INET6 for bind.
    let o = socket(10, SOCK_STREAM);
    assert_eq!(bind(o, &v4([127, 0, 0, 1], 0)), Err(EAFNOSUPPORT));
    // An AF_INET socket refuses AF_INET6 addresses.
    assert_eq!(bind(c, &v6(Ipv6Addr::LOCALHOST, 0)), Err(EAFNOSUPPORT));
    for fd in [o, c, s, l] {
        close(fd);
    }
}

#[test]
fn epoll_edge_triggered() {
    let (c, s) = tcp_pair(2);
    let ep = sys(Sysno::EpollCreate1, [0; 6]).unwrap() as i32;
    let ev = EpollEvent {
        events: EPOLLIN | EPOLLET,
        data: 7,
    };
    sys(
        Sysno::EpollCtl,
        [
            i64::from(ep),
            i64::from(EPOLL_CTL_ADD),
            i64::from(s),
            p(&ev),
            0,
            0,
        ],
    )
    .unwrap();
    let mut out = [EpollEvent::default(); 4];
    let wait = |out: &mut [EpollEvent; 4], ms: i64| {
        // epoll_pwait: arm64 has no epoll_wait.
        sys(Sysno::EpollPwait, [i64::from(ep), pm(out), 4, ms, 0, 8]).unwrap()
    };
    assert_eq!(wait(&mut out, 0), 0);
    send(c, b"one", 0).unwrap();
    assert_eq!(wait(&mut out, 5000), 1);
    let data = out[0].data;
    assert_eq!(data, 7);
    // Read until EAGAIN, as an edge-triggered reader does.
    let fl = sys(Sysno::Fcntl, [i64::from(s), 3, 0, 0, 0, 0]).unwrap();
    sys(
        Sysno::Fcntl,
        [i64::from(s), 4, fl | i64::from(O_NONBLOCK), 0, 0, 0],
    )
    .unwrap();
    assert_eq!(recv(s, 16, 0), Ok(b"one".to_vec()));
    assert_eq!(recv(s, 16, 0), Err(EAGAIN));
    // An event the watcher records after the data was already seen (the
    // socket's first FD_WRITE) may give one more report, which an
    // edge-triggered reader tolerates; after that, nothing until new data.
    std::thread::sleep(Duration::from_millis(100));
    wait(&mut out, 0);
    assert_eq!(wait(&mut out, 50), 0);
    // New data is a new edge.
    send(c, b"two", 0).unwrap();
    assert_eq!(wait(&mut out, 5000), 1);
    for fd in [ep, c, s] {
        close(fd);
    }
}

#[test]
fn options() {
    let (c, s) = tcp_pair(2);
    assert_eq!(getopt(c, SOL_SOCKET, SO_TYPE), Ok(SOCK_STREAM));
    assert_eq!(getopt(c, SOL_SOCKET, SO_PROTOCOL), Ok(IPPROTO_TCP));
    assert_eq!(getopt(c, SOL_SOCKET, SO_DOMAIN), Ok(2));
    assert_eq!(getopt(c, SOL_SOCKET, SO_ACCEPTCONN), Ok(0));
    setopt(c, IPPROTO_TCP, TCP_NODELAY, 1).unwrap();
    assert_eq!(getopt(c, IPPROTO_TCP, TCP_NODELAY), Ok(1));
    setopt(c, SOL_SOCKET, SO_KEEPALIVE, 1).unwrap();
    assert_eq!(getopt(c, SOL_SOCKET, SO_KEEPALIVE), Ok(1));
    setopt(c, SOL_SOCKET, SO_REUSEADDR, 1).unwrap();
    assert_eq!(getopt(c, SOL_SOCKET, SO_REUSEADDR), Ok(1));
    // Linux reports twice the value set.
    setopt(c, SOL_SOCKET, SO_RCVBUF, 65536).unwrap();
    assert_eq!(getopt(c, SOL_SOCKET, SO_RCVBUF), Ok(131072));
    setopt(c, IPPROTO_IP, IP_TTL, 33).unwrap();
    assert_eq!(getopt(c, IPPROTO_IP, IP_TTL), Ok(33));
    assert_eq!(setopt(c, IPPROTO_IP, IP_TTL, 0), Err(EINVAL));
    // Options lx does not provide are refused honestly.
    assert_eq!(getopt(c, IPPROTO_TCP, 11), Err(ENOPROTOOPT));
    assert_eq!(setopt(c, SOL_SOCKET, SO_REUSEPORT, 1), Err(ENOPROTOOPT));
    assert_eq!(getopt(c, IPPROTO_IPV6, IPV6_V6ONLY), Err(ENOPROTOOPT));
    // A receive timeout ends a blocking receive with EAGAIN.
    let tv = [0i64, 100_000];
    sys(
        Sysno::Setsockopt,
        [
            i64::from(s),
            i64::from(SOL_SOCKET),
            i64::from(SO_RCVTIMEO),
            p(&tv),
            16,
            0,
        ],
    )
    .unwrap();
    let t0 = Instant::now();
    assert_eq!(recv(s, 8, 0), Err(EAGAIN));
    assert!(t0.elapsed() >= Duration::from_millis(90));
    // Linger in Linux's layout.
    let lg = [1i32, 3];
    sys(
        Sysno::Setsockopt,
        [
            i64::from(c),
            i64::from(SOL_SOCKET),
            i64::from(SO_LINGER),
            p(&lg),
            8,
            0,
        ],
    )
    .unwrap();
    let mut got = [0i32; 2];
    let mut len = 8i32;
    sys(
        Sysno::Getsockopt,
        [
            i64::from(c),
            i64::from(SOL_SOCKET),
            i64::from(SO_LINGER),
            pm(&mut got),
            pm(&mut len),
            0,
        ],
    )
    .unwrap();
    assert_eq!((got, len), ([1, 3], 8));
    // Unknown address family and socket types.
    assert_eq!(
        sys(Sysno::Socket, [2, i64::from(SOCK_RAW), 1, 0, 0, 0]),
        Err(EPERM)
    );
    assert_eq!(
        sys(
            Sysno::Socket,
            [2, i64::from(SOCK_DGRAM), i64::from(IPPROTO_TCP), 0, 0, 0]
        ),
        Err(EPROTONOSUPPORT)
    );
    // socketpair stays AF_UNIX only.
    let mut sv = [0i32; 2];
    assert!(sys(Sysno::Socketpair, [2, 1, 0, pm(&mut sv), 0, 0]).is_err());
    close(c);
    close(s);
}

#[test]
fn readv_writev_and_reset() {
    let (c, s) = tcp_pair(2);
    let (a, b) = (b"ab".to_vec(), b"cde".to_vec());
    let iov = [[a.as_ptr() as u64, 2], [b.as_ptr() as u64, 3]];
    assert_eq!(
        sys(Sysno::Writev, [i64::from(c), p(&iov), 2, 0, 0, 0]),
        Ok(5)
    );
    let mut x = [0u8; 1];
    let mut y = [0u8; 8];
    let iov = [[x.as_mut_ptr() as u64, 1], [y.as_mut_ptr() as u64, 8]];
    assert_ne!(poll1(s, POLLIN, 5000) & POLLIN, 0);
    std::thread::sleep(Duration::from_millis(20));
    let got = sys(Sysno::Readv, [i64::from(s), p(&iov), 2, 0, 0, 0]).unwrap();
    assert_eq!(got, 5);
    assert_eq!((&x, &y[..4]), (b"a", b"bcde".as_slice()));
    // Unread data at close makes the closing side send a reset; the peer
    // sees ECONNRESET once, then end of file.
    send(c, b"unread", 0).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    close(s);
    let mut seen = Vec::new();
    for _ in 0..3 {
        let ev = poll1(c, POLLIN, 5000);
        seen.push((ev, recv(c, 16, 0)));
    }
    assert!(seen.iter().any(|(_, r)| *r == Err(ECONNRESET)), "{seen:?}");
    assert_eq!(seen.last().unwrap().1, Ok(Vec::new()), "{seen:?}");
    assert_eq!(send(c, b"x", MSG_NOSIGNAL), Err(EPIPE));
    close(c);
}

#[test]
fn recv_is_interrupted_by_a_signal() {
    use crate::linux::signal::*;
    crate::signal::install_handler();
    let sig = SIGRTMIN + 9;
    // A handler, so that the signal is not discarded as ignored; it never
    // runs (the dispatch below does not deliver, and the signal is taken
    // back with sigtimedwait).
    let act = KernelSigaction {
        handler: 0x1000,
        flags: 0,
        restorer: 0,
        mask: 0,
    };
    let prev = crate::signal::sigaction(sig, Some(act), 8).unwrap();
    let (c, s) = tcp_pair(2);
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        crate::signal::sigprocmask(SIG_SETMASK, Some(0), 8).unwrap();
        tx.send(crate::process::gettid()).unwrap();
        let r = recv(s, 16, 0);
        crate::signal::sigprocmask(SIG_BLOCK, Some(1 << (sig - 1)), 8).unwrap();
        let w = crate::signal::sigtimedwait(1 << (sig - 1), Some(&Default::default()), 8);
        (r, w.map(|i| i.si_signo))
    });
    let tid = rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    crate::signal::tgkill(None, tid, sig, None).unwrap();
    let (r, w) = t.join().unwrap();
    crate::signal::sigaction(sig, Some(prev), 8).unwrap();
    assert_eq!(r, Err(EINTR));
    assert_eq!(w, Ok(sig));
    close(c);
    close(s);
}

// ---- the resolver ------------------------------------------------------------

fn be32(b: &[u8], at: &mut usize) -> i32 {
    let v = i32::from_be_bytes(b[*at..*at + 4].try_into().unwrap());
    *at += 4;
    v
}

/// Parses a getaddrinfo answer as bionic does: (family, socktype,
/// address, canonical name) per result.
fn parse_gai(b: &[u8]) -> Vec<(i32, i32, SocketAddr, Option<String>)> {
    assert_eq!(&b[..4], b"222\0", "{b:?}");
    let mut at = 4;
    let mut out = Vec::new();
    while be32(b, &mut at) == 1 {
        let _flags = be32(b, &mut at);
        let family = be32(b, &mut at);
        let socktype = be32(b, &mut at);
        let _protocol = be32(b, &mut at);
        let len = be32(b, &mut at) as usize;
        let addr = from_linux(&b[at..at + len]).unwrap();
        at += len;
        let n = be32(b, &mut at) as usize;
        let canon = (n > 0).then(|| {
            assert_eq!(b[at + n - 1], 0);
            String::from_utf8(b[at..at + n - 1].to_vec()).unwrap()
        });
        at += n;
        out.push((family, socktype, addr, canon));
    }
    assert_eq!(at, b.len());
    out
}

#[test]
fn resolver_answers() {
    let r = parse_gai(&dns::answer(b"getaddrinfo 127.0.0.1 80 4 2 1 6 0"));
    assert_eq!(r.len(), 1);
    let (family, socktype, addr, _) = &r[0];
    assert_eq!((*family, *socktype), (2, SOCK_STREAM));
    assert_eq!(*addr, "127.0.0.1:80".parse::<SocketAddr>().unwrap());
    // IPv6 literal, no hints.
    let r = parse_gai(&dns::answer(b"getaddrinfo ::1 ^ -1 -1 -1 -1 0"));
    assert!(
        r.iter()
            .all(|(f, _, a, _)| *f == 10 && a.ip() == Ipv6Addr::LOCALHOST)
    );
    assert!(!r.is_empty());
    // A name Windows resolves without the network.
    let r = parse_gai(&dns::answer(b"getaddrinfo localhost http 2 0 1 0 0"));
    assert!(!r.is_empty());
    assert!(
        r.iter()
            .all(|(_, _, a, _)| a.ip().is_loopback() && a.port() == 80)
    );
    // Failures: 401 with a length of 4.
    let bad = dns::answer(b"getaddrinfo 1.2.3.4 80 4 77 0 0 0");
    assert_eq!(&bad[..8], b"401\0\0\0\0\x04");
    assert_eq!(&dns::answer(b"frobnicate"), b"500\0");
    // gethostbyname: name, no aliases, AF_INET, length 4, the address.
    let h = dns::answer(b"gethostbyname 0 127.0.0.1 2");
    assert_eq!(&h[..4], b"222\0");
    let mut at = 4;
    let n = be32(&h, &mut at) as usize;
    at += n;
    assert_eq!(be32(&h, &mut at), 0);
    assert_eq!((be32(&h, &mut at), be32(&h, &mut at)), (2, 4));
    assert_eq!(be32(&h, &mut at), 4);
    assert_eq!(&h[at..at + 4], &[127, 0, 0, 1]);
    at += 4;
    assert_eq!(be32(&h, &mut at), 0);
    assert_eq!(at, h.len());
}

#[test]
fn resolver_over_the_proxy_socket() {
    dns::register().unwrap();
    let fd = socket(crate::socket::AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC);
    let mut a = (crate::socket::AF_UNIX as u16).to_ne_bytes().to_vec();
    a.extend_from_slice(dns::PROXY_PATH.as_bytes());
    a.push(0);
    connect(fd, &a).unwrap();
    let cmd = b"getaddrinfo 127.0.0.1 443 4 2 1 6 100\0";
    assert_eq!(send(fd, cmd, 0), Ok(cmd.len() as i64));
    let mut reply = Vec::new();
    loop {
        let r = recv(fd, 4096, 0).unwrap();
        if r.is_empty() {
            break;
        }
        reply.extend(r);
    }
    let r = parse_gai(&reply);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].2, "127.0.0.1:443".parse::<SocketAddr>().unwrap());
    close(fd);
}

// ---- resnsend ----------------------------------------------------------------

/// Base64 as bionic's `b64_ntop` writes it.
fn to_base64(b: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let v = c.iter().fold(0u32, |v, &b| v << 8 | u32::from(b)) << (8 * (3 - c.len()));
        for i in 0..4 {
            out.push(if i <= c.len() {
                DIGITS[(v >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// `resnsend`'s command for a query of `name`.
fn resnsend_command(name: &str, qtype: u16, flags: u32) -> String {
    let m = dnsmsg::tests::query(0x77aa, name, qtype);
    format!("resnsend 100 {flags} {}\0", to_base64(&m))
}

/// What the client reads: the errno, or the response code and the message.
fn parse_res(b: &[u8]) -> Result<(i32, dnsmsg::tests::Read, Vec<u8>), i32> {
    let mut at = 0;
    let first = be32(b, &mut at);
    if first < 0 {
        assert_eq!(b.len(), 4);
        return Err(-first);
    }
    let len = be32(b, &mut at) as usize;
    assert_eq!(b.len(), 8 + len);
    Ok((first, dnsmsg::tests::read(&b[8..]), b[8..].to_vec()))
}

/// A resolver of the tests' own.
fn fake(name: &str, qtype: u16, bypass: bool) -> Result<Vec<dnsmsg::Record>, u32> {
    use dnsmsg::{Part, tests::a};
    match name {
        "none.test" => Err(9501),
        "nx.test" => Err(9003),
        "servfail.test" => Err(9002),
        "timeout.test" => Err(1460),
        "offline.test" => Err(9852),
        "odd.test" => Err(0xdead),
        "cached.test" => Ok(vec![a(name, [bypass.into(), 0, 0, 0])]),
        // As Windows finds it with a suffix of the PC.
        "printer" => Ok(vec![a("printer.home.test", [10, 0, 0, 9])]),
        "alias.test" => Ok(vec![
            dnsmsg::Record {
                rtype: 5,
                data: vec![Part::Name(b"real.test".to_vec())],
                ..a("alias.test", [0; 4])
            },
            a("real.test", [10, 0, 0, 1]),
            a("real.test", [10, 0, 0, 2]),
        ]),
        "slow.test" => {
            std::thread::sleep(Duration::from_millis(600));
            Ok(vec![a(name, [10, 0, 0, 3])])
        }
        "big.test" => Ok((0..6000u32).map(|i| a(name, i.to_be_bytes())).collect()),
        _ => Ok(vec![a(name, [10, 0, qtype as u8, 4])]),
    }
}

fn ask_fake(name: &str, flags: u32) -> Result<(i32, dnsmsg::tests::Read, Vec<u8>), i32> {
    let c = resnsend_command(name, 1, flags);
    parse_res(&dns::resnsend(&c.as_bytes()[9..c.len() - 1], fake))
}

#[test]
fn resnsend_answers_and_errors() {
    let (rcode, r, m) = ask_fake("one.test", 0).unwrap();
    assert_eq!(
        (rcode, r.id, r.flags, r.records.len()),
        (0, 0x77aa, 0x8180, 1)
    );
    assert_eq!(m[r.records[0].4.clone()], [10, 0, 1, 4]);
    // A chain of names.
    let (_, r, _) = ask_fake("alias.test", 0).unwrap();
    let names: Vec<_> = r.records.iter().map(|r| (r.1.as_str(), r.2)).collect();
    assert_eq!(
        names,
        [("alias.test", 5), ("real.test", 1), ("real.test", 1)]
    );
    // A short name's address is under the name that was asked.
    assert_eq!(ask_fake("printer", 0).unwrap().1.records[0].1, "printer");
    // No data, no name, a failing server: an answer that says so.
    for (name, code) in [("none.test", 0), ("nx.test", 3), ("servfail.test", 2)] {
        let (rcode, r, _) = ask_fake(name, 0).unwrap();
        assert_eq!(
            (rcode, r.flags, r.records.len()),
            (code, 0x8180 | code as u16, 0)
        );
    }
    // No answer: an errno.
    for (name, errno) in [
        ("timeout.test", ETIMEDOUT),
        ("offline.test", ESRCH),
        ("odd.test", EIO),
    ] {
        assert_eq!(ask_fake(name, 0).err(), Some(errno), "{name}");
    }
    // Only the flags about the cache pass it by.
    for (flags, bypass) in [(0, 0), (1, 0), (2, 1), (4, 1)] {
        let (_, r, m) = ask_fake("cached.test", flags).unwrap();
        assert_eq!(m[r.records[0].4.start], bypass, "{flags}");
    }
    // Types Windows does not give back, and other classes.
    let mut chaos = dnsmsg::tests::query(1, "version.bind", 16);
    *chaos.last_mut().unwrap() = 3;
    for m in [dnsmsg::tests::query(1, "a.test", 48), chaos] {
        let args = format!("0 0 {}", to_base64(&m));
        let (rcode, r, _) = parse_res(&dns::resnsend(args.as_bytes(), fake)).unwrap();
        assert_eq!((rcode, r.records.len()), (4, 0));
    }
    // Not a command, not base64, not a query.
    let good = to_base64(&dnsmsg::tests::query(1, "a.test", 1));
    for (args, errno) in [
        (String::new(), EINVAL),
        (format!("0 {good}"), EINVAL),
        (format!("0 0 {good} 1"), EINVAL),
        (format!("x 0 {good}"), EINVAL),
        (format!("0 -1 {good}"), EINVAL),
        ("0 0 ".into(), EINVAL),
        ("0 0 AAAA".into(), EINVAL),
        ("0 0 A".into(), EILSEQ),
        ("0 0 AA=A".into(), EILSEQ),
        ("0 0 A===".into(), EILSEQ),
        ("0 0 AB==".into(), EILSEQ),
        ("0 0 A*==".into(), EILSEQ),
    ] {
        let r = parse_res(&dns::resnsend(args.as_bytes(), fake));
        assert_eq!(r.err(), Some(errno), "{args}");
    }
    let bytes: Vec<u8> = (0..=255).collect();
    for n in 0..bytes.len() {
        let b = &bytes[256 - n..];
        assert_eq!(dns::base64(to_base64(b).as_bytes()).as_deref(), Some(b));
    }
}

const FAKE_PROXY: &str = "/dev/socket/lx-test-resnsend";

fn proxy_connection(path: &str) -> i32 {
    crate::socket::register_service(FAKE_PROXY, |c| dns::serve_with(c, fake)).unwrap();
    let fd = socket(crate::socket::AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC);
    let mut a = (crate::socket::AF_UNIX as u16).to_ne_bytes().to_vec();
    a.extend_from_slice(path.as_bytes());
    a.push(0);
    connect(fd, &a).unwrap();
    fd
}

fn read_all(fd: i32) -> Vec<u8> {
    let mut reply = Vec::new();
    loop {
        let r = recv(fd, 4096, 0).unwrap();
        if r.is_empty() {
            return reply;
        }
        reply.extend(r);
    }
}

/// Queries over the socket as DnsResolver makes them: the descriptor is
/// readable when the answer is there, several run at once, and one that is
/// closed early harms nobody.
#[test]
fn resnsend_over_the_proxy_socket() {
    let ask = |name: &str| {
        let fd = proxy_connection(FAKE_PROXY);
        let c = resnsend_command(name, 1, 0);
        assert_eq!(send(fd, c.as_bytes(), 0), Ok(c.len() as i64));
        fd
    };
    let start = Instant::now();
    let slow: Vec<i32> = (0..8).map(|_| ask("slow.test")).collect();
    assert_eq!(poll1(slow[0], POLLIN, 0), 0);
    // Given up while they run.
    for _ in 0..8 {
        close(ask("slow.test"));
    }
    let quick = ask("quick.test");
    assert_ne!(poll1(quick, POLLIN, 10_000) & POLLIN, 0);
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "one waits for another"
    );
    assert_eq!(parse_res(&read_all(quick)).unwrap().1.records.len(), 1);
    close(quick);
    for fd in slow {
        assert_ne!(poll1(fd, POLLIN, 10_000) & POLLIN, 0);
        let (_, r, m) = parse_res(&read_all(fd)).unwrap();
        assert_eq!(m[r.records[0].4.clone()], [10, 0, 0, 3]);
        close(fd);
    }
    // The largest answer, whole; and closed with most of it unread.
    let fd = ask("big.test");
    let (_, r, m) = parse_res(&read_all(fd)).unwrap();
    assert!(m.len() > 65000 && r.flags & 0x200 != 0, "{}", m.len());
    close(fd);
    let fd = ask("big.test");
    recv(fd, 8, 0).unwrap();
    close(fd);
    // A command in pieces, and one that does not end.
    let fd = proxy_connection(FAKE_PROXY);
    for b in resnsend_command("pieces.test", 1, 0).as_bytes().chunks(7) {
        send(fd, b, 0).unwrap();
    }
    assert!(parse_res(&read_all(fd)).is_ok());
    close(fd);
    let fd = proxy_connection(FAKE_PROXY);
    let endless = format!("resnsend 0 0 {}", "A".repeat(4096));
    send(fd, endless.as_bytes(), 0).unwrap();
    assert_eq!(parse_res(&read_all(fd)).err(), Some(EMSGSIZE));
    close(fd);
    // Nothing is left of the queries that were given up.
    let end = Instant::now() + Duration::from_secs(10);
    while dns::QUERIES.load(Ordering::Relaxed) != 0 {
        assert!(Instant::now() < end, "a query never ended");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_bounded_number_of_queries_at_a_time() {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let mut all: Vec<_> = (0..dns::QUERIES_MAX)
        .map(|_| dns::Slot::take(&COUNT).unwrap())
        .collect();
    assert!(dns::Slot::take(&COUNT).is_none());
    assert!(dns::Slot::take(&COUNT).is_none());
    all.pop();
    let again = dns::Slot::take(&COUNT);
    assert!(again.is_some());
    drop((all, again));
    assert_eq!(COUNT.load(Ordering::Relaxed), 0);
}

/// The real resolver, for names that need no network: the same addresses
/// as `getaddrinfo` gives.
#[test]
fn resnsend_agrees_with_getaddrinfo() {
    dns::register().unwrap();
    let pc = std::env::var("COMPUTERNAME").unwrap();
    for name in ["localhost", pc.as_str()] {
        for (family, qtype) in [(2, 1), (10, 28)] {
            let gai = dns::answer(format!("getaddrinfo {name} ^ 0 {family} 1 0 0").as_bytes());
            let mut want: Vec<IpAddr> = match gai.starts_with(b"222") {
                true => parse_gai(&gai).iter().map(|r| r.2.ip()).collect(),
                // A PC without an address of this family.
                false => Vec::new(),
            };
            let fd = proxy_connection(dns::PROXY_PATH);
            send(fd, resnsend_command(name, qtype, 0).as_bytes(), 0).unwrap();
            let (rcode, r, m) = parse_res(&read_all(fd)).unwrap();
            close(fd);
            let mut got: Vec<IpAddr> = r
                .records
                .iter()
                .filter(|r| r.2 == qtype)
                .map(|r| match qtype {
                    1 => IpAddr::from(<[u8; 4]>::try_from(&m[r.4.clone()]).unwrap()),
                    _ => IpAddr::from(<[u8; 16]>::try_from(&m[r.4.clone()]).unwrap()),
                })
                .collect();
            want.sort();
            got.sort();
            assert_eq!(got, want, "{name} {qtype}: rcode {rcode}");
            assert!(r.records.iter().all(|r| r.1.eq_ignore_ascii_case(name)));
        }
    }
}

#[test]
fn network_access_outside_a_container() {
    // The test process runs outside any AppContainer: network access as
    // an app with INTERNET. Inside a container without internetClient
    // the same calls give EACCES (tests/appcontainer_network.rs of
    // andruna-sysd runs them there).
    assert!(network_allowed());
    assert_eq!(check_access(), Ok(()));
    assert_eq!(crate::sys::net::app_container_internet(), None);
}

#[test]
fn a_restricted_service_refuses_with_its_error() {
    fn never(_: crate::socket::Socket) {
        unreachable!("the service must not run");
    }
    fn deny() -> SysResult<()> {
        Err(Errno::EACCES)
    }
    let path = "/dev/socket/lx-test-restricted";
    crate::socket::register_restricted_service(path, never, deny).unwrap();
    let fd = socket(crate::socket::AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC);
    let mut a = (crate::socket::AF_UNIX as u16).to_ne_bytes().to_vec();
    a.extend_from_slice(path.as_bytes());
    a.push(0);
    assert_eq!(connect(fd, &a), Err(EACCES));
    close(fd);
}

/// An mDNS query (RFC 6762) for the A record of `name`, asking for a
/// multicast answer.
fn mdns_query(name: &str) -> Vec<u8> {
    let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    q
}

/// Raw mDNS through lx beside Windows' own responder (ADR 0212): an app's
/// UDP socket binds 0.0.0.0:5353 with SO_REUSEADDR, joins 224.0.0.251,
/// asks for the PC's own name and reads what comes back for 3 s. It
/// reports whether its own query loops back and whether Windows' responder
/// (the DNS Client service, which holds 5353 too) answers on the shared
/// port. Only on CI: a program that binds a port on every interface may
/// make Windows' firewall ask the user on a desktop.
#[test]
fn mdns_port_beside_windows_responder() {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("skipped: binds UDP 0.0.0.0:5353 (Windows' firewall may ask); runs on CI");
        return;
    }
    let fd = socket(2, SOCK_DGRAM | SOCK_NONBLOCK);
    let reuse = setopt(fd, SOL_SOCKET, SO_REUSEADDR, 1);
    let bound = bind(fd, &v4([0, 0, 0, 0], 5353));
    let mreq = [224u8, 0, 0, 251, 0, 0, 0, 0];
    let joined = sys(
        Sysno::Setsockopt,
        [
            i64::from(fd),
            i64::from(IPPROTO_IP),
            i64::from(IP_ADD_MEMBERSHIP),
            p(&mreq),
            8,
            0,
        ],
    );
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".into());
    let q = mdns_query(&format!("{host}.local"));
    let sent = sendto(fd, &q, &v4([224, 0, 0, 251], 5353));
    use std::io::Write as _;
    let (mut own, mut answer, mut others) = (false, false, 0);
    let needle = host.to_ascii_lowercase().into_bytes();
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if poll1(fd, POLLIN, 200) & POLLIN == 0 {
            continue;
        }
        while let Ok((d, _, from)) = recvfrom(fd, 9000, 0) {
            let lower = d.to_ascii_lowercase();
            if d == q {
                own = true;
            } else if d.len() > 12
                && d[2] & 0x80 != 0
                && lower.windows(needle.len()).any(|w| w == needle.as_slice())
            {
                answer = true;
                let _ = writeln!(std::io::stderr(), "mdns-probe: answer from {from}");
            } else {
                others += 1;
            }
        }
    }
    // Straight to stderr, past the test harness's capture: CI's log keeps
    // the measurement of a passing run.
    let _ = writeln!(
        std::io::stderr(),
        "mdns-probe: reuseaddr={reuse:?} bind={bound:?} join={joined:?} send={sent:?} \
         own_query={own} responder_answer={answer} other_packets={others}"
    );
    close(fd);
    assert!(
        reuse.is_ok() && bound.is_ok() && joined.is_ok(),
        "an app's socket shares 5353 with Windows' responder"
    );
}

/// What `java.net.DatagramSocket` and `MulticastSocket` do: an IPv6 socket
/// for both families, `IP_MULTICAST_ALL` off, and groups by `group_req`.
#[test]
fn a_java_datagram_socket_opens_and_joins_groups() {
    let group = |level: i32, opt: i32, fd: i32, addr: &[u8]| {
        let mut r = GroupReq {
            ifindex: 0,
            pad: 0,
            group: [0; 128],
        };
        r.group[..addr.len()].copy_from_slice(addr);
        sys(
            Sysno::Setsockopt,
            [
                i64::from(fd),
                i64::from(level),
                i64::from(opt),
                p(&r),
                size_of::<GroupReq>() as i64,
                0,
            ],
        )
    };
    let mut v4 = vec![2, 0, 0, 0, 239, 255, 77, 9];
    v4.resize(16, 0);
    let mut v6 = vec![10, 0, 0, 0, 0, 0, 0, 0, 0xff, 0x01];
    v6.resize(23, 0);
    v6.extend([0x77, 0, 0, 0, 0]);
    let fd = socket(10, SOCK_DGRAM);
    setopt(fd, IPPROTO_IP, IP_MULTICAST_ALL, 0).unwrap();
    setopt(fd, IPPROTO_IPV6, IPV6_MULTICAST_ALL, 0).unwrap();
    // A socket gets only the groups it joined: Windows has no other way.
    assert_eq!(getopt(fd, IPPROTO_IP, IP_MULTICAST_ALL), Ok(0));
    assert_eq!(
        setopt(fd, IPPROTO_IP, IP_MULTICAST_ALL, 1),
        Err(ENOPROTOOPT)
    );
    for (level, addr) in [(IPPROTO_IP, &v4), (IPPROTO_IPV6, &v6)] {
        group(level, MCAST_JOIN_GROUP, fd, addr).unwrap();
        assert!(group(level, MCAST_JOIN_GROUP, fd, addr).is_err(), "twice");
        group(level, MCAST_LEAVE_GROUP, fd, addr).unwrap();
        assert!(group(level, MCAST_LEAVE_GROUP, fd, addr).is_err());
    }
    // Not a group, and the other family's address.
    assert_eq!(group(IPPROTO_IP, MCAST_JOIN_GROUP, fd, &v6), Err(EINVAL));
    v4[4] = 10;
    assert!(group(IPPROTO_IP, MCAST_JOIN_GROUP, fd, &v4).is_err());
    let tcp = socket(10, SOCK_STREAM);
    assert_eq!(
        setopt(tcp, IPPROTO_IP, IP_MULTICAST_ALL, 0),
        Err(ENOPROTOOPT)
    );
}

/// Held by the tests that change what holds for the whole process and look
/// at addresses outside the PC.
pub(super) static PROCESS_WIDE: Mutex<()> = Mutex::new(());

#[test]
fn a_chosen_adapter_that_is_gone_is_no_network() {
    let _turn = lock(&PROCESS_WIDE);
    let u = socket(2, SOCK_DGRAM);
    let t = socket(2, SOCK_STREAM);
    let t6 = socket(10, SOCK_STREAM);
    let l = socket(2, SOCK_STREAM);
    bind(l, &v4([127, 0, 0, 1], 0)).unwrap();
    sys(Sysno::Listen, [i64::from(l), 1, 0, 0, 0, 0]).unwrap();
    let here = name(l, false).unwrap().port();
    // TEST-NET-1 and its IPv4-mapped form: no host has them.
    let far = v4([192, 0, 2, 1], 9);
    let mapped = v6(Ipv4Addr::new(192, 0, 2, 1).to_ipv6_mapped(), 9);
    route::set_user(route::Route::Gone);
    assert_eq!(connect(t, &far), Err(ENETUNREACH));
    assert_eq!(connect(t6, &mapped), Err(ENETUNREACH));
    assert_eq!(sendto(u, b"x", &far), Err(ENETUNREACH));
    assert_eq!(connect(u, &far), Err(ENETUNREACH));
    // The PC itself is there.
    let here = connect(t, &v4([127, 0, 0, 1], here));
    route::set_user(route::Route::Auto);
    here.unwrap();
    for fd in [u, t, t6, l] {
        close(fd);
    }
}

/// `android_setsocknetwork` takes a local socket too, to no network and to
/// one that is there.
#[test]
fn a_local_socket_takes_an_adapter_and_uses_none() {
    let u = socket(1, SOCK_DGRAM);
    assert_eq!(setopt(u, SOL_SOCKET, SO_BINDTOIFINDEX, 0), Ok(0));
    assert_eq!(
        setopt(u, SOL_SOCKET, SO_BINDTOIFINDEX, 0x7fff_0000),
        Err(ENODEV)
    );
    assert_eq!(setopt(u, SOL_SOCKET, SO_BINDTOIFINDEX, -1), Err(EINVAL));
    close(u);
}

#[test]
fn a_socket_is_bound_to_an_adapter_that_is_there() {
    let _turn = lock(&PROCESS_WIDE);
    let u = socket(2, SOCK_DGRAM);
    assert_eq!(getopt(u, SOL_SOCKET, SO_BINDTOIFINDEX), Ok(0));
    assert_eq!(setopt(u, SOL_SOCKET, SO_BINDTOIFINDEX, -1), Err(EINVAL));
    assert_eq!(
        setopt(u, SOL_SOCKET, SO_BINDTOIFINDEX, 0x7fff_0000),
        Err(ENODEV)
    );
    let list = crate::sys::netif::adapters().unwrap();
    let index = list.iter().find(|a| a.up).unwrap().index as i32;
    setopt(u, SOL_SOCKET, SO_BINDTOIFINDEX, index).unwrap();
    assert_eq!(getopt(u, SOL_SOCKET, SO_BINDTOIFINDEX), Ok(index));
    // The process's own is apart, and another socket has it.
    setopt(u, SOL_SOCKET, SO_PROCESS_BINDTOIFINDEX, index).unwrap();
    let now = route::process();
    setopt(u, SOL_SOCKET, SO_PROCESS_BINDTOIFINDEX, 0).unwrap();
    assert_eq!((now, route::process()), (index as u32, 0));
    setopt(u, SOL_SOCKET, SO_BINDTOIFINDEX, 0).unwrap();
    assert_eq!(getopt(u, SOL_SOCKET, SO_BINDTOIFINDEX), Ok(0));
    close(u);
}
