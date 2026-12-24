//! Descriptors that go to another process: the Windows handle that stands
//! for one, what kind it is, and the description the receiver makes of it.
//! Binder passes them ([ADR 0260]) and so do local sockets (ADR 0272).
//!
//! What has no such handle (an internet, stream or datagram socket, an
//! eventfd, epoll, a timer, a directory) cannot be passed.
//!
//! [ADR 0260]: ../../../docs/decisions/0260-pipes-between-processes.md

use std::any::Any;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::Arc;

use windows::Win32::Foundation::HANDLE;

use crate::fd::{FileOps, OpenFile};
use crate::fs::file::RegularFile;
use crate::hostsock;
use crate::shm::Shm;

/// What a passed handle is, as its sender says. The receiver believes it: a
/// call on a handle of another process, even one that asks for its type, can
/// be made to wait for as long as that process likes. A false claim gives a
/// descriptor that fails when it is used.
pub mod kind {
    /// A file or a shared memory section, which are told apart without
    /// touching the file.
    pub const FILE: u32 = 0;
    pub const PIPE_READ: u32 = 1;
    pub const PIPE_WRITE: u32 = 2;
    pub const SOCKET: u32 = 3;
    pub const FRAMED_SOCKET: u32 = 4;
    /// A pipe to sysd that is a stream socket here (ADR 0268).
    pub const STREAM: u32 = 5;
}

/// The socket behind the [`kind`] `k`, if it is one.
pub fn socket_kind(k: u32) -> Option<hostsock::Kind> {
    match k {
        kind::SOCKET => Some(hostsock::Kind::Plain),
        kind::FRAMED_SOCKET => Some(hostsock::Kind::Framed),
        kind::STREAM => Some(hostsock::Kind::Stream),
        _ => None,
    }
}

/// A handle of this process to duplicate into the receiver.
pub struct Export {
    pub handle: HANDLE,
    pub kind: u32,
    /// What has to stay open until it was duplicated.
    _keep: Option<Box<dyn Any>>,
}

/// The handle to pass in place of `file`.
///
/// A regular file passes its file handle; a shared memory object (`memfd`,
/// ashmem) passes its section, so the receiver maps the same pages (read-only
/// when the object is write-sealed); a pipe or a sequenced-packet socket
/// becomes one between processes; an unused stream to sysd passes its pipe.
/// `None` for anything else.
pub fn export(file: &OpenFile) -> Option<Export> {
    if let Some((h, k)) = hostsock::export(file) {
        return Some(Export {
            handle: HANDLE(h.as_raw_handle()),
            kind: match k {
                hostsock::Kind::Plain => kind::SOCKET,
                hostsock::Kind::Framed => kind::FRAMED_SOCKET,
                hostsock::Kind::Stream => kind::STREAM,
            },
            _keep: Some(Box::new(h)),
        });
    }
    if let Some(end) = file.downcast::<crate::pipe::PipeEnd>() {
        let h = end.export().ok()?;
        return Some(Export {
            handle: h.raw(),
            kind: if end.is_write_end() {
                kind::PIPE_WRITE
            } else {
                kind::PIPE_READ
            },
            _keep: Some(Box::new(h)),
        });
    }
    let plain = |handle, kind| {
        Some(Export {
            handle,
            kind,
            _keep: None,
        })
    };
    if let Some(held) = file.downcast::<crate::handles::HeldHandle>() {
        // Opened only to be passed on (an InputChannel's pipe in the
        // system server), from sysd: it may be asked what it is.
        let h = held.raw_handle();
        let k = if held.is_stream() {
            kind::STREAM
        } else if hostsock::is_host_socket_handle(h) {
            kind::SOCKET
        } else {
            kind::FILE
        };
        return plain(HANDLE(h), k);
    }
    if let Some(rf) = file.downcast::<RegularFile>() {
        return plain(rf.raw_handle(), kind::FILE);
    }
    plain(file.downcast::<Shm>()?.export_raw().ok()?, kind::FILE)
}

/// The description for a handle that another process passed, with the
/// `open` flags `flags` where the handle does not say them itself.
///
/// # Safety
///
/// `handle` was duplicated into this process for this call: nothing else
/// owns or closes it.
pub unsafe fn adopt(handle: HANDLE, kind: u32, flags: u32) -> Arc<OpenFile> {
    if let Some(k) = socket_kind(kind) {
        // SAFETY: contract.
        let owned = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle.0) };
        return hostsock::adopt_file(owned, k);
    }
    if kind == kind::PIPE_READ || kind == kind::PIPE_WRITE {
        // SAFETY: contract.
        return unsafe { crate::pipe::adopt(handle, kind == kind::PIPE_WRITE) };
    }
    // SAFETY: contract. A section becomes a shared memory object, anything
    // else a file.
    let ops: Box<dyn FileOps> = match unsafe { Shm::adopt_raw(handle) } {
        Some(shm) => Box::new(shm),
        // SAFETY: as above; the handle was not taken.
        None => Box::new(unsafe { RegularFile::from_raw_handle(handle) }),
    };
    Arc::new(OpenFile::new(ops, flags))
}
