//! The InputChannels of the app's own task window (ADR 0172, task T5 of
//! `docs/plan/app-owned-window.md`).
//!
//! With sysd's `window_owner` setting at `app` the window, and the
//! compositor that turns its `WM_POINTER`, key and wheel messages into
//! Android `InputMessage`s, run in this process ([`crate::window_host`]).
//! The window's InputChannels (ADR 0053) are created here as well: the
//! compositor thread keeps the dispatcher's end and publishes on it, and
//! the app's end is read in this same process by `ViewRootImpl`'s input
//! receiver, so input reaches the app with no hop through sysd.
//!
//! The app's end still travels the framework's way: the system server
//! returns it from `addToDisplay` through Binder (`@andruna input-channel`
//! and `child-input`, ADR 0086). A process in an AppContainer cannot
//! duplicate a handle into the system server, so this process gives the end
//! up and reports the value of its handle here; sysd takes it out of this
//! process (`DUPLICATE_CLOSE_SOURCE`), checks that it is an InputChannel
//! end and passes it on to the system server
//! (`andruna_sysd::wm::app_input`). Until sysd takes it, the handle stays
//! open in this process.
//!
//! sysd's own task windows (`window_owner = "sysd"`) are unchanged: sysd's
//! compositor creates their channels (`WindowManager::input_channel`).

use std::io;
use std::os::windows::io::IntoRawHandle;

use andruna_compositor::child_input::ChildFlags;
use andruna_compositor::compositor::SurfaceId;
use andruna_compositor::geom::Rect;
use andruna_ipc::window as w;

use crate::window_host::WindowHost;

/// Flag bits of a further window's channel (ADR 0108), as the system
/// server's `@andruna child-input-bind` line and [`w::ToApp::BindChildInput`]
/// carry them: no `FLAG_NOT_TOUCH_MODAL` (takes every gesture of the task
/// window).
pub const TOUCH_MODAL: u32 = w::CHILD_INPUT_TOUCH_MODAL;
/// No `FLAG_NOT_FOCUSABLE`: takes keys and focus.
pub const FOCUSABLE: u32 = w::CHILD_INPUT_FOCUSABLE;
/// `FLAG_WATCH_OUTSIDE_TOUCH`: told of gestures that start outside it.
pub const WATCH_OUTSIDE: u32 = w::CHILD_INPUT_WATCH_OUTSIDE;

/// The compositor's flags for the bits of a bind request; `None` for
/// unknown bits.
pub fn child_flags(bits: u32) -> Option<ChildFlags> {
    if bits & !(TOUCH_MODAL | FOCUSABLE | WATCH_OUTSIDE) != 0 {
        return None;
    }
    Some(ChildFlags {
        touch_modal: bits & TOUCH_MODAL != 0,
        focusable: bits & FOCUSABLE != 0,
        watch_outside: bits & WATCH_OUTSIDE != 0,
    })
}

/// The app's end of a new channel, given up: the value of its handle in
/// this process, for sysd to take.
fn give_up(end: std::os::windows::io::OwnedHandle) -> u64 {
    end.into_raw_handle() as usize as u64
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.to_string())
}

impl WindowHost {
    /// Applies one of sysd's InputChannel messages ([`WindowHost::apply`]
    /// passes them here); the answer for the requests. A channel that
    /// cannot be created is answered with none, and sysd keeps the window
    /// without it.
    pub(crate) fn apply_input(&self, m: w::ToApp) -> io::Result<Option<w::FromApp>> {
        use w::{FromApp, ToApp};
        match m {
            ToApp::InputChannel { id } => {
                let handle = self
                    .create_input_channel(Some(u64::from(id)))
                    .inspect_err(|e| eprintln!("andruna-app: no InputChannel: {e}"))
                    .ok();
                Ok(Some(FromApp::InputChannel { id, handle }))
            }
            ToApp::FocusInputChannel { id } => self
                .compositor()
                .focus_input_channel(self.window(), id.map(u64::from))
                .map(|()| None),
            ToApp::ChildInput { id } => {
                let channel = self
                    .create_child_input()
                    .inspect_err(|e| eprintln!("andruna-app: no child InputChannel: {e}"))
                    .ok();
                Ok(Some(FromApp::ChildInput { id, channel }))
            }
            ToApp::BindChildInput {
                child,
                surface,
                rect,
                flags,
            } => self
                .bind_child_input(child, surface, rect, flags)
                .map(|()| None),
            ToApp::RemoveChildInput { child } => self.remove_child_input(child).map(|()| None),
            ToApp::UnplaceChildInput { child } => self.unplace_child_input(child).map(|()| None),
            other => Err(invalid(&format!("not an InputChannel message: {other:?}"))),
        }
    }

    /// A new main InputChannel for the window (the activity's window; a
    /// later one takes over from an earlier one, which gets input again
    /// when the later one closes). Returns the value of the app's end's
    /// handle in this process, for sysd to take.
    pub fn create_input_channel(&self, id: Option<u64>) -> io::Result<u64> {
        let end = self.compositor().create_input_channel(self.window(), id)?;
        Ok(give_up(end.into_handle()))
    }

    /// An InputChannel for a further window of the app (a dialog, a popup;
    /// ADR 0108): its id and the value of the app's end's handle in this
    /// process, for sysd to take. It gets input once bound.
    pub fn create_child_input(&self) -> io::Result<(u64, u64)> {
        let (id, end) = self.compositor().create_child_input(self.window())?;
        Ok((id, give_up(end.into_handle())))
    }

    /// Places the channel `child`: its window's frame in the task window's
    /// pixels, the child surface it draws into (0: none) and its flag bits
    /// ([`TOUCH_MODAL`], [`FOCUSABLE`], [`WATCH_OUTSIDE`]).
    pub fn bind_child_input(
        &self,
        child: u64,
        surface: u64,
        frame: w::Rect,
        flags: u32,
    ) -> io::Result<()> {
        if child == 0 {
            return Err(invalid("child input id 0"));
        }
        let flags = child_flags(flags).ok_or_else(|| invalid("unknown child input flags"))?;
        if frame.left > frame.right || frame.top > frame.bottom {
            return Err(invalid("empty child input frame"));
        }
        let surface = (surface != 0).then_some(SurfaceId(surface));
        self.compositor().bind_child_input(
            self.window(),
            child,
            surface,
            Rect::new(frame.left, frame.top, frame.right, frame.bottom),
            flags,
        )
    }

    /// Takes the channel `child` out of input while its window is hidden.
    pub fn unplace_child_input(&self, child: u64) -> io::Result<()> {
        self.compositor().unplace_child_input(self.window(), child)
    }

    /// Removes the channel `child` (its window is gone).
    pub fn remove_child_input(&self, child: u64) -> io::Result<()> {
        self.compositor().remove_child_input(self.window(), child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_bits_are_the_system_servers() {
        assert_eq!(
            child_flags(TOUCH_MODAL | WATCH_OUTSIDE),
            Some(ChildFlags {
                touch_modal: true,
                focusable: false,
                watch_outside: true,
            })
        );
        assert_eq!(child_flags(0), Some(ChildFlags::default()));
        assert_eq!(child_flags(8), None);
    }
}
