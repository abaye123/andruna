//! Waiting for Windows Runtime operations with a limit (location, ADR
//! 0136; contacts, ADR 0231).

use std::time::{Duration, Instant};

use windows::Win32::Foundation::ERROR_TIMEOUT;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{Error, Result, RuntimeType};
use windows_future::{AsyncStatus, IAsyncOperation};

/// Joins the Windows Runtime's multithreaded apartment on this thread
/// (sysd's broker threads are plain threads).
pub fn apartment() {
    // SAFETY: initializes COM for this thread; a thread that already
    // joined an apartment gets an error, which is fine.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
}

/// Waits for `op` up to `limit`; on timeout cancels it and fails with
/// `ERROR_TIMEOUT`, instead of `join`, which can wait forever.
pub fn join_within<T: RuntimeType + 'static>(op: IAsyncOperation<T>, limit: Duration) -> Result<T> {
    let deadline = Instant::now() + limit;
    let mut pause = Duration::from_millis(1);
    loop {
        match op.Status()? {
            AsyncStatus::Started => {}
            _ => return op.GetResults(),
        }
        if Instant::now() >= deadline {
            let _ = op.Cancel();
            return Err(Error::from_hresult(ERROR_TIMEOUT.to_hresult()));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}
