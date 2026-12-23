//! One-way byte pipes between processes (ADR 0260): what an lx pipe
//! becomes when one of its ends is passed to another process. Each end is
//! one Windows handle, which Binder duplicates into the receiver.
//!
//! The ends are overlapped, so that a thread waiting for data can be told
//! that nobody wants it any more ([`Reader::stop`]).

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_NONE, FILE_TYPE_PIPE, GetFileType, OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    PeekNamedPipe,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

use super::OwnedHandle;
use crate::errno::{Errno, SysResult};

/// The bytes Windows holds between the two processes.
const BUFFER: u32 = 65536;

fn event() -> SysResult<OwnedHandle> {
    // SAFETY: an unnamed manual-reset event, owned at once.
    let h = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(Errno::from)?;
    Ok(OwnedHandle::from_raw(h))
}

/// A connected pipe: (read end, write end), neither inheritable.
pub fn pair() -> SysResult<(OwnedHandle, OwnedHandle)> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    // An AppContainer may create pipes only below LOCAL\; other processes
    // may use that prefix as well.
    let name: Vec<u16> = format!(
        r"\\.\pipe\LOCAL\andruna-pipe-{}-{}-{nonce:016x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
    .encode_utf16()
    .chain([0])
    .collect();
    // SAFETY: `name` is NUL-terminated; the handle is checked and owned.
    let r = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            BUFFER,
            BUFFER,
            0,
            None,
        )
    };
    if r == INVALID_HANDLE_VALUE {
        return Err(Errno::from(windows::core::Error::from_thread()));
    }
    let r = OwnedHandle::from_raw(r);
    // SAFETY: as above; the one instance is free, and opening it connects
    // it. The pipe's server may only identify this process.
    let w = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(
                FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0,
            ),
            None,
        )
    }
    .map_err(Errno::from)?;
    Ok((r, OwnedHandle::from_raw(w)))
}

/// Which end of a pipe a received handle is (`Some(true)`: the write end);
/// `None` when it is no pipe.
pub fn is_write_end(h: HANDLE) -> Option<bool> {
    // SAFETY: only reads the handle's object type.
    if unsafe { GetFileType(h) } != FILE_TYPE_PIPE {
        return None;
    }
    // SAFETY: asks for nothing but the call's status, which needs read
    // access to the pipe.
    match unsafe { PeekNamedPipe(h, None, 0, None, None, None) } {
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => Some(true),
        Ok(()) => Some(false),
        // The writer has gone already.
        Err(e) if gone(&e) => Some(false),
        Err(_) => None,
    }
}

/// The other end is closed.
fn gone(e: &windows::core::Error) -> bool {
    [ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED]
        .iter()
        .any(|c| e.code() == c.to_hresult())
}

/// Waits for the operation of `ov`, or for `stop` (the operation is then
/// cancelled); the bytes it moved.
fn finish(h: HANDLE, ov: &OVERLAPPED, stop: Option<HANDLE>) -> windows::core::Result<u32> {
    if let Some(stop) = stop {
        // SAFETY: two live events.
        let w = unsafe { WaitForMultipleObjects(&[ov.hEvent, stop], false, INFINITE) };
        if w != WAIT_OBJECT_0 {
            // SAFETY: `ov` belongs to an operation on `h`, waited for below.
            let _ = unsafe { CancelIoEx(h, Some(ov)) };
        }
    }
    let mut n = 0u32;
    // SAFETY: as above; waits until the operation has ended.
    unsafe { GetOverlappedResult(h, ov, &mut n, true) }?;
    Ok(n)
}

/// The read end, read by one thread.
#[derive(Debug)]
pub struct Reader {
    pipe: std::sync::Arc<OwnedHandle>,
    done: OwnedHandle,
    stop: OwnedHandle,
}

impl Reader {
    pub fn new(pipe: std::sync::Arc<OwnedHandle>) -> SysResult<Reader> {
        Ok(Reader {
            pipe,
            done: event()?,
            stop: event()?,
        })
    }

    /// Ends a [`Self::read`] that waits, and every later one.
    pub fn stop(&self) {
        // SAFETY: a live event.
        let _ = unsafe { SetEvent(self.stop.raw()) };
    }

    /// Waits for data; 0 at the end (the writers closed, or [`Self::stop`]).
    pub fn read(&self, buf: &mut [u8]) -> SysResult<usize> {
        let mut ov = OVERLAPPED {
            hEvent: self.done.raw(),
            ..Default::default()
        };
        // SAFETY: `buf` and `ov` live until the read has ended, which
        // `finish` waits for.
        let r = unsafe { ReadFile(self.pipe.raw(), Some(buf), None, Some(&mut ov)) };
        let r = match r {
            Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => Err(e),
            _ => finish(self.pipe.raw(), &ov, Some(self.stop.raw())),
        };
        match r {
            Ok(n) => Ok(n as usize),
            Err(e) if gone(&e) => Ok(0),
            Err(e)
                if e.code() == windows::Win32::Foundation::ERROR_OPERATION_ABORTED.to_hresult() =>
            {
                Ok(0)
            }
            Err(e) => Err(Errno::from(e)),
        }
    }
}

/// Writes all of `b` to the write end `h`; `EPIPE` when no reader is left.
pub fn write_all(h: HANDLE, mut b: &[u8]) -> SysResult<()> {
    let done = event()?;
    while !b.is_empty() {
        let mut ov = OVERLAPPED {
            hEvent: done.raw(),
            ..Default::default()
        };
        // SAFETY: `b` and `ov` live until the write has ended, which
        // `finish` waits for.
        let r = match unsafe { WriteFile(h, Some(b), None, Some(&mut ov)) } {
            Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => Err(e),
            _ => finish(h, &ov, None),
        };
        match r {
            Ok(0) => return Err(Errno::EIO),
            Ok(n) => b = &b[n as usize..],
            Err(e) if gone(&e) => return Err(Errno::EPIPE),
            Err(e) => return Err(Errno::from(e)),
        }
    }
    Ok(())
}
