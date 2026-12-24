//! Named `AF_UNIX` sockets between two processes of an app (ADR 0272), on
//! real processes: this test binary runs itself again as the other one. No
//! AppContainer: crates/andruna-sysd/tests/local_socket_container.rs has it.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use andruna_lx::UserBuf;
use andruna_lx::errno::{Errno, SysResult};
use andruna_lx::fd::FDS;
use andruna_lx::fs;
use andruna_lx::linux::fcntl::*;
use andruna_lx::linux::poll::*;
use andruna_lx::socket::*;

const VAR: &str = "ANDRUNA_TEST_LOCAL_SOCKETS";
const WAIT: Duration = Duration::from_secs(20);
const TYPES: [i32; 2] = [SOCK_STREAM, SOCK_SEQPACKET];

fn abs(n: &str) -> Addr {
    Addr::Name(Name::Abstract(n.as_bytes().to_vec()))
}

/// `@name` is abstract, the rest a path.
fn addr(n: &str) -> Addr {
    match n.strip_prefix('@') {
        Some(a) => abs(a),
        None => Addr::Name(Name::Path(n.as_bytes().to_vec())),
    }
}

fn with<T>(fd: i32, f: impl FnOnce(&andruna_lx::fd::OpenFile, &Socket) -> T) -> T {
    let file = socket_of(fd).unwrap();
    f(&file, file.downcast::<Socket>().unwrap())
}

fn sock(ty: i32) -> i32 {
    socket(AF_UNIX, ty, 0).unwrap()
}

fn bind(fd: i32, a: Addr) -> SysResult<()> {
    with(fd, |_, s| s.bind(a))
}

fn connect(fd: i32, a: Addr) -> SysResult<()> {
    with(fd, |f, s| s.connect(f, a))
}

fn listener(ty: i32, a: Addr, backlog: i32) -> i32 {
    let fd = sock(ty);
    bind(fd, a).unwrap();
    with(fd, |_, s| s.listen(backlog)).unwrap();
    fd
}

fn send(fd: i32, data: &[u8], fds: &[i32], to: Option<Addr>) -> SysResult<usize> {
    let anc = SendAnc {
        fds: fds.iter().map(|&d| FDS.get(d).unwrap()).collect(),
    };
    with(fd, |f, s| s.send(f, data, anc, to, MSG_NOSIGNAL))
}

fn recv(fd: i32, max: usize, flags: i32) -> SysResult<Received> {
    with(fd, |f, s| s.recv(f, max, flags))
}

fn now(fd: i32) -> SysResult<Vec<u8>> {
    recv(fd, 1 << 20, MSG_DONTWAIT).map(|r| r.data)
}

fn poll(fd: i32) -> u32 {
    FDS.get(fd).unwrap().ops().poll()
}

fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 % 253) as u8).collect()
}

fn read_all(fd: i32) -> Vec<u8> {
    let mut all = Vec::new();
    loop {
        let mut b = [0u8; 4096];
        match fs::read(fd, UserBuf::from_mut(&mut b)).unwrap() {
            0 => return all,
            n => all.extend_from_slice(&b[..n]),
        }
    }
}

fn close(fd: i32) {
    fs::close(fd).unwrap();
}

fn peer_pid(fd: i32) -> u32 {
    let c = with(fd, |_, s| s.getsockopt(SOL_SOCKET, SO_PEERCRED)).unwrap();
    assert_eq!(c[4..8], andruna_lx::process::uid().to_ne_bytes());
    u32::from_ne_bytes(c[..4].try_into().unwrap())
}

fn set_up(scope: &str) {
    fs::mount::mount("/", &root()).unwrap();
    join(scope);
}

/// The directory both processes have as `/`.
fn root() -> std::path::PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.parent().unwrap().join("lx-local-sockets")
}

/// What the other process runs: the lines of its input.
#[test]
fn child() {
    let Ok(scope) = std::env::var(VAR) else {
        return;
    };
    set_up(&scope);
    println!("\n#ready");
    let mut last = -1;
    for line in std::io::stdin().lines() {
        let line = line.unwrap();
        let w: Vec<&str> = line.split(' ').collect();
        let answer = match w[..] {
            ["bind", ty, n] => {
                last = sock(ty.parse().unwrap());
                format!("{:?}", bind(last, addr(n)))
            }
            ["listen", n] => {
                format!("{:?}", with(last, |_, s| s.listen(n.parse().unwrap())))
            }
            ["close"] => format!("{:?}", fs::close(last)),
            ["connect", ty, n] => {
                last = sock(ty.parse().unwrap());
                format!("{:?}", connect(last, addr(n)))
            }
            // Accepts one, sends back all it gets, and its end after theirs.
            ["echo"] => {
                let (c, _) = accept4(last, 0).unwrap();
                let mut n = 0;
                loop {
                    let r = recv(c, 1 << 20, 0).unwrap();
                    if r.data.is_empty() {
                        break;
                    }
                    n += r.data.len();
                    let fds: Vec<i32> = r
                        .fds
                        .into_iter()
                        .map(|f| FDS.insert(f, true, 0).unwrap())
                        .collect();
                    send(c, &r.data, &fds, None).unwrap();
                    fds.into_iter().for_each(close);
                }
                close(c);
                format!("echoed {n}")
            }
            // Answers each datagram until an empty one.
            ["dgrams"] => {
                let mut n = 0;
                loop {
                    let r = recv(last, 1 << 20, 0).unwrap();
                    if r.data.is_empty() {
                        break format!("answered {n}");
                    }
                    n += 1;
                    let to = Addr::Name(r.from.expect("a name to answer to"));
                    send(last, &r.data, &[], Some(to)).unwrap();
                }
            }
            // Sends a file made here and its bytes, and is gone.
            ["send-and-die", len] => {
                let flags = O_CREAT | O_RDWR | O_TRUNC;
                let f = fs::openat(AT_FDCWD, b"/sent", flags, 0o600).unwrap();
                fs::write(f, UserBuf::from_ref(b"0123456789")).unwrap();
                fs::lseek(f, 4, SEEK_SET).unwrap();
                send(last, &pattern(len.parse().unwrap()), &[f], None).unwrap();
                std::process::abort();
            }
            // How a write to one who does not listen any more ends.
            ["write"] => format!("{:?}", send(last, b"x", &[], None)),
            // As many names as it can have, twice.
            ["names", n] => {
                let mut had = Vec::new();
                for _ in 0..2 {
                    let mut all = Vec::new();
                    let e = loop {
                        let s = sock(SOCK_STREAM);
                        match bind(s, addr(&format!("{n}-{}", all.len()))) {
                            Ok(()) => all.push(s),
                            Err(e) => break e,
                        }
                    };
                    had.push((all.len(), e));
                    all.into_iter().for_each(close);
                }
                format!("{had:?}")
            }
            ["die"] => std::process::abort(),
            _ => panic!("unknown line {line}"),
        };
        println!("\n#{answer}");
    }
}

struct Other {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Other {
    fn start() -> Self {
        Self::in_scope(&scope())
    }

    fn in_scope(scope: &str) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child", "--nocapture", "--test-threads=1"])
            .env(VAR, scope)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut o = Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        };
        assert_eq!(o.line(), "ready");
        o
    }

    fn line(&mut self) -> String {
        loop {
            let mut l = String::new();
            let n = self.output.read_line(&mut l).unwrap();
            assert!(n > 0, "the other process ended: {:?}", self.child.wait());
            if let Some(l) = l.strip_prefix('#') {
                return l.trim_end().to_string();
            }
        }
    }

    fn say(&mut self, line: &str) {
        writeln!(self.input, "{line}").unwrap();
    }

    fn ask(&mut self, line: &str) -> String {
        self.say(line);
        self.line()
    }

    fn ok(&mut self, line: &str) {
        assert_eq!(self.ask(line), "Ok(())", "{line}");
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn scope() -> String {
    format!("org.example.sockets-{}", std::process::id())
}

/// Joins once for all tests of this process, and a name of its own.
fn name(what: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::fs::create_dir_all(root()).unwrap();
        set_up(&scope());
    });
    let (pid, n) = (std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst));
    format!("{what}-{pid}-{n}")
}

/// Both kinds of name, for one test after the other.
fn both(what: &str) -> [String; 2] {
    [format!("@{}", name(what)), format!("/{}", name(what))]
}

fn refused(ty: i32, n: &str) -> Errno {
    let c = sock(ty);
    let r = connect(c, addr(n)).unwrap_err();
    close(c);
    r
}

#[test]
fn a_connection_to_another_process_is_a_socket_like_any_other() {
    let mut o = Other::start();
    for ty in TYPES {
        for n in both("echo") {
            o.ok(&format!("bind {ty} {n}"));
            // Bound and not listening yet.
            assert_eq!(refused(ty, &n), Errno::ECONNREFUSED);
            o.ok("listen 4");
            assert_eq!(refused(SOCK_DGRAM, &n), Errno::EPROTOTYPE);
            assert_eq!(bind(sock(ty), addr(&n)), Err(Errno::EADDRINUSE));

            let c = sock(ty);
            connect(c, addr(&n)).unwrap();
            assert_eq!(connect(c, addr(&n)), Err(Errno::EISCONN));
            assert_eq!(peer_pid(c), o.pid());
            let Addr::Name(want) = addr(&n) else { panic!() };
            assert_eq!(with(c, |_, s| s.peer_name()), Ok(Some(want)));
            assert_eq!(with(c, |_, s| s.name()), None);
            assert_eq!(poll(c), POLLOUT | POLLWRNORM);
            assert_eq!(now(c), Err(Errno::EAGAIN));
            // Sent before anybody accepts.
            assert_eq!(send(c, b"hello", &[], None), Ok(5));
            o.say("echo");
            assert_eq!(recv(c, 100, 0).unwrap().data, b"hello");

            // A file, a pipe and memory go there and come back.
            let path = format!("/{}", name("file"));
            let f = fs::openat(AT_FDCWD, path.as_bytes(), O_CREAT | O_RDWR, 0o600).unwrap();
            fs::write(f, UserBuf::from_ref(b"in the file")).unwrap();
            fs::lseek(f, 7, SEEK_SET).unwrap();
            let [r, w] = andruna_lx::pipe::pipe2(O_CLOEXEC).unwrap();
            assert_eq!(send(c, b"fds", &[f, r], None), Ok(3));
            close(r);
            fs::write(w, UserBuf::from_ref(b"in the pipe")).unwrap();
            close(w);
            let got = recv(c, 100, 0).unwrap();
            assert_eq!((got.data.as_slice(), got.fds.len()), (&b"fds"[..], 2));
            let got: Vec<i32> = got
                .fds
                .into_iter()
                .map(|f| FDS.insert(f, true, 0).unwrap())
                .collect();
            assert_eq!(read_all(got[0]), b"file");
            assert_eq!(read_all(got[1]), b"in the pipe");
            got.into_iter().chain([f]).for_each(close);

            // What cannot be passed says so, and nothing is sent.
            let e = andruna_lx::eventfd::eventfd2(0, 0).unwrap();
            assert_eq!(send(c, b"x", &[e], None), Err(Errno::EOPNOTSUPP));
            close(e);
            assert_eq!(now(c), Err(Errno::EAGAIN));

            // The end of one direction leaves the other.
            assert_eq!(send(c, b"last", &[], None), Ok(4));
            with(c, |_, s| s.shutdown(SHUT_WR)).unwrap();
            assert_eq!(send(c, b"x", &[], None), Err(Errno::EPIPE));
            assert_eq!(recv(c, 100, 0).unwrap().data, b"last");
            assert_eq!(recv(c, 100, 0).unwrap().data, b"");
            assert_eq!(o.line(), "echoed 12");
            until("a hang-up", || poll(c) & POLLHUP != 0);
            close(c);

            o.ok("close");
            if n.starts_with('@') {
                assert_eq!(refused(ty, &n), Errno::ECONNREFUSED);
                let again = listener(ty, addr(&n), 1);
                close(again);
            } else {
                // The file stays, and is in the way until it is removed.
                assert_eq!(refused(ty, &n), Errno::ECONNREFUSED);
                assert_eq!(bind(sock(ty), addr(&n)), Err(Errno::EADDRINUSE));
                fs::unlinkat(AT_FDCWD, n.as_bytes(), 0).unwrap();
                assert_eq!(refused(ty, &n), Errno::ENOENT);
                close(listener(ty, addr(&n), 1));
            }
        }
    }
}

#[test]
fn large_data_goes_both_ways_and_a_full_socket_says_so() {
    let mut o = Other::start();
    let n = format!("@{}", name("bulk"));
    o.ok(&format!("bind {SOCK_STREAM} {n}"));
    o.ok("listen 1");
    let c = sock(SOCK_STREAM);
    connect(c, addr(&n)).unwrap();
    // Nobody reads yet.
    let file = FDS.get(c).unwrap();
    file.set_fl(O_NONBLOCK);
    let mut sent = 0;
    let part = pattern(10_000);
    let full = loop {
        match send(c, &part, &[], None) {
            Ok(k) => sent += k,
            Err(e) => break e,
        }
    };
    assert_eq!(full, Errno::EAGAIN);
    assert!((150_000..=212_992).contains(&sent), "{sent}");
    assert_eq!(poll(c) & (POLLOUT | POLLHUP), 0);
    o.say("echo");
    until("room", || poll(c) & POLLOUT != 0);
    file.set_fl(0);
    let data = pattern(3_000_000);
    let d = data.clone();
    let t = std::thread::spawn(move || {
        let mut at = 0;
        while at < d.len() {
            at += send(c, &d[at..], &[], None).unwrap();
        }
        with(c, |_, s| s.shutdown(SHUT_WR)).unwrap();
    });
    let mut got = Vec::new();
    loop {
        let r = recv(c, 1 << 16, 0).unwrap();
        if r.data.is_empty() {
            break;
        }
        got.extend(r.data);
    }
    t.join().unwrap();
    assert_eq!(got.len(), sent + data.len());
    assert!(got[sent..] == data);
    assert_eq!(o.line(), format!("echoed {}", got.len()));
    close(c);

    // One message as large as may be, and many small ones.
    o.ok("close");
    let n = format!("@{}", name("packets"));
    o.ok(&format!("bind {SOCK_SEQPACKET} {n}"));
    o.ok("listen 1");
    let c = sock(SOCK_SEQPACKET);
    connect(c, addr(&n)).unwrap();
    o.say("echo");
    let big = pattern(200_000);
    assert_eq!(send(c, &big, &[], None), Ok(big.len()));
    assert!(recv(c, 1 << 20, 0).unwrap().data == big);
    assert_eq!(send(c, &pattern(212_993), &[], None), Err(Errno::EMSGSIZE));
    let t = std::thread::spawn(move || {
        for i in 0..5000u32 {
            send(c, &i.to_le_bytes(), &[], None).unwrap();
        }
    });
    for i in 0..5000u32 {
        assert_eq!(recv(c, 100, 0).unwrap().data, i.to_le_bytes());
    }
    t.join().unwrap();

    let start = Instant::now();
    for _ in 0..2000 {
        send(c, b"ping", &[], None).unwrap();
        recv(c, 100, 0).unwrap();
    }
    println!("round trip {:?}", start.elapsed() / 2000);
    close(c);
}

#[test]
fn datagrams_find_their_way_by_name() {
    let mut o = Other::start();
    for n in both("dgram") {
        o.ok(&format!("bind {SOCK_DGRAM} {n}"));
        assert_eq!(refused(SOCK_STREAM, &n), Errno::EPROTOTYPE);
        o.say("dgrams");
        let mine = sock(SOCK_DGRAM);
        // Without a name there is no answer; with one there is.
        bind(mine, Addr::Unnamed).unwrap();
        with(mine, |_, s| {
            s.setsockopt(SOL_SOCKET, SO_PASSCRED, &1i32.to_ne_bytes())
        })
        .unwrap();
        for i in 1..300usize {
            let d = pattern(i * 31);
            assert_eq!(send(mine, &d, &[], Some(addr(&n))), Ok(d.len()));
            let r = recv(mine, 1 << 20, 0).unwrap();
            assert!(r.data == d);
            assert_eq!(Addr::Name(r.from.unwrap()), addr(&n));
            assert_eq!(r.cred.unwrap().0 as u32, o.pid());
        }
        // Connected, and the end.
        connect(mine, addr(&n)).unwrap();
        assert_eq!(peer_pid(mine), o.pid());
        send(mine, b"plain", &[], None).unwrap();
        assert_eq!(recv(mine, 100, 0).unwrap().data, b"plain");
        send(mine, b"", &[], None).unwrap();
        assert_eq!(o.line(), "answered 300");
        o.ok("close");
        until("the end", || {
            send(mine, b"x", &[], None) == Err(Errno::ECONNREFUSED)
        });
        assert_eq!(
            send(mine, b"x", &[], Some(addr(&n))),
            Err(Errno::ECONNREFUSED)
        );
        close(mine);
    }
}

#[test]
fn a_process_that_dies_takes_its_names_and_leaves_what_it_sent() {
    for ty in TYPES {
        // The one that listens.
        for n in both("dies") {
            let mut o = Other::start();
            o.ok(&format!("bind {ty} {n}"));
            o.ok("listen 5");
            let c = sock(ty);
            connect(c, addr(&n)).unwrap();
            o.say("die");
            assert_eq!(recv(c, 10, 0).unwrap().data, b"");
            assert_eq!(send(c, b"x", &[], None), Err(Errno::EPIPE));
            assert_eq!(refused(ty, &n), Errno::ECONNREFUSED);
            if n.starts_with('@') {
                close(listener(ty, addr(&n), 1));
            }
            close(c);
        }
        // The one that connects, before it is accepted.
        let n = format!("@{}", name("client"));
        let l = listener(ty, addr(&n), 5);
        assert_eq!(poll(l), 0);
        let mut o = Other::start();
        o.ok(&format!("connect {ty} {n}"));
        assert_eq!(poll(l), POLLIN | POLLRDNORM);
        o.say("send-and-die 100000");
        o.child.wait().unwrap();
        let (c, from) = accept4(l, 0).unwrap();
        assert_eq!(from, None);
        assert_eq!(peer_pid(c), o.pid());
        let r = recv(c, 1 << 20, 0).unwrap();
        assert_eq!(r.fds.len(), 1);
        let f = FDS.insert(r.fds[0].clone(), true, 0).unwrap();
        assert_eq!(read_all(f), b"456789");
        close(f);
        let mut data = r.data;
        while let Ok(r) = recv(c, 1 << 20, 0) {
            if r.data.is_empty() {
                break;
            }
            data.extend(r.data);
        }
        assert!(data == pattern(100_000));
        close(c);
        close(l);
    }
}

#[test]
fn a_full_backlog_waits_or_says_so() {
    let mut o = Other::start();
    let n = format!("@{}", name("backlog"));
    let l = listener(SOCK_STREAM, addr(&n), 1);
    o.ok(&format!("connect {SOCK_STREAM} {n}"));
    // The next one waits until there is room.
    o.say(&format!("connect {SOCK_STREAM} {n}"));
    std::thread::sleep(Duration::from_millis(200));
    close(accept4(l, 0).unwrap().0);
    assert_eq!(o.line(), "Ok(())");
    close(accept4(l, 0).unwrap().0);
    close(l);

    o.ok(&format!("bind {SOCK_STREAM} {n}"));
    o.ok("listen 1");
    let first = sock(SOCK_STREAM);
    connect(first, addr(&n)).unwrap();
    let c = sock(SOCK_STREAM | SOCK_NONBLOCK);
    let t = Instant::now();
    assert_eq!(connect(c, addr(&n)), Err(Errno::EAGAIN));
    assert!(t.elapsed() < Duration::from_secs(1));
    // Closed with connections nobody accepted.
    o.ok("close");
    assert_eq!(recv(first, 10, 0).unwrap().data, b"");
    close(first);
    close(c);
}

#[test]
fn shutting_down_the_reader_ends_the_others_writes() {
    let mut o = Other::start();
    let n = format!("@{}", name("deaf"));
    let l = listener(SOCK_STREAM, addr(&n), 1);
    o.ok(&format!("connect {SOCK_STREAM} {n}"));
    let (c, _) = accept4(l, 0).unwrap();
    // Within a process it is the same.
    let [a, b] = socketpair(AF_UNIX, SOCK_STREAM, 0).unwrap();
    with(a, |_, s| s.shutdown(SHUT_RD)).unwrap();
    assert_eq!(send(b, b"x", &[], None), Err(Errno::EPIPE));
    assert_eq!(send(a, b"x", &[], None), Ok(1));
    assert_eq!(now(b).unwrap(), b"x");
    with(a, |_, s| s.shutdown(SHUT_WR)).unwrap();
    assert_ne!(poll(b) & POLLHUP, 0);
    close(a);
    close(b);
    with(c, |_, s| s.shutdown(SHUT_RD)).unwrap();
    assert_eq!(recv(c, 10, 0).unwrap().data, b"");
    assert_eq!(o.ask("write"), "Err(Errno(32))");
    // The other direction is as it was.
    assert_eq!(send(c, b"x", &[], None), Ok(1));
    close(c);
    close(l);
}

#[test]
fn one_process_has_so_many_names_and_waiting_connections() {
    let mut o = Other::start();
    let n = format!("@{}", name("many"));
    let e = Errno::ENOMEM;
    let want = format!("{:?}", [(256, e), (256, e)]);
    assert_eq!(o.ask(&format!("names {n}")), want);
    o.ok(&format!("bind {SOCK_STREAM} {n}"));
    o.ok("listen 4096");
    let mut all = Vec::new();
    let e = loop {
        let c = sock(SOCK_STREAM | SOCK_NONBLOCK);
        match connect(c, addr(&n)) {
            Ok(()) => all.push(c),
            Err(e) => break e,
        }
    };
    assert_eq!((all.len(), e), (128, Errno::EAGAIN));
    // Its end is the end of all of them.
    o.say("die");
    for c in all {
        until("the end", || now(c) == Ok(Vec::new()));
        close(c);
    }
}

/// Names come and go in both processes at once: one has it at a time, and a
/// name that was closed is free at once.
#[test]
fn one_name_in_two_processes() {
    let mut others = [Other::start(), Other::start()];
    let n = format!("@{}", name("race"));
    let bind_it = format!("bind {SOCK_STREAM} {n}");
    for _ in 0..50 {
        others.iter_mut().for_each(|o| o.say(&bind_it));
        let r: Vec<String> = others.iter_mut().map(Other::line).collect();
        let won = r.iter().filter(|r| *r == "Ok(())").count();
        assert_eq!(won, 1, "{r:?}");
        others.iter_mut().for_each(|o| o.ok("close"));
        close(listener(SOCK_STREAM, addr(&n), 1));
    }
    // Another app has names of its own.
    let l = listener(SOCK_STREAM, addr(&n), 1);
    let mut stranger = Other::in_scope(&format!("{}-other", scope()));
    assert_eq!(
        stranger.ask(&format!("connect {SOCK_STREAM} {n}")),
        "Err(Errno(111))"
    );
    stranger.ok(&bind_it);
    close(l);
}

/// Connections while the socket behind the name closes: each works or is
/// refused, and nothing hangs.
#[test]
fn connecting_to_a_socket_that_closes() {
    let mut o = Other::start();
    let n = format!("@{}", name("closing"));
    for i in 0..60 {
        o.ok(&format!("bind {SOCK_STREAM} {n}"));
        o.ok("listen 8");
        let c = sock(SOCK_STREAM);
        o.say("close");
        if i % 3 > 0 {
            std::thread::sleep(Duration::from_micros(i * 10));
        }
        match connect(c, addr(&n)) {
            Ok(()) => assert_eq!(recv(c, 10, 0).unwrap().data, b""),
            Err(e) => assert_eq!(e, Errno::ECONNREFUSED),
        }
        assert_eq!(o.line(), "Ok(())");
        close(c);
    }
}
