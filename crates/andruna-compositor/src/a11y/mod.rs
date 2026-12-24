//! The views of the app in a window, as Windows' UI Automation asks for
//! them (ADR 0269).
//!
//! A [`Tree`] belongs to one Windows window. UI Automation's calls come on
//! its own threads and may wait here for the app ([`PATIENCE`]); what the
//! app answers comes in with [`Tree::update`] on the window channel's
//! thread, which never waits. The compositor's thread never waits either:
//! it gets what is known.
//!
//! An app that does not answer costs one wait: after it, its window says
//! at once what is known of it, or that it timed out, until it answers
//! again. A call of a client that asks several things has one time for all
//! of them ([`Within`]).
//!
//! What the app is asked leaves on a thread of its own, so no lock is held
//! and no caller waits while the window channel is full.
//!
//! The providers over it are in `sys/uia_app.rs`.

pub mod describe;
pub mod model;
pub mod text;

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use andruna_ipc::accessibility::{
    Action, Bounds, EventKind, Node, ROOT_NODE, Request, Update, Window,
};

use crate::geom::Rect;
use model::{Key, Model};

/// How long a call of UI Automation waits for the app.
pub const PATIENCE: Duration = Duration::from_secs(2);
/// How often an app that did not answer is asked again.
const PROBE: Duration = Duration::from_secs(1);
/// Without event handlers, the app is told nobody listens this long after
/// the last look at its views.
pub const IDLE: Duration = Duration::from_secs(30);
/// Requests whose answer is still taken.
const MAX_ASKED: usize = 64;
/// Requests that wait to be written.
const MAX_OUT: usize = 64;
/// Between two requests once [`BURST`] were sent at once. The window has
/// one budget of messages for all it says to sysd, which closes a window
/// that stays over it: clients get two thirds.
const PACE: Duration = Duration::from_millis(3);
const BURST: u32 = 100;
/// Events waiting to be raised; more are dropped.
const MAX_EVENTS: usize = 256;
/// The nodes compared around a change.
const MAX_COMPARED: usize = 200;
/// How much below a node is read for its name.
const NAME_NODES: usize = 40;
const NAME_CHARS: usize = 1024;

/// Why there is no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The view, or the window, is not there any more.
    Gone,
    /// The app did not answer.
    Timeout,
}

type Result<T> = std::result::Result<T, Fault>;

#[derive(Clone, Copy, PartialEq)]
enum What {
    Windows,
    Nodes(Key),
    Focus,
    Act,
}

thread_local! {
    static UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// One call of a client: all it asks on this thread while this lives has
/// [`PATIENCE`] together. Inside another one, that one's time counts.
pub struct Within {
    outer: Option<Instant>,
}

impl Within {
    pub fn call() -> Within {
        Within::new(PATIENCE)
    }

    fn new(time: Duration) -> Within {
        let outer = UNTIL.get();
        if outer.is_none() {
            UNTIL.set(Some(Instant::now() + time));
        }
        Within { outer }
    }
}

impl Drop for Within {
    fn drop(&mut self) {
        UNTIL.set(self.outer);
    }
}

/// Who does not answer: the app's views, or anything.
const APP: usize = 0;
const ALL: usize = 1;

#[derive(Default)]
struct Silence {
    on: bool,
    probed: Option<Instant>,
}

/// Something that happened in the app's window, for its UI Automation
/// clients.
pub struct Event {
    pub kind: EventKind,
    /// `None`: of the window.
    pub key: Option<Key>,
    pub text: String,
}

struct State {
    model: Model,
    seq: u32,
    /// What was asked, and whether a call waits for it.
    asked: BTreeMap<u32, (What, bool)>,
    /// The answers calls wait for: an action's success, true for others.
    answers: HashMap<u32, bool>,
    silent: [Silence; 2],
    gone: bool,
    events: Option<SyncSender<Event>>,
    handlers: u32,
    used: Instant,
    /// To the thread that writes, from the first look to the window's end.
    out: Option<SyncSender<Request>>,
    /// When the next request may go at [`PACE`].
    next: Instant,
}

type Sender = Box<dyn Fn(Request) + Send>;

impl State {
    /// Queues a request; false when the queue is full or the window gone.
    fn say(&self, r: Request) -> bool {
        self.out.as_ref().is_some_and(|o| o.try_send(r).is_ok())
    }
}

pub struct Tree {
    /// Until the writing thread has it. It holds the window channel open.
    send: Mutex<Option<Sender>>,
    /// Whether the calling thread may wait.
    may_wait: Box<dyn Fn() -> bool + Send + Sync>,
    patience: Duration,
    state: Mutex<State>,
    /// The content's place and scale: apart, for the window's thread.
    place: Mutex<(Rect, f32)>,
    answered: Condvar,
}

impl Tree {
    pub fn new(
        send: impl Fn(Request) + Send + 'static,
        may_wait: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Tree {
        Tree {
            send: Mutex::new(Some(Box::new(send))),
            may_wait: Box::new(may_wait),
            patience: PATIENCE,
            state: Mutex::new(State {
                model: Model::default(),
                seq: 0,
                asked: BTreeMap::new(),
                answers: HashMap::new(),
                silent: Default::default(),
                gone: false,
                events: None,
                handlers: 0,
                used: Instant::now(),
                out: None,
                next: Instant::now(),
            }),
            place: Mutex::new((Rect::default(), 1.0)),
            answered: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Who listens.

    /// A client looks at the app's views. The first time the app is told
    /// that one listens, and the events to raise come from the returned
    /// receiver, until [`Tree::rest`] ends it.
    pub fn wake(&self) -> Option<Receiver<Event>> {
        if !(self.may_wait)() {
            return None;
        }
        let mut s = self.state();
        s.used = Instant::now();
        if s.gone || s.events.is_some() {
            return None;
        }
        if s.out.is_none() {
            let send = self.send.lock().unwrap_or_else(|e| e.into_inner()).take()?;
            let (tx, rx) = sync_channel::<Request>(MAX_OUT);
            let writer = std::thread::Builder::new()
                .name("accessibility-out".into())
                .spawn(move || rx.into_iter().for_each(send));
            if let Err(e) = writer {
                eprintln!("andruna-compositor: the window is not read: {e}");
                return None;
            }
            s.out = Some(tx);
        }
        // Queued under the lock: before any question that follows.
        if !s.say(Request::Listen { on: true }) {
            return None;
        }
        let (tx, rx) = sync_channel(MAX_EVENTS);
        s.events = Some(tx);
        Some(rx)
    }

    /// Whether the app was told that a client listens.
    pub fn awake(&self) -> bool {
        self.state().events.is_some()
    }

    /// Undoes [`Tree::wake`]: nobody takes the events.
    pub fn sleep(&self) {
        let mut s = self.state();
        s.events = None;
        s.model.clear();
        s.say(Request::Listen { on: false });
    }

    /// Tells the app that nobody listens when nobody did for [`IDLE`];
    /// true when so, or when the window is gone.
    pub fn rest(&self, clients: bool) -> bool {
        let mut s = self.state();
        if !s.gone && (s.used.elapsed() < IDLE || (s.handlers > 0 && clients)) {
            return false;
        }
        if !s.gone && !s.say(Request::Listen { on: false }) {
            return false;
        }
        s.events = None;
        s.model.clear();
        true
    }

    /// A client added or removed a handler of events.
    pub fn handler(&self, added: bool) {
        let mut s = self.state();
        s.handlers = if added {
            s.handlers.saturating_add(1)
        } else {
            s.handlers.saturating_sub(1)
        };
    }

    /// The window is gone: every wait ends, and what elements a client
    /// keeps hold nothing of the window channel.
    pub fn close(&self) {
        self.send.lock().unwrap_or_else(|e| e.into_inner()).take();
        let mut s = self.state();
        s.gone = true;
        s.events = None;
        s.out = None;
        s.model.clear();
        self.answered.notify_all();
    }

    // What the app says.

    pub fn update(&self, u: Update) {
        let now = Instant::now();
        let mut s = self.state();
        let s = &mut *s;
        if s.gone {
            return;
        }
        s.silent[ALL].on = false;
        if matches!(
            u,
            Update::Nodes { .. } | Update::Focus { .. } | Update::Acted { .. }
        ) {
            s.silent[APP].on = false;
        }
        let seq = u.seq();
        let asked = seq.and_then(|q| s.asked.remove(&q));
        let mut done = true;
        match u {
            Update::Windows { windows, .. } => {
                if s.events.is_some() {
                    s.model.set_windows(windows, now);
                }
            }
            Update::Nodes { window, nodes, .. } => {
                let Some((What::Nodes(k), _)) = asked else {
                    return;
                };
                if k.0 == window && s.events.is_some() {
                    s.model.store(Some(k), window, nodes, now);
                }
            }
            Update::Focus { window, nodes, .. } => {
                if s.events.is_some() {
                    let key = nodes.first().map(|n| s.model.key(window, n.id));
                    s.model.store(None, window, nodes, now);
                    s.model.set_focus(key.filter(|_| window >= 0), now);
                }
            }
            Update::Acted { done: d, .. } => done = d,
            Update::Event {
                kind,
                window,
                node,
                text,
            } => {
                let Some(tx) = &s.events else { return };
                let key = (window >= 0).then(|| s.model.key(window, node));
                match (kind, key) {
                    (EventKind::Windows, _) => s.model.windows_changed(),
                    (EventKind::Focused, Some(k)) => {
                        s.model.focus_changed();
                        s.model.changed(k);
                    }
                    (EventKind::Text | EventKind::Selection, Some(k)) => {
                        if !s.model.changed(k) {
                            s.model.changed_below(k);
                        }
                    }
                    (EventKind::Clicked | EventKind::Selected, Some(k)) => {
                        // Its siblings too: another one was selected before.
                        let p = s.model.parent(k).map_or(k, |p| (k.0, p));
                        s.model.changed_below(p);
                    }
                    (EventKind::Content | EventKind::Scrolled, Some(k)) => {
                        s.model.changed_below(k);
                    }
                    _ => {}
                }
                let _ = tx.try_send(Event { kind, key, text });
                return;
            }
        }
        if let (Some(q), Some((_, true))) = (seq, asked) {
            s.answers.insert(q, done);
            self.answered.notify_all();
        }
    }

    // Questions.

    /// Asks and waits for the answer; an action's success.
    fn ask<'a>(
        &'a self,
        mut s: MutexGuard<'a, State>,
        what: What,
        request: impl FnOnce(u32) -> Request,
    ) -> Result<bool> {
        let who = if what == What::Windows { ALL } else { APP };
        if !(self.may_wait)() {
            return Err(Fault::Timeout);
        }
        let silent = s.silent[ALL].on || s.silent[who].on;
        let now = Instant::now();
        let until = now + self.patience;
        let until = UNTIL.get().map_or(until, |u| u.min(until));
        if until <= now {
            return Err(Fault::Timeout);
        }
        if silent {
            // Asked all the same now and then: the answer is kept, and
            // says that it answers again. An action is not done late.
            let p = &mut s.silent[who].probed;
            if what == What::Act || p.is_some_and(|at| at.elapsed() < PROBE) {
                return Err(Fault::Timeout);
            }
            *p = Some(Instant::now());
        }
        if let Some(early) = now.checked_sub(PACE * BURST) {
            s.next = s.next.max(early);
        }
        let turn = s.next.saturating_duration_since(now);
        // The time the app itself has for the answer.
        let given = until.saturating_duration_since(now + turn);
        if turn >= until.saturating_duration_since(now) || (silent && !turn.is_zero()) {
            return Err(Fault::Timeout);
        }
        s.next += PACE;
        if !turn.is_zero() {
            drop(s);
            std::thread::sleep(turn);
            s = self.state();
            if s.gone {
                return Err(Fault::Gone);
            }
        }
        s.seq = s.seq.wrapping_add(1);
        let seq = s.seq;
        while s.asked.len() >= MAX_ASKED {
            let oldest = s.asked.iter().find(|(_, (_, w))| !w).map(|(q, _)| *q);
            match oldest {
                Some(q) => s.asked.remove(&q),
                // As many calls wait: this one does not.
                None => return Err(Fault::Timeout),
            };
        }
        if !s.say(request(seq)) {
            return Err(Fault::Timeout);
        }
        s.asked.insert(seq, (what, !silent));
        if silent {
            return Err(Fault::Timeout);
        }
        loop {
            if let Some(done) = s.answers.remove(&seq) {
                return Ok(done);
            }
            if s.gone {
                return Err(Fault::Gone);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if let Some(a) = s.asked.get_mut(&seq) {
                    a.1 = false;
                }
                // One that had little time left does not make the app silent.
                if given >= self.patience / 2 {
                    s.silent[who] = Silence {
                        on: true,
                        probed: Some(Instant::now()),
                    };
                }
                return Err(Fault::Timeout);
            }
            s = self
                .answered
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The app's shown windows, top first.
    pub fn windows(&self) -> Result<Vec<Window>> {
        let s = self.state();
        if s.gone {
            return Err(Fault::Gone);
        }
        if let Some((w, true)) = s.model.windows(Instant::now()) {
            return Ok(w.to_vec());
        }
        let r = self.ask(s, What::Windows, |seq| Request::Windows { seq });
        let s = self.state();
        match (s.model.windows(Instant::now()), r) {
            (Some((w, _)), _) => Ok(w.to_vec()),
            (None, Err(e)) => Err(e),
            (None, Ok(_)) => Err(Fault::Gone),
        }
    }

    pub fn node(&self, k: Key) -> Result<Arc<Node>> {
        let s = self.state();
        if s.gone {
            return Err(Fault::Gone);
        }
        if let Some((n, true)) = s.model.node(k, Instant::now()) {
            return Ok(n);
        }
        let r = self.ask(s, What::Nodes(k), |seq| Request::Nodes {
            seq,
            window: k.0,
            node: k.1,
        });
        let s = self.state();
        match (s.model.node(k, Instant::now()), r) {
            (Some((n, _)), _) => Ok(n),
            (None, Err(e)) => Err(e),
            (None, Ok(_)) => Err(Fault::Gone),
        }
    }

    /// The node as known now, without asking.
    pub fn known(&self, k: Key) -> Option<Arc<Node>> {
        self.state().model.node(k, Instant::now()).map(|(n, _)| n)
    }

    /// What clients were told of the node and of those below it.
    pub fn told_below(&self, k: Key) -> Vec<(Key, Arc<Node>)> {
        told_below(&self.state().model, k)
    }

    /// Clients are told that the node is `n` now.
    pub fn set_told(&self, k: Key, n: Arc<Node>) {
        self.state().model.set_told(k, n);
    }

    pub fn children(&self, k: Key) -> Result<Vec<Key>> {
        self.node(k)?;
        Ok(self
            .state()
            .model
            .children(k)
            .into_iter()
            .map(|c| (k.0, c))
            .collect())
    }

    /// The node above; `None` for a window's root. A node nobody lists is
    /// taken to be below the root.
    pub fn parent(&self, k: Key) -> Result<Option<Key>> {
        let _within = Within::new(self.patience);
        if k.1 == ROOT_NODE {
            return Ok(None);
        }
        let up = |s: &State| s.model.parent(k).map(|p| (k.0, p));
        if let Some(p) = up(&self.state()) {
            return Ok(Some(p));
        }
        let said = self.node(k)?.parent;
        // Its parent's list says whether it is there; so does the root's.
        for p in [said, ROOT_NODE] {
            if p != 0 && p != k.1 {
                match self.node((k.0, p)) {
                    Ok(_) | Err(Fault::Gone) => {}
                    Err(e) => return Err(e),
                }
            }
            if let Some(p) = up(&self.state()) {
                return Ok(Some(p));
            }
        }
        Ok(Some((k.0, ROOT_NODE)))
    }

    /// The node with the input focus.
    pub fn focus(&self) -> Result<Option<Key>> {
        let _within = Within::new(self.patience);
        let s = self.state();
        if s.gone {
            return Err(Fault::Gone);
        }
        if let Some(f) = s.model.focus(Instant::now()) {
            return Ok(f);
        }
        self.ask(s, What::Focus, |seq| Request::Focus { seq })?;
        let Some(k) = self.state().model.focus(Instant::now()).flatten() else {
            return Ok(None);
        };
        // The focus can be the first thing asked of the window, or its root.
        if !self.state().model.root_known(k.0) {
            self.node((k.0, ROOT_NODE))?;
            let mut s = self.state();
            let k = s.model.key(k.0, k.1);
            s.model.set_focus(Some(k), Instant::now());
            return Ok(Some(k));
        }
        Ok(Some(k))
    }

    /// Does something to a node; false when the app did not do it.
    pub fn act(&self, k: Key, action: Action) -> Result<bool> {
        let s = self.state();
        if s.gone {
            return Err(Fault::Gone);
        }
        let done = self.ask(s, What::Act, |seq| Request::Act {
            seq,
            window: k.0,
            node: k.1,
            action,
        })?;
        // What it changed may come before the event that says so.
        let mut s = self.state();
        let around = s.model.parent(k).map_or(k, |p| (k.0, p));
        s.model.changed_below(around);
        s.model.focus_changed();
        Ok(done)
    }

    // What is told of a node.

    /// The node's name: what it says, its label, what is below it.
    pub fn name(&self, k: Key, n: &Node) -> String {
        let _within = Within::new(self.patience);
        let own = describe::own_name(n).trim();
        if !own.is_empty() {
            return own.to_string();
        }
        if n.labeled_by != 0
            && let Ok(l) = self.node((k.0, n.labeled_by))
        {
            let l = describe::own_name(&l).trim();
            if !l.is_empty() {
                return l.to_string();
            }
        }
        if describe::named_by_children(n) {
            let s = self.words_below(k);
            if !s.is_empty() {
                return s;
            }
        }
        let last = describe::last_name(n).trim();
        if last.is_empty() && k.1 == ROOT_NODE {
            return self
                .state()
                .model
                .windows(Instant::now())
                .and_then(|(w, _)| w.iter().find(|w| w.id == k.0))
                .map(|w| w.title.clone())
                .unwrap_or_default();
        }
        last.to_string()
    }

    fn words_below(&self, k: Key) -> String {
        let mut out = String::new();
        let mut next: Vec<Key> = self.children(k).unwrap_or_default();
        next.reverse();
        let mut left = NAME_NODES;
        while let Some(c) = next.pop() {
            if left == 0 || out.len() >= NAME_CHARS {
                break;
            }
            left -= 1;
            let Ok(n) = self.node(c) else { continue };
            if describe::invokes(&n) || describe::toggles(&n) {
                // Has a name of its own.
                continue;
            }
            let own = describe::own_name(&n).trim();
            if own.is_empty() {
                next.extend(self.children(c).unwrap_or_default().into_iter().rev());
            } else {
                if !out.is_empty() {
                    out.push_str(", ");
                }
                out.extend(own.chars().take(NAME_CHARS));
            }
        }
        out
    }

    // Where.

    /// Where the app's content is in the window's client area, and the
    /// size of an app pixel there.
    pub fn set_content(&self, content: Rect, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        *self.place.lock().unwrap_or_else(|e| e.into_inner()) = (content, scale);
    }

    /// Bounds the app told, in client coordinates.
    pub fn to_client(&self, b: Bounds) -> Rect {
        let (content, scale) = *self.place.lock().unwrap_or_else(|e| e.into_inner());
        let at = |v: i32, origin: i32| {
            let v = (f64::from(v) * f64::from(scale)).round() as i32;
            v.saturating_add(origin)
        };
        let (l, t) = (at(b.left, content.left), at(b.top, content.top));
        Rect::new(
            l,
            t,
            at(b.right, content.left).max(l),
            at(b.bottom, content.top).max(t),
        )
    }

    /// The node at a point of the client area.
    pub fn hit(&self, x: i32, y: i32) -> Result<Option<Key>> {
        let _within = Within::new(self.patience);
        let inside = |b: &Bounds| self.to_client(*b).contains(x, y);
        let Some(w) = self.windows()?.into_iter().find(|w| inside(&w.bounds)) else {
            return Ok(None);
        };
        let mut at = (w.id, ROOT_NODE);
        for _ in 0..model::MAX_DEPTH {
            let Ok(children) = self.children(at) else {
                break;
            };
            // The last one is drawn on top.
            let under = children.into_iter().rev().find(|c| {
                self.node(*c).is_ok_and(|n| {
                    n.flags & andruna_ipc::accessibility::flag::VISIBLE != 0 && inside(&n.bounds)
                })
            });
            match under {
                Some(c) => at = c,
                None => break,
            }
        }
        Ok(Some(at))
    }
}

/// What clients were told of the node and of what is known below it.
fn told_below(m: &Model, k: Key) -> Vec<(Key, Arc<Node>)> {
    let mut out = Vec::new();
    let mut next = vec![k];
    while let Some(k) = next.pop() {
        if out.len() >= MAX_COMPARED {
            break;
        }
        if let Some(n) = m.told(k) {
            out.push((k, n));
            next.extend(m.children(k).into_iter().map(|c| (k.0, c)));
        }
    }
    out
}

/// What changed in a node, for the events UI Automation has for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Name,
    Value,
    Toggle,
    Selected,
    Expanded,
    Range,
    Enabled,
    Status,
    Children,
}

pub fn changes(old: &Node, new: &Node) -> Vec<Change> {
    use andruna_ipc::accessibility::flag;
    let mut v = Vec::new();
    let mut add = |on: bool, c: Change| {
        if on {
            v.push(c);
        }
    };
    add(
        describe::own_name(old) != describe::own_name(new),
        Change::Name,
    );
    add(
        describe::kind(new) == describe::Kind::Edit && describe::value(old) != describe::value(new),
        Change::Value,
    );
    add(
        describe::toggles(new) && old.checked != new.checked,
        Change::Toggle,
    );
    add(
        describe::selected(old) != describe::selected(new),
        Change::Selected,
    );
    add(
        describe::expands(new) && describe::expanded(old) != describe::expanded(new),
        Change::Expanded,
    );
    add(
        old.range.map(|r| r.current) != new.range.map(|r| r.current),
        Change::Range,
    );
    add(
        (old.flags ^ new.flags) & flag::ENABLED != 0,
        Change::Enabled,
    );
    add(old.state != new.state, Change::Status);
    add(old.children != new.children, Change::Children);
    v
}

#[cfg(test)]
mod tests;
