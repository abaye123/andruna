//! Windows' touch keyboard as one window sees it (ADR 0271).
//!
//! `InputPane` (through `IInputPaneInterop::GetForWindow`) shows and hides
//! it and says when it came or went, also when the user did that.
//! `TryShow` is Windows' decision: it refuses for a window that is not in
//! the foreground, and shows no keyboard while a hardware one is there.
//! `IFrameworkInputPane::Location` says where it is, in screen coordinates.
//! Only that is asked of `IFrameworkInputPane`: a window that listens to it
//! too cannot listen to its `InputPane` ("already registered").
//!
//! The handlers only keep what Windows said and post
//! [`WM_APP_TOUCH_KEYBOARD`] to the window: what follows runs on the
//! window's thread, outside Windows' call.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Foundation::TypedEventHandler;
use windows::UI::ViewManagement::{InputPane, InputPaneVisibilityEventArgs};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::WinRT::IInputPaneInterop;
use windows::Win32::UI::Shell::{FrameworkInputPane, IFrameworkInputPane};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;
use windows::core::{factory, w};

use super::win::{self, Hwnd};
use crate::geom::Rect;
use crate::touch_keyboard::{Keyboard, Pane};

/// Posted to a window whose touch keyboard came, went or moved.
pub const WM_APP_TOUCH_KEYBOARD: u32 = WM_APP + 0x71;

fn to_io(e: windows_core::Error) -> io::Error {
    io::Error::other(e)
}

/// The touch keyboard of one window. Used on the window's thread.
pub struct WindowsPane {
    pane: InputPane,
    showing: i64,
    hiding: i64,
    place: IFrameworkInputPane,
    /// What the events said last.
    visible: Arc<AtomicBool>,
    keyboard: Keyboard,
}

impl WindowsPane {
    /// Listens to the keyboard for the top-level window `h` of this thread.
    pub fn new(h: Hwnd) -> io::Result<Self> {
        let interop = factory::<InputPane, IInputPaneInterop>().map_err(to_io)?;
        // SAFETY: COM calls on the window's thread with a live window.
        let (pane, place) = unsafe {
            let pane: InputPane = interop.GetForWindow(h.raw()).map_err(to_io)?;
            let place: IFrameworkInputPane =
                CoCreateInstance(&FrameworkInputPane, None, CLSCTX_INPROC_SERVER).map_err(to_io)?;
            (pane, place)
        };
        let visible = Arc::new(AtomicBool::new(false));
        let on = |now: bool| {
            let visible = visible.clone();
            TypedEventHandler::<InputPane, InputPaneVisibilityEventArgs>::new(move |_, _| {
                visible.store(now, Ordering::SeqCst);
                win::post(h, WM_APP_TOUCH_KEYBOARD);
                Ok(())
            })
        };
        let showing = pane.Showing(&on(true)).map_err(to_io)?;
        let hiding = match pane.Hiding(&on(false)) {
            Ok(t) => t,
            Err(e) => {
                let _ = pane.RemoveShowing(showing);
                return Err(to_io(e));
            }
        };
        let mut made = Self {
            pane,
            showing,
            hiding,
            place,
            visible,
            keyboard: Keyboard::default(),
        };
        // One that shows already has no event for this window.
        if made.location().is_ok_and(|r| !r.is_empty()) {
            made.visible.store(true, Ordering::SeqCst);
        }
        made.refresh();
        Ok(made)
    }

    /// Where Windows shows it, empty when it does not.
    fn location(&self) -> io::Result<Rect> {
        // SAFETY: a COM call on the thread that made the object.
        let r = unsafe { self.place.Location() }.map_err(to_io)?;
        Ok(Rect::new(r.left, r.top, r.right, r.bottom))
    }
}

impl Pane for WindowsPane {
    fn try_show(&mut self) -> bool {
        !never_shown() && self.pane.TryShow().unwrap_or(false)
    }

    fn try_hide(&mut self) -> bool {
        self.pane.TryHide().unwrap_or(false)
    }

    fn refresh(&mut self) {
        let visible = self.visible.load(Ordering::SeqCst);
        let place = match self.location() {
            Ok(r) if visible && !r.is_empty() => Some(r),
            _ => None,
        };
        self.keyboard = Keyboard { visible, place };
    }

    fn keyboard(&self) -> Keyboard {
        self.keyboard
    }
}

impl Drop for WindowsPane {
    fn drop(&mut self) {
        let _ = self.pane.RemoveShowing(self.showing);
        let _ = self.pane.RemoveHiding(self.hiding);
    }
}

/// Whether the user chose "Never" for "Show the touch keyboard" in Windows'
/// typing settings. Windows has no API for this choice; the value is only
/// read, and any other value, or none, leaves the decision to `TryShow`.
fn never_shown() -> bool {
    let mut v = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: NUL-terminated names and an out buffer of the size given.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\TabletTip\1.7"),
            w!("TouchKeyboardTapInvoke"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut v).cast()),
            Some(&mut size),
        )
    };
    r.is_ok() && v == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };

    /// Windows' own objects take a window that is not shown, twice in a
    /// row; no keyboard opens. A thread of its own: COM is set up per thread.
    #[test]
    fn a_window_listens_to_the_keyboard() {
        std::thread::spawn(|| {
            win::init_thread();
            // SAFETY: once, on this thread, which ends with the test.
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
            // SAFETY: a hidden window of a system class, destroyed below on
            // the thread that made it.
            let h = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    100,
                    100,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap();
            for _ in 0..2 {
                let mut p = WindowsPane::new(Hwnd(h.0 as isize)).unwrap();
                p.location().unwrap();
                p.refresh();
                assert_eq!(p.keyboard(), Keyboard::default());
            }
            // SAFETY: the window made above.
            unsafe { DestroyWindow(h) }.unwrap();
        })
        .join()
        .unwrap();
    }
}
