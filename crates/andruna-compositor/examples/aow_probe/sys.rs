//! The Windows calls of the probe that the compositor's wrappers do not
//! cover. All `unsafe` code of the probe is in this module.

use std::ffi::c_void;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use andruna_compositor::sys::win::Hwnd;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Security::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Input::Ime::{ImmGetContext, ImmReleaseContext};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::TextServices::{CLSID_TF_ThreadMgr, ITfThreadMgr};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, Ref, Result, implement, w};

/// `CF_UNICODETEXT`.
pub const CF_TEXT: u32 = 13;
/// `CF_DIB`.
pub const CF_IMAGE: u32 = 8;

fn to_io(e: windows::core::Error) -> io::Error {
    io::Error::other(e)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

/// The integrity level of this process (the last subauthority of its
/// integrity SID: 0x1000 low, 0x2000 medium, 0x3000 high).
pub fn integrity_rid() -> io::Result<u32> {
    let mut token = HANDLE::default();
    // SAFETY: a valid out pointer; the token is closed below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.map_err(to_io)?;
    let mut buf = [0u64; 16];
    let mut len = 0u32;
    // SAFETY: the buffer is 128 bytes, aligned for the structure, and its
    // size is the length passed; the token is open.
    let r = unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut len,
        )
    };
    // SAFETY: the token opened above, closed once.
    unsafe {
        let _ = CloseHandle(token);
    }
    r.map_err(to_io)?;
    // SAFETY: on success the buffer starts with a TOKEN_MANDATORY_LABEL
    // whose SID lies in the same buffer; a valid SID has a subauthority
    // count and that many subauthorities.
    unsafe {
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let n = *GetSidSubAuthorityCount(sid);
        if n == 0 {
            return Err(io::Error::other("an integrity SID without a level"));
        }
        Ok(*GetSidSubAuthority(sid, u32::from(n) - 1))
    }
}

fn dwm_set<T>(h: Hwnd, attr: DWMWINDOWATTRIBUTE, v: &T) -> io::Result<()> {
    // SAFETY: `v` points to a value of the size passed.
    unsafe {
        DwmSetWindowAttribute(
            h.raw(),
            attr,
            v as *const T as *const c_void,
            size_of::<T>() as u32,
        )
    }
    .map_err(to_io)
}

/// `DWMWA_USE_IMMERSIVE_DARK_MODE`.
pub fn dwm_dark(h: Hwnd, dark: bool) -> io::Result<()> {
    dwm_set(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL::from(dark))
}

/// `DWMWA_SYSTEMBACKDROP_TYPE`: Mica.
pub fn dwm_mica(h: Hwnd) -> io::Result<()> {
    dwm_set(h, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_MAINWINDOW)
}

/// `DWMWA_CAPTION_COLOR`: a color as 0xRRGGBB, or DWM's default.
pub fn dwm_caption_color(h: Hwnd, rgb: Option<u32>) -> io::Result<()> {
    let c = match rgb {
        Some(rgb) => COLORREF(((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)),
        None => COLORREF(0xFFFF_FFFF),
    };
    dwm_set(h, DWMWA_CAPTION_COLOR, &c)
}

/// Lets process `pid` take the foreground, if this process may.
pub fn allow_foreground(pid: u32) -> io::Result<()> {
    // SAFETY: no pointers.
    unsafe { AllowSetForegroundWindow(pid) }.map_err(to_io)
}

/// Sends a message and waits up to two seconds for the answer.
pub fn send(h: isize, msg: u32, wparam: usize, lparam: isize) -> io::Result<isize> {
    let mut r = 0usize;
    // SAFETY: no pointers in the parameters; `r` is a valid out pointer.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd(h),
            msg,
            WPARAM(wparam),
            LPARAM(lparam),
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

/// Posts a message.
pub fn post(h: isize, msg: u32, wparam: usize) -> io::Result<()> {
    // SAFETY: no pointers in the parameters.
    unsafe { PostMessageW(Some(hwnd(h)), msg, WPARAM(wparam), LPARAM(0)) }.map_err(to_io)
}

/// Lets processes of a lower integrity level send `msg` to window `h` of
/// this process (`ChangeWindowMessageFilterEx`).
pub fn allow_message(h: isize, msg: u32) -> io::Result<()> {
    // SAFETY: a window of this thread; no change structure.
    unsafe { ChangeWindowMessageFilterEx(hwnd(h), msg, MSGFLT_ALLOW, None) }.map_err(to_io)
}

/// The window's extended style.
pub fn ex_style(h: isize) -> u32 {
    // SAFETY: no pointers; any handle is accepted.
    unsafe { GetWindowLongPtrW(hwnd(h), GWL_EXSTYLE) as u32 }
}

/// Whether the window is visible.
pub fn is_visible(h: isize) -> bool {
    // SAFETY: no pointers; any handle is accepted.
    unsafe { IsWindowVisible(hwnd(h)) }.as_bool()
}

static UPS: AtomicU32 = AtomicU32::new(0);

extern "system" fn launcher_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == super::WM_LAUNCHER_UP {
        UPS.fetch_add(1, Ordering::SeqCst);
        return LRESULT(wp.0 as isize + 1);
    }
    // SAFETY: forwarding the message as received.
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

/// A hidden top-level window of the launcher: what the probe's window
/// sends to, and the owner of what the launcher puts on the clipboard.
pub fn launcher_window() -> io::Result<isize> {
    // SAFETY: class registration and window creation with static strings
    // and this executable's module handle.
    unsafe {
        let inst = GetModuleHandleW(None).map_err(to_io)?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(launcher_proc),
            hInstance: inst.into(),
            lpszClassName: w!("Andruna.AowProbe.Launcher"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let h = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("Andruna.AowProbe.Launcher"),
            w!("Andruna S9 launcher"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .map_err(to_io)?;
        Ok(h.0 as isize)
    }
}

/// How many `WM_LAUNCHER_UP` messages the launcher's window received.
pub fn ups() -> u32 {
    UPS.load(Ordering::SeqCst)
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

/// Replaces the clipboard's content with the given formats; `owner` is a
/// window of this thread.
pub fn clip_write(owner: isize, items: &[(u32, &[u8])]) -> io::Result<()> {
    let _open = Clipboard::open(owner)?;
    // SAFETY: the clipboard is open.
    unsafe { EmptyClipboard() }.map_err(to_io)?;
    for (format, data) in items {
        // SAFETY: the memory is allocated, filled within its size and
        // handed to the clipboard, which owns it after a successful
        // SetClipboardData; on failure it is freed here.
        unsafe {
            let g = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)).map_err(to_io)?;
            let p = GlobalLock(g) as *mut u8;
            if p.is_null() {
                let _ = GlobalFree(Some(g));
                return Err(io::Error::last_os_error());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(g);
            if let Err(e) = SetClipboardData(*format, Some(HANDLE(g.0))) {
                let _ = GlobalFree(Some(g));
                return Err(to_io(e));
            }
        }
    }
    Ok(())
}

/// The bytes of a clipboard format (the whole memory object, which may be
/// longer than what was written), `None` when the clipboard has none.
pub fn clip_read(format: u32) -> io::Result<Option<Vec<u8>>> {
    let _open = Clipboard::open(0)?;
    // SAFETY: the clipboard is open; the handle stays owned by the
    // clipboard and is only read while locked, within its size.
    unsafe {
        if IsClipboardFormatAvailable(format).is_err() {
            return Ok(None);
        }
        let h = GetClipboardData(format).map_err(to_io)?;
        let g = HGLOBAL(h.0);
        let n = GlobalSize(g);
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return Err(io::Error::last_os_error());
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        let _ = GlobalUnlock(g);
        Ok(Some(v))
    }
}

/// Whether the window has an input context (IMM32).
pub fn imm_context(h: Hwnd) -> bool {
    // SAFETY: no pointers; the context is released at once.
    unsafe {
        let c = ImmGetContext(h.raw());
        if c.is_invalid() {
            return false;
        }
        let _ = ImmReleaseContext(h.raw(), c);
        true
    }
}

/// Activates the Text Services Framework on this thread; the client id.
pub fn tsf_activate() -> io::Result<u32> {
    // SAFETY: COM calls in this thread's apartment with valid arguments.
    unsafe {
        let mgr: ITfThreadMgr =
            CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER).map_err(to_io)?;
        let id = mgr.Activate().map_err(to_io)?;
        let _ = mgr.Deactivate();
        Ok(id)
    }
}

/// Starts a jump list for `aumid` and drops it again; the number of items
/// the taskbar would show.
pub fn jump_list(aumid: &str) -> io::Result<u32> {
    let id = wide(aumid);
    // SAFETY: COM calls in this thread's apartment; the string and the
    // out value live across them.
    unsafe {
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER).map_err(to_io)?;
        list.SetAppID(PCWSTR(id.as_ptr())).map_err(to_io)?;
        let mut slots = 0u32;
        let _removed: IObjectArray = list.BeginList(&mut slots).map_err(to_io)?;
        let _ = list.AbortList();
        Ok(slots)
    }
}

/// The files of a data object (`CF_HDROP`).
fn files(data: Option<&IDataObject>) -> Vec<String> {
    let Some(data) = data else {
        return Vec::new();
    };
    let format = FORMATETC {
        // CF_HDROP.
        cfFormat: 15,
        ptd: std::ptr::null_mut(),
        // DVASPECT_CONTENT.
        dwAspect: 1,
        lindex: -1,
        // TYMED_HGLOBAL.
        tymed: 1,
    };
    // SAFETY: a valid format; the medium is ours and released below; for
    // TYMED_HGLOBAL with CF_HDROP its memory is a drop handle, read with
    // buffers of the lengths passed.
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else {
            return Vec::new();
        };
        let drop = HDROP(medium.u.hGlobal.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        let mut out = Vec::new();
        for i in 0..n {
            let mut buf = [0u16; 520];
            let len = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            out.push(String::from_utf16_lossy(&buf[..len.min(buf.len())]));
        }
        ReleaseStgMedium(&mut medium);
        out
    }
}

fn accept(effect: *mut DROPEFFECT) {
    if !effect.is_null() {
        // SAFETY: OLE passes a valid pointer for the call.
        unsafe { *effect = DROPEFFECT_COPY };
    }
}

/// The probe's drop target: prints what is dragged over and dropped on
/// the window.
#[implement(IDropTarget)]
struct DropTarget;

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        println!("E drag_enter files={}", files(data.as_ref()).len());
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
        println!("E drag_leave");
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let f = files(data.as_ref());
        println!(
            "E drop files={} first={}",
            f.len(),
            f.first().map_or("-", String::as_str)
        );
        accept(effect);
        Ok(())
    }
}

/// Initializes OLE on this thread and registers the window as a drop
/// target.
pub fn register_drop_target(h: Hwnd) -> io::Result<()> {
    let target: IDropTarget = DropTarget.into();
    // SAFETY: OLE calls on the window's thread with a live target, which
    // OLE keeps a reference to.
    unsafe {
        OleInitialize(None).map_err(|e| io::Error::other(format!("OleInitialize: {e}")))?;
        RegisterDragDrop(h.raw(), &target)
            .map_err(|e| io::Error::other(format!("RegisterDragDrop: {e}")))
    }
}

/// Drags `file` out of the window (the mouse button is down); returns the
/// drop effect the target chose (0: none).
pub fn drag_out(h: Hwnd, file: &Path) -> io::Result<u32> {
    let p = wide(&file.display().to_string());
    // SAFETY: shell calls on the window's thread; the path lives across
    // them.
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None::<&IBindCtx>).map_err(to_io)?;
        let data: IDataObject = item
            .BindToHandler(None::<&IBindCtx>, &BHID_DataObject)
            .map_err(to_io)?;
        let effect = SHDoDragDrop(Some(h.raw()), &data, None::<&IDropSource>, DROPEFFECT_COPY)
            .map_err(to_io)?;
        Ok(effect.0)
    }
}

/// Turns the mouse wheel by `delta` (120 is one notch) through Windows'
/// input stack: it goes to the window under the cursor.
pub fn wheel(delta: i32) -> io::Result<()> {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: one initialized INPUT of the size passed.
    let n = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    if n == 1 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
