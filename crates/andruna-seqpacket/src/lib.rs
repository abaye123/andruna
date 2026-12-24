//! Sequenced-packet channels between processes (ADR 0053).
//!
//! A [`SeqPacket`] is one end of a duplex, message-mode named pipe: each
//! send is one message, each receive returns one whole message, and the
//! peer closing its end is seen as [`Error::Closed`]. That is the
//! behavior of the `AF_UNIX`, `SOCK_SEQPACKET` socket pair Android's
//! `InputChannel` uses, with one Windows handle per end, so an end can be
//! inherited by a child, duplicated into another process, or passed
//! through Binder like any file descriptor.
//!
//! - The compositor (in sysd) holds one end directly.
//! - In a guest process, andruna-lx bridges the other end to an lx socket
//!   (`andruna_lx::hostsock`), so guest code sees a socket descriptor.
//!
//! Both ends are overlapped handles: one thread may wait in [`SeqPacket::recv`]
//! while another sends. A send never splits a message; a non-blocking
//! send keeps at most one write in flight and reports [`Error::WouldBlock`]
//! while the pipe's buffer is full, so messages stay in order.
//!
//! [`named`] has pipes that another process finds by their name (local
//! sockets, ADR 0272).
//!
//! All `unsafe` code of the crate is in this file and in `named.rs`, around
//! the Windows calls.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE,
    ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_NO_DATA, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeInfo, NAMED_PIPE_MODE, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT, PeekNamedPipe,
    SetNamedPipeHandleState,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, INFINITE, SetEvent,
    WaitForMultipleObjects,
};
use windows::core::PCWSTR;

pub mod named;

/// The pipe's buffer in each direction, as `InputChannel`'s socket buffer
/// (`SOCKET_BUFFER_SIZE`, 32 KiB): about 70 motion events with one
/// pointer are in flight before a non-blocking send would block.
pub const BUFFER_SIZE: u32 = 32 * 1024;

/// The largest message a receive accepts.
pub const MAX_MESSAGE: usize = 64 * 1024;

#[derive(Debug)]
pub enum Error {
    /// A non-blocking send found the pipe full (`EAGAIN`, `WOULD_BLOCK`).
    WouldBlock,
    /// A receive with a timeout found nothing in time.
    Timeout,
    /// The peer closed its end, or this end was shut down
    /// (`DEAD_OBJECT`).
    Closed,
    /// A message larger than [`MAX_MESSAGE`] arrived (it is dropped).
    TooLarge,
    Io(io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::WouldBlock => write!(f, "channel full"),
            Error::Timeout => write!(f, "timed out"),
            Error::Closed => write!(f, "channel closed"),
            Error::TooLarge => write!(f, "message too large"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

fn win_err(e: windows::core::Error) -> Error {
    let code = e.code();
    if code == ERROR_BROKEN_PIPE.to_hresult()
        || code == ERROR_NO_DATA.to_hresult()
        || code == ERROR_PIPE_NOT_CONNECTED.to_hresult()
        || code == ERROR_OPERATION_ABORTED.to_hresult()
    {
        return Error::Closed;
    }
    Error::Io(io::Error::from_raw_os_error(code.0 & 0xFFFF))
}

/// How a send waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Send {
    /// Until the message is in the pipe.
    Block,
    /// Not at all: [`Error::WouldBlock`] while an earlier write is still
    /// waiting for room.
    NonBlock,
}

/// A write that did not complete at once: the buffer and the OVERLAPPED
/// stay alive until it does.
struct Pending {
    ov: Box<OVERLAPPED>,
    _buf: Vec<u8>,
}

// SAFETY: the OVERLAPPED is only touched under the writer lock; its event
// handle is a plain kernel handle value.
unsafe impl std::marker::Send for Pending {}

struct Writer {
    event: OwnedHandle,
    pending: Option<Pending>,
}

/// One end of a sequenced-packet channel.
pub struct SeqPacket {
    /// `None` only after [`SeqPacket::into_handle`].
    handle: Option<OwnedHandle>,
    read_event: Mutex<OwnedHandle>,
    /// [`SeqPacket::wait_message`] has its own: one thread may wait while
    /// another receives.
    wait_event: Mutex<OwnedHandle>,
    writer: Mutex<Writer>,
    shut: AtomicBool,
    /// Set by [`SeqPacket::shutdown`] and never reset: every wait for a
    /// read or write also waits for it, so a shutdown that lands between
    /// the check of `shut` and the start of the operation still ends the
    /// wait (`CancelIoEx` alone finds nothing to cancel then).
    shut_event: OwnedHandle,
    /// Tests: runs once just before a receive or a send starts its read
    /// or write, after the check of `shut`.
    #[cfg(test)]
    before_io: Mutex<Option<Box<dyn FnOnce() + std::marker::Send>>>,
}

/// What ended a wait for an overlapped operation.
#[derive(PartialEq, Eq)]
enum Woke {
    Io,
    Shut,
    Timeout,
    Failed,
}

impl std::fmt::Debug for SeqPacket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeqPacket")
            .field("handle", &self.h().0)
            .finish()
    }
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: an unnamed manual-reset event; the handle is owned at once.
    unsafe {
        let h = CreateEventW(None, true, false, PCWSTR::null()).map_err(io::Error::from)?;
        Ok(OwnedHandle::from_raw_handle(h.0))
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

static NEXT: AtomicU32 = AtomicU32::new(0);

/// Whether this process runs in an AppContainer (read once). A token that
/// cannot be read counts as not contained.
fn in_app_container() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
    use windows::Win32::System::Threading::OpenProcessToken;
    static CONTAINED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CONTAINED.get_or_init(|| {
        let mut token = HANDLE::default();
        // SAFETY: the pseudo handle of this process and a valid out
        // pointer; the token is closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
            return false;
        }
        let mut is_ac = 0u32;
        let mut len = 0u32;
        // SAFETY: a live token handle and a 4-byte buffer for the 4-byte
        // `TokenIsAppContainer` value.
        let r = unsafe {
            GetTokenInformation(
                token,
                TokenIsAppContainer,
                Some(&mut is_ac as *mut u32 as *mut core::ffi::c_void),
                4,
                &mut len,
            )
        };
        // SAFETY: the token handle opened above, closed once.
        let _ = unsafe { CloseHandle(token) };
        r.is_ok() && is_ac != 0
    })
}

/// The name of a pair's pipe. A process in an AppContainer may only create
/// pipes under `\\.\pipe\LOCAL\` (its own named object directory); any
/// other name is refused with access denied, so an app process that runs
/// its own window (ADR 0172) could not create its InputChannels and
/// display event connections.
fn pipe_name(contained: bool, pid: u32, n: u32, nonce: u64) -> String {
    let local = if contained { r"LOCAL\" } else { "" };
    format!(r"\\.\pipe\{local}andruna-seqpacket-{pid}-{n}-{nonce:016x}")
}

/// Whether `h` is an end of a message-mode pipe (a [`SeqPacket`] handle).
pub fn is_seqpacket(h: RawHandle) -> bool {
    let mut flags = NAMED_PIPE_MODE(0);
    // SAFETY: GetNamedPipeInfo only reads the handle's object; a handle of
    // another kind fails.
    let ok = unsafe { GetNamedPipeInfo(HANDLE(h), Some(&mut flags), None, None, None) }.is_ok();
    ok && flags.0 & PIPE_TYPE_MESSAGE.0 != 0
}

impl SeqPacket {
    /// A connected pair (as `socketpair(AF_UNIX, SOCK_SEQPACKET)`): the
    /// first is the pipe's server end, the second its client end; both
    /// work the same way.
    pub fn pair() -> io::Result<(SeqPacket, SeqPacket)> {
        // SAFETY: no arguments.
        let pid = unsafe { GetCurrentProcessId() };
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let name = wide(&pipe_name(in_app_container(), pid, n, nonce));
        // SAFETY: `name` is NUL-terminated; the handle is checked and owned.
        let server = unsafe {
            let h = CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER_SIZE,
                BUFFER_SIZE,
                0,
                None,
            );
            if h == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(h.0)
        };
        // SAFETY: as above; the server instance exists and is free, and the
        // pipe server may only identify this process.
        let client = unsafe {
            let h = CreateFileW(
                PCWSTR(name.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(
                    FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0,
                ),
                None,
            )
            .map_err(io::Error::from)?;
            OwnedHandle::from_raw_handle(h.0)
        };
        let ev = event()?;
        let mut ov = OVERLAPPED {
            hEvent: raw(&ev),
            ..Default::default()
        };
        // SAFETY: the server handle is overlapped; `ov` lives until the call
        // completes (the client is connected already, so it completes at once
        // with ERROR_PIPE_CONNECTED).
        match unsafe { ConnectNamedPipe(raw(&server), Some(&mut ov)) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(e) => return Err(e.into()),
        }
        Ok((Self::wrap(server)?, Self::from_handle(client)?))
    }

    /// Takes an end received from another process (inherited, duplicated
    /// or passed through Binder). The handle must be an overlapped end of
    /// a message-mode pipe ([`is_seqpacket`]).
    pub fn from_handle(handle: OwnedHandle) -> io::Result<SeqPacket> {
        if !is_seqpacket(handle.as_raw_handle()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a message-mode pipe",
            ));
        }
        let mode = PIPE_READMODE_MESSAGE;
        // SAFETY: a pipe handle (checked above); `mode` outlives the call.
        unsafe { SetNamedPipeHandleState(raw(&handle), Some(&mode), None, None) }
            .map_err(io::Error::from)?;
        Self::wrap(handle)
    }

    fn wrap(handle: OwnedHandle) -> io::Result<SeqPacket> {
        Ok(SeqPacket {
            handle: Some(handle),
            read_event: Mutex::new(event()?),
            wait_event: Mutex::new(event()?),
            writer: Mutex::new(Writer {
                event: event()?,
                pending: None,
            }),
            shut: AtomicBool::new(false),
            shut_event: event()?,
            #[cfg(test)]
            before_io: Mutex::new(None),
        })
    }

    #[cfg(test)]
    fn hook(&self) {
        let f = self.before_io.lock().unwrap().take();
        if let Some(f) = f {
            f();
        }
    }

    #[cfg(not(test))]
    fn hook(&self) {}

    /// Waits up to `ms` for the operation whose event is `ev`, or for
    /// [`SeqPacket::shutdown`].
    fn wait(&self, ev: &OwnedHandle, ms: u32) -> Woke {
        // SAFETY: two live event handles; nothing else is passed.
        let w = unsafe { WaitForMultipleObjects(&[raw(ev), raw(&self.shut_event)], false, ms) };
        if w == WAIT_OBJECT_0 {
            Woke::Io
        } else if w.0 == WAIT_OBJECT_0.0 + 1 {
            Woke::Shut
        } else if w == WAIT_TIMEOUT {
            Woke::Timeout
        } else {
            Woke::Failed
        }
    }

    /// Cancels the operation of `ov` and waits until it has ended.
    fn cancel(&self, ov: &OVERLAPPED) {
        let mut n = 0u32;
        // SAFETY: `ov` belongs to an operation on this handle that is
        // alive until it ends, which this waits for.
        unsafe {
            let _ = CancelIoEx(self.h(), Some(ov));
            let _ = GetOverlappedResult(self.h(), ov, &mut n, true);
        }
    }

    fn h(&self) -> HANDLE {
        self.handle.as_ref().map_or(HANDLE::default(), raw)
    }

    pub fn as_raw_handle(&self) -> RawHandle {
        self.h().0
    }

    /// The handle, for passing it on (a pending non-blocking write is
    /// waited for first).
    pub fn into_handle(self) -> OwnedHandle {
        self.flush();
        let mut me = self;
        me.handle.take().expect("handle taken once")
    }

    /// Duplicates the handle into the process `process` (a handle with
    /// `PROCESS_DUP_HANDLE`) and returns its value there. The copy is
    /// owned by that process.
    pub fn duplicate_into(&self, process: RawHandle, inheritable: bool) -> io::Result<usize> {
        let mut out = HANDLE::default();
        // SAFETY: both process handles and the source handle are valid for
        // the call; `out` receives a value in the target process.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.h(),
                HANDLE(process),
                &mut out,
                0,
                inheritable,
                DUPLICATE_SAME_ACCESS,
            )
        }
        .map_err(io::Error::from)?;
        Ok(out.0 as usize)
    }

    /// An inheritable duplicate in this process, for a child's handle list.
    pub fn inheritable_handle(&self) -> io::Result<OwnedHandle> {
        // SAFETY: GetCurrentProcess is a pseudo handle valid for the call.
        let v = self.duplicate_into(unsafe { GetCurrentProcess() }.0, true)?;
        // SAFETY: a new handle of this process, owned by nobody else.
        Ok(unsafe { OwnedHandle::from_raw_handle(v as RawHandle) })
    }

    /// Sends one message.
    pub fn send(&self, data: &[u8], how: Send) -> Result<(), Error> {
        if self.shut.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = &w.pending {
            if how == Send::Block && self.wait(&w.event, INFINITE) != Woke::Io {
                self.cancel(&p.ov);
                w.pending = None;
                return Err(Error::Closed);
            }
            let mut n = 0u32;
            // SAFETY: the pending OVERLAPPED belongs to a write on this
            // handle and is alive until it completes.
            match unsafe { GetOverlappedResult(self.h(), &*p.ov, &mut n, false) } {
                Ok(()) => w.pending = None,
                Err(e) if e.code() == ERROR_IO_INCOMPLETE.to_hresult() => {
                    return Err(Error::WouldBlock);
                }
                Err(e) => {
                    w.pending = None;
                    return Err(win_err(e));
                }
            }
        }
        let buf = data.to_vec();
        self.hook();
        let mut ov = Box::new(OVERLAPPED {
            hEvent: raw(&w.event),
            ..Default::default()
        });
        // SAFETY: an overlapped write; `buf` and `ov` stay alive until it
        // completes (kept in `pending` when it does not complete at once).
        let r = unsafe { WriteFile(self.h(), Some(&buf), None, Some(&mut *ov)) };
        match r {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                if how == Send::NonBlock {
                    w.pending = Some(Pending { ov, _buf: buf });
                    return Ok(());
                }
                if self.wait(&w.event, INFINITE) != Woke::Io {
                    self.cancel(&ov);
                    return Err(Error::Closed);
                }
                let mut n = 0u32;
                // SAFETY: as above; the write has ended.
                unsafe { GetOverlappedResult(self.h(), &*ov, &mut n, false) }.map_err(win_err)
            }
            Err(e) => Err(win_err(e)),
        }
    }

    /// Waits for a pending non-blocking write.
    pub fn flush(&self) {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = w.pending.take() {
            let mut n = 0u32;
            // SAFETY: as in `send`.
            let _ = unsafe { GetOverlappedResult(self.h(), &*p.ov, &mut n, true) };
        }
    }

    /// Receives one message, waiting up to `timeout` (`None`: until one
    /// arrives or the channel closes).
    pub fn recv(&self, timeout: Option<Duration>) -> Result<Vec<u8>, Error> {
        if self.shut.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let ev = self.read_event.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<u8> = Vec::new();
        let mut chunk = vec![0u8; 4096];
        loop {
            let mut ov = OVERLAPPED {
                hEvent: raw(&ev),
                ..Default::default()
            };
            let mut n = 0u32;
            self.hook();
            // SAFETY: an overlapped read into `chunk`; `ov` and `chunk`
            // outlive it (it is waited for, or cancelled and waited for).
            let r = unsafe { ReadFile(self.h(), Some(&mut chunk), None, Some(&mut ov)) };
            let mut timed_out = false;
            if let Err(e) = &r
                && e.code() == ERROR_IO_PENDING.to_hresult()
            {
                let ms = timeout.map_or(INFINITE, |t| {
                    t.as_millis().min(u128::from(INFINITE - 1)) as u32
                });
                match self.wait(&ev, ms) {
                    Woke::Io => {}
                    Woke::Timeout => {
                        timed_out = true;
                        // SAFETY: cancels this read only; it is waited for
                        // below.
                        unsafe {
                            let _ = CancelIoEx(self.h(), Some(&ov));
                        }
                    }
                    Woke::Shut => {
                        self.cancel(&ov);
                        return Err(Error::Closed);
                    }
                    Woke::Failed => {
                        let e = io::Error::last_os_error();
                        self.cancel(&ov);
                        return Err(Error::Io(e));
                    }
                }
            } else if let Err(e) = &r
                && e.code() != ERROR_MORE_DATA.to_hresult()
            {
                return Err(win_err(e.clone()));
            }
            // SAFETY: the read is complete or completing; this waits for it
            // and reads its status and count.
            let r = unsafe { GetOverlappedResult(self.h(), &ov, &mut n, true) };
            if let Err(e) = &r
                && e.code() == ERROR_OPERATION_ABORTED.to_hresult()
                && timed_out
                && !self.shut.load(Ordering::Acquire)
            {
                return Err(Error::Timeout);
            }
            match r {
                Ok(()) => {
                    out.extend_from_slice(&chunk[..n as usize]);
                    if out.len() > MAX_MESSAGE {
                        return Err(Error::TooLarge);
                    }
                    return Ok(out);
                }
                Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {
                    // The rest of the message follows in the next read.
                    out.extend_from_slice(&chunk[..n as usize]);
                    if out.len() > MAX_MESSAGE {
                        self.discard_rest(&ev);
                        return Err(Error::TooLarge);
                    }
                    if chunk.len() < MAX_MESSAGE {
                        chunk.resize(MAX_MESSAGE, 0);
                    }
                }
                Err(e) => return Err(win_err(e)),
            }
        }
    }

    /// Waits until a message can be received, and takes nothing. Another
    /// thread may receive meanwhile, and be quicker.
    /// `Err(Closed)` when the peer is gone or this end was shut down.
    pub fn wait_message(&self) -> Result<(), Error> {
        if self.shut.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let ev = self.wait_event.lock().unwrap_or_else(|e| e.into_inner());
        let mut ov = OVERLAPPED {
            hEvent: raw(&ev),
            ..Default::default()
        };
        let mut none = [0u8; 0];
        self.hook();
        // SAFETY: an overlapped read of no bytes, which a message ends with
        // ERROR_MORE_DATA and stays; `ov` outlives it (it is waited for, or
        // cancelled and waited for).
        let mut r = unsafe { ReadFile(self.h(), Some(&mut none), None, Some(&mut ov)) };
        if let Err(e) = &r
            && e.code() == ERROR_IO_PENDING.to_hresult()
        {
            if self.wait(&ev, INFINITE) != Woke::Io {
                self.cancel(&ov);
                return Err(Error::Closed);
            }
            let mut n = 0u32;
            // SAFETY: as above; the read has ended.
            r = unsafe { GetOverlappedResult(self.h(), &ov, &mut n, false) };
        }
        match r {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => Ok(()),
            Err(e) => Err(win_err(e)),
        }
    }

    fn discard_rest(&self, ev: &OwnedHandle) {
        let mut chunk = vec![0u8; 4096];
        loop {
            let mut ov = OVERLAPPED {
                hEvent: raw(ev),
                ..Default::default()
            };
            let mut n = 0u32;
            // SAFETY: as in `recv`; waited for at once.
            let r = unsafe {
                let _ = ReadFile(self.h(), Some(&mut chunk), None, Some(&mut ov));
                GetOverlappedResult(self.h(), &ov, &mut n, true)
            };
            match r {
                Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => continue,
                _ => return,
            }
        }
    }

    /// Whether a message is waiting (a hint, as `probablyHasInput`).
    /// `Err(Closed)` when the peer is gone.
    pub fn has_message(&self) -> Result<bool, Error> {
        let mut avail = 0u32;
        // SAFETY: only counts; no buffer.
        unsafe { PeekNamedPipe(self.h(), None, 0, None, Some(&mut avail), None) }
            .map_err(win_err)?;
        Ok(avail > 0)
    }

    /// Ends all waits on this end (from any thread): blocked and later
    /// sends and receives return [`Error::Closed`]. The peer sees the
    /// channel close when this end is dropped.
    pub fn shutdown(&self) {
        self.shut.store(true, Ordering::Release);
        // SAFETY: a live event handle owned by this value.
        unsafe {
            let _ = SetEvent(raw(&self.shut_event));
        }
        // SAFETY: cancels every pending operation on the handle; each is
        // waited for by the thread that started it.
        unsafe {
            let _ = CancelIoEx(self.h(), None);
        }
    }
}

impl Drop for SeqPacket {
    fn drop(&mut self) {
        let h = self.h();
        let w = self.writer.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = w.pending.take() {
            let mut n = 0u32;
            // SAFETY: the write must finish (or fail) before its buffer and
            // OVERLAPPED are freed. The peer drains or closes; cancelling
            // here would lose a message the caller was told was sent.
            let _ = unsafe { GetOverlappedResult(h, &*p.ov, &mut n, true) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn waiting_for_a_message_takes_nothing() {
        let (a, b) = SeqPacket::pair().unwrap();
        a.send(b"first", Send::Block).unwrap();
        a.send(b"second", Send::Block).unwrap();
        b.wait_message().unwrap();
        b.wait_message().unwrap();
        assert_eq!(b.recv(None).unwrap(), b"first");
        assert_eq!(b.recv(None).unwrap(), b"second");
        let t = std::thread::spawn(move || {
            b.wait_message().unwrap();
            assert!(b.has_message().unwrap());
            assert_eq!(b.recv(None).unwrap(), b"late");
            assert!(matches!(b.wait_message(), Err(Error::Closed)));
        });
        std::thread::sleep(Duration::from_millis(50));
        a.send(b"late", Send::Block).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        drop(a);
        t.join().unwrap();

        let (a, b) = SeqPacket::pair().unwrap();
        let b = Arc::new(b);
        let b2 = b.clone();
        let t = std::thread::spawn(move || b2.wait_message());
        std::thread::sleep(Duration::from_millis(50));
        b.shutdown();
        assert!(matches!(t.join().unwrap(), Err(Error::Closed)));
        drop(a);
    }

    #[test]
    fn a_contained_process_names_its_pipes_under_local() {
        assert_eq!(
            pipe_name(false, 7, 1, 0xAB),
            r"\\.\pipe\andruna-seqpacket-7-1-00000000000000ab"
        );
        assert_eq!(
            pipe_name(true, 7, 1, 0xAB),
            r"\\.\pipe\LOCAL\andruna-seqpacket-7-1-00000000000000ab"
        );
        // The test process is not in an AppContainer (the app-owned window
        // test in andruna-app creates pairs in one).
        assert!(!in_app_container());
    }

    #[test]
    fn messages_keep_their_boundaries() {
        let (a, b) = SeqPacket::pair().unwrap();
        a.send(b"one", Send::Block).unwrap();
        a.send(b"", Send::Block).unwrap();
        a.send(&[7u8; 5000], Send::Block).unwrap();
        assert_eq!(b.recv(None).unwrap(), b"one");
        assert_eq!(b.recv(None).unwrap(), b"");
        assert_eq!(b.recv(None).unwrap(), vec![7u8; 5000]);
        b.send(b"back", Send::Block).unwrap();
        assert_eq!(a.recv(Some(Duration::from_secs(1))).unwrap(), b"back");
    }

    #[test]
    fn timeout_then_message() {
        let (a, b) = SeqPacket::pair().unwrap();
        assert!(matches!(
            b.recv(Some(Duration::from_millis(20))),
            Err(Error::Timeout)
        ));
        assert!(!b.has_message().unwrap());
        a.send(b"x", Send::Block).unwrap();
        assert!(b.has_message().unwrap());
        assert_eq!(b.recv(Some(Duration::from_millis(500))).unwrap(), b"x");
    }

    #[test]
    fn peer_close_is_closed() {
        let (a, b) = SeqPacket::pair().unwrap();
        a.send(b"last", Send::Block).unwrap();
        drop(a);
        assert_eq!(b.recv(None).unwrap(), b"last");
        assert!(matches!(b.recv(None), Err(Error::Closed)));
        assert!(matches!(b.send(b"x", Send::Block), Err(Error::Closed)));
        assert!(matches!(b.has_message(), Err(Error::Closed)));
    }

    #[test]
    fn concurrent_send_while_receiving() {
        let (a, b) = SeqPacket::pair().unwrap();
        let a = Arc::new(a);
        let a2 = a.clone();
        let t = std::thread::spawn(move || a2.recv(None).unwrap());
        std::thread::sleep(Duration::from_millis(20));
        // A send on the same end while its receive waits.
        a.send(b"ping", Send::Block).unwrap();
        assert_eq!(b.recv(None).unwrap(), b"ping");
        b.send(b"pong", Send::Block).unwrap();
        assert_eq!(t.join().unwrap(), b"pong");
    }

    #[test]
    fn shutdown_wakes_receiver() {
        let (a, _b) = SeqPacket::pair().unwrap();
        let a = Arc::new(a);
        let a2 = a.clone();
        let t = std::thread::spawn(move || a2.recv(None));
        std::thread::sleep(Duration::from_millis(20));
        a.shutdown();
        assert!(matches!(t.join().unwrap(), Err(Error::Closed)));
    }

    /// A shutdown between a receive's check of `shut` and the start of
    /// its read: the read must still end (it waited forever, and a reader
    /// thread kept its end alive).
    #[test]
    fn shutdown_just_before_the_read_starts_wakes_receiver() {
        let (a, _b) = SeqPacket::pair().unwrap();
        let a = Arc::new(a);
        let (at_tx, at_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        *a.before_io.lock().unwrap() = Some(Box::new(move || {
            let _ = at_tx.send(());
            let _ = go_rx.recv_timeout(Duration::from_secs(5));
        }));
        let a2 = a.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(a2.recv(None));
        });
        at_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        a.shutdown();
        go_tx.send(()).unwrap();
        let r = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the receive ended");
        assert!(matches!(r, Err(Error::Closed)));
    }

    /// The same for a blocking send that will wait for room.
    #[test]
    fn shutdown_just_before_the_write_starts_wakes_sender() {
        let (a, b) = SeqPacket::pair().unwrap();
        let a = Arc::new(a);
        let msg = vec![7u8; 1024];
        while a.send(&msg, Send::NonBlock).is_ok() {}
        // Room for the waiting write only: the pipe stays full, and no
        // write of this end is in flight.
        b.recv(None).unwrap();
        a.flush();
        let (at_tx, at_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        *a.before_io.lock().unwrap() = Some(Box::new(move || {
            let _ = at_tx.send(());
            let _ = go_rx.recv_timeout(Duration::from_secs(5));
        }));
        let a2 = a.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(a2.send(&[1; 16 * 1024], Send::Block));
        });
        at_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        a.shutdown();
        go_tx.send(()).unwrap();
        let r = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the send ended");
        assert!(matches!(r, Err(Error::Closed)));
    }

    #[test]
    fn nonblocking_send_reports_full_and_keeps_order() {
        let (a, b) = SeqPacket::pair().unwrap();
        let msg = vec![1u8; 1024];
        let mut sent = 0u32;
        loop {
            let mut m = msg.clone();
            m[..4].copy_from_slice(&sent.to_le_bytes());
            match a.send(&m, Send::NonBlock) {
                Ok(()) => sent += 1,
                Err(Error::WouldBlock) => break,
                Err(e) => panic!("{e}"),
            }
            assert!(sent < 10_000, "never full");
        }
        assert!(
            sent as usize * 1024 >= BUFFER_SIZE as usize / 2,
            "sent {sent}"
        );
        for i in 0..sent {
            let m = b.recv(Some(Duration::from_secs(1))).unwrap();
            assert_eq!(u32::from_le_bytes(m[..4].try_into().unwrap()), i);
        }
        a.send(b"after", Send::NonBlock).unwrap();
        assert_eq!(b.recv(Some(Duration::from_secs(1))).unwrap(), b"after");
    }

    #[test]
    fn handle_round_trip() {
        let (a, b) = SeqPacket::pair().unwrap();
        assert!(is_seqpacket(b.as_raw_handle()));
        let h = b.into_handle();
        let b = SeqPacket::from_handle(h).unwrap();
        a.send(b"via handle", Send::Block).unwrap();
        assert_eq!(b.recv(None).unwrap(), b"via handle");
        let f = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        assert!(!is_seqpacket(f.as_raw_handle()));
    }

    #[test]
    fn round_trip_latency() {
        let (a, b) = SeqPacket::pair().unwrap();
        let t = std::thread::spawn(move || {
            while let Ok(m) = b.recv(None) {
                if b.send(&m, Send::Block).is_err() {
                    break;
                }
            }
        });
        let n = 2000;
        let msg = [0u8; 120];
        let start = Instant::now();
        for _ in 0..n {
            a.send(&msg, Send::Block).unwrap();
            a.recv(None).unwrap();
        }
        let per = start.elapsed() / n;
        println!("seqpacket round trip between threads: {per:?}");
        drop(a);
        t.join().unwrap();
    }
}
