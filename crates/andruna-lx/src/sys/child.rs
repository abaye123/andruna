//! Child processes (ADR 0225): creating the `andruna-app --child` process
//! that runs a program for `execve`, handing it handles, waiting for it,
//! suspending, resuming and ending it.
//!
//! The process is created by this process, so it inherits this process's
//! token (the package's AppContainer, with the same capabilities and
//! nothing more) and its job (the package's job, which allows no
//! breakaway): it can do no more than its parent, it is counted with the
//! app, and it ends when the app's job ends.

use windows::Win32::Foundation::{
    DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT,
    HANDLE_FLAGS, NTSTATUS, SetHandleInformation, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, GetProcessTimes, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use super::OwnedHandle;
use super::time::filetime_to_u64;
use crate::errno::{Errno, SysResult};

/// A child's Windows process.
#[derive(Debug)]
pub struct Process {
    handle: OwnedHandle,
    pub pid: u32,
}

/// The first thread of a process created suspended.
#[derive(Debug)]
pub struct Thread(OwnedHandle);

impl Thread {
    /// Lets the process run.
    pub fn resume(&self) -> SysResult<()> {
        // SAFETY: a thread handle this value owns.
        if unsafe { ResumeThread(self.0.raw()) } == u32::MAX {
            return Err(Errno::from(windows::core::Error::from_thread()));
        }
        Ok(())
    }
}

impl Process {
    /// The process `pid`, not a child, by a handle to it.
    pub(super) fn from_handle(handle: OwnedHandle, pid: u32) -> Self {
        Self { handle, pid }
    }

    /// As [`Self::terminate`]; `EPERM` when Windows refuses.
    pub(super) fn try_terminate(&self, code: u32) -> SysResult<()> {
        // SAFETY: a process handle this value owns.
        unsafe { TerminateProcess(self.handle.raw(), code) }.map_err(|_| Errno::EPERM)
    }

    /// Waits until the process ends; returns its exit code.
    pub fn wait(&self) -> u32 {
        // SAFETY: a process handle this value owns.
        let r = unsafe { WaitForSingleObject(self.handle.raw(), INFINITE) };
        let mut code = 0u32;
        if r == WAIT_OBJECT_0 {
            // SAFETY: as above; `code` is a valid out pointer.
            let _ = unsafe { GetExitCodeProcess(self.handle.raw(), &mut code) };
        }
        code
    }

    /// Ends the process with `code`. An ended process is left as it is.
    pub fn terminate(&self, code: u32) {
        // SAFETY: a process handle this value owns.
        let _ = unsafe { TerminateProcess(self.handle.raw(), code) };
    }

    /// User and kernel CPU time in 100 ns units.
    pub fn times(&self) -> (u64, u64) {
        let (mut c, mut e, mut k, mut u) = Default::default();
        // SAFETY: a process handle this value owns; all out pointers are
        // valid.
        match unsafe { GetProcessTimes(self.handle.raw(), &mut c, &mut e, &mut k, &mut u) } {
            Ok(()) => (filetime_to_u64(u), filetime_to_u64(k)),
            Err(_) => (0, 0),
        }
    }

    /// Duplicates `h` (a handle of this process) into the child; returns
    /// its value there.
    pub fn duplicate_in(&self, h: HANDLE) -> SysResult<u64> {
        let mut out = HANDLE::default();
        // SAFETY: `h` is a valid handle of this process (callers own it),
        // the target is a process handle this value owns with the access
        // CreateProcessW gives, and `out` is a valid out pointer.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                h,
                self.handle.raw(),
                &mut out,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        }
        .map_err(Errno::from)?;
        Ok(out.0 as u64)
    }

    /// Closes the handle `v` of that process, which this one opened there.
    pub fn close_in(&self, v: u64) {
        // SAFETY: closes a handle of the target only; `self` owns the
        // process handle, and no handle is made here.
        let _ = unsafe {
            DuplicateHandle(
                self.handle.raw(),
                HANDLE(v as usize as *mut _),
                HANDLE::default(),
                std::ptr::null_mut(),
                0,
                false,
                DUPLICATE_CLOSE_SOURCE,
            )
        };
    }

    /// Suspends every thread of the process (`SIGSTOP`).
    pub fn suspend(&self) -> SysResult<()> {
        self.nt_call(c"NtSuspendProcess")
    }

    /// Resumes a suspended process (`SIGCONT`).
    pub fn resume(&self) -> SysResult<()> {
        self.nt_call(c"NtResumeProcess")
    }

    /// Calls `NtSuspendProcess` or `NtResumeProcess` (not declared by the
    /// `windows` crate) on the process.
    fn nt_call(&self, name: &core::ffi::CStr) -> SysResult<()> {
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        use windows::core::{PCSTR, w};
        type NtProcessCall = unsafe extern "system" fn(HANDLE) -> NTSTATUS;
        // SAFETY: ntdll is loaded in every process; both names are valid
        // NUL-terminated strings.
        let f = unsafe { GetModuleHandleW(w!("ntdll.dll")) }
            .ok()
            // SAFETY: `m` is ntdll's module handle; `name` is a valid
            // NUL-terminated string.
            .and_then(|m| unsafe { GetProcAddress(m, PCSTR(name.as_ptr().cast())) })
            .ok_or(Errno::ENOSYS)?;
        // SAFETY: both exports take a process handle and return an
        // NTSTATUS.
        let f: NtProcessCall = unsafe { core::mem::transmute(f) };
        // SAFETY: a process handle this value owns.
        let st = unsafe { f(self.handle.raw()) };
        if st.0 < 0 {
            return Err(Errno::from_win32(super::nt_status_to_win32(st)));
        }
        Ok(())
    }
}

/// A job that ends with this process, and its processes with it. It lies
/// inside the app's job.
#[derive(Debug)]
pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> SysResult<Self> {
        // SAFETY: an unnamed job with default security; the handle is owned
        // right after and is not inheritable.
        let job = Self(OwnedHandle::from_raw(
            unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(Errno::from)?,
        ));
        job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        Ok(job)
    }

    /// Puts `p`, with every process it creates from now on, into the job.
    pub fn add(&self, p: &Process) -> SysResult<()> {
        // SAFETY: both handles are open (this value and `p` own them).
        unsafe { AssignProcessToJobObject(self.0.raw(), p.handle.raw()) }.map_err(Errno::from)
    }

    /// Lets the processes that are still in the job outlive this process.
    pub fn release(self) {
        let _ = self.limit(JOB_OBJECT_LIMIT(0));
    }

    fn limit(&self, flags: JOB_OBJECT_LIMIT) -> SysResult<()> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: the job is open; `info` is initialized and of the size
        // passed.
        unsafe {
            SetInformationJobObject(
                self.0.raw(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        }
        .map_err(Errno::from)
    }
}

/// An anonymous pipe: (read end, write end), neither inheritable.
pub fn pipe() -> SysResult<(OwnedHandle, OwnedHandle)> {
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    // SAFETY: both out pointers are valid; no security attributes, so the
    // handles are not inheritable; default buffer size.
    unsafe { CreatePipe(&mut r, &mut w, None, 0) }.map_err(Errno::from)?;
    Ok((OwnedHandle::from_raw(r), OwnedHandle::from_raw(w)))
}

/// Makes `h` inheritable (it is then given to exactly one child through
/// the handle list of [`create_suspended`]).
pub fn set_inheritable(h: &OwnedHandle) -> SysResult<()> {
    // SAFETY: a handle `h` owns.
    unsafe {
        SetHandleInformation(
            h.raw(),
            HANDLE_FLAG_INHERIT.0,
            HANDLE_FLAGS(HANDLE_FLAG_INHERIT.0),
        )
    }
    .map_err(Errno::from)
}

/// Creates `app` (NUL-terminated) suspended with `command_line`, without a
/// window, inheriting only `inherit`; the standard handles are null (the
/// child's descriptors come from its start record).
pub fn create_suspended(
    app: &[u16],
    command_line: &str,
    inherit: HANDLE,
) -> SysResult<(Process, Thread)> {
    assert_eq!(app.last(), Some(&0), "application must be NUL-terminated");
    let mut cmd: Vec<u16> = command_line.encode_utf16().chain([0]).collect();
    let list = [inherit];
    let mut size = 0usize;
    // SAFETY: the first call only reports the size the list needs.
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
    let mut buf = vec![0u64; size.div_ceil(8)];
    let attrs = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr().cast());
    // SAFETY: `buf` has the size reported above.
    unsafe { InitializeProcThreadAttributeList(Some(attrs), 1, None, &mut size) }
        .map_err(Errno::from)?;
    // SAFETY: `list`, `buf`, `app` and `cmd` live until after the calls;
    // the attribute list is deleted on every path; the returned handles are
    // owned right after the call.
    let r = unsafe {
        (|| -> SysResult<(Process, Thread)> {
            UpdateProcThreadAttribute(
                attrs,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(list.as_ptr().cast()),
                std::mem::size_of_val(&list),
                None,
                None,
            )
            .map_err(Errno::from)?;
            let mut si = STARTUPINFOEXW::default();
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.lpAttributeList = attrs;
            let mut pi = PROCESS_INFORMATION::default();
            CreateProcessW(
                PCWSTR(app.as_ptr()),
                Some(PWSTR(cmd.as_mut_ptr())),
                None,
                None,
                true,
                EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_SUSPENDED
                    | CREATE_NO_WINDOW
                    | CREATE_NEW_PROCESS_GROUP,
                None,
                PCWSTR::null(),
                &si.StartupInfo,
                &mut pi,
            )
            .map_err(Errno::from)?;
            Ok((
                Process {
                    handle: OwnedHandle::from_raw(pi.hProcess),
                    pid: pi.dwProcessId,
                },
                Thread(OwnedHandle::from_raw(pi.hThread)),
            ))
        })()
    };
    // SAFETY: initialized above; deleted once.
    unsafe { DeleteProcThreadAttributeList(attrs) };
    r
}

/// Writes all of `b` to the pipe or file `h`.
pub fn write_all(h: HANDLE, mut b: &[u8]) -> SysResult<()> {
    while !b.is_empty() {
        let chunk = &b[..b.len().min(1 << 20)];
        let mut n = 0u32;
        // SAFETY: `chunk` is a live buffer; the handle is synchronous.
        unsafe { WriteFile(h, Some(chunk), Some(&mut n), None) }.map_err(|e| {
            // ERROR_BROKEN_PIPE / ERROR_NO_DATA: the reader is gone.
            if matches!(e.code().0 as u32, 0x8007_006d | 0x8007_00e8) {
                Errno::EPIPE
            } else {
                Errno::from(e)
            }
        })?;
        if n == 0 {
            return Err(Errno::EIO);
        }
        b = &b[n as usize..];
    }
    Ok(())
}

/// Reads from the pipe or file `h`; 0 at its end (a closed pipe).
pub fn read(h: HANDLE, buf: &mut [u8]) -> SysResult<usize> {
    let mut n = 0u32;
    let len = buf.len().min(u32::MAX as usize);
    // SAFETY: `buf` is a live buffer of at least `len` bytes; the handle is
    // synchronous.
    match unsafe { ReadFile(h, Some(&mut buf[..len]), Some(&mut n), None) } {
        Ok(()) => Ok(n as usize),
        Err(e) if e.code().0 as u32 == 0x8007_006d => Ok(0),
        Err(e) => Err(Errno::from(e)),
    }
}

/// Points the process's Windows standard error at `h`, so that host
/// diagnostics (the loader's) reach whoever reads the guest's descriptor 2.
pub fn set_std_error(h: HANDLE) {
    // SAFETY: `h` stays open for the life of the process (the caller keeps
    // the descriptor's handle); a failure leaves the old value.
    let _ = unsafe { SetStdHandle(STD_ERROR_HANDLE, h) };
}

/// Undoes [`set_std_error`], before the descriptor's handle is closed.
pub fn forget_std_error() {
    set_std_error(HANDLE::default());
}

/// Takes ownership of a handle value another process duplicated into this
/// one (the start pipe named on the command line).
///
/// # Safety
///
/// `v` is a handle of this process that nothing else owns.
pub unsafe fn adopt_handle(v: u64) -> OwnedHandle {
    OwnedHandle::from_raw(HANDLE(v as usize as *mut core::ffi::c_void))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_round_trip_and_end() {
        let (r, w) = pipe().unwrap();
        write_all(w.raw(), b"hello").unwrap();
        drop(w);
        let mut b = [0u8; 16];
        assert_eq!(read(r.raw(), &mut b).unwrap(), 5);
        assert_eq!(&b[..5], b"hello");
        assert_eq!(read(r.raw(), &mut b).unwrap(), 0);
    }

    /// Runs `ping` for a minute, in `job`.
    fn long_program(job: &Job) -> Process {
        let ping = format!(
            r"{}\System32\PING.EXE",
            std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into())
        );
        let app: Vec<u16> = ping.encode_utf16().chain([0]).collect();
        let (r, _w) = pipe().unwrap();
        set_inheritable(&r).unwrap();
        let (p, t) = create_suspended(&app, "ping -n 60 127.0.0.1", r.raw()).unwrap();
        job.add(&p).unwrap();
        t.resume().unwrap();
        p
    }

    fn ends_within(p: &Process, ms: u32) -> bool {
        // SAFETY: a process handle `p` owns.
        unsafe { WaitForSingleObject(p.handle.raw(), ms) == WAIT_OBJECT_0 }
    }

    /// The program of an `execve` in place ends when this process does (its
    /// job handle is closed then), and what a finished one left does not.
    #[test]
    fn a_job_ends_its_processes_unless_it_is_released() {
        let job = Job::new().unwrap();
        let p = long_program(&job);
        assert!(!ends_within(&p, 200));
        drop(job);
        assert!(ends_within(&p, 10_000));

        let job = Job::new().unwrap();
        let p = long_program(&job);
        job.release();
        let lives = !ends_within(&p, 500);
        p.terminate(0);
        assert!(lives);
    }

    #[test]
    fn writing_to_a_pipe_without_reader_is_epipe() {
        let (r, w) = pipe().unwrap();
        drop(r);
        assert_eq!(write_all(w.raw(), b"x"), Err(Errno::EPIPE));
    }
}
