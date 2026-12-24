//! Files and text dragged from Windows onto an app's window (ADR 0241).
//!
//! Only sysd receives the drag: while one is under way, a window of sysd's
//! lies over the app's ([`win`]) and is the drop target, whoever owns the
//! app's window (ADR 0172). The app's process never sees the dragged data
//! object and cannot claim a file: sysd takes the paths from the program
//! that drags, once it checked that program's token ([`Source`]).
//!
//! [`Drags`] turns what the drop target is told into the notices the system
//! server makes Android's `DragEvent`s of ([`DragStep`]):
//!
//! - while the drag is over the window, the MIME types and the position;
//! - at the drop, the text, or a document address per file. The documents
//!   are granted read-only to the system ([`HOLDER`]), not to the app: the
//!   app reads them once it asked for the drop's permissions
//!   (`requestDragAndDropPermissions`), for as long as it holds those.
//!
//! What Windows shows at the pointer follows the views: copy while one
//! takes the drop, else the sign that nothing does; and without a taker the
//! drop is not made at all, as OLE does it.
//!
//! What an app drags itself (`View.startDragAndDrop`, ADR 0274) stays in its
//! window and goes the same way to the system server, which asked for it
//! ([`Drags::start`]) and knows what is dragged: here are only the pointer's
//! steps, from the window's compositor ([`Windows`]).

pub mod win;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use andruna_ipc::PickerMode;
use andruna_ipc::broker::{Clip, ClipItem, DragStep, Notice, OWN_DRAG};

use crate::clipboard::{Content, clip_of};
use crate::documents::{Documents, mime};
use crate::task_windows::WindowKey;
use crate::{info, warn};

/// The package that holds the grants of dropped files: the system. No app
/// can have this name (it has one segment).
pub const HOLDER: &str = "android";

/// The most files of one drag; one with more is not taken.
pub const MAX_FILES: usize = 500;
/// The longest text or HTML of a drag, in UTF-16 units: a `DragEvent` is
/// one Binder transaction.
pub const MAX_TEXT: usize = 100_000;
/// How long a drag that came over a window counts as taken without an
/// answer: the views hear of it only now.
const ANSWER: Duration = Duration::from_millis(300);

/// The security token of the program that drags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub app_container: bool,
    /// The integrity level's RID (0x2000: medium).
    pub integrity: u32,
}

impl Source {
    /// Whether the program has the user's rights itself. One without them
    /// (an app in its container, a sandboxed process) could name a file it
    /// may not read and get it opened by sysd.
    pub fn trusted(&self) -> bool {
        !self.app_container && self.integrity >= 0x2000
    }
}

/// What is dragged, as sysd takes it: files, or else text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offer {
    pub files: Vec<PathBuf>,
    pub text: Option<String>,
    /// CF_HTML bytes.
    pub html: Option<Vec<u8>>,
}

impl Offer {
    /// The clip an app is shown of it, without items; or why the drag is not
    /// taken. `is_folder` looks at the disk.
    fn describe(&self, is_folder: impl Fn(&Path) -> bool) -> Result<Clip, &'static str> {
        if self.files.is_empty() {
            let mut clip = self.text_clip()?;
            clip.items.clear();
            return Ok(clip);
        }
        if self.files.len() > MAX_FILES {
            return Err("too many files");
        }
        let mut clip = Clip::default();
        for f in &self.files {
            if !f.is_absolute() {
                return Err("a file without a path");
            }
            // Android has no address of a folder that a drop could give
            // with what is in it; nothing is left out silently.
            if is_folder(f) {
                return Err("a folder");
            }
            let name = f.file_name().unwrap_or_default().to_string_lossy();
            let mime = mime::for_name(&name);
            if !clip.mime_types.iter().any(|m| m == mime) {
                clip.mime_types.push(mime.to_string());
            }
        }
        Ok(clip)
    }

    fn text_clip(&self) -> Result<Clip, &'static str> {
        let long = |t: &str| t.encode_utf16().count() > MAX_TEXT;
        let content = Content {
            text: self.text.clone(),
            html: self.html.clone(),
            ..Content::default()
        };
        let mut clip = clip_of(0, &content, false).ok_or("nothing an app can take")?;
        for i in &mut clip.items {
            if i.text.as_deref().is_some_and(long) {
                return Err("the text is too long");
            }
            if i.html.as_deref().is_some_and(long) {
                if i.text.as_deref().is_none_or(str::is_empty) {
                    return Err("the text is too long");
                }
                // The plain text is the whole content.
                i.html = None;
                clip.mime_types.retain(|m| m != "text/html");
            }
        }
        Ok(clip)
    }
}

/// What an app drags itself, as `Call::DragStart` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnDrag {
    /// The Android device and pointer id whose gesture drags.
    pub device: i32,
    pub pointer: i32,
    /// The app's surface with the picture shown at the pointer; 0: none.
    pub shadow: u64,
    /// That picture's pixel at the pointer.
    pub hot: (i32, i32),
    /// The picture's opacity.
    pub per_mille: u16,
}

/// The windows apps drag in: the window manager's.
pub trait Windows: Send + Sync {
    /// The pointer that is down in `window` drags from now on;
    /// returns where it is, or `None` when there is no drag. The drag's
    /// steps go to [`Drags::own`], also before this returns.
    fn start_drag(&self, window: &WindowKey, drag: u64, d: &OwnDrag) -> Option<(i32, i32)>;
    /// The drag is over: its picture goes.
    fn end_drag(&self, drag: u64);
    /// Every drag is over.
    fn end_drags(&self);
}

/// Where notices go: the broker channel.
pub type Sink = Arc<dyn Fn(Notice) + Send + Sync>;

/// The window the drag is over.
struct Over {
    window: WindowKey,
    since: Instant,
    /// Whether a view takes the drop, once the app answered.
    answer: Option<bool>,
    at: (i32, i32),
}

impl Over {
    fn taken(&self, now: Instant) -> bool {
        self.answer
            .unwrap_or_else(|| now.duration_since(self.since) < ANSWER)
    }
}

/// One drag, from when it first came over an app's window.
struct Current {
    id: u64,
    /// The windows that were told of it and not yet of its end.
    told: Vec<WindowKey>,
    over: Option<Over>,
}

#[derive(Default)]
struct State {
    current: Option<Current>,
    last_id: u64,
    sink: Option<Sink>,
}

/// The drags over apps' windows.
pub struct Drags {
    documents: Arc<Documents>,
    state: Mutex<State>,
    /// To the thread that sends: Windows' drag waits for nothing.
    queue: Mutex<Sender<Notice>>,
    windows: Mutex<Option<Weak<dyn Windows>>>,
}

impl Drags {
    pub fn new(documents: Arc<Documents>) -> Arc<Self> {
        let (tx, rx) = channel();
        let me = Arc::new(Self {
            documents,
            state: Mutex::default(),
            queue: Mutex::new(tx),
            windows: Mutex::new(None),
        });
        let weak = Arc::downgrade(&me);
        let sent = std::thread::Builder::new()
            .name("drag-notices".into())
            .spawn(move || {
                let mut ahead = None;
                while let Some(n) = next(&rx, &mut ahead) {
                    let Some(me) = weak.upgrade() else { return };
                    let sink = me.lock().sink.clone();
                    if let Some(s) = sink {
                        s(n);
                    }
                }
            });
        if let Err(e) = sent {
            warn!("drag_notices_failed", error = e);
        }
        me
    }

    /// Sends notices to `sink`, a new system server's; none: there is none,
    /// and drags are not taken. The apps' own drags end with the system
    /// server that started them.
    pub fn set_sink(&self, sink: Option<Sink>) {
        let gone = sink.is_none();
        let mut s = self.lock();
        s.sink = sink;
        s.current = None;
        drop(s);
        if gone && let Some(w) = self.windows() {
            w.end_drags();
        }
    }

    /// The windows apps drag in.
    pub fn set_windows(&self, windows: Weak<dyn Windows>) {
        *self.windows.lock().unwrap_or_else(|e| e.into_inner()) = Some(windows);
    }

    fn windows(&self) -> Option<Arc<dyn Windows>> {
        self.windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .upgrade()
    }

    /// The app of `window` drags something of its own, which the system server calls
    /// `drag`. Returns where the pointer is, or `None` when there is no
    /// drag.
    pub fn start(&self, window: &WindowKey, drag: u64, d: &OwnDrag) -> Option<(i32, i32)> {
        if drag < OWN_DRAG {
            return None;
        }
        self.windows()?.start_drag(window, drag, d)
    }

    /// The system server ended the drag `drag`, or its app did.
    pub fn finish(&self, drag: u64) {
        if let Some(w) = self.windows() {
            w.end_drag(drag);
        }
    }

    /// The pointer of the own drag of `window`'s app, `drag` did `step`.
    pub fn own(&self, drag: u64, window: &WindowKey, step: DragStep) {
        self.send(drag, window, step);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, drag: u64, window: &WindowKey, step: DragStep) {
        let _ = self
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(Notice::Drag {
                drag,
                package: window.package.clone(),
                process: window.process.clone(),
                window: window.number,
                step,
            });
    }

    /// The drag came over `window` at `at` (the app's pixels).
    /// Returns whether it is taken there.
    pub fn enter(
        &self,
        window: &WindowKey,
        source: Option<Source>,
        offer: &Offer,
        at: (i32, i32),
    ) -> bool {
        self.left(None);
        let clip = match check(source, offer) {
            Ok(c) => c,
            Err(why) => {
                info!("drag_refused", package = window.package, reason = why);
                return false;
            }
        };
        let mut s = self.lock();
        if s.sink.is_none() {
            return false;
        }
        if s.current.is_none() {
            // Not a number an earlier sysd used.
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            s.last_id = now.max(s.last_id + 1);
            s.current = Some(Current {
                id: s.last_id,
                told: Vec::new(),
                over: None,
            });
        }
        let Some(c) = &mut s.current else {
            return false;
        };
        if !c.told.iter().any(|p| p == window) {
            c.told.push(window.clone());
        }
        c.over = Some(Over {
            window: window.clone(),
            since: Instant::now(),
            answer: None,
            at,
        });
        let id = c.id;
        drop(s);
        let (x, y) = at;
        self.send(id, window, DragStep::Enter { x, y, clip });
        true
    }

    /// The drag is at `at` over `window`, which it entered.
    /// Returns whether a view there takes it.
    pub fn over(&self, window: &WindowKey, at: (i32, i32)) -> bool {
        let mut s = self.lock();
        let Some((id, o)) = s
            .current
            .as_mut()
            .and_then(|c| c.over.as_mut().map(|o| (c.id, o)))
            .filter(|(_, o)| o.window == *window)
        else {
            return false;
        };
        let taken = o.taken(Instant::now());
        if o.at != at {
            o.at = at;
            drop(s);
            self.send(id, window, DragStep::Move { x: at.0, y: at.1 });
        }
        taken
    }

    /// The drag left `window`.
    pub fn leave(&self, window: &WindowKey) {
        self.left(Some(window));
    }

    /// It left the window it was over, when that is `window` or any.
    fn left(&self, window: Option<&WindowKey>) {
        let mut s = self.lock();
        if let Some(c) = &mut s.current
            && let Some(o) = c.over.take_if(|o| window.is_none_or(|w| o.window == *w))
        {
            let id = c.id;
            drop(s);
            self.send(id, &o.window, DragStep::Leave);
        }
    }

    /// The drop, at `at` over `window`, which the drag entered:
    /// `offer` is what the program gives now (one that packs files makes
    /// them only here). Returns whether the app got it.
    pub fn drop_at(
        &self,
        window: &WindowKey,
        source: Option<Source>,
        offer: &Offer,
        at: (i32, i32),
    ) -> bool {
        let id = {
            let mut s = self.lock();
            let Some(c) = &mut s.current else {
                return false;
            };
            if c.over.take_if(|o| o.window == *window).is_none() {
                return false;
            }
            c.told.retain(|p| p != window);
            c.id
        };
        match self.dropped_clip(source, offer) {
            Ok(clip) => {
                info!(
                    "drag_dropped",
                    package = window.package,
                    files = offer.files.len(),
                    items = clip.items.len()
                );
                let (x, y) = at;
                self.send(id, window, DragStep::Drop { x, y, clip });
                true
            }
            Err(why) => {
                warn!("drop_failed", package = window.package, error = why);
                self.send(id, window, DragStep::End);
                false
            }
        }
    }

    fn dropped_clip(&self, source: Option<Source>, offer: &Offer) -> Result<Clip, String> {
        let mut clip = check(source, offer)?;
        if offer.files.is_empty() {
            return Ok(offer.text_clip()?);
        }
        let docs = self
            .documents
            .grant_paths(HOLDER, PickerMode::Open, &[], &offer.files, false)
            .map_err(|e| e.to_string())?;
        if docs.len() != offer.files.len() {
            return Err("a file was not granted".into());
        }
        clip.items = docs
            .into_iter()
            .map(|d| ClipItem {
                uri: Some(d.uri),
                ..ClipItem::default()
            })
            .collect();
        Ok(clip)
    }

    /// The drag is over: the apps it was not dropped on hear its end.
    pub fn end(&self) {
        self.left(None);
        let current = self.lock().current.take();
        if let Some(c) = current {
            for p in &c.told {
                self.send(c.id, p, DragStep::End);
            }
        }
    }

    /// Whether the drag is over a window: a leave or a drop is to come.
    pub fn is_over(&self) -> bool {
        self.lock()
            .current
            .as_ref()
            .is_some_and(|c| c.over.is_some())
    }

    /// A view of `package` takes, or no longer takes, the drag `drag`.
    pub fn accept(&self, package: &str, drag: u64, on: bool) {
        if let Some(c) = &mut self.lock().current
            && c.id == drag
            && let Some(o) = &mut c.over
            && o.window.package == package
        {
            o.answer = Some(on);
        }
    }
}

fn check(source: Option<Source>, offer: &Offer) -> Result<Clip, &'static str> {
    match source {
        Some(s) if s.trusted() => offer.describe(Path::is_dir),
        Some(_) => Err("dragged by a program without the user's rights"),
        None => Err("dragged by an unknown program"),
    }
}

/// The next notice to send: of a drag's moves in a row over one app only
/// the last. `ahead` keeps the one read after them.
fn next(rx: &Receiver<Notice>, ahead: &mut Option<Notice>) -> Option<Notice> {
    /// The drag, the process and its window, of a move.
    fn moves(n: &Notice) -> Option<(u64, &str, &str, u32)> {
        match n {
            Notice::Drag {
                drag,
                package,
                process,
                window,
                step: DragStep::Move { .. },
            } => Some((*drag, package, process, *window)),
            _ => None,
        }
    }
    let mut n = match ahead.take() {
        Some(n) => n,
        None => rx.recv().ok()?,
    };
    while moves(&n).is_some() {
        match rx.try_recv() {
            Ok(later) if moves(&later) == moves(&n) => n = later,
            Ok(later) => {
                *ahead = Some(later);
                break;
            }
            Err(_) => break,
        }
    }
    Some(n)
}

#[cfg(test)]
mod tests;
