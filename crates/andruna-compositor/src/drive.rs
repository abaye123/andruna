//! Driving an app's window without Windows' input stack (ADR 0164):
//! input that goes straight into the window's input path (the same
//! pointer and key trackers, InputChannels and IME commit path that
//! Windows' input goes through), for tests and development tools.
//!
//! Nothing here touches the desktop: the Windows window is not activated
//! or brought forward, the cursor does not move, and Windows' keyboard
//! focus stays where the user has it. The app sees ordinary Android input:
//! touch from the touchscreen device, mouse from the mouse device, keys
//! from the keyboard, committed text through the focused editor's
//! `InputConnection`. Where Android needs the window focused (keys, text),
//! the window gets Android's window focus inside Andruna's model
//! ([`Step::Focus`]), as a click on it would give it.
//!
//! [`Step`]s are what the compositor thread applies at once
//! ([`crate::compositor::Compositor::drive`]); a [`Gesture`] is a timed
//! sequence of them ([`perform`]), run on the caller's thread so that the
//! events carry real time between them.

use std::io;
use std::time::Duration;

use crate::android::keycode as kc;
use crate::compositor::{Compositor, WindowId};

/// The coordinate space of a [`Point`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Space {
    /// The Windows window's client pixels: the pixels of
    /// [`Compositor::screenshot`]. The title bar is part of the client
    /// area, above the app's window (ADR 0163); the app's pixels start
    /// below it.
    #[default]
    Client,
    /// The app's main window pixels, as `MotionEvent.getX`/`getY` report
    /// them. The same as client pixels unless the app is letterboxed or
    /// scaled (size compatibility).
    App,
    /// The app's density-independent pixels: app pixels divided by
    /// `densityDpi / 160`.
    Dp,
}

/// A position in a window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub space: Space,
}

impl Point {
    pub fn client(x: f32, y: f32) -> Point {
        Point {
            x,
            y,
            space: Space::Client,
        }
    }

    pub fn app(x: f32, y: f32) -> Point {
        Point {
            x,
            y,
            space: Space::App,
        }
    }

    pub fn dp(x: f32, y: f32) -> Point {
        Point {
            x,
            y,
            space: Space::Dp,
        }
    }

    /// The point in app pixels, given the window's content rectangle (its
    /// left and top in client pixels), content scale and density.
    pub fn to_app(
        self,
        content_left: i32,
        content_top: i32,
        scale: f32,
        density_dpi: u32,
    ) -> (f32, f32) {
        match self.space {
            Space::App => (self.x, self.y),
            Space::Client => {
                let s = if scale > 0.0 { scale } else { 1.0 };
                (
                    (self.x - content_left as f32) / s,
                    (self.y - content_top as f32) / s,
                )
            }
            Space::Dp => {
                let d = density_dpi.max(1) as f32 / 160.0;
                (self.x * d, self.y * d)
            }
        }
    }

    fn lerp(self, to: Point, t: f32) -> Point {
        Point {
            x: self.x + (to.x - self.x) * t,
            y: self.y + (to.y - self.y) * t,
            space: self.space,
        }
    }
}

/// One touch contact in a [`Step::Touch`] frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    /// Identifies the contact across frames (any number; Android's
    /// pointer ids are assigned as for real touches).
    pub id: u32,
    pub at: Point,
    /// False: the contact lifts in this frame.
    pub down: bool,
}

/// What the compositor applies to a window at once.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// One frame of the touchscreen: every contact that is down or lifts
    /// now. Contacts not listed that were down lift.
    Touch(Vec<Contact>),
    /// The mouse over the window with Android `BUTTON_*` bits held
    /// (`in_range` false: the mouse leaves the window).
    Mouse {
        at: Point,
        buttons: i32,
        in_range: bool,
    },
    /// The mouse wheel at a point, in detents (positive: up, right).
    Scroll {
        at: Point,
        vertical: f32,
        horizontal: f32,
    },
    /// A key goes down or up (an Android key code). Keys of a PC keyboard
    /// come from the keyboard device with their scan code; others (Back,
    /// Home, ...) from the virtual keyboard, as the system sends them.
    Key { code: i32, down: bool },
    /// Text committed to the focused editor (`InputConnection.commitText`),
    /// the path an input method's text takes: any script, Hebrew
    /// included.
    Text(String),
    /// Android's window focus for the window, without Windows' focus.
    Focus(bool),
}

/// A timed sequence of [`Step`]s.
#[derive(Clone, Debug, PartialEq)]
pub enum Gesture {
    /// A touch down and up at a point; held for `hold` (a long press from
    /// about 500 ms, Android's long press timeout).
    Tap {
        at: Point,
        hold: Duration,
    },
    /// A touch drag from one point to another over `duration`, with a
    /// move about every 8 ms; `hold` before moving (a drag after a long
    /// press).
    Swipe {
        from: Point,
        to: Point,
        duration: Duration,
        hold: Duration,
    },
    /// Two fingers moving from `from` to `to` each (a pinch or a two
    /// finger pan): multi-touch.
    TwoFingers {
        from: [Point; 2],
        to: [Point; 2],
        duration: Duration,
    },
    /// A mouse click (primary button) at a point; `secondary` for the
    /// right button.
    Click {
        at: Point,
        secondary: bool,
    },
    /// The mouse wheel.
    Scroll {
        at: Point,
        vertical: f32,
        horizontal: f32,
    },
    /// A key pressed and released, with modifier keys held around it.
    Key {
        code: i32,
        modifiers: Vec<i32>,
    },
    /// One key goes down (and stays down) or up: a key held across other
    /// gestures (the arrow keys of the joystick, ADR 0228).
    KeyChange {
        code: i32,
        down: bool,
    },
    Text(String),
    Focus(bool),
}

/// Time between the moves of a drag.
const MOVE_INTERVAL: Duration = Duration::from_millis(8);

/// Runs a gesture on a window, sleeping between its steps.
pub fn perform(c: &Compositor, w: WindowId, g: &Gesture) -> io::Result<()> {
    perform_with(g, |s| c.drive(w, s))
}

/// Runs a gesture through `apply`, which applies one step at once (the
/// compositor of this process, or the window channel to the process that
/// owns the window, ADR 0172), sleeping between the steps.
pub fn perform_with(g: &Gesture, apply: impl Fn(Step) -> io::Result<()>) -> io::Result<()> {
    let touch = |contacts: &[(u32, Point, bool)]| {
        apply(Step::Touch(
            contacts
                .iter()
                .map(|&(id, at, down)| Contact { id, at, down })
                .collect(),
        ))
    };
    match g {
        Gesture::Tap { at, hold } => {
            touch(&[(0, *at, true)])?;
            std::thread::sleep((*hold).max(Duration::from_millis(1)));
            touch(&[(0, *at, false)])
        }
        Gesture::Swipe {
            from,
            to,
            duration,
            hold,
        } => {
            touch(&[(0, *from, true)])?;
            if !hold.is_zero() {
                std::thread::sleep(*hold);
            }
            let n = steps(*duration);
            for i in 1..=n {
                std::thread::sleep(*duration / n);
                touch(&[(0, from.lerp(*to, i as f32 / n as f32), true)])?;
            }
            touch(&[(0, *to, false)])
        }
        Gesture::TwoFingers { from, to, duration } => {
            touch(&[(0, from[0], true)])?;
            std::thread::sleep(MOVE_INTERVAL);
            touch(&[(0, from[0], true), (1, from[1], true)])?;
            let n = steps(*duration);
            for i in 1..=n {
                std::thread::sleep(*duration / n);
                let t = i as f32 / n as f32;
                touch(&[
                    (0, from[0].lerp(to[0], t), true),
                    (1, from[1].lerp(to[1], t), true),
                ])?;
            }
            touch(&[(0, to[0], true), (1, to[1], false)])?;
            std::thread::sleep(MOVE_INTERVAL);
            touch(&[(0, to[0], false)])
        }
        Gesture::Click { at, secondary } => {
            let button = if *secondary {
                crate::android::motion::BUTTON_SECONDARY
            } else {
                crate::android::motion::BUTTON_PRIMARY
            };
            let mouse = |buttons, in_range| {
                apply(Step::Mouse {
                    at: *at,
                    buttons,
                    in_range,
                })
            };
            mouse(0, true)?;
            std::thread::sleep(MOVE_INTERVAL);
            mouse(button, true)?;
            std::thread::sleep(Duration::from_millis(60));
            mouse(0, true)?;
            std::thread::sleep(MOVE_INTERVAL);
            mouse(0, false)
        }
        Gesture::Scroll {
            at,
            vertical,
            horizontal,
        } => apply(Step::Scroll {
            at: *at,
            vertical: *vertical,
            horizontal: *horizontal,
        }),
        Gesture::Key { code, modifiers } => {
            for m in modifiers {
                apply(Step::Key {
                    code: *m,
                    down: true,
                })?;
            }
            apply(Step::Key {
                code: *code,
                down: true,
            })?;
            std::thread::sleep(Duration::from_millis(30));
            apply(Step::Key {
                code: *code,
                down: false,
            })?;
            for m in modifiers.iter().rev() {
                apply(Step::Key {
                    code: *m,
                    down: false,
                })?;
            }
            Ok(())
        }
        Gesture::KeyChange { code, down } => apply(Step::Key {
            code: *code,
            down: *down,
        }),
        Gesture::Text(t) => apply(Step::Text(t.clone())),
        Gesture::Focus(f) => apply(Step::Focus(*f)),
    }
}

fn steps(d: Duration) -> u32 {
    ((d.as_millis() / MOVE_INTERVAL.as_millis()) as u32).clamp(1, 1000)
}

/// The PC keyboard scan code (set 1, `0xE0xx` extended) of an Android key
/// code, if a key of the keyboard produces it. Back, Home and Forward come
/// from the system (the virtual keyboard), as the title bar's back button
/// sends them, not from a keyboard's browser keys.
pub fn scan_code_of(code: i32) -> Option<u16> {
    if matches!(code, kc::BACK | kc::HOME | kc::FORWARD) {
        return None;
    }
    (0x01u16..=0x7F)
        .chain(0xE001..=0xE07F)
        .find(|&scan| crate::input::keys::map_scan_code(scan).is_some_and(|(_, c)| c == code))
}

/// Key names as `KeyEvent.keyCodeToString` gives them, without the
/// `KEYCODE_` prefix (also accepted with it, in any case), and a few
/// short names. A single digit is that digit's key; a number of two or
/// more digits is the key code itself.
pub fn key_code(name: &str) -> Option<i32> {
    let n = name.trim().to_ascii_uppercase();
    let n = n.strip_prefix("KEYCODE_").unwrap_or(&n);
    if n.len() > 1
        && n.bytes().all(|c| c.is_ascii_digit())
        && let Ok(v) = n.parse::<i32>()
    {
        return (1..=400).contains(&v).then_some(v);
    }
    if n.len() == 1 {
        let c = n.as_bytes()[0];
        if c.is_ascii_uppercase() {
            return Some(kc::A + (c - b'A') as i32);
        }
        if c.is_ascii_digit() {
            return Some(kc::NUM_0 + (c - b'0') as i32);
        }
    }
    if let Some(f) = n.strip_prefix('F')
        && let Ok(i) = f.parse::<i32>()
        && (1..=12).contains(&i)
    {
        return Some(kc::F1 + i - 1);
    }
    Some(match n {
        "HOME" => kc::HOME,
        "BACK" => kc::BACK,
        "UP" | "DPAD_UP" => kc::DPAD_UP,
        "DOWN" | "DPAD_DOWN" => kc::DPAD_DOWN,
        "LEFT" | "DPAD_LEFT" => kc::DPAD_LEFT,
        "RIGHT" | "DPAD_RIGHT" => kc::DPAD_RIGHT,
        "VOLUME_UP" => kc::VOLUME_UP,
        "VOLUME_DOWN" => kc::VOLUME_DOWN,
        "COMMA" => kc::COMMA,
        "PERIOD" => kc::PERIOD,
        "ALT" | "ALT_LEFT" => kc::ALT_LEFT,
        "ALT_RIGHT" => kc::ALT_RIGHT,
        "SHIFT" | "SHIFT_LEFT" => kc::SHIFT_LEFT,
        "SHIFT_RIGHT" => kc::SHIFT_RIGHT,
        "TAB" => kc::TAB,
        "SPACE" => kc::SPACE,
        "ENTER" | "RETURN" => kc::ENTER,
        "DEL" | "BACKSPACE" => kc::DEL,
        "GRAVE" => kc::GRAVE,
        "MINUS" => kc::MINUS,
        "EQUALS" => kc::EQUALS,
        "LEFT_BRACKET" => kc::LEFT_BRACKET,
        "RIGHT_BRACKET" => kc::RIGHT_BRACKET,
        "BACKSLASH" => kc::BACKSLASH,
        "SEMICOLON" => kc::SEMICOLON,
        "APOSTROPHE" => kc::APOSTROPHE,
        "SLASH" => kc::SLASH,
        "MENU" => kc::MENU,
        "SEARCH" => kc::SEARCH,
        "MEDIA_PLAY_PAUSE" => kc::MEDIA_PLAY_PAUSE,
        "PAGE_UP" => kc::PAGE_UP,
        "PAGE_DOWN" => kc::PAGE_DOWN,
        "ESCAPE" | "ESC" => kc::ESCAPE,
        "FORWARD_DEL" | "DELETE" => kc::FORWARD_DEL,
        "CTRL" | "CTRL_LEFT" => kc::CTRL_LEFT,
        "CTRL_RIGHT" => kc::CTRL_RIGHT,
        "META" | "META_LEFT" => kc::META_LEFT,
        "MOVE_HOME" => kc::MOVE_HOME,
        "MOVE_END" | "END" => kc::MOVE_END,
        "INSERT" => kc::INSERT,
        "FORWARD" => kc::FORWARD,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names() {
        assert_eq!(key_code("BACK"), Some(kc::BACK));
        assert_eq!(key_code("keycode_enter"), Some(kc::ENTER));
        assert_eq!(key_code("a"), Some(kc::A));
        assert_eq!(key_code("7"), Some(kc::NUM_7));
        assert_eq!(key_code("66"), Some(66));
        assert_eq!(key_code("F12"), Some(kc::F12));
        assert_eq!(key_code("DPAD_LEFT"), Some(kc::DPAD_LEFT));
        assert_eq!(key_code("nonsense"), None);
    }

    #[test]
    fn scan_codes_of_keys() {
        assert_eq!(scan_code_of(kc::ESCAPE), Some(0x01));
        assert_eq!(scan_code_of(kc::ENTER), Some(0x1C));
        assert_eq!(scan_code_of(kc::A), Some(0x1E));
        assert_eq!(scan_code_of(kc::DPAD_LEFT), Some(0xE04B));
        assert_eq!(scan_code_of(kc::BACK), None);
        assert_eq!(scan_code_of(kc::HOME), None);
    }

    #[test]
    fn points_to_app_pixels() {
        // Content at the client's origin, no scaling: the same pixels.
        assert_eq!(
            Point::client(10.0, 20.0).to_app(0, 0, 1.0, 320),
            (10.0, 20.0)
        );
        // Letterboxed and scaled: offset, then divided.
        assert_eq!(
            Point::client(110.0, 60.0).to_app(100, 40, 2.0, 320),
            (5.0, 10.0)
        );
        // dp at 2x density.
        assert_eq!(Point::dp(10.0, 5.0).to_app(100, 40, 2.0, 320), (20.0, 10.0));
        assert_eq!(Point::app(3.0, 4.0).to_app(100, 40, 2.0, 320), (3.0, 4.0));
    }

    #[test]
    fn gestures_become_steps_in_order() {
        let steps = std::cell::RefCell::new(Vec::new());
        let record = |s: Step| {
            steps.borrow_mut().push(s);
            Ok(())
        };
        let at = Point::dp(5.0, 6.0);
        perform_with(
            &Gesture::Tap {
                at,
                hold: Duration::from_millis(1),
            },
            record,
        )
        .unwrap();
        perform_with(
            &Gesture::Key {
                code: kc::A,
                modifiers: vec![kc::CTRL_LEFT],
            },
            record,
        )
        .unwrap();
        let touch = |down| Step::Touch(vec![Contact { id: 0, at, down }]);
        let key = |code, down| Step::Key { code, down };
        assert_eq!(
            steps.into_inner(),
            vec![
                touch(true),
                touch(false),
                key(kc::CTRL_LEFT, true),
                key(kc::A, true),
                key(kc::A, false),
                key(kc::CTRL_LEFT, false),
            ]
        );
        // The first error ends the gesture.
        let tried = std::cell::Cell::new(0);
        let failing = |_: Step| {
            tried.set(tried.get() + 1);
            Err(io::Error::other("the window is gone"))
        };
        let tap = Gesture::Tap {
            at,
            hold: Duration::from_millis(1),
        };
        assert!(perform_with(&tap, failing).is_err());
        assert_eq!(tried.get(), 1);
    }
}
