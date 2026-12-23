//! The clipboard service: Android's `ClipboardManager` on the Windows
//! clipboard (D-18, ADR 0073).
//!
//! There is one clipboard, Windows'. What an app sets
//! ([`Clipboard::set`]) goes on it in Windows formats, so any Windows
//! program can paste it, and Windows clipboard history records it as any
//! copy (a clip marked sensitive, `ClipDescription.EXTRA_IS_SENSITIVE`,
//! is kept out of history and cloud clipboard). What a Windows program
//! copies is what apps read ([`Clipboard::get`]). Reading never changes
//! the clipboard.
//!
//! | Android `ClipData.Item` | Windows |
//! | --- | --- |
//! | text (all items, one per line) | `CF_UNICODETEXT` |
//! | HTML text (first item) | `HTML Format` |
//! | URI (no text) | `CF_UNICODETEXT` (the URI as text) |
//! | image (an image URI the system server read) | `PNG` and `CF_DIB` |
//!
//! From Windows, text and HTML become one item; an image (`PNG`, else
//! `CF_DIB`) becomes an item whose URI is
//! `content://org.andruna.clipboard/image/<sequence>`, opened with
//! [`Clipboard::open_image`]. Files copied in Explorer are not offered
//! (dragging them onto the app gives them to it, ADR 0241).
//!
//! While the Windows clipboard still holds what an app set (the same
//! sequence number), readers get the app's `ClipData` itself, with its
//! label, MIME types and items as set.
//!
//! Privacy, as Android 10 and later: an app reads the clipboard
//! (`getPrimaryClip`, `getPrimaryClipDescription`, `hasPrimaryClip`)
//! only while it has the focus, that is while its window is the
//! foreground window; otherwise it sees an empty clipboard. Writing is
//! allowed in the background. Change listeners are told only when their
//! app has the focus at the time of the change. The "pasted from" notice
//! of Android 12 is not shown yet.

pub mod html;
mod win;

use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use andruna_ipc::broker::{CLIPBOARD_AUTHORITY, Caller, Clip, ClipItem};

use crate::{info, warn};
pub use win::Content;

/// Who has the focus: whether a package's window is the foreground one.
pub type Focus = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// [`Focus`], shared with callers that run it outside the lock.
type SharedFocus = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Where change notices go (the broker channel's `ClipChanged`).
pub type NoticeSink = Box<dyn Fn(Vec<Caller>) + Send + Sync>;

/// The clipboard sysd reads and writes: Windows' in the product.
pub trait Backend: Send + Sync {
    /// The current sequence number.
    fn sequence(&self) -> u32;
    fn read(&self) -> io::Result<(u32, Content)>;
    /// Replaces the content; returns the new sequence number.
    fn write(&self, c: &Content) -> io::Result<u32>;
    fn clear(&self) -> io::Result<u32>;
    /// Calls `f` with the sequence number after each change.
    fn watch(&self, f: Arc<dyn Fn(u32) + Send + Sync>) -> io::Result<()>;
    /// PNG of an image read from the clipboard.
    fn png_of(&self, c: &Content) -> Option<Vec<u8>> {
        c.png.clone()
    }
    /// `PNG` and `CF_DIB` of an image an app set.
    fn image_formats(&self, bytes: &[u8], mime: &str) -> io::Result<(Vec<u8>, Vec<u8>)>;
}

type OnChange = Arc<dyn Fn(u32) + Send + Sync>;

/// The Windows clipboard.
#[derive(Default)]
pub struct WindowsClipboard {
    monitor: Mutex<Option<win::Monitor>>,
    on_change: Arc<Mutex<Option<OnChange>>>,
}

impl WindowsClipboard {
    /// The owner window, starting the monitor on first use.
    fn owner(&self) -> io::Result<isize> {
        let mut m = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
        if m.is_none() {
            let cb = self.on_change.clone();
            let f: OnChange = Arc::new(move |seq| {
                let cb = cb.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(cb) = cb {
                    cb(seq);
                }
            });
            *m = Some(win::Monitor::start(f)?);
        }
        Ok(m.as_ref().map_or(0, win::Monitor::hwnd))
    }
}

impl Backend for WindowsClipboard {
    fn sequence(&self) -> u32 {
        win::sequence()
    }
    fn read(&self) -> io::Result<(u32, Content)> {
        win::read()
    }
    fn write(&self, c: &Content) -> io::Result<u32> {
        win::write(self.owner()?, c)
    }
    fn clear(&self) -> io::Result<u32> {
        win::clear(self.owner()?)
    }
    fn watch(&self, f: Arc<dyn Fn(u32) + Send + Sync>) -> io::Result<()> {
        *self.on_change.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
        self.owner().map(|_| ())
    }
    fn png_of(&self, c: &Content) -> Option<Vec<u8>> {
        win::to_png(c)
    }
    fn image_formats(&self, bytes: &[u8], mime: &str) -> io::Result<(Vec<u8>, Vec<u8>)> {
        win::to_formats(bytes, mime.eq_ignore_ascii_case("image/png"))
    }
}

/// Why a clipboard call failed.
#[derive(Debug)]
pub enum ClipError {
    /// The caller may not read the clipboard now (not focused), or the
    /// URI is not current clipboard content.
    Denied,
    NotFound,
    Io(io::Error),
}

impl std::fmt::Display for ClipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied => f.write_str("the app may not read the clipboard now"),
            Self::NotFound => f.write_str("no such clipboard content"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

#[derive(Default)]
struct State {
    /// The clip an app set, with the sequence number of that write.
    ours: Option<(u32, Clip)>,
    /// The last clip read from Windows: sequence, clip, image PNG.
    seen: Option<(u32, Option<Clip>, Option<Vec<u8>>)>,
    watchers: Vec<Caller>,
    /// The last sequence number listeners were told about.
    notified: u32,
}

/// The clipboard service of one sysd.
pub struct Clipboard {
    backend: Box<dyn Backend>,
    focus: Mutex<SharedFocus>,
    images: PathBuf,
    state: Mutex<State>,
    notice: Mutex<Option<NoticeSink>>,
    watching: std::sync::Once,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The URI of the image of clipboard content `seq`.
pub fn image_uri(seq: u32) -> String {
    format!("content://{CLIPBOARD_AUTHORITY}/image/{seq}")
}

/// The Android clip of Windows clipboard content.
pub fn clip_of(seq: u32, c: &Content, has_image: bool) -> Option<Clip> {
    let html = c.html.as_deref().and_then(html::decode);
    let mut items = Vec::new();
    let mut mime_types = Vec::new();
    if c.text.is_some() || html.is_some() {
        mime_types.push("text/plain".to_string());
        if html.is_some() {
            mime_types.push("text/html".to_string());
        }
        items.push(ClipItem {
            // Android requires text with HTML.
            text: Some(c.text.clone().unwrap_or_default()),
            html,
            uri: None,
            image: None,
        });
    }
    if has_image {
        mime_types.push("image/png".to_string());
        items.push(ClipItem {
            uri: Some(image_uri(seq)),
            ..ClipItem::default()
        });
    }
    if items.is_empty() {
        return None;
    }
    Some(Clip {
        label: String::new(),
        mime_types,
        sensitive: c.sensitive,
        timestamp_ms: now_ms(),
        source: String::new(),
        items,
    })
}

impl Clipboard {
    /// The service on `backend`; image files go to `images`
    /// (`<root>\cache\clipboard`). No app has the focus until
    /// [`Clipboard::set_focus`].
    pub fn new(backend: Box<dyn Backend>, images: PathBuf) -> Self {
        Self {
            backend,
            focus: Mutex::new(Arc::new(|_| false)),
            images,
            state: Mutex::new(State::default()),
            notice: Mutex::new(None),
            watching: std::sync::Once::new(),
        }
    }

    /// On the Windows clipboard.
    pub fn windows(images: PathBuf) -> Self {
        Self::new(Box::new(WindowsClipboard::default()), images)
    }

    pub fn set_focus(&self, f: Focus) {
        *self.focus.lock().unwrap_or_else(|e| e.into_inner()) = Arc::from(f);
    }

    pub fn set_notice_sink(&self, f: NoticeSink) {
        *self.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn focused(&self, package: &str) -> bool {
        let f = self.focus.lock().unwrap_or_else(|e| e.into_inner()).clone();
        f(package)
    }

    /// `setPrimaryClip`.
    pub fn set(&self, caller: &Caller, mut clip: Clip) -> Result<(), ClipError> {
        let mut texts = Vec::new();
        for i in &clip.items {
            if let Some(t) = i.text.as_ref().or(i.uri.as_ref()) {
                texts.push(t.clone());
            }
        }
        let mut c = Content {
            text: (!texts.is_empty()).then(|| texts.join("\n")),
            html: clip
                .items
                .first()
                .and_then(|i| i.html.as_deref())
                .map(html::encode),
            sensitive: clip.sensitive,
            ..Content::default()
        };
        if let Some(img) = clip.items.iter().find_map(|i| i.image.as_ref()) {
            match self.backend.image_formats(&img.bytes, &img.mime_type) {
                Ok((png, dib)) => {
                    c.png = Some(png);
                    c.dib = Some(dib);
                }
                Err(e) => warn!(
                    "clipboard_image_refused",
                    package = caller.package,
                    error = e
                ),
            }
        }
        // Images travel once; readers get the item's URI.
        for i in &mut clip.items {
            i.image = None;
        }
        clip.timestamp_ms = now_ms();
        clip.source = caller.package.clone();
        let seq = self.backend.write(&c).map_err(ClipError::Io)?;
        info!(
            "clipboard_set",
            package = caller.package,
            items = clip.items.len(),
            sensitive = clip.sensitive
        );
        self.lock().ours = Some((seq, clip));
        self.changed(seq);
        Ok(())
    }

    /// The current clip, as an app sees it (no focus check).
    fn current(&self) -> Result<Option<Clip>, ClipError> {
        let seq = self.backend.sequence();
        {
            let s = self.lock();
            if let Some((sq, c)) = &s.ours
                && *sq == seq
            {
                return Ok(Some(c.clone()));
            }
            if let Some((sq, c, _)) = &s.seen
                && *sq == seq
            {
                return Ok(c.clone());
            }
        }
        let (seq, content) = self.backend.read().map_err(ClipError::Io)?;
        let png = if content.png.is_some() || content.dib.is_some() {
            self.backend.png_of(&content)
        } else {
            None
        };
        let clip = clip_of(seq, &content, png.is_some());
        let mut s = self.lock();
        // What sysd wrote and read back is the app's clip.
        if let Some((sq, c)) = &s.ours
            && *sq == seq
        {
            return Ok(Some(c.clone()));
        }
        s.seen = Some((seq, clip.clone(), png));
        Ok(clip)
    }

    /// `getPrimaryClip`: `None` when the clipboard is empty, holds
    /// nothing an app can read, or the caller does not have the focus.
    pub fn get(&self, caller: &Caller) -> Result<Option<Clip>, ClipError> {
        if !self.focused(&caller.package) {
            info!("clipboard_read_denied", package = caller.package);
            return Ok(None);
        }
        self.current()
    }

    /// `getPrimaryClipDescription`: the clip without its items.
    pub fn description(&self, caller: &Caller) -> Result<Option<Clip>, ClipError> {
        Ok(self.get(caller)?.map(|mut c| {
            c.items.clear();
            c
        }))
    }

    /// `hasPrimaryClip` and `hasClipboardText` (the first item has text).
    pub fn has(&self, caller: &Caller) -> Result<(bool, bool), ClipError> {
        if !self.focused(&caller.package) {
            return Ok((false, false));
        }
        Ok(match self.current()? {
            Some(c) => {
                let text = c
                    .items
                    .first()
                    .is_some_and(|i| i.text.as_ref().is_some_and(|t| !t.is_empty()));
                (true, text)
            }
            None => (false, false),
        })
    }

    /// `clearPrimaryClip`.
    pub fn clear(&self, caller: &Caller) -> Result<(), ClipError> {
        let seq = self.backend.clear().map_err(ClipError::Io)?;
        info!("clipboard_cleared", package = caller.package);
        self.lock().ours = None;
        self.changed(seq);
        Ok(())
    }

    /// `addPrimaryClipChangedListener` (`on`) and its removal; the first
    /// watcher starts the monitor of Windows changes.
    pub fn watch(self: &Arc<Self>, caller: &Caller, on: bool) -> Result<(), ClipError> {
        {
            let mut s = self.lock();
            s.watchers.retain(|c| c != caller);
            if on {
                s.watchers.push(caller.clone());
            }
        }
        if on {
            let mut err = None;
            self.watching.call_once(|| {
                let me = Arc::downgrade(self);
                let r = self.backend.watch(Arc::new(move |seq| {
                    if let Some(me) = me.upgrade() {
                        me.changed(seq);
                    }
                }));
                if let Err(e) = r {
                    err = Some(e);
                }
            });
            if let Some(e) = err {
                return Err(ClipError::Io(e));
            }
        }
        Ok(())
    }

    /// A change to sequence `seq` (sysd's own write, or Windows'): the
    /// watchers whose app has the focus are told, once per change.
    pub fn changed(&self, seq: u32) {
        let callers = {
            let mut s = self.lock();
            if s.notified == seq {
                return;
            }
            s.notified = seq;
            s.watchers.clone()
        };
        let told: Vec<Caller> = callers
            .into_iter()
            .filter(|c| self.focused(&c.package))
            .collect();
        if told.is_empty() {
            return;
        }
        if let Some(f) = &*self.notice.lock().unwrap_or_else(|e| e.into_inner()) {
            f(told);
        }
    }

    /// Puts a saved password on the clipboard for the user, out of the
    /// clipboard history and the cloud clipboard (ADR 0208). Returns the
    /// sequence number for [`Clipboard::clear_if`].
    pub fn copy_secret(&self, text: &str) -> io::Result<u32> {
        self.backend.write(&Content {
            text: Some(text.to_string()),
            sensitive: true,
            ..Content::default()
        })
    }

    /// Empties the clipboard if nothing was copied since `seq`.
    pub fn clear_if(&self, seq: u32) -> io::Result<()> {
        if self.backend.sequence() == seq {
            self.backend.clear()?;
        }
        Ok(())
    }

    /// Opens the image of the current clipboard content (its URI from
    /// [`image_uri`]) for reading, for the focused app.
    pub fn open_image(&self, caller: &Caller, uri: &str) -> Result<(File, u64), ClipError> {
        if !self.focused(&caller.package) {
            return Err(ClipError::Denied);
        }
        let seq: u32 = uri
            .strip_prefix(&format!("content://{CLIPBOARD_AUTHORITY}/image/"))
            .and_then(|s| s.parse().ok())
            .ok_or(ClipError::NotFound)?;
        // Refresh what is known of the current content.
        self.current()?;
        let png = {
            let s = self.lock();
            match &s.seen {
                Some((sq, _, Some(png))) if *sq == seq && self.backend.sequence() == seq => {
                    png.clone()
                }
                _ => return Err(ClipError::NotFound),
            }
        };
        fs::create_dir_all(&self.images).map_err(ClipError::Io)?;
        let path = self.images.join(format!("clip-{seq}.png"));
        if !path.is_file() {
            // Older images are no longer on the clipboard.
            if let Ok(rd) = fs::read_dir(&self.images) {
                for e in rd.flatten() {
                    let _ = fs::remove_file(e.path());
                }
            }
            let tmp = path.with_extension("tmp");
            fs::write(&tmp, &png)
                .and_then(|()| fs::rename(&tmp, &path))
                .map_err(ClipError::Io)?;
        }
        let f = File::open(&path).map_err(ClipError::Io)?;
        Ok((f, png.len() as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A clipboard in memory (the privacy and change rules; the Windows
    /// formats are tested on the real clipboard in tests/clipboard.rs).
    #[derive(Default)]
    struct Memory {
        seq: AtomicU32,
        content: Mutex<Content>,
        watch: Mutex<Option<OnChange>>,
    }

    impl Memory {
        fn copy_from_windows(&self, c: Content) {
            *self.content.lock().unwrap() = c;
            let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(f) = self.watch.lock().unwrap().clone() {
                f(seq);
            }
        }
    }

    impl Backend for Arc<Memory> {
        fn sequence(&self) -> u32 {
            self.seq.load(Ordering::SeqCst)
        }
        fn read(&self) -> io::Result<(u32, Content)> {
            Ok((self.sequence(), self.content.lock().unwrap().clone()))
        }
        fn write(&self, c: &Content) -> io::Result<u32> {
            *self.content.lock().unwrap() = c.clone();
            Ok(self.seq.fetch_add(1, Ordering::SeqCst) + 1)
        }
        fn clear(&self) -> io::Result<u32> {
            self.write(&Content::default())
        }
        fn watch(&self, f: Arc<dyn Fn(u32) + Send + Sync>) -> io::Result<()> {
            *self.watch.lock().unwrap() = Some(f);
            Ok(())
        }
        fn image_formats(&self, bytes: &[u8], _: &str) -> io::Result<(Vec<u8>, Vec<u8>)> {
            Ok((bytes.to_vec(), vec![1]))
        }
    }

    fn caller(p: &str) -> Caller {
        Caller {
            uid: 10_001,
            package: p.into(),
            pid: 0,
        }
    }

    type Told = Arc<Mutex<Vec<Vec<Caller>>>>;

    fn setup() -> (Arc<Memory>, Arc<Clipboard>, Told) {
        let m = Arc::new(Memory::default());
        let dir = std::env::temp_dir().join(format!("andruna-clip-unit-{}", std::process::id()));
        let c = Arc::new(Clipboard::new(Box::new(m.clone()), dir));
        c.set_focus(Box::new(|p| p == "a.focused"));
        let told = Arc::new(Mutex::new(Vec::new()));
        let t2 = told.clone();
        c.set_notice_sink(Box::new(move |v| t2.lock().unwrap().push(v)));
        (m, c, told)
    }

    #[test]
    fn only_the_focused_app_reads() {
        let (m, c, _) = setup();
        m.copy_from_windows(Content {
            text: Some("\u{5e9}\u{5dc}\u{5d5}\u{5dd}".into()),
            ..Content::default()
        });
        let clip = c.get(&caller("a.focused")).unwrap().unwrap();
        assert_eq!(
            clip.items[0].text.as_deref(),
            Some("\u{5e9}\u{5dc}\u{5d5}\u{5dd}")
        );
        assert_eq!(clip.mime_types, ["text/plain"]);
        assert_eq!(clip.source, "");
        assert_eq!(c.get(&caller("b.background")).unwrap(), None);
        assert_eq!(c.has(&caller("b.background")).unwrap(), (false, false));
        assert_eq!(c.has(&caller("a.focused")).unwrap(), (true, true));
        assert!(
            c.description(&caller("a.focused"))
                .unwrap()
                .unwrap()
                .items
                .is_empty()
        );
        // Writing in the background is allowed.
        c.set(
            &caller("b.background"),
            Clip {
                label: "l".into(),
                mime_types: vec!["text/uri-list".into()],
                items: vec![ClipItem {
                    uri: Some("https://example.org/\u{5d0}".into()),
                    ..ClipItem::default()
                }],
                ..Clip::default()
            },
        )
        .unwrap();
        // Windows gets the URI as text; the focused app the clip as set.
        assert_eq!(
            m.content.lock().unwrap().text.as_deref(),
            Some("https://example.org/\u{5d0}")
        );
        let got = c.get(&caller("a.focused")).unwrap().unwrap();
        assert_eq!(got.label, "l");
        assert_eq!(got.source, "b.background");
        assert_eq!(got.mime_types, ["text/uri-list"]);
        assert_eq!(c.has(&caller("a.focused")).unwrap(), (true, false));
        // A later Windows copy replaces it.
        m.copy_from_windows(Content::default());
        assert_eq!(c.get(&caller("a.focused")).unwrap(), None);
    }

    #[test]
    fn several_items_html_and_images() {
        let (m, c, _) = setup();
        c.set(
            &caller("a.focused"),
            Clip {
                sensitive: true,
                items: vec![
                    ClipItem {
                        text: Some("one".into()),
                        html: Some("<b>one</b>".into()),
                        ..ClipItem::default()
                    },
                    ClipItem {
                        text: Some("two".into()),
                        image: Some(andruna_ipc::broker::ClipImage {
                            mime_type: "image/png".into(),
                            bytes: vec![0x89, 1, 2],
                        }),
                        ..ClipItem::default()
                    },
                ],
                ..Clip::default()
            },
        )
        .unwrap();
        {
            let w = m.content.lock().unwrap();
            assert_eq!(w.text.as_deref(), Some("one\ntwo"));
            assert_eq!(
                html::decode(w.html.as_ref().unwrap()).as_deref(),
                Some("<b>one</b>")
            );
            assert_eq!(w.png.as_deref(), Some(&[0x89, 1, 2][..]));
            assert!(w.sensitive);
        }
        // The image bytes are not kept in the clip readers get.
        let got = c.get(&caller("a.focused")).unwrap().unwrap();
        assert!(got.items.iter().all(|i| i.image.is_none()));

        // An image copied in Windows is an item with a URI the focused
        // app opens.
        m.copy_from_windows(Content {
            png: Some(vec![9, 8, 7]),
            ..Content::default()
        });
        let clip = c.get(&caller("a.focused")).unwrap().unwrap();
        assert_eq!(clip.mime_types, ["image/png"]);
        let uri = clip.items[0].uri.clone().unwrap();
        let (mut f, n) = c.open_image(&caller("a.focused"), &uri).unwrap();
        assert_eq!(n, 3);
        let mut b = Vec::new();
        io::Read::read_to_end(&mut f, &mut b).unwrap();
        assert_eq!(b, [9, 8, 7]);
        assert!(matches!(
            c.open_image(&caller("b.other"), &uri),
            Err(ClipError::Denied)
        ));
        m.copy_from_windows(Content::default());
        assert!(matches!(
            c.open_image(&caller("a.focused"), &uri),
            Err(ClipError::NotFound)
        ));
    }

    #[test]
    fn listeners_are_told_while_focused_once_per_change() {
        let (m, c, told) = setup();
        c.watch(&caller("a.focused"), true).unwrap();
        c.watch(&caller("b.background"), true).unwrap();
        m.copy_from_windows(Content {
            text: Some("x".into()),
            ..Content::default()
        });
        c.set(
            &caller("b.background"),
            Clip {
                items: vec![ClipItem {
                    text: Some("y".into()),
                    ..ClipItem::default()
                }],
                ..Clip::default()
            },
        )
        .unwrap();
        // The Windows notice of sysd's own write repeats the sequence.
        let seq = m.sequence();
        c.changed(seq);
        let t = told.lock().unwrap().clone();
        assert_eq!(
            t,
            vec![vec![caller("a.focused")], vec![caller("a.focused")]]
        );
        c.watch(&caller("a.focused"), false).unwrap();
        m.copy_from_windows(Content::default());
        assert_eq!(told.lock().unwrap().len(), 2);
    }
}
