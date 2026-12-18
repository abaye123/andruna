//! Descriptors on the host process's standard streams.
//!
//! A host process (the app process, a test runner) gives guest code its
//! own standard input, output and error as descriptors 0, 1 and 2 with
//! [`install_std_streams`]. Each is a stream on the inherited Windows
//! handle: no offset, no seeking (`ESPIPE`), and `fstat` reports a
//! character device for a console, a FIFO for a pipe and a regular file for
//! a redirected file, as Linux would for the same kind of object. The
//! handle stays owned by the Windows process; lx only borrows it.
//!
//! A child process (ADR 0225) gets its descriptors on pipes and streams
//! as handles its parent gave it; those streams own their handle
//! ([`HostStream::owning`]).

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType, ReadFile, WriteFile,
};
use windows::Win32::System::Console::{
    GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE,
};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, FileOps, OpenFile};
use crate::linux::fcntl::{AT_FDCWD, O_RDONLY, O_RDWR, O_WRONLY};
use crate::linux::stat::{S_IFCHR, S_IFIFO, S_IFREG, StatData};
use crate::util::UserBuf;

/// Whether this process has a console window. Host processes started by
/// sysd must not: sysd has no console, so a console program it starts
/// without `CREATE_NO_WINDOW` gets a new, visible one, and closing that
/// window ends the process (`STATUS_CONTROL_C_EXIT`).
pub fn has_console_window() -> bool {
    // SAFETY: no arguments; returns this process's console window or null.
    !unsafe { GetConsoleWindow() }.is_invalid()
}

/// A stream on a borrowed Windows handle.
#[derive(Debug)]
pub struct HostStream {
    handle: usize,
    mode: u32,
    /// The handle, when the stream owns it (closed with the stream).
    owned: Option<crate::sys::OwnedHandle>,
}

impl HostStream {
    /// # Safety
    ///
    /// `handle` stays open for the life of the process.
    pub unsafe fn new(handle: HANDLE) -> Self {
        // SAFETY: querying the type of a valid handle.
        let ty = unsafe { GetFileType(handle) };
        let mode = match ty {
            FILE_TYPE_CHAR => S_IFCHR | 0o620,
            FILE_TYPE_PIPE => S_IFIFO | 0o600,
            FILE_TYPE_DISK => S_IFREG | 0o644,
            _ => S_IFCHR | 0o600,
        };
        Self {
            handle: handle.0 as usize,
            mode,
            owned: None,
        }
    }

    /// A stream that owns `handle` and closes it when the last descriptor
    /// of the stream is closed.
    pub(crate) fn owning(handle: crate::sys::OwnedHandle) -> Self {
        // SAFETY: `handle` is valid and kept open by the stream itself.
        let mut s = unsafe { Self::new(handle.raw()) };
        s.owned = Some(handle);
        s
    }

    /// The Windows handle (borrowed or owned).
    pub fn raw_handle(&self) -> HANDLE {
        self.h()
    }

    fn h(&self) -> HANDLE {
        HANDLE(self.handle as *mut core::ffi::c_void)
    }
}

fn len32(buf: &UserBuf) -> usize {
    buf.len().min(crate::linux::fcntl::MAX_RW_COUNT)
}

impl FileOps for HostStream {
    fn kind_name(&self) -> &'static str {
        "host-stream"
    }

    fn read(&self, _file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let mut n = 0u32;
        // SAFETY: `buf` is a caller buffer no Rust reference aliases (see
        // `UserBuf::new`), valid for its length; the handle is synchronous.
        let r = unsafe {
            ReadFile(
                self.h(),
                Some(core::slice::from_raw_parts_mut(buf.ptr(), len32(&buf))),
                Some(&mut n),
                None,
            )
        };
        match r {
            Ok(()) => Ok(n as usize),
            // A closed pipe is the end of the stream.
            Err(e) if e.code().0 as u32 == 0x8007_006d => Ok(0),
            Err(e) => Err(Errno::from_win32(e.code().0 as u32 & 0xffff)),
        }
    }

    fn write(&self, _file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let mut n = 0u32;
        // SAFETY: as in `read`; Windows only reads the buffer.
        let r = unsafe {
            WriteFile(
                self.h(),
                Some(core::slice::from_raw_parts(buf.ptr(), len32(&buf))),
                Some(&mut n),
                None,
            )
        };
        match r {
            Ok(()) => Ok(n as usize),
            // ERROR_BROKEN_PIPE / ERROR_NO_DATA: the reader is gone.
            Err(e) if matches!(e.code().0 as u32, 0x8007_006d | 0x8007_00e8) => Err(Errno::EPIPE),
            Err(e) => Err(Errno::from_win32(e.code().0 as u32 & 0xffff)),
        }
    }

    /// `FIONREAD` on a pipe: the bytes waiting in it (`PeekNamedPipe`).
    /// A console is not a Linux terminal in lx, so it and redirected files
    /// have no control requests (`ENOTTY`; a reader then uses `lseek`).
    fn ioctl(&self, _file: &OpenFile, cmd: u32, arg: usize) -> SysResult<i64> {
        if cmd != crate::linux::ioctl::FIONREAD || self.mode & 0o170000 != S_IFIFO {
            return Err(Errno::ENOTTY);
        }
        let mut avail = 0u32;
        // SAFETY: a live pipe handle; only the count is written, into a
        // local.
        unsafe {
            windows::Win32::System::Pipes::PeekNamedPipe(
                self.h(),
                None,
                0,
                None,
                Some(&mut avail),
                None,
            )
        }
        .or_else(|e| match e.code().0 as u32 {
            // ERROR_BROKEN_PIPE: the writer is gone, nothing is left.
            0x8007_006d => Ok(()),
            c => Err(Errno::from_win32(c & 0xffff)),
        })?;
        crate::fd::put_int(arg, avail.min(i32::MAX as u32) as i32)
    }

    fn stat(&self) -> SysResult<StatData> {
        Ok(StatData {
            mode: self.mode,
            nlink: 1,
            uid: crate::process::uid(),
            gid: crate::process::gid(),
            blksize: 1024,
            ..StatData::default()
        })
    }
}

/// Installs descriptors 0, 1 and 2 on the process's standard handles.
/// A missing handle gets `/dev/null`, as Android's init and zygote give
/// every process: left closed, the descriptor would go to the first file
/// or socket the process opens. (An app process that sysd starts without a
/// standard input does have a handle: Windows gives it the input of its
/// hidden console.)
/// Fails with `EBUSY` if a descriptor below 3 is already in use.
pub fn install_std_streams() -> SysResult<()> {
    let streams: [(STD_HANDLE, u32); 3] = [
        (STD_INPUT_HANDLE, O_RDONLY),
        (STD_OUTPUT_HANDLE, O_WRONLY),
        (STD_ERROR_HANDLE, O_WRONLY),
    ];
    for (fd, _) in streams.iter().enumerate() {
        if FDS.get(fd as i32).is_ok() {
            return Err(Errno::EBUSY);
        }
    }
    for (want, (which, flags)) in streams.into_iter().enumerate() {
        // SAFETY: reads the process's standard handle.
        let handle = unsafe { GetStdHandle(which) }
            .ok()
            .filter(|h| !h.is_invalid() && !h.0.is_null());
        let got = match handle {
            Some(h) => {
                // SAFETY: standard handles stay open for the life of the
                // process.
                let s = unsafe { HostStream::new(h) };
                let file = std::sync::Arc::new(OpenFile::new(Box::new(s), flags));
                FDS.insert(file, false, want)?
            }
            None => crate::fs::openat(AT_FDCWD, b"/dev/null", O_RDWR, 0)?,
        };
        if got != want as i32 {
            let _ = FDS.close(got);
            return Err(Errno::EBUSY);
        }
    }
    Ok(())
}

/// The standard descriptors of an app's process (ADR 0201), after
/// [`install_std_streams`]: their numbers stay theirs, also after a close
/// ([`crate::fd::FdTable::keep_standard`]). With `null_input` descriptor 0
/// is `/dev/null`, as zygote gives it to every app: the standard input
/// Windows gives an app process is its hidden console's, where a read
/// waits for keys nobody can press.
pub fn keep_std_streams(null_input: bool) -> SysResult<()> {
    if null_input {
        let null = crate::fs::openat(AT_FDCWD, b"/dev/null", O_RDWR, 0)?;
        let r = FDS.dup2(null, 0);
        FDS.close(null)?;
        r?;
    }
    FDS.keep_standard();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_reports_its_kind() {
        // SAFETY: the test process's standard error handle.
        let h = unsafe { GetStdHandle(STD_ERROR_HANDLE) }.unwrap();
        // SAFETY: it stays open.
        let s = unsafe { HostStream::new(h) };
        let st = s.stat().unwrap();
        assert!(matches!(st.mode & 0o170000, S_IFCHR | S_IFIFO | S_IFREG));
        let f = OpenFile::new(Box::new(s), O_WRONLY);
        assert_eq!(f.seek(0, 0), Err(Errno::ESPIPE));
        assert_eq!(f.write(UserBuf::from_ref(b"")), Ok(0));
        let mut b = [0u8; 1];
        assert_eq!(f.read(UserBuf::from_mut(&mut b)), Err(Errno::EBADF));
    }
}
