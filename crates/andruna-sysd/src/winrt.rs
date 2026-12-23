//! Waiting for Windows Runtime operations with a limit (location, ADR
//! 0136; contacts, ADR 0231; speech, ADR 0239).

use std::time::{Duration, Instant};

use windows::Storage::Streams::DataReaderLoadOperation;
use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_TIMEOUT};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{Error, Interface, Result, RuntimeType};
use windows_future::{AsyncStatus, IAsyncOperation};

/// Keeps COM's multithreaded apartment for the life of the process. Every
/// part of sysd that uses the Windows Runtime relies on it, so what makes
/// sysd's parts ([`crate::Supervisor`], [`crate::broker::Broker`]) calls it.
///
/// A thread that never joined it may use the runtime's classes while
/// another has; when that one, the last, leaves, COM unloads the classes'
/// DLLs, also under the first thread and under the factories the `windows`
/// crate keeps in statics (tests/winrt_lifetime.rs).
pub fn keep() {
    static KEPT: std::sync::Once = std::sync::Once::new();
    KEPT.call_once(|| {
        // SAFETY: a plain call; the cookie is dropped on purpose, so the
        // apartment is never given up.
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            crate::warn!("com_not_kept", error = e);
        }
    });
}

/// Joins the Windows Runtime's multithreaded apartment on this thread
/// (sysd's broker threads are plain threads).
pub fn apartment() {
    // SAFETY: initializes COM for this thread; a thread that already
    // joined an apartment gets an error, which is fine.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
}

/// [`join_within`] for a `DataReader`'s load: how many bytes it has.
pub fn join_load(op: DataReaderLoadOperation, limit: Duration) -> Result<u32> {
    join_within(op.cast::<IAsyncOperation<u32>>()?, limit)
}

/// Waits for `op` up to `limit`; on timeout cancels it and fails with
/// `ERROR_TIMEOUT`, instead of `join`, which can wait forever.
pub fn join_within<T: RuntimeType + 'static>(op: IAsyncOperation<T>, limit: Duration) -> Result<T> {
    join_unless(op, limit, &|| false)
}

/// [`join_within`] that also cancels `op`, and fails with
/// `ERROR_CANCELLED`, when `gone` says that nobody wants it any more.
pub fn join_unless<T: RuntimeType + 'static>(
    op: IAsyncOperation<T>,
    limit: Duration,
    gone: &dyn Fn() -> bool,
) -> Result<T> {
    let deadline = Instant::now() + limit;
    let mut pause = Duration::from_millis(1);
    loop {
        match op.Status()? {
            AsyncStatus::Started => {}
            _ => return op.GetResults(),
        }
        let end = if gone() {
            Some(ERROR_CANCELLED)
        } else if Instant::now() >= deadline {
            Some(ERROR_TIMEOUT)
        } else {
            None
        };
        if let Some(e) = end {
            let _ = op.Cancel();
            return Err(Error::from_hresult(e.to_hresult()));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}
