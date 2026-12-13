//! Precision touchpad gestures through DirectManipulation.
//!
//! Without it, Windows gives a window a touchpad's two-finger scroll as
//! wheel messages and its pinch as Ctrl+wheel (with a Ctrl key press the
//! app would see), which Android apps take as a scroll, not as the
//! two-finger pinch they zoom on. With a DirectManipulation viewport on the
//! window, Windows asks the window about each touchpad contact
//! (`DM_POINTERHITTEST`); [`Touchpad::set_contact`] hands it to the
//! viewport, which then reports the gesture as a content transform: the
//! translation of a scroll and the scale of a pinch, with Windows' own
//! inertia after a scroll. [`crate::input::pointer::TouchpadGestures`]
//! turns these into Android events.
//!
//! The viewport is a stand-in that nothing draws: a 1000x1000 rectangle,
//! reset to the identity transform when a gesture has ended, so each
//! gesture's transform starts at identity. Updates are pulled with [`Touchpad::update`] while a gesture
//! runs (`DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE`).

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::DirectManipulation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Input::Pointer::GetPointerType;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, POINTER_INPUT_TYPE, PT_TOUCHPAD};
use windows_core::{Ref, Result, implement};

use super::win::Hwnd;
use crate::input::pointer::TouchpadUpdate;

/// Sent to a window with a DirectManipulation viewport when a contact
/// starts (winuser.h).
pub const DM_POINTERHITTEST: u32 = 0x0250;

/// The stand-in viewport's size.
const VIEWPORT: f32 = 1000.0;

fn to_io(e: windows_core::Error) -> io::Error {
    io::Error::other(e)
}

/// Whether the pointer is a precision touchpad's contact.
pub fn is_touchpad(pointer_id: u32) -> bool {
    let mut t = POINTER_INPUT_TYPE::default();
    // SAFETY: a valid out pointer; an unknown id fails.
    unsafe { GetPointerType(pointer_id, &mut t) }.is_ok() && t == PT_TOUCHPAD
}

/// The cursor's position in screen pixels.
pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: a valid out pointer.
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// What the viewport reported since it was last asked.
type Queue = Rc<RefCell<Vec<TouchpadUpdate>>>;

#[implement(IDirectManipulationViewportEventHandler)]
struct Handler {
    queue: Queue,
}

impl IDirectManipulationViewportEventHandler_Impl for Handler_Impl {
    fn OnViewportStatusChanged(
        &self,
        viewport: Ref<IDirectManipulationViewport>,
        current: DIRECTMANIPULATION_STATUS,
        previous: DIRECTMANIPULATION_STATUS,
    ) -> Result<()> {
        if current == previous || current != DIRECTMANIPULATION_READY {
            return Ok(());
        }
        // The gesture and its inertia are over: the next one starts at the
        // identity transform.
        self.queue.borrow_mut().push(TouchpadUpdate::End);
        if let Some(v) = viewport.as_ref() {
            // SAFETY: a viewport DirectManipulation passed in, used on its
            // thread during the call.
            let _ = unsafe { v.ZoomToRect(0.0, 0.0, VIEWPORT, VIEWPORT, false) };
        }
        Ok(())
    }

    fn OnViewportUpdated(&self, _viewport: Ref<IDirectManipulationViewport>) -> Result<()> {
        Ok(())
    }

    fn OnContentUpdated(
        &self,
        _viewport: Ref<IDirectManipulationViewport>,
        content: Ref<IDirectManipulationContent>,
    ) -> Result<()> {
        let Some(c) = content.as_ref() else {
            return Ok(());
        };
        let mut m = [0f32; 6];
        // SAFETY: a content DirectManipulation passed in; the transform is
        // a 3x2 matrix of six floats.
        unsafe { c.GetContentTransform(&mut m)? };
        self.queue.borrow_mut().push(TouchpadUpdate::Transform {
            scale: m[0],
            x: m[4],
            y: m[5],
        });
        Ok(())
    }
}

/// A window's DirectManipulation viewport for touchpad gestures.
pub struct Touchpad {
    hwnd: Hwnd,
    manager: IDirectManipulationManager,
    updates: IDirectManipulationUpdateManager,
    viewport: IDirectManipulationViewport,
    cookie: u32,
    queue: Queue,
}

impl Touchpad {
    /// Sets up the viewport for the window (on the window's thread, with
    /// COM initialized as a single-threaded apartment).
    pub fn new(hwnd: Hwnd) -> io::Result<Self> {
        let queue: Queue = Rc::new(RefCell::new(Vec::new()));
        // SAFETY: COM calls on the window's thread with valid arguments; the
        // handler object lives as long as the viewport holds it.
        unsafe {
            let manager: IDirectManipulationManager =
                CoCreateInstance(&DirectManipulationManager, None, CLSCTX_INPROC_SERVER)
                    .map_err(to_io)?;
            let updates: IDirectManipulationUpdateManager =
                manager.GetUpdateManager().map_err(to_io)?;
            let viewport: IDirectManipulationViewport = manager
                .CreateViewport(None::<&IDirectManipulationFrameInfoProvider>, hwnd.raw())
                .map_err(to_io)?;
            viewport
                .ActivateConfiguration(
                    DIRECTMANIPULATION_CONFIGURATION_INTERACTION
                        | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X
                        | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y
                        | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA
                        | DIRECTMANIPULATION_CONFIGURATION_SCALING
                        | DIRECTMANIPULATION_CONFIGURATION_RAILS_X
                        | DIRECTMANIPULATION_CONFIGURATION_RAILS_Y,
                )
                .map_err(to_io)?;
            viewport
                .SetViewportOptions(DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE)
                .map_err(to_io)?;
            let handler: IDirectManipulationViewportEventHandler = Handler {
                queue: queue.clone(),
            }
            .into();
            let cookie = viewport
                .AddEventHandler(Some(hwnd.raw()), &handler)
                .map_err(to_io)?;
            let size = VIEWPORT as i32;
            viewport
                .SetViewportRect(&RECT {
                    left: 0,
                    top: 0,
                    right: size,
                    bottom: size,
                })
                .map_err(to_io)?;
            manager.Activate(hwnd.raw()).map_err(to_io)?;
            viewport.Enable().map_err(to_io)?;
            let _ = updates.Update(None::<&IDirectManipulationFrameInfoProvider>);
            Ok(Self {
                hwnd,
                manager,
                updates,
                viewport,
                cookie,
                queue,
            })
        }
    }

    /// Hands a touchpad contact to the viewport (on `DM_POINTERHITTEST`).
    pub fn set_contact(&self, pointer_id: u32) -> io::Result<()> {
        // SAFETY: a COM call on the window's thread.
        unsafe { self.viewport.SetContact(pointer_id) }.map_err(to_io)
    }

    /// Lets DirectManipulation compute the gesture's current transform;
    /// its callbacks fill the queue during the call.
    pub fn update(&self) {
        // SAFETY: a COM call on the window's thread; no frame info.
        let _ = unsafe {
            self.updates
                .Update(None::<&IDirectManipulationFrameInfoProvider>)
        };
    }

    /// Whether no gesture runs on the viewport (ready, or not yet
    /// started), so there is nothing to pull.
    pub fn idle(&self) -> bool {
        // SAFETY: a COM call on the window's thread.
        match unsafe { self.viewport.GetStatus() } {
            Ok(s) => s == DIRECTMANIPULATION_READY || s == DIRECTMANIPULATION_ENABLED,
            Err(_) => true,
        }
    }

    /// What the viewport reported since the last call, oldest first.
    pub fn take(&self) -> Vec<TouchpadUpdate> {
        std::mem::take(&mut *self.queue.borrow_mut())
    }
}

impl Drop for Touchpad {
    fn drop(&mut self) {
        // SAFETY: COM calls on the window's thread, on objects this value
        // owns; failures leave nothing to undo.
        unsafe {
            let _ = self.viewport.Stop();
            let _ = self.viewport.RemoveEventHandler(self.cookie);
            let _ = self.viewport.Abandon();
            let _ = self.manager.Deactivate(self.hwnd.raw());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    /// The viewport sets up on a real window that is never shown, and a
    /// contact that is no touchpad's is refused. (Gestures themselves need
    /// a touchpad and a hand: `input::pointer`'s tests cover what they
    /// become.)
    #[test]
    fn sets_up_on_a_window() {
        super::super::shell::init_com();
        // SAFETY: a hidden window of a system class on this thread,
        // destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("andruna dmanip test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                200,
                200,
                None,
                None,
                None,
                None,
            )
        }
        .expect("a window");
        let h = Hwnd(hwnd.0 as isize);
        {
            let t = Touchpad::new(h).expect("DirectManipulation on the window");
            assert!(t.idle());
            assert!(t.set_contact(0xFFFF).is_err() || t.idle());
            t.update();
            assert!(!t.take().contains(&TouchpadUpdate::End));
            assert!(!is_touchpad(0xFFFF));
        }
        // SAFETY: the window made above.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
