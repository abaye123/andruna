//! Lets WebView2's processes go on that wait for their crash handler
//! without end as they start (ADR 0288).
//!
//! In an AppContainer a wait for a busy pipe by its `LOCAL\` name does not
//! end when the pipe gets free, and every WebView2 process waits like that,
//! without a limit, in the start of `msedge_elf.dll` when the crash
//! handler's pipe is busy at that moment. The page then stays empty.
//!
//! [`watch`] puts this process into a job of its own that limits nothing
//! and only says which processes start in it. A thread looks at each new
//! WebView2 process a few times in its first seconds, and ends the one
//! system call its first thread has not come back from
//! (`CancelSynchronousIo`). It sleeps while none is starting.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Once;
use std::time::{Duration, Instant};

use windows::Wdk::System::Threading::{NtQueryInformationThread, THREADINFOCLASS};
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::IO::{
    CancelSynchronousIo, CreateIoCompletionPort, GetQueuedCompletionStatus,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JobObjectAssociateCompletionPortInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE};
use windows::Win32::System::SystemServices::JOB_OBJECT_MSG_NEW_PROCESS;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, GetProcessIdOfThread, GetProcessTimes, GetThreadTimes,
    INFINITE, OpenProcess, OpenProcessToken, OpenThread, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, THREAD_ACCESS_RIGHTS,
    THREAD_GET_CONTEXT, THREAD_QUERY_LIMITED_INFORMATION, THREAD_TERMINATE,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

const FILE: &str = "msedgewebview2.exe";
/// How old a process is when it is first looked at. One that starts well is
/// long past that wait.
const LIMIT: Duration = Duration::from_secs(2);
/// Between two looks at one process.
const AGAIN: Duration = Duration::from_secs(1);
/// Older processes are left alone.
const LAST: Duration = Duration::from_secs(20);
/// How often the wait of one process is ended at most.
const TRIES: u32 = 3;
/// The time in which the thread may not have run at all.
const STILL: Duration = Duration::from_millis(250);
/// A process that got past the wait has more threads.
const MOST_THREADS: usize = 8;

fn log(args: std::fmt::Arguments<'_>) {
    eprintln!("[andruna-webview] {args}");
}

/// Watches the processes this one starts from now on, for as long as it
/// runs. Does nothing outside an AppContainer, where the wait ends by
/// itself.
pub fn watch() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if !in_app_container() {
            return;
        }
        match Watch::new() {
            Ok(w) => {
                let r = std::thread::Builder::new()
                    .name("andruna-webview-start".into())
                    .spawn(move || w.run());
                if let Err(e) = r {
                    log(format_args!("starting browser processes: {e}"));
                }
            }
            Err(e) => log(format_args!("starting browser processes: {e}")),
        }
    });
}

fn in_app_container() -> bool {
    let mut token = HANDLE::default();
    let (mut is, mut len) = (0u32, 0u32);
    // SAFETY: this process's token, owned at once; a u32 with its length.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let token = owned(token);
        GetTokenInformation(
            raw(&token),
            TokenIsAppContainer,
            Some((&mut is as *mut u32).cast()),
            4,
            &mut len,
        )
        .is_ok()
            && is != 0
    }
}

/// # Safety
/// `h` is a handle that nothing else owns.
unsafe fn owned(h: HANDLE) -> OwnedHandle {
    // SAFETY: as the caller promises.
    unsafe { OwnedHandle::from_raw_handle(h.0) }
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

struct Watch {
    job: OwnedHandle,
    port: OwnedHandle,
}

/// A process in its first seconds. Its handle keeps the id its own.
struct Starting {
    process: OwnedHandle,
    pid: u32,
    since: Instant,
    next: Instant,
    tries: u32,
}

enum Look {
    /// It is past its start, or gone.
    Done,
    Wait,
    /// Its first thread, by a handle that may end the call.
    Stuck(OwnedHandle),
}

impl Watch {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: new handles, owned at once; the information is a valid
        // struct of the size given.
        unsafe {
            let port = owned(CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1)?);
            let job = owned(CreateJobObjectW(None, PCWSTR::null())?);
            let info = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
                CompletionKey: std::ptr::null_mut(),
                CompletionPort: raw(&port),
            };
            SetInformationJobObject(
                raw(&job),
                JobObjectAssociateCompletionPortInformation,
                (&info as *const JOBOBJECT_ASSOCIATE_COMPLETION_PORT).cast(),
                size_of::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>() as u32,
            )?;
            AssignProcessToJobObject(raw(&job), GetCurrentProcess())?;
            Ok(Self { job, port })
        }
    }

    fn run(self) {
        let mut starting: Vec<Starting> = Vec::new();
        let mut call = None;
        loop {
            let now = Instant::now();
            let wait = starting
                .iter()
                .map(|s| s.next.saturating_duration_since(now))
                .min()
                .map_or(INFINITE, |d| d.as_millis() as u32 + 1);
            if let Some(pid) = self.next(wait)
                && let Some(s) = self.browser(pid)
            {
                starting.push(s);
            }
            starting.retain_mut(|s| s.next > Instant::now() || s.look(&mut call));
        }
    }

    /// The id of a process that started, within `ms`.
    fn next(&self, ms: u32) -> Option<u32> {
        let (mut message, mut key, mut value) = (0u32, 0usize, std::ptr::null_mut());
        // SAFETY: out pointers; of a job's message the last is a process id,
        // which is not followed.
        let r = unsafe {
            GetQueuedCompletionStatus(raw(&self.port), &mut message, &mut key, &mut value, ms)
        };
        (r.is_ok() && message == JOB_OBJECT_MSG_NEW_PROCESS).then_some(value as usize as u32)
    }

    /// Process `pid`, when it is in the job and runs the browser's file.
    fn browser(&self, pid: u32) -> Option<Starting> {
        let mut name = [0u16; 1024];
        let mut len = name.len() as u32;
        let mut inside = windows::core::BOOL::default();
        // SAFETY: a new handle, owned at once; a buffer with its length and
        // an out pointer.
        let process = unsafe {
            let process = owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
            IsProcessInJob(raw(&process), Some(raw(&self.job)), &mut inside).ok()?;
            QueryFullProcessImageNameW(
                raw(&process),
                PROCESS_NAME_WIN32,
                PWSTR(name.as_mut_ptr()),
                &mut len,
            )
            .ok()?;
            process
        };
        let path = String::from_utf16_lossy(&name[..len as usize]);
        let file = Path::new(&path).file_name()?;
        if !inside.as_bool() || !file.eq_ignore_ascii_case(FILE) {
            return None;
        }
        let since = Instant::now();
        Some(Starting {
            process,
            pid,
            since,
            next: since + LIMIT,
            tries: 0,
        })
    }
}

impl Starting {
    /// Looks at the process once; whether to look again.
    fn look(&mut self, call: &mut Option<u16>) -> bool {
        match self.state(call) {
            Look::Done => return false,
            Look::Wait => {}
            Look::Stuck(thread) => {
                self.tries += 1;
                // SAFETY: a thread's handle with the right for this.
                let r = unsafe { CancelSynchronousIo(raw(&thread)) };
                log(format_args!(
                    "a browser process did not get past its start in {:.1} s; its wait was ended (try {} of {TRIES}): {}",
                    self.since.elapsed().as_secs_f32(),
                    self.tries,
                    r.map_or_else(|e| format!("{:#010x}", e.code().0), |()| "ok".into()),
                ));
            }
        }
        self.next = Instant::now() + AGAIN;
        self.tries < TRIES && self.since.elapsed() < LAST
    }

    fn state(&self, call: &mut Option<u16>) -> Look {
        let Some(threads) = threads(self.pid) else {
            return Look::Wait;
        };
        if threads.is_empty() || threads.len() > MOST_THREADS || !self.runs() {
            return Look::Done;
        }
        let times = |id: &u32| {
            let t = thread(self.pid, *id, THREAD_QUERY_LIMITED_INFORMATION)?;
            Some((created_and_used(&t)?.0, *id))
        };
        let Some((_, first)) = threads.iter().filter_map(times).min() else {
            return Look::Wait;
        };
        let access = THREAD_QUERY_LIMITED_INFORMATION | THREAD_GET_CONTEXT;
        let Some(t) = thread(self.pid, first, access) else {
            return Look::Wait;
        };
        let before = (created_and_used(&t), waits_in(&t));
        let (Some(_), Some(in_call)) = before else {
            return Look::Wait;
        };
        if call.is_none() {
            *call = pipe_call();
        }
        if *call != Some(in_call) {
            return Look::Wait;
        }
        std::thread::sleep(STILL);
        // Opened before the second look, so that it is the same thread.
        let access = THREAD_QUERY_LIMITED_INFORMATION | THREAD_TERMINATE;
        let Some(end) = thread(self.pid, first, access) else {
            return Look::Wait;
        };
        if (created_and_used(&t), waits_in(&t)) != before {
            return Look::Wait;
        }
        Look::Stuck(end)
    }

    fn runs(&self) -> bool {
        let mut t = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut t;
        // SAFETY: four out pointers. The exit time is set when it ended.
        unsafe { GetProcessTimes(raw(&self.process), created, exited, kernel, user) }.is_ok()
            && ticks(t[1]) == 0
    }
}

/// The ids of the threads of process `pid`.
fn threads(pid: u32) -> Option<Vec<u32>> {
    let mut all = Vec::new();
    let mut e = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: a new handle, owned at once, and an entry that says its size.
    unsafe {
        let s = owned(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).ok()?);
        let mut r = Thread32First(raw(&s), &mut e);
        while r.is_ok() {
            if e.th32OwnerProcessID == pid {
                all.push(e.th32ThreadID);
            }
            r = Thread32Next(raw(&s), &mut e);
        }
        (r.err()?.code() == ERROR_NO_MORE_FILES.to_hresult()).then_some(all)
    }
}

/// Thread `id` of process `pid`, with `access`, which includes
/// `THREAD_QUERY_LIMITED_INFORMATION`. `None` when the id is another
/// process's by now: nothing kept the thread from ending since it was listed.
fn thread(pid: u32, id: u32, access: THREAD_ACCESS_RIGHTS) -> Option<OwnedHandle> {
    // SAFETY: a new handle, owned at once, and a query of it.
    unsafe {
        let t = owned(OpenThread(access, false, id).ok()?);
        (GetProcessIdOfThread(raw(&t)) == pid).then_some(t)
    }
}

/// When the thread was made, and how long it ran.
fn created_and_used(t: &OwnedHandle) -> Option<(u64, u64)> {
    let mut f = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut f;
    // SAFETY: four out pointers.
    unsafe { GetThreadTimes(raw(t), created, exited, kernel, user) }.ok()?;
    Some((ticks(f[0]), ticks(f[2]) + ticks(f[3])))
}

/// `THREAD_LAST_SYSCALL_INFORMATION`, of winternl's `ThreadLastSystemCall`.
#[repr(C)]
#[derive(Default)]
struct LastCall {
    first_argument: usize,
    number: u16,
    pad: [u16; 3],
}

const _: () = assert!(size_of::<LastCall>() == 16);

/// The number of the system call a waiting thread is in; `None` when it
/// does not wait in one.
fn waits_in(t: &OwnedHandle) -> Option<u16> {
    const LAST_SYSTEM_CALL: THREADINFOCLASS = THREADINFOCLASS(21);
    let mut c = LastCall::default();
    // SAFETY: a struct of the size given.
    let r = unsafe {
        NtQueryInformationThread(
            raw(t),
            LAST_SYSTEM_CALL,
            (&mut c as *mut LastCall).cast(),
            size_of::<LastCall>() as u32,
            std::ptr::null_mut(),
        )
    };
    r.is_ok().then_some(c.number)
}

/// The number of the system call behind a wait for a pipe
/// (`NtFsControlFile`), which changes with Windows' versions: read from a
/// thread of this process that listens at a pipe of its own.
fn pipe_call() -> Option<u16> {
    pipe_call_after(Duration::ZERO)
}

/// [`pipe_call`] of a thread that waits for something else for `pause`
/// before it listens.
fn pipe_call_after(pause: Duration) -> Option<u16> {
    let (tx, rx) = std::sync::mpsc::channel();
    let name = format!(r"\\.\pipe\LOCAL\andruna-start-{}", std::process::id());
    let listener = std::thread::spawn(move || {
        // SAFETY: a NUL-terminated name; the handle is owned at once.
        unsafe {
            let h = CreateNamedPipeW(
                &HSTRING::from(name),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE,
                1,
                0,
                0,
                0,
                None,
            );
            if h.is_invalid() {
                return;
            }
            let h = owned(h);
            let _ = tx.send(GetCurrentThreadId());
            if !pause.is_zero() {
                std::thread::sleep(pause);
            }
            let _ = ConnectNamedPipe(raw(&h), None);
        }
    });
    let id = rx.recv().ok()?;
    let access = THREAD_QUERY_LIMITED_INFORMATION | THREAD_GET_CONTEXT | THREAD_TERMINATE;
    let t = thread(std::process::id(), id, access)?;
    // Until it is in the call: the number is that of the wait that could be
    // ended, not of one before it.
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(5));
        let number = waits_in(&t);
        // SAFETY: a thread's handle with the right for this.
        if number.is_some() && unsafe { CancelSynchronousIo(raw(&t)) }.is_ok() {
            let _ = listener.join();
            return number;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_is_opened_only_as_one_of_its_own_process() {
        // SAFETY: no pointers.
        let (own, id) = (std::process::id(), unsafe { GetCurrentThreadId() });
        assert!(thread(own, id, THREAD_QUERY_LIMITED_INFORMATION).is_some());
        // As when the id was given to this process's thread meanwhile.
        assert!(thread(own + 4, id, THREAD_QUERY_LIMITED_INFORMATION).is_none());
    }

    #[test]
    fn the_pipe_call_is_not_an_earlier_wait_of_the_listener() {
        let call = pipe_call().expect("the call's number");
        assert_eq!(pipe_call_after(Duration::from_millis(100)), Some(call));
    }
}
