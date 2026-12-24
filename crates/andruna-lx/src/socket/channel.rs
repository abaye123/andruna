//! A connection between sockets of two processes (ADR 0272): one duplex
//! message pipe, and here its end in this process.
//!
//! Who sends writes to the pipe itself, so what was sent is there for the
//! other side when the call returns, also when this process ends right
//! after. What arrives goes to the socket's receive queue, taken from the
//! pipe by whoever is first ([`Channel::pump`]): a thread that waits for it,
//! which wakes readers and `poll`, or a call that may not wait and finds the
//! queue empty.
//!
//! The pipe never makes a sender wait. Each side may have a window of bytes
//! on its way, and gets them back when the other side's app has read them;
//! waiting for that is a wait on lx objects like any other, with no lock
//! held. A side that sends more than the window is not lx, and is cut off.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use andruna_seqpacket::{Send, SeqPacket};
use windows::Win32::Foundation::HANDLE;

use super::wire::{self, Fd, Frame};
use super::{Msg, Name, Queue, QueueRef, WINDOW, new_queue};
use crate::errno::{Errno, SysResult};
use crate::fd::OpenFile;
use crate::linux::fcntl::{O_NONBLOCK, SEEK_CUR, SEEK_SET};
use crate::sys::child::Process;
use crate::util::lock;
use crate::{passed, waitq};

/// What the pipe holds in each direction: more than can be on its way.
pub(super) const PIPE: u32 = 512 * 1024;
/// The connections of this process with others; each has a thread.
const MAX_CHANNELS: usize = 512;
/// How many frames one call takes: a peer that never stops sending (which
/// takes frames without a message) does not keep a caller for ever.
const FRAMES: usize = 4096;

static CHANNELS: AtomicUsize = AtomicUsize::new(0);

/// A connection counted in [`CHANNELS`].
#[derive(Debug)]
pub(super) struct Permit(());

impl Permit {
    pub(super) fn new() -> SysResult<Permit> {
        if CHANNELS.fetch_add(1, Ordering::SeqCst) >= MAX_CHANNELS {
            CHANNELS.fetch_sub(1, Ordering::SeqCst);
            return Err(Errno::ENOMEM);
        }
        Ok(Permit(()))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        CHANNELS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What was taken and not read, and what was read and not said.
#[derive(Debug, Default)]
struct Credit {
    held: usize,
    owed: usize,
}

#[derive(Debug)]
pub(super) struct Channel {
    /// None when the connection is over: the other side then sees its end.
    pipe: Mutex<Option<Arc<SeqPacket>>>,
    /// The other process, as Windows says.
    pid: u32,
    /// Where what arrives goes.
    rx: QueueRef,
    /// The queue that stands here for the other side's.
    tx: Weak<Mutex<Queue>>,
    /// Messages from many senders share `rx`: the end of one is not its end.
    datagrams: bool,
    /// Held by who takes frames: the message that is not complete, and the
    /// size of its head.
    reading: Mutex<Option<(Msg, usize)>>,
    credit: Mutex<Credit>,
    /// The socket here was closed.
    closing: AtomicBool,
    over: AtomicBool,
    /// Given back when the connection is over, also while its socket or a
    /// list still has it.
    permit: Mutex<Option<Permit>>,
}

/// The sending side of a connection in the queue that stands for the other
/// socket's. The connection closes with it.
#[derive(Debug)]
pub(super) struct Remote(pub(super) Arc<Channel>);

impl Drop for Remote {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// A message in the receive queue counts until it was read or dropped.
#[derive(Debug)]
pub(super) struct Held {
    channel: Weak<Channel>,
    size: usize,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(c) = self.channel.upgrade() {
            c.was_read(self.size);
        }
    }
}

/// Descriptors that are open in the other process and not sent yet.
pub(super) struct Sending {
    process: Process,
    pub(super) fds: Vec<Fd>,
}

impl Sending {
    /// Opens `files` in the process on the other side of `c`. `EOPNOTSUPP`
    /// when one of them is of a kind that cannot be passed.
    pub(super) fn new(c: &Channel, files: &[Arc<OpenFile>]) -> SysResult<Sending> {
        let process = crate::sys::sibling::for_handles(c.pid)?;
        // Still connected, so the id is not another process's by now.
        if c.pipe().is_none_or(|p| p.has_message().is_err()) {
            return Err(Errno::EPIPE);
        }
        let mut s = Sending {
            process,
            fds: Vec::with_capacity(files.len()),
        };
        for f in files {
            let e = passed::export(f).ok_or(Errno::EOPNOTSUPP)?;
            let handle = s.process.duplicate_in(e.handle)?;
            s.fds.push(Fd {
                kind: e.kind as u8,
                handle,
                flags: f.get_fl(),
                pos: f.seek(0, SEEK_CUR).unwrap_or(0),
            });
        }
        Ok(s)
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        for f in &self.fds {
            self.process.close_in(f.handle);
        }
    }
}

/// The description of a descriptor that came.
fn received(f: &Fd) -> Arc<OpenFile> {
    // SAFETY: the other side duplicated the handle into this process for
    // this message. It is a process of the same app, which could close any
    // handle here in any case (ADR 0272).
    let file = unsafe {
        passed::adopt(
            HANDLE(f.handle as usize as *mut _),
            u32::from(f.kind),
            f.flags,
        )
    };
    if f.flags & O_NONBLOCK != 0 {
        file.set_fl(file.status_flags() | O_NONBLOCK);
    }
    if f.pos != 0 {
        let _ = file.seek(f.pos as i64, SEEK_SET);
    }
    file
}

impl Channel {
    /// The connection `pipe` to the process `pid`: what comes goes to `rx`.
    /// The result stands for the socket on the other side.
    pub(super) fn start(
        pipe: SeqPacket,
        pid: u32,
        rx: &QueueRef,
        datagrams: bool,
        permit: Permit,
    ) -> SysResult<QueueRef> {
        let tx = new_queue();
        let c = Arc::new(Channel {
            pipe: Mutex::new(Some(Arc::new(pipe))),
            pid,
            rx: rx.clone(),
            tx: Arc::downgrade(&tx),
            datagrams,
            reading: Mutex::new(None),
            credit: Mutex::default(),
            closing: AtomicBool::new(false),
            over: AtomicBool::new(false),
            permit: Mutex::new(Some(permit)),
        });
        lock(&tx).remote = Some(Remote(c.clone()));
        {
            let mut q = lock(rx);
            q.sources.retain(|s| s.strong_count() > 0);
            q.sources.push(Arc::downgrade(&c));
        }
        let failed = c.clone();
        std::thread::Builder::new()
            .name("lx-local-rd".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                while let Some(p) = c.pipe() {
                    let more = p.wait_message().is_ok();
                    drop(p);
                    c.pump();
                    if !more {
                        c.finish();
                    }
                }
            })
            .map_err(|_| {
                // Never began: its end is not the end of `rx`.
                failed.over.store(true, Ordering::SeqCst);
                lock(&failed.pipe).take();
                Errno::ENOMEM
            })?;
        Ok(tx)
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    #[cfg(test)]
    pub(super) fn counted(&self) -> bool {
        lock(&self.permit).is_some()
    }

    fn pipe(&self) -> Option<Arc<SeqPacket>> {
        lock(&self.pipe).clone()
    }

    /// Writes a message to the pipe, whole; the caller holds the lock of the
    /// queue that stands for the other side, which keeps messages apart.
    /// `sending` has the descriptors in `head`, which are the other side's
    /// with the first frame. False when that side is gone.
    pub(super) fn send(&self, head: Vec<u8>, data: &[u8], sending: &mut Option<Sending>) -> bool {
        wire::frames(head, data, |f| {
            let ok = self.say(f);
            if ok && let Some(s) = sending {
                s.fds.clear();
            }
            ok
        })
    }

    pub(super) fn fin(&self) {
        self.say(&Frame::Fin.encode());
    }

    pub(super) fn deaf(&self) {
        self.say(&Frame::Deaf.encode());
    }

    /// There is always room, unless the other side does not take what it
    /// should.
    fn say(&self, frame: &[u8]) -> bool {
        self.pipe()
            .is_some_and(|p| p.send(frame, Send::NonBlock).is_ok())
    }

    /// The app here read a message, or part of the last one.
    fn was_read(&self, size: usize) {
        let owed = {
            let mut c = lock(&self.credit);
            c.held = c.held.saturating_sub(size);
            c.owed += size;
            // Not after each of many, but always when nothing is left: the
            // other side may wait for the whole window.
            if c.held > 0 && c.owed < WINDOW / 8 {
                return;
            }
            std::mem::take(&mut c.owed)
        };
        if !self.over.load(Ordering::SeqCst) {
            self.say(&Frame::Read(owed as u32).encode());
        }
    }

    /// Takes what is in the pipe, without waiting for more. No lock of a
    /// queue or a socket may be held.
    pub(super) fn pump(self: &Arc<Self>) {
        // Dropped last: closing a descriptor can do anything.
        let mut unused = Vec::new();
        let mut changed = false;
        {
            let mut part = lock(&self.reading);
            for _ in 0..FRAMES {
                let Some(p) = self.pipe() else {
                    break;
                };
                match p.has_message() {
                    Ok(false) => break,
                    Ok(true) => {
                        let ok = p.recv(None).is_ok_and(|m| {
                            Frame::parse(&m).is_some_and(|f| self.take(&mut part, f, &mut unused))
                        });
                        if !ok {
                            self.finish();
                        }
                    }
                    Err(_) => self.finish(),
                }
                changed = true;
            }
            if self.over.load(Ordering::SeqCst) {
                unused.extend(part.take().map(|(m, _)| m));
            }
        }
        if self.closing.load(Ordering::SeqCst) {
            self.finish();
        }
        if changed {
            waitq::notify();
        }
    }

    /// Deals with a frame; false when the other side may not send it.
    fn take(
        self: &Arc<Self>,
        part: &mut Option<(Msg, usize)>,
        f: Frame,
        unused: &mut Vec<Msg>,
    ) -> bool {
        match f {
            Frame::Data {
                more,
                from,
                fds,
                head,
                data,
            } => {
                let m = Msg {
                    data: data.to_vec(),
                    fds: fds.iter().map(received).collect(),
                    from,
                    pid: self.pid,
                    ..Msg::default()
                };
                if part.is_some() {
                    unused.push(m);
                    return false;
                }
                self.keep(part, (m, head), more, unused)
            }
            Frame::Rest { more, data } => {
                let Some((mut m, head)) = part.take() else {
                    return false;
                };
                m.data.extend_from_slice(data);
                self.keep(part, (m, head), more, unused)
            }
            Frame::Read(n) => {
                if let Some(tx) = self.tx.upgrade() {
                    let mut q = lock(&tx);
                    q.bytes = q.bytes.saturating_sub(n as usize);
                }
                true
            }
            Frame::Fin => {
                if !self.datagrams {
                    lock(&self.rx).eof = true;
                }
                true
            }
            Frame::Deaf => {
                if let Some(tx) = self.tx.upgrade() {
                    lock(&tx).deaf = true;
                }
                true
            }
        }
    }

    /// Puts a message into the receive queue when it is whole.
    fn keep(
        self: &Arc<Self>,
        part: &mut Option<(Msg, usize)>,
        (mut m, head): (Msg, usize),
        more: bool,
        unused: &mut Vec<Msg>,
    ) -> bool {
        let size = m.data.len() + wire::overhead(head);
        let fits = {
            let mut c = lock(&self.credit);
            let fits = c.held + size <= wire::MOST;
            if fits && !more {
                c.held += size;
            }
            fits
        };
        if !fits {
            unused.push(m);
            return false;
        }
        if more {
            *part = Some((m, head));
            return true;
        }
        m.held = Some(Held {
            channel: Arc::downgrade(self),
            size,
        });
        let mut q = lock(&self.rx);
        if q.closed {
            drop(q);
            unused.push(m);
        } else {
            q.bytes += m.data.len();
            q.msgs.push_back(m);
        }
        true
    }

    /// The connection is at its end: the other side closed or its process
    /// ended, and what it had sent was taken.
    fn finish(&self) {
        if self.over.swap(true, Ordering::SeqCst) {
            return;
        }
        if !self.datagrams {
            lock(&self.rx).eof = true;
        }
        if let Some(tx) = self.tx.upgrade() {
            lock(&tx).closed = true;
        }
        // Closed when nobody uses it any more, which this ends too.
        if let Some(p) = lock(&self.pipe).take() {
            p.shutdown();
        }
        lock(&self.permit).take();
        waitq::notify();
    }

    /// The socket here is closed. What this side sent stays in the pipe for
    /// the other; descriptors that came and nobody took are closed.
    pub(super) fn close(self: &Arc<Self>) {
        self.closing.store(true, Ordering::SeqCst);
        // Who holds the lock sees `closing` after giving it up.
        let mine = self.reading.try_lock().is_ok();
        if mine {
            self.pump();
        }
    }
}

/// The queue `q` counts what is on its way to another process.
pub(super) fn head_of(from: Option<&Name>, fds: &[Fd]) -> (Vec<u8>, usize) {
    let h = wire::head(from, fds);
    let over = wire::overhead(h.len());
    (h, over)
}
