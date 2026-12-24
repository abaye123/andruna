//! The Windows objects the processes of one app share ([`crate::sibling`]):
//! a section with a table, a mutex that guards it, and an event for each
//! process, which says that the process is alive and wakes it.
//!
//! They have names. In an AppContainer Windows keeps `Local\` names in the
//! container's own directory, so only the package's processes find them.

use core::ffi::c_void;

use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenProcess,
    PROCESS_DUP_HANDLE, PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, PROCESS_VM_READ, ReleaseMutex,
    SetEvent, WaitForSingleObject,
};
use windows::core::{HSTRING, PCWSTR};

use super::OwnedHandle;
use crate::errno::{Errno, SysResult};

/// How long a process waits for the table: a holder only copies a few
/// bytes, so a longer wait means that it was suspended there.
const LOCK_MS: u32 = 2_000;

/// A table of plain old data `T` in a named section, with its mutex.
#[derive(Debug)]
pub struct Shared<T> {
    _section: OwnedHandle,
    mutex: OwnedHandle,
    view: *mut T,
}

// SAFETY: the view is used only under the mutex ([`Shared::with`]), which a
// thread holds alone in all processes; the handles may be used by any thread.
unsafe impl<T: Send> Send for Shared<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for Shared<T> {}

impl<T> Shared<T> {
    /// Opens the table `name`, made (all zeros) when there is none.
    ///
    /// # Safety
    ///
    /// Every bit pattern is a valid `T`, and every process that opens
    /// `name` uses the same `T`.
    pub unsafe fn open(name: &str) -> SysResult<Self> {
        let size = size_of::<T>();
        let n = HSTRING::from(format!("Local\\{name}"));
        // SAFETY: a section of the paging file with default security and a
        // NUL-terminated name; the handle is owned by the result.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                size as u32,
                PCWSTR(n.as_ptr()),
            )
        }
        .map(OwnedHandle::from_raw)
        .map_err(Errno::from)?;
        let n = HSTRING::from(format!("Local\\{name}-lock"));
        // SAFETY: as above.
        let mutex = unsafe { CreateMutexW(None, false, PCWSTR(n.as_ptr())) }
            .map(OwnedHandle::from_raw)
            .map_err(Errno::from)?;
        // SAFETY: a live section handle; the view is checked below. A
        // section that is smaller than `size` cannot be mapped at `size`.
        let v = unsafe { MapViewOfFile(section.raw(), FILE_MAP_ALL_ACCESS, 0, 0, size) };
        if v.Value.is_null() {
            return Err(Errno::from(windows::core::Error::from_thread()));
        }
        Ok(Self {
            _section: section,
            mutex,
            view: v.Value.cast(),
        })
    }

    /// Runs `f` on the table while no other thread of any process does.
    /// `f` must not call `with` again. `EAGAIN` when the table stays taken.
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> SysResult<R> {
        struct Held(HANDLE);
        impl Drop for Held {
            fn drop(&mut self) {
                // SAFETY: this thread holds the mutex.
                let _ = unsafe { ReleaseMutex(self.0) };
            }
        }
        // SAFETY: a live mutex handle. An abandoned mutex (its holder's
        // process ended) is held too: the table is plain data that its
        // users check.
        let r = unsafe { WaitForSingleObject(self.mutex.raw(), LOCK_MS) };
        if r != WAIT_OBJECT_0 && r != WAIT_ABANDONED {
            return Err(Errno::EAGAIN);
        }
        let _held = Held(self.mutex.raw());
        // SAFETY: the view is mapped as long as `self` lives, holds a `T`
        // (any bits are one, by the contract of `open`), is page-aligned,
        // and the mutex makes this the only reference to it.
        Ok(f(unsafe { &mut *self.view }))
    }
}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        // SAFETY: the view `open` mapped; no reference to it outlives `with`.
        let _ = unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.cast::<c_void>(),
            })
        };
    }
}

/// The named event of a process.
#[derive(Debug)]
pub struct Bell(OwnedHandle);

// SAFETY: an event handle may be used by any thread.
unsafe impl Send for Bell {}
// SAFETY: as above.
unsafe impl Sync for Bell {}

impl Bell {
    /// This process's own, as `name`; it is there until the process ends.
    pub fn create(name: &str) -> SysResult<Self> {
        let n = HSTRING::from(format!("Local\\{name}"));
        // SAFETY: an auto-reset event with default security and a
        // NUL-terminated name; the handle is owned by the result.
        unsafe { CreateEventW(None, false, false, PCWSTR(n.as_ptr())) }
            .map(|h| Self(OwnedHandle::from_raw(h)))
            .map_err(Errno::from)
    }

    /// Another process's; `None` when that process ended.
    pub fn open(name: &str) -> Option<Self> {
        let n = HSTRING::from(format!("Local\\{name}"));
        // SAFETY: a NUL-terminated name; the handle is owned by the result.
        unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(n.as_ptr())) }
            .ok()
            .map(|h| Self(OwnedHandle::from_raw(h)))
    }

    pub fn ring(&self) {
        // SAFETY: a live event handle.
        let _ = unsafe { SetEvent(self.0.raw()) };
    }

    /// Waits until someone rings; false when it cannot wait.
    pub fn wait(&self) -> bool {
        // SAFETY: a live event handle.
        unsafe { WaitForSingleObject(self.0.raw(), INFINITE) == WAIT_OBJECT_0 }
    }
}

/// Ends the process `pid` with `code`; `EPERM` when Windows refuses.
pub fn terminate(pid: u32, code: u32) -> SysResult<()> {
    super::child::Process::open(pid, PROCESS_TERMINATE)?.try_terminate(code)
}

/// Resumes the suspended process `pid`; `EPERM` when Windows refuses.
pub fn resume(pid: u32) -> SysResult<()> {
    super::child::Process::open(pid, PROCESS_SUSPEND_RESUME)?.resume()
}

/// Opens the handle `h` of this process in the sibling `pid` too: its value
/// there. `EPERM` when Windows refuses.
pub fn duplicate_into(pid: u32, h: HANDLE) -> SysResult<u64> {
    super::child::Process::open(pid, PROCESS_DUP_HANDLE)?.duplicate_in(h)
}

/// Closes the handle `v` that [`duplicate_into`] opened in `pid`.
pub fn close_in(pid: u32, v: u64) {
    if let Ok(p) = super::child::Process::open(pid, PROCESS_DUP_HANDLE) {
        p.close_in(v);
    }
}

/// The memory of another process, to read.
pub struct Memory(OwnedHandle);

impl Memory {
    pub fn open(pid: u32) -> Option<Self> {
        // SAFETY: opens a new handle that the result owns.
        let h = unsafe { OpenProcess(PROCESS_VM_READ, false, pid) }.ok()?;
        Some(Self(OwnedHandle::from_raw(h)))
    }

    /// Fills `buf` from the address `at`; false when it cannot be read.
    pub fn read(&self, at: u64, buf: &mut [u8]) -> bool {
        use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        // SAFETY: a process handle this value owns; at most `buf.len()`
        // bytes are written into `buf`, and the kernel checks the source.
        unsafe {
            ReadProcessMemory(
                self.0.raw(),
                at as usize as *const c_void,
                buf.as_mut_ptr().cast(),
                buf.len(),
                None,
            )
        }
        .is_ok()
    }
}

impl super::child::Process {
    fn open(
        pid: u32,
        access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS,
    ) -> SysResult<Self> {
        // SAFETY: opens a new handle that the result owns.
        unsafe { OpenProcess(access, false, pid) }
            .map(|h| Self::from_handle(OwnedHandle::from_raw(h), pid))
            .map_err(|_| Errno::EPERM)
    }
}
