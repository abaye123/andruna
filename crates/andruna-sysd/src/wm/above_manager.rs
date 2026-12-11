//! App windows open above the manager's main window.
//!
//! Windows gives an app the foreground only while the user's last input is
//! the one that started it: a click in the manager while the app starts
//! takes that right away, and the app's windows then open behind the
//! manager. The user asked for the app, so its window goes above the
//! manager's main window whether or not Windows lets it have the keyboard.
//!
//! Only the order changes, and only against that one window: nothing is
//! activated, the windows of other programs the user went on to stay in
//! front, and so do the manager's dialogs, which appear over apps on
//! purpose. The manager marks its main window with the window property
//! [`MAIN_WINDOW_PROPERTY`] (ui/src/Andruna.Manager/NativeWindow.cs).

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_HWNDPREV, GetForegroundWindow, GetPropW, GetWindow, HWND_NOTOPMOST, HWND_TOP,
    HWND_TOPMOST, IsIconic, IsWindowVisible, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos,
};
use windows::core::{BOOL, PCWSTR, w};

/// The property the manager sets on its main window.
pub const MAIN_WINDOW_PROPERTY: PCWSTR = w!("Andruna.MainWindow");

/// What a walk down the z order looks for.
struct Walk {
    app: HWND,
    mark: PCWSTR,
    /// The manager's main window, when it is above the app's window.
    manager: Option<HWND>,
}

unsafe extern "system" fn walk(h: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the `Walk` of `manager_above`, alive for the
    // whole EnumWindows call, which runs on this thread.
    let walk = unsafe { &mut *(lparam.0 as *mut Walk) };
    if h == walk.app {
        return false.into();
    }
    // SAFETY: queries of a window handle; a stale one answers no.
    let main = unsafe {
        IsWindowVisible(h).as_bool()
            && !IsIconic(h).as_bool()
            && !GetPropW(h, walk.mark).is_invalid()
    };
    if main {
        walk.manager = Some(h);
        return false.into();
    }
    true.into()
}

/// The manager's main window when it is on screen above `app`.
fn manager_above(app: HWND, mark: PCWSTR) -> Option<HWND> {
    let mut found = Walk {
        app,
        mark,
        manager: None,
    };
    // SAFETY: the callback uses `found` only during the call. Ending the
    // walk early is reported as an error and is not one.
    unsafe {
        let _ = EnumWindows(Some(walk), LPARAM(&raw mut found as isize));
    }
    found.manager
}

/// Puts the window `app` above the manager's main window when it is below
/// it, without activating it. Returns whether it was below. A hidden window
/// is left alone. Does not wait for the window's process.
pub fn raise(app: isize) -> bool {
    raise_over(app, MAIN_WINDOW_PROPERTY)
}

fn raise_over(app: isize, mark: PCWSTR) -> bool {
    let app = HWND(app as *mut _);
    // SAFETY: a query of a window handle; a stale one is not visible.
    if !unsafe { IsWindowVisible(app) }.as_bool() {
        return false;
    }
    let Some(manager) = manager_above(app, mark) else {
        return false;
    };
    let place = |after: HWND| {
        let flags =
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
        // SAFETY: no pointers; a stale handle makes the call fail.
        let _ = unsafe { SetWindowPos(app, Some(after), 0, 0, 0, 0, flags) };
    };
    // SAFETY: no pointers.
    if unsafe { GetForegroundWindow() } == manager {
        // Windows keeps the windows of other processes below the active
        // one, except topmost ones: topmost for a moment, the window stays
        // first among the ordinary ones.
        place(HWND_TOPMOST);
        place(HWND_NOTOPMOST);
    } else {
        // SAFETY: no pointers; nothing above the manager is an error.
        let above = unsafe { GetWindow(manager, GW_HWNDPREV) };
        place(above.ok().filter(|a| !a.is_invalid()).unwrap_or(HWND_TOP));
    }
    true
}

#[cfg(test)]
pub(super) mod tests {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GW_HWNDNEXT, GWL_EXSTYLE, GetWindowLongW, SW_HIDE,
        SW_SHOWNOACTIVATE, SetPropW, ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_POPUP,
    };

    use super::*;

    /// A small window off the screen that never takes the foreground.
    pub struct TestWindow(pub HWND);

    impl TestWindow {
        pub fn new() -> Self {
            // SAFETY: a system class; no parameters that outlive the call.
            let h = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("Static"),
                    w!("above_manager test"),
                    WS_POPUP,
                    -32000,
                    -32000,
                    8,
                    8,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap();
            let t = Self(h);
            t.show(true);
            t
        }

        fn show(&self, show: bool) {
            // SAFETY: this thread's window.
            unsafe {
                let _ = ShowWindow(self.0, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }

        pub fn mark(&self, mark: PCWSTR) {
            // SAFETY: this thread's window; the value is only a mark.
            unsafe { SetPropW(self.0, mark, Some(HANDLE(std::ptr::dangling_mut()))) }.unwrap();
        }

        /// Directly below `other`.
        pub fn below(&self, other: &TestWindow) {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            // SAFETY: this thread's windows.
            unsafe { SetWindowPos(self.0, Some(other.0), 0, 0, 0, 0, flags) }.unwrap();
        }

        pub fn is_above(&self, other: &TestWindow) -> bool {
            let mut h = self.0;
            // SAFETY: a walk down the z order; its end is an error.
            while let Ok(next) = unsafe { GetWindow(h, GW_HWNDNEXT) } {
                if next == other.0 {
                    return true;
                }
                h = next;
            }
            false
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: this thread's window.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn an_app_goes_above_the_manager_and_not_above_what_is_over_it() {
        // Its own mark: a manager may be open on this PC.
        let mark = w!("Andruna.MainWindow.Test");
        let app = TestWindow::new();
        let other = TestWindow::new();
        let manager = TestWindow::new();
        manager.below(&other);
        app.below(&manager);

        // Without the mark it is some window, and nothing moves.
        assert!(!raise_over(app.0.0 as isize, mark));
        assert!(manager.is_above(&app));

        manager.mark(mark);
        // SAFETY: no arguments.
        let front = unsafe { GetForegroundWindow() };
        assert!(raise_over(app.0.0 as isize, mark));
        assert!(app.is_above(&manager));
        assert!(other.is_above(&app), "another program's window stays over");
        // SAFETY: a query of this thread's window.
        let style = unsafe { GetWindowLongW(app.0, GWL_EXSTYLE) } as u32;
        assert_eq!(style & WS_EX_TOPMOST.0, 0, "the window is not topmost");
        // SAFETY: no arguments.
        assert_ne!(unsafe { GetForegroundWindow() }, app.0, "from {front:?}");

        // Already above: nothing to do.
        assert!(!raise_over(app.0.0 as isize, mark));

        // Hidden windows on either side are left alone.
        app.below(&manager);
        app.show(false);
        assert!(!raise_over(app.0.0 as isize, mark));
        app.show(true);
        app.below(&manager);
        manager.show(false);
        assert!(!raise_over(app.0.0 as isize, mark));
    }
}
