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
const PATIENCE: Duration = Duration::from_secs(1);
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
    // It opened the pipe before it answered.
    mine.accept(None, Some(Duration::ZERO))
        .map_err(|_| Errno::ECONNREFUSED)?;
    let pipe = mine.into_pipe().map_err(|_| Errno::ENOMEM)?;
    let pid = pipe.peer_pid().map_err(|_| Errno::ECONNREFUSED)?;
    if guest.peer_pid().ok() != Some(pid) {
        return Err(Errno::ECONNREFUSED);
    }
    Ok(Ok((pipe, pid)))
}
