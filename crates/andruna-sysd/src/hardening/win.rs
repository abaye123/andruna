//! The Windows calls of [`super`]: job objects with UI limits, facts about
//! other processes' windows, the window event hook, and the location
//! indicator's window. All `unsafe` code of the module tree is here.
//!
//! A thread that watches windows has one sink ([`set_sink`]) that gets
//! what its hook, its timers and its indicator window report, as
//! [`Signal`]s, while it runs [`run_loop`].

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::{
    COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_BUTTON_BOUNDS, DWMWA_CLOAKED, DwmGetColorizationColor, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, ClientToScreen, CreateFontW,
    CreateSolidBrush, DEFAULT_CHARSET, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, EndPaint, FillRect, GetMonitorInfoW, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_UILIMIT, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_UI_RESTRICTIONS,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, EnumWindows,
    GA_PARENT, GW_HWNDPREV, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetClientRect,
    GetDesktopWindow, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IDC_HAND, IsIconic, IsWindow,
    IsWindowVisible, KillTimer, LWA_ALPHA, LoadCursorW, MSG, OBJID_WINDOW, PM_NOREMOVE,
    PeekMessageW, PostMessageW, PostThreadMessageW, RegisterClassExW, SET_WINDOW_POS_FLAGS,
    SW_HIDE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
    ShowWindowAsync, WINEVENT_OUTOFCONTEXT, WM_APP, WM_CLOSE, WM_ERASEBKGND, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_PAINT, WM_QUIT, WM_TIMER, WM_USER, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};

use andruna_compositor::geom::Rect;

use super::indicator::Geometry;
use super::watcher::WindowFacts;

/// `EVENT_OBJECT_SHOW`.
pub const EVENT_SHOW: u32 = EVENT_OBJECT_SHOW;
/// `EVENT_OBJECT_DESTROY`.
pub const EVENT_DESTROY: u32 = EVENT_OBJECT_DESTROY;
/// `EVENT_SYSTEM_FOREGROUND`: the indicator hooks it for every process,
/// since the foreground moving to another app's window is what makes it
/// leave the top of the z order.
pub const EVENT_FOREGROUND: u32 = EVENT_SYSTEM_FOREGROUND;
/// `EVENT_SYSTEM_MINIMIZESTART` to `EVENT_SYSTEM_MINIMIZEEND`, hooked for
/// the app's process.
pub const EVENT_MINIMIZE_FIRST: u32 =
    windows::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_MINIMIZESTART;
pub const EVENT_MINIMIZE_LAST: u32 =
    windows::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_MINIMIZEEND;
/// `EVENT_OBJECT_DESTROY` to `EVENT_OBJECT_LOCATIONCHANGE` (destroyed,
/// shown, hidden, reordered, moved, resized), hooked for the app's
/// process.
pub const EVENT_OBJECT_FIRST: u32 = EVENT_OBJECT_DESTROY;
pub const EVENT_OBJECT_LAST: u32 = EVENT_OBJECT_LOCATIONCHANGE;

/// The thread message of [`post_wake`].
const WM_APP_WAKE: u32 = WM_APP + 0x51;

/// `MA_NOACTIVATE`: the answer to `WM_MOUSEACTIVATE` that keeps the focus.
const MA_NOACTIVATE: isize = 3;

fn to_io(e: windows::core::Error) -> io::Error {
    let h = e.code().0 as u32;
    if h & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((h & 0xFFFF) as i32)
    } else {
        io::Error::other(e)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn raw(h: BorrowedHandle<'_>) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

// Job objects.

/// Creates an unnamed job with the given UI limits
/// (`JOBOBJECT_BASIC_UI_RESTRICTIONS`); `breakaway_ok` also sets
/// `JOB_OBJECT_LIMIT_BREAKAWAY_OK` (a process created with
/// `CREATE_BREAKAWAY_FROM_JOB` then starts outside it).
pub fn create_job(ui_limits: u32, breakaway_ok: bool) -> io::Result<OwnedHandle> {
    // SAFETY: an unnamed job with default security; the handle is owned
    // right after.
    let job = unsafe {
        let h = CreateJobObjectW(None, PCWSTR::null()).map_err(to_io)?;
        OwnedHandle::from_raw_handle(h.0)
    };
    let info = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT(ui_limits),
    };
    // SAFETY: the job is open; `info` is initialized and of the size
    // passed.
    unsafe {
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectBasicUIRestrictions,
            &info as *const JOBOBJECT_BASIC_UI_RESTRICTIONS as *const c_void,
            size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
        )
    }
    .map_err(to_io)?;
    if breakaway_ok {
        let mut ext = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        ext.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: the job is open; `ext` is initialized and of the size
        // passed.
        unsafe {
            SetInformationJobObject(
                HANDLE(job.as_raw_handle()),
                JobObjectExtendedLimitInformation,
                &ext as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(to_io)?;
    }
    Ok(job)
}

/// Puts `process` into `job`.
pub fn assign_to_job(job: BorrowedHandle<'_>, process: BorrowedHandle<'_>) -> io::Result<()> {
    // SAFETY: both handles are open for the call.
    unsafe { AssignProcessToJobObject(raw(job), raw(process)) }.map_err(to_io)
}

/// Ends every process in the job.
pub fn terminate_job(job: BorrowedHandle<'_>) -> io::Result<()> {
    // SAFETY: the job is open.
    unsafe { TerminateJobObject(raw(job), 1) }.map_err(to_io)
}

/// How many processes run in the job, however many there are.
pub fn job_active(job: BorrowedHandle<'_>) -> io::Result<u32> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // SAFETY: the job is open; `info` is a valid out structure of the size
    // passed.
    unsafe {
        QueryInformationJobObject(
            Some(raw(job)),
            JobObjectBasicAccountingInformation,
            &mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION as *mut c_void,
            size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            None,
        )
    }
    .map_err(to_io)?;
    Ok(info.ActiveProcesses)
}

/// Makes the read or write that `thread` waits in fail; nothing when it is
/// in none.
pub fn cancel_io(thread: BorrowedHandle<'_>) {
    // SAFETY: a thread's handle that is open for the call.
    let _ = unsafe { CancelSynchronousIo(raw(thread)) };
}

/// Where the registry says the WebView2 runtime is installed: for the PC
/// and for the user.
pub fn webview2_locations() -> Vec<std::path::PathBuf> {
    const PC: PCWSTR = w!(
        r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
    );
    const USER: PCWSTR =
        w!(r"SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}");
    let mut out = Vec::new();
    for (root, key) in [(HKEY_LOCAL_MACHINE, PC), (HKEY_CURRENT_USER, USER)] {
        let mut buf = [0u16; 1024];
        let mut size = size_of_val(&buf) as u32;
        // SAFETY: a string value into `buf`, `size` its size in bytes; the
        // names are constants.
        let r = unsafe {
            RegGetValueW(
                root,
                key,
                w!("location"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if r.is_ok() {
            let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            out.push(String::from_utf16_lossy(&buf[..n]).into());
        }
    }
    out
}

/// The job's UI limits.
pub fn job_ui_limits(job: BorrowedHandle<'_>) -> io::Result<u32> {
    let mut info = JOBOBJECT_BASIC_UI_RESTRICTIONS::default();
    // SAFETY: the job is open; `info` is a valid out structure of the size
    // passed.
    unsafe {
        QueryInformationJobObject(
            Some(raw(job)),
            JobObjectBasicUIRestrictions,
            &mut info as *mut JOBOBJECT_BASIC_UI_RESTRICTIONS as *mut c_void,
            size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
            None,
        )
    }
    .map_err(to_io)?;
    Ok(info.UIRestrictionsClass.0)
}

/// The ids of the processes in the job; an error when there are more than
/// `most`.
pub fn job_pids(job: BorrowedHandle<'_>, most: usize) -> io::Result<Vec<u32>> {
    // JOBOBJECT_BASIC_PROCESS_ID_LIST: two u32 counts (the processes in the
    // job and those in the list), then the ids.
    let mut list = vec![0u64; 1 + most];
    // SAFETY: the job is open; `list` is aligned for the structure and has
    // the size passed.
    unsafe {
        QueryInformationJobObject(
            Some(raw(job)),
            JobObjectBasicProcessIdList,
            list.as_mut_ptr().cast(),
            size_of_val(&list[..]) as u32,
            None,
        )
    }
    .map_err(to_io)?;
    let n = ((list[0] >> 32) as usize).min(most);
    Ok(list[1..=n].iter().map(|id| *id as u32).collect())
}

/// Whether `process` runs in `job` or in a job nested in it.
pub fn process_in_job(job: BorrowedHandle<'_>, process: BorrowedHandle<'_>) -> io::Result<bool> {
    let mut r = BOOL(0);
    // SAFETY: both handles are open; `r` is a valid out pointer.
    unsafe { IsProcessInJob(raw(process), Some(raw(job)), &mut r) }.map_err(to_io)?;
    Ok(r.as_bool())
}

// Windows of other processes.

/// The process that owns a window (0: not a window).
pub fn window_pid(h: isize) -> u32 {
    let mut pid = 0u32;
    // SAFETY: any value is accepted as the handle; `pid` is a valid out
    // pointer.
    let thread = unsafe { GetWindowThreadProcessId(hwnd(h), Some(&mut pid)) };
    if thread == 0 { 0 } else { pid }
}

fn rect(r: RECT) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

/// What the watcher looks at; `None` when `h` is no longer a window.
pub fn window_facts(h: isize) -> Option<WindowFacts> {
    let w = hwnd(h);
    // SAFETY: queries of a window handle of any process, which fail
    // harmlessly on a stale one; every out structure is valid and has its
    // size set.
    unsafe {
        if !IsWindow(Some(w)).as_bool() {
            return None;
        }
        let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
        let mut class = [0u16; 256];
        let n = GetClassNameW(w, &mut class).clamp(0, 256) as usize;
        let mut r = RECT::default();
        GetWindowRect(w, &mut r).ok()?;
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mut mi);
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            w,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        );
        Some(WindowFacts {
            top_level: GetAncestor(w, GA_PARENT) == GetDesktopWindow(),
            visible: IsWindowVisible(w).as_bool(),
            topmost: ex & WS_EX_TOPMOST.0 != 0,
            class: String::from_utf16_lossy(&class[..n]),
            rect: rect(r),
            monitor: rect(mi.rcMonitor),
            cloaked_by_app: cloaked & DWM_CLOAKED_APP != 0,
        })
    }
}

/// `DWM_CLOAKED_APP`: the window's own process cloaked it
/// (`DWMWA_CLOAK`); not the shell's cloaking of another virtual desktop's
/// windows.
const DWM_CLOAKED_APP: u32 = 0x1;

extern "system" fn collect_window(h: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the vector of `top_level_windows`, alive and
    // not otherwise used for the whole enumeration.
    let all = unsafe { &mut *(lparam.0 as *mut Vec<isize>) };
    all.push(h.0 as isize);
    BOOL(1)
}

/// Every top-level window of the desktop.
pub fn top_level_windows() -> Vec<isize> {
    let mut all: Vec<isize> = Vec::new();
    // SAFETY: the callback only uses `all` through the LPARAM while
    // EnumWindows runs; `all` outlives the call.
    unsafe {
        let _ = EnumWindows(
            Some(collect_window),
            LPARAM(&mut all as *mut Vec<isize> as isize),
        );
    }
    all
}

/// Whether the window has `WS_EX_TOPMOST`.
fn is_topmost(w: HWND) -> bool {
    // SAFETY: a query of a window handle; 0 for a stale one.
    unsafe { GetWindowLongW(w, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Takes `WS_EX_TOPMOST` from a window of another process, without
/// waiting for its thread.
pub fn drop_topmost(h: isize) {
    // SAFETY: no pointers; fails harmlessly on a stale handle.
    unsafe {
        let _ = SetWindowPos(
            hwnd(h),
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
}

/// Asks a window of another process to close and hides it, without
/// waiting for its thread.
pub fn close_and_hide(h: isize) {
    // SAFETY: no pointers; both calls fail harmlessly on a stale handle.
    unsafe {
        let _ = PostMessageW(Some(hwnd(h)), WM_CLOSE, WPARAM(0), LPARAM(0));
        let _ = ShowWindowAsync(hwnd(h), SW_HIDE);
    }
}

// The watching thread: its sink, hook, timers and loop.

/// What a watching thread is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// A window event of the thread's hook, for the window itself.
    WinEvent { event: u32, hwnd: isize },
    /// A timer of [`start_timer`] fired.
    Timer(usize),
    /// [`post_wake`] was called.
    Wake,
    /// The thread's indicator window was clicked.
    Click,
}

type Sink = Box<dyn FnMut(Signal)>;

thread_local! {
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
    /// The indicator's background as a COLORREF (Windows' default accent
    /// until [`use_accent_color`] read the user's).
    static ACCENT: Cell<u32> = const { Cell::new(0x00D4_7800) };
}

/// Sets the sink of this thread's signals.
pub fn set_sink(sink: Sink) {
    SINK.with(|c| *c.borrow_mut() = Some(sink));
}

pub fn clear_sink() {
    SINK.with(|c| *c.borrow_mut() = None);
}

/// Gives a signal to the thread's sink. A signal that arrives while the
/// sink runs (a call of the sink made Windows deliver another event) is
/// dropped; the timers make up for it. A panic does not unwind into
/// Windows.
fn emit(s: Signal) {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        SINK.with(|c| {
            if let Ok(mut g) = c.try_borrow_mut()
                && let Some(f) = g.as_mut()
            {
                f(s);
            }
        })
    }));
    if r.is_err() {
        crate::error!("hardening_sink_panicked");
    }
}

/// Makes this thread per-monitor DPI aware (sysd's manifest is not, and
/// the rectangles of other processes' windows are compared in physical
/// pixels) and creates its message queue.
pub fn init_ui_thread() {
    let mut m = MSG::default();
    // SAFETY: changes this thread's state only; `m` is a valid out
    // pointer and nothing is removed from the queue.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = PeekMessageW(&mut m, None, WM_USER, WM_USER, PM_NOREMOVE);
    }
}

pub fn thread_id() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetCurrentThreadId() }
}

/// Makes the loop of thread `thread` give [`Signal::Wake`] to its sink.
pub fn post_wake(thread: u32) {
    // SAFETY: no pointers; fails harmlessly when the thread is gone.
    unsafe {
        let _ = PostThreadMessageW(thread, WM_APP_WAKE, WPARAM(0), LPARAM(0));
    }
}

/// Ends the loop of thread `thread`.
pub fn post_quit(thread: u32) {
    // SAFETY: no pointers; fails harmlessly when the thread is gone.
    unsafe {
        let _ = PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0));
    }
}

/// Starts a repeating timer of this thread; [`Signal::Timer`] carries the
/// id returned.
pub fn start_timer(ms: u32) -> usize {
    // SAFETY: a timer without a window or callback: WM_TIMER is posted to
    // this thread's queue.
    unsafe { SetTimer(None, 0, ms, None) }
}

pub fn stop_timer(id: usize) {
    if id != 0 {
        // SAFETY: no pointers; fails harmlessly for an unknown id.
        unsafe {
            let _ = KillTimer(None, id);
        }
    }
}

extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Events of the window itself, not of its parts (the caret, the
    // cursor, child objects).
    if id_object != OBJID_WINDOW.0 || id_child != 0 || window.0.is_null() {
        return;
    }
    emit(Signal::WinEvent {
        event,
        hwnd: window.0 as isize,
    });
}

/// An out-of-context window event hook of this thread, removed on drop.
pub struct Hook(HWINEVENTHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        // SAFETY: the hook was set by this thread (the handle is not
        // `Send`) and is removed once.
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

/// Hooks the events `min..=max` of process `pid` (0: every process). The
/// events arrive while this thread runs [`run_loop`], as
/// [`Signal::WinEvent`]; nothing is loaded into the other process.
pub fn hook(min: u32, max: u32, pid: u32) -> io::Result<Hook> {
    // SAFETY: an out-of-context hook: the callback runs on this thread,
    // from its message loop, and needs no module handle.
    let h = unsafe {
        SetWinEventHook(
            min,
            max,
            None,
            Some(on_win_event),
            pid,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if h.0.is_null() {
        return Err(io::Error::other("SetWinEventHook failed"));
    }
    Ok(Hook(h))
}

/// Runs this thread's messages until [`post_quit`].
pub fn run_loop() {
    let mut m = MSG::default();
    loop {
        // SAFETY: `m` is a valid out pointer.
        let r = unsafe { GetMessageW(&mut m, None, 0, 0) };
        if r.0 <= 0 {
            return;
        }
        if m.hwnd.0.is_null() {
            match m.message {
                WM_TIMER => emit(Signal::Timer(m.wParam.0)),
                WM_APP_WAKE => emit(Signal::Wake),
                _ => {}
            }
            continue;
        }
        // SAFETY: a message just retrieved.
        unsafe {
            DispatchMessageW(&m);
        }
    }
}

// The location indicator's window.

const INDICATOR_CLASS: PCWSTR = w!("Andruna.sysd.LocationIndicator");

/// The location pin of Segoe Fluent Icons (the glyph the window chrome
/// uses).
const GLYPH_LOCATION: u16 = 0xE81D;

fn paint(window: HWND) {
    let accent = ACCENT.with(Cell::get);
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: painting this thread's window with a valid PAINTSTRUCT; the
    // brush and the font are deleted after the device context no longer
    // uses them; the glyph buffer is as long as the slice says.
    unsafe {
        let hdc = BeginPaint(window, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(window, &mut rc);
        let brush = CreateSolidBrush(COLORREF(accent));
        FillRect(hdc, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let height = ((rc.bottom - rc.top) * 13 / 32).max(8);
        let font = CreateFontW(
            -height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe Fluent Icons"),
        );
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x00FF_FFFF));
        let mut glyph = [GLYPH_LOCATION];
        DrawTextW(
            hdc,
            &mut glyph,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        let _ = SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = EndPaint(window, &ps);
    }
}

extern "system" fn indicator_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(window);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // A click never takes the focus from the app.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
        WM_LBUTTONUP => {
            emit(Signal::Click);
            LRESULT(0)
        }
        // SAFETY: default handling with the arguments Windows passed.
        _ => unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
}

/// Reads Windows' accent color for the indicators of this thread.
pub fn use_accent_color() {
    let mut argb = 0u32;
    let mut opaque = BOOL(0);
    // SAFETY: valid out pointers.
    if unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) }.is_ok() {
        // 0xAARRGGBB to COLORREF (0x00BBGGRR).
        let c = ((argb & 0xFF) << 16) | (argb & 0xFF00) | ((argb >> 16) & 0xFF);
        ACCENT.with(|a| a.set(c));
    }
}

/// Creates the hidden indicator window of this thread: a layered popup
/// that is never activated and has no taskbar button. It has no owner: an
/// owner in another process would attach this thread's input queue to
/// the app's. `title` is its accessible name.
pub fn create_indicator(title: &str) -> io::Result<isize> {
    // SAFETY: the module handle of this executable.
    let inst: HINSTANCE = unsafe { GetModuleHandleW(None) }.map_err(to_io)?.into();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(indicator_proc),
        hInstance: inst,
        // SAFETY: a system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_HAND) }.unwrap_or_default(),
        lpszClassName: INDICATOR_CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is fully initialized; registering twice fails
    // harmlessly.
    unsafe { RegisterClassExW(&wc) };
    let t = wide(title);
    // SAFETY: the class is registered; the strings live across the call.
    let h = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            INDICATOR_CLASS,
            PCWSTR(t.as_ptr()),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(inst),
            None,
        )
    }
    .map_err(to_io)?;
    // SAFETY: this thread's window; opaque.
    unsafe {
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
    }
    Ok(h.0 as isize)
}

pub fn set_indicator_title(indicator: isize, title: &str) {
    let t = wide(title);
    // SAFETY: the string lives across the call.
    unsafe {
        let _ = SetWindowTextW(hwnd(indicator), PCWSTR(t.as_ptr()));
    }
}

pub fn destroy_indicator(indicator: isize) {
    // SAFETY: this thread's window (callers destroy it on its thread).
    unsafe {
        let _ = DestroyWindow(hwnd(indicator));
    }
}

pub fn hide_indicator(indicator: isize) {
    // SAFETY: no pointers.
    unsafe {
        let _ = ShowWindow(hwnd(indicator), SW_HIDE);
    }
}

/// Shows the indicator at `r` (screen coordinates) over the window `app`,
/// without activating it. While the app's window is the foreground window
/// (or topmost) the indicator is topmost, so the app cannot raise a window
/// over it; otherwise it sits directly above the app's window in the z
/// order, and what covers the app's window covers it too.
pub fn place_indicator(indicator: isize, app: isize, r: Rect) {
    let (i, a) = (hwnd(indicator), hwnd(app));
    // SAFETY: no pointers; the calls fail harmlessly when the app's
    // window is gone.
    unsafe {
        let front = GetForegroundWindow() == a || is_topmost(a);
        let (after, order) = if front {
            (Some(HWND_TOPMOST), SET_WINDOW_POS_FLAGS(0))
        } else {
            if is_topmost(i) {
                let _ = SetWindowPos(
                    i,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            match GetWindow(a, GW_HWNDPREV) {
                Ok(above) if above == i => (None, SWP_NOZORDER),
                Ok(above) => (Some(above), SET_WINDOW_POS_FLAGS(0)),
                Err(_) => (Some(HWND_TOP), SET_WINDOW_POS_FLAGS(0)),
            }
        };
        let _ = SetWindowPos(
            i,
            after,
            r.left,
            r.top,
            r.width(),
            r.height(),
            order | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// Where the app's window is; `None` when it is no longer a window.
pub fn app_geometry(app: isize) -> Option<Geometry> {
    let a = hwnd(app);
    // SAFETY: queries of a window handle of another process, which fail
    // harmlessly on a stale one; every out pointer is valid and of the
    // size passed.
    unsafe {
        if !IsWindow(Some(a)).as_bool() {
            return None;
        }
        let mut outer = RECT::default();
        GetWindowRect(a, &mut outer).ok()?;
        let mut client = RECT::default();
        GetClientRect(a, &mut client).ok()?;
        let mut origin = POINT::default();
        if !ClientToScreen(a, &mut origin).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            a,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        );
        // The caption buttons, relative to the window.
        let mut buttons = RECT::default();
        let has_buttons = DwmGetWindowAttribute(
            a,
            DWMWA_CAPTION_BUTTON_BOUNDS,
            &mut buttons as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
        .is_ok()
            && buttons.right > buttons.left;
        let dpi = GetDpiForWindow(a);
        // The caption buttons' rectangle is relative to the outer window;
        // the client area starts `inset` pixels into it.
        let inset = (origin.x - outer.left, origin.y - outer.top);
        Some(Geometry {
            client: Rect::new(
                origin.x,
                origin.y,
                origin.x + (client.right - client.left),
                origin.y + (client.bottom - client.top),
            ),
            dpi: if dpi == 0 { 96 } else { dpi },
            buttons: has_buttons.then(|| (buttons.left - inset.0, buttons.right - inset.0)),
            caption_px: has_buttons.then(|| buttons.bottom - inset.1),
            shown: IsWindowVisible(a).as_bool() && !IsIconic(a).as_bool() && cloaked == 0,
        })
    }
}
