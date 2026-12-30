//! An app's own way out through sysd (ADR 0250).
//!
//! An app for which the user chose a proxy or an adapter finds the way out at
//! [`OWN`], an address of this PC that nobody listens on. A connection to it
//! is made by sysd, as to a proxy on this PC (ADR 0148), and the app gets one
//! end of it. What is behind it is the user's choice at that moment:
//!
//! - [`Upstream::Proxy`]: sysd connects to the user's proxy. With a login it
//!   puts `Proxy-Authorization` into the request; the app never has it. Every
//!   request is looked at: none leads to this PC, nor to the local network
//!   without the permission, as far as the host it names says. When
//!   that is a SOCKS5 proxy, sysd is the HTTP proxy the app talks to and has
//!   the other one connect ([`tunnel`]), by the host's name (ADR 0289).
//! - [`Upstream::Direct`]: sysd is the proxy (`CONNECT`, and `http` requests
//!   with an absolute address) and connects through the chosen adapter, and
//!   through Windows' proxy unless the user wants none. It reaches nothing on
//!   this PC, and the local network only for an app that may (ADR 0247);
//!   Windows' proxy is not asked for them either.
//!
//! sysd's own downloads for the app take the same way ([`bridge`]).

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use andruna_lx::inet::local;

use crate::app_network::{Kind, Own, Route};
use crate::proxy::win;
use crate::{info, warn};

pub mod tunnel;

/// Where an app finds its own way out.
pub const OWN: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(127, 83, 0, 1), 3128);

/// Whether an app's connection to `target` is one to [`OWN`], also from an
/// IPv6 socket, as Java's are.
pub fn is_way(target: &str) -> bool {
    target.parse::<SocketAddr>().is_ok_and(|a| {
        a.port() == OWN.port() && a.ip().to_canonical() == std::net::IpAddr::V4(*OWN.ip())
    })
}

/// The longest head of a request (as common proxies allow).
const MAX_HEAD: usize = 64 * 1024;
/// How long a request's head may take.
const HEAD_TIME: Duration = Duration::from_secs(30);
/// How long the addresses of a host are tried one after another; the last
/// one takes as long as Windows gives it.
const CONNECT_TIME: Duration = Duration::from_secs(20);
/// The most connections of one app at a time.
const MAX_OPEN: usize = 256;

const ECONNREFUSED: i32 = 111;
const ENETUNREACH: i32 = 101;
const ETIMEDOUT: i32 = 110;
const EHOSTUNREACH: i32 = 113;
const EMFILE: i32 = 24;
const EIO: i32 = 5;

#[derive(Clone, Debug)]
pub enum Upstream {
    Proxy(Own),
    Direct {
        /// Whether Windows' proxy is used when there is one.
        windows_proxy: bool,
    },
}

/// How an app's connection goes on.
#[derive(Clone)]
pub struct Way {
    pub upstream: Upstream,
    pub route: Route,
    /// Whether the app may use the local network.
    pub local_network: bool,
    /// Whether it may lead to this PC itself: a download's, which sysd makes
    /// as before the app had a way of its own.
    pub this_pc: bool,
    /// The app's open connections.
    pub open: Arc<AtomicUsize>,
}

impl Way {
    /// Whether the names of hosts go to the user's proxy and nowhere else.
    pub fn names_there(&self) -> bool {
        matches!(&self.upstream, Upstream::Proxy(p) if p.all || p.kind == Kind::Socks5)
    }
}

struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn take(open: &Arc<AtomicUsize>) -> Option<Counted> {
        let c = Counted(open.clone());
        (open.fetch_add(1, Ordering::SeqCst) < MAX_OPEN).then_some(c)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Opens a connection along `way` for process `pid`: the app's end, as
/// [`win::connect_and_duplicate`] gives it.
pub fn open(pid: u32, family: i32, way: Way) -> Result<Vec<u8>, i32> {
    let count = Counted::take(&way.open).ok_or(EMFILE)?;
    if way.route == Route::Gone {
        return Err(ENETUNREACH);
    }
    let upstream = match &way.upstream {
        Upstream::Proxy(p) => Some(connect(&p.host, p.port, way.route, |_| true)?),
        Upstream::Direct { .. } => None,
    };
    let (info, app) = pair(pid, family)?;
    std::thread::Builder::new()
        .name("app-proxy".into())
        .spawn(move || {
            let _count = count;
            if let Err(e) = serve(app, upstream, &way, false) {
                info!("app_proxy_ended", pid = pid, reason = e);
            }
        })
        .map_err(|_| EIO)?;
    Ok(info)
}

/// Opens a connection of process `pid` to `host` through the user's proxy
/// (ADR 0289): the app's end, once the proxy has the other one. The app
/// hears of a proxy that refuses, or is not there, as of the host itself.
pub fn open_through(
    pid: u32,
    family: i32,
    way: Way,
    host: &str,
    port: u16,
) -> Result<Vec<u8>, i32> {
    let count = Counted::take(&way.open).ok_or(EMFILE)?;
    // Only for an app whose user chose it; never a direct connection.
    let Upstream::Proxy(own) = &way.upstream else {
        return Err(ECONNREFUSED);
    };
    let target = tunnel::Target::new(host, port).ok_or(EHOSTUNREACH)?;
    if !target.allowed(way.local_network, false) {
        return Err(ECONNREFUSED);
    }
    let up = connect(&own.host, own.port, way.route, |_| true)?;
    tunnel::open(&up, own, &target).map_err(|e| {
        info!("app_proxy_refused", pid = pid, reason = e.word());
        e.errno()
    })?;
    let (info, app) = pair(pid, family)?;
    std::thread::Builder::new()
        .name("app-proxy".into())
        .spawn(move || {
            let _count = count;
            if let Err(e) = relay(app, up) {
                info!("app_proxy_ended", pid = pid, reason = e);
            }
        })
        .map_err(|_| EIO)?;
    Ok(info)
}

/// A way out for WinHTTP in this process, at an address of its own until it
/// is dropped. Connections of other processes are refused.
pub struct Bridge {
    pub at: SocketAddrV4,
    ended: Arc<AtomicBool>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        // Wakes the accept; what is connected goes on.
        let _ = TcpStream::connect(self.at);
    }
}

pub fn bridge(way: Way) -> io::Result<Bridge> {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let at = SocketAddrV4::new(Ipv4Addr::LOCALHOST, l.local_addr()?.port());
    let ended = Arc::new(AtomicBool::new(false));
    let stop = ended.clone();
    std::thread::Builder::new()
        .name("app-proxy-bridge".into())
        .spawn(move || {
            while let Ok((s, peer)) = l.accept() {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let own = matches!(peer, SocketAddr::V4(p) if win::own_connection(p, at));
                let Some(count) = Counted::take(&way.open).filter(|_| own) else {
                    warn!("app_proxy_stranger", port = peer.port());
                    continue;
                };
                let way = way.clone();
                let started =
                    std::thread::Builder::new()
                        .name("app-proxy".into())
                        .spawn(move || {
                            let _count = count;
                            let upstream = match &way.upstream {
                                Upstream::Proxy(p) => {
                                    match connect(&p.host, p.port, way.route, |_| true) {
                                        Ok(up) => Some(up),
                                        Err(e) => {
                                            info!("app_proxy_failed", errno = e);
                                            return;
                                        }
                                    }
                                }
                                Upstream::Direct { .. } => None,
                            };
                            if let Err(e) = serve(s, upstream, &way, true) {
                                info!("app_proxy_ended", reason = e);
                            }
                        });
                if let Err(e) = started {
                    warn!("app_proxy_failed", error = e);
                }
            }
        })?;
    Ok(Bridge { at, ended })
}

/// Two connected ends: the app's, duplicated into its process, and sysd's.
fn pair(pid: u32, family: i32) -> Result<(Vec<u8>, TcpStream), i32> {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| EIO)?;
    let at = l.local_addr().map_err(|_| EIO)?;
    let (info, from) = win::connect_and_duplicate(pid, family, at, None)?;
    // Another program could connect to the port meanwhile: only the one
    // made here counts.
    for _ in 0..16 {
        let (s, peer) = l.accept().map_err(|_| EIO)?;
        if peer.port() == from.port() && peer.ip().to_canonical() == from.ip().to_canonical() {
            return Ok((info, s));
        }
        warn!("app_proxy_stranger", port = peer.port());
    }
    Err(EIO)
}

/// The addresses of `host` now.
pub(crate) fn addresses(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    use std::net::ToSocketAddrs;
    #[cfg(test)]
    if let Some(l) = test_names::next(host) {
        return match l {
            l if l.is_empty() => Err(io::ErrorKind::NotFound.into()),
            l => Ok(l.into_iter().map(|a| SocketAddr::new(a, port)).collect()),
        };
    }
    Ok((host, port).to_socket_addrs()?.collect())
}

/// Names whose addresses a test decides, lookup by lookup.
#[cfg(test)]
pub(crate) mod test_names {
    use std::collections::{HashMap, VecDeque};
    use std::net::IpAddr;
    use std::sync::Mutex;

    type Answers = VecDeque<Vec<IpAddr>>;
    static NAMES: Mutex<Option<HashMap<String, Answers>>> = Mutex::new(None);

    /// The answers to the next lookups of `host`; an empty one fails.
    pub fn set(host: &str, answers: &[&[&str]]) {
        let answers = answers
            .iter()
            .map(|l| l.iter().map(|a| a.parse().unwrap()).collect())
            .collect();
        let mut n = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        n.get_or_insert_default().insert(host.into(), answers);
    }

    /// How many answers of `host` were not asked for.
    pub fn left(host: &str) -> usize {
        let n = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        n.as_ref().and_then(|n| n.get(host)).map_or(0, |l| l.len())
    }

    pub fn next(host: &str) -> Option<Vec<IpAddr>> {
        let mut n = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        let l = n.as_mut()?.get_mut(host)?;
        Some(l.pop_front().unwrap_or_default())
    }
}

/// Connects to `host` through `route`, to the first address that `may` be
/// reached and answers.
fn connect(
    host: &str,
    port: u16,
    route: Route,
    may: impl Fn(&SocketAddr) -> bool,
) -> Result<TcpStream, i32> {
    let index = match route {
        Route::Auto => None,
        Route::Adapter(i) => Some(i),
        Route::Gone => return Err(ENETUNREACH),
    };
    let found = addresses(host, port).map_err(|_| EHOSTUNREACH)?;
    let mut last = EHOSTUNREACH;
    let end = Instant::now() + CONNECT_TIME;
    for a in found {
        if Instant::now() > end {
            break;
        }
        if !may(&a) {
            last = ECONNREFUSED;
            continue;
        }
        match win::connect(a, index) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Whether a request of an app may go to `a`: to this PC only along a way
/// that leads there, and to the local network only with its permission.
fn reachable(a: &SocketAddr, local_network: bool, this_pc: bool) -> bool {
    let ip = a.ip().to_canonical();
    let a = SocketAddr::new(ip, a.port());
    if ip.is_multicast() {
        return false;
    }
    if local::is_own(ip) {
        return this_pc;
    }
    local_network || !local::is_local(&a)
}

/// Serves one connection. For sysd's own (`bridged`) a connection that could
/// not be made is one that ends, not an answer that a site could give.
fn serve(
    mut app: TcpStream,
    upstream: Option<TcpStream>,
    way: &Way,
    bridged: bool,
) -> io::Result<()> {
    let Some((head, rest)) = read_head(&mut app)? else {
        return Ok(());
    };
    let Some(head) = Head::parse(&head) else {
        return refuse(&mut app, "400 Bad Request");
    };
    if let Upstream::Proxy(own) = &way.upstream {
        let up = upstream.ok_or(io::ErrorKind::NotConnected)?;
        return match own.kind {
            Kind::Socks5 => through(app, up, own, way, (head, rest), bridged),
            Kind::Http => pass_on(app, up, own, way, (head, rest), bridged),
        };
    }
    let windows_proxy = |url: &str| crate::proxy::first_proxy(&crate::proxy::resolve(url));
    straight(app, way, (head, rest), bridged, windows_proxy)
}

/// Answers the request `head` with a connection of sysd's own, or through
/// the proxy that Windows has for its address (`windows_proxy`).
fn straight(
    mut app: TcpStream,
    way: &Way,
    (mut head, rest): (Head, Vec<u8>),
    bridged: bool,
    windows_proxy: impl Fn(&str) -> Option<(String, u16)>,
) -> io::Result<()> {
    let Some((host, port, path)) = head.target() else {
        return refuse(&mut app, "400 Bad Request");
    };
    // Windows' proxy, for an app that only chose its adapter.
    let shown = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let scheme = if path.is_none() { "https" } else { "http" };
    let via = match way.upstream {
        Upstream::Direct {
            windows_proxy: true,
        } => windows_proxy(&format!("{scheme}://{shown}:{port}/")),
        _ => None,
    };
    let connected = match &via {
        Some((h, p)) => connect(h, *p, way.route, |_| true),
        None => connect(&host, port, way.route, |a| {
            reachable(a, way.local_network, way.this_pc)
        }),
    };
    let mut up = match connected {
        Ok(up) => up,
        Err(e) => {
            info!("app_way_out_failed", errno = e);
            if bridged {
                return Ok(());
            }
            return refuse(&mut app, "502 Bad Gateway");
        }
    };
    // That proxy may run on this PC, and reach what the app may not: every
    // request is looked at. A login it asks for is the app's to give.
    if let Some((host, port)) = via {
        let proxy = Own {
            kind: Kind::Http,
            all: false,
            host,
            port,
            login: None,
        };
        return pass_on(app, up, &proxy, way, (head, rest), bridged);
    }
    match path {
        None => app.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?,
        Some(path) => {
            head.close_after();
            head.target = path;
            up.write_all(&head.bytes())?;
        }
    }
    up.write_all(&rest)?;
    relay(app, up)
}

/// Where the request `head` leads and its path, when the app may be led
/// there; `None` when it was refused.
fn led(
    app: &mut TcpStream,
    way: &Way,
    head: &Head,
    bridged: bool,
) -> io::Result<Option<(tunnel::Target, Option<String>)>> {
    let read = head
        .target()
        .and_then(|(host, port, path)| Some((tunnel::Target::new(&host, port)?, path)));
    let Some((target, path)) = read else {
        refuse(app, "400 Bad Request")?;
        return Ok(None);
    };
    if target.allowed(way.local_network, way.this_pc) {
        return Ok(Some((target, path)));
    }
    info!("app_proxy_refused", reason = "not-allowed");
    if !bridged {
        refuse(app, "502 Bad Gateway")?;
    }
    Ok(None)
}

/// Answers the request `head` through the SOCKS5 proxy `own` at `up`.
fn through(
    mut app: TcpStream,
    mut up: TcpStream,
    own: &Own,
    way: &Way,
    (mut head, rest): (Head, Vec<u8>),
    bridged: bool,
) -> io::Result<()> {
    let Some((target, path)) = led(&mut app, way, &head, bridged)? else {
        return Ok(());
    };
    if let Err(e) = tunnel::open(&up, own, &target) {
        info!("app_proxy_refused", reason = e.word());
        if bridged {
            return Ok(());
        }
        // Not 407: the login is not the app's to give.
        return refuse(&mut app, "502 Bad Gateway");
    }
    match path {
        None => app.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?,
        Some(path) => {
            head.close_after();
            head.target = path;
            up.write_all(&head.bytes())?;
        }
    }
    up.write_all(&rest)?;
    relay(app, up)
}

/// Passes the app's requests on to the HTTP proxy `own` at `up`, with the
/// user's login when there is one. No request goes there unseen: a plain one
/// ends the connection, and after a `CONNECT` or a change of protocol what
/// the app sends goes on only once the proxy said yes.
fn pass_on(
    mut app: TcpStream,
    mut up: TcpStream,
    own: &Own,
    way: &Way,
    (mut head, mut rest): (Head, Vec<u8>),
    bridged: bool,
) -> io::Result<()> {
    loop {
        if led(&mut app, way, &head, bridged)?.is_none() {
            return Ok(());
        }
        let login = match &own.login {
            // It would send the login back to the app.
            Some(_) if head.method == "TRACE" => {
                return refuse(&mut app, "405 Method Not Allowed");
            }
            Some((u, p)) => Some(format!("Basic {}", base64(format!("{u}:{p}").as_bytes()))),
            // The app may know one the user did not give.
            None => head.get("Proxy-Authorization").map(str::to_string),
        };
        let tunnel = head.method == "CONNECT";
        // Another protocol than WebSocket is only an offer, which a proxy
        // need not pass on.
        let other = |(n, v): &(String, String)| {
            n.eq_ignore_ascii_case("Upgrade") && !v.eq_ignore_ascii_case("websocket")
        };
        if head.headers.iter().any(other) {
            head.set("Upgrade", None);
        }
        let upgrade = !tunnel && head.get("Upgrade").is_some();
        head.close_after();
        head.set("Proxy-Authorization", login.as_deref());
        up.write_all(&head.bytes())?;
        if !tunnel && !upgrade {
            up.write_all(&rest)?;
            return relay(app, up);
        }
        let Some((answer, more)) = read_head_after(&mut up, Vec::new(), tunnel::ANSWER_TIME)?
        else {
            return Ok(());
        };
        let Some(status) = tunnel::status(&answer) else {
            info!("app_proxy_refused", reason = "not-such-a-proxy");
            if bridged {
                return Ok(());
            }
            return refuse(&mut app, "502 Bad Gateway");
        };
        if (tunnel && (200..300).contains(&status)) || (upgrade && status == 101) {
            app.write_all(&answer)?;
            app.write_all(&more)?;
            up.write_all(&rest)?;
            return relay(app, up);
        }
        // Refused, for example until the app gives a login: its next request
        // on this connection is looked at like the first.
        let Some(left) = body_left(&answer, more.len()).filter(|_| tunnel) else {
            return last_answer(app, up, answer, &more);
        };
        app.write_all(&answer)?;
        app.write_all(&more)?;
        up.set_read_timeout(Some(HEAD_TIME))?;
        if io::copy(&mut (&up).take(left), &mut app)? != left {
            return Ok(());
        }
        let Some((next, after)) = read_head_after(&mut app, rest, HEAD_TIME)? else {
            return Ok(());
        };
        let Some(next) = Head::parse(&next) else {
            return refuse(&mut app, "400 Bad Request");
        };
        (head, rest) = (next, after);
    }
}

/// How much of the body of `answer` is still to come when `got` of it is
/// here; `None` when only the end of the connection ends it.
fn body_left(answer: &[u8], got: usize) -> Option<u64> {
    let text = std::str::from_utf8(answer).ok()?;
    let named = |name: &str| {
        text.split("\r\n")
            .filter_map(|l| l.split_once(':'))
            .filter(|(n, _)| n.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
            .collect::<Vec<_>>()
    };
    let closes = |name| named(name).iter().any(|v| v.eq_ignore_ascii_case("close"));
    if !named("Transfer-Encoding").is_empty() || closes("Connection") || closes("Proxy-Connection")
    {
        return None;
    }
    match named("Content-Length")[..] {
        [n] => n.parse::<u64>().ok()?.checked_sub(got as u64),
        _ => None,
    }
}

/// Gives the app an answer after which nothing it says is passed on.
fn last_answer(
    mut app: TcpStream,
    up: TcpStream,
    mut answer: Vec<u8>,
    more: &[u8],
) -> io::Result<()> {
    answer.truncate(answer.len() - 2);
    answer.extend_from_slice(b"Connection: close\r\n\r\n");
    app.write_all(&answer)?;
    app.write_all(more)?;
    up.shutdown(Shutdown::Write)?;
    up.set_read_timeout(Some(HEAD_TIME))?;
    io::copy(&mut &up, &mut app).map(drop)
}

fn refuse(app: &mut TcpStream, status: &str) -> io::Result<()> {
    app.write_all(
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
    )
}

/// The request's head up to its empty line, and what came after it; `None`
/// when the app closed without one.
fn read_head(s: &mut TcpStream) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    read_head_after(s, Vec::new(), HEAD_TIME)
}

/// [`read_head`], when `got` of it was read before, within `time`.
fn read_head_after(
    s: &mut TcpStream,
    mut got: Vec<u8>,
    time: Duration,
) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let end = Instant::now() + time;
    let mut buf = [0u8; 8192];
    loop {
        if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = got.split_off(i + 4);
            s.set_read_timeout(None)?;
            return Ok(Some((got, rest)));
        }
        let left = end.saturating_duration_since(Instant::now());
        if got.len() > MAX_HEAD || left.is_zero() {
            return Err(io::Error::other("no request"));
        }
        s.set_read_timeout(Some(left))?;
        match s.read(&mut buf)? {
            0 => return Ok(None),
            n => got.extend_from_slice(&buf[..n]),
        }
    }
}

/// A request's head.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Head {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
}

impl Head {
    /// `None` for anything but a plain request: no folded lines, no control
    /// characters.
    fn parse(b: &[u8]) -> Option<Head> {
        let text = std::str::from_utf8(b).ok()?.strip_suffix("\r\n\r\n")?;
        let mut lines = text.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, target, version) = (first.next()?, first.next()?, first.next()?);
        if first.next().is_some()
            || method.is_empty()
            || !method.bytes().all(|b| b.is_ascii_uppercase())
            || target.is_empty()
            || !target.bytes().all(|b| b.is_ascii_graphic())
            || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        {
            return None;
        }
        let mut headers = Vec::new();
        for l in lines {
            let (name, value) = l.split_once(':')?;
            if name.is_empty()
                || !name.bytes().all(|b| b.is_ascii_graphic())
                || value.chars().any(|c| c.is_control() && c != '\t')
            {
                return None;
            }
            headers.push((name.to_string(), value.trim().to_string()));
        }
        Some(Head {
            method: method.into(),
            target: target.into(),
            version: version.into(),
            headers,
        })
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Replaces every header `name`; `None` removes them.
    fn set(&mut self, name: &str, value: Option<&str>) {
        self.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        if let Some(v) = value {
            self.headers.push((name.into(), v.into()));
        }
    }

    /// Only this request is looked at, so the connection ends with it. A
    /// tunnel, and a request that asks for another protocol, is one already.
    fn close_after(&mut self) {
        self.set("Proxy-Authorization", None);
        if self.method == "CONNECT" || self.get("Upgrade").is_some() {
            return;
        }
        self.set("Proxy-Connection", None);
        self.set("Keep-Alive", None);
        self.set("Connection", Some("close"));
    }

    fn bytes(&self) -> Vec<u8> {
        let mut s = format!("{} {} {}\r\n", self.method, self.target, self.version);
        for (n, v) in &self.headers {
            s.push_str(&format!("{n}: {v}\r\n"));
        }
        s.push_str("\r\n");
        s.into_bytes()
    }

    /// Host, port and, for a request that is no tunnel, the path.
    fn target(&self) -> Option<(String, u16, Option<String>)> {
        let split = |a: &str, default: Option<u16>| {
            let (host, port) = match a.strip_prefix('[') {
                Some(r) => {
                    let (h, p) = r.split_once(']')?;
                    (h, p.strip_prefix(':').or(p.is_empty().then_some(""))?)
                }
                None => a.split_once(':').unwrap_or((a, "")),
            };
            let port = match port {
                "" => default?,
                p => p.parse().ok().filter(|p| *p != 0)?,
            };
            (!host.is_empty() && !host.contains(['@', '/'])).then(|| (host.to_string(), port))
        };
        if self.method == "CONNECT" {
            let (h, p) = split(&self.target, None)?;
            return Some((h, p, None));
        }
        let scheme = self.target.get(..7)?;
        if !scheme.eq_ignore_ascii_case("http://") {
            return None;
        }
        let rest = &self.target[7..];
        let at = rest.find(['/', '?']).unwrap_or(rest.len());
        let (h, p) = split(&rest[..at], Some(80))?;
        let path = match &rest[at..] {
            s if s.starts_with('/') => s.to_string(),
            s => format!("/{s}"),
        };
        Some((h, p, Some(path)))
    }
}

/// Passes both directions on until each has ended.
fn relay(app: TcpStream, up: TcpStream) -> io::Result<()> {
    app.set_read_timeout(None)?;
    let (app2, up2) = (app.try_clone()?, up.try_clone()?);
    let state = Arc::new(Passing::default());
    let s2 = state.clone();
    // Nothing is sent: its end closes the channel.
    let (alive, ended) = std::sync::mpsc::channel::<()>();
    let back = std::thread::Builder::new()
        .name("app-proxy-back".into())
        .spawn(move || {
            let _alive = alive;
            pass(&up2, &app2, &s2)
        })?;
    pass(&app, &up, &state);
    // The app ended its half, or closed its socket, which looks the same: a
    // server that then neither sends nor closes is not waited for.
    let mut seen = state.moved.load(Ordering::Relaxed);
    while ended.recv_timeout(HALF_CLOSED) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
        let now = state.moved.load(Ordering::Relaxed);
        if now == seen {
            state.break_off(&app, &up);
        }
        seen = now;
    }
    let _ = back.join();
    Ok(())
}

/// How long a connection whose app side ended may be silent.
#[cfg(not(test))]
const HALF_CLOSED: Duration = Duration::from_secs(300);
#[cfg(test)]
const HALF_CLOSED: Duration = Duration::from_millis(400);

/// What the two directions of a connection know of each other.
#[derive(Default)]
struct Passing {
    broken: std::sync::atomic::AtomicBool,
    /// Counts what was passed on.
    moved: AtomicUsize,
}

impl Passing {
    /// Broken on one side: both ends go, and neither for one that came to
    /// its end. The flag first, then no further read, then the end of one
    /// that waits.
    fn break_off(&self, a: &TcpStream, b: &TcpStream) {
        self.broken.store(true, Ordering::SeqCst);
        for s in [a, b] {
            win::reset_on_close(s);
            let _ = s.shutdown(Shutdown::Read);
            win::cancel_waits(s);
        }
    }
}

fn pass(mut from: &TcpStream, mut to: &TcpStream, state: &Passing) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => {
                if !state.broken.load(Ordering::SeqCst) {
                    let _ = to.shutdown(Shutdown::Write);
                }
                return;
            }
            Ok(n) if to.write_all(&buf[..n]).is_ok() => {
                state.moved.fetch_add(1, Ordering::Relaxed);
            }
            _ => return state.break_off(from, to),
        }
    }
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let v = u32::from(c[0]) << 16
            | u32::from(*c.get(1).unwrap_or(&0)) << 8
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(v >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const AF_INET: i32 = 2;
    const AF_INET6: i32 = 10;
    const DIRECT: Upstream = Upstream::Direct {
        windows_proxy: false,
    };

    fn way(upstream: Upstream) -> Way {
        Way {
            upstream,
            route: Route::Auto,
            local_network: false,
            this_pc: false,
            open: Arc::default(),
        }
    }

    /// The app's end as a stream of this process.
    fn stream(info: &[u8]) -> TcpStream {
        andruna_lx::inet::stream_of(info).expect("adopt")
    }

    /// A proxy that says what it was asked and answers `reply`, then echoes.
    fn proxy(reply: &'static str) -> (Own, mpsc::Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let (head, rest) = read_head(&mut s).unwrap().unwrap();
                    tx.send(String::from_utf8(head).unwrap()).unwrap();
                    s.write_all(reply.as_bytes()).unwrap();
                    s.write_all(&rest).unwrap();
                    let _ = io::copy(&mut s.try_clone().unwrap(), &mut s);
                });
            }
        });
        let own = Own {
            kind: Kind::Http,
            all: false,
            host: "127.0.0.1".into(),
            port,
            login: None,
        };
        (own, rx)
    }

    fn talk(mut s: TcpStream, request: &str) -> String {
        s.write_all(request.as_bytes()).unwrap();
        s.shutdown(Shutdown::Write).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn the_login_is_sysds_word_and_the_app_s_is_not_passed_on() {
        let (mut own, heads) = proxy("HTTP/1.1 200 OK\r\n\r\n");
        own.login = Some(("Aladdin".into(), "open sesame".into()));
        for family in [AF_INET, AF_INET6] {
            let info = open(
                std::process::id(),
                family,
                way(Upstream::Proxy(own.clone())),
            )
            .unwrap();
            let answer = talk(
                stream(&info),
                "CONNECT a.example:443 HTTP/1.1\r\nHost: a.example:443\r\n\
                 proxy-authorization: Basic app\r\n\r\ntunnel",
            );
            assert_eq!(answer, "HTTP/1.1 200 OK\r\n\r\ntunnel");
            assert_eq!(
                heads.recv().unwrap(),
                "CONNECT a.example:443 HTTP/1.1\r\nHost: a.example:443\r\n\
                 Proxy-Authorization: Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==\r\n\r\n"
            );
        }
        // Several at once, and a plain request, which ends the connection.
        let pid = std::process::id();
        let ts: Vec<_> = (0..8)
            .map(|i| {
                let w = way(Upstream::Proxy(own.clone()));
                std::thread::spawn(move || {
                    let s = stream(&open(pid, AF_INET, w).unwrap());
                    talk(
                        s,
                        &format!(
                            "GET http://a.example/{i} HTTP/1.1\r\nConnection: keep-alive\r\n\r\n"
                        ),
                    )
                })
            })
            .collect();
        for t in ts {
            assert_eq!(t.join().unwrap(), "HTTP/1.1 200 OK\r\n\r\n");
        }
        for _ in 0..8 {
            let h = heads.recv().unwrap();
            assert!(
                h.contains("\r\nConnection: close\r\nProxy-Authorization: Basic "),
                "{h}"
            );
            assert!(!h.contains("keep-alive"));
        }
        // What would come back to the app, and what is no request, get no login.
        let s = stream(&open(pid, AF_INET, way(Upstream::Proxy(own.clone()))).unwrap());
        assert!(talk(s, "TRACE http://a.example/ HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 405 "));
        let s = stream(&open(pid, AF_INET, way(Upstream::Proxy(own))).unwrap());
        assert!(talk(s, "hello\r\n\r\n").starts_with("HTTP/1.1 400 "));
        assert!(heads.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn windows_proxy_is_not_asked_for_this_pc_or_the_home_network() {
        let (own, heads) = proxy("HTTP/1.1 200 OK\r\n\r\n");
        let ask = |target: &str, local_network: bool, this_pc: bool, bridged: bool| {
            let mut w = way(Upstream::Direct {
                windows_proxy: true,
            });
            (w.local_network, w.this_pc) = (local_network, this_pc);
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let app = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let end = l.accept().unwrap().0;
            let at = (own.host.clone(), own.port);
            let request = format!("CONNECT {target} HTTP/1.1\r\nHost: x\r\n\r\n");
            let head = Head::parse(request.as_bytes()).unwrap();
            let t = std::thread::spawn(move || {
                straight(end, &w, (head, Vec::new()), bridged, |_| Some(at.clone()))
            });
            let answer = talk(app, "");
            t.join().unwrap().unwrap();
            answer
        };
        let passed = "HTTP/1.1 200 OK\r\n\r\n";
        for (target, local_network, this_pc) in [
            ("site.example:443", false, false),
            ("192.168.77.1:80", true, false),
            ("printer.local:80", true, false),
            // A download's way, which leads to this PC as before.
            ("127.0.0.1:80", false, true),
            ("localhost:80", false, true),
        ] {
            assert_eq!(
                ask(target, local_network, this_pc, false),
                passed,
                "{target}"
            );
            assert!(
                heads
                    .recv()
                    .unwrap()
                    .starts_with(&format!("CONNECT {target} "))
            );
        }
        let pc = format!("{}:80", std::env::var("COMPUTERNAME").unwrap());
        for (target, local_network, this_pc) in [
            ("127.0.0.1:80", true, false),
            ("[::1]:80", true, false),
            ("localhost:80", true, false),
            (pc.as_str(), true, false),
            ("192.168.77.1:80", false, false),
            ("printer.local:80", false, false),
            ("192.168.77.1:80", false, true),
        ] {
            let answer = ask(target, local_network, this_pc, false);
            assert!(answer.starts_with("HTTP/1.1 502 "), "{target}: {answer}");
            assert_eq!(ask(target, local_network, this_pc, true), "", "{target}");
        }
        assert!(heads.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn a_later_request_to_windows_proxy_is_looked_at_too() {
        let (own, asked) = keeping_proxy();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut app = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let end = l.accept().unwrap().0;
        std::thread::spawn(move || {
            let (head, rest) = read_head(&mut end.try_clone().unwrap()).unwrap().unwrap();
            let head = Head::parse(&head).unwrap();
            let w = way(Upstream::Direct {
                windows_proxy: true,
            });
            let _ = straight(end, &w, (head, rest), false, |_| {
                Some((own.host.clone(), own.port))
            });
        });
        app.write_all(
            b"GET http://a.example/ HTTP/1.1\r\nHost: a.example\r\n\r\n\
              GET http://localhost/ HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .unwrap();
        let first = asked.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(first.starts_with("GET http://a.example/ "), "{first}");
        if let Ok(next) = asked.recv_timeout(Duration::from_millis(500)) {
            panic!("the proxy was asked for {next}");
        }
    }

    /// A SOCKS5 proxy with a login: tells where it was asked to connect, and
    /// is itself the server there, which says `tag`, then an echo.
    fn socks(tag: &'static str) -> (Own, mpsc::Receiver<(String, u16)>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let tx = tx.clone();
                std::thread::spawn(move || -> io::Result<()> {
                    let next = |n: usize, s: &mut TcpStream| {
                        let mut b = vec![0u8; n];
                        s.read_exact(&mut b).map(|()| b)
                    };
                    let n = next(2, &mut s)?[1];
                    assert!(next(n.into(), &mut s)?.contains(&2));
                    s.write_all(&[5, 2])?;
                    let n = next(2, &mut s)?[1];
                    let user = next(n.into(), &mut s)?;
                    let n = next(1, &mut s)?[0];
                    let known = (user, next(n.into(), &mut s)?) == (b"me".into(), b"s3cret".into());
                    s.write_all(&[1, u8::from(!known)])?;
                    if !known {
                        return Ok(());
                    }
                    let head = next(5, &mut s)?;
                    assert_eq!(head[..4], [5, 1, 0, 3], "by name");
                    let name = String::from_utf8(next(head[4].into(), &mut s)?).unwrap();
                    let port = next(2, &mut s)?;
                    tx.send((name, u16::from_be_bytes([port[0], port[1]])))
                        .unwrap();
                    s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
                    s.write_all(tag.as_bytes())?;
                    io::copy(&mut s.try_clone()?, &mut s)?;
                    s.shutdown(Shutdown::Write)
                });
            }
        });
        let own = Own {
            kind: Kind::Socks5,
            all: false,
            host: "127.0.0.1".into(),
            port,
            login: Some(("me".into(), "s3cret".into())),
        };
        (own, rx)
    }

    #[test]
    fn a_socks5_proxy_is_an_http_proxy_to_the_app_and_gets_the_names() {
        let (own, asked) = socks("");
        let (other, asked_other) = socks("other ");
        let pid = std::process::id();
        let connected = "HTTP/1.1 200 Connection established\r\n\r\n";
        for family in [AF_INET, AF_INET6] {
            let info = open(pid, family, way(Upstream::Proxy(own.clone()))).unwrap();
            let request = "CONNECT Site.invalid:443 HTTP/1.1\r\nHost: x\r\n\r\ntunnel";
            assert_eq!(talk(stream(&info), request), format!("{connected}tunnel"));
            assert_eq!(asked.recv().unwrap(), ("site.invalid".into(), 443));
        }
        // Many at once, of two apps with a proxy each: none has the other's.
        let ts: Vec<_> = (0..32)
            .map(|i| {
                let (mine, tag) = match i % 2 {
                    0 => (own.clone(), ""),
                    _ => (other.clone(), "other "),
                };
                std::thread::spawn(move || {
                    let s = stream(&open(pid, AF_INET, way(Upstream::Proxy(mine))).unwrap());
                    let body = "x".repeat(i * 10_000);
                    let request = format!(
                        "POST http://site{i}.invalid/p?q HTTP/1.1\r\nHost: x\r\n\r\n{body}"
                    );
                    let want = format!(
                        "{tag}POST /p?q HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n{body}"
                    );
                    assert!(talk(s, &request) == want, "{i}");
                })
            })
            .collect();
        for t in ts {
            t.join().unwrap();
        }
        assert_eq!(asked.try_iter().filter(|a| a.1 == 80).count(), 16);
        assert_eq!(asked_other.try_iter().count(), 16);

        // Where no app may go, and a login that is not the proxy's.
        let get = |own: &Own, request: &str| {
            let s = stream(&open(pid, AF_INET, way(Upstream::Proxy(own.clone()))).unwrap());
            talk(s, request)
        };
        for host in ["127.0.0.1", "localhost", "[::1]", "10.255.255.1", "127.1"] {
            let a = get(&own, &format!("CONNECT {host}:80 HTTP/1.1\r\n\r\n"));
            assert!(
                a.starts_with("HTTP/1.1 502 ") || a.starts_with("HTTP/1.1 400 "),
                "{a}"
            );
        }
        let mut wrong = own.clone();
        wrong.login = Some(("me".into(), "wrong".into()));
        let a = get(&wrong, "CONNECT site.invalid:443 HTTP/1.1\r\n\r\n");
        assert_eq!(
            a,
            "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        assert!(asked.try_iter().next().is_none());
    }

    /// Connections apps open themselves (ADR 0289): two apps with a proxy
    /// each, many at once, and every way that leads nowhere.
    #[test]
    fn connections_go_through_the_proxy_of_their_app_or_nowhere() {
        let pid = std::process::id();
        let apps = [socks("one "), socks("two ")];
        let ways: Vec<Way> = apps
            .iter()
            .map(|(o, _)| way(Upstream::Proxy(o.clone())))
            .collect();
        let ts: Vec<_> = (0..40)
            .map(|i| {
                let w = ways[i % 2].clone();
                std::thread::spawn(move || {
                    let family = if i % 4 < 2 { AF_INET } else { AF_INET6 };
                    let info = open_through(pid, family, w, "site.invalid", 5000).unwrap();
                    let tag = ["one ", "two "][i % 2];
                    assert_eq!(talk(stream(&info), "hi"), format!("{tag}hi"));
                })
            })
            .collect();
        for t in ts {
            t.join().unwrap();
        }
        for (_, asked) in &apps {
            assert_eq!(asked.try_iter().count(), 20);
        }
        let open_to = |w: &Way, host: &str| open_through(pid, AF_INET, w.clone(), host, 80).err();
        let w = &ways[0];
        for host in ["127.0.0.1", "localhost", "::1", "10.255.255.1", "tv.local"] {
            assert_eq!(open_to(w, host), Some(ECONNREFUSED), "{host}");
        }
        assert_eq!(open_to(w, "a b"), Some(EHOSTUNREACH));
        // The choice changed meanwhile: never a direct connection.
        assert_eq!(open_to(&way(DIRECT), "192.0.2.1"), Some(ECONNREFUSED));
        let mut gone = w.clone();
        gone.route = Route::Gone;
        assert_eq!(open_to(&gone, "site.invalid"), Some(ENETUNREACH));
        gone.open.store(MAX_OPEN, Ordering::SeqCst);
        assert_eq!(open_to(&gone, "site.invalid"), Some(EMFILE));
        assert!(apps[0].1.try_iter().next().is_none());
        // One that never answers.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut silent = apps[1].0.clone();
        silent.port = l.local_addr().unwrap().port();
        let t = Instant::now();
        let w = way(Upstream::Proxy(silent));
        assert_eq!(open_to(&w, "site.invalid"), Some(ETIMEDOUT));
        assert!(t.elapsed() < Duration::from_secs(10));
        assert_eq!(w.open.load(Ordering::SeqCst), 0);
    }

    /// A server that says nothing after the app closed its socket keeps
    /// nothing; one that is slow to answer a half-closed one is waited for.
    #[test]
    fn a_connection_the_app_left_ends() {
        for (sends, clean) in [(0, false), (5, true)] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let up = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let (mut server, _) = l.accept().unwrap();
            let mut app = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let (sysd, _) = l.accept().unwrap();
            let t = std::thread::spawn(move || relay(sysd, up).unwrap());
            app.write_all(b"ask").unwrap();
            app.shutdown(Shutdown::Write).unwrap();
            let mut got = Vec::new();
            server.read_to_end(&mut got).unwrap();
            assert_eq!(got, b"ask");
            for _ in 0..sends {
                std::thread::sleep(HALF_CLOSED / 2);
                server.write_all(b"x").unwrap();
            }
            if clean {
                drop(server);
                got.clear();
                app.read_to_end(&mut got).unwrap();
                assert_eq!(got, b"xxxxx");
            } else {
                assert!(app.read(&mut [0; 8]).is_err(), "no clean end");
            }
            // Its threads and sockets are gone too, long before Windows' own
            // limit for such a connection (2 minutes).
            let since = Instant::now();
            t.join().unwrap();
            assert!(since.elapsed() < Duration::from_secs(5));
        }
    }

    /// Windows' resolver is not asked for a host the proxy looks up.
    #[test]
    fn a_name_for_a_socks5_proxy_is_not_looked_up_here() {
        let (own, asked) = socks("");
        test_names::set("only-there.invalid", &[&["127.0.0.1"]]);
        let info = open(std::process::id(), AF_INET, way(Upstream::Proxy(own))).unwrap();
        talk(
            stream(&info),
            "CONNECT only-there.invalid:1 HTTP/1.1\r\n\r\n",
        );
        assert_eq!(asked.recv().unwrap(), ("only-there.invalid".into(), 1));
        assert_eq!(test_names::left("only-there.invalid"), 1);
    }

    #[test]
    fn a_bridge_is_this_process_s_and_ends() {
        let (own, heads) = proxy("");
        let b = bridge(way(Upstream::Proxy(own))).unwrap();
        let s = TcpStream::connect(b.at).unwrap();
        assert_eq!(talk(s, "GET http://a.example/ HTTP/1.1\r\n\r\nx"), "x");
        assert_eq!(
            heads.recv().unwrap(),
            "GET http://a.example/ HTTP/1.1\r\nConnection: close\r\n\r\n"
        );
        // Where it may not lead it ends, without an answer a site could give.
        let s = TcpStream::connect(b.at).unwrap();
        assert_eq!(talk(s, "GET http://127.0.0.1/ HTTP/1.1\r\n\r\n"), "");
        assert!(heads.try_recv().is_err());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(here) = l.local_addr().unwrap() else {
            panic!()
        };
        let c = TcpStream::connect(here).unwrap();
        let SocketAddr::V4(peer) = c.local_addr().unwrap() else {
            panic!()
        };
        assert!(win::own_connection(peer, here));
        assert!(!win::own_connection(peer, b.at));
        let at = b.at;
        drop(b);
        std::thread::sleep(Duration::from_millis(100));
        assert!(TcpStream::connect_timeout(&at.into(), Duration::from_millis(300)).is_err());
    }

    /// The user gave no login: the app's own goes on, and nothing else.
    #[test]
    fn a_proxy_without_a_login_gets_the_app_s_own() {
        let (own, heads) = proxy("");
        let get = |request: &str| {
            let w = way(Upstream::Proxy(own.clone()));
            talk(
                stream(&open(std::process::id(), AF_INET, w).unwrap()),
                request,
            )
        };
        let request = "POST http://a.example/ HTTP/1.1\r\nProxy-Authorization: Basic app\r\n\
                       Connection: keep-alive\r\nUpgrade: h2c\r\n\r\nmore";
        assert_eq!(get(request), "more");
        assert_eq!(
            heads.recv().unwrap(),
            "POST http://a.example/ HTTP/1.1\r\nConnection: close\r\n\
             Proxy-Authorization: Basic app\r\n\r\n"
        );
        assert!(get("GET  odd\r\nX : y\r\n\r\n").starts_with("HTTP/1.1 400 "));
        assert!(heads.try_recv().is_err());
    }

    /// A proxy on this PC would lead an app to this PC and the home network,
    /// also one without a login and with the switch off.
    #[test]
    fn an_http_proxy_is_not_asked_for_this_pc_or_the_home_network() {
        let (plain, heads) = proxy("HTTP/1.1 200 OK\r\n\r\n");
        let mut with_login = plain.clone();
        with_login.login = Some(("me".into(), "s3cret".into()));
        let mut all = plain.clone();
        all.all = true;
        let pc = std::env::var("COMPUTERNAME").unwrap();
        let ask = |own: &Own, local_network: bool, request: &str| {
            let mut w = way(Upstream::Proxy(own.clone()));
            w.local_network = local_network;
            talk(
                stream(&open(std::process::id(), AF_INET, w).unwrap()),
                request,
            )
        };
        for own in [&plain, &with_login, &all] {
            for host in [
                "127.0.0.1",
                "localhost",
                "[::1]",
                "[::ffff:127.0.0.1]",
                "127.1",
                "10.255.255.1",
                "tv.local",
                "198.18.0.7",
                &pc,
            ] {
                for request in [
                    format!("CONNECT {host}:80 HTTP/1.1\r\n\r\n"),
                    format!("GET http://{host}/ HTTP/1.1\r\nHost: a.example\r\n\r\n"),
                ] {
                    let a = ask(own, false, &request);
                    assert!(
                        a.starts_with("HTTP/1.1 502 ") || a.starts_with("HTTP/1.1 400 "),
                        "{request}: {a}"
                    );
                }
            }
            assert!(heads.try_recv().is_err());
            // The home network with its permission, and this PC not even so.
            let home = "CONNECT 10.255.255.1:80 HTTP/1.1\r\n\r\n";
            assert!(ask(own, true, home).starts_with("HTTP/1.1 200 "));
            assert!(heads.recv().unwrap().starts_with("CONNECT 10.255.255.1:80"));
            let here = "CONNECT 127.0.0.1:80 HTTP/1.1\r\n\r\n";
            assert!(ask(own, true, here).starts_with("HTTP/1.1 502 "));
            assert!(heads.try_recv().is_err());
        }
    }

    /// A proxy that keeps its connections, as real ones do: tells of every
    /// request it got on them, and answers a host by its name.
    fn keeping_proxy() -> (Own, mpsc::Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let (mut s, tx) = (s.unwrap(), tx.clone());
                std::thread::spawn(move || -> io::Result<()> {
                    let mut rest = Vec::new();
                    while let Some((head, after)) = read_head_after(&mut s, rest, HEAD_TIME)? {
                        rest = after;
                        let head = String::from_utf8(head).unwrap();
                        tx.send(head.lines().next().unwrap().to_string()).unwrap();
                        let known = head.contains("Basic app");
                        s.write_all(match &head {
                            h if h.contains("chunked.example") => {
                                b"HTTP/1.1 403 No\r\nTransfer-Encoding: chunked\r\n\r\n\
                                  2\r\nno\r\n0\r\n\r\n"
                            }
                            h if h.contains("upgrade.example") => {
                                b"HTTP/1.1 101 Switching\r\nUpgrade: websocket\r\n\r\n"
                            }
                            h if h.starts_with("CONNECT") && !known => {
                                b"HTTP/1.1 407 Who\r\nContent-Length: 4\r\n\r\nwho?".as_slice()
                            }
                            h if h.starts_with("CONNECT") => b"HTTP/1.1 200 Yes\r\n\r\n",
                            _ => b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
                        })?;
                        if (known && head.starts_with("CONNECT"))
                            || head.contains("upgrade.example")
                        {
                            s.write_all(&rest)?;
                            io::copy(&mut s.try_clone()?, &mut s)?;
                            return s.shutdown(Shutdown::Write);
                        }
                        if head.contains("Connection: close") {
                            // What came after it is read, not answered.
                            s.shutdown(Shutdown::Write)?;
                            return io::copy(&mut s, &mut io::sink()).map(drop);
                        }
                    }
                    Ok(())
                });
            }
        });
        let own = Own {
            kind: Kind::Http,
            all: false,
            host: "127.0.0.1".into(),
            port,
            login: None,
        };
        (own, rx)
    }

    #[test]
    fn no_later_request_on_a_kept_connection_goes_unseen() {
        let (own, asked) = keeping_proxy();
        let ask = |request: &str| {
            let w = way(Upstream::Proxy(own.clone()));
            let a = talk(
                stream(&open(std::process::id(), AF_INET, w).unwrap()),
                request,
            );
            (a, asked.try_iter().collect::<Vec<_>>())
        };
        const HERE: &str =
            "CONNECT 127.0.0.1:80 HTTP/1.1\r\nProxy-Authorization: Basic app\r\n\r\n";
        const WHO: &str = "HTTP/1.1 407 Who\r\nContent-Length: 4\r\n\r\nwho?";
        // After a plain request, and after one that offers another protocol.
        for more in ["", "Connection: keep-alive\r\n", "Upgrade: h2c\r\n"] {
            let first = format!("GET http://a.example/ HTTP/1.1\r\n{more}\r\n");
            let (a, asked) = ask(&format!("{first}{HERE}"));
            assert_eq!(
                a, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
                "{more}"
            );
            assert_eq!(asked, ["GET http://a.example/ HTTP/1.1"], "{more}");
        }
        // After a change of protocol that did not happen.
        let upgrade = "Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        let (a, asked) = ask(&format!(
            "GET http://a.example/ HTTP/1.1\r\n{upgrade}{HERE}"
        ));
        assert!(a.ends_with("Connection: close\r\n\r\nok"), "{a}");
        assert_eq!(asked.len(), 1, "{asked:?}");
        // One that did: a tunnel.
        let (a, _) = ask(&format!(
            "GET http://upgrade.example/ HTTP/1.1\r\n{upgrade}hi"
        ));
        assert_eq!(a, "HTTP/1.1 101 Switching\r\nUpgrade: websocket\r\n\r\nhi");
        // After a refused tunnel: the next one is looked at, and goes on
        // when it may, as an app that then gives a login needs.
        let first = "CONNECT a.example:443 HTTP/1.1\r\n\r\n";
        let (a, asked) = ask(&format!("{first}{HERE}"));
        assert!(a.starts_with(&format!("{WHO}HTTP/1.1 502 ")), "{a}");
        assert_eq!(asked, ["CONNECT a.example:443 HTTP/1.1"]);
        let second = HERE.replace("127.0.0.1:80", "a.example:443");
        let (a, asked) = ask(&format!("{first}{second}hi"));
        assert_eq!(a, format!("{WHO}HTTP/1.1 200 Yes\r\n\r\nhi"));
        assert_eq!(asked.len(), 2);
        // One whose answer has no length known here is the last.
        let (a, asked) = ask(&format!(
            "CONNECT chunked.example:443 HTTP/1.1\r\n\r\n{HERE}"
        ));
        assert!(a.contains("Connection: close\r\n\r\n2\r\nno"), "{a}");
        assert_eq!(asked.len(), 1, "{asked:?}");
    }

    #[test]
    fn a_proxy_that_is_not_there_or_an_adapter_that_is_gone_connects_nothing() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let own = Own {
            kind: Kind::Http,
            all: false,
            host: "127.0.0.1".into(),
            port,
            login: None,
        };
        let mut w = way(Upstream::Proxy(own));
        assert_eq!(
            open(std::process::id(), AF_INET, w.clone()),
            Err(ECONNREFUSED)
        );
        w.route = Route::Gone;
        assert_eq!(
            open(std::process::id(), AF_INET, w.clone()),
            Err(ENETUNREACH)
        );
        w.upstream = DIRECT;
        assert_eq!(
            open(std::process::id(), AF_INET, w.clone()),
            Err(ENETUNREACH)
        );
        assert_eq!(w.open.load(Ordering::SeqCst), 0);
        w.open.store(MAX_OPEN, Ordering::SeqCst);
        w.route = Route::Auto;
        assert_eq!(open(std::process::id(), AF_INET, w), Err(EMFILE));
    }

    #[test]
    fn the_way_out_does_not_lead_to_this_pc_or_the_home_network() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        l.set_nonblocking(true).unwrap();
        for host in [
            "127.0.0.1",
            "localhost",
            "[::1]",
            "[::ffff:127.0.0.1]",
            "0.0.0.0",
            "10.255.255.1",
        ] {
            for request in [
                format!("CONNECT {host}:{port} HTTP/1.1\r\n\r\n"),
                format!("GET http://{host}:{port}/ HTTP/1.1\r\n\r\n"),
            ] {
                let s = stream(&open(std::process::id(), AF_INET, way(DIRECT)).unwrap());
                let a = talk(s, &request);
                assert!(a.starts_with("HTTP/1.1 502 "), "{request}: {a}");
            }
        }
        assert!(l.accept().is_err());
        let lan: SocketAddr = "10.255.255.1:80".parse().unwrap();
        assert!(reachable(&lan, true, false) && !reachable(&lan, false, false));
        assert!(!reachable(&"127.0.0.1:80".parse().unwrap(), true, false));
        assert!(!reachable(&lan, false, true));
        assert!(reachable(&"127.0.0.1:80".parse().unwrap(), false, true));
        assert!(!reachable(&"[ff02::1]:80".parse().unwrap(), true, true));
    }

    #[test]
    fn the_way_is_found_from_a_socket_of_either_family() {
        assert!(is_way("127.83.0.1:3128") && is_way("[::ffff:127.83.0.1]:3128"));
        for t in ["127.83.0.1:3129", "127.0.0.1:3128", "[::1]:3128", ""] {
            assert!(!is_way(t), "{t}");
        }
    }

    #[test]
    fn targets_are_read_strictly() {
        let t = |s: &str| Head::parse(format!("{s} HTTP/1.1\r\n\r\n").as_bytes())?.target();
        let s = |x: &str| x.to_string();
        assert_eq!(
            t("CONNECT a.example:443"),
            Some((s("a.example"), 443, None))
        );
        assert_eq!(
            t("CONNECT [2001:db8::1]:443"),
            Some((s("2001:db8::1"), 443, None))
        );
        assert_eq!(
            t("GET http://a.example"),
            Some((s("a.example"), 80, Some(s("/"))))
        );
        assert_eq!(
            t("GET HTTP://a:81/x?y"),
            Some((s("a"), 81, Some(s("/x?y"))))
        );
        assert_eq!(t("GET http://a?y"), Some((s("a"), 80, Some(s("/?y")))));
        for bad in [
            "CONNECT a.example",
            "CONNECT :443",
            "CONNECT a:0",
            "CONNECT a:99999",
            "GET /",
            "GET https://a/",
            "GET http://u@a/",
            "GET http://",
            "CONNECT [::1",
            "GET é",
        ] {
            assert_eq!(t(bad), None, "{bad}");
        }
        for bad in [
            "GET / HTTP/2\r\n\r\n",
            "get / HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1\r\nfolded:\r\n x\r\n\r\n",
            "GET / HTTP/1.1\r\nA b: c\r\n\r\n",
            "GET / HTTP/1.1\r\na: b\nc: d\r\n\r\n",
            "\r\n\r\n",
        ] {
            assert_eq!(Head::parse(bad.as_bytes()), None, "{bad:?}");
        }
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"a"), "YQ==");
    }

    /// A small deterministic generator stands in for a fuzzer.
    #[test]
    fn any_head_is_survived_and_carries_one_login() {
        let good =
            b"POST http://a.example/x HTTP/1.1\r\nHost: a\r\nProxy-Authorization: Basic no\r\n\r\n";
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as usize
        };
        for _ in 0..20_000 {
            let mut b = good.to_vec();
            for _ in 0..1 + next() % 4 {
                let at = next() % b.len();
                match next() % 3 {
                    0 => b[at] = next() as u8,
                    1 => b.truncate(at.max(1)),
                    _ => b.insert(at, b"\r\n: \t/@[]"[next() % 9]),
                }
            }
            let Some(mut h) = Head::parse(&b) else {
                continue;
            };
            let _ = h.target();
            h.close_after();
            h.set("Proxy-Authorization", Some("Basic yes"));
            let out = String::from_utf8(h.bytes()).unwrap();
            let again = Head::parse(out.as_bytes()).expect("its own form is read");
            assert_eq!(again, h);
            let n = again
                .headers
                .iter()
                .filter(|(n, _)| n.eq_ignore_ascii_case("proxy-authorization"))
                .count();
            assert_eq!(n, 1, "{out}");
        }
    }
}
