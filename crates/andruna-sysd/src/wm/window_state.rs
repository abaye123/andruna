//! How Windows shows the task windows (docs/plan/activity-process-model.md,
//! stage 2): with the focus, visible, or minimized. The activities follow
//! it, so the system server hears every change
//! ([`super::TaskChange::State`], its `window-state` line).
//!
//! One thread watches, for both window owners (ADR 0172): the foreground
//! and minimize events of every process, which Windows delivers out of
//! context. An event only says that something changed; the state is then
//! read from the windows themselves, and read again a little later, since
//! Windows sends some events before the change is done. A window that a
//! dialog it owns covers (a file picker, a Windows Hello prompt) has the
//! focus still: the user is in that app.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use andruna_compositor::compositor::WindowId;
use andruna_compositor::sys::win as window;

use super::{TaskChange, WindowManager};
use crate::hardening::win::{self, Signal};
use crate::{info, warn};

/// A task window as Windows shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskWindowState {
    /// It, or a dialog it owns, is the foreground window.
    Focused,
    /// Open without the focus; other windows may cover it.
    Visible,
    Minimized,
}

impl TaskWindowState {
    /// The word of the system server's `window-state` line.
    pub fn word(self) -> &'static str {
        match self {
            TaskWindowState::Focused => "focused",
            TaskWindowState::Visible => "visible",
            TaskWindowState::Minimized => "minimized",
        }
    }
}

/// How often, and how many times, the windows are looked at again after an
/// event.
const RECHECK_MS: u32 = 50;
const RECHECKS: u32 = 5;

/// The states told so far.
#[derive(Default)]
struct Told(HashMap<WindowId, TaskWindowState>);

impl Told {
    /// What is new in `now`, the open windows: the first state of a window
    /// and every change.
    fn update(&mut self, now: &[(WindowId, TaskWindowState)]) -> Vec<(WindowId, TaskWindowState)> {
        self.0.retain(|w, _| now.iter().any(|(n, _)| n == w));
        now.iter()
            .filter(|(w, s)| self.0.insert(*w, *s) != Some(*s))
            .copied()
            .collect()
    }
}

/// The watching thread; it ends when this is dropped.
pub(super) struct Watcher {
    thread: u32,
}

impl Watcher {
    /// Starts the thread; it has its hooks when this returns.
    pub(super) fn start(wm: &Arc<WindowManager>) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        let wm = Arc::downgrade(wm);
        let spawned = std::thread::Builder::new()
            .name("window-state".into())
            .spawn(move || watch(wm, tx));
        if let Err(e) = spawned {
            warn!("window_state_unwatched", error = e);
            return None;
        }
        rx.recv().ok().map(|thread| Self { thread })
    }

    /// Looks at the windows now (one opened, or shows for the first time).
    fn look(&self) {
        win::post_wake(self.thread);
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        win::post_quit(self.thread);
    }
}

fn watch(wm: Weak<WindowManager>, started: std::sync::mpsc::Sender<u32>) {
    win::init_ui_thread();
    let hooks = [
        (win::EVENT_FOREGROUND, win::EVENT_FOREGROUND),
        (win::EVENT_MINIMIZE_FIRST, win::EVENT_MINIMIZE_LAST),
    ]
    .map(|(min, max)| win::hook(min, max, 0));
    for h in &hooks {
        if let Err(e) = h {
            // The windows are still looked at when one opens.
            warn!("window_state_hook_failed", error = e);
        }
    }
    let mut told = Told::default();
    let mut timer = 0;
    let mut left = 0;
    win::set_sink(Box::new(move |s| {
        match s {
            Signal::Timer(id) if id == timer && left > 0 => {
                left -= 1;
                if left == 0 {
                    win::stop_timer(timer);
                    timer = 0;
                }
            }
            Signal::WinEvent { .. } | Signal::Wake => {
                left = RECHECKS;
                if timer == 0 {
                    timer = win::start_timer(RECHECK_MS);
                }
            }
            _ => return,
        }
        let Some(wm) = wm.upgrade() else { return };
        for (w, state) in told.update(&wm.window_states()) {
            wm.window_state_changed(w, state);
        }
    }));
    let _ = started.send(win::thread_id());
    win::run_loop();
    win::clear_sink();
}

impl WindowManager {
    /// The state of every open task window whose Windows window is known.
    fn window_states(&self) -> Vec<(WindowId, TaskWindowState)> {
        let windows: Vec<WindowId> = self.state().tasks.keys().copied().collect();
        let front = crate::sys::foreground_root_owner();
        windows
            .into_iter()
            .filter_map(|w| {
                let h = self.native_window(w)?;
                let state = if window::is_minimized(window::Hwnd(h)) {
                    TaskWindowState::Minimized
                } else if front == Some(h) {
                    TaskWindowState::Focused
                } else {
                    TaskWindowState::Visible
                };
                Some((w, state))
            })
            .collect()
    }

    fn window_state_changed(&self, window: WindowId, state: TaskWindowState) {
        let task = self.state().tasks.get_mut(&window).map(|t| {
            if state == TaskWindowState::Focused {
                t.used = std::time::Instant::now();
            }
            t.run()
        });
        let Some(run) = task else {
            return;
        };
        info!(
            "task_window_state",
            package = run.package(),
            window = window.0,
            state = state.word()
        );
        self.task_changed(&run, TaskChange::State(state));
    }

    /// Starts watching, with the first task window.
    pub(super) fn watch_windows(self: &Arc<Self>) {
        self.watcher.get_or_init(|| Watcher::start(self));
    }

    /// Has the windows looked at: one opened or got its Windows window.
    pub(super) fn look_at_windows(&self) {
        if let Some(Some(w)) = self.watcher.get() {
            w.look();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TaskWindowState::{Focused, Minimized, Visible};
    use super::*;

    #[test]
    fn a_windows_first_state_and_every_change_are_told_once() {
        let (a, b) = (WindowId(1), WindowId(2));
        let mut t = Told::default();
        assert_eq!(t.update(&[(a, Visible)]), [(a, Visible)]);
        assert_eq!(t.update(&[(a, Visible)]), []);
        assert_eq!(
            t.update(&[(a, Minimized), (b, Focused)]),
            [(a, Minimized), (b, Focused)]
        );
        assert_eq!(t.update(&[(b, Focused)]), []);
        assert_eq!(t.update(&[(a, Minimized), (b, Focused)]), [(a, Minimized)]);
    }
}
