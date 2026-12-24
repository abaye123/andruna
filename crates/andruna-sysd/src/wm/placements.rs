//! Writes the windows' placements (`window-sizes\<package>[@<n>].txt`,
//! [`super::settings`]) on a thread of its own.
//!
//! A window's events arrive on the thread that reads its app's channel (or
//! on the compositor's). A file write on a busy disk can take many seconds;
//! on that thread it would hold up everything else the app says, answers
//! the system server waits for among them.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use andruna_compositor::config::Placement;

use super::settings::WindowSettings;
use crate::{info, warn};

/// How the placement of a package is written; false: it is not kept.
type Write = Box<dyn FnOnce() -> io::Result<bool> + Send>;

/// A package and which of its windows, 0 the first ([`super::Task::slot`]).
type Window = (String, usize);

#[derive(Default)]
struct State {
    /// The last placement of each window that is not written yet.
    waiting: HashMap<Window, (Placement, Write)>,
    /// The one being written.
    writing: Option<(Window, Placement)>,
    running: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// A placement is written, or the thread ends.
    changed: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The placements on their way to disk. Its thread lives while there are
/// any.
#[derive(Default)]
pub(super) struct Placements(Arc<Shared>);

impl std::fmt::Debug for Placements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Placements").finish_non_exhaustive()
    }
}

impl Placements {
    /// Saves where the user left `package`'s window in `slot`.
    pub fn save(&self, settings: WindowSettings, package: &str, slot: usize, p: Placement) {
        let name = package.to_string();
        let write = Box::new(move || settings.remember_at(&name, slot, &p));
        self.save_with(package, slot, p, write);
    }

    fn save_with(&self, package: &str, slot: usize, p: Placement, write: Write) {
        let mut g = self.0.state();
        g.waiting.insert((package.to_string(), slot), (p, write));
        if g.running {
            return;
        }
        g.running = true;
        drop(g);
        let shared = self.0.clone();
        let spawned = std::thread::Builder::new()
            .name("window-placements".into())
            .spawn(move || run(&shared));
        if let Err(e) = spawned {
            self.0.state().running = false;
            self.0.changed.notify_all();
            warn!("window_placement_failed", package = package, error = e);
        }
    }

    /// The placement of `package`'s window in `slot` that is not on disk yet.
    pub fn unwritten(&self, package: &str, slot: usize) -> Option<Placement> {
        let window = (package.to_string(), slot);
        let g = self.0.state();
        if let Some((p, _)) = g.waiting.get(&window) {
            return Some(*p);
        }
        g.writing
            .as_ref()
            .filter(|(w, _)| *w == window)
            .map(|(_, p)| *p)
    }

    /// Drops the placements of `package` that wait, and returns when none is
    /// being written: their files can be deleted for good.
    pub fn forget(&self, package: &str) {
        let mut g = self.0.state();
        g.waiting.retain(|(p, _), _| p != package);
        while g.writing.as_ref().is_some_and(|((p, _), _)| p == package) {
            g = self.0.changed.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until everything is written; false after `limit`.
    pub fn flush(&self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        let mut g = self.0.state();
        while g.running {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            g = self
                .0
                .changed
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

fn run(shared: &Shared) {
    loop {
        let ((package, slot), p, write) = {
            let mut g = shared.state();
            g.writing = None;
            shared.changed.notify_all();
            let next = g.waiting.keys().next().cloned();
            let Some((window, (p, write))) = next.and_then(|k| g.waiting.remove_entry(&k)) else {
                g.running = false;
                return;
            };
            g.writing = Some((window.clone(), p));
            (window, p, write)
        };
        match write() {
            Ok(true) => info!(
                "window_placement_saved",
                package = package,
                window = slot + 1,
                left = p.left,
                top = p.top,
                width_dip = p.width_dip,
                height_dip = p.height_dip
            ),
            Ok(false) => {}
            Err(e) => warn!("window_placement_failed", package = package, error = e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const STEP: Duration = Duration::from_secs(10);

    fn at(left: i32) -> Placement {
        Placement {
            left,
            top: 0,
            width_dip: 400,
            height_dip: 800,
        }
    }

    /// A write that takes long holds up nobody, only the last placement
    /// of those that wait is written, and a window opened meanwhile gets it.
    #[test]
    fn a_slow_disk_holds_up_nobody() {
        let p = Placements::default();
        let (started, has_started) = mpsc::channel();
        let (go_on, may_go_on) = mpsc::channel::<()>();
        let written = Arc::new(Mutex::new(Vec::new()));
        let log = written.clone();
        p.save_with(
            "org.a",
            0,
            at(1),
            Box::new(move || {
                started.send(()).unwrap();
                may_go_on.recv_timeout(STEP).unwrap();
                log.lock().unwrap().push(1);
                Ok(true)
            }),
        );
        has_started.recv_timeout(STEP).unwrap();
        assert_eq!(p.unwritten("org.a", 0), Some(at(1)));
        for left in 2..=5 {
            let log = written.clone();
            p.save_with(
                "org.a",
                0,
                at(left),
                Box::new(move || {
                    log.lock().unwrap().push(left);
                    Ok(true)
                }),
            );
        }
        assert_eq!(p.unwritten("org.a", 0), Some(at(5)));
        assert_eq!(p.unwritten("org.b", 0), None);
        assert!(!p.flush(Duration::from_millis(20)));
        go_on.send(()).unwrap();
        assert!(p.flush(STEP));
        assert_eq!(*written.lock().unwrap(), [1, 5]);
        assert_eq!(p.unwritten("org.a", 0), None);
    }

    /// After `forget` nothing of the package is written any more: what
    /// waited is dropped, and the write under way has ended.
    #[test]
    fn a_forgotten_package_is_not_written_again() {
        let p = Arc::new(Placements::default());
        let (started, has_started) = mpsc::channel();
        let (go_on, may_go_on) = mpsc::channel::<()>();
        let written = Arc::new(Mutex::new(Vec::new()));
        let log = written.clone();
        p.save_with(
            "org.a",
            0,
            at(1),
            Box::new(move || {
                started.send(()).unwrap();
                may_go_on.recv_timeout(STEP).unwrap();
                log.lock().unwrap().push("org.a 1");
                Ok(true)
            }),
        );
        has_started.recv_timeout(STEP).unwrap();
        for (package, what) in [("org.a", "org.a 2"), ("org.b", "org.b")] {
            let log = written.clone();
            p.save_with(
                package,
                0,
                at(2),
                Box::new(move || {
                    log.lock().unwrap().push(what);
                    Ok(true)
                }),
            );
        }
        let (forgot, has_forgotten) = mpsc::channel();
        let (me, log) = (p.clone(), written.clone());
        let t = std::thread::spawn(move || {
            me.forget("org.a");
            forgot
                .send(log.lock().unwrap().contains(&"org.a 1"))
                .unwrap();
        });
        // Not while the first one is being written.
        assert!(
            has_forgotten
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );
        go_on.send(()).unwrap();
        assert!(has_forgotten.recv_timeout(STEP).unwrap());
        t.join().unwrap();
        assert!(p.flush(STEP));
        assert_eq!(*written.lock().unwrap(), ["org.a 1", "org.b"]);
    }
}
