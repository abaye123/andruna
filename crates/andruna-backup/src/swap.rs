//! Puts a restored data directory in the place of the present one.
//!
//! The restored copy is made in `data\.restore-<package>\new`, beside the
//! app's `data\<package>`, on the same drive and where the app has no
//! access. When it is complete:
//!
//! 1. the journal says `swap`, and whether the app has a data directory;
//! 2. `data\<package>` becomes `.restore-<package>\old`;
//! 3. `.restore-<package>\new` becomes `data\<package>`;
//! 4. the journal says `done`: from here on the restore counts;
//! 5. `old`, the journal and the directory are deleted.
//!
//! [`settle`] ends what was cut off, from the journal and from what is on
//! the disk: without a journal and after `swap` the present data stays or
//! comes back, after `done` only the deleting is left. It can be cut off
//! itself and run again. (Package names never start with a dot.)

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use andruna_pkg::tree::{is_held, rename_file};

use crate::{Error, Result, data_error};

const PREFIX: &str = ".restore-";
const JOURNAL: &str = "journal";
const NEW: &str = "new";
const OLD: &str = "old";
const STRAY: &str = "stray";

/// How long a directory that something still has open is waited for: a virus
/// scanner looks at files that were just written.
const RENAME_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });

/// A point of the swap, for tests that end it there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The restored copy is complete.
    Staged,
    /// The journal says `swap`.
    Journaled,
    /// The present data is aside.
    Aside,
    /// The restored data is in place.
    InPlace,
    /// The journal says `done`.
    Done,
}

/// What [`settle`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// No restore was cut off.
    Nothing,
    /// The app has the data it had before the restore.
    Undone,
    /// The restored data is in place.
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Journal {
    Swap { had_data: bool },
    Done,
}

impl Journal {
    fn text(self) -> &'static str {
        match self {
            Self::Swap { had_data: true } => "swap 1\n",
            Self::Swap { had_data: false } => "swap 0\n",
            Self::Done => "done\n",
        }
    }

    fn read(dir: &Path) -> io::Result<Option<Self>> {
        let text = match std::fs::read_to_string(dir.join(JOURNAL)) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        [
            Self::Swap { had_data: true },
            Self::Swap { had_data: false },
            Self::Done,
        ]
        .into_iter()
        .find(|j| j.text() == text)
        .map(Some)
        .ok_or_else(|| io::Error::other("the journal of a restore is damaged"))
    }

    fn write(self, dir: &Path) -> io::Result<()> {
        let tmp = dir.join("journal.tmp");
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(self.text().as_bytes())?;
        f.sync_all()?;
        drop(f);
        rename_file(&tmp, &dir.join(JOURNAL))
    }
}

fn exists(p: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Deletes what is at `p`, never what a link leads to.
fn remove(p: &Path) -> io::Result<()> {
    let m = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if m.is_symlink() {
        // A junction or directory link; a file link.
        std::fs::remove_dir(p).or_else(|_| std::fs::remove_file(p))
    } else if m.is_dir() {
        std::fs::remove_dir_all(p)
    } else {
        std::fs::remove_file(p)
    }
}

/// Renames a directory to a name that is free.
fn rename_dir(from: &Path, to: &Path, wait: Duration) -> io::Result<()> {
    let until = Instant::now() + wait;
    loop {
        if exists(to)? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        match std::fs::rename(from, to) {
            Err(e) if is_held(&e) && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

/// The place where the data of one app is put back.
pub struct Staging {
    data_root: PathBuf,
    package: String,
    dir: PathBuf,
}

fn staging_dir(data_root: &Path, package: &str) -> PathBuf {
    data_root.join(format!("{PREFIX}{package}"))
}

impl Staging {
    /// Makes the place, after settling a restore that was cut off.
    pub fn create(data_root: &Path, package: &str) -> Result<Self> {
        let dir = staging_dir(data_root, package);
        settle(data_root, package)
            .map_err(|e| Error::NotSettled(format!("a restore that was cut off: {e}")))?;
        if exists(&dir).map_err(data_error(dir.display()))? {
            return Err(Error::InUse(format!(
                "{} is left of an earlier restore",
                dir.display()
            )));
        }
        std::fs::create_dir(&dir).map_err(data_error(dir.display()))?;
        Ok(Self {
            data_root: data_root.to_path_buf(),
            package: package.to_string(),
            dir,
        })
    }

    /// The new data directory, which the caller makes.
    pub fn new_dir(&self) -> PathBuf {
        self.dir.join(NEW)
    }

    /// Deletes the copy; nothing of the app was changed.
    pub fn discard(self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    /// Puts the copy in place, or leaves the present data as it is.
    pub fn commit(self, step: &dyn Fn(Step) -> Result<()>) -> Result<()> {
        let swapped = self.swap(step);
        match (swapped, settle(&self.data_root, &self.package)) {
            // An error that came after the journal said `done` is none.
            (_, Ok(Settled::Finished)) => Ok(()),
            (Err(e), Ok(_)) => Err(e),
            (Ok(()), Ok(_)) => Err(Error::Data("the restored data was not put in place".into())),
            // The journal says `done`; only the deleting is left.
            (Ok(()), Err(_)) => Ok(()),
            (Err(e), Err(u)) => Err(Error::NotSettled(format!("{e}; putting it back: {u}"))),
        }
    }

    fn swap(&self, step: &dyn Fn(Step) -> Result<()>) -> Result<()> {
        step(Step::Staged)?;
        let data = self.data_root.join(&self.package);
        let at = || data_error(data.display().to_string());
        let had_data = exists(&data).map_err(at())?;
        Journal::Swap { had_data }.write(&self.dir).map_err(at())?;
        step(Step::Journaled)?;
        if had_data {
            rename_dir(&data, &self.dir.join(OLD), RENAME_WAIT).map_err(at())?;
        }
        step(Step::Aside)?;
        rename_dir(&self.new_dir(), &data, RENAME_WAIT).map_err(at())?;
        step(Step::InPlace)?;
        Journal::Done.write(&self.dir).map_err(at())?;
        step(Step::Done)
    }
}

/// Whether a restore of `package` was cut off, or left something.
pub fn is_unsettled(data_root: &Path, package: &str) -> bool {
    // "I cannot tell" is not "no".
    exists(&staging_dir(data_root, package)).unwrap_or(true)
}

/// Ends a restore of `package` that was cut off. Not while one goes on. An
/// error: the app's data is not whole, and it must not start.
pub fn settle(data_root: &Path, package: &str) -> io::Result<Settled> {
    settle_within(data_root, package, RENAME_WAIT)
}

/// [`settle`], where each directory that something has open is waited for
/// `wait` long.
pub fn settle_within(data_root: &Path, package: &str, wait: Duration) -> io::Result<Settled> {
    let dir = staging_dir(data_root, package);
    if !exists(&dir)? {
        return Ok(Settled::Nothing);
    }
    let data = data_root.join(package);
    let (new, old, stray) = (dir.join(NEW), dir.join(OLD), dir.join(STRAY));
    match Journal::read(&dir)? {
        None => {
            // The present data was not touched. What cannot be deleted now
            // is, the next time.
            let _ = std::fs::remove_dir_all(&dir);
            Ok(Settled::Undone)
        }
        Some(Journal::Swap { had_data }) => {
            if !exists(&new)? && exists(&data)? && (exists(&old)? || !had_data) {
                rename_dir(&data, &new, wait)?;
            }
            if exists(&old)? {
                // Made by something that wrote for the app just now.
                if exists(&data)? {
                    remove(&stray)?;
                    rename_dir(&data, &stray, wait)?;
                }
                rename_dir(&old, &data, wait)?;
            }
            // First: without it, what else is there is only a copy.
            std::fs::remove_file(dir.join(JOURNAL))?;
            let _ = std::fs::remove_dir_all(&dir);
            Ok(Settled::Undone)
        }
        Some(Journal::Done) => {
            // The journal last: a file that cannot be deleted now is, the
            // next time, and the app can start.
            let rest = [&old, &new, &stray].map(|p| remove(p).is_ok());
            if rest == [true; 3] {
                let _ = std::fs::remove_dir_all(&dir);
            }
            Ok(Settled::Finished)
        }
    }
}

/// Settles every restore that was cut off in `data_root`, before any app
/// starts; the packages with what was found.
pub fn settle_all(data_root: &Path) -> Vec<(String, io::Result<Settled>)> {
    let Ok(entries) = std::fs::read_dir(data_root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let package = name.strip_prefix(PREFIX)?.to_string();
            let r = settle(data_root, &package);
            Some((package, r))
        })
        .collect()
}
