//! Windows' touch keyboard for an app's text fields (ADR 0271): when it may
//! open, and what of the app's window it covers.
//!
//! The app asks (`showSoftInput`, `WindowInsetsController.show(ime())`, a
//! window mode); the window's compositor opens it only after a tap with a
//! finger or a pen, and Windows may still refuse. What Windows shows, also
//! when the user opened or closed it, comes back as [`Cover`]: Android's
//! `ime()` insets.

use crate::geom::{Rect, Size};
use crate::input::pointer::PointerKind;

/// What Windows says of the keyboard for one window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Keyboard {
    pub visible: bool,
    /// Where it is, in physical screen pixels; `None` while it is hidden or
    /// Windows names no place. Whether it is docked shows in the place.
    pub place: Option<Rect>,
}

/// The touch keyboard of one window: Windows' own
/// ([`crate::sys::touch_keyboard::WindowsPane`]), or a test's.
pub trait Pane {
    /// Asks for the keyboard; false when it will not come.
    fn try_show(&mut self) -> bool;
    fn try_hide(&mut self) -> bool;
    /// Asks Windows again where it is.
    fn refresh(&mut self) {}
    /// What was said last, without a call to Windows.
    fn keyboard(&self) -> Keyboard;
}

/// What the app hears of the keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cover {
    pub visible: bool,
    /// How much of the app's window it covers from the bottom, in the app's
    /// pixels.
    pub bottom: i32,
}

/// Where a window is, in physical screen pixels (its thread is DPI aware
/// per monitor, so monitors of any scale share these coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// The app's area: without the title bar and the bottom bar.
    pub app: Rect,
    /// Screen pixels per app pixel.
    pub scale: f32,
    /// The size of the app's window in its own pixels.
    pub size: Size,
    /// The work area of the monitor the window is on.
    pub work: Rect,
    /// That whole monitor: a docked keyboard may take its part out of the
    /// work area.
    pub monitor: Rect,
}

/// The part of the app's window below the top of a docked keyboard, in the
/// app's pixels. 0 when the keyboard is on another monitor, below the
/// window, or not across the window's whole width down to its end: it then
/// lies over a part of the window, as a floating keyboard does on Android,
/// which has no insets either.
pub fn covered(p: &Place, keyboard: Rect) -> i32 {
    // What of the window can be seen: the rest is off the monitor.
    let left = p.app.left.max(p.work.left);
    let right = p.app.right.min(p.work.right);
    let end = p.app.bottom.min(p.monitor.bottom);
    let across = left < right && keyboard.left <= left && keyboard.right >= right;
    if keyboard.is_empty()
        || !across
        || keyboard.bottom < end.min(p.work.bottom)
        || keyboard.top >= end
        || p.app.top >= end
        || p.scale.is_nan()
        || p.scale <= 0.0
    {
        return 0;
    }
    let px = p.app.bottom - keyboard.top.max(p.app.top);
    // Rounded up: a line that is half covered is covered.
    ((px as f32 / p.scale).ceil() as i32).clamp(0, p.size.height.max(0))
}

/// What the app hears for what Windows says.
pub fn cover(p: &Place, k: Keyboard) -> Cover {
    Cover {
        visible: k.visible,
        bottom: k.place.filter(|_| k.visible).map_or(0, |r| covered(p, r)),
    }
}

/// Whether the keyboard may open for the pointer the user used last in the
/// window: on Windows a finger or a pen opens it, a mouse does not.
pub fn opens_for(last: Option<PointerKind>) -> bool {
    matches!(last, Some(PointerKind::Touch | PointerKind::Pen))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect::new(0, 0, 1920, 1040);
    const MONITOR: Rect = Rect::new(0, 0, 1920, 1080);

    fn place(app: Rect) -> Place {
        Place {
            app,
            scale: 1.0,
            size: app.size(),
            work: WORK,
            monitor: MONITOR,
        }
    }

    const DOCKED: Rect = Rect::new(0, 640, 1920, 1080);

    #[test]
    fn a_docked_keyboard_covers_the_windows_end() {
        // Partly.
        assert_eq!(covered(&place(Rect::new(100, 100, 700, 1000)), DOCKED), 360);
        // Maximized: down to the end of the work area.
        assert_eq!(covered(&place(Rect::new(0, 32, 1920, 1040)), DOCKED), 400);
        // Wholly.
        assert_eq!(covered(&place(Rect::new(100, 700, 700, 1000)), DOCKED), 300);
        // Not at all: the window ends where the keyboard starts.
        assert_eq!(covered(&place(Rect::new(100, 100, 700, 640)), DOCKED), 0);
        assert_eq!(covered(&place(Rect::new(100, 100, 700, 641)), DOCKED), 1);
        // The keyboard took its place out of the work area.
        let mut p = place(Rect::new(100, 100, 700, 1000));
        p.work.bottom = DOCKED.top;
        assert_eq!(covered(&p, DOCKED), 360);
        // The window goes on below the monitor: what is there is covered too.
        assert_eq!(covered(&place(Rect::new(100, 500, 700, 1300)), DOCKED), 660);
        // It begins at the taskbar, which the keyboard covers with it.
        assert_eq!(
            covered(&place(Rect::new(100, 1050, 700, 1300)), DOCKED),
            250
        );
        // It begins below the monitor.
        assert_eq!(covered(&place(Rect::new(100, 1080, 700, 1300)), DOCKED), 0);
        // It reaches over the monitor's side; the keyboard cannot follow.
        assert_eq!(covered(&place(Rect::new(-50, 100, 700, 1000)), DOCKED), 360);
    }

    #[test]
    fn a_keyboard_of_another_monitor_covers_nothing() {
        let right = Rect::new(1920, 640, 3840, 1080);
        assert_eq!(covered(&place(Rect::new(100, 100, 700, 1000)), right), 0);
        // A window on a monitor left of the primary one, with a scale of
        // its own: the coordinates are negative.
        let p = Place {
            app: Rect::new(-2400, 200, -1200, 1300),
            scale: 1.0,
            size: Size::new(1200, 1100),
            work: Rect::new(-2560, 0, 0, 1400),
            monitor: MONITOR,
        };
        assert_eq!(covered(&p, Rect::new(-2560, 900, 0, 1440)), 400);
        assert_eq!(covered(&p, DOCKED), 0);
    }

    #[test]
    fn a_scaled_window_counts_in_the_apps_pixels() {
        let p = Place {
            app: Rect::new(100, 100, 700, 1000),
            scale: 0.75,
            size: Size::new(800, 1200),
            work: WORK,
            monitor: MONITOR,
        };
        assert_eq!(covered(&p, DOCKED), 480);
        assert_eq!(covered(&p, Rect::new(0, 639, 1920, 1080)), 482);
        // Never more than the window has.
        assert_eq!(covered(&p, Rect::new(0, 0, 1920, 1080)), 1200);
        assert_eq!(covered(&Place { scale: 0.0, ..p }, DOCKED), 0);
    }

    #[test]
    fn a_floating_keyboard_has_no_insets_but_shows() {
        let p = place(Rect::new(100, 100, 1100, 1000));
        // Without a place.
        let floating = Keyboard {
            visible: true,
            place: None,
        };
        let shows = Cover {
            visible: true,
            bottom: 0,
        };
        assert_eq!(cover(&p, floating), shows);
        // Over a part of the window's width, or above its end.
        for r in [
            Rect::new(400, 640, 1900, 1080),
            Rect::new(0, 640, 900, 1080),
            Rect::new(0, 300, 1920, 700),
            Rect::default(),
        ] {
            assert_eq!(covered(&p, r), 0, "{r:?}");
        }
    }

    #[test]
    fn a_hidden_keyboard_covers_nothing() {
        let p = place(Rect::new(100, 100, 700, 1000));
        let mut k = Keyboard {
            visible: true,
            place: Some(DOCKED),
        };
        assert_eq!(cover(&p, k).bottom, 360);
        k.visible = false;
        assert_eq!(cover(&p, k), Cover::default());
    }

    #[test]
    fn only_a_finger_or_a_pen_opens_it() {
        assert!(opens_for(Some(PointerKind::Touch)));
        assert!(opens_for(Some(PointerKind::Pen)));
        assert!(!opens_for(Some(PointerKind::Mouse)));
        assert!(!opens_for(None));
    }
}
