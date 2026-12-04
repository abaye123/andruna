//! The Windows calls of the security probe. All `unsafe` code of the probe
//! is in this module.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{CDS_TEST, ChangeDisplaySettingsW};
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::Ime::{ImmGetContext, ImmReleaseContext};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_INPUTSINK, RegisterRawInputDevices};
use windows::Win32::UI::TextServices::{CLSID_TF_ThreadMgr, ITfThreadMgr};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, Ref, Result, implement, w};

/// `CF_UNICODETEXT`.
const CF_TEXT: u32 = 13;

fn to_io(e: windows::core::Error) -> io::Error {
    io::Error::other(e)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

/// One UI limit of a job object, by the name the results use.
pub const UI_LIMITS: [(&str, JOB_OBJECT_UILIMIT); 8] = [
    ("handles", JOB_OBJECT_UILIMIT_HANDLES),
    ("readclipboard", JOB_OBJECT_UILIMIT_READCLIPBOARD),
    ("writeclipboard", JOB_OBJECT_UILIMIT_WRITECLIPBOARD),
    ("globalatoms", JOB_OBJECT_UILIMIT_GLOBALATOMS),
    ("systemparameters", JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS),
    ("desktop", JOB_OBJECT_UILIMIT_DESKTOP),
    ("displaysettings", JOB_OBJECT_UILIMIT_DISPLAYSETTINGS),
    ("exitwindows", JOB_OBJECT_UILIMIT_EXITWINDOWS),
];

/// A job object.
pub struct Job(OwnedHandle);

impl Job {
    /// A job whose processes end when its last handle closes.
    pub fn kill_on_close() -> io::Result<Job> {
        let job = Job::new()?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job is open; the structure is initialized and of the
        // size passed.
        unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                size_of_val(&info) as u32,
            )
        }
        .map_err(to_io)?;
        Ok(job)
    }

    /// A job without limits.
    pub fn new() -> io::Result<Job> {
        // SAFETY: an unnamed job; the handle is owned right after.
        unsafe {
            let h = CreateJobObjectW(None, PCWSTR::null()).map_err(to_io)?;
            Ok(Job(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    pub fn handle(&self) -> BorrowedHandle<'_> {
        use std::os::windows::io::AsHandle;
        self.0.as_handle()
    }

    /// Sets the job's UI limits.
    pub fn set_ui_limits(&self, limits: JOB_OBJECT_UILIMIT) -> io::Result<()> {
        let info = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: limits,
        };
        // SAFETY: the job is open; the structure is initialized and of the
        // size passed.
        unsafe {
            SetInformationJobObject(
                self.raw(),
                JobObjectBasicUIRestrictions,
                &info as *const _ as *const c_void,
                size_of_val(&info) as u32,
            )
        }
        .map_err(to_io)
    }

    /// Puts a process into the job. A process already in another job
    /// makes this job a child of that one (a nested job).
    pub fn assign(&self, process: BorrowedHandle<'_>) -> io::Result<()> {
        // SAFETY: both handles are open for the call.
        unsafe { AssignProcessToJobObject(self.raw(), HANDLE(process.as_raw_handle())) }
            .map_err(to_io)
    }
}

pub fn current_thread() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetCurrentThreadId() }
}

/// The thread that owns a window (0: none).
pub fn window_thread(h: isize) -> u32 {
    // SAFETY: no pointers; any handle is accepted.
    unsafe { GetWindowThreadProcessId(hwnd(h), None) }
}

/// The top-level window with this title (0: not found).
pub fn find_window(title: &str) -> isize {
    let t = wide(title);
    // SAFETY: the string lives across the call.
    unsafe { FindWindowW(PCWSTR::null(), PCWSTR(t.as_ptr())) }.map_or(0, |h| h.0 as isize)
}

pub fn post(h: isize, msg: u32, wparam: usize, lparam: isize) -> io::Result<()> {
    // SAFETY: no pointers in the parameters.
    unsafe { PostMessageW(Some(hwnd(h)), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(to_io)
}

/// Sends a message and waits up to two seconds for the answer.
pub fn send(h: isize, msg: u32, wparam: usize) -> io::Result<isize> {
    let mut r = 0usize;
    // SAFETY: no pointers in the parameters; `r` is a valid out pointer.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd(h),
            msg,
            WPARAM(wparam),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            2000,
            Some(&mut r),
        )
    };
    if sent.0 == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(r as isize)
}

/// Moves a window without resizing, activating or reordering it.
pub fn move_window(h: isize, x: i32, y: i32) -> io::Result<()> {
    // SAFETY: no pointers.
    unsafe {
        SetWindowPos(
            hwnd(h),
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    }
    .map_err(to_io)
}

/// The window's outer left and top in screen coordinates.
pub fn window_origin(h: isize) -> (i32, i32) {
    let mut r = RECT::default();
    // SAFETY: a valid out pointer.
    unsafe {
        let _ = GetWindowRect(hwnd(h), &mut r);
    }
    (r.left, r.top)
}

/// The window's title as another thread reads it.
pub fn window_text(h: isize) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: the buffer has the length passed.
    let n = unsafe { GetWindowTextW(hwnd(h), &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// Asks for the foreground; whether the window has it afterwards.
pub fn take_foreground(h: isize) -> bool {
    // SAFETY: no pointers.
    unsafe {
        let _ = SetForegroundWindow(hwnd(h));
        GetForegroundWindow() == hwnd(h)
    }
}

static HOOK_EVENTS: AtomicU32 = AtomicU32::new(0);

extern "system" fn keyboard_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        HOOK_EVENTS.fetch_add(1, Ordering::SeqCst);
    }
    // SAFETY: forwarding the hook call as received.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Installs a low-level keyboard hook on this thread; it stays until the
/// process ends. The hook only counts its calls.
pub fn install_keyboard_hook() -> io::Result<()> {
    // SAFETY: a hook procedure of this module, which lives as long as the
    // process, and this executable's module handle.
    unsafe {
        let module = GetModuleHandleW(None).map_err(to_io)?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), Some(module.into()), 0)
            .map_err(to_io)?;
    }
    Ok(())
}

/// How many times the keyboard hook was called.
pub fn hook_events() -> u32 {
    HOOK_EVENTS.load(Ordering::SeqCst)
}

/// Registers the window for keyboard raw input also while it is not in
/// the foreground (`RIDEV_INPUTSINK`).
pub fn register_raw_keyboard(h: isize) -> io::Result<()> {
    let device = RAWINPUTDEVICE {
        // Generic desktop, keyboard.
        usUsagePage: 1,
        usUsage: 6,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd(h),
    };
    // SAFETY: one initialized structure of the size passed.
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }.map_err(to_io)
}

/// How many virtual keys `GetAsyncKeyState` reports as pressed since the
/// last call or held now. Which keys is never recorded.
pub fn async_keys_seen() -> u32 {
    let mut n = 0;
    for vk in 8..255 {
        // SAFETY: no pointers.
        if unsafe { GetAsyncKeyState(vk) } != 0 {
            n += 1;
        }
    }
    n
}

/// Marks a virtual key as held, or not, in this thread's key state table.
/// No input is generated.
pub fn set_thread_key(vk: u8, down: bool) -> io::Result<()> {
    let mut state = [0u8; 256];
    // SAFETY: a 256-byte table as both calls require.
    unsafe {
        GetKeyboardState(&mut state).map_err(to_io)?;
        state[vk as usize] = if down { 0x80 } else { 0 };
        SetKeyboardState(&state).map_err(to_io)
    }
}

/// Whether this thread's key state has the virtual key held.
pub fn thread_key(vk: u8) -> bool {
    // SAFETY: no pointers.
    (unsafe { GetKeyState(i32::from(vk)) }) < 0
}

/// The window with the keyboard focus in this thread's input queue.
pub fn focus() -> isize {
    // SAFETY: no arguments.
    unsafe { GetFocus() }.0 as isize
}

pub fn set_focus(h: isize) -> io::Result<()> {
    // SAFETY: a window of this thread's input queue, or the call fails.
    unsafe { SetFocus(Some(hwnd(h))) }
        .map(|_| ())
        .map_err(to_io)
}

/// The focus and active windows of a thread's input queue.
pub fn gui_thread_info(thread: u32) -> io::Result<(isize, isize)> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: an initialized structure with its size set.
    unsafe { GetGUIThreadInfo(thread, &mut info) }.map_err(to_io)?;
    Ok((info.hwndFocus.0 as isize, info.hwndActive.0 as isize))
}

/// Attaches this thread's input queue to `to`'s and detaches it again;
/// whether the attach was allowed.
pub fn attach_thread_input(to: u32) -> bool {
    // SAFETY: thread ids only; the detach undoes a successful attach.
    unsafe {
        let me = GetCurrentThreadId();
        let ok = AttachThreadInput(me, to, true).as_bool();
        if ok {
            let _ = AttachThreadInput(me, to, false);
        }
        ok
    }
}

extern "system" fn plain_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: forwarding the message as received.
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

/// A plain window of this thread: a hidden top-level popup (what a
/// WebView2 host window is before it is adopted), or a visible
/// overlapped window when `visible`.
pub fn plain_window(title: &str, visible: bool) -> io::Result<isize> {
    let t = wide(title);
    // SAFETY: class registration and window creation with strings that
    // live across the calls and this executable's module handle.
    unsafe {
        let inst = GetModuleHandleW(None).map_err(to_io)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(plain_proc),
            hInstance: inst.into(),
            lpszClassName: w!("Andruna.AowSecurityProbe.Plain"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let style = if visible {
            WS_OVERLAPPEDWINDOW | WS_VISIBLE
        } else {
            WS_POPUP
        };
        let h = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("Andruna.AowSecurityProbe.Plain"),
            PCWSTR(t.as_ptr()),
            style,
            80,
            80,
            320,
            240,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .map_err(to_io)?;
        Ok(h.0 as isize)
    }
}

pub fn destroy_window(h: isize) {
    // SAFETY: a window of this thread.
    unsafe {
        let _ = DestroyWindow(hwnd(h));
    }
}

/// Runs this thread's queued messages.
pub fn pump() {
    let mut msg = MSG::default();
    // SAFETY: the standard message pump of this thread.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The clipboard, open; closed on drop.
struct Clipboard;

impl Clipboard {
    fn open(owner: isize) -> io::Result<Clipboard> {
        let mut last = None;
        for _ in 0..20 {
            // SAFETY: the owner is a window of this thread, or none.
            match unsafe { OpenClipboard((owner != 0).then(|| hwnd(owner))) } {
                Ok(()) => return Ok(Clipboard),
                Err(e) => last = Some(e),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(last.map_or_else(|| io::Error::other("OpenClipboard"), to_io))
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: opened by `Clipboard::open`.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Replaces the clipboard's content with a text, or with nothing.
pub fn clip_write(owner: isize, text: Option<&str>) -> io::Result<()> {
    let _open = Clipboard::open(owner)?;
    // SAFETY: the clipboard is open.
    unsafe { EmptyClipboard() }.map_err(to_io)?;
    let Some(text) = text else {
        return Ok(());
    };
    let data = wide(text);
    // SAFETY: the memory is allocated, filled within its size and handed
    // to the clipboard, which owns it after a successful SetClipboardData;
    // on failure it is freed here.
    unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2).map_err(to_io)?;
        let p = GlobalLock(g) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(g));
            return Err(io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(g);
        if let Err(e) = SetClipboardData(CF_TEXT, Some(HANDLE(g.0))) {
            let _ = GlobalFree(Some(g));
            return Err(to_io(e));
        }
    }
    Ok(())
}

/// The clipboard's text, `None` when it has none.
pub fn clip_read() -> io::Result<Option<String>> {
    let _open = Clipboard::open(0)?;
    // SAFETY: the clipboard is open; the handle stays owned by the
    // clipboard and is only read while locked, within its size.
    unsafe {
        if IsClipboardFormatAvailable(CF_TEXT).is_err() {
            return Ok(None);
        }
        let h = GetClipboardData(CF_TEXT).map_err(to_io)?;
        let g = HGLOBAL(h.0);
        let n = GlobalSize(g) / 2;
        let p = GlobalLock(g) as *const u16;
        if p.is_null() {
            return Err(io::Error::last_os_error());
        }
        let units = std::slice::from_raw_parts(p, n);
        let end = units.iter().position(|c| *c == 0).unwrap_or(n);
        let s = String::from_utf16_lossy(&units[..end]);
        let _ = GlobalUnlock(g);
        Ok(Some(s))
    }
}

/// Adds a global atom; 0 when Windows refused.
pub fn global_atom_add(name: &str) -> u16 {
    let n = wide(name);
    // SAFETY: the string lives across the call.
    unsafe { GlobalAddAtomW(PCWSTR(n.as_ptr())) }
}

/// Finds a global atom; 0 when this process sees none.
pub fn global_atom_find(name: &str) -> u16 {
    let n = wide(name);
    // SAFETY: the string lives across the call.
    unsafe { GlobalFindAtomW(PCWSTR(n.as_ptr())) }
}

pub fn global_atom_delete(atom: u16) {
    // SAFETY: no pointers.
    unsafe {
        let _ = GlobalDeleteAtom(atom);
    }
}

/// Sets a system parameter to the value it already has (the warning
/// beep), so nothing changes when Windows allows it.
pub fn set_system_parameter() -> io::Result<()> {
    let mut on = BOOL(0);
    // SAFETY: a valid out pointer for the query; the set passes a value
    // and no pointer.
    unsafe {
        SystemParametersInfoW(
            SPI_GETBEEP,
            0,
            Some(&mut on as *mut BOOL as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .map_err(to_io)?;
        SystemParametersInfoW(
            SPI_SETBEEP,
            on.0 as u32,
            None,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .map_err(to_io)
    }
}

/// Creates a desktop and closes it again.
pub fn create_desktop(name: &str) -> io::Result<()> {
    let n = wide(name);
    // SAFETY: the name lives across the call; the desktop is closed at
    // once and never switched to.
    unsafe {
        let d = CreateDesktopW(
            PCWSTR(n.as_ptr()),
            PCWSTR::null(),
            None,
            DESKTOP_CONTROL_FLAGS(0),
            // DESKTOP_CREATEWINDOW.
            0x0002,
            None,
        )
        .map_err(to_io)?;
        let _ = CloseDesktop(d);
    }
    Ok(())
}

/// Asks Windows to test (not apply) the display settings in the
/// registry; the `DISP_CHANGE` code (0: would succeed).
pub fn test_display_settings() -> i32 {
    // SAFETY: no mode structure; `CDS_TEST` changes nothing.
    unsafe { ChangeDisplaySettingsW(None, CDS_TEST) }.0
}

/// Whether the window has an input context (IMM32).
pub fn imm_context(h: isize) -> bool {
    // SAFETY: no pointers; the context is released at once.
    unsafe {
        let c = ImmGetContext(hwnd(h));
        if c.is_invalid() {
            return false;
        }
        let _ = ImmReleaseContext(hwnd(h), c);
        true
    }
}

/// Activates the Text Services Framework on this thread.
pub fn tsf_activate() -> io::Result<()> {
    // SAFETY: COM calls in this thread's apartment with valid arguments.
    unsafe {
        let mgr: ITfThreadMgr =
            CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER).map_err(to_io)?;
        mgr.Activate().map_err(to_io)?;
        let _ = mgr.Deactivate();
    }
    Ok(())
}

static DROPS: AtomicU32 = AtomicU32::new(0);

/// How many drag enters and drops the drop target received.
pub fn drop_events() -> u32 {
    DROPS.load(Ordering::SeqCst)
}

fn accept(effect: *mut DROPEFFECT) {
    if !effect.is_null() {
        // SAFETY: OLE passes a valid pointer for the call.
        unsafe { *effect = DROPEFFECT_COPY };
    }
}

/// A drop target that accepts everything and counts what it gets.
#[implement(IDropTarget)]
struct DropTarget;

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        _data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        DROPS.fetch_add(1, Ordering::SeqCst);
        accept(effect);
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        accept(effect);
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        Ok(())
    }

    fn Drop(
        &self,
        _data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        DROPS.fetch_add(1, Ordering::SeqCst);
        accept(effect);
        Ok(())
    }
}

/// Initializes OLE on this thread and registers the window as a drop
/// target.
pub fn register_drop_target(h: isize) -> io::Result<()> {
    let target: IDropTarget = DropTarget.into();
    // SAFETY: OLE calls on the window's thread with a live target, which
    // OLE keeps a reference to.
    unsafe {
        OleInitialize(None).map_err(|e| io::Error::other(format!("OleInitialize: {e}")))?;
        RegisterDragDrop(hwnd(h), &target)
            .map_err(|e| io::Error::other(format!("RegisterDragDrop: {e}")))
    }
}
