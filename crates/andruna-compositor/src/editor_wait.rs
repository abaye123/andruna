//! How long text waits for the editor of the window that got the focus.
//!
//! The app starts an editor's input connection when it hears of the focus,
//! so a window whose thread is busy gets its time only from then on.

/// How long what the user types waits for an activity's window that is
/// getting the focus, as in Android's dispatcher.
pub const FOCUS_WAIT_NS: i64 = 5_000_000_000;
/// How long text waits for an editor once the window has handled its focus
/// event. A window without one never reports; text for it is dropped.
pub const EDITOR_WAIT_NS: i64 = 1_000_000_000;

/// The wait for one window's editor, from when it got the focus.
#[derive(Clone, Copy, Debug)]
pub struct EditorWait {
    /// When it got the focus.
    since: i64,
    /// When its focus event was seen to be finished.
    heard: Option<i64>,
}

impl EditorWait {
    pub fn new(now: i64) -> Self {
        Self {
            since: now,
            heard: None,
        }
    }

    /// Whether the window has the focus event still to handle, now.
    pub fn focus_event(&mut self, unfinished: bool, now: i64) {
        if !unfinished {
            self.heard.get_or_insert(now);
        }
    }

    /// How long text waits from now on; negative: no more.
    pub fn left(&self, now: i64) -> i64 {
        let cap = self.since + FOCUS_WAIT_NS;
        self.heard.map_or(cap, |h| cap.min(h + EDITOR_WAIT_NS)) - now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    #[test]
    fn a_window_that_heard_of_the_focus_has_a_second() {
        let mut w = EditorWait::new(100 * MS);
        w.focus_event(false, 110 * MS);
        assert_eq!(w.left(110 * MS), 1000 * MS);
        // Only the first time counts.
        w.focus_event(false, 900 * MS);
        assert_eq!(w.left(1110 * MS), 0);
        assert!(w.left(1111 * MS) < 0);
    }

    #[test]
    fn a_busy_window_has_its_second_when_it_heard_of_the_focus() {
        let mut w = EditorWait::new(0);
        w.focus_event(true, 0);
        assert!(w.left(2500 * MS) > 0);
        w.focus_event(true, 2500 * MS);
        w.focus_event(false, 3000 * MS);
        assert_eq!(w.left(3000 * MS), 1000 * MS);
        assert!(w.left(4001 * MS) < 0);
    }

    #[test]
    fn nothing_waits_longer_than_for_the_focus() {
        let mut w = EditorWait::new(0);
        w.focus_event(true, 4900 * MS);
        assert_eq!(w.left(4900 * MS), 100 * MS);
        assert!(w.left(5001 * MS) < 0);
        w.focus_event(false, 4900 * MS);
        assert_eq!(w.left(4900 * MS), 100 * MS);
    }
}
