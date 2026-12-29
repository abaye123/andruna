//! Wrappers around the Windows APIs sysd uses. All `unsafe` code of the
//! crate is here.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HWND,
    LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetUserDefaultLocaleName, GetUserPreferredUILanguages,
    LOCALE_IDIGITSUBSTITUTION, LOCALE_IFIRSTDAYOFWEEK, LOCALE_NOUSEROVERRIDE, LOCALE_SNATIVEDIGITS,
    LOCALE_SSHORTTIME, MUI_LANGUAGE_NAME,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_WINDOW, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_RTLREADING, DT_WORDBREAK,
    DrawTextW, EndPaint, HBRUSH, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetSystemTime;
use windows::Win32::System::Threading::{CreateMutexW, SetEvent};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW,
    DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetClientRect, GetMessageW,
    GetWindowThreadProcessId, IDC_ARROW, IsIconic, IsWindowVisible, LoadCursorW, MSG, PostMessageW,
    PostQuitMessage, RegisterClassExW, SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow,
    ShowWindow, ShowWindowAsync, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY,
    WM_ENDSESSION, WM_PAINT, WM_QUERYENDSESSION, WM_SIZE, WNDCLASSEXW, WS_OVERLAPPED,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{BOOL, PCWSTR};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn handle(h: &impl AsRawHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn to_io(e: windows::core::Error) -> io::Error {
    let h = e.code().0 as u32;
    if h & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((h & 0xFFFF) as i32)
    } else {
        io::Error::other(e)
    }
}

/// Starts `cmd` without a console window (`CREATE_NO_WINDOW`). sysd has no
/// console, so a console program it starts would otherwise open a new,
/// visible one, and a user closing it would end the program
/// (`STATUS_CONTROL_C_EXIT`). Redirected standard streams still work.
pub fn no_console_window(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
}

/// The current UTC time as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn utc_timestamp() -> String {
    // SAFETY: no preconditions.
    let t = unsafe { GetSystemTime() };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

/// The user's `%LOCALAPPDATA%` (the known folder, not the environment).
pub fn local_app_data() -> io::Result<PathBuf> {
    // SAFETY: the GUID is a static; the returned string is CoTaskMemAlloc'd,
    // copied, then freed.
    unsafe {
        let p =
            SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None).map_err(to_io)?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as *const c_void));
        Ok(PathBuf::from(s.map_err(io::Error::other)?))
    }
}

/// Stops host processes from inheriting sysd's standard handles (which
/// may be a pipe of whoever started sysd). Hosts get null stdio, but
/// Windows passes every inheritable handle on.
pub fn make_std_handles_private() {
    use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
    let handles = [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ];
    for h in handles {
        if h.is_null() {
            continue;
        }
        // SAFETY: changes a flag of a handle this process holds; an invalid
        // value makes the call fail harmlessly.
        unsafe {
            let _ = SetHandleInformation(HANDLE(h), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
        }
    }
}

/// The size of the primary display in pixels (at least 1 x 1).
pub fn primary_display_size() -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    // SAFETY: no preconditions.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    (w.max(1), h.max(1))
}

/// The user's preferred UI languages (Settings > Time & language >
/// Language), in order, as Windows' tags (`he`, `en-US`). Empty when
/// Windows cannot tell.
pub fn preferred_ui_languages() -> Vec<String> {
    let mut count = 0u32;
    let mut len = 0u32;
    // SAFETY: a null buffer asks for the size, written to `len`.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len) }
        .is_err()
        || len == 0
    {
        return Vec::new();
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` holds `len` characters, as `len` says.
    if unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            Some(windows::core::PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    }
    .is_err()
    {
        return Vec::new();
    }
    buf.truncate(len as usize);
    buf.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// The user's locale (Settings > Region's format), as `he-IL`; empty when
/// Windows cannot tell.
pub fn user_locale_name() -> String {
    let mut buf = [0u16; 85];
    // SAFETY: the slice is the buffer and its length.
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if n <= 1 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize - 1])
}

/// A value of the user's regional format (Settings > Region), or with
/// `chosen` false what the format has before the user changed it; empty
/// when Windows cannot tell.
pub fn regional(what: Regional, chosen: bool) -> String {
    let kind = match what {
        Regional::ShortTime => LOCALE_SSHORTTIME,
        Regional::FirstDay => LOCALE_IFIRSTDAYOFWEEK,
        Regional::DigitUse => LOCALE_IDIGITSUBSTITUTION,
        Regional::Digits => LOCALE_SNATIVEDIGITS,
    };
    let kind = if chosen {
        kind
    } else {
        kind | LOCALE_NOUSEROVERRIDE
    };
    let mut buf = [0u16; 81];
    // SAFETY: a null name is the user's locale; the slice is the buffer
    // and its length.
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), kind, Some(&mut buf)) };
    if n <= 1 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize - 1])
}

/// What [`regional`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Regional {
    /// The short time's pattern (`HH:mm`, `h:mm tt`).
    ShortTime,
    /// The first day of the week, from 0, Monday.
    FirstDay,
    /// Whether numbers have the format's own digits: 0 by the text around
    /// them, 1 never, 2 always.
    DigitUse,
    /// The format's own digits, from zero.
    Digits,
}

/// Creates the named mutex. `Ok(None)` when it already exists, that is,
/// another instance holds the name. The mutex is not acquired; existence
/// alone marks the instance, and the handle keeps it alive.
pub fn create_single_instance_mutex(name: &str) -> io::Result<Option<OwnedHandle>> {
    let w = wide(name);
    // SAFETY: `w` is NUL-terminated; the handle is owned right after and
    // GetLastError is read before any other call.
    unsafe {
        let h = CreateMutexW(None, false, PCWSTR(w.as_ptr())).map_err(to_io)?;
        let existed = GetLastError() == ERROR_ALREADY_EXISTS;
        let h = OwnedHandle::from_raw_handle(h.0);
        Ok(if existed { None } else { Some(h) })
    }
}

/// Signals and closes an event handle inherited from the launcher, whose
/// value was passed on the command line.
pub fn signal_inherited_event(value: usize) -> io::Result<()> {
    let h = HANDLE(value as *mut c_void);
    // SAFETY: the value names an inherited event handle owned by this
    // process; a wrong value makes SetEvent fail, and closing an unrelated
    // handle cannot happen because SetEvent succeeded only on an event.
    unsafe {
        SetEvent(h).map_err(to_io)?;
        let _ = CloseHandle(h);
    }
    Ok(())
}

/// A crash of this process ends it at once: Windows shows nothing about it
/// and keeps no dump, which would have what the process worked on.
pub fn end_quietly_on_a_crash() {
    use windows::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
    };
    // SAFETY: a plain call.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
}

/// A job object that kills its processes when sysd's handle closes, so app
/// processes never outlive sysd.
pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: an unnamed job; the handle is owned right after, and the
        // info struct is a valid, fully initialized value.
        unsafe {
            let h = CreateJobObjectW(None, PCWSTR::null()).map_err(to_io)?;
            let job = OwnedHandle::from_raw_handle(h.0);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle(&job),
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of_val(&info) as u32,
            )
            .map_err(to_io)?;
            Ok(Self(job))
        }
    }

    /// The job handle, for creating a process inside the job.
    pub fn handle(&self) -> std::os::windows::io::BorrowedHandle<'_> {
        use std::os::windows::io::AsHandle;
        self.0.as_handle()
    }

    /// Puts a running child process into the job, so it ends when the job's
    /// last handle closes (when sysd exits, however it exits).
    pub fn assign(&self, child: &std::process::Child) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle as _;
        // SAFETY: both handles are valid for the call: the job is owned by
        // `self`, the process handle by `child`.
        unsafe {
            windows::Win32::System::JobObjects::AssignProcessToJobObject(
                handle(&self.0),
                HANDLE(child.as_raw_handle()),
            )
            .map_err(to_io)
        }
    }

    pub fn terminate(&self, code: u32) {
        // SAFETY: the job handle is valid.
        unsafe {
            let _ = TerminateJobObject(handle(&self.0), code);
        }
    }

    /// A kill-on-close job whose processes together may commit at most
    /// `bytes` of memory (`JOB_OBJECT_LIMIT_JOB_MEMORY`): Windows refuses
    /// a commit past it, as it refuses one past the commit limit, so a
    /// runaway process fails instead of growing the page file.
    pub fn with_memory_limit(bytes: u64) -> io::Result<Self> {
        use windows::Win32::System::JobObjects::JOB_OBJECT_LIMIT_JOB_MEMORY;
        // SAFETY: an unnamed job; the handle is owned right after, and the
        // info struct is a valid, fully initialized value.
        unsafe {
            let h = CreateJobObjectW(None, PCWSTR::null()).map_err(to_io)?;
            let job = OwnedHandle::from_raw_handle(h.0);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit = usize::try_from(bytes).unwrap_or(usize::MAX);
            SetInformationJobObject(
                handle(&job),
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of_val(&info) as u32,
            )
            .map_err(to_io)?;
            Ok(Self(job))
        }
    }

    /// The most memory the job's processes committed together so far
    /// (`PeakJobMemoryUsed`); `None` when Windows does not answer.
    pub fn peak_memory(&self) -> Option<u64> {
        use windows::Win32::System::JobObjects::QueryInformationJobObject;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the job handle is valid; `info` is a writable structure
        // of the size passed.
        unsafe {
            QueryInformationJobObject(
                Some(handle(&self.0)),
                JobObjectExtendedLimitInformation,
                &mut info as *mut _ as *mut c_void,
                std::mem::size_of_val(&info) as u32,
                None,
            )
        }
        .ok()?;
        Some(info.PeakJobMemoryUsed as u64)
    }
}

/// Free bytes on the volume of `path` that the current user may use
/// (`GetDiskFreeSpaceExW`, which honors quotas). `path` need not exist:
/// its nearest existing ancestor is asked.
pub fn disk_free(path: &std::path::Path) -> io::Result<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let existing = path
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no existing ancestor"))?;
    let w: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt as _;
        existing.as_os_str().encode_wide().chain(Some(0)).collect()
    };
    let mut free = 0u64;
    // SAFETY: `w` is NUL-terminated and outlives the call; `free` is a
    // valid out location; the other outputs are not asked for.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free as *mut u64), None, None) }
        .map_err(to_io)?;
    Ok(free)
}

/// The PC's memory as Windows accounts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryStatus {
    pub total_phys: u64,
    pub avail_phys: u64,
    /// What can still be committed before the commit limit (physical
    /// memory and page file, as the page file is now).
    pub avail_commit: u64,
}

/// [`MemoryStatus`] now (`GlobalMemoryStatusEx`).
pub fn memory_status() -> Option<MemoryStatus> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is a valid, writable structure with its length set.
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    Some(MemoryStatus {
        total_phys: m.ullTotalPhys,
        avail_phys: m.ullAvailPhys,
        avail_commit: m.ullAvailPageFile,
    })
}

/// Whether a named mutex exists in this session.
pub fn mutex_exists(name: &str) -> bool {
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let w = wide(name);
    // SAFETY: `w` is a NUL-terminated UTF-16 string that outlives the call;
    // the returned handle is owned and closed right away.
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(w.as_ptr())) {
            Ok(h) => {
                drop(OwnedHandle::from_raw_handle(h.0));
                true
            }
            Err(_) => false,
        }
    }
}

/// The foreground window and the process that owns it.
pub fn foreground_window() -> Option<(isize, u32)> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    // SAFETY: no arguments; a null window means none.
    let h = unsafe { GetForegroundWindow() };
    if h.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: `h` is a window handle; a stale one yields 0.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    Some((h.0 as isize, pid))
}

/// How long ago the user last used the keyboard, the mouse or touch in
/// this session.
pub fn since_user_input() -> std::time::Duration {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut i = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: a valid out structure with its size set.
    if !unsafe { GetLastInputInfo(&mut i) }.as_bool() {
        return std::time::Duration::MAX;
    }
    // SAFETY: no arguments. Both count milliseconds since the start and
    // wrap together.
    let now = unsafe { GetTickCount() };
    std::time::Duration::from_millis(now.wrapping_sub(i.dwTime).into())
}

/// The foreground window, or the window that owns it when it is a dialog
/// (through every owner); `None` when there is none.
pub fn foreground_root_owner() -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor, GetForegroundWindow};
    // SAFETY: no pointers; a window destroyed in between yields null.
    let h = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOTOWNER) };
    (!h.is_invalid()).then_some(h.0 as isize)
}

/// Whether the foreground window is the manager's list under a sign-in
/// field (ADR 0208), which the manager marks (ui/src/Andruna.Manager/
/// NativeWindow.cs): the app it stands over is still the one the user is in.
pub fn sign_in_list_in_front() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetPropW};
    // SAFETY: no pointers but the constant name; a null or destroyed window
    // has no properties.
    !unsafe {
        GetPropW(
            GetForegroundWindow(),
            windows::core::w!("Andruna.SignInList"),
        )
    }
    .is_invalid()
}

/// The process that owns window `hwnd`; `None` when `hwnd` is not a
/// window (never was, or is gone). Any value is accepted: the handle may
/// come from an untrusted process (ADR 0172).
pub fn window_process(hwnd: isize) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    if hwnd == 0 {
        return None;
    }
    let h = HWND(hwnd as *mut c_void);
    // SAFETY: no pointers; any value is accepted and checked by Windows.
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: as above; `pid` is a valid out pointer. A window destroyed
    // in between yields thread 0.
    let thread = unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    (thread != 0 && pid != 0).then_some(pid)
}

/// Lets windows of a lower integrity level (an app's window in its
/// AppContainer) send or post message `msg` to `hwnd`, a window of this
/// process (`ChangeWindowMessageFilterEx` with `MSGFLT_ALLOW`).
pub fn allow_message_from_lower(hwnd: isize, msg: u32) -> io::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, MSGFLT_ALLOW};
    // SAFETY: no pointers but the optional change structure, not passed;
    // Windows refuses a window of another process.
    unsafe { ChangeWindowMessageFilterEx(HWND(hwnd as *mut c_void), msg, MSGFLT_ALLOW, None) }
        .map_err(to_io)
}

/// A window of the calling thread, for tests of window checks; destroyed
/// when dropped.
#[cfg(test)]
pub struct TestWindow(pub isize);

#[cfg(test)]
impl TestWindow {
    pub fn new() -> io::Result<Self> {
        let class = wide("STATIC");
        // SAFETY: a built-in class; the strings outlive the call.
        let h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(class.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .map_err(to_io)?;
        Ok(Self(h.0 as isize))
    }
}

#[cfg(test)]
impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: a window this thread created.
        let _ = unsafe { DestroyWindow(HWND(self.0 as *mut c_void)) };
    }
}

/// The desktop window: a window of another process (tests).
#[cfg(test)]
pub fn desktop_window() -> isize {
    use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;
    // SAFETY: no arguments.
    unsafe { GetDesktopWindow() }.0 as isize
}

/// Whether process `pid` still runs. A process this one may not open is
/// taken as running.
pub fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: no memory preconditions; the handle is owned at once.
    let h = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        // SAFETY: a fresh process handle owned by nothing else.
        Ok(h) => unsafe { OwnedHandle::from_raw_handle(h.0) },
        Err(e) => return e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
    };
    // SAFETY: a valid process handle.
    let r =
        unsafe { WaitForSingleObject(windows::Win32::Foundation::HANDLE(h.as_raw_handle()), 0) };
    r == WAIT_TIMEOUT
}

/// Windows' low memory notification.
pub struct LowMemorySignal(OwnedHandle);

impl LowMemorySignal {
    pub fn new() -> io::Result<Self> {
        use windows::Win32::System::Memory::{
            CreateMemoryResourceNotification, LowMemoryResourceNotification,
        };
        // SAFETY: no memory preconditions; the returned handle is ours.
        unsafe {
            let h =
                CreateMemoryResourceNotification(LowMemoryResourceNotification).map_err(to_io)?;
            Ok(Self(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    /// Whether memory is low, waiting up to `timeout` for it to be.
    pub fn wait(&self, timeout: std::time::Duration) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: the handle is live for as long as `self`.
        unsafe { WaitForSingleObject(handle(&self.0), timeout.as_millis() as u32) == WAIT_OBJECT_0 }
    }
}

/// The PC's physical memory in bytes: all of it, and what is available.
pub fn physical_memory() -> Option<(u64, u64)> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is a valid, writable structure with its length set.
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    Some((m.ullTotalPhys, m.ullAvailPhys))
}

/// Puts a process into Windows' efficiency mode (efficient cores and
/// clocks, behind every other process), or takes it out. It goes on
/// running: nothing is suspended.
pub fn set_efficiency_mode(
    process: std::os::windows::io::BorrowedHandle<'_>,
    on: bool,
) -> io::Result<()> {
    use windows::Win32::System::Threading::{
        IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetPriorityClass, SetProcessInformation,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        // Off leaves the choice to Windows, as for any process.
        ControlMask: if on {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
        StateMask: if on {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    // SAFETY: the handle is live for the calls; `state` is a valid
    // structure of the size given.
    unsafe {
        SetPriorityClass(
            handle(&process),
            if on {
                IDLE_PRIORITY_CLASS
            } else {
                NORMAL_PRIORITY_CLASS
            },
        )
        .map_err(to_io)?;
        SetProcessInformation(
            handle(&process),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
        .map_err(to_io)
    }
}

/// Lets process `pid` take the foreground, if this process may.
pub fn allow_foreground(pid: u32) {
    // SAFETY: no memory preconditions.
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
    }
}

struct FindWindow {
    pid: u32,
    found: HWND,
}

unsafe extern "system" fn find_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the `FindWindow` passed by `focus_process_window`,
    // alive for the whole EnumWindows call.
    let fw = unsafe { &mut *(lparam.0 as *mut FindWindow) };
    let mut pid = 0;
    // SAFETY: `hwnd` comes from EnumWindows; `pid` is a valid out pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    // SAFETY: as above.
    if pid == fw.pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
        fw.found = hwnd;
        return false.into();
    }
    true.into()
}

/// Whether `hwnd` is minimized (false for a window that is gone).
pub fn is_minimized(hwnd: isize) -> bool {
    // SAFETY: a query; a stale window handle makes it answer false.
    unsafe { IsIconic(HWND(hwnd as *mut c_void)) }.as_bool()
}

/// Restores and brings forward the first visible top-level window of
/// process `pid`. False when it has none.
pub fn focus_process_window(pid: u32) -> bool {
    let mut fw = FindWindow {
        pid,
        found: HWND::default(),
    };
    // SAFETY: the callback only reads `fw` through the LPARAM while
    // EnumWindows runs; `fw` outlives the call. EnumWindows reports an
    // error when the callback stops early, which is expected.
    unsafe {
        let _ = EnumWindows(Some(find_window_proc), LPARAM(&mut fw as *mut _ as isize));
    }
    if fw.found.is_invalid() {
        return false;
    }
    // SAFETY: `found` is a window handle; a stale one makes these fail
    // harmlessly.
    unsafe {
        if IsIconic(fw.found).as_bool() {
            let _ = ShowWindow(fw.found, SW_RESTORE);
        }
        let _ = SetForegroundWindow(fw.found);
    }
    true
}

/// Minimizes a window of any process as its minimize button does, without
/// waiting for its thread. False when the window is gone.
pub fn minimize_window(hwnd: isize) -> bool {
    // SAFETY: a window handle; a stale one makes the call fail.
    unsafe { ShowWindowAsync(HWND(hwnd as *mut c_void), SW_MINIMIZE).as_bool() }
}

/// Hides a window of any process, without waiting for its thread.
pub fn hide_window(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    // SAFETY: a window handle; a stale one makes the call fail.
    let _ = unsafe { ShowWindowAsync(HWND(hwnd as *mut c_void), SW_HIDE) };
}

/// A window handle that can cross threads; only used to post messages.
#[derive(Clone, Copy, Debug)]
pub struct WindowRef(isize);

impl WindowRef {
    /// Asks the window to close; its thread then leaves the message loop.
    pub fn post_close(self) {
        // SAFETY: PostMessage to a destroyed window fails harmlessly.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.0 as *mut c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

unsafe extern "system" fn control_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                // The session ends after this returns; app processes end
                // with the job when the process exits.
                crate::info!("end_session");
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: `hwnd` is this window, on its own thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling with the arguments Windows passed.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn register_class(
    name: &[u16],
    proc_: windows::Win32::UI::WindowsAndMessaging::WNDPROC,
) -> io::Result<()> {
    // SAFETY: `name` is NUL-terminated and static for the process (callers
    // pass leaked or long-lived buffers); the struct is fully initialized.
    unsafe {
        let hinstance = GetModuleHandleW(PCWSTR::null()).map_err(to_io)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: proc_,
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut c_void),
            lpszClassName: PCWSTR(name.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Creates sysd's hidden control window. It is a top-level window that is
/// never shown, not a message-only window, because only top-level windows
/// receive `WM_QUERYENDSESSION` and `WM_ENDSESSION` at logoff. Must be
/// called on the thread that then runs [`run_message_loop`].
pub fn create_control_window() -> io::Result<WindowRef> {
    let class = wide("Andruna.sysd.Control");
    register_class(&class, Some(control_wnd_proc))?;
    let title = wide("Andruna system server");
    // SAFETY: the class was registered above; the buffers live through the
    // call.
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
        .map_err(to_io)?;
        Ok(WindowRef(hwnd.0 as isize))
    }
}

/// A top-level window that is never shown, with a thread of its own that
/// runs its messages: what Windows asks of a process for features tied to
/// a window. Destroyed when dropped.
pub struct HiddenWindow {
    hwnd: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HiddenWindow {
    pub fn new(class: &str, title: &str) -> io::Result<Self> {
        let (class, title) = (wide(class), wide(title));
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("hidden-window".into())
            .spawn(move || {
                let registered = match register_class(&class, Some(hidden_wnd_proc)) {
                    // Registered by an earlier window, with this procedure.
                    Err(e) if e.raw_os_error() == Some(ERROR_CLASS_ALREADY_EXISTS.0 as i32) => {
                        Ok(())
                    }
                    r => r,
                };
                let made = registered.and_then(|()| {
                    // SAFETY: the class was registered above; the buffers
                    // live through the call.
                    unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(class.as_ptr()),
                            PCWSTR(title.as_ptr()),
                            WS_OVERLAPPED,
                            0,
                            0,
                            0,
                            0,
                            None,
                            None,
                            None,
                            None,
                        )
                    }
                    .map(|h| h.0 as isize)
                    .map_err(to_io)
                });
                let ok = made.is_ok();
                if tx.send(made).is_ok() && ok {
                    run_message_loop();
                }
            })?;
        let hwnd = rx
            .recv()
            .map_err(|_| io::Error::other("the window's thread ended"))??;
        Ok(Self {
            hwnd,
            thread: Some(thread),
        })
    }

    pub fn handle(&self) -> isize {
        self.hwnd
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: closing a window of this process by its handle; its
        // thread destroys it and ends.
        let sent = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
        if sent.is_ok()
            && let Some(t) = self.thread.take()
        {
            let _ = t.join();
        }
    }
}

unsafe extern "system" fn hidden_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_DESTROY {
        // SAFETY: no preconditions.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    // SAFETY: default handling with the arguments Windows passed.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Runs the thread's message loop until `WM_QUIT`.
pub fn run_message_loop() {
    let mut msg = MSG::default();
    // SAFETY: `msg` is a valid out pointer; GetMessage returns 0 on WM_QUIT
    // and -1 on error, both end the loop.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct HostText {
    text: Vec<u16>,
    rtl: bool,
}

static HOST_TEXT: OnceLock<HostText> = OnceLock::new();

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: painting `hwnd` on its own thread with a valid struct;
            // the text is copied into a local buffer for DrawText.
            unsafe {
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                rc.left += 24;
                rc.top += 24;
                rc.right -= 24;
                if let Some(t) = HOST_TEXT.get() {
                    let mut buf = t.text.clone();
                    let mut fmt = DT_WORDBREAK | DT_NOPREFIX;
                    fmt |= if t.rtl {
                        DT_RIGHT | DT_RTLREADING
                    } else {
                        DT_LEFT
                    };
                    DrawTextW(hdc, &mut buf, &mut rc, fmt);
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            // SAFETY: repaint the whole client area of this window.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling with the arguments Windows passed.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Shows the placeholder host's window with `text`. Call once, then run
/// [`run_message_loop`]; closing the window ends the loop.
pub fn show_host_window(title: &str, text: &str, rtl: bool) -> io::Result<()> {
    let _ = HOST_TEXT.set(HostText {
        text: text.encode_utf16().collect(),
        rtl,
    });
    let class = wide("Andruna.Host.Placeholder");
    register_class(&class, Some(host_wnd_proc))?;
    let title = wide(title);
    let ex = WINDOW_EX_STYLE(0);
    // SAFETY: the class was registered above; the buffers live through the
    // call.
    unsafe {
        let hwnd = CreateWindowExW(
            ex,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            640,
            360,
            None,
            None,
            None,
            None,
        )
        .map_err(to_io)?;
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

/// Whether this Windows session is locked (the lock screen is up). `false`
/// when Windows does not say.
pub fn session_locked() -> bool {
    use windows::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW,
        WTSQuerySessionInformationW, WTSSessionInfoEx,
    };
    let mut buf = windows::core::PWSTR::null();
    let mut len = 0u32;
    // SAFETY: out-pointers to live locals; the buffer Windows allocates is
    // read only when it is at least a WTSINFOEXW long and freed with
    // WTSFreeMemory.
    unsafe {
        if WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut len,
        )
        .is_err()
            || buf.is_null()
        {
            return false;
        }
        let locked = len as usize >= std::mem::size_of::<WTSINFOEXW>() && {
            let info = &*(buf.0 as *const WTSINFOEXW);
            info.Level == 1
                && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK
        };
        WTSFreeMemory(buf.0.cast());
        locked
    }
}

/// The primary monitor: size in physical pixels, effective DPI and refresh
/// rate in Hz (for the system server's display, ADR 0051).
pub fn primary_display() -> io::Result<(u32, u32, u32, u32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, MONITOR_DEFAULTTOPRIMARY,
        MonitorFromPoint,
    };
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
        SetThreadDpiAwarenessContext,
    };
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `mode` is a DEVMODEW with its size set; a null device name
    // means the display of the calling thread's desktop (the primary).
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode) };
    if !ok.as_bool() {
        return Err(io::Error::last_os_error());
    }
    let (mut dx, mut dy) = (96u32, 96u32);
    // SAFETY: MonitorFromPoint takes a value and returns a handle that
    // needs no release; GetDpiForMonitor writes the two integers. The
    // thread is per-monitor DPI aware for the call (sysd's manifest is
    // not), else Windows reports 96 for every monitor; the previous
    // awareness is restored.
    let r = unsafe {
        let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let r = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        if !old.is_invalid() {
            SetThreadDpiAwarenessContext(old);
        }
        r
    };
    if r.is_err() {
        dx = 96;
    }
    let hz = if mode.dmDisplayFrequency > 1 {
        mode.dmDisplayFrequency
    } else {
        60
    };
    Ok((mode.dmPelsWidth, mode.dmPelsHeight, dx, hz))
}

/// The PC's traffic since its network adapters started, for the system
/// server's `netstats` service (ADR 0155): received bytes, received
/// packets, sent bytes and sent packets, summed over the hardware
/// interfaces of `GetIfTable2` (the loopback interface, tunnels and the
/// filter layers that repeat an adapter's counters are left out). None
/// when Windows does not answer.
pub fn network_totals() -> Option<[u64; 4]> {
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
    let mut table: *mut MIB_IF_TABLE2 = core::ptr::null_mut();
    // SAFETY: `table` is a valid out pointer; the table is freed below.
    if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
        return None;
    }
    // SAFETY: GetIfTable2 returned a table of NumEntries rows.
    let rows = unsafe {
        core::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
    };
    let mut t = [0u64; 4];
    for r in rows {
        // InterfaceAndOperStatusFlags: bit 0 is HardwareInterface, bit 1
        // FilterInterface.
        let flags = r.InterfaceAndOperStatusFlags._bitfield;
        if flags & 1 == 0 || flags & 2 != 0 {
            continue;
        }
        t[0] += r.InOctets;
        t[1] += r.InUcastPkts + r.InNUcastPkts;
        t[2] += r.OutOctets;
        t[3] += r.OutUcastPkts + r.OutNUcastPkts;
    }
    // SAFETY: the table GetIfTable2 allocated, freed once.
    unsafe { FreeMibTable(table as *const c_void) };
    Some(t)
}

/// One string Windows associates with the URI scheme `scheme`
/// (`AssocQueryStringW` with `ASSOCF_IS_PROTOCOL`) or the kind of file
/// (`.ics`), or None when Windows has none.
fn protocol_string(scheme: &str, what: windows::Win32::UI::Shell::ASSOCSTR) -> Option<String> {
    use windows::Win32::UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCF_NOTRUNCATE, AssocQueryStringW};
    let name = wide(scheme);
    let mut buf = vec![0u16; 2048];
    let mut len = buf.len() as u32;
    let kind = if scheme.starts_with('.') {
        ASSOCF_NOTRUNCATE
    } else {
        ASSOCF_IS_PROTOCOL | ASSOCF_NOTRUNCATE
    };
    // SAFETY: `name` is NUL-terminated and outlives the call; `buf` holds
    // `len` UTF-16 units, which the call does not write past
    // (ASSOCF_NOTRUNCATE fails instead of truncating).
    let hr = unsafe {
        AssocQueryStringW(
            kind,
            what,
            PCWSTR(name.as_ptr()),
            PCWSTR::null(),
            Some(windows::core::PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if hr.is_err() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]);
    (!s.is_empty()).then_some(s)
}

/// What Windows would start for a URI of a scheme (ADR 0160).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProtocolHandler {
    /// The handler's ProgID (`ChromeHTML`, `AppX...`); `Undecided` when
    /// Windows would ask the user to pick an app.
    pub prog_id: String,
    /// The program a classic handler runs (`chrome.exe`), empty for a
    /// packaged app's handler.
    pub executable: String,
    /// The packaged app's ID, empty for a classic handler.
    pub app_id: String,
    /// The name Windows shows for it (`Google Chrome`, `Outlook`).
    pub name: String,
}

/// The handler Windows registered for `scheme`, or for a kind of file by
/// its extension (`.ics`), or None.
pub fn protocol_handler(scheme: &str) -> Option<ProtocolHandler> {
    use windows::Win32::UI::Shell::{
        ASSOCSTR_APPID, ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME, ASSOCSTR_PROGID,
    };
    let prog_id = protocol_string(scheme, ASSOCSTR_PROGID)?;
    Some(ProtocolHandler {
        executable: protocol_string(scheme, ASSOCSTR_EXECUTABLE).unwrap_or_default(),
        app_id: protocol_string(scheme, ASSOCSTR_APPID).unwrap_or_default(),
        name: protocol_string(scheme, ASSOCSTR_FRIENDLYAPPNAME).unwrap_or_default(),
        prog_id,
    })
}

/// Opens `uri` with Windows' handler of its scheme (`ShellExecuteExW`,
/// verb `open`). The caller checked the URI (ADR 0160): it is never a
/// file path, except of a file sysd wrote itself ([`crate::calendar`]).
pub fn shell_open_uri(uri: &str) -> io::Result<()> {
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    let verb = wide("open");
    let file = wide(uri);
    // SAFETY: initializes COM on this thread for the shell's delegate
    // execution (packaged handlers); balanced below when it succeeded.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is a valid SHELLEXECUTEINFOW whose strings are
    // NUL-terminated and outlive the call (SEE_MASK_NOASYNC: the call
    // finishes before it returns).
    let r = unsafe { ShellExecuteExW(&mut info) }.map_err(to_io);
    if com.is_ok() {
        // SAFETY: pairs the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    r
}

/// Encrypts `plain` with DPAPI for the current Windows user (ADR 0181):
/// only this user, on this PC, can decrypt it ([`dpapi_unprotect`]).
/// `entropy` binds the blob to its use; Windows never shows a prompt.
pub fn dpapi_protect(plain: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let extra = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input blobs point to the borrowed slices, which outlive
    // the call and are only read; `out` receives a LocalAlloc buffer,
    // copied and freed by `take_blob`.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&extra),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .map_err(to_io)?;
        Ok(take_blob(out, false))
    }
}

/// Decrypts a blob of [`dpapi_protect`] made with the same `entropy` by
/// the same Windows user.
pub fn dpapi_unprotect(blob: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: blob.len() as u32,
        pbData: blob.as_ptr() as *mut u8,
    };
    let extra = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as in `dpapi_protect`; the plain text is zeroed before its
    // buffer is freed.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&extra),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .map_err(to_io)?;
        Ok(take_blob(out, true))
    }
}

/// Copies a blob DPAPI allocated and frees it (zeroed first when `wipe`).
///
/// # Safety
/// `b` must be a blob DPAPI returned, not freed yet.
unsafe fn take_blob(
    b: windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB,
    wipe: bool,
) -> Vec<u8> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    if b.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: DPAPI returned `cbData` bytes at `pbData`, owned by us until
    // LocalFree.
    unsafe {
        let v = std::slice::from_raw_parts(b.pbData, b.cbData as usize).to_vec();
        if wipe {
            std::ptr::write_bytes(b.pbData, 0, b.cbData as usize);
        }
        LocalFree(Some(HLOCAL(b.pbData as *mut c_void)));
        v
    }
}

/// A process of this user, open so it can be ended (see
/// [`processes_of_user_in`]).
pub struct OwnProcess {
    pub pid: u32,
    pub image: PathBuf,
    handle: OwnedHandle,
}

impl OwnProcess {
    pub(crate) fn process(&self) -> std::os::windows::io::BorrowedHandle<'_> {
        std::os::windows::io::AsHandle::as_handle(&self.handle)
    }

    /// Ends the process and waits up to `ms` for it to be gone; whether it
    /// is.
    pub fn terminate(&self, ms: u32) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};
        let h = HANDLE(self.handle.as_raw_handle());
        // SAFETY: a process handle this value owns, opened with
        // PROCESS_TERMINATE and SYNCHRONIZE. A process that ended meanwhile
        // makes TerminateProcess fail and the wait succeed.
        unsafe {
            let _ = TerminateProcess(h, 1);
            WaitForSingleObject(h, ms) == WAIT_OBJECT_0
        }
    }
}

/// The user SID of the process behind `process` (open with
/// PROCESS_QUERY_LIMITED_INFORMATION), as bytes.
fn process_user(process: HANDLE) -> io::Result<Vec<u8>> {
    use windows::Win32::Security::{
        GetLengthSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows::Win32::System::Threading::OpenProcessToken;
    let mut token = HANDLE::default();
    // SAFETY: `process` is a valid handle; the token handle is owned right
    // after.
    let token = unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token).map_err(to_io)?;
        OwnedHandle::from_raw_handle(token.0)
    };
    // u64 elements keep TOKEN_USER aligned; 256 bytes hold it and any SID.
    let mut buf = vec![0u64; 32];
    let mut n = 0u32;
    // SAFETY: the token is open with TOKEN_QUERY; the buffer is aligned and
    // its size is passed; the SID pointer points into the buffer and the
    // SID is copied out before the buffer drops.
    unsafe {
        GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut n,
        )
        .map_err(to_io)?;
        let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
        let len = GetLengthSid(sid) as usize;
        Ok(std::slice::from_raw_parts(sid.0 as *const u8, len).to_vec())
    }
}

/// The ids of all processes.
fn process_ids() -> io::Result<Vec<u32>> {
    use windows::Win32::System::ProcessStatus::EnumProcesses;
    let mut pids = vec![0u32; 4096];
    loop {
        let mut used = 0u32;
        // SAFETY: `pids` has room for `pids.len()` ids; `used` receives the
        // bytes written.
        unsafe {
            EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut used).map_err(to_io)?;
        }
        let n = used as usize / 4;
        if n < pids.len() {
            pids.truncate(n);
            return Ok(pids);
        }
        // The list may have been cut: ask again with more room.
        pids = vec![0u32; pids.len() * 2];
    }
}

/// The processes that run in the AppContainer `sid`, each open so it can be
/// ended: an app's own and WebView2's. An error when one of them cannot be
/// opened. A process that this user cannot even look at is in no container
/// of Andruna, which run as this user.
pub fn processes_in_container(sid: &crate::appcontainer::Sid) -> io::Result<Vec<OwnProcess>> {
    let mut out = Vec::new();
    let at_first = |pid| crate::appcontainer::pid_sid(pid).ok().flatten();
    for pid in process_ids()? {
        if pid == 0 || at_first(pid).as_ref() != Some(sid) {
            continue;
        }
        match open_in_container(pid, sid) {
            Ok(p) => out.extend(p),
            // It ended meanwhile.
            Err(_) if at_first(pid).as_ref() != Some(sid) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// The process `pid`, open so it can be ended, when it runs in the
/// AppContainer `sid`. Asked of the open process: before that, `pid` can
/// become another program's.
fn open_in_container(pid: u32, sid: &crate::appcontainer::Sid) -> io::Result<Option<OwnProcess>> {
    let p = open_process(pid)?;
    let its = crate::appcontainer::process_sid(p.process()).map_err(io::Error::other)?;
    Ok((its.as_ref() == Some(sid)).then_some(p))
}

/// The process `pid`, open so it can be ended; its image is empty when
/// Windows does not tell it.
pub(crate) fn open_process(pid: u32) -> io::Result<OwnProcess> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;
    // SAFETY: no memory preconditions; the handle is fresh and owned at
    // once.
    let handle = unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
        .map_err(to_io)?;
        OwnedHandle::from_raw_handle(h.0)
    };
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` characters; the call writes the path and
    // its length. A failure leaves the name empty.
    let named = unsafe {
        QueryFullProcessImageNameW(
            HANDLE(handle.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    let len = if named.is_ok() { len as usize } else { 0 };
    Ok(OwnProcess {
        pid,
        image: PathBuf::from(String::from_utf16_lossy(&buf[..len])),
        handle,
    })
}

/// The processes of this user, other than this one, whose executable is
/// inside `dir` (compared without regard to case), each open so it can be
/// ended. Processes of other users, and those this user may not open, are
/// not listed.
pub fn processes_of_user_in(dir: &std::path::Path) -> io::Result<Vec<OwnProcess>> {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;
    let prefix = {
        let mut s = dir.to_string_lossy().trim_end_matches('\\').to_lowercase();
        s.push('\\');
        s
    };
    // SAFETY: the pseudo handle of this process needs no closing.
    let me = process_user(unsafe { GetCurrentProcess() })?;
    // SAFETY: no preconditions.
    let own_pid = unsafe { GetCurrentProcessId() };
    let pids = process_ids()?;
    let mut out = Vec::new();
    let mut buf = vec![0u16; 32768];
    for pid in pids {
        if pid == 0 || pid == own_pid {
            continue;
        }
        // SAFETY: no memory preconditions; the handle is owned at once.
        let handle = match unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
        } {
            // SAFETY: a fresh process handle owned by nothing else.
            Ok(h) => unsafe { OwnedHandle::from_raw_handle(h.0) },
            Err(_) => continue,
        };
        let h = HANDLE(handle.as_raw_handle());
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` characters; the call writes the path
        // and its length.
        if unsafe {
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
        }
        .is_err()
        {
            continue;
        }
        let image = String::from_utf16_lossy(&buf[..len as usize]);
        if !image.to_lowercase().starts_with(&prefix) {
            continue;
        }
        if process_user(h).ok().as_ref() != Some(&me) {
            continue;
        }
        out.push(OwnProcess {
            pid,
            image: PathBuf::from(image),
            handle,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    /// A process whose id was an app's a moment ago is not the app's.
    #[test]
    fn a_process_outside_the_container_is_not_opened_for_it() {
        use crate::appcontainer::{Salt, sandbox};
        let salt = Salt::generate().unwrap();
        let sid = sandbox("org.example.reused", &salt).unwrap().sid;
        let own = std::process::id();
        assert!(super::open_process(own).is_ok());
        assert!(super::open_in_container(own, &sid).unwrap().is_none());
    }

    #[test]
    fn dpapi_round_trips_and_needs_the_same_entropy() {
        let plain = b"made-up master token, not a real one";
        let blob = super::dpapi_protect(plain, b"a").unwrap();
        assert!(!blob.windows(plain.len()).any(|w| w == plain));
        assert_eq!(super::dpapi_unprotect(&blob, b"a").unwrap(), plain);
        assert!(super::dpapi_unprotect(&blob, b"b").is_err());
        let mut damaged = blob.clone();
        let last = damaged.len() - 1;
        damaged[last] ^= 0x55;
        assert!(super::dpapi_unprotect(&damaged, b"a").is_err());
    }

    #[test]
    fn network_totals_count_up() {
        // Every Windows PC has the table; the counters never go back.
        let a = super::network_totals().expect("GetIfTable2 answers");
        let b = super::network_totals().expect("GetIfTable2 answers");
        for i in 0..4 {
            assert!(b[i] >= a[i], "counter {i}: {} then {}", a[i], b[i]);
        }
        // Bytes come with packets.
        assert!(a[0] == 0 || a[1] > 0);
        assert!(a[2] == 0 || a[3] > 0);
    }
}
