//! What the index needs of Windows: changes below a folder, and the PC's
//! time zone.

use std::collections::BTreeSet;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::Duration;

use windows::Win32::Foundation::{FILETIME, HANDLE, SYSTEMTIME, WAIT_FAILED, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification, FindFirstChangeNotificationW,
};
use windows::Win32::System::Threading::WaitForMultipleObjects;
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime,
};
use windows::core::PCWSTR;

/// Tells once that something changed below some folders.
pub struct Watch {
    handles: Vec<HANDLE>,
    paths: BTreeSet<PathBuf>,
}

// SAFETY: the handles are process-wide and only this value uses them.
unsafe impl Send for Watch {}

impl Watch {
    /// Watches those of `paths` that exist.
    pub fn new(paths: &BTreeSet<PathBuf>) -> Self {
        let mut w = Self {
            handles: Vec::new(),
            paths: BTreeSet::new(),
        };
        // At most five folders: far fewer than one wait can take.
        for p in paths.iter().take(32) {
            let name: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: a NUL-terminated string that outlives the call.
            let h = unsafe {
                FindFirstChangeNotificationW(
                    PCWSTR(name.as_ptr()),
                    true,
                    FILE_NOTIFY_CHANGE_FILE_NAME
                        | FILE_NOTIFY_CHANGE_DIR_NAME
                        | FILE_NOTIFY_CHANGE_SIZE
                        | FILE_NOTIFY_CHANGE_LAST_WRITE,
                )
            };
            if let Ok(h) = h {
                w.handles.push(h);
                w.paths.insert(p.clone());
            }
        }
        w
    }

    /// Whether something changed, within `timeout`.
    pub fn wait(&self, timeout: Duration) -> bool {
        if self.handles.is_empty() {
            std::thread::sleep(timeout);
            return false;
        }
        // SAFETY: open handles that this value owns.
        let r = unsafe { WaitForMultipleObjects(&self.handles, false, timeout.as_millis() as u32) };
        if r == WAIT_FAILED {
            std::thread::sleep(timeout);
            return false;
        }
        r != WAIT_TIMEOUT
    }

    /// Whether one of `paths` exists by now and is not watched.
    pub fn missing(&self, paths: &[PathBuf]) -> bool {
        paths.iter().any(|p| !self.paths.contains(p) && p.is_dir())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for h in &self.handles {
            // SAFETY: opened by `new`, closed here only.
            let _ = unsafe { FindCloseChangeNotification(*h) };
        }
    }
}

/// The UTC time of a time of the PC's time zone, both in ms since the Unix
/// epoch.
pub fn local_to_utc(local_ms: i64) -> io::Result<i64> {
    const EPOCH_MS: i64 = 11_644_473_600_000;
    let ticks = u64::try_from(local_ms.saturating_add(EPOCH_MS))
        .ok()
        .and_then(|t| t.checked_mul(10_000))
        .ok_or(io::ErrorKind::InvalidInput)?;
    let from = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut local, mut utc) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let mut to = FILETIME::default();
    // SAFETY: valid pointers to values of the types the functions take.
    unsafe {
        FileTimeToSystemTime(&from, &mut local)?;
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc)?;
        SystemTimeToFileTime(&utc, &mut to)?;
    }
    let ticks = u64::from(to.dwHighDateTime) << 32 | u64::from(to.dwLowDateTime);
    Ok((ticks / 10_000) as i64 - EPOCH_MS)
}
