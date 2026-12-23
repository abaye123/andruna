//! Autofocus of the PC's cameras (ADR 0253).
//!
//! Windows' camera control moves the lens by itself (auto) or holds it at
//! a position (manual), and tells where it is. It has no "focus now" and
//! no "in focus". A [`Focuser`] makes Android's scan of it: the lens is set
//! to focus by itself, and once it has stood still for a moment it is held
//! there. It runs on the thread that reads the frames, a step a frame, and
//! every frame carries the state ([`state_word`]).

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What an app asks of the lens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Focus by itself, all the time.
    Run,
    /// Focus once and hold the lens there.
    Scan,
}

impl Op {
    pub fn code(self) -> u32 {
        match self {
            Op::Run => 0,
            Op::Scan => 1,
        }
    }

    pub fn from_code(c: u32) -> Option<Op> {
        match c {
            0 => Some(Op::Run),
            1 => Some(Op::Scan),
            _ => None,
        }
    }
}

/// How a request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Nothing was asked, or the lens focuses by itself.
    Free = 0,
    Scanning = 1,
    /// Held where it came to rest.
    Focused = 2,
    /// It did not come to rest, or could not be moved.
    NotFocused = 3,
}

/// The state of a request as a frame carries it: the request's number
/// (from 1, the low 8 bits) and its [`State`], so an app does not take an
/// earlier request's end for its own.
pub fn state_word(number: u8, state: State) -> u16 {
    u16::from(number) << 8 | state as u16
}

/// A camera's focus motor.
pub trait Lens {
    /// Focuses by itself from now on; false when the camera refuses.
    fn run(&self) -> bool;
    /// Where the lens is; `None` when the camera does not tell.
    fn position(&self) -> Option<i32>;
    /// Holds the lens at `position`.
    fn hold(&self, position: i32) -> bool;
}

/// The last request for a capture that its thread has not seen yet.
#[derive(Default)]
pub struct Requests(Mutex<Option<(Op, u8)>>);

impl Requests {
    pub fn ask(&self, op: Op, number: u8) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((op, number));
    }

    pub fn take(&self) -> Option<(Op, u8)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// A lens needs this long to begin to move.
const BEGIN: Duration = Duration::from_millis(400);
/// It stands still after this long at one position.
const STILL: Duration = Duration::from_millis(300);
/// The scan ends here for a lens that does not tell where it is...
const BLIND: Duration = Duration::from_millis(1200);
/// ... and here for one that keeps moving.
const LONGEST: Duration = Duration::from_millis(3000);

struct Scan {
    began: Instant,
    position: Option<i32>,
    moved: Instant,
}

/// Carries out the requests for one capture.
#[derive(Default)]
pub struct Focuser {
    number: u8,
    state: Option<State>,
    scan: Option<Scan>,
}

impl Focuser {
    /// One step at `now`, with the request that came since the last;
    /// returns the state for the frame.
    pub fn step(&mut self, lens: Option<&dyn Lens>, asked: Option<(Op, u8)>, now: Instant) -> u16 {
        if let Some((op, number)) = asked {
            self.number = number;
            self.scan = None;
            let moves = lens.is_some_and(|l| l.run());
            self.state = Some(match op {
                Op::Run => State::Free,
                Op::Scan if moves => {
                    self.scan = Some(Scan {
                        began: now,
                        position: None,
                        moved: now,
                    });
                    State::Scanning
                }
                Op::Scan => State::NotFocused,
            });
        } else if let (Some(scan), Some(lens)) = (&mut self.scan, lens) {
            let position = lens.position();
            if position != scan.position {
                scan.position = position;
                scan.moved = now;
            }
            let took = now.duration_since(scan.began);
            let end = match position {
                Some(_) if took >= BEGIN && now.duration_since(scan.moved) >= STILL => {
                    Some(State::Focused)
                }
                Some(_) if took >= LONGEST => Some(State::NotFocused),
                // Nothing tells whether it is in focus: it had its time.
                None if took >= BLIND => Some(State::Focused),
                _ => None,
            };
            if let Some(end) = end {
                if let Some(p) = position {
                    lens.hold(p);
                }
                self.state = Some(end);
                self.scan = None;
            }
        }
        self.state.map_or(0, |s| state_word(self.number, s))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    struct Fake {
        at: Cell<Option<i32>>,
        works: bool,
        did: RefCell<Vec<String>>,
    }

    impl Fake {
        fn new(at: Option<i32>) -> Self {
            Self {
                at: Cell::new(at),
                works: true,
                did: RefCell::default(),
            }
        }
    }

    impl Lens for Fake {
        fn run(&self) -> bool {
            self.did.borrow_mut().push("run".into());
            self.works
        }
        fn position(&self) -> Option<i32> {
            self.at.get()
        }
        fn hold(&self, p: i32) -> bool {
            self.did.borrow_mut().push(format!("hold {p}"));
            true
        }
    }

    /// Steps every 50 ms; the lens is at `path[i]` then (its last from
    /// there on). Returns the state that ended the scan, and when.
    fn scan(lens: &Fake, path: &[i32]) -> (u16, u64) {
        let t0 = Instant::now();
        let mut f = Focuser::default();
        assert_eq!(f.step(Some(lens), None, t0), 0);
        let mut s = f.step(Some(lens), Some((Op::Scan, 7)), t0);
        assert_eq!(s, state_word(7, State::Scanning));
        for i in 0..200u64 {
            if let Some(p) = path.get(i as usize).or(path.last()) {
                lens.at.set(Some(*p));
            }
            s = f.step(Some(lens), None, t0 + Duration::from_millis(50 * (i + 1)));
            if s != state_word(7, State::Scanning) {
                // It stays so.
                let later = t0 + Duration::from_secs(60);
                assert_eq!(f.step(Some(lens), None, later), s);
                return (s, 50 * (i + 1));
            }
        }
        panic!("the scan does not end");
    }

    #[test]
    fn a_lens_that_comes_to_rest_is_held_there() {
        let lens = Fake::new(Some(0));
        let path: Vec<i32> = (0..=20).map(|i| i * 5).collect();
        let (s, ms) = scan(&lens, &path);
        assert_eq!(s, state_word(7, State::Focused));
        assert_eq!(ms, 1050 + 300);
        assert_eq!(*lens.did.borrow(), ["run", "hold 100"]);
        // Already in focus: only the time a lens needs to begin.
        assert_eq!(scan(&Fake::new(Some(3)), &[3]).1, 400);
    }

    #[test]
    fn a_lens_that_keeps_moving_is_not_in_focus() {
        let lens = Fake::new(Some(0));
        let path: Vec<i32> = (0..200).map(|i| i % 2).collect();
        let (s, ms) = scan(&lens, &path);
        assert_eq!((s, ms), (state_word(7, State::NotFocused), 3000));
    }

    #[test]
    fn a_lens_that_does_not_tell_gets_its_time() {
        let lens = Fake::new(None);
        let (s, ms) = scan(&lens, &[]);
        assert_eq!((s, ms), (state_word(7, State::Focused), 1200));
        assert_eq!(*lens.did.borrow(), ["run"]);
    }

    #[test]
    fn requests_replace_each_other() {
        let now = Instant::now();
        let lens = Fake::new(Some(0));
        let mut f = Focuser::default();
        f.step(Some(&lens), Some((Op::Scan, 1)), now);
        let s = f.step(Some(&lens), Some((Op::Run, 2)), now);
        assert_eq!(s, state_word(2, State::Free));
        let s = f.step(Some(&lens), None, now + Duration::from_secs(9));
        assert_eq!(s, state_word(2, State::Free));
        assert_eq!(*lens.did.borrow(), ["run", "run"]);
        // Without a motor, or with one that refuses.
        let refused = state_word(3, State::NotFocused);
        assert_eq!(f.step(None, Some((Op::Scan, 3)), now), refused);
        let broken = Fake {
            works: false,
            ..Fake::new(Some(0))
        };
        assert_eq!(f.step(Some(&broken), Some((Op::Scan, 3)), now), refused);
        let r = Requests::default();
        r.ask(Op::Scan, 1);
        r.ask(Op::Run, 2);
        assert_eq!(r.take(), Some((Op::Run, 2)));
        assert_eq!(r.take(), None);
    }
}
