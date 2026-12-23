//! What a running app may use of the camera, the microphone and the location
//! (ADR 0248): on Android the permissions for them hold while the app is in
//! use. The system server decides that from the app's activities, its
//! foreground services and who is bound to it, and says so in
//! `while-in-use` lines; sysd, which captures and locates for apps, applies
//! it. Until a line says so, a process may use none of them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::processes::{ProcessKey, Run};

/// How long a use waits for the line that allows it: an app may open the
/// camera as soon as its activity comes up, and the line follows apart.
pub const SETTLE: Duration = Duration::from_secs(2);

/// What a process may use now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Uses {
    pub location: bool,
    pub camera: bool,
    pub microphone: bool,
}

impl Uses {
    pub const ALL: Uses = Uses {
        location: true,
        camera: true,
        microphone: true,
    };

    /// The words of a `while-in-use` line: `location`, `camera` and
    /// `microphone`, joined by commas, or `-`. `None` for anything else.
    pub fn parse(words: &str) -> Option<Uses> {
        let mut u = Uses::default();
        if words == "-" {
            return Some(u);
        }
        for w in words.split(',') {
            let at = match w {
                "location" => &mut u.location,
                "camera" => &mut u.camera,
                "microphone" => &mut u.microphone,
                _ => return None,
            };
            if std::mem::replace(at, true) {
                return None;
            }
        }
        Some(u)
    }
}

/// [`Uses`] of one process, as it changes.
#[derive(Debug)]
pub struct InUse {
    uses: Mutex<Uses>,
    changed: Condvar,
    camera_blocked: Arc<AtomicBool>,
    microphone_blocked: Arc<AtomicBool>,
}

impl InUse {
    /// `ALL` for a process the system server does not know (one without the
    /// framework: Andruna's own tools and tests); else nothing at first.
    pub fn new(uses: Uses) -> InUse {
        InUse {
            uses: Mutex::new(uses),
            changed: Condvar::new(),
            camera_blocked: Arc::new(AtomicBool::new(!uses.camera)),
            microphone_blocked: Arc::new(AtomicBool::new(!uses.microphone)),
        }
    }

    pub fn set(&self, uses: Uses) {
        let mut u = self.uses.lock().unwrap_or_else(|e| e.into_inner());
        *u = uses;
        self.camera_blocked.store(!uses.camera, Ordering::SeqCst);
        self.microphone_blocked
            .store(!uses.microphone, Ordering::SeqCst);
        drop(u);
        self.changed.notify_all();
    }

    pub fn get(&self) -> Uses {
        *self.uses.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `what` is allowed now or within `timeout`.
    pub fn wait(&self, what: impl Fn(&Uses) -> bool, timeout: Duration) -> bool {
        let u = self.uses.lock().unwrap_or_else(|e| e.into_inner());
        let (u, _) = self
            .changed
            .wait_timeout_while(u, timeout, |u| !what(u))
            .unwrap_or_else(|e| e.into_inner());
        what(&u)
    }

    /// `true` while the process may not use a camera.
    pub fn camera_blocked(&self) -> Arc<AtomicBool> {
        self.camera_blocked.clone()
    }

    /// `true` while the process may not hear the microphone.
    pub fn microphone_blocked(&self) -> Arc<AtomicBool> {
        self.microphone_blocked.clone()
    }
}

/// Whether one of `processes` may use `what` now or within `timeout`.
pub fn wait_any(processes: Vec<&InUse>, what: impl Fn(&Uses) -> bool, timeout: Duration) -> bool {
    /// How long one is watched before the others are looked at again.
    const TURN: Duration = Duration::from_millis(20);
    let until = std::time::Instant::now() + timeout;
    loop {
        if processes.iter().any(|p| what(&p.get())) {
            return true;
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        match processes.as_slice() {
            [] => return false,
            [one] => return one.wait(what, left),
            _ if left.is_zero() => return false,
            [first, ..] => first.wait(&what, left.min(TURN)),
        };
    }
}

/// What was said of processes that are starting: the system server knows a
/// process as soon as it runs, sysd's list of them only once its start is
/// finished. Kept for one between [`Early::begin`] and [`Early::end`]
/// only, so nothing is left for a later process with the same id.
#[derive(Debug, Default)]
pub struct Early {
    starting: Mutex<HashMap<ProcessKey, Option<(u32, Uses)>>>,
}

impl Early {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ProcessKey, Option<(u32, Uses)>>> {
        self.starting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A run of the process `key` is about to be made.
    pub fn begin(&self, key: &ProcessKey) {
        self.lock().insert(key.clone(), None);
    }

    /// `run`, which is not in the list, may use `uses`; the last word
    /// counts.
    pub fn said(&self, run: &Run, uses: Uses) {
        if let Some(e) = self.lock().get_mut(&run.key) {
            *e = Some((run.pid, uses));
        }
    }

    /// The start is finished: what was said of its run `pid`.
    pub fn end(&self, key: &ProcessKey, pid: u32) -> Option<Uses> {
        let (p, uses) = self.lock().remove(key)??;
        (p == pid).then_some(uses)
    }

    /// The system server ended: what it said holds no more.
    pub fn unsay(&self) {
        self.lock().values_mut().for_each(|e| *e = None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_are_read_strictly() {
        assert_eq!(Uses::parse("-"), Some(Uses::default()));
        assert_eq!(Uses::parse("location,camera,microphone"), Some(Uses::ALL));
        let microphone = Uses {
            microphone: true,
            ..Uses::default()
        };
        assert_eq!(Uses::parse("microphone"), Some(microphone));
        for bad in ["", "all", "camera,", "camera,camera", "-,camera", "Camera"] {
            assert_eq!(Uses::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn what_is_said_before_the_start_is_finished_is_kept() {
        let microphone = Uses::parse("microphone").unwrap();
        let e = Early::default();
        // Another process of the first app: its lines are its own.
        let own = &ProcessKey::new("a.b", "a.b");
        let (side, other) = (
            &ProcessKey::new("a.b", "a.b:side"),
            &ProcessKey::new("c.d", "c.d"),
        );
        let run = |key: &ProcessKey, pid| Run {
            key: key.clone(),
            pid,
        };
        // Nothing starts: a line of a process that is gone.
        e.said(&run(own, 7), Uses::ALL);
        e.begin(own);
        e.begin(other);
        assert_eq!(e.end(own, 7), None);
        // The last word, and only of that process and app.
        e.begin(own);
        e.said(&run(own, 8), Uses::ALL);
        e.said(&run(own, 8), microphone);
        e.begin(side);
        assert_eq!(e.end(side, 8), None);
        assert_eq!(e.end(other, 8), None);
        assert_eq!(e.end(own, 8), Some(microphone));
        assert_eq!(e.end(own, 8), None);
        e.begin(own);
        e.said(&run(own, 9), Uses::ALL);
        assert_eq!(e.end(own, 10), None);
        e.begin(own);
        e.said(&run(own, 11), Uses::ALL);
        e.unsay();
        assert_eq!(e.end(own, 11), None);
    }

    #[test]
    fn one_process_in_use_is_enough() {
        let idle = || InUse::new(Uses::default());
        let (a, b) = (idle(), Arc::new(idle()));
        let short = Duration::from_millis(30);
        assert!(!wait_any(vec![], |u| u.location, short));
        assert!(!wait_any(vec![&a], |u| u.location, short));
        assert!(!wait_any(vec![&a, &b], |u| u.location, short));
        let later = b.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(short);
            later.set(Uses::ALL);
        });
        assert!(wait_any(vec![&a, &b], |u| u.location, SETTLE * 10));
        t.join().unwrap();
    }

    #[test]
    fn nothing_is_allowed_until_it_is_said() {
        let u = Arc::new(InUse::new(Uses::default()));
        let (camera, microphone) = (u.camera_blocked(), u.microphone_blocked());
        assert!(camera.load(Ordering::SeqCst) && microphone.load(Ordering::SeqCst));
        assert!(!u.wait(|u| u.camera, Duration::from_millis(20)));
        // Said while a use waits for it.
        let u2 = u.clone();
        let t = std::thread::spawn(move || u2.wait(|u| u.camera, Duration::from_secs(30)));
        u.set(Uses::ALL);
        assert!(t.join().unwrap());
        assert!(!camera.load(Ordering::SeqCst) && !microphone.load(Ordering::SeqCst));
        // One of them goes.
        u.set(Uses::parse("microphone").unwrap());
        assert!(camera.load(Ordering::SeqCst) && !microphone.load(Ordering::SeqCst));
        assert!(!u.wait(|u| u.camera, Duration::ZERO));
        assert!(u.get().microphone);
        // A process without the system server is not limited.
        assert!(
            !InUse::new(Uses::ALL)
                .camera_blocked()
                .load(Ordering::SeqCst)
        );
    }
}
