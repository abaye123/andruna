//! All connections of an app through its own proxy (ADR 0289): the system
//! calls an app makes, through lx, to sysd's way out and a proxy of this
//! test on the loopback. Only the channel between the app's process and
//! sysd is left out: both are this process, which is an app with the switch
//! on from the first test to the last.
//!
//! No address outside the PC is reached: names end in `.invalid`, addresses
//! are of the networks for documentation, and the proxy plays the servers.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use andruna_lx::inet::through::{self, Host, Refused};
use andruna_lx::linux::errno::*;
use andruna_lx::linux::syscall_nr::{NATIVE, Sysno};
use andruna_sysd::app_network::{Kind, Own, Route};
use andruna_sysd::app_proxy::{Upstream, Way, open_through};

const AF_UNIX: i32 = 1;
const AF_INET: i32 = 2;
const AF_INET6: i32 = 10;
const STREAM: i32 = 1;
const DGRAM: i32 = 2;
const RAW: i32 = 3;
const NONBLOCK: i32 = 0o4000;
const POLLIN: i16 = 1;
const POLLOUT: i16 = 4;
const POLLHUP: i16 = 0x10;
const WAIT: Duration = Duration::from_secs(20);

// ---- the app's side ----------------------------------------------------------

fn sys(s: Sysno, a: [i64; 6]) -> Result<i64, i32> {
    // SAFETY: every caller passes pointers to live buffers of the sizes the
    // call expects.
    let r = unsafe { andruna_lx::syscall_without_delivery(NATIVE.number(s).unwrap(), a) };
    if r < 0 {
        Err(andruna_lx::errno::errno())
    } else {
        Ok(r)
    }
}

struct Fd(i32);

impl Drop for Fd {
    fn drop(&mut self) {
        let _ = sys(Sysno::Close, [self.0.into(), 0, 0, 0, 0, 0]);
    }
}

impl Fd {
    fn new(domain: i32, ty: i32) -> Result<Fd, i32> {
        sys(Sysno::Socket, [domain.into(), ty.into(), 0, 0, 0, 0]).map(|f| Fd(f as i32))
    }

    fn connect_bytes(&self, sa: &[u8]) -> Result<(), i32> {
        let a = [self.0.into(), sa.as_ptr() as i64, sa.len() as i64, 0, 0, 0];
        sys(Sysno::Connect, a).map(drop)
    }

    fn connect(&self, to: &SocketAddr) -> Result<(), i32> {
        self.connect_bytes(&andruna_lx::inet::linux_sockaddr(to))
    }

    fn poll(&self, events: i16, wait: Duration) -> i16 {
        #[repr(C)]
        struct PollFd(i32, i16, i16);
        let mut p = PollFd(self.0, events, 0);
        let ts = [wait.as_secs() as i64, i64::from(wait.subsec_nanos())];
        let at = &mut p as *mut PollFd as i64;
        sys(Sysno::Ppoll, [at, 1, ts.as_ptr() as i64, 0, 8, 0]).unwrap();
        p.2
    }

    fn so_error(&self) -> i32 {
        let (mut v, mut len) = (0i32, 4u32);
        let (v_at, len_at) = (&mut v as *mut i32 as i64, &mut len as *mut u32 as i64);
        sys(Sysno::Getsockopt, [self.0.into(), 1, 4, v_at, len_at, 0]).unwrap();
        v
    }

    fn peer(&self) -> Result<Vec<u8>, i32> {
        let mut b = vec![0u8; 128];
        let mut len = 128u32;
        let (at, len_at) = (b.as_mut_ptr() as i64, &mut len as *mut u32 as i64);
        sys(Sysno::Getpeername, [self.0.into(), at, len_at, 0, 0, 0])?;
        b.truncate(len as usize);
        Ok(b)
    }

    fn send(&self, b: &[u8], to: Option<&SocketAddr>) -> Result<usize, i32> {
        let sa = to.map(andruna_lx::inet::linux_sockaddr).unwrap_or_default();
        let (p, l) = match to {
            Some(_) => (sa.as_ptr() as i64, sa.len() as i64),
            None => (0, 0),
        };
        let a = [
            self.0.into(),
            b.as_ptr() as i64,
            b.len() as i64,
            0x4000,
            p,
            l,
        ];
        sys(Sysno::Sendto, a).map(|n| n as usize)
    }

    fn recv(&self) -> Result<Vec<u8>, i32> {
        let mut b = vec![0u8; 65536];
        let a = [self.0.into(), b.as_mut_ptr() as i64, 65536, 0, 0, 0];
        let n = sys(Sysno::Recvfrom, a)?;
        b.truncate(n as usize);
        Ok(b)
    }

    fn all(&self) -> Result<Vec<u8>, i32> {
        let mut out = Vec::new();
        loop {
            let b = self.recv()?;
            if b.is_empty() {
                return Ok(out);
            }
            out.extend(b);
        }
    }

    fn end(&self) {
        sys(Sysno::Shutdown, [self.0.into(), 1, 0, 0, 0, 0]).unwrap();
    }
}

/// A blocking connection to `to`.
fn tcp(to: &SocketAddr) -> Result<Fd, i32> {
    let f = Fd::new(if to.is_ipv4() { AF_INET } else { AF_INET6 }, STREAM)?;
    f.connect(to).map(|()| f)
}

/// Asks netd's socket as bionic does.
fn netd(command: &str) -> Vec<u8> {
    let f = Fd::new(AF_UNIX, STREAM).unwrap();
    let mut sa = 1u16.to_ne_bytes().to_vec();
    sa.extend_from_slice(b"/dev/socket/dnsproxyd\0");
    f.connect_bytes(&sa).unwrap();
    f.send(format!("{command}\0").as_bytes(), None).unwrap();
    f.all().unwrap()
}

/// `getaddrinfo`: the addresses, or none.
fn lookup(name: &str) -> Vec<IpAddr> {
    let a = netd(&format!("getaddrinfo {name} ^ 0 0 1 0"));
    let be = |i: usize| i32::from_be_bytes(a[i..i + 4].try_into().unwrap());
    let (mut out, mut at) = (Vec::new(), 4);
    if !a.starts_with(b"222\0") {
        return out;
    }
    while be(at) != 0 {
        let n = be(at + 20) as usize;
        let sa = &a[at + 24..at + 24 + n];
        out.push(match i32::from(u16::from_ne_bytes([sa[0], sa[1]])) {
            AF_INET => IpAddr::from(<[u8; 4]>::try_from(&sa[4..8]).unwrap()),
            _ => IpAddr::from(<[u8; 16]>::try_from(&sa[8..24]).unwrap()),
        });
        at += 24 + n;
        at += 4 + be(at) as usize;
    }
    out
}

/// A raw query as `DnsResolver` makes it: the response code, how many
/// records, and the message's last four bytes.
fn query(name: &str, qtype: u8) -> (i32, u16, [u8; 4]) {
    let mut q = vec![0x41, 0x6e, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for l in name.split('.') {
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.extend_from_slice(&[0, 0, qtype, 0, 1]);
    let digits = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for c in q.chunks(3) {
        let v = c.iter().fold(0u32, |v, &b| v << 8 | u32::from(b)) << (8 * (3 - c.len()));
        for i in 0..4 {
            let d = digits[(v >> (18 - 6 * i) & 63) as usize] as char;
            text.push(if i <= c.len() { d } else { '=' });
        }
    }
    let a = netd(&format!("resnsend 0 0 {text}"));
    let code = i32::from_be_bytes(a[..4].try_into().unwrap());
    let last = a[a.len() - 4..].try_into().unwrap();
    (code, u16::from_be_bytes([a[14], a[15]]), last)
}

// ---- the proxy ---------------------------------------------------------------

/// What the proxy was asked to connect to, in the order it was.
type Asked = Arc<Mutex<Vec<(String, u16)>>>;

fn exactly(s: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut b = vec![0u8; n];
    s.read_exact(&mut b).map(|()| b)
}

fn socks(s: &mut TcpStream) -> std::io::Result<Option<(String, u16)>> {
    let n = exactly(s, 2)?[1];
    exactly(s, n.into())?;
    s.write_all(&[5, 2])?;
    let n = exactly(s, 2)?[1];
    let user = exactly(s, n.into())?;
    let n = exactly(s, 1)?[0];
    let password = exactly(s, n.into())?;
    let known = user == b"me" && password == b"s3cret";
    s.write_all(&[1, u8::from(!known)])?;
    if !known {
        return Ok(None);
    }
    let host = match exactly(s, 4)?[3] {
        1 => Ipv4Addr::from(<[u8; 4]>::try_from(exactly(s, 4)?).unwrap()).to_string(),
        4 => IpAddr::from(<[u8; 16]>::try_from(exactly(s, 16)?).unwrap()).to_string(),
        _ => {
            let n = exactly(s, 1)?[0];
            String::from_utf8(exactly(s, n.into())?).unwrap()
        }
    };
    let p = exactly(s, 2)?;
    Ok(Some((host, u16::from_be_bytes([p[0], p[1]]))))
}

fn http(s: &mut TcpStream) -> std::io::Result<Option<(String, u16)>> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.extend(exactly(s, 1)?);
    }
    let head = String::from_utf8(head).unwrap();
    if !head.contains("Proxy-Authorization: Basic bWU6czNjcmV0\r\n") {
        s.write_all(b"HTTP/1.1 407 Who\r\nContent-Length: 0\r\n\r\n")?;
        return Ok(None);
    }
    let to = head.split(' ').nth(1).unwrap();
    let (host, port) = to.rsplit_once(':').unwrap();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    Ok(Some((host.into(), port.parse().unwrap())))
}

/// A proxy with a login which plays the servers behind it. Every one speaks
/// first ("hello <host>"), echoes, and says "bye" after the app's end. By
/// name: `refused`, `silent` (the proxy never answers), `slow`, `reset`.
fn proxy(kind: Kind) -> (Own, Asked) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let own = Own {
        kind,
        all: true,
        host: "127.0.0.1".into(),
        port: l.local_addr().unwrap().port(),
        login: Some(("me".into(), "s3cret".into())),
    };
    let asked = Asked::default();
    let told = asked.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, told) = (s.unwrap(), told.clone());
            std::thread::spawn(move || -> std::io::Result<()> {
                let to = match kind {
                    Kind::Socks5 => socks(&mut s)?,
                    Kind::Http => http(&mut s)?,
                };
                let Some((host, port)) = to else {
                    return Ok(());
                };
                told.lock().unwrap().push((host.clone(), port));
                let hello = format!("hello {host}\n");
                let (yes, no): (&[u8], &[u8]) = match kind {
                    Kind::Socks5 => (
                        &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0],
                        &[5, 5, 0, 1, 0, 0, 0, 0, 0, 0],
                    ),
                    Kind::Http => (b"HTTP/1.1 200 OK\r\n\r\n", b"HTTP/1.1 403 No\r\n\r\n"),
                };
                match host.split('.').next().unwrap() {
                    "refused" => return s.write_all(no),
                    "silent" => {
                        let _ = s.read(&mut [0]);
                        return Ok(());
                    }
                    "slow" => std::thread::sleep(Duration::from_millis(700)),
                    _ => {}
                }
                // The server's first words in one piece with the answer.
                s.write_all(&[yes, hello.as_bytes()].concat())?;
                if host.starts_with("reset") {
                    s.read_exact(&mut [0])?;
                    andruna_sysd::proxy::win::reset_on_close(&s);
                    return Ok(());
                }
                std::io::copy(&mut s.try_clone()?, &mut s)?;
                s.write_all(b"bye")?;
                s.shutdown(Shutdown::Write)
            });
        }
    });
    (own, asked)
}

// ---- the process -------------------------------------------------------------

static OWN: Mutex<Option<Own>> = Mutex::new(None);
static REFUSED: Mutex<Vec<Refused>> = Mutex::new(Vec::new());
/// Held by each test: the app has one proxy at a time.
static TURN: Mutex<()> = Mutex::new(());

/// The app's process, with sysd at the other end.
struct Sysd;

impl through::Way for Sysd {
    fn connect(&self, family: i32, host: &Host, port: u16) -> Result<Vec<u8>, i32> {
        static OPEN: std::sync::OnceLock<Arc<std::sync::atomic::AtomicUsize>> =
            std::sync::OnceLock::new();
        let own = OWN.lock().unwrap().clone().unwrap();
        let way = Way {
            upstream: Upstream::Proxy(own),
            route: Route::Auto,
            local_network: false,
            this_pc: false,
            open: OPEN.get_or_init(Arc::default).clone(),
        };
        let host = match host {
            Host::Ip(ip) => ip.to_string(),
            Host::Name(n) => n.clone(),
        };
        open_through(std::process::id(), family, way, &host, port)
    }

    fn refused(&self, what: Refused) {
        REFUSED.lock().unwrap().push(what);
    }
}

fn app(own: &Own) -> std::sync::MutexGuard<'static, ()> {
    static START: Once = Once::new();
    let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    START.call_once(|| {
        andruna_lx::inet::dns::register().unwrap();
        assert!(through::set_way(Box::new(Sysd)));
        through::require();
    });
    *OWN.lock().unwrap() = Some(own.clone());
    turn
}

fn at(ip: IpAddr, port: u16) -> SocketAddr {
    SocketAddr::new(ip, port)
}

/// As an IPv6 socket names it, which Java's are.
fn mapped(a: SocketAddr) -> SocketAddr {
    match a.ip() {
        IpAddr::V4(ip) => at(ip.to_ipv6_mapped().into(), a.port()),
        _ => a,
    }
}

const KINDS: [Kind; 2] = [Kind::Socks5, Kind::Http];

#[test]
fn a_connection_is_an_ordinary_one_and_goes_to_the_proxy_by_name() {
    for kind in KINDS {
        let (own, asked) = proxy(kind);
        let _turn = app(&own);
        let slow = lookup("slow.invalid");
        assert_eq!(slow.len(), 1, "one address: {slow:?}");
        let slow = at(slow[0], 443);
        for to in [slow, mapped(slow)] {
            let family = if to.is_ipv4() { AF_INET } else { AF_INET6 };
            let f = Fd::new(family, STREAM | NONBLOCK).unwrap();
            assert_eq!(f.connect(&to), Err(EINPROGRESS));
            assert_eq!(f.connect(&to), Err(EALREADY));
            assert_eq!(f.peer(), Err(ENOTCONN));
            assert_eq!((f.poll(POLLOUT, Duration::ZERO), f.so_error()), (0, 0));
            assert_eq!(f.send(b"x", None), Err(EAGAIN));
            assert_eq!(f.poll(POLLOUT, WAIT), POLLOUT);
            assert_eq!(f.so_error(), 0);
            assert_eq!(f.peer().unwrap(), andruna_lx::inet::linux_sockaddr(&to));
            assert_eq!(f.connect(&to), Err(EISCONN));
            assert_eq!(f.poll(POLLIN, WAIT), POLLIN);
            assert_eq!(f.recv().unwrap(), b"hello slow.invalid\n");
            assert_eq!(f.recv(), Err(EAGAIN));
        }
        // A blocking one, and one to an address, of either family.
        for to in ["192.0.2.7:80", "[::ffff:192.0.2.8]:80", "[2001:db8::9]:81"] {
            let to: SocketAddr = to.parse().unwrap();
            let f = tcp(&to).unwrap();
            f.send(b"ping ", None).unwrap();
            f.end();
            let want = format!("hello {}\nping bye", to.ip().to_canonical());
            assert_eq!(f.all().unwrap(), want.as_bytes(), "{to}");
        }
        let want = [
            ("slow.invalid", 443),
            ("slow.invalid", 443),
            ("192.0.2.7", 80),
            ("192.0.2.8", 80),
            ("2001:db8::9", 81),
        ];
        assert_eq!(
            *asked.lock().unwrap(),
            want.map(|(h, p)| (h.to_string(), p))
        );
    }
}

#[test]
fn many_at_once_and_a_silent_one_holds_up_no_other() {
    for kind in KINDS {
        let (own, asked) = proxy(kind);
        let _turn = app(&own);
        let silent = at(lookup("silent.invalid")[0], 1);
        let waiting: Vec<Fd> = (0..8)
            .map(|_| {
                let f = Fd::new(AF_INET, STREAM | NONBLOCK).unwrap();
                assert_eq!(f.connect(&silent), Err(EINPROGRESS));
                f
            })
            .collect();
        let start = Instant::now();
        let ts: Vec<_> = (0..64usize)
            .map(|i| {
                std::thread::spawn(move || {
                    let name = format!("site{i}.invalid");
                    let f = tcp(&at(lookup(&name)[0], 80)).unwrap();
                    let body = vec![b'a' + (i % 26) as u8; i * 3000];
                    for part in body.chunks(1000) {
                        assert_eq!(f.send(part, None), Ok(part.len()));
                    }
                    f.end();
                    let want = [format!("hello {name}\n").as_bytes(), &body, b"bye"].concat();
                    assert!(f.all().unwrap() == want, "{name}");
                })
            })
            .collect();
        for t in ts {
            t.join().unwrap();
        }
        assert!(start.elapsed() < WAIT);
        assert_eq!(
            asked.lock().unwrap().iter().filter(|a| a.1 == 80).count(),
            64
        );
        for f in &waiting {
            assert_eq!((f.poll(POLLOUT, Duration::ZERO), f.so_error()), (0, 0));
        }
    }
}

#[test]
fn what_the_proxy_does_not_do_fails_and_goes_nowhere_else() {
    for kind in KINDS {
        let (own, asked) = proxy(kind);
        let _turn = app(&own);
        // A server on this PC that a direct connection would reach.
        let refused = at(lookup("refused.invalid")[0], 80);
        assert_eq!(tcp(&refused).err(), Some(ECONNREFUSED));
        let f = Fd::new(AF_INET, STREAM | NONBLOCK).unwrap();
        assert_eq!(f.connect(&refused), Err(EINPROGRESS));
        assert_ne!(f.poll(POLLOUT, WAIT) & (POLLOUT | POLLHUP), 0);
        assert_eq!((f.so_error(), f.so_error()), (ECONNREFUSED, 0));
        assert_eq!(f.peer(), Err(ENOTCONN));
        // The same socket again, as Linux allows.
        let good = at(lookup("good.invalid")[0], 80);
        assert_eq!(f.connect(&good), Err(EINPROGRESS));
        assert_eq!(f.poll(POLLOUT, WAIT), POLLOUT);
        assert_eq!(f.so_error(), 0);
        assert_eq!(asked.lock().unwrap().len(), 3);

        let mut wrong = own.clone();
        wrong.login = Some(("me".into(), "wrong".into()));
        *OWN.lock().unwrap() = Some(wrong);
        assert_eq!(tcp(&good).err(), Some(ECONNREFUSED));
        let mut down = own.clone();
        down.port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        *OWN.lock().unwrap() = Some(down);
        assert_eq!(tcp(&good).err(), Some(ECONNREFUSED));
        assert_eq!(asked.lock().unwrap().len(), 3);
        // An address made up in another run of the app is nobody's.
        assert_eq!(
            tcp(&"198.18.0.255:80".parse().unwrap()).err(),
            Some(ENETUNREACH)
        );
    }
}

#[test]
fn half_closed_and_reset_connections_are_so_for_the_app() {
    for kind in KINDS {
        let (own, _) = proxy(kind);
        let _turn = app(&own);
        // The app ends its half and still gets what comes.
        let f = tcp(&at(lookup("half.invalid")[0], 80)).unwrap();
        f.end();
        assert_eq!(f.all().unwrap(), b"hello half.invalid\nbye");
        // The server's reset is no end of its data.
        let f = tcp(&at(lookup("reset.invalid")[0], 80)).unwrap();
        assert_eq!(f.recv().unwrap(), b"hello reset.invalid\n");
        f.send(b"x", None).unwrap();
        assert_eq!(f.recv(), Err(ECONNRESET));
        assert_eq!(f.recv(), Ok(Vec::new()));
    }
}

#[test]
fn what_no_proxy_carries_is_refused_and_said_once() {
    let (own, asked) = proxy(Kind::Socks5);
    let _turn = app(&own);
    for to in [
        "192.0.2.1:9",
        "192.0.2.1:53",
        "[::ffff:192.0.2.1]:9",
        "[2001:db8::1]:443",
    ] {
        let to: SocketAddr = to.parse().unwrap();
        let f = Fd::new(if to.is_ipv4() { AF_INET } else { AF_INET6 }, DGRAM).unwrap();
        assert_eq!(f.send(b"x", Some(&to)), Err(ENETUNREACH), "{to}");
        assert_eq!(f.connect(&to), Err(ENETUNREACH), "{to}");
        assert_eq!(f.send(b"x", None), Err(EDESTADDRREQ), "{to}");
    }
    let named = at(lookup("quic.invalid")[0], 443);
    let f = Fd::new(AF_INET, DGRAM).unwrap();
    assert_eq!(f.connect(&named), Err(ENETUNREACH));
    // A name server of the home network is no way out either.
    let router = "10.255.255.1:53".parse().unwrap();
    assert_eq!(f.send(b"x", Some(&router)), Err(ENETUNREACH));
    assert_eq!(Fd::new(AF_INET, RAW).err(), Some(EPERM));
    // Other tests of this process may have been refused something else.
    let said = REFUSED.lock().unwrap().clone();
    let datagrams = said.iter().filter(|r| **r == Refused::Datagram);
    assert_eq!(datagrams.count(), 1, "{said:?}");
    assert!(asked.lock().unwrap().is_empty());

    // The app's own loopback is as ever, past the proxy.
    let l = Fd::new(AF_INET, STREAM).unwrap();
    let any = andruna_lx::inet::linux_sockaddr(&"127.0.0.1:0".parse().unwrap());
    let (p, n) = (any.as_ptr() as i64, any.len() as i64);
    sys(Sysno::Bind, [l.0.into(), p, n, 0, 0, 0]).unwrap();
    sys(Sysno::Listen, [l.0.into(), 8, 0, 0, 0, 0]).unwrap();
    let mut name = [0u8; 16];
    let mut len = 16u32;
    let (name_at, len_at) = (name.as_mut_ptr() as i64, &mut len as *mut u32 as i64);
    sys(Sysno::Getsockname, [l.0.into(), name_at, len_at, 0, 0, 0]).unwrap();
    let here = at(
        Ipv4Addr::LOCALHOST.into(),
        u16::from_be_bytes([name[2], name[3]]),
    );
    let c = tcp(&here).unwrap();
    let s = Fd(sys(Sysno::Accept4, [l.0.into(), 0, 0, 0, 0, 0]).unwrap() as i32);
    c.send(b"ping", None).unwrap();
    assert_eq!(s.recv().unwrap(), b"ping");
    let (a, b) = (
        Fd::new(AF_INET, DGRAM).unwrap(),
        Fd::new(AF_INET, DGRAM).unwrap(),
    );
    sys(Sysno::Bind, [a.0.into(), p, n, 0, 0, 0]).unwrap();
    sys(Sysno::Getsockname, [a.0.into(), name_at, len_at, 0, 0, 0]).unwrap();
    let here = at(
        Ipv4Addr::LOCALHOST.into(),
        u16::from_be_bytes([name[2], name[3]]),
    );
    b.send(b"ping", Some(&here)).unwrap();
    assert_eq!(a.recv().unwrap(), b"ping");
    assert!(asked.lock().unwrap().is_empty());
}

#[test]
fn names_get_addresses_that_are_theirs_and_no_resolver_is_asked() {
    let (own, _) = proxy(Kind::Socks5);
    let _turn = app(&own);
    // No resolver knows these.
    let a = lookup("Some.Name.invalid");
    let IpAddr::V4(ip) = a[0] else { panic!() };
    assert_eq!(
        (a.len(), ip.octets()[0], ip.octets()[1] & 0xfe),
        (1, 198, 18)
    );
    assert_eq!(lookup("some.name.invalid."), a);
    assert_ne!(lookup("other.name.invalid"), a);
    assert_eq!(query("some.name.invalid", 1), (0, 1, ip.octets()));
    // It has no IPv6 address; other records are refused, not denied.
    assert_eq!(
        (
            query("some.name.invalid", 28).0,
            query("some.name.invalid", 28).1
        ),
        (0, 0)
    );
    assert_eq!(
        (
            query("some.name.invalid", 16).0,
            query("some.name.invalid", 16).1
        ),
        (5, 0)
    );
    assert_eq!(query("printer.local", 1).0, 3);
    assert!(lookup("printer.local").is_empty() && lookup("a..b").is_empty());
    let back = netd(&format!("gethostbyaddr {ip} 4 2 0"));
    assert!(back.starts_with(b"222\0") && back.windows(17).any(|w| w == b"some.name.invalid"));
    assert!(netd("gethostbyaddr 192.0.2.1 4 2 0").starts_with(b"401\0"));
    let by_name = netd("gethostbyname 0 some.name.invalid 2");
    assert!(by_name.ends_with(&[ip.octets().as_slice(), &[0; 4]].concat()));
    // Numbers and this PC need no resolver.
    assert_eq!(
        lookup("192.0.2.1"),
        ["192.0.2.1".parse::<IpAddr>().unwrap()]
    );
    assert_eq!(
        lookup("2001:db8::1"),
        ["2001:db8::1".parse::<IpAddr>().unwrap()]
    );
    let here = lookup("localhost");
    assert!(!here.is_empty() && here.iter().all(IpAddr::is_loopback));
}
