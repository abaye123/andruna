//! Unix domain sockets (`AF_UNIX`): stream, sequenced-packet and datagram
//! sockets, `socketpair`, names in the file system and in the abstract
//! namespace, descriptor passing (`SCM_RIGHTS`) and credentials
//! (`SO_PEERCRED`, `SO_PASSCRED`).
//!
//! Sockets are lx objects inside this process: each socket has a receive
//! queue of messages (data with the descriptors sent along), and a
//! connected socket writes into its peer's queue. The peer can be a socket
//! of another process of the app (ADR 0272): [`names`] finds it, and
//! [`channel`] carries what is sent, with a queue here that stands for the
//! one there. A stream read never
//! joins data sent with descriptors to data sent before or after it, as on
//! Linux.
//!
//! `AF_INET` and `AF_INET6` are [`crate::inet`]; other address families
//! (`AF_NETLINK`, ...) are not provided by lx yet and fail with
//! `EAFNOSUPPORT`.
//!
//! # Deviations from Linux
//!
//! - Names are known to the processes of one app only. A name in the
//!   abstract namespace is not taken by another app's, and a connection to
//!   another app's socket is `ECONNREFUSED` (on Android SELinux refuses it).
//! - `connect` to a process that is stopped fails with `EAGAIN` after a few
//!   seconds; on Linux the connection is made without that process.
//! - Over a connection to another process, descriptors of internet, stream
//!   and datagram sockets, directories, eventfds, epoll and timers cannot be
//!   sent (`EOPNOTSUPP`, and nothing is sent). A file's position is passed
//!   and not shared afterwards.
//! - A peer that closes with unread data gives the end of data, not
//!   `ECONNRESET`.
//! - A datagram socket that is connected takes datagrams of others too.
//! - A socket whose own descriptor is queued in its own receive queue is
//!   not collected while it stays there.
//! - Out-of-band data (`MSG_OOB`) is refused with `EOPNOTSUPP`.

mod channel;
mod names;
mod wire;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, FileOps, OpenFile};
use crate::hostsock::{Framed, HostEnd};
use crate::linux::fcntl::{AT_FDCWD, O_CLOEXEC, O_CREAT, O_EXCL, O_NONBLOCK, O_RDWR, O_WRONLY};
use crate::linux::poll::*;
use crate::linux::stat::{S_IFSOCK, StatData};
use crate::pipe::raise_sigpipe;
use crate::util::{UserBuf, lock};
use crate::waitq;

use channel::{Channel, Held, Permit, Remote, Sending};
pub use names::join;
pub(crate) use names::scope;
use names::{Door, Key};
use wire::{Answer, Hello};

pub const AF_UNIX: i32 = 1;
pub const AF_INET: i32 = 2;
pub const AF_INET6: i32 = 10;

pub const SOCK_STREAM: i32 = 1;
pub const SOCK_DGRAM: i32 = 2;
pub const SOCK_RAW: i32 = 3;
pub const SOCK_SEQPACKET: i32 = 5;
pub const SOCK_TYPE_MASK: i32 = 0xf;
pub const SOCK_NONBLOCK: i32 = O_NONBLOCK as i32;
pub const SOCK_CLOEXEC: i32 = O_CLOEXEC as i32;

pub const MSG_OOB: i32 = 0x1;
pub const MSG_PEEK: i32 = 0x2;
pub const MSG_CTRUNC: i32 = 0x8;
pub const MSG_TRUNC: i32 = 0x20;
pub const MSG_DONTWAIT: i32 = 0x40;
pub const MSG_EOR: i32 = 0x80;
pub const MSG_WAITALL: i32 = 0x100;
pub const MSG_NOSIGNAL: i32 = 0x4000;
pub const MSG_CMSG_CLOEXEC: i32 = 0x4000_0000;

pub const SOL_SOCKET: i32 = 1;
pub const SCM_RIGHTS: i32 = 1;
pub const SCM_CREDENTIALS: i32 = 2;

pub const SO_REUSEADDR: i32 = 2;
pub const SO_TYPE: i32 = 3;
pub const SO_ERROR: i32 = 4;
pub const SO_SNDBUF: i32 = 7;
pub const SO_RCVBUF: i32 = 8;
pub const SO_KEEPALIVE: i32 = 9;
pub const SO_LINGER: i32 = 13;
pub const SO_PASSCRED: i32 = 16;
pub const SO_PEERCRED: i32 = 17;
pub const SO_RCVLOWAT: i32 = 18;
pub const SO_SNDLOWAT: i32 = 19;
pub const SO_RCVTIMEO: i32 = 20;
pub const SO_SNDTIMEO: i32 = 21;
pub const SO_ACCEPTCONN: i32 = 30;
pub const SO_SNDBUFFORCE: i32 = 32;
pub const SO_RCVBUFFORCE: i32 = 33;
pub const SO_PROTOCOL: i32 = 38;
pub const SO_DOMAIN: i32 = 39;
pub const SO_BINDTOIFINDEX: i32 = 62;
/// Andruna's own ("ANDR"): the adapter's index for every inet socket of the
/// process that is not bound itself, 0 for none. Linux has no such option;
/// Android does this with a mark netd puts on each socket. Set by
/// `aosp/guest/connectivity_jni_no_netd.cpp`.
pub const SO_PROCESS_BINDTOIFINDEX: i32 = 0x414e_4452;

pub const SHUT_RD: i32 = 0;
pub const SHUT_WR: i32 = 1;
pub const SHUT_RDWR: i32 = 2;

/// Linux's default socket buffer size (`net.core.wmem_default`).
const DEFAULT_BUF: usize = 212_992;
/// How much can be on its way to another process in one direction.
const WINDOW: usize = DEFAULT_BUF;
/// The most descriptors in one message.
pub const SCM_MAX_FD: usize = 253;
/// The most connections that wait for `accept` from other processes, each
/// with a thread, whatever `listen` asked for.
const MAX_WAITING: usize = 128;
/// The senders of other processes a datagram socket hears at a time.
const MAX_SENDERS: usize = 64;
/// The sockets of other processes a datagram socket keeps a connection to.
const MAX_ROUTES: usize = 16;
/// `sizeof(struct sockaddr_un)`.
pub const SOCKADDR_UN_LEN: usize = 110;

/// A socket name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Name {
    /// A normalized absolute Linux path.
    Path(Vec<u8>),
    /// An abstract name (without the leading NUL).
    Abstract(Vec<u8>),
}

impl Name {
    /// The `sockaddr_un` bytes of the name (`None`: unnamed, family only).
    pub fn sockaddr(name: Option<&Name>) -> Vec<u8> {
        let mut v = (AF_UNIX as u16).to_ne_bytes().to_vec();
        match name {
            None => {}
            Some(Name::Path(p)) => {
                v.extend_from_slice(p);
                v.push(0);
            }
            Some(Name::Abstract(a)) => {
                v.push(0);
                v.extend_from_slice(a);
            }
        }
        v
    }
}

/// An address passed to `bind`, `connect` or `sendto`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Addr {
    /// Only the family: autobind for `bind`.
    Unnamed,
    Name(Name),
}

/// Parses a `sockaddr_un` of `addr.len()` bytes (the caller's
/// `addrlen`).
pub fn parse_addr(addr: &[u8]) -> SysResult<Addr> {
    if addr.len() < 2 || addr.len() > SOCKADDR_UN_LEN {
        return Err(Errno::EINVAL);
    }
    let family = i32::from(u16::from_ne_bytes([addr[0], addr[1]]));
    if family != AF_UNIX {
        return Err(Errno::EINVAL);
    }
    let path = &addr[2..];
    if path.is_empty() {
        return Ok(Addr::Unnamed);
    }
    if path[0] == 0 {
        return Ok(Addr::Name(Name::Abstract(path[1..].to_vec())));
    }
    let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
    let p = crate::fs::path::normalize(&crate::fs::getcwd(), &path[..end])?;
    // A socket is known by the name its links lead to.
    let p = crate::fs::links::follow(&p, true)?.unwrap_or(p);
    Ok(Addr::Name(Name::Path(p.to_bytes())))
}

/// One message in a receive queue.
#[derive(Debug, Default)]
struct Msg {
    data: Vec<u8>,
    /// Bytes of `data` already read (stream sockets).
    read: usize,
    fds: Vec<Arc<OpenFile>>,
    /// The sender's name (datagrams).
    from: Option<Name>,
    /// The process that sent it; 0 for this one.
    pid: u32,
    /// Of a message from another process.
    held: Option<Held>,
}

#[derive(Debug)]
struct Queue {
    msgs: VecDeque<Msg>,
    bytes: usize,
    cap: usize,
    /// No more data will arrive: the writer closed or shut down.
    eof: bool,
    /// The reader is gone: writes fail with `EPIPE` (or `ECONNREFUSED`
    /// for datagrams).
    closed: bool,
    /// The reader shut its side down: writes fail with `EPIPE`.
    deaf: bool,
    /// Who brings messages here from another process.
    feeders: Vec<Weak<Framed>>,
    /// The connections to other processes whose messages come here.
    sources: Vec<Weak<Channel>>,
    /// Set on a queue that stands for one in another process: it has no
    /// messages, `bytes` are on their way there.
    remote: Option<Remote>,
}

impl Queue {
    /// No more data will come from the side that calls this.
    fn end(&mut self) {
        if !std::mem::replace(&mut self.eof, true)
            && let Some(r) = &self.remote
        {
            r.0.fin();
        }
    }
}

type QueueRef = Arc<Mutex<Queue>>;

fn new_queue() -> QueueRef {
    Arc::new(Mutex::new(Queue {
        msgs: VecDeque::new(),
        bytes: 0,
        cap: DEFAULT_BUF,
        eof: false,
        closed: false,
        deaf: false,
        feeders: Vec::new(),
        sources: Vec::new(),
        remote: None,
    }))
}

#[derive(Debug)]
struct Peer {
    rx: QueueRef,
    name: Option<Name>,
    /// A host receiver instead of a socket ([`register_sink`]).
    sink: Option<Sink>,
}

impl Peer {
    /// The process of the other socket.
    fn pid(&self) -> i32 {
        lock(&self.rx)
            .remote
            .as_ref()
            .map_or_else(crate::process::getpid, |r| r.0.pid() as i32)
    }
}

/// A datagram receiver the host process provides at a file-system name,
/// for services that run inside the host (the log writer while there is
/// no log service). It runs on the sending thread.
pub type Sink = fn(&[u8]);

static SINKS: Mutex<Vec<(Name, Sink)>> = Mutex::new(Vec::new());

/// Makes datagrams sent to the absolute Linux path `path` go to `sink`.
pub fn register_sink(path: &str, sink: Sink) -> SysResult<()> {
    let p = crate::fs::path::normalize(b"/", path.as_bytes())?;
    let name = Name::Path(p.to_bytes());
    let mut g = lock(&SINKS);
    g.retain(|(n, _)| *n != name);
    g.push((name, sink));
    Ok(())
}

fn sink_at(n: &Name) -> Option<Sink> {
    lock(&SINKS).iter().find(|(m, _)| m == n).map(|(_, s)| *s)
}

/// A stream service the host process provides at a file-system name (the
/// resolver at `/dev/socket/dnsproxyd`, [`crate::inet::dns`]). Each
/// connection runs it on a thread of its own with the server end of the
/// connection.
pub type Service = fn(Socket);

/// Who may connect to a [`Service`]: the error a connection gets, as the
/// permissions of a socket file would give it on Linux.
pub type Access = fn() -> SysResult<()>;

static SERVICES: Mutex<Vec<(Name, Service, Option<Access>)>> = Mutex::new(Vec::new());

/// Makes stream connections to the absolute Linux path `path` go to
/// `service` while no socket of this process is bound there.
pub fn register_service(path: &str, service: Service) -> SysResult<()> {
    register(path, service, None)
}

/// [`register_service`] for a service that not every process may reach:
/// a connection first asks `access`, and fails with its error.
pub fn register_restricted_service(path: &str, service: Service, access: Access) -> SysResult<()> {
    register(path, service, Some(access))
}

fn register(path: &str, service: Service, access: Option<Access>) -> SysResult<()> {
    let p = crate::fs::path::normalize(b"/", path.as_bytes())?;
    let name = Name::Path(p.to_bytes());
    let mut g = lock(&SERVICES);
    g.retain(|(n, _, _)| *n != name);
    g.push((name, service, access));
    Ok(())
}

fn service_at(n: &Name) -> Option<(Service, Option<Access>)> {
    lock(&SERVICES)
        .iter()
        .find(|(m, _, _)| m == n)
        .map(|(_, s, a)| (*s, *a))
}

/// The status of the socket a [`Sink`] or [`Service`] answers at `p`, if
/// there is one. Programs look before they connect: Go's runtime writes the
/// reason it ends for to the log only if it may write to
/// `/dev/socket/logdw`.
pub(crate) fn registered_stat(p: &crate::fs::path::LinuxPath) -> Option<StatData> {
    let name = Name::Path(p.to_bytes());
    let mode = if sink_at(&name).is_some() {
        0o222
    } else {
        match service_at(&name)?.1 {
            Some(access) if access().is_err() => 0,
            _ => 0o666,
        }
    };
    Some(StatData {
        mode: S_IFSOCK | mode,
        nlink: 1,
        blksize: 4096,
        ..StatData::default()
    })
}

#[derive(Debug, Default)]
struct Opts {
    passcred: bool,
    sndbuf: i32,
    rcvbuf: i32,
    reuseaddr: bool,
    keepalive: bool,
    linger: [i32; 2],
    rcvtimeo: Option<i128>,
    sndtimeo: Option<i128>,
}

#[derive(Debug)]
struct State {
    name: Option<Name>,
    /// Of a socket that was bound: its place in [`NAMES`] and, in a process
    /// that joined, its door.
    bound: Option<(Key, Option<Door>)>,
    peer: Option<Peer>,
    /// Pending connections of a listening socket.
    backlog: Option<(VecDeque<Arc<Inner>>, usize)>,
    shut_rd: bool,
    shut_wr: bool,
}

#[derive(Debug)]
struct Inner {
    ty: i32,
    ino: u64,
    rx: QueueRef,
    state: Mutex<State>,
    opts: Mutex<Opts>,
    /// Datagrams: the queues that stand for sockets of other processes this
    /// one sent to by name, the last used at the end.
    routes: Mutex<Vec<(Key, QueueRef)>>,
    /// Datagrams: the connections of senders in other processes.
    senders: Mutex<Vec<QueueRef>>,
    /// How many [`Socket`]s there are: the name goes with the last, not with
    /// one who is just looking at this.
    owners: AtomicUsize,
}

impl Inner {
    fn new(ty: i32) -> Arc<Self> {
        Arc::new(Self {
            ty,
            ino: crate::pipe::next_ino(),
            rx: new_queue(),
            state: Mutex::new(State {
                name: None,
                bound: None,
                peer: None,
                backlog: None,
                shut_rd: false,
                shut_wr: false,
            }),
            opts: Mutex::new(Opts {
                sndbuf: DEFAULT_BUF as i32,
                rcvbuf: DEFAULT_BUF as i32,
                ..Opts::default()
            }),
            routes: Mutex::default(),
            senders: Mutex::default(),
            owners: AtomicUsize::new(0),
        })
    }

    /// Someone of the process `pid` is at the door of this socket's name.
    fn knock(&self, h: Hello, pid: u32) -> Answer {
        if h.ty != self.ty {
            return Answer::Type;
        }
        let Ok(permit) = Permit::new() else {
            return Answer::Full;
        };
        let pipe = || names::answer_call(&h.nonce, pid);
        if self.ty == SOCK_DGRAM {
            {
                let q = lock(&self.rx);
                if q.bytes >= q.cap {
                    return Answer::Full;
                }
            }
            // Dropped after the lock.
            let mut done = Vec::new();
            let mut all = lock(&self.senders);
            let mut i = 0;
            while i < all.len() {
                if lock(&all[i]).closed {
                    done.push(all.swap_remove(i));
                } else {
                    i += 1;
                }
            }
            if all.len() >= MAX_SENDERS {
                return Answer::Full;
            }
            let Some(q) = pipe().and_then(|p| Channel::start(p, pid, &self.rx, true, permit).ok())
            else {
                return Answer::Refused;
            };
            all.push(q);
            drop(all);
            return Answer::Welcome;
        }
        let room = |st: &State| match &st.backlog {
            None => Err(Answer::Refused),
            Some((q, max)) if q.len() >= (*max).min(MAX_WAITING) => Err(Answer::Full),
            Some(_) => Ok(st.name.clone()),
        };
        let name = match room(&lock(&self.state)) {
            Ok(n) => n,
            Err(a) => return a,
        };
        let server = Inner::new(self.ty);
        let Some(rx) = pipe().and_then(|p| Channel::start(p, pid, &server.rx, false, permit).ok())
        else {
            return Answer::Refused;
        };
        {
            let mut ss = lock(&server.state);
            ss.name = name;
            ss.peer = Some(Peer {
                rx,
                name: h.from,
                sink: None,
            });
        }
        let mut st = lock(&self.state);
        if let Err(a) = room(&st) {
            drop(st);
            return a;
        }
        if let Some((q, _)) = &mut st.backlog {
            q.push_back(server);
        }
        drop(st);
        waitq::notify();
        Answer::Welcome
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        if self.inner.owners.fetch_sub(1, Ordering::SeqCst) > 1 {
            return;
        }
        let bound = lock(&self.inner.state).bound.take();
        if let Some((key, door)) = bound {
            // Here before the door: this one still has the name there.
            if let Some(m) = lock(&NAMES).as_mut() {
                m.remove(&key);
            }
            // Waits for who is at the door, who may lock the state.
            drop(door);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let msgs = {
            let mut q = lock(&self.rx);
            q.closed = true;
            q.bytes = 0;
            std::mem::take(&mut q.msgs)
        };
        // Outside the lock: a message can hold the last descriptor of
        // another socket, or a place in another process's window.
        drop(msgs);
        let st = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = st.peer.take() {
            // A connection to another process ends with the queue that
            // stands for that side.
            let mut q = lock(&p.rx);
            if self.ty != SOCK_DGRAM && q.remote.is_none() {
                q.eof = true;
            }
        }
        waitq::notify();
    }
}

/// Bound names of this process.
static NAMES: Mutex<Option<HashMap<Key, Weak<Inner>>>> = Mutex::new(None);

fn lookup(k: &Key) -> Option<Arc<Inner>> {
    lock(&NAMES).as_ref()?.get(k)?.upgrade()
}

/// Takes the name behind `key` for `inner`, in this process and in the app.
fn reserve(inner: &Arc<Inner>, key: Key) -> SysResult<(Key, Option<Door>)> {
    {
        let mut names = lock(&NAMES);
        let m = names.get_or_insert_with(HashMap::new);
        m.retain(|_, w| w.strong_count() > 0);
        if m.contains_key(&key) {
            return Err(Errno::EADDRINUSE);
        }
        m.insert(key.clone(), Arc::downgrade(inner));
    }
    let door = Door::claim(&key).and_then(|mut d| {
        if let Some(d) = &mut d {
            d.open(Arc::downgrade(inner))?;
        }
        Ok(d)
    });
    match door {
        Ok(d) => Ok((key, d)),
        Err(e) => {
            if let Some(m) = lock(&NAMES).as_mut() {
                m.remove(&key);
            }
            Err(e)
        }
    }
}

/// What `n` is the name of; the error of the path when it leads nowhere.
fn key_of(n: &Name) -> SysResult<Key> {
    match n {
        Name::Path(p) => crate::fs::fstatat(AT_FDCWD, p, 0).map(|s| Key::File(s.dev, s.ino)),
        Name::Abstract(a) => Ok(Key::Abstract(a.clone())),
    }
}

/// A socket descriptor's object.
#[derive(Debug)]
pub struct Socket {
    inner: Arc<Inner>,
    /// Set on an end that came from another process.
    host: Option<HostEnd>,
}

/// The ancillary data of `sendmsg`.
#[derive(Debug, Default)]
pub struct SendAnc {
    pub fds: Vec<Arc<OpenFile>>,
}

/// The result of a receive.
#[derive(Debug, Default)]
pub struct Received {
    pub data: Vec<u8>,
    /// The value `recvmsg` returns (the message length with `MSG_TRUNC`).
    pub len: usize,
    pub fds: Vec<Arc<OpenFile>>,
    /// `SCM_CREDENTIALS` to report (pid, uid, gid).
    pub cred: Option<(i32, u32, u32)>,
    pub from: Option<Name>,
    pub flags: i32,
}

fn nonblock(file: &OpenFile, flags: i32) -> bool {
    file.status_flags() & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0
}

/// The process's own credentials, which every peer has.
pub fn own_cred() -> (i32, u32, u32) {
    (
        crate::process::getpid(),
        crate::process::uid(),
        crate::process::gid(),
    )
}

impl Socket {
    fn of(inner: Arc<Inner>) -> Socket {
        inner.owners.fetch_add(1, Ordering::SeqCst);
        Socket { inner, host: None }
    }

    pub fn ty(&self) -> i32 {
        self.inner.ty
    }

    /// The same socket for one more owner (its peer sees it closed when
    /// all have given it up).
    pub(crate) fn another(&self) -> Socket {
        Socket::of(self.used().clone())
    }

    /// The socket's inner state, for a use of it: an end that came from
    /// another process is connected to that one from here on.
    fn used(&self) -> &Arc<Inner> {
        if let Some(h) = &self.host {
            h.start();
        }
        &self.inner
    }

    /// What this end is while nothing has used it: an end of a pipe to
    /// another process.
    pub(crate) fn host(&self) -> Option<&HostEnd> {
        self.host.as_ref()
    }

    /// A guest's end whose other one, the socket `bridge` makes of it, is
    /// connected to another process at the first use.
    pub(crate) fn with_host(mut self, host: HostEnd) -> Socket {
        self.host = Some(host);
        self
    }

    /// The first message that waits, without waiting for one.
    pub(crate) fn take_message(&self) -> Option<Vec<u8>> {
        let m = {
            let mut q = lock(&self.inner.rx);
            let m = q.msgs.pop_front()?;
            q.bytes -= m.data.len();
            m
        };
        waitq::notify();
        Some(m.data)
    }

    /// Messages that [`Self::take_message`] took and nobody got, back in
    /// their place.
    pub(crate) fn put_back(&self, msgs: Vec<Vec<u8>>) {
        {
            let mut q = lock(&self.inner.rx);
            for data in msgs.into_iter().rev() {
                q.bytes += data.len();
                q.msgs.push_front(Msg {
                    data,
                    ..Msg::default()
                });
            }
        }
        waitq::notify();
    }

    /// Whether a message waits; `None` at the end (the peer closed).
    pub(crate) fn waiting(&self) -> Option<bool> {
        let q = lock(&self.inner.rx);
        match (q.msgs.is_empty(), q.eof) {
            (false, _) => Some(true),
            (true, false) => Some(false),
            (true, true) => None,
        }
    }

    /// How many messages wait.
    pub(crate) fn count_waiting(&self) -> usize {
        lock(&self.inner.rx).msgs.len()
    }

    /// Whether the peer is gone, not only done with sending.
    pub(crate) fn peer_closed(&self) -> bool {
        let st = lock(&self.inner.state);
        st.peer.as_ref().is_none_or(|p| lock(&p.rx).closed)
    }

    /// Whether another process may still bring messages here.
    #[cfg(test)]
    pub(crate) fn fed(&self) -> bool {
        let q = lock(&self.inner.rx);
        q.feeders.iter().any(|f| f.strong_count() > 0)
    }

    /// Names `f` as who brings the messages that this socket's peer gets.
    pub(crate) fn feeds(&self, f: Weak<Framed>) {
        if let Some(p) = &lock(&self.inner.state).peer {
            let mut q = lock(&p.rx);
            q.feeders.retain(|f| f.strong_count() > 0);
            q.feeders.push(f);
        }
    }

    /// Whether the socket was connected to a peer.
    pub(crate) fn has_peer(&self) -> bool {
        lock(&self.used().state).peer.is_some()
    }

    /// `bind`.
    pub fn bind(&self, addr: Addr) -> SysResult<()> {
        let inner = self.used();
        // Of this socket only: nothing here waits for another one.
        let mut st = lock(&inner.state);
        if st.name.is_some() {
            return Err(Errno::EINVAL);
        }
        let (name, bound) = match addr {
            Addr::Unnamed => {
                // Autobind: five hex digits in the abstract namespace.
                let mut n = (crate::process::getpid() as u32).wrapping_mul(2_654_435_761);
                n = n.wrapping_add(self.inner.ino as u32);
                let mut tries = 0;
                loop {
                    n &= 0xfffff;
                    let a = format!("{n:05x}").into_bytes();
                    match reserve(inner, Key::Abstract(a.clone())) {
                        Ok(b) => break (Name::Abstract(a), b),
                        Err(Errno::EADDRINUSE) if tries < 0xfffff => {}
                        Err(e) => return Err(e),
                    }
                    n = n.wrapping_add(1);
                    tries += 1;
                }
            }
            Addr::Name(Name::Abstract(a)) => {
                let b = reserve(inner, Key::Abstract(a.clone()))?;
                (Name::Abstract(a), b)
            }
            Addr::Name(Name::Path(p)) => {
                let flags = O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC;
                let fd = crate::fs::openat(AT_FDCWD, &p, flags, 0o777).map_err(|e| {
                    if e == Errno::EEXIST {
                        Errno::EADDRINUSE
                    } else {
                        e
                    }
                })?;
                let id = crate::fs::fstat(fd);
                let _ = crate::fs::close(fd);
                let _ = crate::fs::modes::mark_socket(&p);
                match id.and_then(|s| reserve(inner, Key::File(s.dev, s.ino))) {
                    Ok(b) => (Name::Path(p), b),
                    Err(e) => {
                        let _ = crate::fs::unlinkat(AT_FDCWD, &p, 0);
                        return Err(e);
                    }
                }
            }
        };
        st.name = Some(name);
        st.bound = Some(bound);
        Ok(())
    }

    /// `listen`.
    pub fn listen(&self, backlog: i32) -> SysResult<()> {
        if self.inner.ty == SOCK_DGRAM {
            return Err(Errno::EOPNOTSUPP);
        }
        let mut st = lock(&self.used().state);
        if st.name.is_none() || st.peer.is_some() {
            return Err(Errno::EINVAL);
        }
        let max = backlog.clamp(1, 4096) as usize;
        match &mut st.backlog {
            Some((_, m)) => *m = max,
            None => st.backlog = Some((VecDeque::new(), max)),
        }
        drop(st);
        waitq::notify();
        Ok(())
    }

    /// `connect`.
    pub fn connect(&self, file: &OpenFile, addr: Addr) -> SysResult<()> {
        let Addr::Name(name) = addr else {
            return Err(Errno::EINVAL);
        };
        let key = key_of(&name);
        let target = key.as_ref().ok().and_then(lookup);
        let nonblock = file.status_flags() & O_NONBLOCK != 0;
        if self.inner.ty == SOCK_DGRAM {
            if let Some(sink) = sink_at(&name) {
                lock(&self.used().state).peer = Some(Peer {
                    rx: new_queue(),
                    name: Some(name),
                    sink: Some(sink),
                });
                return Ok(());
            }
            let rx = match target {
                Some(t) if t.ty != SOCK_DGRAM => return Err(Errno::EPROTOTYPE),
                Some(t) => t.rx.clone(),
                None => self.call(&key?, &new_queue(), nonblock)?,
            };
            let old = lock(&self.used().state).peer.replace(Peer {
                rx,
                name: Some(name),
                sink: None,
            });
            drop(old);
            return Ok(());
        }
        {
            let st = lock(&self.used().state);
            if st.peer.is_some() {
                return Err(Errno::EISCONN);
            }
            if st.backlog.is_some() {
                return Err(Errno::EINVAL);
            }
        }
        let listener = match target {
            Some(l) => l,
            None => match service_at(&name) {
                Some((svc, access)) if self.inner.ty == SOCK_STREAM => {
                    if let Some(check) = access {
                        check()?;
                    }
                    return self.connect_service(name, svc);
                }
                _ => {
                    let rx = self.call(&key?, &self.used().rx, nonblock)?;
                    lock(&self.used().state).peer = Some(Peer {
                        rx,
                        name: Some(name),
                        sink: None,
                    });
                    waitq::notify();
                    return Ok(());
                }
            },
        };
        if listener.ty != self.inner.ty {
            return Err(Errno::EPROTOTYPE);
        }
        let server = Inner::new(self.inner.ty);
        let timeout = lock(&self.used().opts).sndtimeo;
        waitq::wait_until(waitq::deadline_in(timeout), || {
            let mut ls = lock(&listener.state);
            let Some((q, max)) = ls.backlog.as_mut() else {
                return Err(Errno::ECONNREFUSED);
            };
            if q.len() < *max {
                q.push_back(server.clone());
                return Ok(Some(()));
            }
            if nonblock {
                return Err(Errno::EAGAIN);
            }
            Ok(None)
        })
        .map_err(|e| {
            if e == Errno::ETIMEDOUT {
                Errno::EAGAIN
            } else {
                e
            }
        })?;
        let my_name = lock(&self.used().state).name.clone();
        {
            let mut ss = lock(&server.state);
            ss.name = Some(name.clone());
            ss.peer = Some(Peer {
                rx: self.used().rx.clone(),
                name: my_name,
                sink: None,
            });
        }
        lock(&self.used().state).peer = Some(Peer {
            rx: server.rx.clone(),
            name: Some(name),
            sink: None,
        });
        waitq::notify();
        Ok(())
    }

    /// Connects to the socket `key` of another process: what comes from it
    /// goes to `rx`. The queue that stands for that socket.
    fn call(&self, key: &Key, rx: &QueueRef, nonblock: bool) -> SysResult<QueueRef> {
        let from = lock(&self.used().state).name.clone();
        let timeout = lock(&self.used().opts).sndtimeo;
        let permit = Permit::new()?;
        let deadline = waitq::deadline_in(timeout);
        let (pipe, pid) = names::call(key, self.inner.ty, from.as_ref(), deadline, nonblock)?;
        Channel::start(pipe, pid, rx, false, permit)
    }

    /// Where a datagram to `n` goes.
    fn route(&self, n: &Name, nonblock: bool) -> SysResult<QueueRef> {
        let key = key_of(n)?;
        if let Some(t) = lookup(&key) {
            if t.ty != SOCK_DGRAM {
                return Err(Errno::EPROTOTYPE);
            }
            return Ok(t.rx.clone());
        }
        let known = {
            let all = lock(&self.inner.routes);
            all.iter().find(|(k, _)| *k == key).map(|(_, q)| q.clone())
        };
        // The socket may be closed, and its name another's now.
        let live = known.filter(|q| {
            refresh(q);
            !lock(q).closed
        });
        let mut q = match live {
            Some(q) => q,
            None => self.call(&key, &new_queue(), nonblock)?,
        };
        // Dropped after the lock.
        let mut old = Vec::new();
        {
            let mut all = lock(&self.inner.routes);
            if let Some(i) = all.iter().position(|(k, _)| *k == key) {
                let (_, there) = all.remove(i);
                // Another thread may have called too: one connection keeps
                // the datagrams of both in order.
                let good = !lock(&there).closed;
                old.push(if good {
                    std::mem::replace(&mut q, there)
                } else {
                    there
                });
            }
            all.push((key, q.clone()));
            if all.len() > MAX_ROUTES {
                old.push(all.remove(0).1);
            }
        }
        drop(old);
        Ok(q)
    }

    /// Takes what other processes have sent here, when nothing else waits:
    /// a call that may not wait then sees it.
    fn catch_up(&self) -> bool {
        let sources: Vec<Arc<Channel>> = {
            let q = lock(&self.inner.rx);
            if !q.msgs.is_empty() {
                return false;
            }
            q.sources.iter().filter_map(Weak::upgrade).collect()
        };
        for c in &sources {
            c.pump();
        }
        !sources.is_empty()
    }

    /// Connects to a host [`Service`]: its end runs on a new thread.
    fn connect_service(&self, name: Name, svc: Service) -> SysResult<()> {
        let server = Inner::new(self.inner.ty);
        let my_name = lock(&self.used().state).name.clone();
        {
            let mut ss = lock(&server.state);
            ss.name = Some(name.clone());
            ss.peer = Some(Peer {
                rx: self.used().rx.clone(),
                name: my_name,
                sink: None,
            });
        }
        let srx = server.rx.clone();
        let end = Socket::of(server);
        std::thread::Builder::new()
            .name("lx-service".into())
            .spawn(move || svc(end))
            .map_err(|_| Errno::EAGAIN)?;
        lock(&self.used().state).peer = Some(Peer {
            rx: srx,
            name: Some(name),
            sink: None,
        });
        waitq::notify();
        Ok(())
    }

    /// `accept4`: the new connection and its peer's name.
    pub fn accept(&self, file: &OpenFile) -> SysResult<(Socket, Option<Name>)> {
        if self.inner.ty == SOCK_DGRAM {
            return Err(Errno::EOPNOTSUPP);
        }
        let timeout = lock(&self.used().opts).rcvtimeo;
        let s = waitq::wait_until(waitq::deadline_in(timeout), || {
            let mut st = lock(&self.used().state);
            let Some((q, _)) = st.backlog.as_mut() else {
                return Err(Errno::EINVAL);
            };
            if let Some(s) = q.pop_front() {
                return Ok(Some(s));
            }
            if file.status_flags() & O_NONBLOCK != 0 {
                return Err(Errno::EAGAIN);
            }
            Ok(None)
        })
        .map_err(|e| {
            if e == Errno::ETIMEDOUT {
                Errno::EAGAIN
            } else {
                e
            }
        })?;
        let peer_name = lock(&s.state).peer.as_ref().and_then(|p| p.name.clone());
        Ok((Socket::of(s), peer_name))
    }

    pub fn name(&self) -> Option<Name> {
        lock(&self.used().state).name.clone()
    }

    /// `getpeername`.
    pub fn peer_name(&self) -> SysResult<Option<Name>> {
        let st = lock(&self.used().state);
        let p = st.peer.as_ref().ok_or(Errno::ENOTCONN)?;
        if self.inner.ty != SOCK_DGRAM && lock(&p.rx).closed {
            return Err(Errno::ENOTCONN);
        }
        Ok(p.name.clone())
    }

    /// `sendmsg`: returns the bytes sent.
    pub fn send(
        &self,
        file: &OpenFile,
        data: &[u8],
        anc: SendAnc,
        to: Option<Addr>,
        flags: i32,
    ) -> SysResult<usize> {
        let r = self.send_inner(file, data, anc, to, flags);
        if r == Err(Errno::EPIPE) && flags & MSG_NOSIGNAL == 0 {
            raise_sigpipe();
        }
        r
    }

    fn send_inner(
        &self,
        file: &OpenFile,
        data: &[u8],
        anc: SendAnc,
        to: Option<Addr>,
        flags: i32,
    ) -> SysResult<usize> {
        if flags & MSG_OOB != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        if anc.fds.len() > SCM_MAX_FD {
            return Err(Errno::EINVAL);
        }
        let ty = self.inner.ty;
        let named = match &to {
            Some(Addr::Name(n)) if ty == SOCK_DGRAM => {
                if lock(&self.used().state).shut_wr {
                    return Err(Errno::EPIPE);
                }
                if let Some(sink) = sink_at(n) {
                    sink(data);
                    return Ok(data.len());
                }
                Some(self.route(n, nonblock(file, flags))?)
            }
            _ => None,
        };
        let (rx, from) = {
            let st = lock(&self.used().state);
            if st.shut_wr {
                return Err(Errno::EPIPE);
            }
            match (ty, to) {
                (SOCK_DGRAM, Some(Addr::Unnamed)) => return Err(Errno::EINVAL),
                (SOCK_DGRAM, _) if named.is_some() => {
                    (named.unwrap_or_else(new_queue), st.name.clone())
                }
                (_, Some(_)) if st.peer.is_some() => return Err(Errno::EISCONN),
                _ => match &st.peer {
                    Some(Peer {
                        sink: Some(sink), ..
                    }) => {
                        sink(data);
                        return Ok(data.len());
                    }
                    Some(p) => (p.rx.clone(), st.name.clone()),
                    None if ty == SOCK_DGRAM => return Err(Errno::ENOTCONN),
                    None => return Err(Errno::ENOTCONN),
                },
            }
        };
        let cap = lock(&rx).cap;
        if ty != SOCK_STREAM && data.len() > cap {
            return Err(Errno::EMSGSIZE);
        }
        let timeout = lock(&self.used().opts).sndtimeo;
        let deadline = waitq::deadline_in(timeout);
        let gone = if ty == SOCK_DGRAM {
            Errno::ECONNREFUSED
        } else {
            Errno::EPIPE
        };
        let mut fds = Some(anc.fds);
        // The descriptors, opened in the process of the other socket.
        let mut sending: Option<Sending> = None;
        let mut done = 0usize;
        loop {
            let far = lock(&rx).remote.as_ref().map(|r| r.0.clone());
            if let Some(c) = &far {
                // What that side has read or shut down since.
                c.pump();
                if sending.is_none()
                    && let Some(files) = &fds
                    && !files.is_empty()
                {
                    // Not for a call that fails for want of room.
                    waitq::wait_until(deadline, || {
                        let q = lock(&rx);
                        if q.closed {
                            return Err(gone);
                        }
                        if q.deaf {
                            return Err(Errno::EPIPE);
                        }
                        if fits_now(&q, ty, data.len()) {
                            return Ok(Some(()));
                        }
                        if nonblock(file, flags) {
                            return Err(Errno::EAGAIN);
                        }
                        Ok(None)
                    })
                    .map_err(|e| match e {
                        Errno::ETIMEDOUT => Errno::EAGAIN,
                        e => e,
                    })?;
                    match Sending::new(c, files) {
                        Ok(s) => sending = Some(s),
                        Err(e) => {
                            // Its process may just have ended.
                            c.pump();
                            return Err(if lock(&rx).closed { gone } else { e });
                        }
                    }
                }
            }
            let r = waitq::wait_until(deadline, || {
                let mut q = lock(&rx);
                if q.closed {
                    return Err(gone);
                }
                if q.deaf {
                    return Err(Errno::EPIPE);
                }
                if ty == SOCK_STREAM && data.is_empty() {
                    // Nothing to read, and nothing carries descriptors.
                    return Ok(Some(0));
                }
                if let Some(c) = &far {
                    let left = data.len() - done;
                    if !fits_now(&q, ty, left) {
                        if nonblock(file, flags) {
                            return Err(Errno::EAGAIN);
                        }
                        return Ok(None);
                    }
                    let files = sending.as_ref().map_or(&[][..], |s| &s.fds);
                    let (head, over) = channel::head_of(from.as_ref(), files);
                    let n = if ty == SOCK_STREAM {
                        left.min(q.cap.saturating_sub(q.bytes + over).max(1))
                    } else {
                        left
                    };
                    if !c.send(head, &data[done..done + n], &mut sending) {
                        q.closed = true;
                        return Err(gone);
                    }
                    q.bytes += n + over;
                    fds = None;
                    return Ok(Some(n));
                }
                let free = q.cap.saturating_sub(q.bytes);
                let left = data.len() - done;
                let fits = if ty == SOCK_STREAM {
                    free > 0 || left == 0
                } else {
                    free >= left || q.msgs.is_empty()
                };
                if fits {
                    let n = if ty == SOCK_STREAM {
                        left.min(free)
                    } else {
                        left
                    };
                    q.msgs.push_back(Msg {
                        data: data[done..done + n].to_vec(),
                        read: 0,
                        fds: fds.take().unwrap_or_default(),
                        from: from.clone(),
                        ..Msg::default()
                    });
                    q.bytes += n;
                    return Ok(Some(n));
                }
                if nonblock(file, flags) {
                    return Err(Errno::EAGAIN);
                }
                Ok(None)
            });
            match r {
                Ok(n) => {
                    done += n;
                    waitq::notify();
                    if done == data.len() {
                        return Ok(done);
                    }
                }
                Err(Errno::ETIMEDOUT) if done == 0 => return Err(Errno::EAGAIN),
                Err(e) if done > 0 && e != Errno::EPIPE => return Ok(done),
                Err(e) if done > 0 && e == Errno::EPIPE => return Ok(done),
                Err(e) => return Err(e),
            }
        }
    }

    /// `recvmsg` of up to `max` bytes.
    pub fn recv(&self, file: &OpenFile, max: usize, flags: i32) -> SysResult<Received> {
        let mut r = self.recv_here(file, max, flags);
        if r.as_ref().err() != Some(&Errno::EAGAIN) || !nonblock(file, flags) {
            return r;
        }
        if self.catch_up() {
            r = self.recv_here(file, max, flags);
            if r.as_ref().err() != Some(&Errno::EAGAIN) {
                return r;
            }
        }
        // Nothing has come, but the other process may have sent something
        // before what brought the caller here (the end of a pipe's data).
        let feeders = lock(&self.inner.rx).feeders.clone();
        if feeders.is_empty() {
            return r;
        }
        // One that has ended brought its last messages just now.
        for f in feeders.iter().filter_map(Weak::upgrade) {
            f.settle();
        }
        self.recv_here(file, max, flags)
    }

    fn recv_here(&self, file: &OpenFile, max: usize, flags: i32) -> SysResult<Received> {
        if flags & MSG_OOB != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let ty = self.inner.ty;
        {
            let st = lock(&self.used().state);
            if st.backlog.is_some() {
                return Err(Errno::EINVAL);
            }
            if ty != SOCK_DGRAM && st.peer.is_none() && lock(&self.used().rx).msgs.is_empty() {
                return Err(Errno::ENOTCONN);
            }
        }
        let peek = flags & MSG_PEEK != 0;
        let timeout = lock(&self.used().opts).rcvtimeo;
        let passcred = lock(&self.used().opts).passcred;
        let mut out = Received::default();
        let mut sender = 0;
        let r = waitq::wait_until(waitq::deadline_in(timeout), || {
            let shut_rd = lock(&self.used().state).shut_rd;
            let mut q = lock(&self.used().rx);
            if q.msgs.is_empty() {
                if q.eof
                    || shut_rd
                    || (ty == SOCK_STREAM && flags & MSG_WAITALL != 0 && !out.data.is_empty())
                {
                    return Ok(Some(()));
                }
                if !out.data.is_empty() {
                    return Ok(Some(()));
                }
                if nonblock(file, flags) {
                    return Err(Errno::EAGAIN);
                }
                return Ok(None);
            }
            if ty == SOCK_STREAM {
                let mut i = 0;
                while i < q.msgs.len() && out.data.len() < max {
                    let m = &mut q.msgs[i];
                    sender = m.pid;
                    // Descriptors belong to the first byte of their message;
                    // a read ends after the message that carried them.
                    let start = m.read;
                    let n = (m.data.len() - start).min(max - out.data.len());
                    out.data.extend_from_slice(&m.data[start..start + n]);
                    let had_fds = !m.fds.is_empty();
                    if had_fds {
                        out.fds = if peek {
                            m.fds.clone()
                        } else {
                            core::mem::take(&mut m.fds)
                        };
                    }
                    if peek {
                        i += 1;
                    } else {
                        m.read += n;
                        let done = m.read == m.data.len();
                        q.bytes -= n;
                        if done {
                            q.msgs.remove(i);
                        }
                    }
                    if had_fds {
                        break;
                    }
                }
                out.len = out.data.len();
                let more = flags & MSG_WAITALL != 0 && !peek && out.data.len() < max;
                if more {
                    return Ok(None);
                }
                Ok(Some(()))
            } else {
                let m = if peek {
                    let m = &q.msgs[0];
                    Msg {
                        data: m.data.clone(),
                        read: 0,
                        fds: m.fds.clone(),
                        from: m.from.clone(),
                        pid: m.pid,
                        held: None,
                    }
                } else {
                    let m = q.msgs.pop_front().unwrap_or_default();
                    q.bytes -= m.data.len();
                    m
                };
                out.len = m.data.len();
                if m.data.len() > max {
                    out.flags |= MSG_TRUNC;
                    if flags & MSG_TRUNC == 0 {
                        out.len = max;
                    }
                }
                out.data = m.data[..m.data.len().min(max)].to_vec();
                sender = m.pid;
                out.fds = m.fds;
                out.from = m.from;
                Ok(Some(()))
            }
        });
        match r {
            Ok(()) => {}
            Err(Errno::ETIMEDOUT) if out.data.is_empty() => return Err(Errno::EAGAIN),
            Err(e) if out.data.is_empty() => return Err(e),
            Err(_) => {}
        }
        if !peek {
            waitq::notify();
        }
        if passcred {
            let (own, uid, gid) = own_cred();
            // The processes of an app have one uid.
            let pid = if sender == 0 { own } else { sender as i32 };
            out.cred = Some((pid, uid, gid));
        }
        Ok(out)
    }

    /// `shutdown`.
    pub fn shutdown(&self, how: i32) -> SysResult<()> {
        if !(SHUT_RD..=SHUT_RDWR).contains(&how) {
            return Err(Errno::EINVAL);
        }
        let mut st = lock(&self.used().state);
        if st.peer.is_none() && self.inner.ty != SOCK_DGRAM {
            return Err(Errno::ENOTCONN);
        }
        let peer = st.peer.as_ref().filter(|_| self.inner.ty != SOCK_DGRAM);
        if let Some(p) = peer {
            let mut q = lock(&p.rx);
            // The other side writes to this one's queue.
            if how != SHUT_WR
                && !st.shut_rd
                && let Some(r) = &q.remote
            {
                r.0.deaf();
            }
            if how != SHUT_RD {
                q.end();
            }
        }
        if how != SHUT_WR {
            st.shut_rd = true;
            if self.inner.ty != SOCK_DGRAM {
                lock(&self.inner.rx).deaf = true;
            }
        }
        if how != SHUT_RD {
            st.shut_wr = true;
        }
        drop(st);
        waitq::notify();
        Ok(())
    }

    /// `getsockopt` at `SOL_SOCKET`: the option's bytes.
    pub fn getsockopt(&self, level: i32, opt: i32) -> SysResult<Vec<u8>> {
        if level != SOL_SOCKET {
            return Err(Errno::EOPNOTSUPP);
        }
        let int = |v: i32| Ok(v.to_ne_bytes().to_vec());
        let o = lock(&self.used().opts);
        let tv = |t: Option<i128>| {
            let us = t.unwrap_or(0) / 1000;
            let mut v = ((us / 1_000_000) as i64).to_ne_bytes().to_vec();
            v.extend_from_slice(&((us % 1_000_000) as i64).to_ne_bytes());
            Ok(v)
        };
        match opt {
            SO_TYPE => int(self.inner.ty),
            SO_DOMAIN => int(AF_UNIX),
            SO_PROTOCOL => int(0),
            SO_ERROR => int(0),
            SO_ACCEPTCONN => int(i32::from(lock(&self.used().state).backlog.is_some())),
            SO_SNDBUF => int(o.sndbuf),
            SO_RCVBUF => int(o.rcvbuf),
            SO_PASSCRED => int(i32::from(o.passcred)),
            SO_REUSEADDR => int(i32::from(o.reuseaddr)),
            SO_KEEPALIVE => int(i32::from(o.keepalive)),
            SO_RCVLOWAT | SO_SNDLOWAT => int(1),
            SO_LINGER => {
                let mut v = o.linger[0].to_ne_bytes().to_vec();
                v.extend_from_slice(&o.linger[1].to_ne_bytes());
                Ok(v)
            }
            SO_RCVTIMEO => tv(o.rcvtimeo),
            SO_SNDTIMEO => tv(o.sndtimeo),
            SO_PEERCRED => {
                // As Windows says who is there, and one uid for the app.
                let peer = lock(&self.used().state).peer.as_ref().map(Peer::pid);
                let (_, uid, gid) = own_cred();
                let (pid, uid, gid) = match peer {
                    Some(pid) => (pid, uid, gid),
                    None => (0, u32::MAX, u32::MAX),
                };
                let mut v = pid.to_ne_bytes().to_vec();
                v.extend_from_slice(&uid.to_ne_bytes());
                v.extend_from_slice(&gid.to_ne_bytes());
                Ok(v)
            }
            _ => Err(Errno::ENOPROTOOPT),
        }
    }

    /// `setsockopt` at `SOL_SOCKET`.
    pub fn setsockopt(&self, level: i32, opt: i32, val: &[u8]) -> SysResult<()> {
        if level != SOL_SOCKET {
            return Err(Errno::EOPNOTSUPP);
        }
        let int = || -> SysResult<i32> {
            let b: [u8; 4] = val
                .get(..4)
                .ok_or(Errno::EINVAL)?
                .try_into()
                .map_err(|_| Errno::EINVAL)?;
            Ok(i32::from_ne_bytes(b))
        };
        let tv = || -> SysResult<Option<i128>> {
            let b = val.get(..16).ok_or(Errno::EINVAL)?;
            let s = i64::from_ne_bytes(b[..8].try_into().map_err(|_| Errno::EINVAL)?);
            let us = i64::from_ne_bytes(b[8..].try_into().map_err(|_| Errno::EINVAL)?);
            if !(0..1_000_000).contains(&us) {
                // Linux reports EDOM for too many microseconds.
                return Err(Errno(crate::linux::errno::EDOM));
            }
            let ns = (i128::from(s) * 1_000_000 + i128::from(us)) * 1000;
            Ok(if ns <= 0 { None } else { Some(ns) })
        };
        let mut o = lock(&self.used().opts);
        match opt {
            SO_SNDBUF | SO_SNDBUFFORCE => {
                // Linux doubles the value for its own bookkeeping.
                o.sndbuf = int()?.clamp(2304, i32::MAX / 2) * 2;
            }
            SO_RCVBUF | SO_RCVBUFFORCE => {
                o.rcvbuf = int()?.clamp(2304, i32::MAX / 2) * 2;
            }
            SO_PASSCRED => o.passcred = int()? != 0,
            SO_REUSEADDR => o.reuseaddr = int()? != 0,
            SO_KEEPALIVE => o.keepalive = int()? != 0,
            SO_LINGER => {
                let a = int()?;
                let b = val.get(4..8).ok_or(Errno::EINVAL)?;
                o.linger = [
                    a,
                    i32::from_ne_bytes(b.try_into().map_err(|_| Errno::EINVAL)?),
                ];
            }
            SO_RCVTIMEO => o.rcvtimeo = tv()?,
            SO_SNDTIMEO => o.sndtimeo = tv()?,
            SO_RCVLOWAT => {
                int()?;
            }
            // As on Linux for a socket of any family; a local one uses no
            // adapter.
            SO_BINDTOIFINDEX => {
                let v = u32::try_from(int()?).map_err(|_| Errno::EINVAL)?;
                let known =
                    || crate::sys::netif::adapters().is_ok_and(|l| l.iter().any(|a| a.index == v));
                if v != 0 && !known() {
                    return Err(Errno(crate::linux::errno::ENODEV));
                }
            }
            _ => return Err(Errno::ENOPROTOOPT),
        }
        Ok(())
    }
}

/// Whether a message of `len` bytes (a part of it, on a stream) may go now to
/// the socket of another process that `q` stands for.
fn fits_now(q: &Queue, ty: i32, len: usize) -> bool {
    // One alone always may.
    let over = wire::overhead(0);
    let need = if ty == SOCK_STREAM { 1 } else { len };
    q.bytes == 0 || q.bytes + over + need <= q.cap
}

/// Takes what the socket that `q` stands for has said since.
fn refresh(q: &QueueRef) {
    let c = lock(q).remote.as_ref().map(|r| r.0.clone());
    if let Some(c) = c {
        c.pump();
    }
}

impl FileOps for Socket {
    fn read(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let r = self.recv(file, buf.len(), 0)?;
        crate::pipe::copy_to_user(buf, 0, &r.data)?;
        Ok(r.data.len())
    }

    fn write(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let data = crate::pipe::copy_from_user(buf, 0, buf.len())?;
        self.send(file, &data, SendAnc::default(), None, 0)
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

    /// `SIOCINQ` (`FIONREAD`): unread bytes of a stream or
    /// sequenced-packet socket, the size of the next datagram of a
    /// datagram socket (Linux's `unix_inq_len`); `SIOCOUTQ`: bytes sent
    /// and not yet read by the peer. A listening socket is `EINVAL`.
    fn ioctl(&self, _file: &OpenFile, cmd: u32, arg: usize) -> SysResult<i64> {
        use crate::linux::ioctl::{FIONREAD, TIOCOUTQ};
        match cmd {
            FIONREAD => {
                if lock(&self.used().state).backlog.is_some() {
                    return Err(Errno::EINVAL);
                }
                self.catch_up();
                let q = lock(&self.used().rx);
                let n = if self.inner.ty == SOCK_DGRAM {
                    q.msgs.front().map_or(0, |m| m.data.len())
                } else {
                    q.msgs.iter().map(|m| m.data.len() - m.read).sum()
                };
                crate::fd::put_int(arg, n.min(i32::MAX as usize) as i32)
            }
            TIOCOUTQ => {
                let st = lock(&self.used().state);
                if st.backlog.is_some() {
                    return Err(Errno::EINVAL);
                }
                let n = st.peer.as_ref().map_or(0, |p| lock(&p.rx).bytes);
                crate::fd::put_int(arg, n.min(i32::MAX as usize) as i32)
            }
            _ => Err(Errno::ENOTTY),
        }
    }

    fn poll(&self) -> u32 {
        self.used();
        self.catch_up();
        let full = {
            let st = lock(&self.inner.state);
            let p = st.peer.as_ref().map(|p| p.rx.clone());
            p.filter(|q| {
                let q = lock(q);
                q.remote.is_some() && !fits_now(&q, SOCK_STREAM, 1)
            })
        };
        if let Some(q) = full {
            refresh(&q);
        }
        let st = lock(&self.inner.state);
        if let Some((q, _)) = &st.backlog {
            return if q.is_empty() { 0 } else { POLLIN | POLLRDNORM };
        }
        let mut ev = 0;
        let ended;
        {
            let q = lock(&self.used().rx);
            ended = q.eof;
            if !q.msgs.is_empty() {
                ev |= POLLIN | POLLRDNORM;
            }
            if q.eof || st.shut_rd {
                ev |= POLLIN | POLLRDNORM | POLLRDHUP;
            }
        }
        match &st.peer {
            Some(p) => {
                let q = lock(&p.rx);
                if q.closed {
                    if self.inner.ty != SOCK_DGRAM {
                        ev |= POLLHUP;
                    }
                    ev |= POLLOUT | POLLWRNORM;
                } else if !st.shut_wr {
                    let room = match &q.remote {
                        Some(_) => fits_now(&q, SOCK_STREAM, 1),
                        None => q.bytes < q.cap,
                    };
                    if room || q.deaf {
                        ev |= POLLOUT | POLLWRNORM;
                    }
                }
                // The other side shut both directions down.
                if q.deaf && ended && self.inner.ty != SOCK_DGRAM {
                    ev |= POLLHUP;
                }
            }
            None if self.inner.ty == SOCK_DGRAM => ev |= POLLOUT | POLLWRNORM,
            None => ev |= POLLOUT | POLLWRNORM | POLLHUP,
        }
        if st.shut_rd && st.shut_wr {
            ev |= POLLHUP;
        }
        ev
    }
}

fn check_type(ty: i32) -> SysResult<i32> {
    match ty & SOCK_TYPE_MASK {
        SOCK_STREAM | SOCK_SEQPACKET | SOCK_DGRAM => Ok(ty & SOCK_TYPE_MASK),
        // AF_UNIX treats raw sockets as datagram sockets.
        SOCK_RAW => Ok(SOCK_DGRAM),
        _ => Err(Errno::ESOCKTNOSUPPORT),
    }
}

fn install(s: Socket, ty: i32) -> SysResult<i32> {
    let f = Arc::new(OpenFile::new(
        Box::new(s),
        O_RDWR | (ty as u32 & O_NONBLOCK),
    ));
    FDS.insert(f, ty & SOCK_CLOEXEC != 0, 0)
}

fn check_args(domain: i32, ty: i32, protocol: i32) -> SysResult<i32> {
    if ty & !(SOCK_TYPE_MASK | SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    if domain != AF_UNIX {
        return Err(Errno::EAFNOSUPPORT);
    }
    let base = check_type(ty)?;
    if protocol != 0 && protocol != AF_UNIX {
        return Err(Errno::EPROTONOSUPPORT);
    }
    Ok(base)
}

/// `socket`.
pub fn socket(domain: i32, ty: i32, protocol: i32) -> SysResult<i32> {
    let base = check_args(domain, ty, protocol)?;
    install(Socket::of(Inner::new(base)), ty)
}

/// `socketpair`.
pub fn socketpair(domain: i32, ty: i32, protocol: i32) -> SysResult<[i32; 2]> {
    let base = check_args(domain, ty, protocol)?;
    let (a, b) = (Inner::new(base), Inner::new(base));
    lock(&a.state).peer = Some(Peer {
        rx: b.rx.clone(),
        name: None,
        sink: None,
    });
    lock(&b.state).peer = Some(Peer {
        rx: a.rx.clone(),
        name: None,
        sink: None,
    });
    let fa = install(Socket::of(a), ty)?;
    match install(Socket::of(b), ty) {
        Ok(fb) => Ok([fa, fb]),
        Err(e) => {
            let _ = FDS.close(fa);
            Err(e)
        }
    }
}

/// A connected pair of socket objects outside the descriptor table, for
/// the host's bridges ([`crate::hostsock`]): one end is installed for the
/// guest, the host keeps the other.
pub(crate) fn pair_objects(ty: i32) -> (Socket, Socket) {
    let (a, b) = (Inner::new(ty), Inner::new(ty));
    lock(&a.state).peer = Some(Peer {
        rx: b.rx.clone(),
        name: None,
        sink: None,
    });
    lock(&b.state).peer = Some(Peer {
        rx: a.rx.clone(),
        name: None,
        sink: None,
    });
    (Socket::of(a), Socket::of(b))
}

impl Socket {
    /// The socket's inode number (its identity while it is open).
    pub fn ino(&self) -> u64 {
        self.inner.ino
    }
}

/// The socket behind `fd`, with its description.
pub fn socket_of(fd: i32) -> SysResult<Arc<OpenFile>> {
    let f = FDS.get(fd)?;
    if f.downcast::<Socket>().is_none() {
        return Err(Errno::ENOTSOCK);
    }
    Ok(f)
}

/// `accept4`: the new descriptor and the peer's name.
pub fn accept4(fd: i32, flags: i32) -> SysResult<(i32, Option<Name>)> {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Err(Errno::EINVAL);
    }
    let f = socket_of(fd)?;
    let s = f.downcast::<Socket>().ok_or(Errno::ENOTSOCK)?;
    let ty = s.ty();
    let (c, name) = s.accept(&f)?;
    Ok((install(c, ty | flags)?, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sock(fd: i32) -> Arc<OpenFile> {
        socket_of(fd).unwrap()
    }

    fn send(fd: i32, data: &[u8], fds: &[i32]) -> SysResult<usize> {
        let f = sock(fd);
        let anc = SendAnc {
            fds: fds.iter().map(|&d| FDS.get(d).unwrap()).collect(),
        };
        f.downcast::<Socket>().unwrap().send(&f, data, anc, None, 0)
    }

    fn recv(fd: i32, max: usize, flags: i32) -> SysResult<Received> {
        let f = sock(fd);
        f.downcast::<Socket>().unwrap().recv(&f, max, flags)
    }

    /// Go's runtime asks `access(W_OK)` for the log's socket before it
    /// writes there, and `stat` tells its type.
    #[test]
    fn a_socket_of_the_host_is_there_before_it_is_connected_to() {
        use crate::fs::{faccessat, fstatat};
        use crate::linux::stat::S_IFMT;
        const R_OK: i32 = 4;
        const W_OK: i32 = 2;
        let access = |path: &[u8], mode| faccessat(AT_FDCWD, path, mode, 0);
        let log = b"/dev/socket/lx-test-log";
        assert_eq!(access(log, W_OK), Err(Errno::ENOENT));
        register_sink("/dev/socket/lx-test-log", |_| {}).unwrap();
        assert_eq!(access(log, W_OK), Ok(()));
        assert_eq!(access(log, R_OK), Err(Errno::EACCES), "the log is written");
        let st = fstatat(AT_FDCWD, log, 0).unwrap();
        assert_eq!(st.mode & S_IFMT, S_IFSOCK);

        register_service("/dev/socket/lx-test-service", |_| {}).unwrap();
        assert_eq!(access(b"/dev/socket/lx-test-service", R_OK | W_OK), Ok(()));
        let deny: Access = || Err(Errno::EACCES);
        register_restricted_service("/dev/socket/lx-test-denied", |_| {}, deny).unwrap();
        let denied = b"/dev/socket/lx-test-denied";
        assert_eq!(access(denied, 0), Ok(()), "it is there");
        assert_eq!(access(denied, W_OK), Err(Errno::EACCES));
    }

    #[test]
    fn stream_pair_keeps_descriptor_boundaries() {
        let [a, b] = socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0).unwrap();
        let [p, q] = crate::pipe::pipe2(0).unwrap();
        assert_eq!(send(a, b"ab", &[]), Ok(2));
        assert_eq!(send(a, b"cd", &[p]), Ok(2));
        assert_eq!(send(a, b"ef", &[q]), Ok(2));
        // A read runs into a message with descriptors and ends after it.
        let r = recv(b, 3, MSG_PEEK).unwrap();
        assert_eq!((r.data.as_slice(), r.fds.len()), (b"abc".as_slice(), 1));
        let r = recv(b, 16, 0).unwrap();
        assert_eq!((r.data.as_slice(), r.fds.len()), (b"abcd".as_slice(), 1));
        assert!(Arc::ptr_eq(&r.fds[0], &FDS.get(p).unwrap()));
        // The descriptors stay with the first byte.
        let r = recv(b, 1, 0).unwrap();
        assert_eq!((r.data.as_slice(), r.fds.len()), (b"e".as_slice(), 1));
        let r = recv(b, 16, 0).unwrap();
        assert_eq!((r.data.as_slice(), r.fds.len()), (b"f".as_slice(), 0));
        assert_eq!(
            recv(b, 16, MSG_DONTWAIT).map(|r| r.data),
            Err(Errno::EAGAIN)
        );
        crate::fs::close(a).unwrap();
        assert_eq!(recv(b, 16, 0).map(|r| r.data), Ok(Vec::new()));
        assert_ne!(FDS.get(b).unwrap().ops().poll() & POLLHUP, 0);
        assert_eq!(
            sock(b).downcast::<Socket>().unwrap().send(
                &sock(b),
                b"x",
                SendAnc::default(),
                None,
                MSG_NOSIGNAL
            ),
            Err(Errno::EPIPE)
        );
        for fd in [b, p, q] {
            crate::fs::close(fd).unwrap();
        }
    }

    /// A socket is found by every path that leads to it: programs put a
    /// short link to the directory of a socket whose path is too long.
    #[test]
    fn a_socket_is_found_through_a_link() {
        let d = crate::fs::tests::test_dir("socket-links");
        crate::fs::symlinkat(b"socket-links", AT_FDCWD, b"/s").unwrap();
        let address = |p: &str| {
            let mut b = (AF_UNIX as u16).to_ne_bytes().to_vec();
            b.extend_from_slice(p.as_bytes());
            b.push(0);
            parse_addr(&b).unwrap()
        };
        let s = socket(AF_UNIX, SOCK_DGRAM, 0).unwrap();
        let c = socket(AF_UNIX, SOCK_DGRAM, 0).unwrap();
        let to = sock(s);
        to.downcast::<Socket>()
            .unwrap()
            .bind(address(&format!("{d}/a")))
            .unwrap();
        let f = sock(c);
        f.downcast::<Socket>()
            .unwrap()
            .send(&f, b"ping", SendAnc::default(), Some(address("/s/a")), 0)
            .unwrap();
        assert_eq!(recv(s, 16, 0).unwrap().data, b"ping");
        for fd in [s, c] {
            crate::fs::close(fd).unwrap();
        }
    }

    #[test]
    fn seqpacket_truncates_and_dgram_names() {
        let [a, b] = socketpair(AF_UNIX, SOCK_SEQPACKET, 0).unwrap();
        send(a, b"hello", &[]).unwrap();
        let r = recv(b, 2, 0).unwrap();
        assert_eq!(
            (r.data.as_slice(), r.len, r.flags),
            (b"he".as_slice(), 2, MSG_TRUNC)
        );
        send(a, b"hello", &[]).unwrap();
        let r = recv(b, 2, MSG_TRUNC).unwrap();
        assert_eq!(r.len, 5);
        crate::fs::close(a).unwrap();
        crate::fs::close(b).unwrap();

        let name = Name::Abstract(b"lx-test-dgram".to_vec());
        let s = socket(AF_UNIX, SOCK_DGRAM, 0).unwrap();
        let c = socket(AF_UNIX, SOCK_DGRAM, 0).unwrap();
        sock(s)
            .downcast::<Socket>()
            .unwrap()
            .bind(Addr::Name(name.clone()))
            .unwrap();
        let cs = sock(c);
        let cs = cs.downcast::<Socket>().unwrap();
        assert_eq!(cs.bind(Addr::Name(name.clone())), Err(Errno::EADDRINUSE));
        cs.bind(Addr::Unnamed).unwrap();
        let f = sock(c);
        cs.send(
            &f,
            b"ping",
            SendAnc::default(),
            Some(Addr::Name(name.clone())),
            0,
        )
        .unwrap();
        let r = recv(s, 16, 0).unwrap();
        assert_eq!(r.data, b"ping");
        assert_eq!(r.from, cs.name());
        crate::fs::close(s).unwrap();
        assert_eq!(
            cs.send(&f, b"x", SendAnc::default(), Some(Addr::Name(name)), 0),
            Err(Errno::ECONNREFUSED)
        );
        crate::fs::close(c).unwrap();
        assert_eq!(socket(AF_INET, SOCK_STREAM, 0), Err(Errno::EAFNOSUPPORT));
        assert_eq!(socket(AF_UNIX, 9, 0), Err(Errno::ESOCKTNOSUPPORT));
    }

    #[test]
    fn listen_connect_accept() {
        let name = Name::Abstract(b"lx-test-stream".to_vec());
        let l = socket(AF_UNIX, SOCK_STREAM, 0).unwrap();
        let ls = sock(l);
        let lsock = ls.downcast::<Socket>().unwrap();
        assert_eq!(lsock.listen(1), Err(Errno::EINVAL));
        lsock.bind(Addr::Name(name.clone())).unwrap();
        lsock.listen(4).unwrap();
        let c = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0).unwrap();
        let cf = sock(c);
        let cs = cf.downcast::<Socket>().unwrap();
        assert_eq!(FDS.get(l).unwrap().ops().poll(), 0);
        cs.connect(&cf, Addr::Name(name.clone())).unwrap();
        assert_eq!(
            cs.connect(&cf, Addr::Name(name.clone())),
            Err(Errno::EISCONN)
        );
        assert_eq!(FDS.get(l).unwrap().ops().poll(), POLLIN | POLLRDNORM);
        let (s, peer) = accept4(l, SOCK_CLOEXEC).unwrap();
        assert_eq!(peer, None);
        assert_eq!(cs.peer_name(), Ok(Some(name.clone())));
        send(c, b"hi", &[]).unwrap();
        assert_eq!(recv(s, 8, 0).unwrap().data, b"hi");
        let cred = sock(s)
            .downcast::<Socket>()
            .unwrap()
            .getsockopt(SOL_SOCKET, SO_PEERCRED)
            .unwrap();
        assert_eq!(&cred[..4], &crate::process::getpid().to_ne_bytes());
        sock(s)
            .downcast::<Socket>()
            .unwrap()
            .shutdown(SHUT_WR)
            .unwrap();
        assert_eq!(recv(c, 8, 0).unwrap().data, Vec::<u8>::new());
        drop(cf);
        drop(ls);
        for fd in [l, c, s] {
            crate::fs::close(fd).unwrap();
        }
        let c = socket(AF_UNIX, SOCK_STREAM, 0).unwrap();
        let cf = sock(c);
        assert_eq!(
            cf.downcast::<Socket>()
                .unwrap()
                .connect(&cf, Addr::Name(name)),
            Err(Errno::ECONNREFUSED)
        );
        crate::fs::close(c).unwrap();
    }

    #[test]
    fn fionread_and_outq() {
        use crate::fd::ioctl;
        use crate::linux::ioctl::{FIONREAD, TCGETS, TIOCOUTQ};
        let mut n = -1i32;
        let np = &mut n as *mut i32 as usize;
        let [a, b] = socketpair(AF_UNIX, SOCK_STREAM, 0).unwrap();
        send(a, b"hello", &[]).unwrap();
        send(a, b"abc", &[]).unwrap();
        assert_eq!(ioctl(a, TIOCOUTQ, np), Ok(0));
        assert_eq!(n, 8);
        assert_eq!(ioctl(b, FIONREAD, np), Ok(0));
        assert_eq!(n, 8);
        recv(b, 2, 0).unwrap();
        assert_eq!(ioctl(b, FIONREAD, np), Ok(0));
        assert_eq!(n, 6);
        assert_eq!(ioctl(b, TCGETS, np), Err(Errno::ENOTTY));
        crate::fs::close(a).unwrap();
        crate::fs::close(b).unwrap();
        // Datagrams: the size of the next one.
        let [a, b] = socketpair(AF_UNIX, SOCK_DGRAM, 0).unwrap();
        assert_eq!(ioctl(b, FIONREAD, np), Ok(0));
        assert_eq!(n, 0);
        send(a, b"hello", &[]).unwrap();
        send(a, b"abc", &[]).unwrap();
        assert_eq!(ioctl(b, FIONREAD, np), Ok(0));
        assert_eq!(n, 5);
        crate::fs::close(a).unwrap();
        crate::fs::close(b).unwrap();
    }
}
