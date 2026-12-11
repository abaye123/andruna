//! IME text and keyboard layouts of app-owned windows: what sysd does
//! with [`FromApp::ImeEvent`], [`FromApp::ImeCommit`] and
//! [`FromApp::KeyboardLayout`] of every window channel.
//!
//! The window channel's owner (sysd's broker of app-owned windows) calls:
//!
//! - [`ImeBroker::open`] when a window sent `FromApp::Created`, with what
//!   sysd itself knows about the sender (package, uid, process) and a way
//!   to send to the app;
//! - [`ImeBroker::handle`] for every later message of the window, after
//!   `FromApp::decode_untrusted` and `Session::accept`;
//! - [`ImeBroker::focused`] when sysd learns that the window took the
//!   focus;
//! - [`ImeBroker::tick`] periodically (every few hundred milliseconds), so
//!   commits andruna_inputd never answers are answered after
//!   [`COMMIT_WAIT`];
//! - [`ImeBroker::close`] when the window or its channel is gone.
//!
//! Every [`ToApp`] the broker sends goes through the window's [`Reply`];
//! the owner passes it through the window's `Session::sent` before it
//! writes it, as for its own messages.
//!
//! Nothing here trusts the app: the focus is what [`Desktop`] reads from
//! Windows, the uid is sysd's record of the package, and a layout is used
//! only when Windows lists it.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use andruna_compositor::input::ImeEvent as EditorEvent;
use andruna_ipc::window::{FromApp, ImeEvent, Invalid, MAX_IME_TEXT, MAX_PENDING_COMMITS, ToApp};

use super::channel::{Channel, CommitOutcome, Done, SendError};
use super::policy::{self, Budget, COST_IME, COST_LAYOUT, Foreground, LogGate, Refusal};
use crate::{info, warn};

/// How long sysd waits for andruna_inputd's answer to a committed text
/// before it tells the app that the text is done with. The app holds the
/// keys typed after a commit until then; its own wait is shorter.
pub const COMMIT_WAIT: Duration = Duration::from_secs(2);

/// What sysd observes of the desktop, never what an app says.
pub trait Desktop: Send + Sync {
    /// The foreground window and its process, as Windows reports now.
    fn foreground(&self) -> Option<Foreground>;
    /// The keyboard layouts Windows has loaded for the user.
    fn loaded_layouts(&self) -> Vec<isize>;
    /// The key character map overlay of the loaded layout `hkl`.
    fn overlay(&self, hkl: isize) -> String;
}

/// The desktop sysd runs on.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDesktop;

impl Desktop for SystemDesktop {
    fn foreground(&self) -> Option<Foreground> {
        crate::sys::foreground_window().map(|(hwnd, pid)| Foreground { hwnd, pid })
    }

    fn loaded_layouts(&self) -> Vec<isize> {
        andruna_compositor::sys::ime::loaded_layouts()
    }

    fn overlay(&self, hkl: isize) -> String {
        use andruna_compositor::input::kcm;
        use andruna_compositor::sys::ime;
        // The map sysd builds for its own task windows, from the layout
        // sysd chose.
        kcm::generate(|scan, mods| ime::key_output(hkl, scan, mods))
    }
}

/// sysd's name for one app-owned window (the window channel's owner
/// chooses it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(pub u64);

/// What sysd knows about the sender of a window's messages. All of it
/// comes from sysd's own records, except `hwnd`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    /// The package the app process runs.
    pub package: String,
    /// The package's uid.
    pub uid: u32,
    /// The app process sysd started.
    pub pid: u32,
    /// The window handle of `FromApp::Created`. It counts only while
    /// Windows says that it is the foreground window and that `pid` owns
    /// it.
    pub hwnd: u64,
}

/// Sends a message to the app. It must not wait for the app: it runs on
/// the thread that reads andruna_inputd's answers for all apps.
pub type Reply = Arc<dyn Fn(ToApp) + Send + Sync>;

/// Makes a key character map overlay the current one; true when it
/// changed (`InputServices::set_layout`).
pub type SetLayout = Arc<dyn Fn(&str) -> io::Result<bool> + Send + Sync>;

/// The input services the broker forwards to.
#[derive(Clone)]
pub struct Backend {
    pub channel: Arc<Channel>,
    pub set_layout: SetLayout,
}

/// What became of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// IME text went to andruna_inputd for an editor of the sender's uid.
    Forwarded,
    /// The message was dropped and logged. A dropped
    /// `FromApp::ImeCommit` is still answered with `ToApp::ImeCommitted`,
    /// so the app's keys do not wait for it.
    Dropped(Refusal),
    /// The layout is a loaded one and its key character map is the current
    /// one now (or as soon as its file is written, ADR 0206).
    LayoutApplied,
    /// As [`Outcome::LayoutApplied`], and the map was the current one
    /// already.
    LayoutUnchanged,
    /// The layout is a loaded one, but the window does not have the focus
    /// (or andruna_inputd is not running): the map stays as it is and
    /// follows when the window takes the focus.
    LayoutKept,
    /// Not a message of this module.
    NotIme,
}

struct Waiting {
    seq: u32,
    /// The app's id of the commit.
    id: u32,
    since: Instant,
}

struct Window {
    package: String,
    uid: u32,
    pid: u32,
    hwnd: isize,
    reply: Reply,
    budget: Budget,
    gate: LogGate,
    /// Commits sent to andruna_inputd and not answered, oldest first.
    waiting: VecDeque<Waiting>,
    /// The loaded layout the window reported last.
    layout: Option<isize>,
}

impl Window {
    /// Logs a dropped message: the package and the reason, never the
    /// text.
    fn dropped(&mut self, message: &'static str, reason: Refusal, now: Instant) {
        if let Some(suppressed) = self.gate.pass(now) {
            warn!(
                "ime_dropped",
                package = self.package,
                message = message,
                reason = reason,
                suppressed = suppressed
            );
        }
    }
}

#[derive(Default)]
struct State {
    backend: Option<Backend>,
    windows: HashMap<WindowId, Window>,
    /// The window whose layout was made the current map last.
    applied: Option<(WindowId, isize)>,
}

struct Inner {
    desktop: Box<dyn Desktop>,
    state: Mutex<State>,
}

/// What to do once the state is unlocked.
#[derive(Default)]
struct After {
    /// Messages for the app.
    replies: Vec<ToApp>,
    reply: Option<Reply>,
    /// A layout to make the current map.
    layout: Option<(isize, SetLayout)>,
}

enum Text {
    Event(EditorEvent),
    Commit { id: u32, text: String },
}

impl Text {
    fn name(&self) -> &'static str {
        match self {
            Self::Event(EditorEvent::Composing { .. }) => "composing",
            Self::Event(EditorEvent::Commit { .. }) => "commit_event",
            Self::Event(EditorEvent::FinishComposing) => "finish",
            Self::Commit { .. } => "commit",
        }
    }
}

fn refusal(e: SendError) -> Refusal {
    match e {
        SendError::NoUidCheck => Refusal::NoUidCheck,
        SendError::Full => Refusal::ChannelFull,
        SendError::Failed => Refusal::ChannelFailed,
        SendError::Busy => Refusal::Busy,
    }
}

fn editor_event(e: ImeEvent) -> EditorEvent {
    match e {
        ImeEvent::Composing {
            text,
            cursor,
            target,
        } => EditorEvent::Composing {
            text,
            cursor,
            target,
        },
        ImeEvent::Commit { text } => EditorEvent::Commit { text },
        ImeEvent::FinishComposing => EditorEvent::FinishComposing,
    }
}

/// The limits of the window channel's protocol, checked again here so a
/// caller that skipped `FromApp::validate` cannot pass text on.
fn check_text(what: &Text) -> Result<(), Invalid> {
    let (text, empty_ok) = match what {
        Text::Event(EditorEvent::Composing { text, .. }) => (text, true),
        Text::Event(EditorEvent::Commit { text }) | Text::Commit { text, .. } => (text, false),
        Text::Event(EditorEvent::FinishComposing) => return Ok(()),
    };
    if text.len() > MAX_IME_TEXT || (text.is_empty() && !empty_ok) {
        return Err(Invalid::Field("text"));
    }
    Ok(())
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the window has the focus, as sysd observes it.
    fn focus(&self, w: &Window, task_focused: bool) -> Result<(), Refusal> {
        policy::check_focus(w.hwnd, w.pid, task_focused, self.desktop.foreground())
    }

    fn finish(&self, id: WindowId, after: After) -> Option<io::Result<bool>> {
        if let Some(reply) = &after.reply {
            for m in after.replies {
                reply(m);
            }
        }
        let (hkl, set) = after.layout?;
        let r = set(&self.desktop.overlay(hkl));
        match &r {
            Ok(changed) => {
                let mut g = self.state();
                g.applied = Some((id, hkl));
                if *changed {
                    let package = g.windows.get(&id).map(|w| w.package.clone());
                    info!(
                        "keyboard_layout",
                        layout = format!("{hkl:#x}"),
                        package = package.unwrap_or_default()
                    );
                }
            }
            Err(e) => warn!("keyboard_layout_failed", error = e),
        }
        Some(r)
    }

    /// Answers the commits andruna_inputd did not answer in time.
    fn expire(st: &mut State, id: WindowId, now: Instant, after: &mut After) {
        let State {
            backend, windows, ..
        } = st;
        let Some(w) = windows.get_mut(&id) else {
            return;
        };
        let mut expired = 0u32;
        while let Some(c) = w.waiting.front() {
            if now.saturating_duration_since(c.since) < COMMIT_WAIT {
                break;
            }
            if let Some(b) = backend.as_ref() {
                b.channel.forget(c.seq);
            }
            after.replies.push(ToApp::ImeCommitted { id: c.id });
            w.waiting.pop_front();
            expired += 1;
        }
        if expired > 0
            && let Some(suppressed) = w.gate.pass(now)
        {
            warn!(
                "ime_commit_unanswered",
                package = w.package,
                commits = expired,
                suppressed = suppressed
            );
        }
    }

    fn text(
        self: &Arc<Self>,
        id: WindowId,
        task_focused: bool,
        what: Text,
        now: Instant,
    ) -> Result<Outcome, Invalid> {
        let mut after = After::default();
        let result = self.text_locked(id, task_focused, what, now, &mut after);
        self.finish(id, after);
        result
    }

    fn text_locked(
        self: &Arc<Self>,
        id: WindowId,
        task_focused: bool,
        what: Text,
        now: Instant,
        after: &mut After,
    ) -> Result<Outcome, Invalid> {
        let mut g = self.state();
        let st = &mut *g;
        Self::expire(st, id, now, after);
        let Some(w) = st.windows.get_mut(&id) else {
            return Err(Invalid::OutOfOrder(
                "IME message of a window that is not open",
            ));
        };
        after.reply = Some(w.reply.clone());
        check_text(&what)?;
        if matches!(what, Text::Commit { .. }) && w.waiting.len() >= MAX_PENDING_COMMITS as usize {
            return Err(Invalid::OutOfOrder("too many IME commits waiting"));
        }
        let name = what.name();
        let commit = match &what {
            Text::Commit { id, .. } => Some(*id),
            Text::Event(_) => None,
        };
        let sent = self.send(st.backend.as_ref(), w, id, task_focused, what, now);
        match sent {
            Ok(()) => {
                // The map follows the window that types.
                if let (Some(hkl), Some(b)) = (w.layout, &st.backend)
                    && st.applied != Some((id, hkl))
                {
                    after.layout = Some((hkl, b.set_layout.clone()));
                }
                Ok(Outcome::Forwarded)
            }
            Err(reason) => {
                w.dropped(name, reason, now);
                if let Some(id) = commit {
                    after.replies.push(ToApp::ImeCommitted { id });
                }
                Ok(Outcome::Dropped(reason))
            }
        }
    }

    /// The checks, then the message on the IME channel.
    fn send(
        self: &Arc<Self>,
        backend: Option<&Backend>,
        w: &mut Window,
        id: WindowId,
        task_focused: bool,
        what: Text,
        now: Instant,
    ) -> Result<(), Refusal> {
        if !w.budget.take(COST_IME, now) {
            return Err(Refusal::RateLimited);
        }
        let b = backend.ok_or(Refusal::NoInputServices)?;
        self.focus(w, task_focused)?;
        if !b.channel.checks_uid() {
            return Err(Refusal::NoUidCheck);
        }
        policy::check_editor(w.uid, b.channel.editor_uid())?;
        match what {
            Text::Event(e) => b.channel.send_event(w.uid, e).map_err(refusal),
            Text::Commit { id: commit, text } => {
                let me = Arc::downgrade(self);
                let done: Done = Box::new(move |seq, outcome| {
                    if let Some(me) = me.upgrade() {
                        me.commit_done(id, seq, outcome);
                    }
                });
                let seq = b.channel.send_commit(w.uid, text, done).map_err(refusal)?;
                // The state is locked until this is recorded, so the
                // answer finds it.
                w.waiting.push_back(Waiting {
                    seq,
                    id: commit,
                    since: now,
                });
                Ok(())
            }
        }
    }

    /// andruna_inputd answered commit `seq` of window `id`, or the
    /// channel closed.
    fn commit_done(&self, id: WindowId, seq: u32, outcome: CommitOutcome) {
        let (reply, commit) = {
            let mut g = self.state();
            let Some(w) = g.windows.get_mut(&id) else {
                return;
            };
            let Some(i) = w.waiting.iter().position(|c| c.seq == seq) else {
                return;
            };
            let Some(c) = w.waiting.remove(i) else {
                return;
            };
            match outcome {
                CommitOutcome::Taken => {}
                // The editor changed between sysd's check and
                // andruna_inputd's.
                CommitOutcome::Refused => {
                    w.dropped("commit", Refusal::EditorOfAnotherUid, Instant::now())
                }
                CommitOutcome::Lost => w.dropped("commit", Refusal::ChannelFailed, Instant::now()),
            }
            (w.reply.clone(), c.id)
        };
        reply(ToApp::ImeCommitted { id: commit });
    }

    fn layout(
        &self,
        id: WindowId,
        task_focused: bool,
        hkl: u64,
        now: Instant,
    ) -> Result<Outcome, Invalid> {
        let mut after = After::default();
        let kept = {
            let mut g = self.state();
            let st = &mut *g;
            Self::expire(st, id, now, &mut after);
            let Some(w) = st.windows.get_mut(&id) else {
                return Err(Invalid::OutOfOrder(
                    "keyboard layout of a window that is not open",
                ));
            };
            after.reply = Some(w.reply.clone());
            if !w.budget.take(COST_LAYOUT, now) {
                w.dropped("keyboard_layout", Refusal::RateLimited, now);
                Some(Outcome::Dropped(Refusal::RateLimited))
            } else {
                match policy::check_layout(hkl, &self.desktop.loaded_layouts()) {
                    Err(reason) => {
                        // The map stays as it is.
                        if let Some(suppressed) = w.gate.pass(now) {
                            warn!(
                                "keyboard_layout_refused",
                                package = w.package,
                                layout = format!("{hkl:#x}"),
                                reason = reason,
                                suppressed = suppressed
                            );
                        }
                        Some(Outcome::Dropped(reason))
                    }
                    Ok(h) => {
                        w.layout = Some(h);
                        match (&st.backend, self.focus(w, task_focused)) {
                            (Some(b), Ok(())) => {
                                after.layout = Some((h, b.set_layout.clone()));
                                None
                            }
                            _ => Some(Outcome::LayoutKept),
                        }
                    }
                }
            }
        };
        let applied = self.finish(id, after);
        Ok(match (kept, applied) {
            (Some(o), _) => o,
            (None, Some(Ok(true))) => Outcome::LayoutApplied,
            (None, Some(Ok(false))) => Outcome::LayoutUnchanged,
            (None, _) => Outcome::Dropped(Refusal::ChannelFailed),
        })
    }

    fn focused(&self, id: WindowId, task_focused: bool) -> Outcome {
        let mut after = After::default();
        {
            let g = self.state();
            let (Some(w), Some(b)) = (g.windows.get(&id), &g.backend) else {
                return Outcome::LayoutKept;
            };
            let Some(hkl) = w.layout else {
                return Outcome::LayoutKept;
            };
            if self.focus(w, task_focused).is_err() {
                return Outcome::LayoutKept;
            }
            after.layout = Some((hkl, b.set_layout.clone()));
        }
        match self.finish(id, after) {
            Some(Ok(true)) => Outcome::LayoutApplied,
            Some(Ok(false)) => Outcome::LayoutUnchanged,
            _ => Outcome::Dropped(Refusal::ChannelFailed),
        }
    }
}

/// The broker of IME text and keyboard layouts of all app-owned windows.
#[derive(Clone)]
pub struct ImeBroker {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ImeBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.inner.state();
        f.debug_struct("ImeBroker")
            .field("windows", &g.windows.len())
            .field("backend", &g.backend.is_some())
            .finish()
    }
}

impl ImeBroker {
    /// A broker that observes `desktop`.
    pub fn new(desktop: Box<dyn Desktop>) -> Self {
        Self {
            inner: Arc::new(Inner {
                desktop,
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// A broker on the desktop sysd runs on.
    pub fn system() -> Self {
        Self::new(Box::new(SystemDesktop))
    }

    /// Where text and layouts go; `None` while andruna_inputd does not
    /// run (everything is dropped then).
    pub fn set_backend(&self, backend: Option<Backend>) {
        let mut g = self.inner.state();
        g.backend = backend;
        g.applied = None;
    }

    /// [`ImeBroker::set_backend`] with sysd's input services.
    pub fn set_input_services(&self, services: Option<Arc<crate::input::InputServices>>) {
        self.set_backend(services.map(|s| Backend {
            channel: s.ime_channel().clone(),
            set_layout: Arc::new(move |overlay: &str| Ok(s.set_layout(overlay))),
        }));
    }

    /// A window sent `FromApp::Created`: `registration` is what sysd
    /// knows about its sender, `reply` sends to the app.
    pub fn open(
        &self,
        window: WindowId,
        registration: Registration,
        reply: Reply,
    ) -> Result<(), Invalid> {
        let hwnd = policy::handle_value(registration.hwnd).ok_or(Invalid::Field("hwnd"))?;
        let mut g = self.inner.state();
        if g.windows.contains_key(&window) {
            return Err(Invalid::OutOfOrder("second Created"));
        }
        g.windows.insert(
            window,
            Window {
                package: registration.package,
                uid: registration.uid,
                pid: registration.pid,
                hwnd,
                reply,
                budget: Budget::new(Instant::now()),
                gate: LogGate::default(),
                waiting: VecDeque::new(),
                layout: None,
            },
        );
        Ok(())
    }

    /// The window or its channel is gone. Answers that arrive later for
    /// its commits go nowhere.
    pub fn close(&self, window: WindowId) {
        let mut g = self.inner.state();
        let st = &mut *g;
        if let Some(w) = st.windows.remove(&window)
            && let Some(b) = &st.backend
        {
            for c in &w.waiting {
                b.channel.forget(c.seq);
            }
        }
        if st.applied.is_some_and(|(w, _)| w == window) {
            st.applied = None;
        }
    }

    /// One message of `window`, already decoded with
    /// `FromApp::decode_untrusted` and accepted by the window's
    /// `Session`. `task_focused`: sysd's window manager considers the
    /// window the focused task window.
    ///
    /// `Err` is a violation of the protocol (the caller ends the window
    /// channel, as for any other); everything else is an [`Outcome`].
    /// Answers for the app go through the window's [`Reply`].
    pub fn handle(
        &self,
        window: WindowId,
        task_focused: bool,
        message: FromApp,
    ) -> Result<Outcome, Invalid> {
        self.handle_at(window, task_focused, message, Instant::now())
    }

    /// [`ImeBroker::handle`] at the time `now`.
    pub fn handle_at(
        &self,
        window: WindowId,
        task_focused: bool,
        message: FromApp,
        now: Instant,
    ) -> Result<Outcome, Invalid> {
        match message {
            FromApp::ImeEvent(e) => {
                let what = Text::Event(editor_event(e));
                self.inner.text(window, task_focused, what, now)
            }
            FromApp::ImeCommit { id, text } => {
                let what = Text::Commit { id, text };
                self.inner.text(window, task_focused, what, now)
            }
            FromApp::KeyboardLayout { hkl } => self.inner.layout(window, task_focused, hkl, now),
            _ => Ok(Outcome::NotIme),
        }
    }

    /// sysd learned that `window` took the focus: the layout it reported
    /// becomes the current key character map, if the window has the focus
    /// as sysd observes it.
    pub fn focused(&self, window: WindowId, task_focused: bool) -> Outcome {
        self.inner.focused(window, task_focused)
    }

    /// Answers the commits of every window that andruna_inputd did not
    /// answer within [`COMMIT_WAIT`], so a window that stops sending still
    /// hears of them. The window channel's owner calls this from its
    /// periodic tick.
    pub fn tick(&self) {
        self.tick_at(Instant::now());
    }

    /// [`ImeBroker::tick`] at the time `now`.
    pub fn tick_at(&self, now: Instant) {
        let mut out = Vec::new();
        {
            let mut g = self.inner.state();
            let st = &mut *g;
            let ids: Vec<WindowId> = st.windows.keys().copied().collect();
            for id in ids {
                let mut after = After::default();
                Inner::expire(st, id, now, &mut after);
                if let Some(w) = st.windows.get(&id)
                    && !after.replies.is_empty()
                {
                    out.push((w.reply.clone(), after.replies));
                }
            }
        }
        // The state is unlocked: a reply may take its time.
        for (reply, replies) in out {
            for m in replies {
                reply(m);
            }
        }
    }

    /// Whether `window` is open ([`ImeBroker::open`]).
    pub fn is_open(&self, window: WindowId) -> bool {
        self.inner.state().windows.contains_key(&window)
    }

    /// The foreground window and its process, as the broker's [`Desktop`]
    /// reads them from Windows now.
    pub fn foreground(&self) -> Option<Foreground> {
        self.inner.desktop.foreground()
    }

    /// How many commits of `window` wait for andruna_inputd's answer.
    pub fn waiting_commits(&self, window: WindowId) -> usize {
        let g = self.inner.state();
        g.windows.get(&window).map_or(0, |w| w.waiting.len())
    }
}
