//! A tunnel through the user's proxy to one host and port: SOCKS5
//! (RFC 1928, with the login of RFC 1929) and HTTP's `CONNECT`.
//!
//! What the proxy answers is read exactly up to its end and no further: what
//! comes after belongs to the app, also when the server speaks first. An
//! answer is bounded in size, and all of them together in time.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use super::{ECONNREFUSED, EHOSTUNREACH, ENETUNREACH, ETIMEDOUT};
use crate::app_network::{Kind, Own};
use crate::network::win;

/// How long a proxy may take for all of its answers. It waits for the server
/// itself, which Linux gives about two minutes.
#[cfg(not(test))]
pub(super) const ANSWER_TIME: Duration = Duration::from_secs(60);
#[cfg(test)]
pub(super) const ANSWER_TIME: Duration = Duration::from_millis(1500);

/// The longest head of an answer to `CONNECT`.
const MAX_ANSWER: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    Ip(IpAddr),
    /// Resolved by the proxy.
    Name(String),
}

/// Where a tunnel leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: Host,
    pub port: u16,
}

impl Target {
    /// `None` for what is neither an address nor a name, also for an address
    /// in another form (`127.1`, `0x7f000001`), which the proxy could read
    /// as one that was not checked here.
    pub fn new(host: &str, port: u16) -> Option<Target> {
        if port == 0 {
            return None;
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            let host = Host::Ip(ip.to_canonical());
            return Some(Target { host, port });
        }
        let name = host.strip_suffix('.').unwrap_or(host);
        let last = name.rsplit('.').next()?;
        let number = last.bytes().all(|b| b.is_ascii_digit())
            || last.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("0x"));
        (!number && crate::app_network::valid_host(name)).then(|| Target {
            host: Host::Name(name.to_ascii_lowercase()),
            port,
        })
    }

    /// Whether an app may be led there: to this PC only along a way that
    /// leads there (`this_pc`), and to the local network only with its
    /// permission. Where a name leads only the proxy
    /// knows; the names that mean this PC or the local network are known.
    /// Nor to an address made up for a name in the app's process (ADR 0289),
    /// which is nobody's.
    pub fn allowed(&self, local_network: bool, this_pc: bool) -> bool {
        let under = |n: &str, top: &str| {
            n.strip_suffix(top)
                .is_some_and(|r| r.is_empty() || r.ends_with('.'))
        };
        match &self.host {
            Host::Ip(ip) => {
                !made_up(ip)
                    && super::reachable(&SocketAddr::new(*ip, self.port), local_network, this_pc)
            }
            Host::Name(n) => {
                if under(n, "localhost") || names_pc(n, &win::own_names(), win::suffixes) {
                    return this_pc;
                }
                local_network || !under(n, "local")
            }
        }
    }

    fn authority(&self) -> String {
        match &self.host {
            Host::Ip(IpAddr::V6(ip)) => format!("[{ip}]:{}", self.port),
            Host::Ip(ip) => format!("{ip}:{}", self.port),
            Host::Name(n) => format!("{n}:{}", self.port),
        }
    }
}

/// 198.18.0.0/15, for tests of networks: no host on the internet has one.
fn made_up(ip: &IpAddr) -> bool {
    matches!(ip.to_canonical(), IpAddr::V4(a) if a.octets()[0] == 198 && a.octets()[1] & 0xfe == 18)
}

/// Whether `name` is one of this PC's `own`, by itself or in a domain of the
/// networks it is on.
fn names_pc(name: &str, own: &[String], domains: impl Fn() -> Vec<String>) -> bool {
    own.iter().filter(|o| !o.is_empty()).any(|o| {
        let domain = match name.split_at_checked(o.len()) {
            Some((n, rest)) if n.eq_ignore_ascii_case(o) => rest,
            _ => return false,
        };
        let known = |d| d == "local" || domains().iter().any(|x| x.eq_ignore_ascii_case(d));
        domain.is_empty() || domain.strip_prefix('.').is_some_and(known)
    })
}

/// Why there is no tunnel. Says nothing of where it should have led.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The proxy wants a login, or another one.
    Login,
    /// The proxy said no; the errno of its reason.
    Refused(i32),
    /// What came is no answer of such a proxy.
    NotAProxy,
    /// It ended the connection.
    Closed,
    /// It did not answer in time.
    Silent,
}

impl Refusal {
    /// What `connect` says to the app.
    pub fn errno(self) -> i32 {
        match self {
            Self::Refused(e) => e,
            Self::Silent => ETIMEDOUT,
            Self::Login | Self::NotAProxy | Self::Closed => ECONNREFUSED,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Refused(_) => "refused",
            Self::NotAProxy => "not-such-a-proxy",
            Self::Closed => "closed",
            Self::Silent => "no-answer",
        }
    }
}

/// The connection to the proxy while it is asked.
struct Asked<'a> {
    s: &'a TcpStream,
    end: Instant,
}

impl Asked<'_> {
    fn left(&self) -> Result<Duration, Refusal> {
        let left = self.end.saturating_duration_since(Instant::now());
        // Windows rounds a shorter time to none, which is forever.
        (left >= Duration::from_millis(1))
            .then_some(left)
            .ok_or(Refusal::Silent)
    }

    fn say(&mut self, b: &[u8]) -> Result<(), Refusal> {
        let left = self.left()?;
        self.s.set_write_timeout(Some(left)).map_err(broken)?;
        self.s.write_all(b).map_err(broken)
    }

    /// Exactly the next bytes.
    fn hear(&mut self, b: &mut [u8]) -> Result<(), Refusal> {
        let mut at = 0;
        while at < b.len() {
            let left = self.left()?;
            self.s.set_read_timeout(Some(left)).map_err(broken)?;
            match self.s.read(&mut b[at..]).map_err(broken)? {
                0 => return Err(Refusal::Closed),
                n => at += n,
            }
        }
        Ok(())
    }

    /// A head up to its empty line, and nothing of what follows.
    fn head(&mut self) -> Result<Vec<u8>, Refusal> {
        const END: &[u8] = b"\r\n\r\n";
        let mut got = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            let left = self.left()?;
            self.s.set_read_timeout(Some(left)).map_err(broken)?;
            let n = match self.s.peek(&mut buf).map_err(broken)? {
                0 => return Err(Refusal::Closed),
                n => n,
            };
            let before = got.len();
            got.extend_from_slice(&buf[..n]);
            let from = before.saturating_sub(END.len() - 1);
            let end = got[from..]
                .windows(END.len())
                .position(|w| w == END)
                .map(|i| from + i + END.len());
            let take = end.map_or(n, |e| e - before);
            self.hear(&mut buf[..take])?;
            got.truncate(before + take);
            if end.is_some() {
                return Ok(got);
            }
            if got.len() > MAX_ANSWER {
                return Err(Refusal::NotAProxy);
            }
        }
    }
}

fn broken(e: io::Error) -> Refusal {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Refusal::Silent,
        _ => Refusal::Closed,
    }
}

/// Has the proxy `own`, to which `s` is connected, lead `s` to `target`.
pub fn open(s: &TcpStream, own: &Own, target: &Target) -> Result<(), Refusal> {
    let mut a = Asked {
        s,
        end: Instant::now() + ANSWER_TIME,
    };
    match own.kind {
        Kind::Socks5 => socks5(&mut a, own.login.as_ref(), target)?,
        Kind::Http => connect(&mut a, own.login.as_ref(), target)?,
    }
    s.set_read_timeout(None)
        .and_then(|()| s.set_write_timeout(None))
        .map_err(broken)
}

/// The longest user name and password of RFC 1929.
pub const MAX_SOCKS_CREDENTIAL: usize = 255;

fn socks5(
    a: &mut Asked<'_>,
    login: Option<&(String, String)>,
    target: &Target,
) -> Result<(), Refusal> {
    const NONE: u8 = 0;
    const PASSWORD: u8 = 2;
    let offered: &[u8] = match login {
        Some(_) => &[5, 2, NONE, PASSWORD],
        None => &[5, 1, NONE],
    };
    a.say(offered)?;
    let mut b = [0u8; 2];
    a.hear(&mut b)?;
    match (b, login) {
        ([5, NONE], _) => {}
        ([5, PASSWORD], Some((user, password))) => {
            let mut m = vec![1];
            for part in [user, password] {
                let n = u8::try_from(part.len()).map_err(|_| Refusal::Login)?;
                m.push(n);
                m.extend_from_slice(part.as_bytes());
            }
            a.say(&m)?;
            a.hear(&mut b)?;
            match b {
                [1, 0] => {}
                [1, _] => return Err(Refusal::Login),
                _ => return Err(Refusal::NotAProxy),
            }
        }
        ([5, 0xff], _) => return Err(Refusal::Login),
        _ => return Err(Refusal::NotAProxy),
    }
    let mut m = vec![5, 1, 0];
    match &target.host {
        Host::Ip(IpAddr::V4(ip)) => {
            m.push(1);
            m.extend_from_slice(&ip.octets());
        }
        Host::Ip(IpAddr::V6(ip)) => {
            m.push(4);
            m.extend_from_slice(&ip.octets());
        }
        Host::Name(n) => {
            m.push(3);
            m.push(u8::try_from(n.len()).map_err(|_| Refusal::Refused(EHOSTUNREACH))?);
            m.extend_from_slice(n.as_bytes());
        }
    }
    m.extend_from_slice(&target.port.to_be_bytes());
    a.say(&m)?;
    let mut b = [0u8; 4];
    a.hear(&mut b[..2])?;
    let [5, reply, ..] = b else {
        return Err(Refusal::NotAProxy);
    };
    // Some end a refusal here.
    match reply {
        0 => {}
        // The network, an address of this kind (IPv6).
        3 | 8 => return Err(Refusal::Refused(ENETUNREACH)),
        // The host, the time to live.
        4 | 6 => return Err(Refusal::Refused(EHOSTUNREACH)),
        // Any failure, its rules, the server, the command.
        1 | 2 | 5 | 7 => return Err(Refusal::Refused(ECONNREFUSED)),
        _ => return Err(Refusal::NotAProxy),
    }
    a.hear(&mut b[2..])?;
    // The address the proxy connects from; of no use here.
    let rest = match b {
        [_, _, 0, 1] => 4,
        [_, _, 0, 4] => 16,
        [_, _, 0, 3] => {
            let mut n = [0u8];
            a.hear(&mut n)?;
            usize::from(n[0])
        }
        _ => return Err(Refusal::NotAProxy),
    };
    a.hear(&mut [0u8; 257][..rest + 2])
}

/// The status of an HTTP answer.
pub(super) fn status(head: &[u8]) -> Option<u16> {
    std::str::from_utf8(head)
        .ok()
        .and_then(|h| h.split("\r\n").next())
        .and_then(|l| l.strip_prefix("HTTP/1.1 ").or(l.strip_prefix("HTTP/1.0 ")))
        .map(|l| l.split(' ').next().unwrap_or(""))
        .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
}

fn connect(
    a: &mut Asked<'_>,
    login: Option<&(String, String)>,
    target: &Target,
) -> Result<(), Refusal> {
    let to = target.authority();
    let mut m = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n");
    if let Some((user, password)) = login {
        let both = super::base64(format!("{user}:{password}").as_bytes());
        m.push_str(&format!("Proxy-Authorization: Basic {both}\r\n"));
    }
    m.push_str("\r\n");
    a.say(m.as_bytes())?;
    let head = a.head()?;
    let status = status(&head).ok_or(Refusal::NotAProxy)?;
    match status {
        200..=299 => Ok(()),
        407 => Err(Refusal::Login),
        502 | 503 => Err(Refusal::Refused(EHOSTUNREACH)),
        504 => Err(Refusal::Refused(ETIMEDOUT)),
        300..=599 => Err(Refusal::Refused(ECONNREFUSED)),
        _ => Err(Refusal::NotAProxy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A proxy that is played: sends `answers` one after another, each once
    /// something was said, and gives what it heard.
    fn played(
        kind: Kind,
        login: Option<(&str, &str)>,
        answers: Vec<Vec<u8>>,
        target: &Target,
    ) -> (Result<(), Refusal>, Vec<Vec<u8>>, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut heard = Vec::new();
            for a in answers {
                let mut b = [0u8; 4096];
                match s.read(&mut b) {
                    Ok(n) if n > 0 => heard.push(b[..n].to_vec()),
                    _ => break,
                }
                // Piece by piece: a reader that takes a read for an answer
                // fails.
                for p in a.chunks(3) {
                    if s.write_all(p).is_err() {
                        break;
                    }
                }
            }
            (heard, s)
        });
        let s = TcpStream::connect(at).unwrap();
        let own = Own {
            kind,
            all: false,
            host: "127.0.0.1".into(),
            port: at.port(),
            login: login.map(|(u, p)| (u.into(), p.into())),
        };
        let r = open(&s, &own, target);
        let _ = s.shutdown(std::net::Shutdown::Write);
        let (heard, theirs) = t.join().unwrap();
        drop(theirs);
        (r, heard, s)
    }

    fn name() -> Target {
        Target::new("Site.Example.", 443).unwrap()
    }

    const OK: &[u8] = &[5, 0, 0, 1, 1, 2, 3, 4, 0, 80];

    #[test]
    fn socks5_asks_by_name_and_leaves_the_server_s_first_words() {
        let first = [OK, b"220 hello"].concat();
        let (r, heard, mut s) = played(Kind::Socks5, None, vec![vec![5, 0], first], &name());
        assert_eq!(r, Ok(()));
        assert_eq!(heard[0], [5, 1, 0]);
        assert_eq!(heard[1], b"\x05\x01\x00\x03\x0csite.example\x01\xbb");
        let mut rest = String::new();
        s.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "220 hello");
    }

    #[test]
    fn socks5_logs_in_and_every_kind_of_address_goes_as_it_is() {
        for (ip, wire) in [
            ("192.0.2.7", b"\x05\x01\x00\x01\xc0\x00\x02\x07".to_vec()),
            (
                "::ffff:192.0.2.7",
                b"\x05\x01\x00\x01\xc0\x00\x02\x07".to_vec(),
            ),
            (
                "2001:db8::1",
                [
                    b"\x05\x01\x00\x04\x20\x01\x0d\xb8".as_slice(),
                    &[0; 11],
                    &[1],
                ]
                .concat(),
            ),
        ] {
            let named = [&[5, 0, 0, 3, 2][..], b"ab", &[0, 1]].concat();
            let (r, heard, _) = played(
                Kind::Socks5,
                Some(("me", "s3cret")),
                vec![vec![5, 2], vec![1, 0], named],
                &Target::new(ip, 80).unwrap(),
            );
            assert_eq!(r, Ok(()), "{ip}");
            assert_eq!(heard[0], [5, 2, 0, 2]);
            assert_eq!(heard[1], b"\x01\x02me\x06s3cret");
            assert_eq!(heard[2], [wire, vec![0, 80]].concat(), "{ip}");
        }
    }

    #[test]
    fn socks5_answers_that_are_no_yes() {
        let me = Some(("me", "no"));
        let refused = |e| Refusal::Refused(e);
        for (login, answers, want) in [
            (None, vec![vec![5, 0xff]], Refusal::Login),
            (me, vec![vec![5, 0xff]], Refusal::Login),
            (me, vec![vec![5, 2], vec![1, 1]], Refusal::Login),
            // A login nobody offered.
            (None, vec![vec![5, 2]], Refusal::NotAProxy),
            (me, vec![vec![5, 1]], Refusal::NotAProxy),
            (me, vec![vec![5, 2], vec![5, 0]], Refusal::NotAProxy),
            (None, vec![vec![4, 0]], Refusal::NotAProxy),
            (
                None,
                vec![b"HTTP/1.1 400 Bad\r\n\r\n".to_vec()],
                Refusal::NotAProxy,
            ),
            (None, vec![vec![5, 0], vec![5, 1]], refused(ECONNREFUSED)),
            (None, vec![vec![5, 0], vec![5, 2, 0]], refused(ECONNREFUSED)),
            (None, vec![vec![5, 0], vec![5, 3]], refused(ENETUNREACH)),
            (None, vec![vec![5, 0], vec![5, 4]], refused(EHOSTUNREACH)),
            (None, vec![vec![5, 0], vec![5, 8]], refused(ENETUNREACH)),
            (None, vec![vec![5, 0], vec![5, 9]], Refusal::NotAProxy),
            (None, vec![vec![5, 0], vec![5, 0, 1, 1]], Refusal::NotAProxy),
            (None, vec![vec![5, 0], vec![5, 0, 0, 2]], Refusal::NotAProxy),
            (None, vec![vec![5, 0], vec![4, 0]], Refusal::NotAProxy),
        ] {
            let (r, _, _) = played(Kind::Socks5, login, answers.clone(), &name());
            assert_eq!(r, Err(want), "{answers:?}");
        }
    }

    #[test]
    fn http_connects_with_the_login_and_leaves_the_server_s_first_words() {
        let mut answer = b"HTTP/1.1 200 Connection established\r\nVia: x\r\n\r\n".to_vec();
        answer.extend_from_slice(b"\r\n\r\n220 hello");
        let (r, heard, mut s) = played(Kind::Http, Some(("me", "s3cret")), vec![answer], &name());
        assert_eq!(r, Ok(()));
        assert_eq!(
            String::from_utf8(heard[0].clone()).unwrap(),
            "CONNECT site.example:443 HTTP/1.1\r\nHost: site.example:443\r\n\
             Proxy-Authorization: Basic bWU6czNjcmV0\r\n\r\n"
        );
        let mut rest = String::new();
        s.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "\r\n\r\n220 hello");
        let v6 = Target::new("2001:db8::1", 80).unwrap();
        let (_, heard, _) = played(
            Kind::Http,
            None,
            vec![b"HTTP/1.0 200\r\n\r\n".to_vec()],
            &v6,
        );
        assert_eq!(
            heard[0],
            b"CONNECT [2001:db8::1]:80 HTTP/1.1\r\nHost: [2001:db8::1]:80\r\n\r\n"
        );
        for (answer, want) in [
            ("HTTP/1.1 407 Who\r\n\r\n", Refusal::Login),
            ("HTTP/1.1 403 No\r\n\r\n", Refusal::Refused(ECONNREFUSED)),
            ("HTTP/1.1 502 No\r\n\r\n", Refusal::Refused(EHOSTUNREACH)),
            ("HTTP/1.1 504 No\r\n\r\n", Refusal::Refused(ETIMEDOUT)),
            ("HTTP/1.1 100 Wait\r\n\r\n", Refusal::NotAProxy),
            ("HTTP/1.1 +20 x\r\n\r\n", Refusal::NotAProxy),
            ("HTTP/2 200\r\n\r\n", Refusal::NotAProxy),
            ("SSH-2.0-x\r\n\r\n", Refusal::NotAProxy),
        ] {
            let (r, _, _) = played(Kind::Http, None, vec![answer.into()], &name());
            assert_eq!(r, Err(want), "{answer}");
        }
    }

    /// One that never answers, one that says a byte at a time for ever, one
    /// that says too much, and one that goes away.
    #[test]
    fn a_proxy_has_bounds() {
        for kind in [Kind::Http, Kind::Socks5] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let own = Own {
                kind,
                all: false,
                host: "127.0.0.1".into(),
                port: l.local_addr().unwrap().port(),
                login: None,
            };
            let to = || TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let t = Instant::now();
            assert_eq!(open(&to(), &own, &name()), Err(Refusal::Silent));
            assert!(t.elapsed() < ANSWER_TIME * 3, "{:?}", t.elapsed());
            let s = to();
            let (gone, _) = (l.accept().unwrap(), l.accept().map(drop));
            drop(gone);
            assert_eq!(open(&s, &own, &name()), Err(Refusal::Closed));
        }
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let own = Own {
            kind: Kind::Http,
            all: false,
            host: "127.0.0.1".into(),
            port: l.local_addr().unwrap().port(),
            login: None,
        };
        let at = l.local_addr().unwrap();
        let said = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut n = 0usize;
            while s.write_all(&[b'x'; 1024]).is_ok() {
                n += 1024;
            }
            drop(s);
            let (mut s, _) = l.accept().unwrap();
            while s.write_all(b"x").is_ok() {
                std::thread::sleep(Duration::from_millis(50));
            }
            n
        });
        let s = TcpStream::connect(at).unwrap();
        assert_eq!(open(&s, &own, &name()), Err(Refusal::NotAProxy));
        drop(s);
        let s = TcpStream::connect(at).unwrap();
        let t = Instant::now();
        assert_eq!(open(&s, &own, &name()), Err(Refusal::Silent));
        assert!(t.elapsed() < ANSWER_TIME * 3);
        drop(s);
        said.join().unwrap();
    }

    #[test]
    fn where_a_tunnel_may_lead() {
        for bad in [
            "",
            ".",
            "a b",
            "a/b",
            "127.1",
            "2130706433",
            "0x7f000001",
            "a.0x7f",
            "1.2.3.4.",
            "a..b",
            "[::1]",
            "é.example",
            "u@a",
            "a:1",
        ] {
            assert_eq!(Target::new(bad, 80), None, "{bad}");
        }
        assert_eq!(Target::new("a.example", 0), None);
        for (host, without, with) in [
            ("site.example", true, true),
            ("localhost.example", true, true),
            ("notlocal", true, true),
            ("192.0.2.1", true, true),
            ("2001:db8:ffff::1", true, true),
            ("10.255.255.1", false, true),
            ("printer.local", false, true),
            ("LOCALHOST", false, false),
            ("a.localhost.", false, false),
            ("127.0.0.1", false, false),
            ("::ffff:127.0.0.1", false, false),
            ("::1", false, false),
            ("0.0.0.0", false, false),
            ("224.0.0.1", false, false),
            ("198.18.0.1", false, false),
            ("198.19.255.254", false, false),
            ("::ffff:198.18.0.1", false, false),
            ("198.17.0.1", true, true),
            ("198.20.0.1", true, true),
        ] {
            let t = Target::new(host, 80).unwrap();
            assert_eq!(
                (t.allowed(false, false), t.allowed(true, false)),
                (without, with),
                "{host}"
            );
        }
    }

    #[test]
    fn this_pc_s_own_name_is_this_pc() {
        let pc = std::env::var("COMPUTERNAME").unwrap();
        for name in [pc.clone(), format!("{pc}."), format!("{pc}.local")] {
            let t = Target::new(&name, 80).unwrap();
            assert!(
                !t.allowed(true, false) && !t.allowed(false, false),
                "{name}"
            );
        }
        let own = ["desk".to_string(), "desk.corp.example".to_string()];
        let domains = || vec!["lan".to_string()];
        for (name, is) in [
            ("desk", true),
            ("desk.local", true),
            ("desk.lan", true),
            ("desk.corp.example", true),
            ("desk.example", false),
            ("desktop", false),
            ("a.desk", false),
            ("desk.lan.example", false),
        ] {
            assert_eq!(names_pc(name, &own, domains), is, "{name}");
        }
        assert!(!names_pc("a.example", &[String::new()], domains));
    }
}
