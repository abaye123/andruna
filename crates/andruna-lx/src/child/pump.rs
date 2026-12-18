//! Pumps between lx's pipes and the Windows pipes a child process holds.
//!
//! An lx pipe exists inside this process only ([`crate::pipe`]). When a
//! child's descriptor is one end of such a pipe, the child gets one end of
//! a Windows pipe instead, and a thread of this process copies between the
//! two. The pump holds the lx end the child would have held, so the
//! counts of readers and writers are Linux's: the parent reads the end of
//! the child's output once the child (and every other writer) is done.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::errno::Errno;
use crate::fd::OpenFile;
use crate::linux::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use crate::sys::OwnedHandle;
use crate::sys::child as os;
use crate::util::UserBuf;
use crate::waitq;

const CHUNK: usize = 64 << 10;

/// Copies what is written to the lx pipe whose read end is `file` into
/// the child's Windows pipe `w` (the child's input). Ends at the pipe's
/// end, when the child stops reading, or when the child ends (`gone`).
pub(crate) fn to_child(pid: i32, file: Arc<OpenFile>, w: OwnedHandle, gone: Arc<AtomicBool>) {
    let run = move || {
        let mut buf = vec![0u8; CHUNK];
        loop {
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
        // Dropping `w` ends the child's input; dropping `file` gives up
        // the read end.
    };
    if let Err(e) = std::thread::Builder::new()
        .name(format!("lx-child-{pid}-in"))
        .spawn(run)
    {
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
