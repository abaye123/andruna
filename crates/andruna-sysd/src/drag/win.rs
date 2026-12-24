//! The drop target of [`super`] and the window it needs. All `unsafe` code
//! of `drag` is here.
//!
//! OLE gives a drag to the drop target registered on the window under the
//! pointer, and a process can register one only on windows of its own. So
//! while a drag is under way, a nearly transparent window of sysd's (the
//! *cover*) lies directly above each app window's content. It exists only
//! during a drag: the program that drags has the mouse then, and nothing
//! else would get it.
//!
//! A drag shows itself by the window OLE captures the mouse with
//! ([`OLE_CAPTURE`]): its capture start and end are window events
//! ([`run`]'s hook). Windows' own drag and drop events
//! (`EVENT_SYSTEM_DRAGDROPSTART`) are not sent by OLE (measured, ADR 0241).
//!
//! What has a drop target of its own inside the app's window (a WebView's
//! page) is left out of the cover, and a drag that began inside the app's
//! window (in such a page) gets none over it.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    COLORREF, CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, POINTL, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, GetWindowRgnBox, IntersectRect,
    RGN_DIFF, SetWindowRgn,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel, TokenIsAppContainer,
};
use windows::Win32::System::Com::{
    CoImpersonateClient, CoRevertToSelf, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget,
    IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::{
    GetCurrentThread, OpenProcess, OpenProcessToken, OpenThreadToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EVENT_SYSTEM_CAPTUREEND,
    EVENT_SYSTEM_CAPTURESTART, EnumChildWindows, GUITHREADINFO, GW_HWNDNEXT, GW_HWNDPREV,
    GWL_EXSTYLE, GetClassNameW, GetClientRect, GetGUIThreadInfo, GetMessageW, GetPropW, GetWindow,
    GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, HWND_TOP, HWND_TOPMOST,
    IsHungAppWindow, IsIconic, IsWindowVisible, KillTimer, LWA_ALPHA, MSG, RegisterClassW, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, ShowWindowAsync,
    WINEVENT_OUTOFCONTEXT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Ref, implement, w};

use super::{Drags, MAX_FILES, MAX_TEXT, Offer, Source};
use crate::processes::ProcessKey;
use crate::{info, warn};

/// The class of the window OLE captures the mouse with while `DoDragDrop`
/// runs.
const OLE_CAPTURE: &str = "CLIPBRDWNDCLASS";
/// The property OLE sets on a window with a drop target.
const OLE_TARGET: PCWSTR = w!("OleDropTargetInterface");
/// How often the covers follow the apps' windows during a drag.
const TICK_MS: u32 = 50;
/// How long after its end a drag may still bring its drop.
const LATE_DROP: Duration = Duration::from_secs(2);
/// How long a program may take to say what it drags before the covers go:
/// it may hang, and the user has let go.
const PATIENCE: Duration = Duration::from_secs(3);
/// How long a window that came into view during the drag must have been
/// there before the drag can go to it: the user has to have seen it.
const SETTLED: Duration = Duration::from_millis(500);

/// An app's window drags can go to.
#[derive(Clone, Debug)]
pub struct Target {
    /// Whose window it is.
    pub process: ProcessKey,
    pub hwnd: isize,
    /// Where the app's surfaces are, in client coordinates: left, top,
    /// right, bottom.
    pub content: [i32; 4],
    /// Screen pixels per pixel of the app.
    pub scale: f32,
}

/// The apps' windows there are.
pub type Targets = Box<dyn Fn() -> Vec<Target>>;

/// Where a drop target is on the screen, for the app's coordinates.
#[derive(Clone, Copy, Debug)]
struct Place {
    x: i32,
    y: i32,
    scale: f32,
}

impl Place {
    /// The screen's `p` in the app's pixels.
    fn local(&self, p: &POINTL) -> (i32, i32) {
        let to = |v: i32| (v as f32 / self.scale).floor() as i32;
        (to(p.x - self.x), to(p.y - self.y))
    }
}

/// The drop target over one app's window.
#[implement(IDropTarget)]
struct DropTarget {
    drags: Arc<Drags>,
    process: ProcessKey,
    place: std::rc::Rc<Cell<Place>>,
    /// Who drags, instead of the COM caller: tests, which call in process.
    source: Option<Source>,
}

impl DropTarget {
    fn source(&self) -> Option<Source> {
        self.source.or_else(caller)
    }
}

/// `COPY` when it is taken and the program that drags allows a copy: never
/// a move, after which it would delete its files.
///
/// While another call is handled nothing is taken: that one waits for its
/// program, and what arrives meanwhile is another program's drag.
fn answer(effect: *mut DROPEFFECT, taken: impl FnOnce() -> bool) {
    if effect.is_null() {
        return;
    }
    if busy() {
        // SAFETY: OLE's out pointer for this call.
        unsafe { *effect = DROPEFFECT_NONE };
        return;
    }
    let _busy = Busy::new();
    let _patience = Patience::new();
    // SAFETY: OLE's in and out pointer for this call.
    let allowed = unsafe { *effect };
    let copy = allowed.0 & DROPEFFECT_COPY.0 != 0;
    let taken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| copy && taken()));
    let e = if taken.unwrap_or(false) {
        DROPEFFECT_COPY
    } else {
        DROPEFFECT_NONE
    };
    // SAFETY: as above.
    unsafe { *effect = e };
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        answer(effect, || {
            let source = self.source();
            let offer = offer(data.as_ref(), source);
            self.drags
                .enter(&self.process, source, &offer, self.place.get().local(at))
        });
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        answer(effect, || {
            self.drags.over(&self.process, self.place.get().local(at))
        });
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        if !busy() {
            self.drags.leave(&self.process);
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        at: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let nested = busy();
        let at = self.place.get().local(at);
        // The user has let go: the program may take long to give its files,
        // and the apps' windows get the mouse meanwhile.
        with_ui(Ui::hide);
        answer(effect, || {
            let source = self.source();
            let offer = offer(data.as_ref(), source);
            self.drags.drop_at(&self.process, source, &offer, at)
        });
        if !nested {
            // Not taken (a move only): the app still hears that it left.
            self.drags.leave(&self.process);
        }
        Ok(())
    }
}

/// The drop target sysd puts over the window of `process` whose content starts
/// at `origin` on the screen, for tests that call it in this process: a
/// drag by `source`.
#[doc(hidden)]
pub fn target_for_test(
    drags: Arc<Drags>,
    process: &ProcessKey,
    origin: (i32, i32),
    scale: f32,
    source: Source,
) -> IDropTarget {
    DropTarget {
        drags,
        process: process.clone(),
        place: std::rc::Rc::new(Cell::new(Place {
            x: origin.0,
            y: origin.1,
            scale,
        })),
        source: Some(source),
    }
    .into()
}

/// The token of the program whose call is being handled; `None` when it
/// cannot be told.
fn caller() -> Option<Source> {
    let mut token = HANDLE::default();
    // SAFETY: inside an incoming COM call, else CoImpersonateClient fails.
    // The thread's own token is back before anything else runs.
    unsafe {
        CoImpersonateClient().ok()?;
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
        if let Err(e) = CoRevertToSelf() {
            // Never go on with another program's token.
            warn!("drag_revert_failed", error = e);
            std::process::abort();
        }
        opened.ok()?;
    }
    let source = token_facts(token);
    // SAFETY: opened above.
    let _ = unsafe { CloseHandle(token) };
    source
}

/// The token of the process `pid`; `None` when it may not be read.
fn process(pid: u32) -> Option<Source> {
    let mut token = HANDLE::default();
    // SAFETY: handles opened here and closed here.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let opened = OpenProcessToken(p, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(p);
        opened.ok()?;
    }
    let source = token_facts(token);
    // SAFETY: opened above.
    let _ = unsafe { CloseHandle(token) };
    source
}

fn token_facts(token: HANDLE) -> Option<Source> {
    let mut app_container = 0u32;
    // Room for the label and its SID, aligned as the structure is.
    let mut label = [0u64; 16];
    let mut n = 0;
    // SAFETY: both buffers are given with their size; the SID points into
    // `label`, which Windows filled.
    unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            Some((&raw mut app_container).cast()),
            4,
            &mut n,
        )
        .ok()?;
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(label.as_mut_ptr().cast()),
            size_of_val(&label) as u32,
            &mut n,
        )
        .ok()?;
        let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let last = u32::from(*GetSidSubAuthorityCount(sid)).checked_sub(1)?;
        Some(Source {
            app_container: app_container != 0,
            integrity: *GetSidSubAuthority(sid, last),
        })
    }
}

/// What `data` holds that sysd takes; nothing from a program that is not
/// trusted, whose data object is not even asked.
fn offer(data: Option<&IDataObject>, source: Option<Source>) -> Offer {
    let mut o = Offer::default();
    let Some(data) = data.filter(|_| source.is_some_and(|s| s.trusted())) else {
        return o;
    };
    o.files = files(data);
    if o.files.is_empty() {
        o.text = global(data, CF_UNICODETEXT.0, (MAX_TEXT + 2) * 2).map(|b| {
            let u: Vec<u16> = b
                .chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .take_while(|c| *c != 0)
                .collect();
            String::from_utf16_lossy(&u)
        });
        // SAFETY: a NUL-terminated constant name.
        let html = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
        if let Ok(html) = u16::try_from(html) {
            // CF_HTML is UTF-8 with a head, and often a document around
            // the fragment.
            o.html = global(data, html, MAX_TEXT * 4);
        }
    }
    o
}

fn format(cf: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// The bytes of a format given as global memory; at most `max` + 1.
fn global(data: &IDataObject, cf: u16, max: usize) -> Option<Vec<u8>> {
    // SAFETY: OLE calls on the data object of the current call; the memory
    // is read while locked, within its size, and released.
    unsafe {
        let mut m = data.GetData(&format(cf)).ok()?;
        let mut out = None;
        if m.tymed == TYMED_HGLOBAL.0 as u32 {
            let g = m.u.hGlobal;
            let p = GlobalLock(g) as *const u8;
            if !p.is_null() {
                let n = GlobalSize(g).min(max + 1);
                out = Some(std::slice::from_raw_parts(p, n).to_vec());
                let _ = GlobalUnlock(g);
            }
        }
        ReleaseStgMedium(&mut m);
        out
    }
}

/// The files of `CF_HDROP`; one more than are taken at most.
fn files(data: &IDataObject) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut out = Vec::new();
    // SAFETY: as in `global`; the shell reads the names out of the block
    // into buffers given with their size.
    unsafe {
        let Ok(mut m) = data.GetData(&format(CF_HDROP.0)) else {
            return out;
        };
        if m.tymed == TYMED_HGLOBAL.0 as u32 {
            let h = HDROP(m.u.hGlobal.0);
            let n = DragQueryFileW(h, u32::MAX, None) as usize;
            for i in 0..n.min(MAX_FILES + 1) {
                let len = DragQueryFileW(h, i as u32, None) as usize;
                let mut b = vec![0u16; len + 1];
                let got = DragQueryFileW(h, i as u32, Some(&mut b)) as usize;
                b.truncate(got.min(len));
                out.push(PathBuf::from(std::ffi::OsString::from_wide(&b)));
            }
        }
        ReleaseStgMedium(&mut m);
    }
    out
}

/// One cover: its window over an app's.
struct Cover {
    hwnd: HWND,
    app: HWND,
    target: Target,
    place: std::rc::Rc<Cell<Place>>,
    /// Where the app's window was when it was first seen in this drag. A
    /// window that moves or grows under the pointer meanwhile gets no drag
    /// there: the user did not aim at it.
    first: Option<RECT>,
    /// Whether the window was out of view at some time of this drag, and
    /// since when it is in view again.
    hidden: bool,
    back: Option<Instant>,
    /// The cover's place on the screen and the holes in it, as last set.
    shape: Option<(RECT, Vec<RECT>)>,
}

impl Drop for Cover {
    fn drop(&mut self) {
        // SAFETY: this thread's window; the target registered on it.
        unsafe {
            let _ = RevokeDragDrop(self.hwnd);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The drag under way.
struct Active {
    /// The thread `DoDragDrop` runs on.
    thread: u32,
    ended: Option<Instant>,
    covers: Vec<Cover>,
}

struct Ui {
    drags: Arc<Drags>,
    targets: Targets,
    active: Option<Active>,
    timer: usize,
    /// A drag that began while a call of the one before was handled: its
    /// thread and process.
    waiting: Option<(u32, u32)>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// Calls of a drop target being handled: they wait for the other
    /// program in a message loop, where the covers must stay.
    static BUSY: Cell<u32> = const { Cell::new(0) };
}

struct Busy;

impl Busy {
    fn new() -> Self {
        BUSY.with(|b| b.set(b.get() + 1));
        Self
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(b.get() - 1));
    }
}

/// Hides the covers when the call being handled takes long. On a thread of
/// its own: this one's timer does not run while COM waits for the other
/// program (measured), only what other threads send its windows.
struct Patience {
    /// Dropped, it ends the wait.
    call: Option<Sender<()>>,
    thread: Option<JoinHandle<bool>>,
}

impl Patience {
    fn new() -> Self {
        let mut covers: Vec<isize> = Vec::new();
        with_ui(|u| {
            let all = u.active.iter().flat_map(|a| &a.covers);
            covers.extend(all.map(|c| c.hwnd.0 as isize));
        });
        let mut me = Self {
            call: None,
            thread: None,
        };
        if covers.is_empty() {
            return me;
        }
        let (tx, rx) = channel::<()>();
        me.thread = std::thread::Builder::new()
            .name("drag-patience".into())
            .spawn(move || {
                if rx.recv_timeout(PATIENCE) != Err(RecvTimeoutError::Timeout) {
                    return false;
                }
                for c in covers {
                    // SAFETY: a request to a window of this process, which
                    // is there until the call ends; it waits for nothing.
                    let _ = unsafe { ShowWindowAsync(HWND(c as *mut c_void), SW_HIDE) };
                }
                true
            })
            .ok();
        me.call = Some(tx);
        me
    }
}

impl Drop for Patience {
    fn drop(&mut self) {
        self.call = None;
        if self.thread.take().is_some_and(|t| t.join().unwrap_or(true)) {
            // The covers that go on being wanted are shown again.
            with_ui(Ui::hide);
        }
    }
}

fn busy() -> bool {
    BUSY.with(Cell::get) > 0
}

/// Runs `f` on the thread's state, unless it is in use (an event that
/// arrived in between; the timer makes up for it).
fn with_ui(f: impl FnOnce(&mut Ui)) {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        UI.with(|u| {
            if let Ok(mut u) = u.try_borrow_mut()
                && let Some(u) = u.as_mut()
            {
                f(u);
            }
        })
    }));
    if r.is_err() {
        warn!("drag_thread_panicked");
    }
}

fn class_of(h: HWND) -> String {
    let mut b = [0u16; 64];
    // SAFETY: a query of a window handle.
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

/// The window OLE holds the mouse with if it drags on `thread` now.
fn dragging(thread: u32) -> Option<HWND> {
    let mut g = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: a query with a sized structure.
    let known = unsafe { GetGUIThreadInfo(thread, &mut g) }.is_ok();
    (known && !g.hwndCapture.is_invalid() && class_of(g.hwndCapture) == OLE_CAPTURE)
        .then_some(g.hwndCapture)
}

extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _object: i32,
    _child: i32,
    thread: u32,
    _time: u32,
) {
    match event {
        EVENT_SYSTEM_CAPTURESTART if class_of(hwnd) == OLE_CAPTURE => {
            let mut pid = 0;
            // SAFETY: a query of a window handle.
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            with_ui(|u| u.start(thread, pid));
        }
        EVENT_SYSTEM_CAPTUREEND => with_ui(|u| {
            if u.active.as_ref().is_some_and(|a| a.thread == thread) {
                u.tick();
            }
        }),
        _ => {}
    }
}

unsafe extern "system" fn collect(h: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the vector of `descendants`, alive and not
    // otherwise used during the enumeration.
    unsafe { &mut *(lparam.0 as *mut Vec<HWND>) }.push(h);
    true.into()
}

fn descendants(h: HWND) -> Vec<HWND> {
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: `all` outlives the call that fills it.
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(collect), LPARAM(&raw mut all as isize));
    }
    all
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: a query of a window handle.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

fn ex_style(h: HWND) -> u32 {
    // SAFETY: a query of a window handle.
    unsafe { GetWindowLongW(h, GWL_EXSTYLE) as u32 }
}

/// Whether the user sees the window: shown, not minimized, on this virtual
/// desktop, and not made see-through by its process. One with a region is
/// not: it may show nothing of what its rectangle covers.
fn seen(h: HWND) -> bool {
    let mut cloaked = 0u32;
    let mut region = RECT::default();
    // SAFETY: queries of a window handle; the attribute is a u32.
    unsafe {
        let _ = DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast::<c_void>(),
            size_of::<u32>() as u32,
        );
        IsWindowVisible(h).as_bool()
            && !IsIconic(h).as_bool()
            && cloaked == 0
            // An error: there is none.
            && GetWindowRgnBox(h, &mut region).0 == 0
            && ex_style(h) & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) == 0
    }
}

fn intersect(a: &RECT, b: &RECT) -> RECT {
    let mut r = RECT::default();
    // SAFETY: three rectangles of this frame.
    let _ = unsafe { IntersectRect(&mut r, a, b) };
    r
}

impl Ui {
    fn start(&mut self, thread: u32, pid: u32) {
        if pid == 0 || pid == std::process::id() {
            return;
        }
        // A program whose drags are not taken anyway gets no covers: it
        // could keep them up, over other apps, for as long as it likes.
        if !process(pid).is_some_and(|s| s.trusted()) {
            info!("drag_ignored", pid = pid);
            return;
        }
        if busy() {
            // The drop before is still being fetched; it stays its app's.
            self.hide();
            self.waiting = Some((thread, pid));
            return;
        }
        self.stop();
        let covers: Vec<Cover> = (self.targets)()
            .into_iter()
            .filter(|t| {
                let app = HWND(t.hwnd as *mut c_void);
                // A page dragging inside the app's own window.
                pid_of(app) != pid && !descendants(app).iter().any(|c| pid_of(*c) == pid)
            })
            .filter_map(|t| match cover(&self.drags, t) {
                Ok(c) => Some(c),
                Err(e) => {
                    warn!("drag_cover_failed", error = e);
                    None
                }
            })
            .collect();
        if covers.is_empty() {
            return;
        }
        info!("drag_started", windows = covers.len());
        self.active = Some(Active {
            thread,
            ended: None,
            covers,
        });
        // SAFETY: a thread timer.
        self.timer = unsafe { SetTimer(None, 0, TICK_MS, None) };
        self.tick();
    }

    fn hide(&mut self) {
        for c in self.active.iter_mut().flat_map(|a| &mut a.covers) {
            c.hide();
        }
    }

    fn stop(&mut self) {
        if self.timer != 0 {
            // SAFETY: this thread's timer.
            let _ = unsafe { KillTimer(None, self.timer) };
            self.timer = 0;
        }
        if self.active.take().is_some() {
            self.drags.end();
        }
    }

    fn tick(&mut self) {
        let holder = self.active.as_ref().and_then(|a| dragging(a.thread));
        // A program that hangs in its drag does not keep the mouse from
        // the apps' windows.
        // SAFETY: a query of a window handle.
        let alive = holder.is_some_and(|h| !unsafe { IsHungAppWindow(h) }.as_bool());
        if busy() {
            return;
        }
        if let Some((thread, pid)) = self.waiting.take()
            && dragging(thread).is_some()
        {
            return self.start(thread, pid);
        }
        let Some(a) = &mut self.active else {
            return;
        };
        if holder.is_none() {
            let since = *a.ended.get_or_insert_with(Instant::now);
            // The mouse is let go before the drop comes.
            if !self.drags.is_over() || since.elapsed() > LATE_DROP {
                self.stop();
            }
            return;
        }
        if !alive {
            return self.hide();
        }
        for c in &mut a.covers {
            c.follow();
        }
    }
}

const COVER_CLASS: PCWSTR = w!("Andruna.DropCover");

extern "system" fn cover_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: the default procedure.
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// A cover for `target`, not shown yet.
fn cover(drags: &Arc<Drags>, target: Target) -> windows::core::Result<Cover> {
    let place = std::rc::Rc::new(Cell::new(Place {
        x: 0,
        y: 0,
        scale: 1.0,
    }));
    // SAFETY: a window of this thread with the registered class; the drop
    // target is kept by OLE until RevokeDragDrop.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            COVER_CLASS,
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?
    };
    // From here on the window goes with the cover.
    let c = Cover {
        hwnd,
        app: HWND(target.hwnd as *mut c_void),
        place: place.clone(),
        first: None,
        hidden: false,
        back: None,
        shape: None,
        target: target.clone(),
    };
    let t: IDropTarget = DropTarget {
        drags: drags.clone(),
        process: target.process,
        place,
        source: None,
    }
    .into();
    // SAFETY: this thread's window. Alpha 1 of 255: not seen, and still
    // the window under the pointer.
    unsafe {
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)?;
        RegisterDragDrop(hwnd, &t)?;
    }
    Ok(c)
}

impl Cover {
    fn hide(&mut self) {
        if self.shape.take().is_some() {
            // SAFETY: this thread's window.
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    /// Lies over the app's content where that is now, or hides.
    fn follow(&mut self) {
        let Some((rect, holes)) = self.wanted() else {
            self.hide();
            return;
        };
        let topmost = ex_style(self.app) & WS_EX_TOPMOST.0 != 0;
        // SAFETY: queries of the z order; its ends are errors.
        let below = unsafe { GetWindow(self.hwnd, GW_HWNDNEXT) };
        let placed = below.is_ok_and(|b| b == self.app)
            && (ex_style(self.hwnd) & WS_EX_TOPMOST.0 != 0) == topmost;
        if self
            .shape
            .as_ref()
            .is_none_or(|(r, h)| *r != rect || *h != holes)
        {
            self.reshape(&rect, &holes);
        } else if placed {
            return;
        }
        // Directly above the app's window. A window directly above it that
        // is topmost while the app's is not: the app's is the first of the
        // others.
        // SAFETY: as above.
        let above = unsafe { GetWindow(self.app, GW_HWNDPREV) }
            .ok()
            .filter(|a| !a.is_invalid() && *a != self.hwnd);
        let after = match above {
            Some(a) if (ex_style(a) & WS_EX_TOPMOST.0 != 0) == topmost => Some(a),
            _ if placed => None,
            _ if topmost => Some(HWND_TOPMOST),
            _ => Some(HWND_TOP),
        };
        if let Some(after) = after {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            // SAFETY: this thread's window; a stale handle makes it fail.
            let _ =
                unsafe { SetWindowPos(self.hwnd, Some(after), 0, 0, 0, 0, flags | SWP_SHOWWINDOW) };
        }
    }

    /// Where the cover goes, and what it leaves out, on the screen.
    fn wanted(&mut self) -> Option<(RECT, Vec<RECT>)> {
        if !seen(self.app) {
            self.hidden = true;
            self.back = None;
            return None;
        }
        if self.hidden && self.back.get_or_insert_with(Instant::now).elapsed() < SETTLED {
            return None;
        }
        let mut origin = POINT::default();
        let mut client = RECT::default();
        // SAFETY: queries into this frame's structures.
        unsafe {
            GetClientRect(self.app, &mut client).ok()?;
            if !ClientToScreen(self.app, &mut origin).as_bool() {
                return None;
            }
        }
        let [l, t, r, b] = self.target.content;
        let content = intersect(
            &RECT {
                left: l,
                top: t,
                right: r,
                bottom: b,
            },
            &client,
        );
        let on_screen = RECT {
            left: content.left + origin.x,
            top: content.top + origin.y,
            right: content.right + origin.x,
            bottom: content.bottom + origin.y,
        };
        self.place.set(Place {
            x: origin.x + l,
            y: origin.y + t,
            scale: self.target.scale,
        });
        let rect = intersect(&on_screen, self.first.get_or_insert(on_screen));
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return None;
        }
        let holes = descendants(self.app)
            .into_iter()
            .filter_map(|c| {
                let mut r = RECT::default();
                // SAFETY: queries of a window handle.
                let own = unsafe {
                    IsWindowVisible(c).as_bool()
                        && !GetPropW(c, OLE_TARGET).is_invalid()
                        && GetWindowRect(c, &mut r).is_ok()
                };
                let r = intersect(&r, &rect);
                (own && r.right > r.left).then_some(r)
            })
            .collect();
        Some((rect, holes))
    }

    fn reshape(&mut self, rect: &RECT, holes: &[RECT]) {
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        // SAFETY: this thread's window. The region is the window's once
        // SetWindowRgn took it; the holes' are deleted here.
        unsafe {
            let all = CreateRectRgn(0, 0, w, h);
            for r in holes {
                let hole = CreateRectRgn(
                    r.left - rect.left,
                    r.top - rect.top,
                    r.right - rect.left,
                    r.bottom - rect.top,
                );
                let _ = CombineRgn(Some(all), Some(all), Some(hole), RGN_DIFF);
                let _ = DeleteObject(hole.into());
            }
            if SetWindowRgn(self.hwnd, Some(all), false) == 0 {
                let _ = DeleteObject(all.into());
            }
            let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER;
            let _ = SetWindowPos(self.hwnd, None, rect.left, rect.top, w, h, flags);
        }
        self.shape = Some((*rect, holes.to_vec()));
    }
}

/// Watches for drags and takes those over `targets`' windows, on this
/// thread, until its message loop ends. `ready` is told once it watches.
pub fn run(drags: Arc<Drags>, targets: Targets, ready: impl FnOnce()) -> io::Result<()> {
    let fail = |e: windows::core::Error| io::Error::other(e.message());
    // SAFETY: calls that set up this thread, its window class and an
    // out-of-context hook, which this thread's message loop delivers.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OleInitialize(None).map_err(fail)?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(cover_proc),
            hInstance: GetModuleHandleW(None).map_err(fail)?.into(),
            lpszClassName: COVER_CLASS,
            ..Default::default()
        });
        let hook = SetWinEventHook(
            EVENT_SYSTEM_CAPTURESTART,
            EVENT_SYSTEM_CAPTUREEND,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        if hook.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        UI.with(|u| {
            *u.borrow_mut() = Some(Ui {
                drags,
                targets,
                active: None,
                timer: 0,
                waiting: None,
            });
        });
        ready();
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if m.message == WM_TIMER && m.hwnd.is_invalid() {
                with_ui(Ui::tick);
            } else {
                DispatchMessageW(&m);
            }
        }
        let _ = UnhookWinEvent(hook);
        UI.with(|u| u.borrow_mut().take());
    }
    Ok(())
}
