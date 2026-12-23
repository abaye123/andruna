//! A drag the window's app started (`View.startDragAndDrop`, ADR 0262).
//!
//! From the start on, the gesture that drags is no longer the app's: the
//! app got its `ACTION_CANCEL`, and each further event of that gesture
//! moves the drag instead ([`AppDrag::motion`]), as with Android's window
//! manager, which moves the touch to an input channel of its own. Gestures
//! of the other pointer devices go to the app as before.
//!
//! What the drag does is reported ([`DragMotion`]) in whole pixels of the
//! app's window. A pointer reports more often than views need to hear of
//! it, and the report crosses three processes: moves go out at most every
//! [`MOVE_INTERVAL_NS`], the latest place always ([`AppDrag::late`]).
//!
//! The drag shows the picture the app drew for it, its shadow, with a
//! point of it at the pointer ([`AppDrag::shadow_at`]). It stays where the
//! drop was until the drag is ended ([`AppDrag::end`]): the view under it
//! says first whether it takes what was dropped.

use crate::android::motion;
use crate::input::MotionEvent;

/// The shortest time between two reported moves.
pub const MOVE_INTERVAL_NS: i64 = 8_000_000;

/// What the pointer that drags did. Positions are in the app's pixels from
/// its window's corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragMotion {
    Move {
        x: i32,
        y: i32,
    },
    /// It left the app's window; a move says that it is back.
    Leave,
    /// It let go over the app's window.
    Drop {
        x: i32,
        y: i32,
    },
    /// It let go outside, or Windows took the pointer away: no drop.
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The gesture moves the drag.
    Dragging,
    /// The rest of the gesture is nobody's: the drag ended before the
    /// pointer let go, or the finger that dragged lifted before others.
    Swallowed,
    /// The gesture is over; the next one is the app's.
    Over,
}

/// A drag of the window's app.
#[derive(Debug)]
pub struct AppDrag {
    /// The pointer that drags.
    device: i32,
    pointer: i32,
    /// The shadow's pixel at the pointer.
    hot: (i32, i32),
    /// The app window's size.
    size: (f32, f32),
    phase: Phase,
    /// The drag was ended ([`AppDrag::end`]).
    ended: bool,
    /// Where the pointer is.
    at: (i32, i32),
    /// The place reported last, `None` outside the window, and when.
    told: Option<(i32, i32)>,
    told_ns: i64,
}

/// The place of the pointer `id` in `m`.
fn place(m: &MotionEvent, id: i32) -> Option<(i32, i32)> {
    let i = m.pointers.iter().position(|p| p.id == id)?;
    let p = m.current().get(i)?;
    Some((p.x().floor() as i32, p.y().floor() as i32))
}

impl AppDrag {
    /// Starts a drag by `pointer` of the gesture `held` (its cancellation,
    /// which the app gets), in an app window of `size`. `None` when that
    /// pointer is not down.
    pub fn new(
        held: &MotionEvent,
        pointer: i32,
        hot: (i32, i32),
        size: (f32, f32),
    ) -> Option<Self> {
        let at = place(held, pointer)?;
        let mut d = Self {
            device: held.device_id,
            pointer,
            hot,
            size,
            phase: Phase::Dragging,
            ended: false,
            at,
            told: None,
            told_ns: held.event_time_ns(),
        };
        d.told = d.inside().then_some(at);
        Some(d)
    }

    /// Where the pointer is.
    pub fn at(&self) -> (i32, i32) {
        self.at
    }

    /// Where the shadow's corner goes.
    pub fn shadow_at(&self) -> (i32, i32) {
        (
            self.at.0.saturating_sub(self.hot.0),
            self.at.1.saturating_sub(self.hot.1),
        )
    }

    fn inside(&self) -> bool {
        let (x, y) = (self.at.0 as f32, self.at.1 as f32);
        x >= 0.0 && y >= 0.0 && x < self.size.0 && y < self.size.1
    }

    /// The app window has a new size.
    pub fn resized(&mut self, size: (f32, f32)) {
        self.size = size;
    }

    /// A pointer event of the window: `None` when it is not the drag's and
    /// goes to the app; else what to report, if anything.
    pub fn motion(&mut self, m: &MotionEvent) -> Option<Option<DragMotion>> {
        if m.device_id != self.device || self.phase == Phase::Over {
            return None;
        }
        let action = m.action_masked();
        if self.phase == Phase::Swallowed {
            if matches!(action, motion::ACTION_UP | motion::ACTION_CANCEL) {
                self.phase = Phase::Over;
            }
            return Some(None);
        }
        let mine = m
            .pointers
            .get(m.action_index())
            .is_some_and(|p| p.id == self.pointer);
        if let Some(at) = place(m, self.pointer) {
            self.at = at;
        }
        Some(match action {
            motion::ACTION_MOVE => {
                let now = m.event_time_ns();
                if self.inside() && self.told.is_some() && now - self.told_ns < MOVE_INTERVAL_NS {
                    // Said later, unless it is where it was.
                    None
                } else {
                    self.late(now)
                }
            }
            motion::ACTION_CANCEL => {
                self.phase = Phase::Over;
                Some(DragMotion::Cancel)
            }
            motion::ACTION_UP => Some(self.let_go()),
            // The finger that drags lifts, others stay down.
            motion::ACTION_POINTER_UP if mine => {
                let step = self.let_go();
                self.phase = Phase::Swallowed;
                Some(step)
            }
            _ => None,
        })
    }

    fn let_go(&mut self) -> DragMotion {
        self.phase = Phase::Over;
        let (x, y) = self.at;
        if self.inside() {
            DragMotion::Drop { x, y }
        } else {
            DragMotion::Cancel
        }
    }

    /// Whether a move waits to be reported.
    pub fn waits(&self) -> bool {
        self.phase == Phase::Dragging && self.told != self.inside().then_some(self.at)
    }

    /// The move that waits, at `now`.
    pub fn late(&mut self, now: i64) -> Option<DragMotion> {
        if !self.waits() {
            return None;
        }
        self.told = self.inside().then_some(self.at);
        self.told_ns = now;
        Some(match self.told {
            Some((x, y)) => DragMotion::Move { x, y },
            None => DragMotion::Leave,
        })
    }

    /// The drag ended: its shadow goes, and what is left of its gesture
    /// stays away from the app.
    pub fn end(&mut self) {
        self.ended = true;
        if self.phase == Phase::Dragging {
            self.phase = Phase::Swallowed;
        }
    }

    /// Whether the drag ended and its gesture too: nothing of it is left.
    pub fn done(&self) -> bool {
        self.ended && self.phase == Phase::Over
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::android::motion::{BUTTON_PRIMARY, BUTTON_SECONDARY};
    use crate::input::InputEvent;
    use crate::input::pointer::{PointerFrame, PointerKind, PointerSample, PointerTracker};

    const MS: i64 = 1_000_000;

    /// A device of the window and the drag its gesture became.
    struct Hand {
        t: PointerTracker,
        drag: AppDrag,
        now: i64,
    }

    fn contact(id: u32, x: f32, y: f32) -> PointerSample {
        PointerSample {
            id,
            x,
            y,
            in_contact: true,
            in_range: true,
            ..Default::default()
        }
    }

    impl Hand {
        /// A finger down at 100, 200 drags a picture by its pixel 10, 20
        /// in a window of 400 x 800.
        fn start() -> Self {
            Self::with(PointerKind::Touch, vec![contact(1, 100.5, 200.9)])
        }

        fn with(kind: PointerKind, down: Vec<PointerSample>) -> Self {
            let mut t = PointerTracker::new(kind);
            t.process(
                &[PointerFrame {
                    time_ns: 0,
                    pointers: down,
                }],
                0,
            );
            let held = t.held(MS, 0).unwrap();
            assert_eq!(held.action, motion::ACTION_CANCEL);
            let drag = AppDrag::new(&held, 0, (10, 20), (400.0, 800.0)).unwrap();
            assert!(AppDrag::new(&held, 5, (0, 0), (400.0, 800.0)).is_none());
            Self { t, drag, now: MS }
        }

        /// What `ms` later the device's contacts make the drag say; the
        /// events that go to the app in `.1`.
        fn after(&mut self, ms: i64, p: Vec<PointerSample>) -> (Vec<DragMotion>, Vec<i32>) {
            self.now += ms * MS;
            let events = self.t.process(
                &[PointerFrame {
                    time_ns: self.now,
                    pointers: p,
                }],
                0,
            );
            let (mut said, mut app) = (Vec::new(), Vec::new());
            for e in events {
                let InputEvent::Motion(m) = e else { continue };
                match self.drag.motion(&m) {
                    Some(step) => said.extend(step),
                    None => app.push(m.action_masked()),
                }
            }
            (said, app)
        }
    }

    use DragMotion::{Cancel, Drop, Leave, Move};

    #[test]
    fn the_gesture_moves_the_drag_and_drops_it() {
        let mut h = Hand::start();
        assert_eq!(h.drag.at(), (100, 200));
        assert_eq!(h.drag.shadow_at(), (90, 180));
        assert!(!h.drag.waits());
        assert_eq!(
            h.after(10, vec![contact(1, 150.0, 260.0)]),
            (vec![Move { x: 150, y: 260 }], vec![])
        );
        assert_eq!(h.drag.shadow_at(), (140, 240));
        assert_eq!(h.after(10, vec![]), (vec![Drop { x: 150, y: 260 }], vec![]));
        // The next gesture is the app's; the shadow waits for the end.
        assert!(!h.drag.done());
        assert_eq!(
            h.after(10, vec![contact(2, 5.0, 5.0)]),
            (vec![], vec![motion::ACTION_DOWN])
        );
        h.drag.end();
        assert!(h.drag.done());
    }

    #[test]
    fn moves_are_told_at_most_every_interval_and_the_last_one_always() {
        let mut h = Hand::start();
        assert_eq!(h.after(2, vec![contact(1, 101.0, 201.0)]).0, []);
        assert!(h.drag.waits());
        // The shadow does not wait.
        assert_eq!(h.drag.shadow_at(), (91, 181));
        assert_eq!(h.after(2, vec![contact(1, 102.0, 202.0)]).0, []);
        let now = h.now + 5 * MS;
        assert_eq!(h.drag.late(now), Some(Move { x: 102, y: 202 }));
        assert!(!h.drag.waits());
        assert_eq!(h.drag.late(now + 20 * MS), None);
        // Within one pixel nothing moved.
        assert_eq!(h.after(20, vec![contact(1, 102.4, 202.4)]).0, []);
        assert!(!h.drag.waits());
        assert_eq!(
            h.after(1, vec![contact(1, 110.0, 210.0)]).0,
            [Move { x: 110, y: 210 }]
        );
        // A drop says where it is by itself.
        assert_eq!(h.after(1, vec![contact(1, 111.0, 211.0)]).0, []);
        assert_eq!(h.after(1, vec![]).0, [Drop { x: 111, y: 211 }]);
        assert!(!h.drag.waits());
    }

    #[test]
    fn outside_the_window_there_is_no_drop() {
        let mut h = Hand::start();
        // Leaving is told at once.
        assert_eq!(h.after(1, vec![contact(1, -1.0, 200.0)]).0, [Leave]);
        assert_eq!(h.after(20, vec![contact(1, -50.0, 200.0)]).0, []);
        assert_eq!(
            h.after(1, vec![contact(1, 0.0, 200.0)]).0,
            [Move { x: 0, y: 200 }]
        );
        assert_eq!(h.after(20, vec![contact(1, 400.0, 200.0)]).0, [Leave]);
        assert_eq!(h.after(1, vec![]).0, [Cancel]);
        h.drag.end();
        assert!(h.drag.done());
    }

    #[test]
    fn windows_takes_the_pointer_away() {
        let mut h = Hand::start();
        let mut c = contact(1, 100.0, 200.0);
        c.canceled = true;
        assert_eq!(h.after(1, vec![c]).0, [Cancel]);
    }

    #[test]
    fn after_the_app_cancels_the_rest_of_the_gesture_is_nobodys() {
        let mut h = Hand::start();
        h.drag.end();
        assert!(!h.drag.done());
        assert_eq!(
            h.after(20, vec![contact(1, 150.0, 260.0)]),
            (vec![], vec![])
        );
        assert_eq!(h.drag.late(h.now), None);
        assert_eq!(h.after(20, vec![]), (vec![], vec![]));
        assert!(h.drag.done());
    }

    #[test]
    fn a_second_finger_neither_moves_nor_drops() {
        let mut h = Hand::start();
        let other = contact(2, 300.0, 300.0);
        assert_eq!(h.after(20, vec![contact(1, 100.0, 200.0), other]).0, []);
        let mut far = other;
        far.x = 350.0;
        assert_eq!(h.after(20, vec![contact(1, 100.0, 200.0), far]).0, []);
        // The one that drags lifts: that is the drop.
        assert_eq!(
            h.after(20, vec![far]),
            (vec![Drop { x: 100, y: 200 }], vec![])
        );
        h.drag.end();
        assert!(!h.drag.done());
        assert_eq!(h.after(20, vec![]), (vec![], vec![]));
        assert!(h.drag.done());
    }

    #[test]
    fn the_mouse_drags_with_the_button_that_is_down() {
        let mouse = |x: f32, buttons: i32| PointerSample {
            id: 1,
            x,
            y: 50.0,
            in_range: true,
            buttons,
            ..Default::default()
        };
        let mut h = Hand::with(PointerKind::Mouse, vec![mouse(20.0, BUTTON_PRIMARY)]);
        assert_eq!(
            h.after(20, vec![mouse(30.0, BUTTON_PRIMARY)]).0,
            [Move { x: 30, y: 50 }]
        );
        // Another button on the way is not the app's either.
        assert_eq!(
            h.after(20, vec![mouse(30.0, BUTTON_PRIMARY | BUTTON_SECONDARY)]),
            (vec![], vec![])
        );
        assert_eq!(h.after(20, vec![mouse(30.0, BUTTON_PRIMARY)]).0, []);
        let (said, app) = h.after(20, vec![mouse(30.0, 0)]);
        assert_eq!(said, [Drop { x: 30, y: 50 }]);
        // The mouse hovers over the app again.
        assert_eq!(app, [motion::ACTION_HOVER_ENTER]);
    }

    #[test]
    fn other_devices_stay_the_apps() {
        let mut h = Hand::start();
        let mut mouse = PointerTracker::new(PointerKind::Mouse);
        let e = mouse.process(
            &[PointerFrame {
                time_ns: 0,
                pointers: vec![PointerSample {
                    id: 9,
                    x: 1.0,
                    y: 1.0,
                    in_range: true,
                    ..Default::default()
                }],
            }],
            0,
        );
        let InputEvent::Motion(m) = &e[0] else {
            panic!("{e:?}")
        };
        assert_eq!(h.drag.motion(m), None);
    }
}
