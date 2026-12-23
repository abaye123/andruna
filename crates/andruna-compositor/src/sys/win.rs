//! Top-level windows: the window class, the Windows 11 frame (Mica, the
//! caption drawn by us with DWM's caption buttons), DPI, monitors and the
//! message loop.
//!
//! The window procedure forwards every message to one handler per thread
//! ([`set_handler`]); the compositor's logic is safe code on top of the
//! wrappers here.

use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::rc::Rc;

use windows::Win32::Foundation::{
    COLORREF, ERROR_SUCCESS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMWA_CAPTION_BUTTON_BOUNDS, DWMWA_CAPTION_COLOR,
    DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_NONCLIENT_RTL_LAYOUT, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmDefWindowProc,
    DwmExtendFrameIntoClientArea, DwmGetColorizationColor, DwmGetWindowAttribute,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, GetWindowRgnBox, HMONITOR, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromPoint, MonitorFromWindow, ScreenToClient, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor,
    GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL, VK_NUMLOCK, VK_SCROLL};
use windows::Win32::UI::Input::Pointer::EnableMouseInPointer;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

use crate::geom::{Rect, Size};

pub use windows::Win32::Foundation::HWND as RawHwnd;

fn to_io(e: windows::core::Error) -> io::Error {
    io::Error::other(e)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A window handle (no ownership: windows belong to their thread).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Hwnd(pub isize);

impl Hwnd {
    pub fn raw(self) -> HWND {
        HWND(self.0 as *mut c_void)
    }

    fn from(h: HWND) -> Self {
        Hwnd(h.0 as isize)
    }
}

/// A message as the window procedure receives it.
#[derive(Clone, Copy, Debug)]
pub struct Msg {
    pub hwnd: Hwnd,
    pub msg: u32,
    pub wparam: usize,
    pub lparam: isize,
}

type Handler = Rc<dyn Fn(Msg) -> Option<isize>>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// Sets the handler of every window message on this thread. Returning
/// `None` runs the default processing.
pub fn set_handler(h: impl Fn(Msg) -> Option<isize> + 'static) {
    HANDLER.with(|c| *c.borrow_mut() = Some(Rc::new(h)));
}

pub fn clear_handler() {
    HANDLER.with(|c| *c.borrow_mut() = None);
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Posted or sent input, when the input guard is on (app-owned
    // windows only).
    if super::input_guard::drops(msg, wparam.0) {
        return LRESULT(0);
    }
    let handler = HANDLER.with(|c| c.borrow().clone());
    let m = Msg {
        hwnd: Hwnd::from(hwnd),
        msg,
        wparam: wparam.0,
        lparam: lparam.0,
    };
    // A panic must not unwind into Windows.
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler.and_then(|h| h(m))))
        .unwrap_or(None);
    match r {
        Some(v) => LRESULT(v),
        // SAFETY: forwarding the message as received.
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

const CLASS: PCWSTR = w!("Andruna.Window");

/// Makes this thread per-monitor DPI aware (v2) and routes mouse input
/// through pointer messages (process wide; failing when already enabled is
/// fine).
pub fn init_thread() {
    // SAFETY: no pointers; both calls only change process/thread state.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = EnableMouseInPointer(true);
    }
}

/// The calling thread per-monitor DPI aware (v2) while it lives; the
/// thread's previous awareness comes back when it is dropped. A thread of
/// a process that is not DPI aware (sysd's) sees the windows of a DPI
/// aware process (an app that owns its window, ADR 0172) in scaled
/// logical pixels: their rectangles, and what `PrintWindow` draws, would
/// not be the window's real pixels.
pub struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

impl PhysicalPixels {
    pub fn enter() -> PhysicalPixels {
        // SAFETY: no pointers; only changes this thread's DPI awareness.
        PhysicalPixels(unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
        })
    }
}

impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: no pointers; the context the thread had before.
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

fn register_class() -> io::Result<HINSTANCE> {
    // SAFETY: the module handle of this executable.
    let inst: HINSTANCE = unsafe { GetModuleHandleW(None) }.map_err(to_io)?.into();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: inst,
        // SAFETY: a system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is fully initialized; registering twice fails harmlessly.
    unsafe { RegisterClassExW(&wc) };
    Ok(inst)
}

/// Creates a hidden top-level window whose content is drawn only by
/// DirectComposition, with the given outer size at the position Windows
/// chooses.
pub fn create_window(title: &str, client: Size, dpi: u32) -> io::Result<Hwnd> {
    let inst = register_class()?;
    let style = WS_OVERLAPPEDWINDOW;
    // The caption is part of the client area ([`nccalcsize`]): the window
    // adds only the side and bottom resize borders.
    let outer_w = client.width + 2 * frame_x(dpi);
    let outer_h = client.height + frame_y(dpi);
    let t = wide(title);
    // SAFETY: class registered above; strings live across the call.
    let h = unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
            CLASS,
            PCWSTR(t.as_ptr()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            outer_w,
            outer_h,
            None,
            None,
            Some(inst),
            None,
        )
    }
    .map_err(to_io)?;
    Ok(Hwnd::from(h))
}

/// The resize border height at `dpi` (frame plus padding).
pub fn frame_y(dpi: u32) -> i32 {
    // SAFETY: no pointers.
    unsafe {
        GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// The resize border width at `dpi`.
pub fn frame_x(dpi: u32) -> i32 {
    // SAFETY: no pointers.
    unsafe {
        GetSystemMetricsForDpi(SM_CXFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

fn set_attr<T>(h: Hwnd, attr: DWMWINDOWATTRIBUTE, v: &T) {
    // SAFETY: `v` points to a value of the size passed.
    unsafe {
        let _ = DwmSetWindowAttribute(
            h.raw(),
            attr,
            v as *const T as *const c_void,
            size_of::<T>() as u32,
        );
    }
}

/// The Windows 11 frame: the whole window is DWM's frame (so the backdrop
/// shows where our visuals are transparent and DWM draws the caption
/// buttons), with Mica, or a solid caption color, and dark or light
/// caption buttons. With `rtl` DWM puts its caption buttons at the left,
/// close first, as in the windows of a right-to-left Windows; the client
/// area stays as it is (`WS_EX_LAYOUTRTL` would mirror its coordinates).
pub fn style_frame(h: Hwnd, dark: bool, caption_color: Option<u32>, rtl: bool) {
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    // SAFETY: `margins` is a valid pointer for the call.
    unsafe {
        let _ = DwmExtendFrameIntoClientArea(h.raw(), &margins);
    }
    set_attr(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL::from(dark));
    set_attr(h, DWMWA_NONCLIENT_RTL_LAYOUT, &BOOL::from(rtl));
    let backdrop = if caption_color.is_some() {
        DWMSBT_NONE
    } else {
        DWMSBT_MAINWINDOW
    };
    set_attr(h, DWMWA_SYSTEMBACKDROP_TYPE, &backdrop);
    // COLORREF is 0x00BBGGRR; without a color, DWM's default
    // (`DWMWA_COLOR_DEFAULT`), so a window whose app color goes away gets
    // the Windows style back.
    let c = match caption_color {
        Some(rgb) => COLORREF(((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)),
        None => COLORREF(0xFFFF_FFFF),
    };
    set_attr(h, DWMWA_CAPTION_COLOR, &c);
}

/// The caption buttons' rectangle in client coordinates.
pub fn caption_button_bounds(h: Hwnd) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: `r` is a valid out pointer of the size passed.
    unsafe {
        DwmGetWindowAttribute(
            h.raw(),
            DWMWA_CAPTION_BUTTON_BOUNDS,
            &mut r as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
        .ok()?;
    }
    // DWM counts from the window's edge, the client area starts after the
    // resize border.
    let inset = client_origin(h).0 - window_rect(h).left;
    Some(Rect::new(r.left - inset, r.top, r.right - inset, r.bottom))
}

/// Whether DWM has the window's caption buttons at the left
/// ([`style_frame`] with `rtl`); of a window of another process too.
pub fn caption_mirrored(h: Hwnd) -> bool {
    caption_button_bounds(h)
        .is_some_and(|b| b.width() > 0 && b.left.abs() < (client_size(h).width - b.right).abs())
}

/// Whether DWM draws the window's frame (its caption buttons) dark.
pub fn dark_frame(h: Hwnd) -> bool {
    let mut v = BOOL(0);
    // SAFETY: `v` is a valid out pointer of the size passed.
    let r = unsafe {
        DwmGetWindowAttribute(
            h.raw(),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &mut v as *mut BOOL as *mut c_void,
            size_of::<BOOL>() as u32,
        )
    };
    r.is_ok() && v.as_bool()
}

/// The caption button (`HTMINBUTTON`, `HTMAXBUTTON` or `HTCLOSE`) at a
/// client point, from the bounds DWM reports.
///
/// `DwmDefWindowProc` answers `WM_NCHITTEST` for its buttons only while
/// the window is restored: a maximized window, whose client area starts
/// below the screen edge (see [`nccalcsize`]), gets no answer and the
/// buttons would be caption. The window style is always
/// `WS_OVERLAPPEDWINDOW`, so DWM shows the three buttons, of equal width,
/// in this order, or in the opposite one when they are at the left.
pub fn caption_button_at(h: Hwnd, x: i32, y: i32) -> Option<isize> {
    const HTMINBUTTON: isize = 8;
    const HTMAXBUTTON: isize = 9;
    const HTCLOSE: isize = 20;
    let b = caption_button_bounds(h)?;
    if b.width() < 3 || x < b.left || x >= b.right || y < b.top || y >= b.bottom {
        return None;
    }
    let i = (x - b.left) * 3 / b.width();
    Some(match if caption_mirrored(h) { 2 - i } else { i } {
        0 => HTMINBUTTON,
        1 => HTMAXBUTTON,
        _ => HTCLOSE,
    })
}

/// DWM's handling of caption button messages (hover, press, snap layouts).
pub fn dwm_def_window_proc(m: Msg) -> Option<isize> {
    let mut r = LRESULT(0);
    // SAFETY: forwarding a message as received; `r` is a valid out pointer.
    let handled = unsafe {
        DwmDefWindowProc(
            m.hwnd.raw(),
            m.msg,
            WPARAM(m.wparam),
            LPARAM(m.lparam),
            &mut r,
        )
    };
    handled.as_bool().then_some(r.0)
}

pub fn def_window_proc(m: Msg) -> isize {
    // SAFETY: forwarding a message as received.
    unsafe { DefWindowProcW(m.hwnd.raw(), m.msg, WPARAM(m.wparam), LPARAM(m.lparam)).0 }
}

/// `WM_NCCALCSIZE` with `wParam` TRUE: the standard frame on the sides and
/// bottom, the caption in the client area. A maximized window keeps its
/// top below the screen edge.
pub fn nccalcsize(m: Msg) -> isize {
    // SAFETY: for WM_NCCALCSIZE with wParam TRUE, lParam points to a
    // NCCALCSIZE_PARAMS owned by the caller for the duration of the call.
    unsafe {
        let p = m.lparam as *mut NCCALCSIZE_PARAMS;
        let top = (*p).rgrc[0].top;
        DefWindowProcW(m.hwnd.raw(), m.msg, WPARAM(m.wparam), LPARAM(m.lparam));
        let maximized = IsZoomed(m.hwnd.raw()).as_bool();
        (*p).rgrc[0].top = top + if maximized { frame_y(dpi(m.hwnd)) } else { 0 };
    }
    0
}

/// Sets the minimum track size in `WM_GETMINMAXINFO` from a minimum client
/// size.
pub fn set_min_track_size(m: Msg, min_client: Size) {
    let d = dpi(m.hwnd);
    let w = min_client.width + 2 * frame_x(d);
    let h = min_client.height + frame_y(d);
    // SAFETY: for WM_GETMINMAXINFO, lParam points to a MINMAXINFO owned by
    // the caller for the duration of the call.
    unsafe {
        let p = m.lparam as *mut MINMAXINFO;
        (*p).ptMinTrackSize = POINT { x: w, y: h };
    }
}

/// The rectangle `WM_DPICHANGED` suggests.
pub fn dpi_changed_rect(m: Msg) -> Rect {
    // SAFETY: for WM_DPICHANGED, lParam points to a RECT owned by the
    // caller for the duration of the call.
    let r = unsafe { *(m.lparam as *const RECT) };
    Rect::new(r.left, r.top, r.right, r.bottom)
}

pub fn dpi(h: Hwnd) -> u32 {
    // SAFETY: no pointers; 0 for an invalid window.
    let d = unsafe { GetDpiForWindow(h.raw()) };
    if d == 0 { 96 } else { d }
}

pub fn is_maximized(h: Hwnd) -> bool {
    // SAFETY: no pointers.
    unsafe { IsZoomed(h.raw()).as_bool() }
}

pub fn is_minimized(h: Hwnd) -> bool {
    // SAFETY: no pointers.
    unsafe { IsIconic(h.raw()).as_bool() }
}

/// The client size.
pub fn client_size(h: Hwnd) -> Size {
    let mut r = RECT::default();
    // SAFETY: valid out pointer.
    unsafe {
        let _ = GetClientRect(h.raw(), &mut r);
    }
    Size::new(r.right - r.left, r.bottom - r.top)
}

/// The client's top left corner in screen coordinates.
pub fn client_origin(h: Hwnd) -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: valid in/out pointer.
    unsafe {
        let _ = ClientToScreen(h.raw(), &mut p);
    }
    (p.x, p.y)
}

pub fn screen_to_client(h: Hwnd, x: i32, y: i32) -> (i32, i32) {
    let mut p = POINT { x, y };
    // SAFETY: valid in/out pointer.
    unsafe {
        let _ = ScreenToClient(h.raw(), &mut p);
    }
    (p.x, p.y)
}

/// A monitor: its rectangle and work area in screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub handle: isize,
    pub rect: Rect,
    pub work: Rect,
}

pub fn monitor_of(h: Hwnd) -> Monitor {
    // SAFETY: no pointers.
    monitor_info(unsafe { MonitorFromWindow(h.raw(), MONITOR_DEFAULTTONEAREST) })
}

/// The monitor at a point in screen coordinates, or the nearest one.
pub fn monitor_at(x: i32, y: i32) -> Monitor {
    // SAFETY: no pointers.
    monitor_info(unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) })
}

/// A monitor's effective DPI (96 when Windows does not say).
pub fn monitor_dpi(monitor: isize) -> u32 {
    let (mut x, mut y) = (0u32, 0u32);
    // SAFETY: valid out pointers; a stale handle fails and gives 96.
    let r = unsafe {
        GetDpiForMonitor(
            HMONITOR(monitor as *mut c_void),
            MDT_EFFECTIVE_DPI,
            &mut x,
            &mut y,
        )
    };
    if r.is_ok() && x > 0 { x } else { 96 }
}

fn monitor_info(m: HMONITOR) -> Monitor {
    // SAFETY: valid out pointer with cbSize set.
    unsafe {
        let mut i = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(m, &mut i);
        let r = |r: RECT| Rect::new(r.left, r.top, r.right, r.bottom);
        Monitor {
            handle: m.0 as isize,
            rect: r(i.rcMonitor),
            work: r(i.rcWork),
        }
    }
}

/// Moves and sizes the window (outer rectangle in screen coordinates).
pub fn set_window_rect(h: Hwnd, r: Rect) {
    // SAFETY: no pointers.
    unsafe {
        let _ = SetWindowPos(
            h.raw(),
            None,
            r.left,
            r.top,
            r.width(),
            r.height(),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Resizes the window so its client area has `client` size.
pub fn set_client_size(h: Hwnd, client: Size) {
    let d = dpi(h);
    let w = client.width + 2 * frame_x(d);
    let ht = client.height + frame_y(d);
    // SAFETY: no pointers.
    unsafe {
        let _ = SetWindowPos(
            h.raw(),
            None,
            0,
            0,
            w,
            ht,
            SWP_NOZORDER | SWP_NOMOVE | SWP_NOACTIVATE,
        );
    }
}

/// Centers the window on its monitor's work area.
pub fn center_on_monitor(h: Hwnd) {
    let mut r = RECT::default();
    // SAFETY: valid out pointer.
    unsafe {
        let _ = GetWindowRect(h.raw(), &mut r);
    }
    let size = Size::new(r.right - r.left, r.bottom - r.top);
    let c = monitor_of(h).work.center(size);
    set_window_rect(h, c);
}

pub fn show(h: Hwnd, activate: bool) {
    // SAFETY: no pointers.
    unsafe {
        let _ = ShowWindow(h.raw(), if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if activate {
            let _ = SetForegroundWindow(h.raw());
        }
    }
}

/// Whether `h` is a window (of any process).
pub fn is_window(h: Hwnd) -> bool {
    // SAFETY: no pointers; any value is accepted.
    unsafe { IsWindow(Some(h.raw())).as_bool() }
}

/// Whether the window `h` belongs to the process `pid`.
pub fn is_window_of(h: Hwnd, pid: u32) -> bool {
    let mut owner = 0u32;
    // SAFETY: valid out pointer.
    let thread = unsafe { GetWindowThreadProcessId(h.raw(), Some(&mut owner)) };
    thread != 0 && owner == pid
}

/// Whether `h` is the foreground window.
pub fn is_foreground(h: Hwnd) -> bool {
    // SAFETY: no pointers.
    unsafe { GetForegroundWindow() == h.raw() }
}

/// Shows the window without activating it, directly above `other` in
/// the z order.
pub fn show_above(h: Hwnd, other: Hwnd) {
    // SAFETY: no pointers.
    unsafe {
        let above = GetWindow(other.raw(), GW_HWNDPREV)
            .ok()
            .filter(|a| !a.is_invalid() && *a != h.raw())
            .unwrap_or(HWND_TOP);
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        // The window above `other` can belong to a process this one may
        // not place windows against (a low-integrity app window over a
        // starting window of sysd or the launcher, ADR 0172): the top of
        // the z order is above `other` too, and showing it is what counts.
        if SetWindowPos(h.raw(), Some(above), 0, 0, 0, 0, flags).is_err()
            && SetWindowPos(h.raw(), Some(HWND_TOP), 0, 0, 0, 0, flags).is_err()
        {
            let _ = ShowWindow(h.raw(), SW_SHOWNOACTIVATE);
        }
    }
}

/// Shows the window minimized, without activating it.
pub fn show_minimized(h: Hwnd) {
    // SAFETY: no pointers.
    unsafe {
        let _ = ShowWindow(h.raw(), SW_SHOWMINNOACTIVE);
    }
}

pub fn set_title(h: Hwnd, title: &str) {
    let t = wide(title);
    // SAFETY: the string lives across the call.
    unsafe {
        let _ = SetWindowTextW(h.raw(), PCWSTR(t.as_ptr()));
    }
}

pub fn destroy(h: Hwnd) {
    // SAFETY: no pointers; must run on the window's thread (callers do).
    unsafe {
        let _ = DestroyWindow(h.raw());
    }
}

pub fn validate(h: Hwnd) {
    // SAFETY: no pointers.
    unsafe {
        let _ = ValidateRect(Some(h.raw()), None);
    }
}

pub fn post(h: Hwnd, msg: u32) {
    // SAFETY: no pointers.
    unsafe {
        let _ = PostMessageW(Some(h.raw()), msg, WPARAM(0), LPARAM(0));
    }
}

pub fn maximize(h: Hwnd) {
    // SAFETY: no pointers.
    unsafe {
        let _ = ShowWindow(h.raw(), SW_MAXIMIZE);
    }
}

pub fn restore(h: Hwnd) {
    // SAFETY: no pointers.
    unsafe {
        let _ = ShowWindow(h.raw(), SW_RESTORE);
    }
}

pub fn current_thread_id() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetCurrentThreadId() }
}

/// Removes one queued thread message `msg` of this thread; true if there
/// was one (tests of code that posts thread messages).
pub fn take_thread_message(msg: u32) -> bool {
    let mut m = MSG::default();
    // SAFETY: `m` is a valid out pointer; only `msg` is removed.
    unsafe { PeekMessageW(&mut m, Some(HWND(-1isize as *mut _)), msg, msg, PM_REMOVE).as_bool() }
}

pub fn post_thread(thread: u32, msg: u32) -> bool {
    // SAFETY: no pointers.
    unsafe { PostThreadMessageW(thread, msg, WPARAM(0), LPARAM(0)).is_ok() }
}

/// Runs one message; `thread_msg` gets messages without a window. Returns
/// false on `WM_QUIT`.
pub fn pump_one(thread_msg: &mut dyn FnMut(u32)) -> bool {
    let mut m = MSG::default();
    // SAFETY: `m` is a valid out pointer.
    let r = unsafe { GetMessageW(&mut m, None, 0, 0) };
    if r.0 <= 0 {
        return false;
    }
    if m.hwnd.0.is_null() {
        thread_msg(m.message);
        return true;
    }
    // SAFETY: a message just retrieved.
    unsafe {
        let _ = TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    true
}

/// Creates the thread's message queue, so other threads can post to it.
pub fn ensure_queue() {
    let mut m = MSG::default();
    // SAFETY: `m` is a valid out pointer; nothing is removed.
    unsafe {
        let _ = PeekMessageW(&mut m, None, WM_USER, WM_USER, PM_NOREMOVE);
    }
}

/// True when the next queued keyboard message is right Alt with the given
/// message time: Windows sends a fake left Ctrl before AltGr.
pub fn next_is_altgr(time: u32) -> bool {
    let mut m = MSG::default();
    // SAFETY: `m` is a valid out pointer; nothing is removed.
    let found = unsafe { PeekMessageW(&mut m, None, WM_KEYFIRST, WM_KEYLAST, PM_NOREMOVE) };
    found.as_bool()
        && m.time == time
        && matches!(m.message, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP)
        && m.wParam.0 == 0x12 // VK_MENU
        && (m.lParam.0 >> 24) & 1 == 1
}

/// The window's outer rectangle in screen coordinates.
pub fn window_rect(h: Hwnd) -> Rect {
    let mut r = RECT::default();
    // SAFETY: valid out pointer.
    unsafe {
        let _ = GetWindowRect(h.raw(), &mut r);
    }
    Rect::new(r.left, r.top, r.right, r.bottom)
}

/// Removes the resize border (non-resizable apps) or restores it.
pub fn set_resizable(h: Hwnd, resizable: bool) {
    // SAFETY: no pointers; the style change is applied with SWP_FRAMECHANGED.
    unsafe {
        let style = GetWindowLongPtrW(h.raw(), GWL_STYLE);
        let thick = WS_THICKFRAME.0 as isize;
        let new = if resizable {
            style | thick
        } else {
            style & !thick
        };
        SetWindowLongPtrW(h.raw(), GWL_STYLE, new);
        let _ = SetWindowPos(
            h.raw(),
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

pub fn is_resizable(h: Hwnd) -> bool {
    // SAFETY: no pointers.
    unsafe { GetWindowLongPtrW(h.raw(), GWL_STYLE) & WS_THICKFRAME.0 as isize != 0 }
}

/// Keeps the window above others (screen captures in tests).
pub fn set_topmost(h: Hwnd, on: bool) {
    let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    // SAFETY: no pointers.
    unsafe {
        let _ = SetWindowPos(
            h.raw(),
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

pub fn set_timer(h: Hwnd, id: usize, ms: u32) {
    // SAFETY: no callback; WM_TIMER goes to the window.
    unsafe {
        SetTimer(Some(h.raw()), id, ms, None);
    }
}

pub fn kill_timer(h: Hwnd, id: usize) {
    // SAFETY: no pointers.
    unsafe {
        let _ = KillTimer(Some(h.raw()), id);
    }
}

/// Puts the item `id` (a `WM_SYSCOMMAND` id) with `text` at the end of
/// the window menu, after a separator, or takes it out (`None`). Used for
/// the joystick's "Set stick position" (ADR 0228) and "Report a problem"
/// (ADR 0261).
pub fn set_menu_item(h: Hwnd, id: usize, text: Option<&str>) {
    // SAFETY: the menu handle is the window's own (or none); the text is a
    // NUL-terminated wide string that lives across the call.
    unsafe {
        let menu = GetSystemMenu(h.raw(), false);
        if menu.is_invalid() {
            return;
        }
        // The item and its separator (the next id).
        let _ = DeleteMenu(menu, id as u32, MF_BYCOMMAND);
        let _ = DeleteMenu(menu, id as u32 + 1, MF_BYCOMMAND);
        if let Some(t) = text {
            let t = wide(t);
            let _ = AppendMenuW(menu, MF_SEPARATOR, id + 1, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(t.as_ptr()));
        }
    }
}

/// The id of the window menu's item with `text` (tests).
pub fn menu_item(h: Hwnd, text: &str) -> Option<usize> {
    // SAFETY: the menu handle is the window's own (or none); each text is
    // copied into a buffer whose length the slice gives.
    unsafe {
        let menu = GetSystemMenu(h.raw(), false);
        (0..GetMenuItemCount(Some(menu)).max(0)).find_map(|i| {
            let mut buf = [0u16; 128];
            let n = GetMenuStringW(menu, i as u32, Some(&mut buf), MF_BYPOSITION);
            (String::from_utf16_lossy(&buf[..n.max(0) as usize]) == text)
                .then(|| GetMenuItemID(menu, i) as usize)
        })
    }
}

/// Posts the choice of the window menu's item `id` (tests).
pub fn post_syscommand(h: Hwnd, id: usize) {
    // SAFETY: no pointers.
    unsafe {
        let _ = PostMessageW(Some(h.raw()), WM_SYSCOMMAND, WPARAM(id), LPARAM(0));
    }
}

/// Shows the crosshair cursor (choosing a point in the window).
pub fn set_cross_cursor() {
    // SAFETY: a system cursor; no pointers kept.
    unsafe {
        if let Ok(c) = LoadCursorW(None, IDC_CROSS) {
            SetCursor(Some(c));
        }
    }
}

pub fn quit() {
    // SAFETY: no pointers.
    unsafe { PostQuitMessage(0) };
}

/// Lock key states, from the thread's keyboard state.
pub fn locks() -> crate::input::keys::Locks {
    // SAFETY: no pointers.
    let on = |vk: u16| unsafe { GetKeyState(vk as i32) } & 1 != 0;
    crate::input::keys::Locks {
        caps: on(VK_CAPITAL.0),
        num: on(VK_NUMLOCK.0),
        scroll: on(VK_SCROLL.0),
    }
}

/// The time of the message being processed (tick count, ms).
pub fn message_time() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetMessageTime() as u32 }
}

/// Windows apps use the dark theme (Settings > Personalization > Colors).
pub fn apps_use_dark_theme() -> bool {
    let mut v = 1u32;
    let mut n = 4u32;
    // SAFETY: `v`/`n` are valid out pointers of the sizes given.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut c_void),
            Some(&mut n),
        )
    };
    r == ERROR_SUCCESS && v == 0
}

/// The PC has a touch screen.
pub fn has_touch() -> bool {
    // SAFETY: no pointers.
    unsafe { GetSystemMetrics(SM_MAXIMUMTOUCHES) > 0 }
}

/// Whether `lparam` of a `WM_SETTINGCHANGE` names the theme setting.
pub fn is_theme_change(lparam: isize) -> bool {
    if lparam == 0 {
        return false;
    }
    // SAFETY: for WM_SETTINGCHANGE, a non-null lParam is a NUL-terminated
    // string owned by the sender for the duration of the call.
    let s = unsafe { PCWSTR(lparam as *const u16).to_string() }.unwrap_or_default();
    s == "ImmersiveColorSet"
}

/// The process id of a process handle value of this process.
pub fn process_id(process: usize) -> u32 {
    // SAFETY: a query of a process handle this process holds.
    unsafe {
        windows::Win32::System::Threading::GetProcessId(windows::Win32::Foundation::HANDLE(
            process as *mut c_void,
        ))
    }
}

/// Makes `child`, a top-level window of process `pid`, a child window of
/// `parent` (a WebView's window in its task window, ADR 0116). The app
/// cannot do this itself: its AppContainer process may not create or
/// attach windows under a window of a higher integrity level, while sysd
/// may. Refused when the window is not a top-level window of `pid`, or
/// when its thread does not answer within a second (reparenting sends it
/// messages, and this thread must not hang on a stuck app).
pub fn adopt_child(parent: Hwnd, child: isize, pid: u32) -> io::Result<()> {
    let c = HWND(child as *mut c_void);
    // SAFETY: window queries and changes with a handle the app named;
    // every call fails harmlessly on a stale or foreign handle, which the
    // checks before the change rule out.
    unsafe {
        if !IsWindow(Some(c)).as_bool() {
            return Err(io::Error::other("not a window"));
        }
        let mut owner = 0u32;
        GetWindowThreadProcessId(c, Some(&mut owner));
        if owner != pid || pid == 0 {
            return Err(io::Error::other(format!(
                "the window belongs to process {owner}, not the app's ({pid})"
            )));
        }
        if GetAncestor(c, GA_PARENT) != GetDesktopWindow() {
            return Err(io::Error::other("not a top-level window"));
        }
        let mut r = 0usize;
        if SendMessageTimeoutW(
            c,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            1000,
            Some(&mut r),
        )
        .0 == 0
        {
            return Err(io::Error::other("the window's thread does not answer"));
        }
        let style = GetWindowLongW(c, GWL_STYLE) as u32;
        let style = (style & !WS_POPUP.0) | WS_CHILD.0 | WS_CLIPSIBLINGS.0;
        SetWindowLongW(c, GWL_STYLE, style as i32);
        SetParent(c, Some(parent.raw())).map_err(to_io)?;
    }
    Ok(())
}

/// Whether `h` is a child window (at any depth) of `parent`.
pub fn is_descendant(parent: Hwnd, h: isize) -> bool {
    // SAFETY: a query with two window handles; no pointers.
    h != 0 && unsafe { IsChild(parent.raw(), HWND(h as *mut c_void)) }.as_bool()
}

/// Takes the keyboard focus back from a child window (an app's WebView,
/// ADR 0116) when the user clicks the task window's own content.
pub fn focus_from_children(h: Hwnd) {
    // SAFETY: focus queries and a focus change of this thread's window;
    // the child shares this thread's input state.
    unsafe {
        let f = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus();
        if !f.is_invalid() && f != h.raw() && IsChild(h.raw(), f).as_bool() {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(h.raw()));
        }
    }
}

/// The first child window (at any depth) of `parent` whose class name is
/// `class` (tests: the window of an app's WebView).
pub fn find_descendant(parent: Hwnd, class: &str) -> Option<isize> {
    struct Find {
        class: Vec<u16>,
        found: isize,
    }
    extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the `Find` of the enumeration below, alive for
        // its duration; the buffer is as large as the length passed.
        unsafe {
            let f = &mut *(lp.0 as *mut Find);
            let mut buf = [0u16; 256];
            let n = GetClassNameW(h, &mut buf) as usize;
            if buf[..n] == f.class[..] {
                f.found = h.0 as isize;
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut f = Find {
        class: class.encode_utf16().collect(),
        found: 0,
    };
    // SAFETY: the callback only uses `f`, which outlives the call.
    unsafe {
        let _ = EnumChildWindows(
            Some(parent.raw()),
            Some(each),
            LPARAM(&mut f as *mut Find as isize),
        );
    }
    (f.found != 0).then_some(f.found)
}

/// The window with the keyboard focus in the thread that owns `h`, when
/// it has one (tests: where an app's WebView takes keys).
pub fn thread_focus(h: Hwnd) -> Option<isize> {
    // SAFETY: queries with a window handle and an initialized struct of
    // the size given.
    unsafe {
        let tid = GetWindowThreadProcessId(h.raw(), None);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(tid, &mut info).ok()?;
        (!info.hwndFocus.is_invalid()).then_some(info.hwndFocus.0 as isize)
    }
}

/// The window's visible rectangle in screen coordinates: without the
/// invisible resize borders DWM adds around it (the outer rectangle when
/// DWM does not answer).
pub fn visible_rect(h: Hwnd) -> Rect {
    let mut r = RECT::default();
    // SAFETY: a valid out structure of the attribute's size.
    let ok = unsafe {
        DwmGetWindowAttribute(
            h.raw(),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if ok && r.right > r.left && r.bottom > r.top {
        Rect::new(r.left, r.top, r.right, r.bottom)
    } else {
        window_rect(h)
    }
}

/// Windows' accent color as 0xRRGGBB (the one window borders use), if
/// DWM gives it.
pub fn accent_color() -> Option<u32> {
    let mut c = 0u32;
    let mut opaque = BOOL(0);
    // SAFETY: valid out pointers.
    unsafe { DwmGetColorizationColor(&mut c, &mut opaque) }.ok()?;
    Some(c & 0x00FF_FFFF)
}

/// The top-level window at a screen point (tests: whether a window is
/// uncovered there).
pub fn window_at(x: i32, y: i32) -> Option<isize> {
    // SAFETY: lookups with a point and the handle they return.
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.is_invalid() {
            return None;
        }
        let root = GetAncestor(h, GA_ROOT);
        (!root.is_invalid()).then_some(root.0 as isize)
    }
}

/// The work area of the monitor nearest to a screen point.
pub fn work_area_at(x: i32, y: i32) -> Rect {
    monitor_at(x, y).work
}

/// A client rectangle in screen coordinates.
pub fn client_to_screen(h: Hwnd, r: Rect) -> Rect {
    let (ox, oy) = client_origin(h);
    r.offset(ox, oy)
}

const CAPTURE_CLASS: PCWSTR = w!("Andruna.CaptureHost");

extern "system" fn plain_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: forwarding the message as received.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Cloaks or uncloaks a window (`DWMWA_CLOAK`): a cloaked window is not
/// displayed, but DWM still composes it for [`super::capture::window`],
/// as it does for the windows of another virtual desktop.
pub fn set_cloaked(h: Hwnd, cloaked: bool) -> io::Result<()> {
    let v = BOOL::from(cloaked);
    // SAFETY: a BOOL of the size passed.
    unsafe {
        DwmSetWindowAttribute(
            h.raw(),
            windows::Win32::Graphics::Dwm::DWMWA_CLOAK,
            &v as *const BOOL as *const c_void,
            size_of::<BOOL>() as u32,
        )
    }
    .map_err(to_io)
}

/// A window that is never seen and never takes focus, for composing a
/// minimized task window's content off screen (ADR 0164): a cloaked
/// borderless tool window (no taskbar button, no Alt+Tab entry), shown
/// without activation so that DWM composes it.
pub fn create_capture_host(size: Size) -> io::Result<Hwnd> {
    // SAFETY: the module handle of this executable.
    let inst: HINSTANCE = unsafe { GetModuleHandleW(None) }.map_err(to_io)?.into();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(plain_wndproc),
        hInstance: inst,
        lpszClassName: CAPTURE_CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is fully initialized; registering twice fails harmlessly.
    unsafe { RegisterClassExW(&wc) };
    // SAFETY: class registered above.
    let h = unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            CAPTURE_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            size.width.max(1),
            size.height.max(1),
            None,
            None,
            Some(inst),
            None,
        )
    }
    .map_err(to_io)?;
    let h = Hwnd::from(h);
    if let Err(e) = set_cloaked(h, true) {
        destroy(h);
        return Err(e);
    }
    // SAFETY: no pointers.
    unsafe {
        let _ = ShowWindow(h.raw(), SW_SHOWNOACTIVATE);
    }
    Ok(h)
}

/// The client size the window has when restored (its normal position),
/// whatever its state now.
pub fn restored_client_size(h: Hwnd) -> Size {
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: a valid out pointer with its length set.
    if unsafe { GetWindowPlacement(h.raw(), &mut p) }.is_err() {
        return client_size(h);
    }
    let r = p.rcNormalPosition;
    let d = dpi(h);
    Size::new(
        (r.right - r.left - 2 * frame_x(d)).max(1),
        (r.bottom - r.top - frame_y(d)).max(1),
    )
}

/// The window Windows has in the foreground, and where the cursor is
/// (tests check that driving a window changes neither).
pub fn foreground_and_cursor() -> (isize, (i32, i32)) {
    let mut p = POINT::default();
    // SAFETY: a valid out pointer.
    unsafe {
        let _ = GetCursorPos(&mut p);
        (GetForegroundWindow().0 as isize, (p.x, p.y))
    }
}

/// The window's answer to `WM_NCHITTEST` at a screen point (tests).
pub fn nc_hit_test(h: Hwnd, x: i32, y: i32) -> isize {
    let l = (((y as u16 as u32) << 16) | x as u16 as u32) as i32 as isize;
    // SAFETY: no pointers; the window's thread handles the message.
    unsafe { SendMessageW(h.raw(), WM_NCHITTEST, None, Some(LPARAM(l))).0 }
}

/// The screen rectangles of the visible child windows of `h` (direct
/// children, such as an app's WebView windows), each cut to its window
/// region when it has one (tests: what covers the task window).
pub fn shown_child_rects(h: Hwnd) -> Vec<Rect> {
    let mut out = Vec::new();
    // SAFETY: window queries with handles Windows returned and out
    // pointers to initialized locals.
    unsafe {
        let mut c = GetWindow(h.raw(), GW_CHILD).unwrap_or_default();
        while !c.is_invalid() {
            if IsWindowVisible(c).as_bool() {
                let mut r = RECT::default();
                if GetWindowRect(c, &mut r).is_ok() {
                    let mut rect = Rect::new(r.left, r.top, r.right, r.bottom);
                    let mut b = RECT::default();
                    // SIMPLEREGION (2) or COMPLEXREGION (3): the region's
                    // bounding box, in window coordinates.
                    if GetWindowRgnBox(c, &mut b).0 >= 2 {
                        rect = Rect::new(
                            rect.left.max(r.left + b.left),
                            rect.top.max(r.top + b.top),
                            rect.right.min(r.left + b.right),
                            rect.bottom.min(r.top + b.bottom),
                        );
                    }
                    if rect.left < rect.right && rect.top < rect.bottom {
                        out.push(rect);
                    }
                }
            }
            c = GetWindow(c, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    out
}
