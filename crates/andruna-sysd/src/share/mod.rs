//! What an app shares, given to Windows' share sheet (ADR 0229).
//!
//! The system server asks for it when the user picks "Share with Windows"
//! in the chooser. It copies each shared `content://` file, read with the
//! app's own access, into a file that [`Share::write`] creates under sysd's
//! root; nothing the app names is opened here. [`Share::show`] then opens
//! Windows' share sheet over the app's window and answers once the user
//! chose a target or closed the sheet.
//!
//! A target may read the files long after it was chosen (a mail being
//! written), so they stay for [`KEEP`], or until sysd starts again, or until
//! later shares need their room ([`Limits`]), which is known when those are
//! written. Files that a target has open stay until it closed them. The
//! files of a share that did not happen are deleted at once.
//!
//! Each file comes with the most bytes it may have. The system server stops
//! there and abandons the share: nothing is shared in part, and the user is
//! told why ([`Refused`]).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use andruna_ipc::broker::{Caller, ErrorCode, Reply};

use crate::documents::mime;
use crate::downloads;
use crate::{info, warn};

mod win;

pub(crate) use win::Stand;
pub use win::WindowsSheet;

/// The activity the system server offers in the chooser for Windows' share
/// sheet (java/services `WindowsShare.ACTIVITY`).
pub const ACTIVITY: &str = "org.andruna.windowshandlers.WindowsShare";

/// Most files in one share.
pub const MAX_FILES: usize = 100;
/// Most shares of one app being prepared at a time.
const MAX_OPEN: usize = 4;
/// How long the files of a share stay for the target.
pub const KEEP: Duration = Duration::from_secs(24 * 60 * 60);
/// How much room the files of shares may take, in bytes.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The files of one share.
    pub share: u64,
    /// Those of all shares together, once they are written.
    pub all: u64,
    /// What stays free on the drive.
    pub free: u64,
}

pub const LIMITS: Limits = Limits {
    share: 2 << 30,
    all: 4 << 30,
    free: 1 << 30,
};

/// Why files are not shared, for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// More than [`Limits::share`], or than others leave of [`Limits::all`].
    TooLarge,
    /// The drive is nearly full.
    NoRoom,
}

/// The longest title taken from the first line of a text.
const TITLE_CHARS: usize = 80;

/// What the sheet offers to its targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    /// Never empty: Windows refuses to share without a title.
    pub title: String,
    pub text: String,
    /// The app's label, which the sheet shows as the source.
    pub source: String,
    pub files: Vec<PathBuf>,
}

/// How a share sheet ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The user chose a target; its name, or empty when Windows gave none.
    Shared(String),
    /// The sheet was closed without a choice.
    Closed,
}

/// Windows' share sheet. [`WindowsSheet`] in sysd; tests may give another
/// one to exercise the service without a person at the PC.
pub trait Sheet: Send + Sync {
    /// Shows `content` over the window `hwnd` and waits for the user.
    fn show(&self, hwnd: isize, content: &Content) -> Result<Outcome, String>;
}

/// Tells the user of a package why its files are not shared.
type Refuse = Box<dyn Fn(&str, Refused) + Send + Sync>;

/// What the service asks of the supervisor.
pub struct Hooks {
    /// The app's task window, with the right to the foreground.
    pub window_of: crate::hello::WindowLookup,
    /// The app's label.
    pub label_of: Box<dyn Fn(&str) -> String + Send + Sync>,
    /// Tells the user of the app that its files are not shared.
    pub refused: Refuse,
    /// The free bytes on the drive of a directory.
    pub free: fn(&Path) -> std::io::Result<u64>,
}

/// A share that is being written.
struct Open {
    /// The files so far, in their order.
    files: Vec<PathBuf>,
    /// The bytes of all but the last one, which is still written.
    before: u64,
    /// The most bytes the last one may have, and what ends it there.
    allowed: u64,
    why: Refused,
}

/// A share that a target has.
struct Given {
    dir: PathBuf,
    since: Instant,
    bytes: u64,
    /// It is to go as soon as nothing has a file of it open.
    over: bool,
}

#[derive(Default)]
struct State {
    /// By package and share.
    open: HashMap<(String, u32), Open>,
    /// The bytes of those in a sheet that is open.
    showing: u64,
    /// The oldest first.
    given: Vec<Given>,
}

/// The size of a file that may be gone.
fn size(p: &Path) -> u64 {
    p.metadata().map_or(0, |m| m.len())
}

/// The bytes of the files in the directory of a share.
fn size_of(dir: &Path) -> u64 {
    let Ok(files) = std::fs::read_dir(dir) else {
        return 0;
    };
    files.flatten().map(|f| size(&f.path())).sum()
}

pub struct Share {
    dir: PathBuf,
    hooks: Hooks,
    limits: Limits,
    sheet: Mutex<std::sync::Arc<dyn Sheet>>,
    state: Mutex<State>,
}

/// A file name for the provider's display `name`: one Windows takes, with
/// the extension of `mime_type` when it has none (Windows goes by it).
pub fn file_name(name: &str, mime_type: &str) -> String {
    let base = if name.trim().is_empty() { "file" } else { name };
    let mut s = downloads::valid_name(base);
    if Path::new(&s).extension().is_none()
        && let Some(ext) = mime::extension_for(mime_type)
    {
        s.push('.');
        s.push_str(ext);
    }
    s
}

/// The title Windows needs: the app's subject, else the first line of the
/// text, else the first file's name, else the app's label.
fn title(subject: &str, text: &str, files: &[PathBuf], label: &str) -> String {
    let line: String = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(TITLE_CHARS)
        .collect();
    let file = files
        .first()
        .and_then(|f| f.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    [subject.trim(), &line, &file, label]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("Andruna")
        .to_string()
}

impl Share {
    /// Keeps the files under `dir` (emptied now).
    pub fn new(dir: PathBuf, sheet: Box<dyn Sheet>, hooks: Hooks) -> Self {
        let _ = std::fs::remove_dir_all(&dir);
        Self {
            dir,
            hooks,
            limits: LIMITS,
            sheet: Mutex::new(sheet.into()),
            state: Mutex::default(),
        }
    }

    /// Shows with `sheet` from now on: a guest test has nobody to answer
    /// Windows' own.
    pub fn set_sheet(&self, sheet: Box<dyn Sheet>) {
        *self.sheet.lock().unwrap_or_else(|e| e.into_inner()) = sheet.into();
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn share_dir(&self, package: &str, share: u32) -> PathBuf {
        self.dir.join(package).join(format!("{share:08x}"))
    }

    /// The bytes the next file of the share `key` may have, of which
    /// `before` are used, and what sets the limit. How large the file is
    /// nobody knows yet, so what targets have stays as long as the drive has
    /// any room: [`Share::trim`] makes room for what was written.
    fn room(
        &self,
        state: &mut State,
        key: &(String, u32),
        before: u64,
    ) -> std::io::Result<(u64, Refused)> {
        self.trim(state);
        let others = || state.open.iter().filter(|(k, _)| *k != key).map(|(_, o)| o);
        let reserved: u64 = others().map(|o| o.before + o.allowed).sum();
        let writing = |o: &Open| {
            o.allowed
                .saturating_sub(o.files.last().map_or(0, |f| size(f)))
        };
        let writing: u64 = others().map(writing).sum();
        let free = || {
            let free = (self.hooks.free)(&self.dir)?;
            std::io::Result::Ok(free.saturating_sub(self.limits.free + writing))
        };
        let mut room = free()?;
        let mut i = 0;
        while room == 0 && i < state.given.len() {
            if self.end(&mut state.given, i) {
                room = free()?;
            } else {
                i += 1;
            }
        }
        // What could not be deleted has its room.
        let stuck: u64 = state.given.iter().filter(|g| g.over).map(|g| g.bytes).sum();
        let left = self
            .limits
            .all
            .saturating_sub(reserved + before + state.showing + stuck);
        let most = self.limits.share.saturating_sub(before).min(left);
        Ok(if room < most {
            (room, Refused::NoRoom)
        } else {
            (most, Refused::TooLarge)
        })
    }

    /// Deletes the shares whose time is over, and the oldest that targets
    /// have while all together are more than [`Limits::all`]. The newest is
    /// for its target.
    fn trim(&self, state: &mut State) {
        let State {
            open,
            showing,
            given,
        } = state;
        let written = |o: &Open| o.before + o.files.last().map_or(0, |f| size(f));
        let others = *showing + open.values().map(written).sum::<u64>();
        let mut i = 0;
        while i < given.len() {
            let all = others + given.iter().map(|g| g.bytes).sum::<u64>();
            let g = &given[i];
            let old = g.over || g.since.elapsed() >= KEEP;
            let newest = i + 1 == given.len();
            if !(old || all > self.limits.all && !newest) || !self.end(given, i) {
                i += 1;
            }
        }
    }

    /// Deletes the files of `given[i]`; false when they are in use, and it
    /// stays to be deleted later.
    fn end(&self, given: &mut Vec<Given>, i: usize) -> bool {
        match self.delete(&given[i].dir) {
            Ok(()) => {
                given.remove(i);
                true
            }
            Err(left) => {
                let g = &mut given[i];
                (g.bytes, g.dir, g.over) = (size_of(&left), left, true);
                false
            }
        }
    }

    /// `ShareWrite`: a new file of the caller's `share`, open for writing,
    /// and the most bytes it may have.
    pub fn write(
        &self,
        caller: &Caller,
        share: u32,
        name: &str,
        mime_type: &str,
    ) -> Result<(File, u64), Reply> {
        let io = |e: std::io::Error| Reply::error(ErrorCode::Io, format!("cannot share: {e}"));
        let key = (caller.package.clone(), share);
        let mut state = self.state();
        if !state.open.contains_key(&key)
            && state.open.keys().filter(|k| k.0 == key.0).count() >= MAX_OPEN
        {
            return Err(Reply::error(
                ErrorCode::Io,
                "too many shares are being prepared",
            ));
        }
        let files = state.open.get(&key).map_or(&[][..], |o| &o.files);
        if files.len() >= MAX_FILES {
            return Err(Reply::error(ErrorCode::Io, "too many files in one share"));
        }
        let before = files.iter().map(|f| size(f)).sum();
        let (allowed, why) = self.room(&mut state, &key, before).map_err(io)?;
        if allowed == 0 {
            // Abandoned next: the user hears of it once.
            state.open.remove(&key);
            self.discard(&mut state, self.share_dir(&caller.package, share));
            drop(state);
            self.refuse(&caller.package, why);
            return Err(Reply::error(ErrorCode::Io, "no room for the shared files"));
        }
        let dir = self.share_dir(&caller.package, share);
        std::fs::create_dir_all(&dir).map_err(io)?;
        let name = file_name(name, mime_type);
        // Two files of one name: the second is numbered.
        for n in 0..=MAX_FILES as u32 {
            let path = dir.join(downloads::numbered(&name, n));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => {
                    let o = state.open.entry(key).or_insert(Open {
                        files: Vec::new(),
                        before,
                        allowed,
                        why,
                    });
                    o.files.push(path);
                    (o.before, o.allowed, o.why) = (before, allowed, why);
                    return Ok((f, allowed));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        }
        Err(Reply::error(ErrorCode::Io, "no free file name"))
    }

    fn refuse(&self, package: &str, why: Refused) {
        warn!(
            "windows_share_refused",
            package = package,
            why = format!("{why:?}")
        );
        (self.hooks.refused)(package, why);
    }

    /// `ShareAbandon`: deletes what was written to `share`. The user is told
    /// when its last file had all the bytes it may have.
    pub fn abandon(&self, caller: &Caller, share: u32) -> Reply {
        let key = (caller.package.clone(), share);
        let mut state = self.state();
        if let Some(o) = state.open.remove(&key) {
            let full = o.files.last().is_some_and(|f| size(f) >= o.allowed);
            self.discard(&mut state, self.share_dir(&caller.package, share));
            drop(state);
            if full {
                self.refuse(&caller.package, o.why);
            }
        }
        Reply::Done
    }

    /// Deletes the files of a share that did not happen: at once, also those
    /// still open where Windows lets them go, and the others later.
    fn discard(&self, state: &mut State, dir: PathBuf) {
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!("share_files_not_deleted", dir = dir.display(), error = e);
            let bytes = size_of(&dir);
            state.given.insert(
                0,
                Given {
                    dir,
                    since: Instant::now(),
                    bytes,
                    over: true,
                },
            );
        }
    }

    /// Deletes the directory of a share, or none of its files while one is
    /// open: where what stays is now.
    fn delete(&self, dir: &Path) -> Result<(), PathBuf> {
        // Windows renames no directory with an open file in it.
        let gone = dir.with_extension("gone");
        let renamed = match std::fs::rename(dir, &gone) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            r => r.map_err(|e| (e, dir)),
        };
        renamed
            .and_then(|()| std::fs::remove_dir_all(&gone).map_err(|e| (e, &*gone)))
            .map_err(|(e, left)| {
                warn!("share_files_not_deleted", dir = left.display(), error = e);
                left.to_path_buf()
            })
    }

    /// `Share`: Windows' share sheet over the caller's window.
    pub fn show(&self, caller: &Caller, share: u32, subject: &str, text: &str) -> Reply {
        let package = &caller.package;
        let (files, bytes) = {
            let mut state = self.state();
            self.trim(&mut state);
            let open = state.open.remove(&(package.clone(), share));
            let files = open.map_or(Vec::new(), |o| o.files);
            let bytes: u64 = files.iter().map(|f| size(f)).sum();
            // Counted without a gap.
            state.showing += bytes;
            (files, bytes)
        };
        let dir = self.share_dir(package, share);
        if files.is_empty() && text.is_empty() {
            return Reply::error(ErrorCode::Invalid, "nothing to share");
        }
        let Some(hwnd) = (self.hooks.window_of)(package) else {
            let mut state = self.state();
            state.showing -= bytes;
            self.discard(&mut state, dir);
            return Reply::error(ErrorCode::NoDialogHost, "the app has no window");
        };
        let label = (self.hooks.label_of)(package);
        let content = Content {
            title: title(subject, text, &files, &label),
            text: text.to_string(),
            source: label,
            files,
        };
        let sheet = self.sheet.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let outcome = sheet.show(hwnd, &content);
        // What is shared is the user's: only its size is logged.
        info!(
            "windows_share",
            package = package,
            files = content.files.len(),
            text = !text.is_empty(),
            outcome = match &outcome {
                Ok(Outcome::Shared(_)) => "shared",
                Ok(Outcome::Closed) => "closed",
                Err(_) => "failed",
            }
        );
        let mut state = self.state();
        state.showing -= bytes;
        if matches!(outcome, Ok(Outcome::Shared(_))) && !content.files.is_empty() {
            state.given.push(Given {
                dir,
                since: Instant::now(),
                bytes,
                over: false,
            });
            self.trim(&mut state);
        } else {
            self.discard(&mut state, dir);
        }
        drop(state);
        match outcome {
            Ok(Outcome::Shared(target)) => Reply::ShareResult {
                shared: true,
                target,
            },
            Ok(Outcome::Closed) => Reply::ShareResult {
                shared: false,
                target: String::new(),
            },
            Err(e) => {
                warn!("windows_share_failed", package = package, error = e);
                Reply::error(ErrorCode::Io, e)
            }
        }
    }
}

#[cfg(test)]
mod tests;
