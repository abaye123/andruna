//! Sockets connected to another process: an `AF_UNIX`, `SOCK_SEQPACKET`
//! socket whose peer is an end of an `andruna_seqpacket::SeqPacket` (a
//! message-mode pipe) held by another Windows process (ADR 0053).
//!
//! This is how a guest process gets its end of an `InputChannel` from the
//! compositor: the guest sees an ordinary socket descriptor (`send`,
//! `recv`, `sendmsg`, `poll`, `epoll`, `fcntl` behave as for a socket
//! pair), and two host threads move messages between the pipe and the
//! socket's peer inside lx:
//!
//! - the reader takes each message from the pipe and queues it for the
//!   guest, blocking while the guest's receive queue is full (so the
//!   pipe fills and the remote sender sees `WOULD_BLOCK`, as with a
//!   socket buffer);
//! - the writer takes each message the guest sends and writes it to the
//!   pipe.
//!
//! The remote end closing is seen by the guest as its peer closing (a
//! `recv` of 0 bytes, `POLLIN | POLLRDHUP | POLLHUP`) once the queued
//! messages are read; the guest closing its descriptor closes the pipe.
//!
//! The threads start at the first use of the descriptor. A process that only
//! passes it on (the system server) passes the pipe itself, untouched.
//!
//! # Passing on an end of this process
//!
//! An end of a socket pair of this process becomes such a socket when
//! Binder passes it to another process ([`export`], ADR 0260), as the
//! status channel of `ParcelFileDescriptor.createReliablePipe`. Both sides
//! are lx then, and speak the frames of [`Framed`], for what a pipe between
//! two pairs of threads would lose:
//!
//! - *Order between channels.* A reliable pipe's status is sent before its
//!   data ends, and who read the end looks for the status without waiting.
//!   So a receive that would not wait and finds nothing asks the other side
//!   for all that was sent there before ([`Framed::settle`]).
//! - *The copies of an end.* The sender may keep its own copy of the end.
//!   The passed one closing does not close that, and messages for a passed
//!   end that nobody used come back.
//!
//! # Streams from sysd
//!
//! A Bluetooth socket (ADR 0268) is a stream, and one that listens passes
//! the connections it takes as descriptors. sysd holds the other end of such
//! a pipe ([`Kind::Stream`]). What it sends starts with a byte: [`BYTES`] of
//! the stream, or [`PASSED`], the number under which it keeps a handle for
//! this process and then the bytes that the descriptor comes with. The
//! handle is fetched through the Binder device ([`set_taker`]); a number
//! alone gives nothing to who makes one up. What the guest sends has no such
//! byte.
//!
//! # Deviations from a socket pair
//!
//! - Descriptors cannot be sent over such a socket (`SCM_RIGHTS` data is
//!   sent, the descriptors are dropped); `InputChannel` sends none.
//! - Credentials (`SO_PEERCRED`) are this process's own.
//! - A message over [`MAX_FRAMED`] bytes ends such a channel.

use std::os::windows::io::{OwnedHandle, RawHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_seqpacket::{Error, Send, SeqPacket};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, OpenFile};
use crate::linux::fcntl::O_RDWR;
use crate::linux::poll::POLLRDHUP;
use crate::socket::{
    MSG_NOSIGNAL, SHUT_RDWR, SHUT_WR, SOCK_SEQPACKET, SOCK_STREAM, SendAnc, Socket, pair_objects,
};
use crate::util::lock;
use crate::waitq;

/// What a pipe between processes carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Each message is one of the socket (an `InputChannel`, a display event
    /// connection).
    Plain,
    /// The frames of [`Framed`].
    Framed,
    /// A stream whose other end is sysd's.
    Stream,
}

/// First byte of a message of a [`Kind::Stream`].
pub const BYTES: u8 = 0;
pub const PASSED: u8 = 1;

/// Gets the handle that sysd keeps for this process under a number, once.
pub type Taker = fn(u128) -> Option<(OwnedHandle, Kind)>;

static TAKER: std::sync::OnceLock<Taker> = std::sync::OnceLock::new();

/// Set by the Binder device, which has the way to sysd.
pub fn set_taker(t: Taker) {
    let _ = TAKER.set(t);
}

/// The pipe behind a guest's socket until it is used.
#[derive(Debug)]
pub struct HostEnd {
    /// The pipe, what it carries and the peer of the guest's socket.
    unused: Mutex<Option<(OwnedHandle, Kind, Box<Socket>)>>,
}

impl HostEnd {
    /// Connects the guest's socket and the pipe. When that fails the peer
    /// is dropped, which the guest sees as its peer having closed.
    ///
    /// Only the threads touch the pipe: whoever sent it can make every call
    /// on it wait. The other side has to know that the end is in use before
    /// anything the caller does next, so that is waited for, with a limit.
    pub(crate) fn start(&self) {
        let Some((h, kind, bridge)) = lock(&self.unused).take() else {
            return;
        };
        let bridge = Arc::new(OpenFile::new(bridge, O_RDWR));
        let told = Arc::new(AtomicBool::new(false));
        let t = Told(told.clone());
        let r = spawn("lx-hostsock-wr", move || {
            let Ok(pipe) = SeqPacket::from_handle(h) else {
                return;
            };
            match kind {
                Kind::Plain | Kind::Stream => start_plain(Arc::new(pipe), bridge, kind),
                Kind::Framed => {
                    let f = Framed::new(pipe, &bridge, true);
                    // It may be gone already, and what it sent still be here.
                    let _ = f.send(&[STARTED]);
                    drop(t);
                    f.run(bridge);
                }
            }
        });
        if r.is_ok() && kind == Kind::Framed {
            let end = waitq::deadline_in(Some(SETTLE_WAIT.as_nanos() as i128));
            wait(end, || told.load(Ordering::SeqCst));
        }
    }
}

/// Says that the other side was told, also when it cannot be.
struct Told(Arc<AtomicBool>);

impl Drop for Told {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        waitq::notify();
    }
}

/// Waits until `done`, signals or not; false when `end` came first.
fn wait(end: waitq::Deadline, done: impl Fn() -> bool) -> bool {
    loop {
        match waitq::wait_until(end, || Ok(done().then_some(()))) {
            Ok(()) => return true,
            Err(Errno::EINTR) if end.is_none_or(|e| crate::time::monotonic_ns() < e) => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
}

/// Installs a descriptor for the guest end of `pipe` (at the lowest free
/// number not below `min_fd`).
pub fn adopt(pipe: SeqPacket, cloexec: bool, min_fd: usize) -> SysResult<i32> {
    adopt_handle(pipe.into_handle(), Kind::Plain, cloexec, min_fd)
}

/// [`adopt`] for a handle received from another process (inherited or
/// duplicated into this one). Nothing is asked of the handle before the
/// descriptor is used: whoever sent it can make every call on it wait. A
/// handle that is no sequenced-packet pipe is then a socket whose peer has
/// closed.
pub fn adopt_handle(
    handle: OwnedHandle,
    kind: Kind,
    cloexec: bool,
    min_fd: usize,
) -> SysResult<i32> {
    FDS.insert(adopt_file(handle, kind), cloexec, min_fd)
}

/// [`adopt_handle`] without a descriptor number yet.
pub(crate) fn adopt_file(handle: OwnedHandle, kind: Kind) -> Arc<OpenFile> {
    let ty = if kind == Kind::Stream {
        SOCK_STREAM
    } else {
        SOCK_SEQPACKET
    };
    let (guest, bridge) = pair_objects(ty);
    let guest = guest.with_host(HostEnd {
        unused: Mutex::new(Some((handle, kind, Box::new(bridge)))),
    });
    Arc::new(OpenFile::new(Box::new(guest), O_RDWR))
}

/// Whether a handle this process was given by one it trusts is a
/// sequenced-packet pipe end, to be installed with [`adopt_handle`].
pub fn is_host_socket_handle(h: RawHandle) -> bool {
    andruna_seqpacket::is_seqpacket(h)
}

/// The handle to pass to another process in place of `file`, a connected
/// `SOCK_SEQPACKET` socket, and what it carries; `None` for other files. A
/// socket that came from another process and was not used is passed as it
/// came. For any other, threads here stand for the end that was passed.
pub fn export(file: &OpenFile) -> Option<(OwnedHandle, Kind)> {
    let s = file.downcast::<Socket>()?;
    if let Some(h) = s.host()
        && let Some((h, kind, _)) = &*lock(&h.unused)
    {
        return Some((h.try_clone().ok()?, *kind));
    }
    if s.ty() != SOCK_SEQPACKET || !s.has_peer() {
        return None;
    }
    let (here, there) = SeqPacket::pair().ok()?;
    let bridge = Arc::new(OpenFile::new(Box::new(s.another()), O_RDWR));
    let f = Framed::new(here, &bridge, false);
    spawn("lx-hostsock-wr", move || f.run(bridge)).ok()?;
    Some((there.into_handle(), Kind::Framed))
}

fn bridge_socket(f: &OpenFile) -> &Socket {
    f.downcast::<Socket>().expect("bridge end is a socket")
}

fn spawn(name: &str, f: impl FnOnce() + std::marker::Send + 'static) -> SysResult<()> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .map(|_| ())
        .map_err(|_| Errno::EAGAIN)
}

/// Moves messages between `pipe` and the socket `bridge`, with one more
/// thread, until one of them closes.
fn start_plain(pipe: Arc<SeqPacket>, bridge: Arc<OpenFile>, kind: Kind) {
    let (p, b) = (pipe.clone(), bridge.clone());
    if spawn("lx-hostsock-rd", move || read_loop(&p, &b, kind)).is_ok() {
        write_loop(&pipe, &bridge);
    }
}

/// The bytes and the descriptor of a message of a [`Kind::Stream`]; `None`
/// for one that brings nothing.
fn of_stream(m: &[u8]) -> Option<(&[u8], SendAnc)> {
    match m.split_first()? {
        (&BYTES, rest) => Some((rest, SendAnc::default())),
        (&PASSED, rest) => {
            let (number, bytes) = rest.split_first_chunk::<16>()?;
            let (handle, kind) = TAKER.get()?(u128::from_le_bytes(*number))?;
            let fds = vec![adopt_file(handle, kind)];
            Some((bytes, SendAnc { fds }))
        }
        _ => None,
    }
}

fn read_loop(pipe: &SeqPacket, bridge: &OpenFile, kind: Kind) {
    let s = bridge_socket(bridge);
    loop {
        match pipe.recv(None) {
            Ok(m) => {
                let (bytes, anc) = if kind == Kind::Stream {
                    match of_stream(&m) {
                        Some(([], _)) => continue,
                        Some(p) => p,
                        None => continue,
                    }
                } else {
                    (&m[..], SendAnc::default())
                };
                if s.send(bridge, bytes, anc, None, MSG_NOSIGNAL).is_err() {
                    // The guest closed its end.
                    break;
                }
            }
            Err(Error::TooLarge) => continue,
            Err(_) => break,
        }
    }
    // The remote end is gone: shut the bridge both ways, so the writer
    // stops too and the bridge socket closes. The guest then sees its peer
    // closed (POLLHUP, as on Linux when the other end of a socket pair is
    // closed; the framework's Looper callback disposes the channel on it)
    // after the messages already queued.
    let _ = s.shutdown(SHUT_RDWR);
}

fn write_loop(pipe: &SeqPacket, bridge: &OpenFile) {
    let s = bridge_socket(bridge);
    while let Ok(r) = s.recv(bridge, andruna_seqpacket::MAX_MESSAGE, 0) {
        if r.data.is_empty() && crate::fd::FileOps::poll(s) & POLLRDHUP != 0 {
            break;
        }
        if pipe.send(&r.data, Send::Block).is_err() {
            break;
        }
    }
    // Ends the reader's wait; the pipe closes when both threads are done.
    pipe.shutdown();
}

/// The first byte of a frame. A message of the socket follows.
const DATA: u8 = 0;
/// The end was used in the process it was passed to: always its first frame.
const STARTED: u8 = 1;
/// A number (little-endian `u32`) follows: send what waits, then
/// [`SETTLED`] with it.
const SETTLE: u8 = 2;
const SETTLED: u8 = 3;
/// No more messages follow (`shutdown(SHUT_WR)`), but some may be answered.
const FIN: u8 = 4;

/// The largest message of a [`Framed`] channel.
pub const MAX_FRAMED: usize = andruna_seqpacket::MAX_MESSAGE - 1;

/// How long a call that may not wait does wait for another process.
const SETTLE_WAIT: Duration = Duration::from_secs(1);

/// One side of a passed end, with a thread for each direction. Only they
/// use the pipe, the writer alone sends, and the reader never waits for the
/// writer: so two sides that both have much to send do not wait for each
/// other. They alone own the socket, so that it closes with them.
#[derive(Debug)]
pub struct Framed {
    pipe: SeqPacket,
    /// The other side is in use: what it got is no longer this one's.
    started: AtomicBool,
    /// Sent while it was not.
    unclaimed: Mutex<Vec<Vec<u8>>>,
    /// The reader has taken a frame and not dealt with it.
    taking: AtomicBool,
    /// The socket's peer closed and everything was sent.
    sent_all: AtomicBool,
    stop: AtomicBool,
    threads: AtomicU32,
    /// Both threads are done and the socket was given up.
    over: AtomicBool,
    /// The last [`SETTLE`] wanted here, sent to the other side and answered.
    asked: AtomicU32,
    settled: AtomicU32,
    /// The last one the other side sent, which the writer answers.
    owed: Mutex<Option<u32>>,
    /// The other side did not answer in time: it is not waited for again
    /// until it does.
    silent: AtomicBool,
}

/// What the writer does next.
enum Next {
    Message,
    Ask(u32),
    Answer(u32),
    Fin,
    /// The socket's peer closed.
    Done,
    Stop,
}

impl Framed {
    /// The channel of `bridge`, whose peer can ask it to settle from now
    /// on. `started`: the other side is in use from the first.
    fn new(pipe: SeqPacket, bridge: &OpenFile, started: bool) -> Arc<Framed> {
        let f = Arc::new(Framed {
            pipe,
            started: AtomicBool::new(started),
            unclaimed: Mutex::new(Vec::new()),
            taking: AtomicBool::new(false),
            sent_all: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            threads: AtomicU32::new(2),
            over: AtomicBool::new(false),
            asked: AtomicU32::new(0),
            settled: AtomicU32::new(0),
            owed: Mutex::new(None),
            silent: AtomicBool::new(false),
        });
        bridge_socket(bridge).feeds(Arc::downgrade(&f));
        f
    }

    /// Runs the channel; this thread is its writer.
    fn run(self: Arc<Self>, bridge: Arc<OpenFile>) {
        let f = self;
        let (me, b) = (f.clone(), bridge.clone());
        let r = spawn("lx-hostsock-rd", move || {
            me.read_loop(&b);
            me.end();
            me.ended(b);
        });
        if r.is_err() {
            f.threads.fetch_sub(1, Ordering::SeqCst);
            f.end();
        }
        if f.write_loop(&bridge) {
            f.sent_all.store(true, Ordering::SeqCst);
            // An end nobody used yet still has what was sent to it, so its
            // pipe stays until it is used or closed.
            if f.started.load(Ordering::SeqCst) {
                f.end();
            }
        }
        f.ended(bridge);
    }

    /// Ends both threads.
    fn end(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.pipe.shutdown();
        waitq::notify();
    }

    /// A thread is done. The last one puts what nobody got on the other side
    /// back into the socket, for whoever still has a copy of the end, and
    /// gives the socket up.
    fn ended(&self, bridge: Arc<OpenFile>) {
        if self.threads.fetch_sub(1, Ordering::SeqCst) > 1 {
            return;
        }
        let back = std::mem::take(&mut *lock(&self.unclaimed));
        if !back.is_empty() {
            bridge_socket(&bridge).put_back(back);
        }
        drop(bridge);
        self.over.store(true, Ordering::SeqCst);
        waitq::notify();
    }

    fn numbered(kind: u8, n: u32) -> [u8; 5] {
        let b = n.to_le_bytes();
        [kind, b[0], b[1], b[2], b[3]]
    }

    fn send(&self, frame: &[u8]) -> bool {
        self.pipe.send(frame, Send::Block).is_ok()
    }

    /// Sends the first message that waits; false when that cannot be.
    fn send_message(&self, s: &Socket) -> bool {
        let Some(m) = s.take_message() else {
            return true;
        };
        if m.len() > MAX_FRAMED {
            self.end();
            return false;
        }
        let mut frame = Vec::with_capacity(m.len() + 1);
        frame.push(DATA);
        frame.extend_from_slice(&m);
        if !self.send(&frame) {
            s.put_back(vec![m]);
            return false;
        }
        let mut u = lock(&self.unclaimed);
        if !self.started.load(Ordering::SeqCst) {
            u.push(m);
        }
        true
    }

    /// Returns true when all was sent and the socket's peer closed, and
    /// false when the pipe is done: the reader then ends the channel, after
    /// what the other side sent before.
    fn write_loop(&self, bridge: &OpenFile) -> bool {
        let s = bridge_socket(bridge);
        let (mut asked, mut fin) = (0, false);
        loop {
            let next = waitq::wait_until(None, || {
                let ask = self.asked.load(Ordering::SeqCst);
                Ok(if self.stop.load(Ordering::SeqCst) {
                    Some(Next::Stop)
                } else if ask != asked {
                    Some(Next::Ask(ask))
                } else if let Some(n) = lock(&self.owed).take() {
                    Some(Next::Answer(n))
                } else {
                    match s.waiting() {
                        Some(true) => Some(Next::Message),
                        Some(false) => None,
                        None if s.peer_closed() => Some(Next::Done),
                        None => (!fin).then_some(Next::Fin),
                    }
                })
            });
            let ok = match next {
                Ok(Next::Message) => self.send_message(s),
                Ok(Next::Ask(n)) => {
                    asked = n;
                    self.send(&Self::numbered(SETTLE, n))
                }
                Ok(Next::Answer(n)) => {
                    // What waits now; more may come all the time.
                    let mut ok = true;
                    for _ in 0..s.count_waiting() {
                        ok = ok && self.send_message(s);
                    }
                    ok && self.send(&Self::numbered(SETTLED, n))
                }
                Ok(Next::Fin) => {
                    fin = true;
                    self.send(&[FIN])
                }
                Ok(Next::Done) => return true,
                Err(Errno::EINTR) => {
                    std::thread::sleep(Duration::from_millis(1));
                    true
                }
                Ok(Next::Stop) | Err(_) => false,
            };
            if !ok {
                return false;
            }
        }
    }

    fn read_loop(&self, bridge: &OpenFile) {
        let s = bridge_socket(bridge);
        while self.pipe.wait_message().is_ok() {
            self.taking.store(true, Ordering::SeqCst);
            let Ok(m) = self.pipe.recv(None) else {
                return;
            };
            let number = || Some(u32::from_le_bytes(m.get(1..5)?.try_into().ok()?));
            match m.first() {
                Some(&DATA) => {
                    // Fails when the peer closed. The writer may still be
                    // sending what that one sent before, and ends this.
                    // `EAGAIN`: the app limited its own sends (`SO_SNDTIMEO`),
                    // and this message was accepted already.
                    while s.send(bridge, &m[1..], SendAnc::default(), None, MSG_NOSIGNAL)
                        == Err(Errno::EAGAIN)
                        && !self.stop.load(Ordering::SeqCst)
                    {}
                }
                Some(&STARTED) => {
                    let mut u = lock(&self.unclaimed);
                    self.started.store(true, Ordering::SeqCst);
                    u.clear();
                    drop(u);
                    if self.sent_all.load(Ordering::SeqCst) {
                        return;
                    }
                }
                Some(&SETTLE) => {
                    let Some(n) = number() else { return };
                    *lock(&self.owed) = Some(n);
                    waitq::notify();
                }
                Some(&SETTLED) => {
                    let Some(n) = number() else { return };
                    self.settled.store(n, Ordering::SeqCst);
                    self.silent.store(false, Ordering::SeqCst);
                    waitq::notify();
                }
                Some(&FIN) => {
                    let _ = s.shutdown(SHUT_WR);
                }
                _ => return,
            }
            self.taking.store(false, Ordering::SeqCst);
        }
    }

    /// Whether the end that was passed has been used: the first thing that
    /// gives is a frame. In this order, a frame is seen in the pipe, or
    /// taken, or dealt with.
    fn used(&self) -> bool {
        self.started.load(Ordering::SeqCst)
            || !matches!(self.pipe.has_message(), Ok(false))
            || self.taking.load(Ordering::SeqCst)
            || self.started.load(Ordering::SeqCst)
    }

    /// Waits, for a moment at most, until all that the other process sent
    /// before now is in the queue here. Nothing is waited for while the end
    /// that was passed has not been used.
    pub(crate) fn settle(&self) {
        if self.silent.load(Ordering::SeqCst) || !self.used() {
            return;
        }
        let n = self.asked.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        waitq::notify();
        let end = waitq::deadline_in(Some(SETTLE_WAIT.as_nanos() as i128));
        let done = wait(end, || {
            self.over.load(Ordering::SeqCst)
                || self.settled.load(Ordering::SeqCst).wrapping_sub(n) as i32 >= 0
        });
        if !done {
            self.silent.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::poll::{POLLIN, POLLOUT};
    use std::time::{Duration, Instant};

    fn send(fd: i32, data: &[u8]) -> SysResult<usize> {
        let f = FDS.get(fd)?;
        f.downcast::<Socket>()
            .unwrap()
            .send(&f, data, SendAnc::default(), None, MSG_NOSIGNAL)
    }

    fn recv(fd: i32) -> SysResult<Vec<u8>> {
        let f = FDS.get(fd)?;
        f.downcast::<Socket>()
            .unwrap()
            .recv(&f, 65536, 0)
            .map(|r| r.data)
    }

    fn poll(fd: i32) -> u32 {
        crate::fd::FileOps::poll(FDS.get(fd).unwrap().ops())
    }

    #[test]
    fn guest_socket_talks_to_the_pipe() {
        let (host, remote) = SeqPacket::pair().unwrap();
        let fd = adopt_handle(remote.into_handle(), Kind::Plain, true, 0).unwrap();
        // Not used yet: it would be passed on as it came.
        assert_eq!(export(&FDS.get(fd).unwrap()).unwrap().1, Kind::Plain);
        assert_eq!(poll(fd) & POLLIN, 0);
        assert_ne!(poll(fd) & POLLOUT, 0);

        host.send(b"event 1", Send::Block).unwrap();
        host.send(b"event 2", Send::Block).unwrap();
        assert_eq!(recv(fd).unwrap(), b"event 1");
        assert_eq!(recv(fd).unwrap(), b"event 2");

        send(fd, b"finished").unwrap();
        assert_eq!(
            host.recv(Some(Duration::from_secs(2))).unwrap(),
            b"finished"
        );

        // The host closing its end is a hang-up for the guest.
        drop(host);
        let t = Instant::now();
        loop {
            if poll(fd) & crate::linux::poll::POLLHUP != 0 {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(2));
            std::thread::yield_now();
        }
        assert_eq!(recv(fd).unwrap(), b"");
        FDS.close(fd).unwrap();
    }

    /// A pair whose ends do not wait, as a reliable pipe's.
    fn pair() -> (i32, i32) {
        let (a, b) = pair_objects(SOCK_SEQPACKET);
        let open = |s| {
            let flags = O_RDWR | crate::linux::fcntl::O_NONBLOCK;
            let f = Arc::new(OpenFile::new(Box::new(s), flags));
            FDS.insert(f, true, 0).unwrap()
        };
        (open(a), open(b))
    }

    /// `fd` as another process gets it.
    fn passed(fd: i32) -> i32 {
        let (h, kind) = export(&FDS.get(fd).unwrap()).unwrap();
        let there = adopt_handle(h, kind, true, 0).unwrap();
        let f = FDS.get(there).unwrap();
        f.set_fl(crate::linux::fcntl::O_NONBLOCK);
        there
    }

    fn until(fd: i32, ev: u32) {
        let t = Instant::now();
        while poll(fd) & ev == 0 {
            assert!(t.elapsed() < Duration::from_secs(2));
            std::thread::yield_now();
        }
    }

    #[test]
    fn an_exported_end_of_a_pair_talks_to_its_peer() {
        let (a, b) = pair();
        let relay = passed(a);
        FDS.close(a).unwrap();
        send(b, b"status").unwrap();
        // One that only passes it on takes nothing of it.
        std::thread::sleep(Duration::from_millis(50));
        let there = passed(relay);
        FDS.close(relay).unwrap();
        assert_eq!(recv(there).unwrap(), b"status");
        assert_eq!(recv(there), Err(Errno::EAGAIN));
        send(there, b"answer").unwrap();
        assert_eq!(recv(b).unwrap(), b"answer");
        // Used already, it can be passed on all the same.
        let next = passed(there);
        FDS.close(there).unwrap();
        send(next, b"more").unwrap();
        until(b, POLLIN);
        assert_eq!(recv(b).unwrap(), b"more");
        // What was sent before the close arrives before the end.
        send(b, b"last").unwrap();
        FDS.close(b).unwrap();
        until(next, crate::linux::poll::POLLHUP);
        assert_eq!(recv(next).unwrap(), b"last");
        assert_eq!(recv(next).unwrap(), b"");
        FDS.close(next).unwrap();
    }

    #[test]
    fn a_passed_copy_that_closes_leaves_the_end_open() {
        let (a, b) = pair();
        send(b, b"one").unwrap();
        // Dropped on the way, as when the call that carried it failed.
        let (h, _) = export(&FDS.get(a).unwrap()).unwrap();
        send(b, b"two").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        drop(h);
        let there = {
            let t = Instant::now();
            while lock_threads(b) {
                assert!(t.elapsed() < Duration::from_secs(2));
                std::thread::yield_now();
            }
            passed(a)
        };
        assert_eq!(recv(there).unwrap(), b"one");
        assert_eq!(recv(there).unwrap(), b"two");
        // A used copy that closes: the end is still open here.
        FDS.close(there).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(recv(b), Err(Errno::EAGAIN));
        send(b, b"three").unwrap();
        assert_eq!(recv(a).unwrap(), b"three");
        FDS.close(a).unwrap();
        until(b, crate::linux::poll::POLLHUP);
        assert_eq!(recv(b).unwrap(), b"");
        FDS.close(b).unwrap();
    }

    static KEPT: Mutex<Option<OwnedHandle>> = Mutex::new(None);

    #[test]
    fn a_stream_from_sysd_and_what_it_passes() {
        set_taker(|n| {
            (n == 7)
                .then(|| lock(&KEPT).take())?
                .map(|h| (h, Kind::Stream))
        });
        let (host, remote) = SeqPacket::pair().unwrap();
        let fd = adopt_handle(remote.into_handle(), Kind::Stream, true, 0).unwrap();
        assert_eq!(export(&FDS.get(fd).unwrap()).unwrap().1, Kind::Stream);
        host.send(b"\0\x01\0\0\0", Send::Block).unwrap();
        host.send(b"\0hello world", Send::Block).unwrap();
        // A stream: read in pieces of any size, over messages.
        let mut got = Vec::new();
        while got.len() < 15 {
            let f = FDS.get(fd).unwrap();
            let s = f.downcast::<Socket>().unwrap();
            let r = s.recv(&f, 3, 0).unwrap();
            assert!(!r.data.is_empty() && r.data.len() <= 3);
            got.extend(r.data);
        }
        assert_eq!(got, b"\x01\0\0\0hello world");
        send(fd, b"answer").unwrap();
        let wait = Some(Duration::from_secs(2));
        assert_eq!(host.recv(wait).unwrap(), b"answer");
        // A connection it took, with the bytes that tell of it; a number
        // that is not known (or was used) brings nothing.
        let (far, near) = SeqPacket::pair().unwrap();
        *lock(&KEPT) = Some(near.into_handle());
        for n in [9u128, 7, 7] {
            let mut m = vec![PASSED];
            m.extend(n.to_le_bytes());
            m.extend([n as u8; 28]);
            host.send(&m, Send::Block).unwrap();
        }
        host.send(&[BYTES, 5], Send::Block).unwrap();
        let f = FDS.get(fd).unwrap();
        let s = f.downcast::<Socket>().unwrap();
        let r = s.recv(&f, 64, 0).unwrap();
        assert_eq!((r.data, r.fds.len()), (vec![7; 28], 1));
        assert_eq!(s.recv(&f, 64, 0).unwrap().data, [5]);
        let conn = FDS.insert(r.fds[0].clone(), true, 0).unwrap();
        drop(r.fds);
        far.send(b"\0from afar", Send::Block).unwrap();
        assert_eq!(recv(conn).unwrap(), b"from afar");
        // The listening one closes; the connection stays.
        drop(f);
        FDS.close(fd).unwrap();
        assert!(host.recv(wait).is_err());
        send(conn, b"still here").unwrap();
        assert_eq!(far.recv(wait).unwrap(), b"still here");
        // Closing from here wakes a reader.
        let f = FDS.get(conn).unwrap();
        std::thread::scope(|t| {
            let r = t.spawn(|| recv(conn));
            std::thread::sleep(Duration::from_millis(50));
            f.downcast::<Socket>().unwrap().shutdown(SHUT_RDWR).unwrap();
            assert_eq!(r.join().unwrap().unwrap(), b"");
        });
        assert!(far.recv(wait).is_err());
        drop(f);
        FDS.close(conn).unwrap();
    }

    fn queue(fd: i32, n: usize) {
        for i in 0..n {
            send(fd, &[i as u8; 1000]).unwrap();
        }
    }

    /// Both have more to send than the pipe holds, and look for messages
    /// without waiting.
    #[test]
    fn two_sides_with_much_to_send_do_not_wait_for_each_other() {
        let (a, b) = pair();
        let there = passed(a);
        FDS.close(a).unwrap();
        poll(there);
        let run = |fd| {
            std::thread::spawn(move || {
                let (mut sent, mut got) = (0u32, 0u32);
                let t = Instant::now();
                while got < 2000 || sent < 2000 {
                    assert!(t.elapsed() < Duration::from_secs(30), "{sent} {got}");
                    if sent < 2000 {
                        let mut m = [7u8; 1000];
                        m[..4].copy_from_slice(&sent.to_le_bytes());
                        if send(fd, &m).is_ok() {
                            sent += 1;
                            continue;
                        }
                    }
                    if let Ok(m) = recv(fd) {
                        assert_eq!(m[..4], got.to_le_bytes());
                        got += 1;
                    }
                }
            })
        };
        let (x, y) = (run(b), run(there));
        x.join().unwrap();
        y.join().unwrap();
        FDS.close(b).unwrap();
        FDS.close(there).unwrap();
    }

    /// The limit is the app's for its own calls: what the other process
    /// sent waits for room however long that takes.
    #[test]
    fn a_send_timeout_of_the_passed_end_loses_no_message() {
        let (a, b) = pair();
        let mut tv = [0u8; 16];
        tv[8..].copy_from_slice(&10_000u64.to_le_bytes());
        FDS.get(a)
            .unwrap()
            .downcast::<Socket>()
            .unwrap()
            .setsockopt(crate::socket::SOL_SOCKET, crate::socket::SO_SNDTIMEO, &tv)
            .unwrap();
        let there = passed(a);
        FDS.close(a).unwrap();
        // More than the queue of `b` holds, which nobody reads yet.
        let (mut sent, t) = (0u32, Instant::now());
        while t.elapsed() < Duration::from_millis(500) {
            let mut m = [7u8; 1000];
            m[..4].copy_from_slice(&sent.to_le_bytes());
            match send(there, &m) {
                Ok(_) => sent += 1,
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        assert!(sent > 250, "{sent}");
        for i in 0..sent {
            until(b, POLLIN);
            assert_eq!(recv(b).unwrap()[..4], i.to_le_bytes());
        }
        FDS.close(b).unwrap();
        FDS.close(there).unwrap();
    }

    /// A process that sends handles and does nothing with them, or worse.
    #[test]
    fn a_silent_or_wrong_peer_does_not_stop_a_call_that_may_not_wait() {
        for full in [false, true] {
            let (host, remote) = SeqPacket::pair().unwrap();
            if full {
                // The pipe to the peer has no room for the first frame.
                while remote.send(&[DATA; 4000], Send::NonBlock).is_ok() {}
            }
            let fd =
                adopt_handle(remote.inheritable_handle().unwrap(), Kind::Framed, true, 0).unwrap();
            let f = FDS.get(fd).unwrap();
            f.set_fl(crate::linux::fcntl::O_NONBLOCK);
            drop(f);
            let t = Instant::now();
            for _ in 0..20 {
                assert_eq!(recv(fd), Err(Errno::EAGAIN));
            }
            assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
            if !full {
                queue(fd, 150);
                let t = Instant::now();
                assert_eq!(recv(fd), Err(Errno::EAGAIN));
                assert!(t.elapsed() < Duration::from_secs(4));
                // No frame at all ends the channel.
                host.send(&[99, 1, 2], Send::Block).unwrap();
                until(fd, crate::linux::poll::POLLHUP);
            }
            FDS.close(fd).unwrap();
            // Before `remote`, which waits for what it has begun to send.
            drop(host);
        }
    }

    #[test]
    fn what_was_sent_before_the_close_arrives_whatever_comes_back() {
        for _ in 0..200 {
            let (a, b) = pair();
            let there = passed(a);
            FDS.close(a).unwrap();
            poll(there);
            let t = std::thread::spawn(move || {
                while send(b, b"back").is_ok() {}
                let mut got = Vec::new();
                loop {
                    match recv(b) {
                        Ok(m) if m.is_empty() => break,
                        Ok(m) => got.push(m),
                        Err(_) => std::thread::yield_now(),
                    }
                }
                FDS.close(b).unwrap();
                got.len()
            });
            queue(there, 20);
            FDS.close(there).unwrap();
            assert_eq!(t.join().unwrap(), 20);
        }
    }

    #[test]
    fn an_end_used_after_the_peer_closed_gets_all_and_nobody_else_does() {
        let (a, b) = pair();
        let there = passed(a);
        send(b, b"x").unwrap();
        FDS.close(b).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(recv(there).unwrap(), b"x");
        until(there, crate::linux::poll::POLLHUP);
        assert_eq!(recv(there).unwrap(), b"");
        assert_eq!(recv(a).unwrap(), b"");
        FDS.close(a).unwrap();
        FDS.close(there).unwrap();
    }

    #[test]
    fn half_a_close_leaves_the_other_direction_open() {
        let (a, b) = pair();
        let there = passed(a);
        FDS.close(a).unwrap();
        send(there, b"question").unwrap();
        let f = FDS.get(there).unwrap();
        f.downcast::<Socket>().unwrap().shutdown(SHUT_WR).unwrap();
        drop(f);
        until(b, POLLRDHUP);
        assert_eq!(recv(b).unwrap(), b"question");
        assert_eq!(recv(b).unwrap(), b"");
        send(b, b"answer").unwrap();
        until(there, POLLIN);
        assert_eq!(recv(there).unwrap(), b"answer");
        FDS.close(there).unwrap();
        until(b, crate::linux::poll::POLLHUP);
        FDS.close(b).unwrap();
    }

    /// Whether the threads of an end passed from `fd`'s peer still run.
    fn lock_threads(fd: i32) -> bool {
        FDS.get(fd).unwrap().downcast::<Socket>().unwrap().fed()
    }

    /// `ParcelFileDescriptor`'s reliable pipe: the status is sent, then the
    /// data ends; who sees the end finds the status without waiting. Both
    /// ways round, and with nothing sent.
    #[test]
    fn the_status_is_there_when_the_data_ends() {
        use crate::util::UserBuf;
        for i in 0..600 {
            let [r, w] = crate::pipe::pipe2(crate::linux::fcntl::O_CLOEXEC).unwrap();
            let (near, far) = pair();
            let writes = i % 2 == 0;
            let (mine, theirs) = if writes { (w, r) } else { (r, w) };
            let status = passed(far);
            let data = crate::pipe::tests::pass(theirs);
            FDS.close(far).unwrap();
            FDS.close(theirs).unwrap();
            let (wfd, ws, rfd, rs) = if writes {
                (mine, near, data, status)
            } else {
                (data, status, mine, near)
            };
            let t = std::thread::spawn(move || {
                crate::fs::write(wfd, UserBuf::from_ref(b"data")).unwrap();
                // As `closeWithStatus`: a look for the other's status first.
                assert_eq!(recv(ws), Err(Errno::EAGAIN));
                send(ws, b"error").unwrap();
                FDS.close(ws).unwrap();
                FDS.close(wfd).unwrap();
            });
            let mut b = [0u8; 16];
            let mut n = 0;
            loop {
                match crate::fs::read(rfd, UserBuf::from_mut(&mut b)).unwrap() {
                    0 => break,
                    k => n += k,
                }
            }
            assert_eq!(n, 4);
            assert_eq!(recv(rs), Ok(b"error".to_vec()), "round {i}");
            t.join().unwrap();
            FDS.close(rs).unwrap();
            FDS.close(rfd).unwrap();
        }
    }

    #[test]
    fn guest_close_closes_the_pipe() {
        for used in [false, true] {
            let (host, remote) = SeqPacket::pair().unwrap();
            let fd = adopt(remote, true, 0).unwrap();
            if used {
                poll(fd);
            }
            FDS.close(fd).unwrap();
            assert!(matches!(
                host.recv(Some(Duration::from_secs(2))),
                Err(andruna_seqpacket::Error::Closed)
            ));
        }
    }

    #[test]
    fn round_trip_through_the_bridge() {
        let (host, remote) = SeqPacket::pair().unwrap();
        let fd = adopt(remote, true, 0).unwrap();
        let echo = std::thread::spawn(move || {
            while let Ok(m) = recv(fd) {
                if m.is_empty() {
                    break;
                }
                if send(fd, &m).is_err() {
                    break;
                }
            }
            let _ = FDS.close(fd);
        });
        let n = 1000;
        let start = Instant::now();
        for i in 0..n {
            let m = [i as u8; 96];
            host.send(&m, Send::Block).unwrap();
            assert_eq!(host.recv(Some(Duration::from_secs(2))).unwrap(), m);
        }
        println!(
            "pipe -> lx socket -> pipe round trip: {:?}",
            start.elapsed() / n
        );
        drop(host);
        echo.join().unwrap();
    }
}
