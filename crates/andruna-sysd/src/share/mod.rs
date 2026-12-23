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
//! written), so they stay for [`KEEP`], or until sysd starts again. The
//! files of a share that did not happen are deleted at once.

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

/// What the service asks of the supervisor.
pub struct Hooks {
    /// The app's task window, with the right to the foreground.
    pub window_of: crate::hello::WindowLookup,
    /// The app's label.
    pub label_of: Box<dyn Fn(&str) -> String + Send + Sync>,
}

#[derive(Default)]
struct State {
    /// The files written so far, by package and share, in their order.
    open: HashMap<(String, u32), Vec<PathBuf>>,
    /// The directories given to a target, and since when.
    given: Vec<(PathBuf, Instant)>,
}

pub struct Share {
    dir: PathBuf,
    hooks: Hooks,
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

    /// `ShareWrite`: a new file of the caller's `share`, open for writing.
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
        let files = state.open.entry(key).or_default();
        if files.len() >= MAX_FILES {
            return Err(Reply::error(ErrorCode::Io, "too many files in one share"));
        }
        let dir = self.share_dir(&caller.package, share);
        std::fs::create_dir_all(&dir).map_err(io)?;
        let name = file_name(name, mime_type);
        // Two files of one name: the second is numbered.
        for n in 0..=MAX_FILES as u32 {
            let path = dir.join(downloads::numbered(&name, n));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => {
                    files.push(path);
                    return Ok((f, 0));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        }
        Err(Reply::error(ErrorCode::Io, "no free file name"))
    }

    /// `ShareAbandon`: deletes what was written to `share`.
    pub fn abandon(&self, caller: &Caller, share: u32) -> Reply {
        if self
            .state()
            .open
            .remove(&(caller.package.clone(), share))
            .is_some()
        {
            self.delete(&self.share_dir(&caller.package, share));
        }
        Reply::Done
    }

    fn delete(&self, dir: &Path) {
        if let Err(e) = std::fs::remove_dir_all(dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!("share_files_not_deleted", dir = dir.display(), error = e);
        }
    }

    /// Deletes the files targets had for [`KEEP`].
    fn sweep(&self) {
        let old: Vec<PathBuf> = {
            let mut state = self.state();
            let (old, kept) = std::mem::take(&mut state.given)
                .into_iter()
                .partition(|(_, since)| since.elapsed() >= KEEP);
            state.given = kept;
            old.into_iter().map(|(dir, _): (PathBuf, _)| dir).collect()
        };
        for dir in old {
            self.delete(&dir);
        }
    }

    /// `Share`: Windows' share sheet over the caller's window.
    pub fn show(&self, caller: &Caller, share: u32, subject: &str, text: &str) -> Reply {
        self.sweep();
        let package = &caller.package;
        let files = self
            .state()
            .open
            .remove(&(package.clone(), share))
            .unwrap_or_default();
        let dir = self.share_dir(package, share);
        if files.is_empty() && text.is_empty() {
            return Reply::error(ErrorCode::Invalid, "nothing to share");
        }
        let Some(hwnd) = (self.hooks.window_of)(package) else {
            self.delete(&dir);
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
        if matches!(outcome, Ok(Outcome::Shared(_))) && !content.files.is_empty() {
            self.state().given.push((dir, Instant::now()));
        } else {
            self.delete(&dir);
        }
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
