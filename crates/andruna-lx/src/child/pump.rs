//! Pumps between lx's pipes and the Windows pipes a child process holds.
//!
//! An lx pipe exists inside this process only ([`crate::pipe`]). When a
//! child's descriptor is one end of such a pipe, the child gets one end of
//! a Windows pipe instead, and a thread of this process copies between the
//! two. The pump holds the lx end the child would have held, so the
//! counts of readers and writers are Linux's: the parent reads the end of
//! the child's output once the child (and every other writer) is done.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::errno::Errno;
use crate::fd::OpenFile;
use crate::linux::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use crate::sys::OwnedHandle;
use crate::sys::child as os;
use crate::util::{UserBuf, lock};
use crate::waitq;

const CHUNK: usize = 64 << 10;

/// A [`to_child`] pump that runs.
struct Running {
    /// Between two pipes: it took something that is not in the child's yet.
    busy: AtomicBool,
    file: Arc<OpenFile>,
}

static RUNNING: Mutex<Vec<Arc<Running>>> = Mutex::new(Vec::new());

impl Running {
    fn pending(&self) -> bool {
        // In this order: `busy` is set before the pipe is emptied.
        self.file.ops().poll() & POLLIN != 0 || self.busy.load(Ordering::SeqCst)
    }
}

/// Waits until the children have what was written to their pipes, for at
/// most `limit`. On Linux that stays in a pipe when the writer ends; here
/// it would end with this process. What is written after that, by another
/// child, is lost.
pub(crate) fn drain(limit: Duration) {
    let end = Instant::now() + limit;
    while lock(&RUNNING).iter().any(|r| r.pending()) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Copies what is written to the lx pipe whose read end is `file` into
/// the child's Windows pipe `w` (the child's input). Ends at the pipe's
/// end, when the child stops reading, or when the child ends (`gone`).
pub(crate) fn to_child(pid: i32, file: Arc<OpenFile>, w: OwnedHandle, gone: Arc<AtomicBool>) {
    let me = Arc::new(Running {
        busy: AtomicBool::new(false),
        file: file.clone(),
    });
    lock(&RUNNING).push(me.clone());
    let end = {
        let me = me.clone();
        move || lock(&RUNNING).retain(|r| !Arc::ptr_eq(r, &me))
    };
    let ended = end.clone();
    let run = move || {
        let mut buf = vec![0u8; CHUNK];
        loop {
            me.busy.store(false, Ordering::SeqCst);
            let ready = waitq::wait_until(None, || {
                if gone.load(Ordering::SeqCst) {
                    return Err(Errno::EPIPE);
                }
                Ok((file.ops().poll() & (POLLIN | POLLHUP | POLLERR) != 0).then_some(()))
            });
            match ready {
                Ok(()) => {}
                Err(Errno::EINTR) => continue,
                Err(_) => break,
            }
            me.busy.store(true, Ordering::SeqCst);
            let n = match file.read(UserBuf::from_mut(&mut buf)) {
                Ok(0) => break,
                Ok(n) => n,
                Err(Errno::EAGAIN | Errno::EINTR) => continue,
                Err(_) => break,
            };
            if os::write_all(w.raw(), &buf[..n]).is_err() {
                break;
            }
        }
        // Dropping `w` ends the child's input; dropping `file` (here and in
        // `RUNNING`) gives up the read end.
        ended();
    };
    if let Err(e) = std::thread::Builder::new()
        .name(format!("lx-child-{pid}-in"))
        .spawn(run)
    {
        end();
        eprintln!("child {pid}: no input pump: {e}");
    }
}

/// Copies what the child writes to its Windows pipe `r` into the lx pipe
/// whose write end is `file`. Ends when the child's end closes (the child
/// ended or closed it) or when nothing reads the lx pipe any more.
pub(crate) fn from_child(pid: i32, r: OwnedHandle, file: Arc<OpenFile>) {
    let run = move || {
        let mut buf = vec![0u8; CHUNK];
        'outer: loop {
            let n = match os::read(r.raw(), &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut off = 0;
            while off < n {
                if file.ops().poll() & POLLERR != 0 {
                    // No reader left: the child's next write fails.
                    break 'outer;
                }
                match file.write(UserBuf::from_ref(&buf[off..n])) {
                    Ok(k) => off += k,
                    Err(Errno::EINTR) => {}
                    Err(Errno::EAGAIN) => {
                        let _ = waitq::wait_until(None, || {
                            Ok((file.ops().poll() & (POLLOUT | POLLERR) != 0).then_some(()))
                        });
                    }
                    Err(_) => break 'outer,
                }
            }
        }
        // Dropping `file` gives up the write end: the parent reads the
        // end of the data once every other writer is gone too.
    };
    if let Err(e) = std::thread::Builder::new()
        .name(format!("lx-child-{pid}-out"))
        .spawn(run)
    {
        eprintln!("child {pid}: no output pump: {e}");
    }
}
