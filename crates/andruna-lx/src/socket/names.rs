//! Names of sockets between the processes of an app (ADR 0272).
//!
//! There is no table of names. The socket that has a name is the server of a
//! Windows pipe whose name is made from it, its *door*: Windows gives the
//! name to one process only, takes it back when that process closes it or
//! ends in any way, and keeps it in the directory of the app's AppContainer,
//! where no other app can look, connect or take a name.
//!
//! Who connects opens the door and says what kind of socket it is and which
//! pipe it made for the connection ([`super::wire::Hello`]). A thread of the
//! process behind the door opens that pipe, queues the connection as
//! Linux's `connect` does, and answers. Who the other process is, each side
//! asks Windows, not the other.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use andruna_seqpacket::named::{Instance, Opened, Stop};
use andruna_seqpacket::{Error, Send, SeqPacket};

use super::wire::{Answer, Hello};
use super::{Inner, Name, channel};
use crate::errno::{Errno, SysResult};
use crate::util::lock;
use crate::waitq;

/// The names this process may have at a time; each has a thread.
const MAX_NAMES: usize = 256;
/// What the pipe of a door holds: greetings are short.
const DOOR: u32 = 8192;
/// How long a door listens to one who opened it and says nothing.
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 1 });
/// How long a call waits for the process behind a door, which answers at
/// once unless it is stopped.
const ANSWER: Duration = Duration::from_secs(5);
/// The same for a call that may not wait.
const ANSWER_NOW: Duration = Duration::from_secs(1);
/// How soon a full queue is looked at again; then less often.
const AGAIN: Duration = Duration::from_millis(5);

/// What a name is the name of, for looking it up.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Key {
    /// The file of a path: its volume and file id. A file that takes the
    /// place of another has another name, as on Linux.
    File(u64, u64),
    Abstract(Vec<u8>),
}

static SCOPE: OnceLock<String> = OnceLock::new();

/// Makes the names of this process's sockets known to the other processes
/// of the app `scope` (its package), and theirs to this one. Once; later
/// calls do nothing. Before it, a process knows its own names only.
pub fn join(scope: &str) {
    let _ = SCOPE.set(scope.to_string());
}

/// The scope of [`join`], for a child process of this one.
pub(crate) fn scope() -> Option<&'static str> {
    SCOPE.get().map(String::as_str)
}

/// The name of the pipe behind `key`: a digest, because a socket's name may
/// have any bytes, be longer than a pipe's, and is nobody else's business.
fn door_name(scope: &str, key: &Key) -> SysResult<String> {
    let mut b = (scope.len() as u64).to_le_bytes().to_vec();
    b.extend_from_slice(scope.as_bytes());
    match key {
        Key::File(volume, id) => {
            b.push(1);
            b.extend_from_slice(&volume.to_le_bytes());
            b.extend_from_slice(&id.to_le_bytes());
        }
        Key::Abstract(n) => {
            b.push(2);
            b.extend_from_slice(n);
        }
    }
    Ok(format!(
        "andruna-socket-1-{}",
        hex(&crate::sys::hash::sha256(&b)?)
    ))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn connection_name(nonce: &[u8; 16]) -> String {
    format!("andruna-connection-1-{}", hex(nonce))
}

static NAMES: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
struct Shared {
    name: String,
    stop: Stop,
    stopped: AtomicBool,
    /// The one who is at the door.
    guest: Mutex<Option<Arc<SeqPacket>>>,
}

/// The door of a name this process has; dropping it gives the name back.
#[derive(Debug)]
pub(super) struct Door {
    shared: Arc<Shared>,
    /// Until [`Door::open`].
    first: Option<Instance>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Door {
    /// Takes the name for this process; `EADDRINUSE` when a process of the
    /// app has it, `None` when this process has not joined.
    pub(super) fn claim(key: &Key) -> SysResult<Option<Door>> {
        match scope() {
            Some(s) => Self::claim_in(s, key).map(Some),
            None => Ok(None),
        }
    }

    fn claim_in(scope: &str, key: &Key) -> SysResult<Door> {
        let name = door_name(scope, key)?;
        let stop = Stop::new().map_err(|_| Errno::ENOMEM)?;
        let first = Instance::claim(&name, DOOR)
            .map_err(|_| Errno::ENOMEM)?
            .ok_or(Errno::EADDRINUSE)?;
        if NAMES.fetch_add(1, Ordering::SeqCst) >= MAX_NAMES {
            NAMES.fetch_sub(1, Ordering::SeqCst);
            return Err(Errno::ENOMEM);
        }
        Ok(Door {
            shared: Arc::new(Shared {
                name,
                stop,
                stopped: AtomicBool::new(false),
                guest: Mutex::new(None),
            }),
            first: Some(first),
            thread: None,
        })
    }

    /// Lets others in, for the socket `to`.
    pub(super) fn open(&mut self, to: Weak<Inner>) -> SysResult<()> {
        let Some(first) = self.first.take() else {
            return Ok(());
        };
        let s = self.shared.clone();
        let t = std::thread::Builder::new()
            .name("lx-local-door".into())
            .stack_size(256 * 1024)
            .spawn(move || s.run(first, &to))
            .map_err(|_| Errno::ENOMEM)?;
        self.thread = Some(t);
        Ok(())
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.stop.set();
        if let Some(g) = &*lock(&self.shared.guest) {
            g.shutdown();
        }
        // The name is free when this returns.
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        NAMES.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Shared {
    fn run(&self, first: Instance, to: &Weak<Inner>) {
        let mut door = first;
        while !self.stopped.load(Ordering::SeqCst) {
            if door.accept(Some(&self.stop), None).is_err() {
                if self.stopped.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(AGAIN);
                continue;
            }
            // The next instance first: the name is never without one.
            let Ok(next) = Instance::another(&self.name, DOOR) else {
                door.disconnect();
                std::thread::sleep(AGAIN);
                continue;
            };
            if let Ok(guest) = std::mem::replace(&mut door, next).into_pipe() {
                self.serve(Arc::new(guest), to);
            }
        }
    }

    fn serve(&self, guest: Arc<SeqPacket>, to: &Weak<Inner>) {
        *lock(&self.guest) = Some(guest.clone());
        if !self.stopped.load(Ordering::SeqCst)
            && let Ok(m) = guest.recv(Some(PATIENCE))
            && let Some(h) = Hello::parse(&m)
        {
            let a = match (guest.peer_pid(), to.upgrade()) {
                (Ok(pid), Some(s)) => s.knock(h, pid),
                _ => Answer::Refused,
            };
            // The answer waits in the pipe after this end is closed.
            let _ = guest.send(&[a as u8], Send::NonBlock);
        }
        *lock(&self.guest) = None;
    }
}

/// The pipe for a connection that the process `pid` made. `None` when that
/// process is gone, or did not make it.
pub(super) fn answer_call(nonce: &[u8; 16], pid: u32) -> Option<SeqPacket> {
    match SeqPacket::open(&connection_name(nonce)) {
        Ok(Opened::Pipe(p)) if p.peer_pid().ok() == Some(pid) => Some(p),
        _ => None,
    }
}

/// Connects to the socket with the name `key` in another process of the
/// app: the pipe, and that process. Waits while its queue is full, until
/// `deadline`, unless `nonblock`; no lock may be held.
pub(super) fn call(
    key: &Key,
    ty: i32,
    from: Option<&Name>,
    deadline: waitq::Deadline,
    nonblock: bool,
) -> SysResult<(SeqPacket, u32)> {
    call_in(
        scope().ok_or(Errno::ECONNREFUSED)?,
        key,
        ty,
        from,
        deadline,
        nonblock,
    )
}

fn call_in(
    scope: &str,
    key: &Key,
    ty: i32,
    from: Option<&Name>,
    deadline: waitq::Deadline,
    nonblock: bool,
) -> SysResult<(SeqPacket, u32)> {
    let door = door_name(scope, key)?;
    let patience = if nonblock { ANSWER_NOW } else { ANSWER };
    let mut silent = Instant::now();
    let mut pause = AGAIN;
    loop {
        let guest = match SeqPacket::open(&door).map_err(|_| Errno::ECONNREFUSED)? {
            Opened::Pipe(p) => p,
            Opened::None => return Err(Errno::ECONNREFUSED),
            // Others are at the door.
            Opened::Busy if silent.elapsed() < patience => {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            Opened::Busy => return Err(Errno::EAGAIN),
        };
        match knock_at(&guest, ty, from, patience)? {
            Ok(c) => return Ok(c),
            Err(Answer::Full) if !nonblock => {}
            Err(Answer::Full) => return Err(Errno::EAGAIN),
            Err(Answer::Type) => return Err(Errno::EPROTOTYPE),
            Err(_) => return Err(Errno::ECONNREFUSED),
        }
        drop(guest);
        // Room there wakes nobody here.
        let now = crate::time::monotonic_ns();
        if deadline.is_some_and(|d| d <= now) {
            return Err(Errno::EAGAIN);
        }
        let again = now + pause.as_nanos() as i128;
        pause = (pause * 2).min(AGAIN * 8);
        let r: SysResult<()> =
            waitq::wait_until(Some(deadline.map_or(again, |d| d.min(again))), || Ok(None));
        if r == Err(Errno::EINTR) {
            return Err(Errno::EINTR);
        }
        silent = Instant::now();
    }
}

fn knock_at(
    guest: &SeqPacket,
    ty: i32,
    from: Option<&Name>,
    patience: Duration,
) -> SysResult<Result<(SeqPacket, u32), Answer>> {
    let mut nonce = [0u8; 16];
    crate::sys::random::fill(&mut nonce)?;
    let mine = Instance::claim(&connection_name(&nonce), channel::PIPE)
        .ok()
        .flatten()
        .ok_or(Errno::ENOMEM)?;
    let hello = Hello {
        ty,
        nonce,
        from: from.cloned(),
    };
    let gone = |_| Errno::ECONNREFUSED;
    guest.send(&hello.encode(), Send::NonBlock).map_err(gone)?;
    let answer = match guest.recv(Some(patience)) {
        Ok(a) => Answer::parse(&a).ok_or(Errno::ECONNREFUSED)?,
        // The process behind the door is stopped.
        Err(Error::Timeout) => return Err(Errno::EAGAIN),
        Err(_) => return Err(Errno::ECONNREFUSED),
    };
    if answer != Answer::Welcome {
        return Ok(Err(answer));
    }
    // It opened the pipe before it answered, and may be done with it.
    mine.was_opened().map_err(|_| Errno::ECONNREFUSED)?;
    let pipe = mine.into_pipe().map_err(|_| Errno::ENOMEM)?;
    let pid = pipe.peer_pid().map_err(|_| Errno::ECONNREFUSED)?;
    if guest.peer_pid().ok() != Some(pid) {
        return Err(Errno::ECONNREFUSED);
    }
    Ok(Ok((pipe, pid)))
}

#[cfg(test)]
mod tests {
    use super::super::wire::{self, Frame};
    use super::super::*;
    use super::*;

    /// A listening socket behind the door of `key` in an app of the test's
    /// own; the process itself has joined none.
    struct Server {
        inner: Arc<Inner>,
        socket: Socket,
        _door: Door,
    }

    fn serve(scope: &str, key: &Key, ty: i32, backlog: usize) -> SysResult<Server> {
        let inner = Inner::new(ty);
        let mut door = Door::claim_in(scope, key)?;
        {
            let mut st = lock(&inner.state);
            st.name = Some(Name::Abstract(b"server".to_vec()));
            st.backlog = (backlog > 0).then(|| (VecDeque::new(), backlog));
        }
        door.open(Arc::downgrade(&inner))?;
        Ok(Server {
            socket: Socket::of(inner.clone()),
            inner,
            _door: door,
        })
    }

    impl Server {
        /// The next connection, as `accept` gives it.
        fn accept(&self) -> (OpenFile, Socket) {
            let s = lock(&self.inner.state)
                .backlog
                .as_mut()
                .and_then(|(q, _)| q.pop_front())
                .expect("a connection");
            (file(), Socket::of(s))
        }
    }

    fn file() -> OpenFile {
        OpenFile::new(Box::new(Socket::of(Inner::new(SOCK_STREAM))), O_RDWR)
    }

    fn scope_of(test: &str) -> String {
        format!("test.{test}.{}", std::process::id())
    }

    fn key(n: usize) -> Key {
        Key::Abstract(format!("name {n}").into_bytes())
    }

    /// A raw connection: what is behind it can say anything.
    fn raw(scope: &str, key: &Key, ty: i32) -> SysResult<SeqPacket> {
        call_in(scope, key, ty, None, None, true).map(|(p, pid)| {
            assert_eq!(pid, std::process::id());
            p
        })
    }

    fn until(what: &str, mut ok: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !ok() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_name_is_one_socket_s_and_free_after_it() {
        let scope = scope_of("claims");
        let refused = || raw(&scope, &key(0), SOCK_STREAM).err();
        assert_eq!(refused(), Some(Errno::ECONNREFUSED));
        let all: Vec<Server> = (0..20)
            .map(|n| serve(&scope, &key(n), SOCK_STREAM, 2).unwrap())
            .collect();
        for n in 0..20 {
            assert_eq!(
                Door::claim_in(&scope, &key(n)).err(),
                Some(Errno::EADDRINUSE)
            );
            raw(&scope, &key(n), SOCK_STREAM).unwrap();
        }
        // The same name in another app, and one that only looks alike.
        let other = scope_of("claims-other");
        assert!(raw(&other, &key(0), SOCK_STREAM).is_err());
        drop(Door::claim_in(&other, &key(0)).unwrap());
        assert_ne!(
            door_name("a", &Key::Abstract(b"bc".to_vec())).unwrap(),
            door_name("ab", &Key::Abstract(b"c".to_vec())).unwrap()
        );
        drop(all);
        assert_eq!(refused(), Some(Errno::ECONNREFUSED));
        for n in 0..20 {
            drop(Door::claim_in(&scope, &key(n)).unwrap());
        }
    }

    #[test]
    fn threads_that_want_one_name() {
        let scope = &scope_of("race");
        let held = &AtomicUsize::new(0);
        let won = &AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..6 {
                s.spawn(move || {
                    for _ in 0..200 {
                        // Callers come all the time too.
                        let _ = raw(scope, &key(0), SOCK_STREAM);
                        let Ok(server) = serve(scope, &key(0), SOCK_STREAM, 1) else {
                            continue;
                        };
                        assert_eq!(held.fetch_add(1, Ordering::SeqCst), 0);
                        won.fetch_add(1, Ordering::SeqCst);
                        held.fetch_sub(1, Ordering::SeqCst);
                        drop(server);
                    }
                });
            }
        });
        assert!(won.load(Ordering::SeqCst) > 0);
        drop(Door::claim_in(scope, &key(0)).unwrap());
    }

    #[test]
    fn a_door_answers_what_the_socket_is() {
        let scope = scope_of("answers");
        let s = serve(&scope, &key(0), SOCK_STREAM, 1).unwrap();
        let call = |ty| raw(&scope, &key(0), ty).err();
        assert_eq!(call(SOCK_SEQPACKET), Some(Errno::EPROTOTYPE));
        assert_eq!(call(SOCK_STREAM), None);
        assert_eq!(call(SOCK_STREAM), Some(Errno::EAGAIN), "full");
        // One that may wait does, until its time is over.
        let end = Some(crate::time::monotonic_ns() + 50_000_000);
        let r = call_in(&scope, &key(0), SOCK_STREAM, None, end, false);
        assert_eq!(r.err(), Some(Errno::EAGAIN));
        drop(s.accept());
        assert_eq!(call(SOCK_STREAM), None);
        lock(&s.inner.state).backlog = None;
        assert_eq!(call(SOCK_STREAM), Some(Errno::ECONNREFUSED));
    }

    /// Greetings that are none, from ones who go away or say nothing.
    #[test]
    fn bad_guests_do_not_keep_the_door() {
        let scope = scope_of("guests");
        let s = serve(&scope, &key(0), SOCK_STREAM, 8).unwrap();
        let door = door_name(&scope, &key(0)).unwrap();
        let knock = || loop {
            match SeqPacket::open(&door).unwrap() {
                Opened::Pipe(p) => return p,
                Opened::Busy => std::thread::sleep(Duration::from_millis(1)),
                Opened::None => panic!("no door"),
            }
        };
        let hello = Hello {
            ty: SOCK_STREAM,
            nonce: [7; 16],
            from: None,
        };
        // A connection nobody made, and what is no greeting.
        let g = knock();
        g.send(&hello.encode(), Send::NonBlock).unwrap();
        let a = g.recv(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(Answer::parse(&a), Some(Answer::Refused));
        for bad in [&b"\xff\xff\xff"[..], &[0; 8000], b"\x01"] {
            let g = knock();
            g.send(bad, Send::NonBlock).unwrap();
            assert!(g.recv(Some(Duration::from_secs(5))).is_err());
        }
        // Gone before a word, and right after.
        drop(knock());
        let g = knock();
        g.send(&hello.encode(), Send::NonBlock).unwrap();
        drop(g);
        // One who says nothing holds up the next for a moment only.
        let silent = knock();
        let from = Instant::now();
        let r = call_in(&scope, &key(0), SOCK_STREAM, None, None, false);
        assert!(r.is_ok());
        assert!(from.elapsed() < PATIENCE * 2);
        drop(silent);
        // And does not hold up the end of the name.
        let _silent = knock();
        let from = Instant::now();
        drop(s);
        assert!(from.elapsed() < PATIENCE, "{:?}", from.elapsed());
    }

    /// What a server sends before it closes at once arrives, also when that
    /// is before the call here returned.
    #[test]
    fn a_server_that_is_done_at_once() {
        let scope = &scope_of("quick");
        let s = &serve(scope, &key(0), SOCK_STREAM, 8).unwrap();
        let end = &AtomicBool::new(false);
        std::thread::scope(|t| {
            t.spawn(move || {
                while !end.load(Ordering::SeqCst) {
                    let next = lock(&s.inner.state).backlog.as_mut().unwrap().0.pop_front();
                    if let Some(c) = next.map(Socket::of) {
                        c.send(&file(), b"bye", SendAnc::default(), None, 0)
                            .unwrap();
                    }
                }
            });
            let mut bad = Vec::new();
            for _ in 0..500 {
                // Waits: the tests of this process share its connections.
                let got = call_in(scope, &key(0), SOCK_STREAM, None, None, false)
                    .map(|(p, _)| p.recv(Some(Duration::from_secs(5))));
                if !matches!(&got, Ok(Ok(m)) if m.ends_with(b"bye")) {
                    bad.push(got);
                }
            }
            end.store(true, Ordering::SeqCst);
            assert!(bad.is_empty(), "{bad:?}");
        });
    }

    /// Senders that are gone take nothing from the process's connections,
    /// also while nobody else comes to the socket.
    #[test]
    fn a_dead_sender_gives_its_place_back() {
        let scope = scope_of("dead");
        let s = serve(&scope, &key(0), SOCK_DGRAM, 0).unwrap();
        let all: Vec<SeqPacket> = (0..5)
            .map(|_| raw(&scope, &key(0), SOCK_DGRAM).unwrap())
            .collect();
        let used = || {
            let q: Vec<QueueRef> = lock(&s.inner.senders).clone();
            q.iter()
                .filter(|q| lock(q).remote.as_ref().unwrap().0.counted())
                .count()
        };
        assert_eq!(used(), 5);
        drop(all);
        until("the places", || used() == 0);
    }

    /// Frames no lx sends: the connection ends, with what was good before.
    #[test]
    fn a_peer_that_breaks_the_rules_is_cut_off() {
        let scope = scope_of("rules");
        let s = serve(&scope, &key(0), SOCK_SEQPACKET, 8).unwrap();
        let data = |more: u8, b: &[u8]| {
            let mut f = wire::head(None, &[]);
            f[1] = more;
            f.extend_from_slice(b);
            f
        };
        let rest = vec![1, 0, b'x'];
        let bad: [Vec<Vec<u8>>; 4] = [
            vec![vec![99]],
            // More of nothing; a new one inside one.
            vec![rest],
            vec![data(1, b"a"), data(0, b"b")],
            // Far more than may be on its way.
            (0..20).map(|_| data(0, &[0; 30_000])).collect(),
        ];
        for (i, frames) in bad.iter().enumerate() {
            let p = raw(&scope, &key(0), SOCK_SEQPACKET).unwrap();
            let (f, c) = s.accept();
            p.send(&data(0, b"good"), Send::NonBlock).unwrap();
            for b in frames {
                // The last ones may find the pipe closed or full.
                let _ = p.send(b, Send::NonBlock);
            }
            until("the end there", || {
                matches!(p.recv(Some(Duration::ZERO)), Err(Error::Closed))
            });
            assert_eq!(c.recv(&f, 100, 0).unwrap().data, b"good", "{i}");
            let mut n = 0;
            loop {
                let r = c.recv(&f, 100, 0).unwrap();
                if r.data.is_empty() {
                    break;
                }
                n += 1;
            }
            assert!(n <= wire::MOST / 30_000, "{i}: {n}");
            let r = c.send(&f, b"x", SendAnc::default(), None, MSG_NOSIGNAL);
            assert_eq!(r, Err(Errno::EPIPE), "{i}");
        }
        // Credit for more than was sent gives no larger window.
        let p = raw(&scope, &key(0), SOCK_SEQPACKET).unwrap();
        let (f, c) = s.accept();
        p.send(&Frame::Read(u32::MAX).encode(), Send::NonBlock)
            .unwrap();
        let send = || {
            let m = [0; 10_000];
            c.send(&f, &m, SendAnc::default(), None, MSG_DONTWAIT)
        };
        let n = (0..100).take_while(|_| send().is_ok()).count();
        assert_eq!(n, WINDOW / (10_000 + wire::overhead(0)));
        assert_eq!(send(), Err(Errno::EAGAIN));
        // Waiting for room with a descriptor ends when nobody reads there.
        let [r, w] = crate::pipe::pipe2(0).unwrap();
        let anc = || SendAnc {
            fds: vec![FDS.get(r).unwrap()],
        };
        let limit = [2i64.to_ne_bytes(), 0i64.to_ne_bytes()].concat();
        c.setsockopt(SOL_SOCKET, SO_SNDTIMEO, &limit).unwrap();
        std::thread::scope(|t| {
            let t = t.spawn(|| c.send(&f, &[0; 10_000], anc(), None, MSG_NOSIGNAL));
            std::thread::sleep(Duration::from_millis(50));
            p.send(&Frame::Deaf.encode(), Send::NonBlock).unwrap();
            assert_eq!(t.join().unwrap(), Err(Errno::EPIPE));
        });
        for fd in [r, w] {
            crate::fs::close(fd).unwrap();
        }
        // Many ends and none: who takes them is not kept.
        for _ in 0..1000 {
            let _ = p.send(&Frame::Deaf.encode(), Send::NonBlock);
        }
        assert_eq!(
            c.recv(&f, 1, MSG_DONTWAIT).map(|r| r.len),
            Err(Errno::EAGAIN)
        );
        assert_eq!(send(), Err(Errno::EPIPE));
        drop(s.socket);
    }
}
