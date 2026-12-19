//! The arrow keys (and optionally W, A, S and D) as a virtual touch
//! joystick (ADR 0228).
//!
//! Many games take only touch input: their stick is a region of the
//! screen where a finger goes down and drags. With the joystick on for an
//! app, a stick key going down puts a finger down at the stick's center
//! (the anchor the user chose) and moves it by the stick's radius in the
//! direction the held keys give (two keys: a diagonal, opposite keys
//! cancel out); when the last stick key goes up, the finger lifts. The
//! stick keys are then not key events for the app.
//!
//! The finger is one contact of the window's touch screen, together with
//! the user's real touch contacts and, while the joystick is on, the
//! mouse's left button, which is a finger too ([`TouchMix`]): a click
//! while steering is `ACTION_POINTER_DOWN` of the same gesture, as a
//! second finger on a phone would be.
//!
//! Everything here is pure state; the compositor feeds it keys and frames
//! and passes the frames it builds to the touch [`PointerTracker`]
//! (`crate::input::pointer`).
//!
//! [`PointerTracker`]: super::pointer::PointerTracker

use super::pointer::{PointerFrame, PointerSample};
use crate::android::motion::BUTTON_PRIMARY;

/// The Windows-side pointer id of the stick's finger: outside the ids
/// Windows gives pointers (small numbers) and the driver's
/// (`0xFFFF_0000` and up, ADR 0164). The Android pointer id is the touch
/// tracker's lowest free one, as for any contact.
pub const STICK_POINTER_ID: u32 = 0xFFFE_0001;

/// The stick's center when the user has not chosen one: low on the left,
/// where games put their stick.
pub const DEFAULT_ANCHOR: (f32, f32) = (0.2, 0.75);
/// The stick's radius when the user has not chosen one, as a fraction of
/// the window's shorter side.
pub const DEFAULT_RADIUS: f32 = 0.12;
/// The radius' range.
pub const MIN_RADIUS: f32 = 0.02;
pub const MAX_RADIUS: f32 = 0.5;

/// A window's joystick, when it is on.
#[derive(Clone, Debug, PartialEq)]
pub struct JoystickConfig {
    /// The stick's center, as fractions (0 to 1) of the app's window
    /// width and height: it stays at the same place in the game's picture
    /// when the window is resized.
    pub anchor: (f32, f32),
    /// How far the finger moves from the center, as a fraction of the
    /// app's window's shorter side.
    pub radius: f32,
    /// W, A, S and D steer too.
    pub wasd: bool,
    /// The window menu's item that lets the user click the stick's center
    /// ("Set stick position"), in the UI language.
    pub menu_text: String,
}

impl Default for JoystickConfig {
    fn default() -> Self {
        Self {
            anchor: DEFAULT_ANCHOR,
            radius: DEFAULT_RADIUS,
            wasd: false,
            menu_text: "Set stick position".into(),
        }
    }
}

impl JoystickConfig {
    /// The values inside their ranges; a value that is not a number takes
    /// the default.
    pub fn clamped(mut self) -> Self {
        let unit = |v: f32, d: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { d };
        self.anchor = (
            unit(self.anchor.0, DEFAULT_ANCHOR.0),
            unit(self.anchor.1, DEFAULT_ANCHOR.1),
        );
        self.radius = if self.radius.is_finite() {
            self.radius.clamp(MIN_RADIUS, MAX_RADIUS)
        } else {
            DEFAULT_RADIUS
        };
        self
    }

    /// Where the finger is for the stick's `offset` (from
    /// [`Stick::offset`]) in an app window of `width` by `height` pixels.
    pub fn finger_at(&self, offset: (f32, f32), width: f32, height: f32) -> (f32, f32) {
        let r = self.radius * width.min(height);
        (
            self.anchor.0 * width + offset.0 * r,
            self.anchor.1 * height + offset.1 * r,
        )
    }

    /// The anchor for a click at `(x, y)` in an app window of `width` by
    /// `height` pixels; `None` outside it.
    pub fn anchor_of(x: f32, y: f32, width: f32, height: f32) -> Option<(f32, f32)> {
        if width <= 0.0
            || height <= 0.0
            || !(0.0..width).contains(&x)
            || !(0.0..height).contains(&y)
        {
            return None;
        }
        Some((x / width, y / height))
    }
}

/// A stick direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    fn vector(self) -> (f32, f32) {
        match self {
            Self::Up => (0.0, -1.0),
            Self::Down => (0.0, 1.0),
            Self::Left => (-1.0, 0.0),
            Self::Right => (1.0, 0.0),
        }
    }
}

/// The direction of the key with PC scan code `scan` (set 1, `0xE0xx`
/// extended): the arrow keys, and W, A, S and D when `wasd`. The numeric
/// keypad's arrows (without Num Lock) are not the stick's.
pub fn direction_of(scan: u16, wasd: bool) -> Option<Direction> {
    Some(match scan {
        0xE048 => Direction::Up,
        0xE050 => Direction::Down,
        0xE04B => Direction::Left,
        0xE04D => Direction::Right,
        0x11 if wasd => Direction::Up,
        0x1F if wasd => Direction::Down,
        0x1E if wasd => Direction::Left,
        0x20 if wasd => Direction::Right,
        _ => return None,
    })
}

/// The stick keys held.
#[derive(Clone, Debug, Default)]
pub struct Stick {
    /// By scan code: a key's up is the stick's only when its down was
    /// (a key held when the joystick was turned on, or with Ctrl or Alt,
    /// goes up to the app as it went down).
    held: Vec<(u16, Direction)>,
}

impl Stick {
    /// A key went down (or repeats) or up. `None`: not the stick's, the
    /// app gets it. `Some(changed)`: the stick's; `changed` when the
    /// finger moves, goes down or lifts. A new down with `modifiers`
    /// (Ctrl, Alt or Windows held, a shortcut such as Alt+Left) is not
    /// the stick's.
    pub fn key(&mut self, scan: u16, down: bool, wasd: bool, modifiers: bool) -> Option<bool> {
        let held = self.held.iter().position(|(s, _)| *s == scan);
        if !down {
            let i = held?;
            let before = self.offset();
            self.held.remove(i);
            return Some(before != self.offset());
        }
        if held.is_some() {
            // Auto-repeat: the finger stays.
            return Some(false);
        }
        if modifiers {
            return None;
        }
        let d = direction_of(scan, wasd)?;
        let before = self.offset();
        self.held.push((scan, d));
        Some(before != self.offset())
    }

    /// The finger's direction from the stick's center, of length 1 (or 0
    /// when the held keys cancel out); `None` when no stick key is held
    /// (no finger).
    pub fn offset(&self) -> Option<(f32, f32)> {
        if self.held.is_empty() {
            return None;
        }
        let mut seen: Vec<Direction> = Vec::new();
        let (mut x, mut y) = (0.0f32, 0.0f32);
        for (_, d) in &self.held {
            // W and Up both held move as one key.
            if seen.contains(d) {
                continue;
            }
            seen.push(*d);
            let (dx, dy) = d.vector();
            x += dx;
            y += dy;
        }
        let len = (x * x + y * y).sqrt();
        if len > 0.0 {
            Some((x / len, y / len))
        } else {
            Some((0.0, 0.0))
        }
    }

    /// Lets go of every stick key (the window lost the keyboard focus, the
    /// joystick was turned off); true when the finger was down.
    pub fn release_all(&mut self) -> bool {
        let was = !self.held.is_empty();
        self.held.clear();
        was
    }

    pub fn is_held(&self) -> bool {
        !self.held.is_empty()
    }
}

/// The contacts of a window's touch screen while the joystick is on: the
/// touch contacts (Windows' or the driver's), the mouse's left button as
/// a finger, and the stick's finger. Each source reports only its own
/// contacts; the frames built here hold all of them, as the touch
/// tracker expects (a contact missing from a frame lifted).
#[derive(Clone, Debug, Default)]
pub struct TouchMix {
    touch: Vec<PointerSample>,
    mouse: Option<PointerSample>,
    stick: Option<(f32, f32)>,
}

impl TouchMix {
    fn frame(&self, time_ns: i64, mut pointers: Vec<PointerSample>) -> PointerFrame {
        pointers.extend(self.mouse);
        if let Some((x, y)) = self.stick {
            pointers.push(finger(STICK_POINTER_ID, x, y));
        }
        PointerFrame { time_ns, pointers }
    }

    /// A frame of the touch screen: its contacts are kept, and the frame
    /// goes on with the mouse's and the stick's fingers.
    pub fn touch_frame(&mut self, f: &PointerFrame) -> PointerFrame {
        if f.pointers.iter().any(|p| p.canceled) {
            // Windows cancelled the touch contacts: the tracker cancels the
            // whole gesture; the other fingers go down again with their
            // next change.
            self.touch.clear();
            self.mouse = None;
            self.stick = None;
            return f.clone();
        }
        self.touch = f
            .pointers
            .iter()
            .filter(|p| p.in_contact)
            .copied()
            .collect();
        self.frame(f.time_ns, f.pointers.clone())
    }

    /// A frame of the mouse: what goes on to the mouse tracker (the left
    /// button taken out; while it is held the mouse is not in range, so
    /// no hover events), and the touch screen's frame with the mouse's
    /// finger.
    pub fn mouse_frame(&mut self, f: &PointerFrame) -> (PointerFrame, PointerFrame) {
        let mut mouse = f.clone();
        self.mouse = None;
        for p in &mut mouse.pointers {
            if p.buttons & BUTTON_PRIMARY != 0 && !p.canceled && p.in_range {
                self.mouse = Some(finger(p.id, p.x, p.y));
                p.in_range = false;
            }
            p.buttons &= !BUTTON_PRIMARY;
        }
        let touch = self.frame(f.time_ns, self.touch.clone());
        (mouse, touch)
    }

    /// The stick's finger is at `at` (`None`: lifted).
    pub fn stick_frame(&mut self, time_ns: i64, at: Option<(f32, f32)>) -> PointerFrame {
        self.stick = at;
        self.frame(time_ns, self.touch.clone())
    }

    /// The stick's finger is down.
    pub fn stick_down(&self) -> bool {
        self.stick.is_some()
    }

    /// The mouse's left button is a finger on the touch screen now.
    pub fn mouse_down(&self) -> bool {
        self.mouse.is_some()
    }

    /// The touch screen's frame with the mouse's finger lifted (the mouse
    /// left the window's content for its chrome).
    pub fn lift_mouse(&mut self, time_ns: i64) -> Option<PointerFrame> {
        self.mouse.take()?;
        Some(self.frame(time_ns, self.touch.clone()))
    }
}

fn finger(id: u32, x: f32, y: f32) -> PointerSample {
    PointerSample {
        id,
        x,
        y,
        in_contact: true,
        in_range: true,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::android::motion::*;
    use crate::input::InputEvent;
    use crate::input::pointer::{PointerKind, PointerTracker};

    const UP: u16 = 0xE048;
    const DOWN: u16 = 0xE050;
    const LEFT: u16 = 0xE04B;
    const RIGHT: u16 = 0xE04D;
    const W: u16 = 0x11;
    const D: u16 = 0x20;

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4
    }

    #[test]
    fn keys_give_directions_and_diagonals() {
        let mut s = Stick::default();
        assert_eq!(s.offset(), None);
        assert_eq!(s.key(RIGHT, true, false, false), Some(true));
        assert!(close(s.offset().unwrap(), (1.0, 0.0)));
        // Auto-repeat changes nothing.
        assert_eq!(s.key(RIGHT, true, false, false), Some(false));
        assert_eq!(s.key(UP, true, false, false), Some(true));
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert!(close(s.offset().unwrap(), (h, -h)));
        // Opposite keys cancel out; the finger stays down at the center.
        assert_eq!(s.key(LEFT, true, false, false), Some(true));
        assert!(close(s.offset().unwrap(), (0.0, -1.0)));
        assert_eq!(s.key(DOWN, true, false, false), Some(true));
        assert!(close(s.offset().unwrap(), (0.0, 0.0)));
        for k in [UP, DOWN, LEFT] {
            s.key(k, false, false, false);
        }
        assert!(close(s.offset().unwrap(), (1.0, 0.0)));
        assert_eq!(s.key(RIGHT, false, false, false), Some(true));
        assert_eq!(s.offset(), None);
        assert!(!s.is_held());
    }

    #[test]
    fn other_keys_and_shortcuts_stay_the_apps() {
        let mut s = Stick::default();
        // W, A, S, D only when chosen.
        assert_eq!(s.key(W, true, false, false), None);
        assert_eq!(s.key(W, false, false, false), None);
        assert_eq!(s.key(W, true, true, false), Some(true));
        assert!(close(s.offset().unwrap(), (0.0, -1.0)));
        // W and Up held move as one key.
        assert_eq!(s.key(UP, true, true, false), Some(false));
        assert_eq!(s.key(D, true, true, false), Some(true));
        s.release_all();
        // Not a stick key.
        assert_eq!(s.key(0x1C, true, true, false), None);
        // Alt+Left (Back) is a shortcut; its up is the app's too.
        assert_eq!(s.key(LEFT, true, false, true), None);
        assert_eq!(s.key(LEFT, false, false, false), None);
        // An up whose down the app got stays the app's.
        assert_eq!(s.key(RIGHT, false, false, false), None);
        // A stick key held, then Alt: its repeat and up stay the stick's.
        assert_eq!(s.key(RIGHT, true, false, false), Some(true));
        assert_eq!(s.key(RIGHT, true, false, true), Some(false));
        assert_eq!(s.key(RIGHT, false, false, true), Some(true));
    }

    #[test]
    fn the_finger_is_at_the_anchor_plus_the_radius() {
        let c = JoystickConfig {
            anchor: (0.25, 0.5),
            radius: 0.1,
            ..Default::default()
        };
        // 400 by 800: the shorter side is 400, the radius 40 px.
        assert!(close(c.finger_at((0.0, 0.0), 400.0, 800.0), (100.0, 400.0)));
        assert!(close(c.finger_at((1.0, 0.0), 400.0, 800.0), (140.0, 400.0)));
        assert!(close(
            c.finger_at((0.0, -1.0), 400.0, 800.0),
            (100.0, 360.0)
        ));
        assert_eq!(
            JoystickConfig::anchor_of(100.0, 600.0, 400.0, 800.0),
            Some((0.25, 0.75))
        );
        assert_eq!(JoystickConfig::anchor_of(400.0, 10.0, 400.0, 800.0), None);
        assert_eq!(JoystickConfig::anchor_of(-1.0, 10.0, 400.0, 800.0), None);
    }

    #[test]
    fn values_out_of_range_are_clamped() {
        let c = JoystickConfig {
            anchor: (f32::NAN, 7.0),
            radius: 9.0,
            ..Default::default()
        }
        .clamped();
        assert_eq!(c.anchor, (DEFAULT_ANCHOR.0, 1.0));
        assert_eq!(c.radius, MAX_RADIUS);
        let c = JoystickConfig {
            radius: f32::INFINITY,
            ..Default::default()
        }
        .clamped();
        assert_eq!(c.radius, DEFAULT_RADIUS);
    }

    fn actions(events: &[InputEvent]) -> Vec<(i32, Vec<(f32, f32)>)> {
        events
            .iter()
            .filter_map(|e| match e {
                InputEvent::Motion(m) => Some((
                    m.action,
                    m.current().iter().map(|c| (c.x(), c.y())).collect(),
                )),
                _ => None,
            })
            .collect()
    }

    /// Key changes to the touch tracker's events: down at the center, a
    /// move by the radius, a diagonal, and up when the last key goes.
    #[test]
    fn key_state_to_touch_events() {
        let c = JoystickConfig {
            anchor: (0.5, 0.5),
            radius: 0.25,
            ..Default::default()
        };
        let (w, h) = (400.0, 400.0);
        let mut stick = Stick::default();
        let mut mix = TouchMix::default();
        let mut touch = PointerTracker::new(PointerKind::Touch);
        let mut t = 0;
        let mut step = |stick: &mut Stick, mix: &mut TouchMix, scan, down| {
            t += 1_000_000;
            assert_eq!(stick.key(scan, down, false, false), Some(true));
            let mut frames = Vec::new();
            if down && mix.stick.is_none() {
                // The finger goes down at the center first, then moves.
                frames.push(mix.stick_frame(t, Some(c.finger_at((0.0, 0.0), w, h))));
            }
            let at = stick.offset().map(|o| c.finger_at(o, w, h));
            frames.push(mix.stick_frame(t, at));
            touch.process(&frames, 0)
        };
        let e = step(&mut stick, &mut mix, RIGHT, true);
        assert_eq!(
            actions(&e),
            vec![
                (ACTION_DOWN, vec![(200.0, 200.0)]),
                (ACTION_MOVE, vec![(300.0, 200.0)]),
            ]
        );
        let e = step(&mut stick, &mut mix, DOWN, true);
        let a = actions(&e);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].0, ACTION_MOVE);
        let r = 100.0 * std::f32::consts::FRAC_1_SQRT_2;
        assert!(close(a[0].1[0], (200.0 + r, 200.0 + r)), "{a:?}");
        let e = step(&mut stick, &mut mix, RIGHT, false);
        assert_eq!(actions(&e), vec![(ACTION_MOVE, vec![(200.0, 300.0)])]);
        let e = step(&mut stick, &mut mix, DOWN, false);
        assert_eq!(actions(&e), vec![(ACTION_UP, vec![(200.0, 300.0)])]);
    }

    /// While the stick is down, the mouse's left button and a real touch
    /// are further fingers of the same gesture: pointer downs and ups
    /// with the stick's finger kept, and the stick's pointer id does not
    /// change.
    #[test]
    fn mouse_and_touch_join_the_sticks_gesture() {
        let mut mix = TouchMix::default();
        let mut touch = PointerTracker::new(PointerKind::Touch);
        let mut mouse = PointerTracker::new(PointerKind::Mouse);
        let e = touch.process(&[mix.stick_frame(1, Some((50.0, 60.0)))], 0);
        assert_eq!(actions(&e), vec![(ACTION_DOWN, vec![(50.0, 60.0)])]);

        let click = |buttons| PointerFrame {
            time_ns: 2,
            pointers: vec![PointerSample {
                id: 1,
                x: 300.0,
                y: 310.0,
                in_range: true,
                buttons,
                ..Default::default()
            }],
        };
        let (m, t) = mix.mouse_frame(&click(BUTTON_PRIMARY));
        assert!(mix.mouse_down());
        // The mouse tracker sees no button and the mouse out of range.
        assert!(m.pointers.iter().all(|p| p.buttons == 0 && !p.in_range));
        let _ = mouse.process(&[m], 0);
        assert!(!mouse.is_down());
        let e = touch.process(&[t], 0);
        let a = actions(&e);
        assert_eq!(
            a,
            vec![(
                with_index(ACTION_POINTER_DOWN, 1),
                vec![(50.0, 60.0), (300.0, 310.0)]
            )]
        );
        let ids: Vec<i32> = match &e[0] {
            InputEvent::Motion(m) => m.pointers.iter().map(|p| p.id).collect(),
            _ => unreachable!(),
        };
        assert_eq!(ids, vec![0, 1]);

        // A real finger joins.
        let finger = PointerFrame {
            time_ns: 3,
            pointers: vec![PointerSample {
                id: 77,
                x: 10.0,
                y: 20.0,
                in_contact: true,
                in_range: true,
                ..Default::default()
            }],
        };
        let e = touch.process(&[mix.touch_frame(&finger)], 0);
        assert_eq!(actions(&e)[0].0, with_index(ACTION_POINTER_DOWN, 2));

        // The button goes up: that finger lifts, the others stay.
        let (_, t) = mix.mouse_frame(&click(0));
        assert!(!mix.mouse_down());
        let e = touch.process(&[t], 0);
        assert_eq!(actions(&e)[0].0, with_index(ACTION_POINTER_UP, 1));
        // The stick moves: the move has the stick's and the touch's
        // fingers.
        let e = touch.process(&[mix.stick_frame(4, Some((70.0, 60.0)))], 0);
        assert_eq!(
            actions(&e),
            vec![(ACTION_MOVE, vec![(70.0, 60.0), (10.0, 20.0)])]
        );
        // The real finger lifts, then the stick: the last one is UP.
        let mut lifted = finger.clone();
        lifted.pointers[0].in_contact = false;
        let e = touch.process(&[mix.touch_frame(&lifted)], 0);
        assert_eq!(actions(&e)[0].0, with_index(ACTION_POINTER_UP, 1));
        let e = touch.process(&[mix.stick_frame(5, None)], 0);
        assert_eq!(actions(&e), vec![(ACTION_UP, vec![(70.0, 60.0)])]);
    }

    #[test]
    fn a_click_without_the_stick_is_a_finger() {
        let mut mix = TouchMix::default();
        let mut touch = PointerTracker::new(PointerKind::Touch);
        let (_, t) = mix.mouse_frame(&PointerFrame {
            time_ns: 1,
            pointers: vec![PointerSample {
                id: 1,
                x: 5.0,
                y: 6.0,
                in_range: true,
                buttons: BUTTON_PRIMARY,
                ..Default::default()
            }],
        });
        let e = touch.process(&[t], 0);
        match &e[..] {
            [InputEvent::Motion(m)] => {
                assert_eq!(m.action, ACTION_DOWN);
                assert_eq!(m.pointers[0].tool_type, TOOL_TYPE_FINGER);
                assert_eq!(m.source, crate::android::source::TOUCHSCREEN);
            }
            e => panic!("{e:?}"),
        }
        let f = mix.lift_mouse(2).unwrap();
        let e = touch.process(&[f], 0);
        assert_eq!(actions(&e)[0].0, ACTION_UP);
        assert!(mix.lift_mouse(3).is_none());
    }
}
