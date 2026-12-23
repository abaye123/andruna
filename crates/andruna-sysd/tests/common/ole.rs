//! OLE drag and drop for tests of ADR 0241 and `examples/drag_probe`: a
//! data object with files or text, a drag source that drops by itself, and
//! a desktop of its own to do it on, where nobody sees it and the user's
//! mouse is not used.
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::GetClipboardFormatNameW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HRESULT, Ref, Result, implement, w};

fn fmt(cf: u16, tymed: TYMED) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: tymed.0 as u32,
    }
}

/// The name of the probe's own desktop: nothing on it is seen, and it works
/// while the session is locked.
const DESKTOP: windows::core::PCWSTR = w!("andruna-drag-probe");

/// Makes the probe's desktop, open to the contained child too; it lasts as
/// long as a process uses it.
pub fn make_desktop() {
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::System::StationsAndDesktops::{CreateDesktopW, DESKTOP_CONTROL_FLAGS};
    // SAFETY: a descriptor from a constant string, used during the call.
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:(A;;GA;;;WD)(A;;GA;;;AC)S:(ML;;NW;;;LW)"),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .unwrap();
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: FALSE,
        };
        let d = CreateDesktopW(
            DESKTOP,
            None,
            None,
            DESKTOP_CONTROL_FLAGS(0),
            GENERIC_ALL.0,
            Some(&sa),
        );
        println!("desktop {:?}", d.map(|_| ()));
    }
}

/// Puts this thread on the probe's desktop; its pixels are the screen's.
pub fn enter_desktop() {
    use windows::Win32::System::StationsAndDesktops::{
        DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, OpenDesktopW, SetThreadDesktop,
    };
    // SAFETY: before this thread has windows; the handle stays open.
    unsafe {
        windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let r = OpenDesktopW(
            DESKTOP,
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0).0,
        )
        .and_then(|d| SetThreadDesktop(d));
        if let Err(e) = r {
            println!("desktop: {e}");
        }
    }
}

/// Who calls the COM method being handled.
fn caller() -> String {
    // SAFETY: COM calls inside an incoming call; the token handle is closed.
    unsafe {
        if let Err(e) = CoImpersonateClient() {
            return format!("CoImpersonateClient: {e}");
        }
        let mut t = HANDLE::default();
        let r = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut t);
        let _ = CoRevertToSelf();
        if let Err(e) = r {
            return format!("OpenThreadToken: {e}");
        }
        let mut n = 0;
        let mut v = 0u32;
        let ac = GetTokenInformation(t, TokenIsAppContainer, Some((&raw mut v).cast()), 4, &mut n)
            .map(|()| v);
        let mut l = 0u32;
        let level = GetTokenInformation(
            t,
            TokenImpersonationLevel,
            Some((&raw mut l).cast()),
            4,
            &mut n,
        )
        .map(|()| l);
        let mut b = [0u64; 16];
        let il = GetTokenInformation(
            t,
            TokenIntegrityLevel,
            Some(b.as_mut_ptr().cast()),
            128,
            &mut n,
        )
        .map(|()| {
            let m = &*b.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
            *GetSidSubAuthority(m.Label.Sid, 0)
        });
        let _ = CloseHandle(t);
        format!("app_container={ac:?} integrity={il:x?} level={level:?}")
    }
}

fn describe(d: Ref<'_, IDataObject>) -> String {
    let Some(d) = d.as_ref() else {
        return "no data".into();
    };
    // SAFETY: OLE calls on the data object of the current call; the medium
    // is released.
    unsafe {
        let mut names = Vec::new();
        if let Ok(e) = d.EnumFormatEtc(DATADIR_GET.0 as u32) {
            let mut f = [FORMATETC::default()];
            while e.Next(&mut f, None) == S_OK {
                let mut b = [0u16; 64];
                let n = GetClipboardFormatNameW(u32::from(f[0].cfFormat), &mut b);
                names.push(if n > 0 {
                    String::from_utf16_lossy(&b[..n as usize])
                } else {
                    f[0].cfFormat.to_string()
                });
            }
        }
        let file = match d.GetData(&fmt(CF_HDROP.0, TYMED_HGLOBAL)) {
            Ok(mut m) => {
                let mut b = [0u16; 512];
                let n = DragQueryFileW(HDROP(m.u.hGlobal.0), 0, Some(&mut b));
                ReleaseStgMedium(&mut m);
                String::from_utf16_lossy(&b[..n as usize])
            }
            Err(e) => format!("{e}"),
        };
        format!("formats={names:?} file={file}")
    }
}

/// Drags that came over a plain drop target of this process.
pub static ENTERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[implement(IDropTarget)]
struct Target {
    overs: Cell<u32>,
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        d: Ref<'_, IDataObject>,
        _k: MODIFIERKEYS_FLAGS,
        _p: &POINTL,
        e: *mut DROPEFFECT,
    ) -> Result<()> {
        ENTERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        println!("enter by {}", caller());
        println!("enter {}", describe(d));
        // SAFETY: OLE's out pointer.
        unsafe { *e = DROPEFFECT_COPY };
        Ok(())
    }
    fn DragOver(&self, _k: MODIFIERKEYS_FLAGS, _p: &POINTL, e: *mut DROPEFFECT) -> Result<()> {
        self.overs.set(self.overs.get() + 1);
        // SAFETY: OLE's out pointer.
        unsafe { *e = DROPEFFECT_COPY };
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        println!("leave after {} overs", self.overs.get());
        Ok(())
    }
    fn Drop(
        &self,
        d: Ref<'_, IDataObject>,
        _k: MODIFIERKEYS_FLAGS,
        _p: &POINTL,
        e: *mut DROPEFFECT,
    ) -> Result<()> {
        println!("drop after {} overs by {}", self.overs.get(), caller());
        println!("drop {}", describe(d));
        // SAFETY: OLE's out pointer.
        unsafe { *e = DROPEFFECT_COPY };
        Ok(())
    }
}

extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: the default procedure.
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// A window under the pointer that takes drops, until it is killed.
pub fn target() {
    enter_desktop();
    // SAFETY: plain window and OLE calls on this thread.
    unsafe {
        OleInitialize(None).unwrap();
        let module = GetModuleHandleW(None).unwrap();
        let class = w!("Andruna.DragProbe");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let mut p = POINT::default();
        if let Err(e) = GetCursorPos(&mut p) {
            println!("GetCursorPos: {e}");
        }
        let h = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!("drag probe"),
            WS_POPUP,
            p.x.min(100) - 100,
            p.y.min(100) - 100,
            4000,
            3000,
            None,
            None,
            Some(module.into()),
            None,
        )
        .unwrap();
        SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let t: IDropTarget = Target {
            overs: Cell::new(0),
        }
        .into();
        println!("register {:?}", RegisterDragDrop(h, &t));
        println!("under the pointer: {}", WindowFromPoint(p) == h);
        println!("ready");
        let end = Instant::now() + Duration::from_secs(20);
        SetTimer(None, 0, 200, None);
        let mut m = MSG::default();
        while Instant::now() < end && GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    }
}

/// Files and text as a program that drags gives them.
#[implement(IDataObject)]
#[derive(Clone, Default)]
pub struct Data {
    pub files: Vec<String>,
    pub text: Option<String>,
    /// How long the program takes to give it: before the drop, and at it.
    pub slow: [Duration; 2],
    /// How long it hangs in its own code while it drags.
    pub hang: Duration,
}

/// The source of this process has let go.
static DROPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Data {
    pub fn files(files: &[&str]) -> Self {
        Self {
            files: files.iter().map(|f| f.to_string()).collect(),
            ..Self::default()
        }
    }

    pub fn text(text: &str) -> Self {
        Self {
            text: Some(text.into()),
            ..Self::default()
        }
    }

    fn formats(&self) -> Vec<FORMATETC> {
        let mut v = Vec::new();
        if !self.files.is_empty() {
            v.push(fmt(CF_HDROP.0, TYMED_HGLOBAL));
        }
        if self.text.is_some() {
            v.push(fmt(CF_UNICODETEXT.0, TYMED_HGLOBAL));
        }
        v
    }

    fn global(&self, cf: u16) -> HGLOBAL {
        let (head, chars): (usize, Vec<u16>) = if cf == CF_HDROP.0 {
            let mut v: Vec<u16> = Vec::new();
            for f in &self.files {
                v.extend(f.encode_utf16().chain([0]));
            }
            v.push(0);
            (size_of::<DROPFILES>(), v)
        } else {
            let t = self.text.as_deref().unwrap_or_default();
            (0, t.encode_utf16().chain([0]).collect())
        };
        // SAFETY: a new block, filled within its size.
        unsafe {
            let g = GlobalAlloc(GHND, head + chars.len() * 2).unwrap();
            let p = GlobalLock(g) as *mut u8;
            if head > 0 {
                (*p.cast::<DROPFILES>()).pFiles = head as u32;
                (*p.cast::<DROPFILES>()).fWide = BOOL(1);
            }
            std::ptr::copy_nonoverlapping(chars.as_ptr().cast(), p.add(head), chars.len() * 2);
            let _ = GlobalUnlock(g);
            g
        }
    }
}

impl IDataObject_Impl for Data_Impl {
    fn GetData(&self, f: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: OLE's in pointer.
        let cf = unsafe { (*f).cfFormat };
        if !self.formats().iter().any(|h| h.cfFormat == cf) {
            return Err(DV_E_FORMATETC.into());
        }
        let dropping = DROPPING.load(std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(self.slow[usize::from(dropping)]);
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 {
                hGlobal: self.global(cf),
            },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
        // SAFETY: OLE's in pointer.
        let cf = unsafe { (*f).cfFormat };
        if self.formats().iter().any(|h| h.cfFormat == cf) {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
        E_NOTIMPL
    }
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnumFormatEtc(&self, _: u32) -> Result<IEnumFORMATETC> {
        // SAFETY: the formats are copied by the shell's enumerator.
        unsafe { windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc(&self.formats()) }
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IDropSource)]
struct Source {
    since: Instant,
    calls: Cell<u32>,
    hang: Cell<Duration>,
}

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, _esc: BOOL, _k: MODIFIERKEYS_FLAGS) -> HRESULT {
        self.calls.set(self.calls.get() + 1);
        if self.since.elapsed() > Duration::from_millis(400) {
            std::thread::sleep(self.hang.take());
        }
        if self.since.elapsed() > Duration::from_millis(800) {
            println!("dropping after {} queries", self.calls.get());
            DROPPING.store(true, std::sync::atomic::Ordering::Relaxed);
            return DRAGDROP_S_DROP;
        }
        S_OK
    }
    fn GiveFeedback(&self, _e: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

fn class(h: HWND) -> String {
    let mut b = [0u16; 64];
    // SAFETY: a query of a window handle.
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

/// Drags `data` onto what is at 100, 100 of the probe's desktop.
pub fn source(data: Data) {
    enter_desktop();
    // SAFETY: OLE calls on this thread.
    unsafe {
        OleInitialize(None).unwrap();
        let hang = Cell::new(data.hang);
        let data: IDataObject = data.into();
        let src: IDropSource = Source {
            since: Instant::now(),
            calls: Cell::new(0),
            hang,
        }
        .into();
        let me = windows::Win32::System::Threading::GetCurrentThreadId();
        // Stands in for the messages of a mouse at 100, 100 (OLE goes by
        // their position), to the window OLE captures the mouse with, of
        // this thread only.
        std::thread::spawn(move || {
            enter_desktop();
            let mut last = String::new();
            for _ in 0..600 {
                std::thread::sleep(Duration::from_millis(50));
                let mut g = GUITHREADINFO {
                    cbSize: size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                let _ = GetGUIThreadInfo(me, &mut g);
                let at = WindowFromPoint(POINT { x: 100, y: 100 });
                let now = format!(
                    "capture {:?}, at the pointer {:?}",
                    class(g.hwndCapture),
                    class(at)
                );
                if now != last {
                    println!("{now}");
                    last = now;
                }
                if !g.hwndCapture.is_invalid() {
                    let _ = PostMessageW(
                        Some(g.hwndCapture),
                        WM_MOUSEMOVE,
                        WPARAM(1),
                        LPARAM(100 << 16 | 100),
                    );
                }
            }
        });
        let mut effect = DROPEFFECT_NONE;
        let r = DoDragDrop(&data, &src, DROPEFFECT_COPY, &mut effect);
        println!("DoDragDrop {r:?} effect={}", effect.0);
        println!("done");
    }
}

thread_local! {
    static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static START: Instant = Instant::now();
}

extern "system" fn on_event(
    _h: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _child: i32,
    thread: u32,
    _time: u32,
) {
    // Capture start and end, drag and drop, object drag.
    let drag = matches!(event, 0x0008 | 0x0009 | 0x000E | 0x000F | 0x8021..=0x8026);
    let window = matches!(event, 0x8000..=0x8003) && object == 0;
    if !drag && !window {
        return;
    }
    let mut b = [0u16; 64];
    // SAFETY: a query of a window handle.
    let n = unsafe { GetClassNameW(hwnd, &mut b) };
    let class = String::from_utf16_lossy(&b[..n as usize]);
    if !drag && !class.contains("rag") {
        return;
    }
    let at = START.with(|s| s.elapsed().as_millis());
    SEEN.with(|s| {
        s.borrow_mut().push(format!(
            "{at} ms {event:#06x} class={class:?} thread={thread}"
        ));
    });
}

/// Collects the window events of drags on a thread of its own.
pub struct Events {
    thread: std::thread::JoinHandle<Vec<String>>,
    id: u32,
}

impl Events {
    pub fn start() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            enter_desktop();
            START.with(|_| ());
            // SAFETY: an out-of-context hook and the loop it needs.
            unsafe {
                let h = SetWinEventHook(
                    EVENT_MIN,
                    EVENT_MAX,
                    None,
                    Some(on_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                tx.send(windows::Win32::System::Threading::GetCurrentThreadId())
                    .unwrap();
                let mut m = MSG::default();
                while GetMessageW(&mut m, None, 0, 0).as_bool() {
                    DispatchMessageW(&m);
                }
                let _ = UnhookWinEvent(h);
            }
            SEEN.with(|s| s.take())
        });
        let id = rx.recv().unwrap();
        Self { thread, id }
    }

    pub fn finish(self) -> Vec<String> {
        // SAFETY: a message to a thread of this process.
        unsafe {
            let _ = PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        let _: *const c_void = std::ptr::null();
        self.thread.join().unwrap()
    }
}

/// A drag in this process over a drop target, as OLE calls it.
pub struct Dragged {
    target: IDropTarget,
    data: IDataObject,
}

impl Dragged {
    pub fn new(target: IDropTarget, data: Data) -> Self {
        // SAFETY: once per thread, or again without harm.
        unsafe {
            let _ = OleInitialize(None);
        }
        Self {
            target,
            data: data.into(),
        }
    }

    /// Whether the target shows that it takes a copy.
    pub fn enter(&self, x: i32, y: i32) -> bool {
        let mut e = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        // SAFETY: OLE's calling sequence with this frame's effect.
        unsafe {
            self.target
                .DragEnter(&self.data, MODIFIERKEYS_FLAGS(1), POINTL { x, y }, &mut e)
                .unwrap();
        }
        e == DROPEFFECT_COPY
    }

    pub fn over(&self, x: i32, y: i32) -> bool {
        let mut e = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        // SAFETY: as above.
        unsafe {
            self.target
                .DragOver(MODIFIERKEYS_FLAGS(1), POINTL { x, y }, &mut e)
                .unwrap();
        }
        e == DROPEFFECT_COPY
    }

    pub fn leave(&self) {
        // SAFETY: as above.
        unsafe { self.target.DragLeave().unwrap() };
    }

    pub fn drop(&self, x: i32, y: i32) -> bool {
        let mut e = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        // SAFETY: as above.
        unsafe {
            self.target
                .Drop(&self.data, MODIFIERKEYS_FLAGS(0), POINTL { x, y }, &mut e)
                .unwrap();
        }
        e == DROPEFFECT_COPY
    }
}

/// A plain window on the probe's desktop, on a thread of its own that runs
/// until the process ends.
pub struct Plain {
    pub hwnd: isize,
}

impl Plain {
    /// At 0, 0 with the size; `child`: a child window over its left half
    /// with a drop target of its own (a page in a WebView).
    pub fn open(width: i32, height: i32, child: bool) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            enter_desktop();
            // SAFETY: plain window and OLE calls on this thread.
            unsafe {
                OleInitialize(None).unwrap();
                let module = GetModuleHandleW(None).unwrap();
                let class = w!("Andruna.DragPlain");
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: module.into(),
                    lpszClassName: class,
                    ..Default::default()
                });
                let make = |style, w, parent| {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        class,
                        None,
                        style | WS_VISIBLE,
                        0,
                        0,
                        w,
                        height,
                        parent,
                        None,
                        Some(module.into()),
                        None,
                    )
                    .unwrap()
                };
                let h = make(WS_POPUP, width, None);
                if child {
                    let c = make(WS_CHILD, width / 2, Some(h));
                    let t: IDropTarget = Target {
                        overs: Cell::new(0),
                    }
                    .into();
                    RegisterDragDrop(c, &t).unwrap();
                }
                tx.send(h.0 as isize).unwrap();
                let mut m = MSG::default();
                while GetMessageW(&mut m, None, 0, 0).as_bool() {
                    DispatchMessageW(&m);
                }
            }
        });
        Self {
            hwnd: rx.recv().unwrap(),
        }
    }

    /// Goes away, so the next window is the one at the pointer.
    pub fn close(self) {
        // SAFETY: a message to a window of this process.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Gives a window of this process a region of one pixel, or none.
pub fn clip(hwnd: isize, on: bool) {
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
    // SAFETY: the region is the window's from here on.
    unsafe {
        let r = on.then(|| CreateRectRgn(0, 0, 1, 1));
        assert_ne!(SetWindowRgn(HWND(hwnd as *mut c_void), r, true), 0);
    }
}

/// The window at a point of the probe's desktop, asked from a thread on it.
pub fn window_at(x: i32, y: i32) -> isize {
    std::thread::spawn(move || {
        enter_desktop();
        // SAFETY: a query.
        unsafe { WindowFromPoint(POINT { x, y }).0 as isize }
    })
    .join()
    .unwrap()
}
