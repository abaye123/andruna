//! A disk that does not answer: a file whose replacement waits.
//!
//! An oplock is how Windows lets one program hold up another one's use of a
//! file for a moment. Whoever opens or replaces a file with a batch oplock
//! waits until its holder answers, so the code under test waits in its own
//! `rename`, as it does for a slow disk.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

/// `FSCTL_REQUEST_BATCH_OPLOCK`.
const REQUEST_BATCH_OPLOCK: u32 = 0x0009_0008;

/// Holds up whoever replaces (or opens) a file, until it is dropped.
pub struct HeldFile {
    file: File,
    asked: OwnedHandle,
    /// Written by Windows when the wait begins; on the heap, where it stays
    /// in place.
    request: Box<OVERLAPPED>,
}

// SAFETY: the raw pointers of `request` are only used by Windows, and the
// handles may be used from any thread.
unsafe impl Send for HeldFile {}
// SAFETY: as above; `&self` only waits on the event.
unsafe impl Sync for HeldFile {}

impl HeldFile {
    /// Holds the existing file `path`. A virus scanner or the search index
    /// can have a file open just after it was written: tried for 10 s.
    pub fn hold(path: &Path) -> io::Result<Self> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match Self::request(path) {
                Err(e) if Instant::now() > end => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
                Ok(h) => return Ok(h),
            }
        }
    }

    fn request(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .open(path)?;
        // SAFETY: no pointers; the new handle belongs to `asked`.
        let asked = unsafe {
            let event = CreateEventW(None, true, false, None)?;
            OwnedHandle::from_raw_handle(event.0)
        };
        let mut request = Box::new(OVERLAPPED {
            hEvent: HANDLE(asked.as_raw_handle()),
            ..Default::default()
        });
        // SAFETY: the request has no buffers; `request` and the event live
        // until `Drop` saw the request end.
        let r = unsafe {
            DeviceIoControl(
                HANDLE(file.as_raw_handle()),
                REQUEST_BATCH_OPLOCK,
                None,
                0,
                None,
                0,
                None,
                Some(&mut *request),
            )
        };
        match r {
            // Granted: it ends when somebody asks for the file.
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => Ok(Self {
                file,
                asked,
                request,
            }),
            Err(e) => Err(e.into()),
            Ok(()) => Err(io::Error::other("the oplock ended at once")),
        }
    }

    /// Waits until somebody waits for the file; false after `limit`.
    pub fn wait_asked(&self, limit: Duration) -> bool {
        // SAFETY: the event lives as long as `self`.
        let r = unsafe { WaitForSingleObject(self.event(), limit.as_millis() as u32) };
        r == WAIT_OBJECT_0
    }

    fn event(&self) -> HANDLE {
        HANDLE(self.asked.as_raw_handle())
    }
}

impl Drop for HeldFile {
    fn drop(&mut self) {
        let file = HANDLE(self.file.as_raw_handle());
        let mut n = 0;
        // SAFETY: both handles are open. The request is cancelled (nothing
        // happens when it has ended) and waited for, so Windows does not
        // write to `request` after this. Closing the file then lets go on
        // whoever waits.
        unsafe {
            let _ = CancelIoEx(file, Some(&*self.request));
            let _ = GetOverlappedResult(file, &*self.request, &mut n, true);
        }
    }
}
