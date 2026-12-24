//! The several task windows of a process and of a package (ADR 0270): which
//! one is meant, where a further one opens, what is left when one goes, and
//! the title and icon its task gives it.

use std::time::Instant;

use andruna_compositor::chrome::{LOCATION_GRACE, LocationUse};
use andruna_compositor::compositor::WindowId;
use andruna_compositor::config::Placement;
use andruna_ipc::window::ToApp;

use super::{State, Task, TaskSpec, WindowManager};
use crate::task_windows::{FIRST_WINDOW, MAX_FURTHER_WINDOWS, WindowRun, icon_of_png, title};
use crate::warn;

/// How far a further window opens from the one the user is in, in pixels to
/// the right and down.
const CASCADE: i32 = 40;

/// Where a further window without a place of its own opens: the size of the
/// window at `p`, and not over all of it.
pub(super) fn beside(p: Placement) -> Placement {
    Placement {
        left: p.left.saturating_add(CASCADE),
        top: p.top.saturating_add(CASCADE),
        ..p
    }
}

/// What is left of a process's windows when one goes
/// ([`WindowManager::give_up`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GivenUp {
    /// The Windows windows it was: none when it is gone already.
    pub windows: Vec<WindowId>,
    /// Another window of the process stays.
    pub others: bool,
    /// Another one is being closed by the user.
    pub others_closing: bool,
}

impl GivenUp {
    /// It was the process's last window: none stays, and none is being closed,
    /// whose end would come after this one's.
    pub fn last(&self) -> bool {
        !self.others && !self.others_closing
    }
}

impl WindowManager {
    /// The task window `run`, or the one that is open for a run of its
    /// process still starting: it can be that one.
    pub fn window_of_run(&self, run: &WindowRun) -> Option<WindowId> {
        let g = self.state();
        let mut mine = g
            .tasks
            .iter()
            .filter(|(_, t)| t.process == run.key && t.number == run.number);
        mine.clone()
            .find(|(_, t)| t.pid == Some(run.pid))
            .or_else(|| mine.find(|(_, t)| t.pid.is_none()))
            .map(|(w, _)| *w)
    }

    /// The slot a window of `spec` takes ([`Task::slot`]): a further one's
    /// was chosen when it was reserved.
    pub(super) fn slot_for(&self, spec: &TaskSpec) -> usize {
        let Some((pid, number)) = spec.further else {
            return 0;
        };
        let window = crate::task_windows::WindowKey {
            key: spec.key(),
            number,
        };
        let g = self.state();
        let slot = g.reserved.get(&super::window_run(window, Some(pid)));
        slot.copied().unwrap_or(1)
    }

    /// How many further windows all apps have or wait for.
    pub fn further_windows(&self) -> usize {
        let g = self.state();
        g.tasks.values().filter(|t| t.number > FIRST_WINDOW).count() + g.reserved.len()
    }

    /// The system server wants the further window `window`. It counts among
    /// its process's from now on, in the order of the lines, and
    /// [`WindowManager::open_task`] opens it if [`WindowManager::give_up`]
    /// was not told of it before. Why it does not open, in one word.
    pub fn reserve(&self, window: &WindowRun) -> Result<(), &'static str> {
        if self.further_windows() >= MAX_FURTHER_WINDOWS {
            return Err("too-many");
        }
        let mut g = self.state();
        let there = g.tasks.values().any(|t| {
            t.process == window.key && t.number == window.number && t.pid == Some(window.pid)
        });
        if there || g.reserved.contains_key(window) {
            return Err("in-use");
        }
        // The first free one, also of those that did not open yet: two that
        // open together get places of their own.
        let open = g.tasks.values().filter(|t| t.package == window.package());
        let waiting = g
            .reserved
            .iter()
            .filter(|(w, _)| w.package() == window.package());
        let taken: Vec<usize> = open
            .map(|t| t.slot)
            .chain(waiting.map(|(_, slot)| *slot))
            .collect();
        let slot = (1..).find(|s| !taken.contains(s)).unwrap_or(1);
        g.reserved.insert(window.clone(), slot);
        Ok(())
    }

    /// The window of [`WindowManager::reserve`] did not open.
    pub fn unreserve(&self, window: &WindowRun) {
        self.state().reserved.remove(window);
    }

    /// Whether a further window of the process of `window` is about to open.
    fn awaits(state: &State, window: &WindowRun) -> bool {
        state
            .reserved
            .keys()
            .any(|r| r.run == window.run && r.number != window.number)
    }

    fn others<'a>(
        tasks: impl Iterator<Item = (&'a WindowId, &'a Task)>,
        window: &WindowRun,
    ) -> impl Iterator<Item = &'a Task> {
        tasks.map(|(_, t)| t).filter(move |t| {
            t.process == window.key
                && t.number != window.number
                && t.pid.is_none_or(|pid| pid == window.pid)
                && !t.given_up
        })
    }

    /// The user closes `window`. Whether its process has another window that
    /// stays.
    pub fn begin_close(&self, window: &WindowRun) -> bool {
        let mut g = self.state();
        for t in g.tasks.values_mut() {
            if t.process == window.key && t.number == window.number && t.pid == Some(window.pid) {
                t.closing = true;
            }
        }
        Self::others(g.tasks.iter(), window).any(|t| !t.closing) || Self::awaits(&g, window)
    }

    /// Whether the process of `window` has another one that the user closed
    /// and whose activities still end.
    pub fn others_closing(&self, window: &WindowRun) -> bool {
        Self::others(self.state().tasks.iter(), window).any(|t| t.closing)
    }

    /// Whether the process of `window` has another one that stays.
    pub fn has_others(&self, window: &WindowRun) -> bool {
        let g = self.state();
        Self::others(g.tasks.iter(), window).any(|t| !t.closing) || Self::awaits(&g, window)
    }

    /// The last activity of `window` is gone: it is about to close.
    pub fn give_up(&self, window: &WindowRun) -> GivenUp {
        let mut g = self.state();
        g.reserved.remove(window);
        let mut windows = Vec::new();
        for (w, t) in &mut g.tasks {
            if t.process == window.key && t.number == window.number && t.pid == Some(window.pid) {
                t.given_up = true;
                windows.push(*w);
            }
        }
        let (mut others, mut others_closing) = (Self::awaits(&g, window), false);
        for t in Self::others(g.tasks.iter(), window) {
            others |= !t.closing;
            others_closing |= t.closing;
        }
        GivenUp {
            windows,
            others,
            others_closing,
        }
    }

    /// The user closed `window` and its app gets time to end its activities:
    /// the window is hidden meanwhile. False, and nothing happens, for one
    /// that never showed the app.
    pub fn hide_for_close(&self, window: WindowId) -> bool {
        let shown = self
            .state()
            .tasks
            .get(&window)
            .is_some_and(|t| t.first_frame.is_some());
        let Some(h) = shown.then(|| self.native_window(window)).flatten() else {
            return false;
        };
        crate::sys::hide_window(h);
        true
    }

    /// Remembers what [`WindowManager::location_used`] heard.
    pub(super) fn keep_location(&self, package: &str, u: LocationUse) {
        let mut lights = self
            .location_lights
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if u == LocationUse::Stopped {
            lights.remove(package);
        } else {
            lights
                .entry(package.to_string())
                .or_default()
                .record(Instant::now(), u);
        }
    }

    /// What turns on the location indicator of a further window for as long
    /// as those of `package`'s other windows show; `None` when they do not.
    pub(super) fn location_now(&self, package: &str) -> Option<LocationUse> {
        let lights = self
            .location_lights
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let left = lights.get(package)?.remaining(Instant::now())?;
        Some(LocationUse::Position {
            hold: left.saturating_sub(LOCATION_GRACE),
        })
    }

    /// The task in `window` is called `label` and has the icon `png`;
    /// without them the window has the app's.
    pub fn set_task_title(&self, window: WindowId, label: Option<&str>, png: Option<&[u8]>) {
        let Some((app, package)) = self
            .state()
            .tasks
            .get(&window)
            .map(|t| (t.title.clone(), t.package.clone()))
        else {
            return;
        };
        if !self.brokered(window) {
            // sysd's own windows show all of an app's tasks.
            return;
        }
        let icon = png.and_then(icon_of_png);
        if png.is_some() && icon.is_none() {
            warn!("task_icon_refused", package = package, window = window.0);
        }
        self.send(window, ToApp::SetTitle(title(&app, label)));
        self.send(window, ToApp::SetIcon(icon.unwrap_or_default()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processes::{ProcessKey, Run};
    use crate::wm::{WindowOwner, WindowSettings};

    const APP: &str = "org.example.windows";

    fn run(process: &str, pid: u32, number: u32) -> WindowRun {
        WindowRun {
            run: Run {
                key: ProcessKey::new(APP, process),
                pid,
            },
            number,
        }
    }

    fn spec(process: &str, further: Option<(u32, u32)>) -> TaskSpec {
        TaskSpec {
            package: APP.into(),
            process: Some(process.into()),
            title: "Notes".into(),
            further,
            ..Default::default()
        }
    }

    /// A further window opens with the indicator of the app's others.
    #[test]
    fn a_further_window_takes_over_the_location_indicator() {
        let wm = WindowManager::new();
        assert_eq!(wm.location_now(APP), None);
        wm.location_used(APP, LocationUse::Status);
        assert_eq!(wm.location_now(APP), None, "a check turns nothing on");
        let hold = std::time::Duration::from_secs(20);
        wm.location_used(APP, LocationUse::Position { hold });
        let Some(LocationUse::Position { hold: left }) = wm.location_now(APP) else {
            panic!("no indicator");
        };
        assert!(left <= hold && left > hold / 2, "{left:?}");
        assert_eq!(wm.location_now("org.example.other"), None);
        wm.location_used(APP, LocationUse::Stopped);
        assert_eq!(wm.location_now(APP), None);
    }

    /// Two that open together: each has a place of its own, whichever opens
    /// first, and a place is free again when its window does not come.
    #[test]
    fn windows_that_open_together_have_places_of_their_own() {
        let wm = WindowManager::new();
        for n in [2, 3, 4] {
            wm.reserve(&run(APP, 7, n)).unwrap();
        }
        assert_eq!(wm.reserve(&run(APP, 7, 3)), Err("in-use"));
        let slot = |n| wm.slot_for(&spec(APP, Some((7, n))));
        assert_eq!([4, 3, 2].map(slot), [3, 2, 1]);
        wm.unreserve(&run(APP, 7, 3));
        wm.reserve(&run(APP, 7, 5)).unwrap();
        assert_eq!([5, 4].map(slot), [2, 3]);
        assert_eq!(wm.slot_for(&spec(APP, None)), 0);
    }

    /// The user closes one window, and the other one empties by itself
    /// before the first is gone: the last to go is the process's last.
    #[test]
    fn the_last_window_to_go_is_the_last() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("andruna-wm-last-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let first = wm.open_task(&spec(APP, None)).unwrap().window;
        wm.attach_app_process(first, 7).unwrap();
        wm.reserve(&run(APP, 7, 2)).unwrap();
        wm.open_task(&spec(APP, Some((7, 2)))).unwrap();
        assert!(wm.begin_close(&run(APP, 7, 1)), "the other one stays");
        assert!(!wm.others_closing(&run(APP, 7, 1)));
        assert!(wm.others_closing(&run(APP, 7, 2)));
        assert!(!wm.give_up(&run(APP, 7, 2)).last(), "one is still closing");
        assert!(wm.give_up(&run(APP, 7, 1)).last());

        // One that was about to open and is refused, too.
        wm.reserve(&run(APP, 7, 3)).unwrap();
        assert!(!wm.give_up(&run(APP, 7, 1)).last());
        wm.unreserve(&run(APP, 7, 3));
        assert!(wm.give_up(&run(APP, 7, 1)).last());
        wm.close_package(APP, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows of two processes: each line finds its own window, the
    /// places are not shared, and only a process's last window is its last.
    #[test]
    fn each_window_of_a_process_is_told_apart() {
        if WindowOwner::from_env().is_some_and(|o| o != WindowOwner::App) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("andruna-wm-several-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let wm = WindowManager::new();
        wm.set_window_settings(Some(WindowSettings::new(dir.clone())));
        let open = |s: &TaskSpec| {
            if let Some((pid, number)) = s.further {
                wm.reserve(&run(APP, pid, number)).unwrap();
            }
            wm.open_task(s).unwrap().window
        };
        let slot = |w| wm.state().tasks.get(&w).unwrap().slot;
        assert_eq!(wm.further_windows(), 0);
        let first = open(&spec(APP, None));
        // Still starting: any run of the process may be the one.
        assert_eq!(wm.window_of_run(&run(APP, 7, 1)), Some(first));
        wm.attach_app_process(first, 7).unwrap();
        assert_eq!(wm.window_of_run(&run(APP, 8, 1)), None);
        let second = open(&spec(APP, Some((7, 2))));
        let third = open(&spec(APP, Some((7, 3))));
        let remote = format!("{APP}:remote");
        let other = open(&spec(&remote, None));
        wm.attach_app_process(other, 9).unwrap();
        assert_eq!(wm.further_windows(), 2);
        assert_eq!([first, second, third, other].map(slot), [0, 1, 2, 0]);
        assert_eq!(wm.window_of_run(&run(APP, 7, 1)), Some(first));
        assert_eq!(wm.window_of_run(&run(APP, 7, 2)), Some(second));
        assert_eq!(wm.window_of_run(&run(APP, 7, 3)), Some(third));
        assert_eq!(wm.window_of_run(&run(APP, 7, 4)), None);
        assert_eq!(wm.window_of_run(&run(&remote, 9, 2)), None);

        // The user closes the second one, then the first.
        assert!(wm.begin_close(&run(APP, 7, 2)));
        assert_eq!(
            wm.give_up(&run(APP, 7, 2)),
            GivenUp {
                windows: vec![second],
                others: true,
                others_closing: false,
            }
        );
        assert!(wm.begin_close(&run(APP, 7, 1)));
        // The third one while the first still closes: none stays.
        assert!(!wm.begin_close(&run(APP, 7, 3)));
        assert!(!wm.has_others(&run(APP, 7, 3)));
        let g = wm.give_up(&run(APP, 7, 1));
        assert_eq!((g.others, g.others_closing), (false, true));
        assert_eq!(
            wm.give_up(&run(APP, 7, 3)),
            GivenUp {
                windows: vec![third],
                ..Default::default()
            }
        );
        // Said again, or of a window that never was.
        assert_eq!(wm.give_up(&run(APP, 7, 4)), GivenUp::default());

        // One that was asked for keeps the process its window, until it is
        // given up; then it does not open.
        wm.reserve(&run(APP, 7, 6)).unwrap();
        assert_eq!(wm.reserve(&run(APP, 7, 6)), Err("in-use"));
        assert!(wm.has_others(&run(APP, 7, 1)));
        assert!(wm.give_up(&run(APP, 7, 1)).others);
        assert!(!wm.give_up(&run(APP, 7, 6)).others);
        assert!(!wm.has_others(&run(APP, 7, 1)));
        assert!(wm.open_task(&spec(APP, Some((7, 6)))).is_err());

        // The place of a closed window is free for the next one.
        wm.close(second);
        assert_eq!(slot(open(&spec(APP, Some((7, 5))))), 1);
        // The app that runs its only window is alone with it.
        assert!(!wm.begin_close(&run(&remote, 9, 1)));
        for n in 0..MAX_FURTHER_WINDOWS as u32 - 2 {
            wm.reserve(&run(APP, 7, 10 + n)).unwrap();
        }
        assert_eq!(wm.reserve(&run(APP, 7, 99)), Err("too-many"));
        wm.unreserve(&run(APP, 7, 10));
        wm.reserve(&run(APP, 7, 99)).unwrap();
        wm.close_package(APP, None);
        assert_eq!(wm.count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_further_window_opens_beside_the_other() {
        let p = Placement {
            left: 100,
            top: i32::MAX,
            width_dip: 400,
            height_dip: 800,
        };
        let b = beside(p);
        assert_eq!((b.left, b.top), (140, i32::MAX));
        assert_eq!((b.width_dip, b.height_dip), (400, 800));
    }
}
