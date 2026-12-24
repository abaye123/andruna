//! Network access of a package's AppContainer (ADR 0100, 0101), on real
//! processes: this test executable is started again inside a package's
//! container, where it runs network probes through lx's system call
//! dispatch (the path guest code takes) and reports each result on its
//! standard output. The parent checks the results against the package's
//! Android permissions.
//!
//! Probes that need the internet use one well-known public endpoint
//! (Cloudflare's `1.1.1.1` and `one.one.one.one`): a TCP connect, a TLS
//! handshake start, a UDP DNS query for `example.com` and a name lookup.
//! No user data is sent. When the parent itself cannot reach the endpoint
//! these probes are reported and skipped, unless
//! `ANDRUNA_REQUIRE_NETWORK=1`.

use std::io::{BufRead, BufReader};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::windows::io::AsHandle;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, ContainedProcess, Launch, Salt, Sandbox};

/// The environment variable that makes [`child_probes`] run.
const PROBES_ENV: &str = "ANDRUNA_NET_PROBES";
/// The loopback endpoints the probes may reach through the parent, as
/// sysd lets an app reach a local proxy (ADR 0148), `,`-separated.
const LOCAL_PROXIES_ENV: &str = "ANDRUNA_NET_LOCAL_PROXIES";
/// The public endpoint of the internet probes.
const PUBLIC: &str = "1.1.1.1";
const PUBLIC_NAME: &str = "one.one.one.one";

// ---- the probes, run inside the container ----------------------------------

mod probe {
    use std::net::{IpAddr, SocketAddr};
    use std::time::{Duration, Instant};

    use andruna_lx::linux::syscall_nr::{NATIVE, Sysno};

    pub const AF_UNIX: i32 = 1;
    pub const AF_INET: i32 = 2;
    pub const AF_INET6: i32 = 10;
    const SOCK_STREAM: i32 = 1;
    const SOCK_DGRAM: i32 = 2;
    const SOCK_NONBLOCK: i32 = 0o4000;
    const SOCK_CLOEXEC: i32 = 0o2000000;
    const SOL_SOCKET: i32 = 1;
    const SO_ERROR: i32 = 4;
    const EINPROGRESS: i32 = 115;
    const EAGAIN: i32 = 11;
    const POLLIN: i16 = 1;
    const POLLOUT: i16 = 4;
    const WAIT: Duration = Duration::from_secs(8);

    fn sys(s: Sysno, a: [i64; 6]) -> Result<i64, i32> {
        // SAFETY: every caller passes pointers to live buffers of the sizes
        // the call expects.
        let r = unsafe { andruna_lx::syscall_without_delivery(NATIVE.number(s).unwrap(), a) };
        if r < 0 {
            Err(andruna_lx::errno::errno())
        } else {
            Ok(r)
        }
    }

    fn ptr(b: &[u8]) -> i64 {
        b.as_ptr() as i64
    }

    /// A descriptor closed on drop.
    pub struct Fd(pub i32);

    impl Drop for Fd {
        fn drop(&mut self) {
            let _ = sys(Sysno::Close, [i64::from(self.0), 0, 0, 0, 0, 0]);
        }
    }

    pub fn socket(domain: i32, ty: i32) -> Result<Fd, i32> {
        let ty = ty | SOCK_CLOEXEC;
        sys(Sysno::Socket, [domain.into(), ty.into(), 0, 0, 0, 0]).map(|f| Fd(f as i32))
    }

    /// The addresses `getifaddrs` gets, sorted: bionic's `RTM_GETADDR`
    /// dump on a netlink socket (ADR 0185), read until `NLMSG_DONE`.
    pub fn interface_addresses() -> Result<Vec<IpAddr>, i32> {
        const AF_NETLINK: i32 = 16;
        const SOCK_RAW: i32 = 3;
        const MSG_DONTWAIT: i64 = 0x40;
        let fd = socket(AF_NETLINK, SOCK_RAW)?;
        // struct nlmsghdr (RTM_GETADDR, NLM_F_REQUEST | NLM_F_DUMP) and
        // struct rtgenmsg.
        let mut req = vec![20, 0, 0, 0, 22, 0, 1, 3];
        req.resize(20, 0);
        sys(Sysno::Sendto, [fd.0.into(), ptr(&req), 20, 0, 0, 0])?;
        let mut out = Vec::new();
        loop {
            let mut b = vec![0u8; 8192];
            let at = b.as_mut_ptr() as i64;
            let n = sys(Sysno::Recvfrom, [fd.0.into(), at, 8192, MSG_DONTWAIT, 0, 0])?;
            let mut rest = &b[..n as usize];
            while rest.len() >= 16 {
                let len = u32::from_ne_bytes(rest[..4].try_into().unwrap()) as usize;
                match u16::from_ne_bytes(rest[4..6].try_into().unwrap()) {
                    // NLMSG_DONE, RTM_NEWADDR.
                    3 => {
                        out.sort();
                        return Ok(out);
                    }
                    20 => {}
                    _ => return Err(-2),
                }
                // struct ifaddrmsg, then IFA_ADDRESS first.
                let a = &rest[28..];
                out.push(if i32::from(rest[16]) == AF_INET {
                    IpAddr::from(<[u8; 4]>::try_from(&a[..4]).unwrap())
                } else {
                    IpAddr::from(<[u8; 16]>::try_from(&a[..16]).unwrap())
                });
                rest = &rest[len.next_multiple_of(4).min(rest.len())..];
            }
        }
    }

    fn sockaddr(a: &SocketAddr) -> Vec<u8> {
        andruna_lx::inet::linux_sockaddr(a)
    }

    fn connect_raw(fd: &Fd, sa: &[u8]) -> Result<(), i32> {
        sys(
            Sysno::Connect,
            [fd.0.into(), ptr(sa), sa.len() as i64, 0, 0, 0],
        )
        .map(|_| ())
    }

    fn poll(fd: &Fd, events: i16, timeout: Duration) -> Result<i16, i32> {
        #[repr(C)]
        struct PollFd {
            fd: i32,
            events: i16,
            revents: i16,
        }
        let mut p = PollFd {
            fd: fd.0,
            events,
            revents: 0,
        };
        let ts = [timeout.as_secs() as i64, i64::from(timeout.subsec_nanos())];
        let n = sys(
            Sysno::Ppoll,
            [&mut p as *mut PollFd as i64, 1, ts.as_ptr() as i64, 0, 8, 0],
        )?;
        Ok(if n == 0 { 0 } else { p.revents })
    }

    fn so_error(fd: &Fd) -> Result<i32, i32> {
        let mut v = 0i32;
        let mut len = 4u32;
        sys(
            Sysno::Getsockopt,
            [
                fd.0.into(),
                SOL_SOCKET.into(),
                SO_ERROR.into(),
                &mut v as *mut i32 as i64,
                &mut len as *mut u32 as i64,
                0,
            ],
        )?;
        Ok(v)
    }

    fn family(a: &SocketAddr) -> i32 {
        if a.is_ipv4() { AF_INET } else { AF_INET6 }
    }

    /// A TCP connection to `a` (non-blocking), or the error; `-1` is a
    /// timeout.
    pub fn tcp(a: &SocketAddr) -> Result<Fd, i32> {
        let fd = socket(family(a), SOCK_STREAM | SOCK_NONBLOCK)?;
        match connect_raw(&fd, &sockaddr(a)) {
            Ok(()) => return Ok(fd),
            Err(EINPROGRESS) => {}
            Err(e) => return Err(e),
        }
        if poll(&fd, POLLOUT, WAIT)? == 0 {
            return Err(-1);
        }
        match so_error(&fd)? {
            0 => Ok(fd),
            e => Err(e),
        }
    }

    fn send(fd: &Fd, b: &[u8], to: Option<&SocketAddr>) -> Result<usize, i32> {
        let sa = to.map(sockaddr).unwrap_or_default();
        let (p, l) = if sa.is_empty() {
            (0, 0)
        } else {
            (ptr(&sa), sa.len() as i64)
        };
        sys(
            Sysno::Sendto,
            [fd.0.into(), ptr(b), b.len() as i64, 0x4000, p, l],
        )
        .map(|n| n as usize)
    }

    /// Waits for data and receives it; `-1` is a timeout.
    fn recv(fd: &Fd) -> Result<Vec<u8>, i32> {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if poll(fd, POLLIN, left)? == 0 {
                return Err(-1);
            }
            let mut buf = vec![0u8; 4096];
            match sys(
                Sysno::Recvfrom,
                [fd.0.into(), buf.as_mut_ptr() as i64, 4096, 0, 0, 0],
            ) {
                Ok(n) => {
                    buf.truncate(n as usize);
                    return Ok(buf);
                }
                Err(EAGAIN) => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// A listening TCP socket on `a` and its port.
    pub fn listen(a: &SocketAddr) -> Result<(Fd, u16), i32> {
        let fd = socket(family(a), SOCK_STREAM | SOCK_NONBLOCK)?;
        let sa = sockaddr(a);
        sys(
            Sysno::Bind,
            [fd.0.into(), ptr(&sa), sa.len() as i64, 0, 0, 0],
        )?;
        sys(Sysno::Listen, [fd.0.into(), 8, 0, 0, 0, 0])?;
        let mut name = [0u8; 128];
        let mut len = 128u32;
        sys(
            Sysno::Getsockname,
            [
                fd.0.into(),
                name.as_mut_ptr() as i64,
                &mut len as *mut u32 as i64,
                0,
                0,
                0,
            ],
        )?;
        Ok((fd, u16::from_be_bytes([name[2], name[3]])))
    }

    /// Accepts one connection; `-1` is a timeout.
    pub fn accept(l: &Fd, wait: Duration) -> Result<Fd, i32> {
        if poll(l, POLLIN, wait)? == 0 {
            return Err(-1);
        }
        sys(Sysno::Accept4, [l.0.into(), 0, 0, 0, 0, 0]).map(|f| Fd(f as i32))
    }

    /// Echoes one message on an accepted connection.
    pub fn echo(c: &Fd) -> Result<(), i32> {
        let m = recv(c)?;
        send(c, &m, None)?;
        Ok(())
    }

    /// Sends `ping` and expects it back.
    pub fn ping(c: &Fd) -> Result<(), i32> {
        send(c, b"ping", None)?;
        if recv(c)? == b"ping" { Ok(()) } else { Err(-2) }
    }

    /// A connection to a listener of this process on `ip`: connect, accept,
    /// one message each way.
    pub fn self_loop(listen_on: &SocketAddr, ip: IpAddr) -> Result<(), i32> {
        let (l, port) = listen(listen_on)?;
        let c = tcp(&SocketAddr::new(ip, port))?;
        let s = accept(&l, WAIT)?;
        send(&c, b"ping", None)?;
        if recv(&s)? != b"ping" {
            return Err(-2);
        }
        send(&s, b"pong", None)?;
        if recv(&c)? != b"pong" {
            return Err(-2);
        }
        Ok(())
    }

    /// bionic's path to the resolver: a stream connection to netd's proxy
    /// and a `getaddrinfo` command. The first address, or the failure
    /// (`Err(errno)` of the connection, `Ok(Err(code))` of the answer).
    pub fn resolve(host: &str) -> Result<Result<IpAddr, i32>, i32> {
        let fd = socket(AF_UNIX, SOCK_STREAM)?;
        let mut sa = 1u16.to_ne_bytes().to_vec();
        sa.extend_from_slice(b"/dev/socket/dnsproxyd\0");
        connect_raw(&fd, &sa)?;
        let cmd = format!("getaddrinfo {host} ^ 0 0 1 0\0");
        send(&fd, cmd.as_bytes(), None)?;
        let mut a = Vec::new();
        loop {
            match recv(&fd) {
                Ok(b) if b.is_empty() => break,
                Ok(b) => a.extend_from_slice(&b),
                Err(e) => return Err(e),
            }
        }
        let be = |i: usize| i32::from_be_bytes(a[i..i + 4].try_into().unwrap());
        if a.len() < 8 {
            return Err(-3);
        }
        if &a[..4] != b"222\0" {
            return Ok(Err(i32::from_ne_bytes(
                a[8..12].try_into().unwrap_or([0; 4]),
            )));
        }
        if be(4) == 0 {
            return Ok(Err(0));
        }
        // 1, flags, family, socktype, protocol, sockaddr length, sockaddr.
        let sa = &a[28..28 + be(24) as usize];
        let ip = match u16::from_ne_bytes([sa[0], sa[1]]) as i32 {
            AF_INET => IpAddr::from(<[u8; 4]>::try_from(&sa[4..8]).unwrap()),
            _ => IpAddr::from(<[u8; 16]>::try_from(&sa[8..24]).unwrap()),
        };
        Ok(Ok(ip))
    }

    /// A raw DNS query for the A records of `host` (netd's `resnsend`, as
    /// `android_res_nquery` sends it): the last address of the answer.
    pub fn raw_query(host: &str) -> Result<IpAddr, i32> {
        let mut q = vec![0x41, 0x6e, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        for l in host.split('.') {
            q.push(l.len() as u8);
            q.extend_from_slice(l.as_bytes());
        }
        q.extend_from_slice(&[0, 0, 1, 0, 1]);
        let digits = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut text = String::new();
        for c in q.chunks(3) {
            let v = c.iter().fold(0u32, |v, &b| v << 8 | u32::from(b)) << (8 * (3 - c.len()));
            for i in 0..4 {
                let d = digits[(v >> (18 - 6 * i) & 63) as usize] as char;
                text.push(if i <= c.len() { d } else { '=' });
            }
        }
        let fd = socket(AF_UNIX, SOCK_STREAM)?;
        let mut sa = 1u16.to_ne_bytes().to_vec();
        sa.extend_from_slice(b"/dev/socket/dnsproxyd\0");
        connect_raw(&fd, &sa)?;
        send(&fd, format!("resnsend 0 0 {text}\0").as_bytes(), None)?;
        let mut a = Vec::new();
        loop {
            let b = recv(&fd)?;
            if b.is_empty() {
                break;
            }
            a.extend_from_slice(&b);
        }
        let be = |i: usize| i32::from_be_bytes(a[i..i + 4].try_into().unwrap());
        match be(0) {
            // The answer's length and message, with at least one record.
            0 if a[14..16] != [0, 0] => Ok(IpAddr::from(
                <[u8; 4]>::try_from(&a[a.len() - 4..]).unwrap(),
            )),
            e if e < 0 => Err(-e),
            _ => Err(-3),
        }
    }

    /// One datagram to `to`.
    pub fn udp_send(to: &SocketAddr) -> Result<(), i32> {
        let fd = socket(family(to), SOCK_DGRAM | SOCK_NONBLOCK)?;
        send(&fd, b"", Some(to)).map(|_| ())
    }

    /// A DNS query for `example.com` (A) over UDP to `server`; Ok when an
    /// answer to it comes back.
    pub fn udp_dns(server: &SocketAddr) -> Result<(), i32> {
        let fd = socket(family(server), SOCK_DGRAM | SOCK_NONBLOCK)?;
        let mut q = vec![0x41, 0x6e, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        for l in ["example", "com"] {
            q.push(l.len() as u8);
            q.extend_from_slice(l.as_bytes());
        }
        q.extend_from_slice(&[0, 0, 1, 0, 1]);
        send(&fd, &q, Some(server))?;
        let a = recv(&fd)?;
        if a.len() > 3 && a[..2] == [0x41, 0x6e] && a[2] & 0x80 != 0 {
            Ok(())
        } else {
            Err(-2)
        }
    }

    /// A TLS 1.2 ClientHello to `a` with server name `sni`; Ok when the
    /// server answers with a ServerHello.
    pub fn tls(a: &SocketAddr, sni: &str) -> Result<(), i32> {
        let c = tcp(a)?;
        send(&c, &client_hello(sni), None)?;
        let r = recv(&c)?;
        // Handshake record, then handshake type 2 (ServerHello).
        if r.len() > 5 && r[0] == 0x16 && r[5] == 0x02 {
            Ok(())
        } else {
            Err(-2)
        }
    }

    fn u16be(v: &mut Vec<u8>, n: usize) {
        v.extend_from_slice(&(n as u16).to_be_bytes());
    }

    fn ext(out: &mut Vec<u8>, ty: u16, data: &[u8]) {
        out.extend_from_slice(&ty.to_be_bytes());
        u16be(out, data.len());
        out.extend_from_slice(data);
    }

    fn client_hello(sni: &str) -> Vec<u8> {
        let mut body = vec![0x03, 0x03];
        body.extend((0..32u8).map(|i| i.wrapping_mul(37)));
        body.push(0);
        let suites: [u16; 6] = [0xc02b, 0xc02f, 0xc02c, 0xc030, 0xcca9, 0xcca8];
        u16be(&mut body, suites.len() * 2);
        for s in suites {
            body.extend_from_slice(&s.to_be_bytes());
        }
        body.extend_from_slice(&[1, 0]);
        let mut exts = Vec::new();
        let mut name = vec![0];
        u16be(&mut name, sni.len());
        name.extend_from_slice(sni.as_bytes());
        let mut list = Vec::new();
        u16be(&mut list, name.len());
        list.extend_from_slice(&name);
        ext(&mut exts, 0x0000, &list);
        ext(&mut exts, 0x000a, &[0, 4, 0, 0x1d, 0, 0x17]);
        ext(&mut exts, 0x000b, &[1, 0]);
        let algs: [u16; 6] = [0x0403, 0x0804, 0x0401, 0x0503, 0x0805, 0x0501];
        let mut sig = Vec::new();
        u16be(&mut sig, algs.len() * 2);
        for s in algs {
            sig.extend_from_slice(&s.to_be_bytes());
        }
        ext(&mut exts, 0x000d, &sig);
        u16be(&mut body, exts.len());
        body.extend_from_slice(&exts);
        let mut hs = vec![1, 0];
        hs.extend_from_slice(&(body.len() as u16).to_be_bytes());
        hs.extend_from_slice(&body);
        let mut rec = vec![0x16, 0x03, 0x01];
        u16be(&mut rec, hs.len());
        rec.extend_from_slice(&hs);
        rec
    }
}

/// The result of one probe as the child prints it: `ok`, `errno N`,
/// `timeout`, or another failure.
fn outcome<T>(r: Result<T, i32>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(-1) => "timeout".into(),
        Err(e) if e < 0 => format!("failed {e}"),
        Err(e) => format!("errno {e}"),
    }
}

/// Runs inside the container when [`PROBES_ENV`] is set: each probe
/// (`name` or `name=argument`, `;`-separated) prints
/// `probe <name> <outcome> <milliseconds>`.
#[test]
fn child_probes() {
    let Ok(list) = std::env::var(PROBES_ENV) else {
        return;
    };
    andruna_lx::inet::dns::register().unwrap();
    if let Ok(eps) = std::env::var(LOCAL_PROXIES_ENV) {
        local_proxy_connector(&eps);
    }
    for p in list.split(';').filter(|p| !p.is_empty()) {
        let (name, arg) = p.split_once('=').unwrap_or((p, ""));
        let t = Instant::now();
        let addr = || arg.parse::<SocketAddr>().unwrap();
        let r = match name {
            "socket4" => outcome(probe::socket(probe::AF_INET, 1)),
            "socket6" => outcome(probe::socket(probe::AF_INET6, 1)),
            "udp4" => outcome(probe::socket(probe::AF_INET, 2)),
            "unix" => outcome(probe::socket(probe::AF_UNIX, 1)),
            "interfaces" => match probe::interface_addresses() {
                Ok(list) => {
                    let list: Vec<String> = list.iter().map(ToString::to_string).collect();
                    format!("ok {}", list.join(","))
                }
                Err(e) => outcome::<()>(Err(e)),
            },
            "tcp" => outcome(probe::tcp(&addr())),
            "tls" => outcome(probe::tls(&addr(), PUBLIC_NAME)),
            "udp" => outcome(probe::udp_send(&addr())),
            "udpdns" => outcome(probe::udp_dns(&addr())),
            "resolve" => match probe::resolve(arg) {
                Ok(Ok(ip)) => format!("ok {ip}"),
                Ok(Err(code)) => format!("eai {code}"),
                Err(e) => outcome::<()>(Err(e)),
            },
            "raw" => match probe::raw_query(arg) {
                Ok(ip) => format!("ok {ip}"),
                Err(e) => outcome::<()>(Err(e)),
            },
            "selfloop" => {
                let (on, to) = arg.split_once(',').unwrap();
                outcome(probe::self_loop(&on.parse().unwrap(), to.parse().unwrap()))
            }
            // Listen on `arg`, report the port, then serve one ping.
            "serve" => match probe::listen(&addr()) {
                Ok((l, port)) => {
                    println!("port {port}");
                    match probe::accept(&l, Duration::from_secs(20)) {
                        Ok(c) => outcome(probe::echo(&c)),
                        Err(e) => outcome::<()>(Err(e)),
                    }
                }
                Err(e) => outcome::<()>(Err(e)),
            },
            "ping" => outcome(probe::tcp(&addr()).and_then(|c| probe::ping(&c))),
            _ => "unknown".into(),
        };
        println!("probe {p} {r} {}", t.elapsed().as_millis());
    }
}

/// Installs lx's loopback connector as andruna-app does, with this
/// process's standard streams in place of the host channel: a listed
/// endpoint is asked of the parent (`connect <family> <target>`), which
/// answers `connected ok <hex>` or `connected err <errno>`.
fn local_proxy_connector(list: &str) {
    use std::io::{BufRead, Write};
    use std::sync::Mutex;
    let eps: Vec<SocketAddr> = list.split(',').filter_map(|e| e.parse().ok()).collect();
    let stdin = Mutex::new(BufReader::new(std::io::stdin()));
    andruna_lx::inet::set_loopback_connector(Box::new(move |family, target| {
        let listed = eps.iter().any(|e| {
            e.port() == target.port() && e.ip().to_canonical() == target.ip().to_canonical()
        });
        if !listed {
            return None;
        }
        let mut input = stdin.lock().unwrap();
        {
            let mut out = std::io::stdout().lock();
            // On a line of its own: libtest may have written part of one.
            writeln!(out, "\nconnect {family} {target}").unwrap();
            out.flush().unwrap();
        }
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        let w: Vec<&str> = line.split_whitespace().collect();
        Some(match w.as_slice() {
            ["connected", "ok", hex] => Ok((0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect()),
            ["connected", "err", e] => Err(e.parse().unwrap()),
            _ => Err(5),
        })
    }));
}

// ---- the parent ---------------------------------------------------------------

/// A test package with its own profile and a copy of this executable that
/// every Andruna container can run, removed on drop.
struct Pkg {
    layout: Layout,
    name: String,
    salt: Salt,
    sb: Sandbox,
    exe: PathBuf,
}

impl Pkg {
    fn install(test: &str) -> Pkg {
        let name = format!("org.andruna.test.net{test}.p{}", std::process::id());
        let root = andruna_sysd::appcontainer::ledger::test_data_dir(&format!("acn-{test}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let layout = Layout::new(root.clone());
        let salt = Salt::generate().unwrap();
        let sb = appcontainer::install(&layout, &name, &salt).unwrap();
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let exe = install.join("probe.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        appcontainer::grant_runtime(&install).unwrap();
        Pkg {
            layout,
            name,
            salt,
            sb,
            exe,
        }
    }

    fn data(&self) -> PathBuf {
        appcontainer::data_dir(&self.layout, &self.name)
    }
}

impl Drop for Pkg {
    fn drop(&mut self) {
        let _ = appcontainer::uninstall(&self.layout, &self.name, &self.salt);
        let _ = std::fs::remove_dir_all(&self.layout.root);
    }
}

/// A probe process in the container, its output read line by line.
struct Child {
    p: ContainedProcess,
    lines: mpsc::Receiver<String>,
}

impl Child {
    fn start(pkg: &Pkg, permissions: &[&str], probes: &[String]) -> Child {
        let caps = appcontainer::capabilities_for(permissions);
        Self::start_with(pkg, &caps, probes)
    }

    fn start_with(pkg: &Pkg, caps: &[Capability], probes: &[String]) -> Child {
        Self::start_full(pkg, caps, probes, None)
    }

    /// With `local` set, the child may reach those loopback endpoints and
    /// asks this process to connect them, which answers with sysd's
    /// production code ([`andruna_sysd::proxy::connect_for`]).
    fn start_full(
        pkg: &Pkg,
        caps: &[Capability],
        probes: &[String],
        local: Option<&[String]>,
    ) -> Child {
        let (out_r, out_w) = std::io::pipe().unwrap();
        let (in_r, mut in_w) = std::io::pipe().unwrap();
        let temp = pkg.data().join("tmp");
        std::fs::create_dir_all(&temp).unwrap();
        let mut env = appcontainer::container_environment(&temp);
        env.push(format!("{PROBES_ENV}={}", probes.join(";")));
        if let Some(l) = local {
            env.push(format!("{LOCAL_PROXIES_ENV}={}", l.join(",")));
        }
        env.sort_by_key(|e| e.to_ascii_uppercase());
        let args: Vec<String> = ["child_probes", "--exact", "--nocapture", "--test-threads=1"]
            .map(String::from)
            .to_vec();
        let p = appcontainer::launch(&Launch {
            sandbox: &pkg.sb,
            capabilities: caps,
            exe: &pkg.exe,
            args: &args,
            stdio: [
                Some(in_r.as_handle()),
                Some(out_w.as_handle()),
                Some(out_w.as_handle()),
            ],
            inherit: &[],
            job: None,
            environment: Some(&env),
            handle_env: None,
            current_dir: Some(&pkg.data()),
            suspended: false,
            less_privileged: None,
        })
        .unwrap();
        drop(out_w);
        drop(in_r);
        let (tx, lines) = mpsc::channel();
        let pid = p.pid;
        std::thread::spawn(move || {
            use std::io::Write;
            for l in BufReader::new(out_r).lines() {
                let Ok(l) = l else { break };
                eprintln!("  [container] {l}");
                if let Some(rest) = l.find("connect ").map(|i| &l[i + "connect ".len()..]) {
                    let (family, target) = rest.split_once(' ').unwrap();
                    let answer = match andruna_sysd::proxy::connect_for(
                        pid,
                        family.parse().unwrap(),
                        target,
                        false,
                        true,
                        None,
                    ) {
                        Ok(info) => format!(
                            "connected ok {}",
                            info.iter().map(|b| format!("{b:02x}")).collect::<String>()
                        ),
                        Err(e) => format!("connected err {e}"),
                    };
                    let _ = writeln!(in_w, "{answer}");
                    let _ = in_w.flush();
                    continue;
                }
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
        Child { p, lines }
    }

    /// The next line starting with `prefix`, without it.
    fn line(&self, prefix: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(l) => {
                    // libtest may print its own text before the first.
                    if let Some(i) = l.find(prefix) {
                        return l[i + prefix.len()..].to_string();
                    }
                }
                Err(e) => {
                    // How the probe process ended, if it did.
                    let code = self.p.wait(Duration::from_secs(5));
                    panic!("no `{prefix}` line from the container: {e}; exit code {code:x?}")
                }
            }
        }
    }

    /// The outcome and milliseconds of probe `p`.
    fn result(&self, p: &str) -> (String, u128) {
        let rest = self.line(&format!("probe {p} "));
        let (r, ms) = rest.rsplit_once(' ').unwrap();
        (r.to_string(), ms.parse().unwrap())
    }

    fn finish(self) {
        let code = self.p.wait(Duration::from_secs(60)).unwrap();
        if code.is_none() {
            self.p.kill();
        }
        assert_eq!(code, Some(0), "the probe process failed");
    }
}

/// Runs `probes` in one container process and returns their outcomes.
fn run(pkg: &Pkg, permissions: &[&str], probes: &[String]) -> Vec<(String, u128)> {
    let c = Child::start(pkg, permissions, probes);
    let r = probes.iter().map(|p| c.result(p)).collect();
    c.finish();
    r
}

/// Whether this machine reaches the public endpoint (outside any
/// container).
fn internet() -> bool {
    let ok = TcpStream::connect_timeout(
        &SocketAddr::new(PUBLIC.parse().unwrap(), 443),
        Duration::from_secs(5),
    )
    .is_ok();
    if !ok {
        assert!(
            std::env::var_os("ANDRUNA_REQUIRE_NETWORK").is_none(),
            "{PUBLIC}:443 is not reachable"
        );
        eprintln!("skipped: {PUBLIC}:443 is not reachable from this machine");
    }
    ok
}

fn s(v: &str) -> String {
    v.to_string()
}

const INTERNET: &str = "android.permission.INTERNET";
const LOCAL_NETWORK: &str = "android.permission.ACCESS_LOCAL_NETWORK";

/// The result of probe `p` must be `want`, reached within `ms`.
fn expect(results: &[(String, u128)], probes: &[String], p: &str, want: &str, ms: u128) {
    let i = probes.iter().position(|x| x == p).unwrap();
    let (r, took) = &results[i];
    assert!(r.starts_with(want), "{p}: {r}, expected {want}");
    assert!(*took <= ms, "{p}: took {took} ms");
}

/// An app without `INTERNET` gets Android's answers at once: `EACCES` for
/// an internet socket and for netd's resolver socket (so bionic's
/// fallback finds `localhost` only and Java sees `UnknownHostException`),
/// never a wait. Unix domain sockets are not affected.
#[test]
fn without_internet_the_app_gets_androids_errors() {
    let pkg = Pkg::install("none");
    let probes = vec![
        s("socket4"),
        s("socket6"),
        s("udp4"),
        s("unix"),
        s("resolve=localhost"),
        s("raw=localhost"),
        format!("resolve={PUBLIC_NAME}"),
        format!("tcp={PUBLIC}:443"),
        format!("udpdns={PUBLIC}:53"),
        s("selfloop=127.0.0.1:0,127.0.0.1"),
    ];
    let r = run(&pkg, &[], &probes);
    for p in &probes {
        let want = if p == "unix" { "ok" } else { "errno 13" };
        expect(&r, &probes, p, want, 2000);
    }
}

/// `getifaddrs` in a package's container lists the same addresses as
/// outside it (ADR 0185).
#[test]
fn the_interface_addresses_are_the_pcs() {
    let pkg = Pkg::install("ifaddrs");
    let r = run(&pkg, &[INTERNET], &[s("interfaces")]);
    let want = probe::interface_addresses().unwrap();
    assert!(want.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)), "{want:?}");
    let want: Vec<String> = want.iter().map(ToString::to_string).collect();
    assert_eq!(r[0].0, format!("ok {}", want.join(",")));
}

/// `INTERNET`: names resolve through the resolver path bionic takes, and
/// TCP, UDP and a TLS handshake reach a public endpoint.
#[test]
fn internet_gives_dns_tcp_udp_and_tls() {
    let pkg = Pkg::install("inet");
    let mut probes = vec![
        s("socket4"),
        s("socket6"),
        s("udp4"),
        s("resolve=localhost"),
        s("raw=localhost"),
    ];
    let online = internet();
    if online {
        probes.extend([
            format!("resolve={PUBLIC_NAME}"),
            format!("raw={PUBLIC_NAME}"),
            format!("tcp={PUBLIC}:443"),
            format!("tls={PUBLIC}:443"),
            format!("udpdns={PUBLIC}:53"),
        ]);
    }
    let r = run(&pkg, &[INTERNET], &probes);
    for p in &probes {
        expect(&r, &probes, p, "ok", 10_000);
    }
    let i = probes
        .iter()
        .position(|p| p == "resolve=localhost")
        .unwrap();
    assert!(r[i].0 == "ok ::1" || r[i].0 == "ok 127.0.0.1", "{}", r[i].0);
    let i = probes.iter().position(|p| p == "raw=localhost").unwrap();
    assert_eq!(r[i].0, "ok 127.0.0.1");
    if online {
        for how in ["resolve", "raw"] {
            let i = probes
                .iter()
                .position(|p| *p == format!("{how}={PUBLIC_NAME}"))
                .unwrap();
            assert!(
                r[i].0 == "ok 1.1.1.1" || r[i].0 == "ok 1.0.0.1",
                "{how}: {}",
                r[i].0
            );
        }
    }
}

/// Loopback (ADR 0101): an app reaches its own listening sockets on
/// `127.0.0.1`, `::1` and the wildcard address, also from another process
/// of the same package; not those of another package or of a program
/// outside any container, and they cannot reach its sockets. A blocked
/// connection fails within seconds (Windows drops it; the guest sees
/// `ETIMEDOUT`), it does not hang.
#[test]
fn loopback_stays_within_the_package() {
    let pkg = Pkg::install("loop");
    let probes = vec![
        s("selfloop=127.0.0.1:0,127.0.0.1"),
        s("selfloop=[::1]:0,::1"),
        s("selfloop=0.0.0.0:0,127.0.0.1"),
        s("selfloop=[::]:0,::1"),
        s("selfloop=[::]:0,127.0.0.1"),
    ];
    let r = run(&pkg, &[INTERNET], &probes);
    for p in &probes {
        expect(&r, &probes, p, "ok", 5000);
    }

    // Another process of the same package, and one of another package.
    let other = Pkg::install("loop2");
    let serve = vec![s("serve=127.0.0.1:0")];
    for (client, reach) in [(&pkg, true), (&other, false)] {
        let srv = Child::start(&pkg, &[INTERNET], &serve);
        let port: u16 = srv.line("port ").trim().parse().unwrap();
        let ping = vec![format!("ping=127.0.0.1:{port}")];
        let r = run(client, &[INTERNET], &ping);
        if reach {
            expect(&r, &ping, &ping[0], "ok", 5000);
            assert_eq!(srv.result(&serve[0]).0, "ok");
            srv.finish();
        } else {
            assert_ne!(r[0].0, "ok", "another package reached the server");
            assert!(r[0].1 <= 10_000, "took {} ms", r[0].1);
            srv.p.kill();
        }
    }

    // A server outside any container.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let out = vec![format!("tcp=127.0.0.1:{}", l.local_addr().unwrap().port())];
    let r = run(&pkg, &[INTERNET], &out);
    assert_ne!(r[0].0, "ok", "the container reached a server outside it");
    assert!(r[0].1 <= 10_000, "took {} ms", r[0].1);

    // A client outside any container.
    let srv = Child::start(&pkg, &[INTERNET], &serve);
    let port: u16 = srv.line("port ").trim().parse().unwrap();
    let c = TcpStream::connect_timeout(
        &SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
        Duration::from_secs(3),
    );
    assert!(
        c.is_err(),
        "a program outside reached the container's server"
    );
    srv.p.kill();
}

/// The local network (ADR 0247) without the permission, in a process that
/// has no channel to sysd, as a program an app starts: refused at once by
/// the token, whatever the network's profile in Windows, over TCP and UDP
/// and in an IPv6 socket. The addresses are of nobody.
#[test]
fn local_network_without_the_permission() {
    let pkg = Pkg::install("nolan");
    let mut probes = vec![];
    for a in [
        "10.255.255.1:9",
        "[::ffff:10.255.255.1]:9",
        "[fd00:dead:beef::1]:9",
    ] {
        probes.extend([format!("tcp={a}"), format!("udp={a}")]);
    }
    probes.push(s("udp=239.255.255.250:9"));
    let r = run(&pkg, &[INTERNET], &probes);
    for p in &probes {
        let want = if p.starts_with("tcp") {
            "errno 110"
        } else {
            "errno 1"
        };
        let i = probes.iter().position(|x| x == p).unwrap();
        assert_eq!(r[i].0, want, "{p}");
        assert!(r[i].1 < 2000, "{p}");
    }
}

/// The local network with both permissions: a TCP connection to the
/// default gateway (port 53, no data sent) ends as it does for a program
/// outside any container; without `INTERNET` it is `EACCES`. With both the
/// app holds both capabilities, so the outcome is the same whatever the
/// network's profile in Windows.
#[test]
fn local_network_with_the_permission() {
    let Some(gw) = default_gateway() else {
        eprintln!("skipped: no IPv4 default gateway");
        return;
    };
    let to = SocketAddr::new(IpAddr::V4(gw), 53);
    let outside = TcpStream::connect_timeout(&to, Duration::from_secs(8));
    let want = match &outside {
        Ok(_) => "ok",
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => "errno 111",
        Err(e) => {
            eprintln!("skipped: {to} from outside the container: {e}");
            return;
        }
    };
    let probes = vec![format!("tcp={to}")];
    let pkg = Pkg::install("lan");
    let r = run(&pkg, &[INTERNET, LOCAL_NETWORK], &probes);
    expect(&r, &probes, &probes[0], want, 10_000);
    let r = run(&pkg, &[LOCAL_NETWORK], &probes);
    expect(&r, &probes, &probes[0], "errno 13", 2000);
}

/// The IPv4 default gateway with the lowest metric, from `route print`.
fn default_gateway() -> Option<Ipv4Addr> {
    let out = std::process::Command::new("route")
        .args(["print", "-4", "0.0.0.0"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut best: Option<(u32, Ipv4Addr)> = None;
    for line in text.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.len() == 5 && w[0] == "0.0.0.0" && w[1] == "0.0.0.0" {
            let (Ok(gw), Ok(metric)) = (w[2].parse::<Ipv4Addr>(), w[4].parse::<u32>()) else {
                continue;
            };
            if best.is_none_or(|(m, _)| metric < m) {
                best = Some((metric, gw));
            }
        }
    }
    best.map(|(_, g)| g)
}

/// The one loopback exemption (ADR 0148): with a proxy on this PC
/// configured, the container reaches exactly that endpoint, through a
/// socket sysd connects and duplicates into it, over IPv4 and over an
/// IPv6 socket with the mapped address; another loopback port of a
/// program outside stays unreachable, and sysd refuses to connect it.
#[test]
fn a_local_proxy_is_the_only_loopback_endpoint_outside() {
    use std::io::{Read, Write};
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port();
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let other_port = other.local_addr().unwrap().port();
    andruna_sysd::proxy::set_source(andruna_sysd::proxy::Source::Fixed(
        andruna_sysd::proxy::WinConfig {
            proxy: Some(format!("127.0.0.1:{port}")),
            ..Default::default()
        },
    ));
    assert_eq!(
        andruna_sysd::proxy::local_endpoints(),
        [format!("127.0.0.1:{port}")]
    );
    // The "proxy" answers two pings.
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut c, _) = proxy.accept().unwrap();
            let mut b = [0u8; 4];
            c.read_exact(&mut b).unwrap();
            c.write_all(&b).unwrap();
        }
    });
    let pkg = Pkg::install("proxy");
    let probes = vec![
        format!("ping=127.0.0.1:{port}"),
        format!("ping=[::ffff:127.0.0.1]:{port}"),
        format!("tcp=127.0.0.1:{other_port}"),
    ];
    let local = andruna_sysd::proxy::local_endpoints();
    let c = Child::start_full(
        &pkg,
        &appcontainer::capabilities_for(&[INTERNET]),
        &probes,
        Some(&local),
    );
    let r: Vec<(String, u128)> = probes.iter().map(|p| c.result(p)).collect();
    // sysd's own check, whatever the app asks.
    // Also with the local network allowed: this PC is not a device of it.
    let other_target = format!("127.0.0.1:{other_port}");
    let refused = [false, true]
        .map(|lan| andruna_sysd::proxy::connect_for(c.p.pid, 2, &other_target, lan, true, None));
    c.finish();
    expect(&r, &probes, &probes[0], "ok", 5000);
    expect(&r, &probes, &probes[1], "ok", 5000);
    assert_ne!(r[2].0, "ok", "another loopback port was reached");
    assert_eq!(refused, [Err(111), Err(111)]);
    server.join().unwrap();
    // No proxy configured: nothing is exempt.
    andruna_sysd::proxy::set_source(andruna_sysd::proxy::Source::Fixed(Default::default()));
    assert!(andruna_sysd::proxy::local_endpoints().is_empty());
    drop(other);
}
