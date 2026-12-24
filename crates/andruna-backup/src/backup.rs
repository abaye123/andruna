//! Writes a backup file.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write as _};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use andruna_pkg::tree::{is_held, rename_file};

use crate::archive::{ArchiveWriter, Entry, Meta, Totals};
use crate::stream::{Kdf, SealWriter};
use crate::walk::{Choice, Visitor, Walked, walk};
use crate::{Error, Observer, Result, Stage, check, chosen, win};

const ERROR_SHARING_VIOLATION: i32 = 32;
const DELETE: u32 = 0x0001_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

pub struct Request<'a> {
    /// The app's data directory.
    pub data: &'a Path,
    pub choice: Choice<'a>,
    /// What is saved; its counts are filled in here.
    pub meta: Meta,
    /// The file to write, an absolute path. A file there is replaced once
    /// the backup is complete.
    pub target: &'a Path,
    pub password: &'a [u8],
    pub kdf: Kdf,
}

/// A finished backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saved {
    pub totals: Totals,
    /// Links, sockets and pipes that were left out.
    pub skipped: u64,
    /// The length of the backup file.
    pub length: u64,
}

/// Whether `path` is an absolute path of a file on a drive or a share, not
/// a device or a stream of a file.
pub fn is_file_path(path: &Path) -> bool {
    let on_disk = matches!(
        path.components().next(),
        Some(Component::Prefix(p)) if matches!(
            p.kind(),
            Prefix::Disk(_) | Prefix::UNC(..) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..)
        )
    );
    on_disk
        && path.is_absolute()
        && path.components().all(|c| match c {
            Component::Normal(n) => n.to_str().is_none_or(|n| !n.contains(':')),
            Component::ParentDir => false,
            _ => true,
        })
        && path
            .file_name()
            .is_some_and(|n| n.to_str().is_some_and(crate::names::is_safe))
}

/// The output until it is complete. Windows deletes it when the process
/// dies.
pub(crate) struct Temporary {
    file: Option<File>,
    path: PathBuf,
}

impl Temporary {
    pub(crate) fn create(target: &Path) -> Result<Self> {
        let dir = target
            .parent()
            .ok_or_else(|| chosen(std::io::ErrorKind::InvalidInput.into()))?;
        let mut id = [0u8; 8];
        andruna_pkg::sys::random_bytes(&mut id).map_err(chosen)?;
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let path = dir.join(format!("andruna-backup-{id}.tmp"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE | DELETE)
            .share_mode(0)
            .open(&path)
            .map_err(chosen)?;
        // Not every file system can (some shares): the file is then deleted
        // by `drop` alone.
        let _ = win::delete_on_close(&file, true);
        Ok(Self {
            file: Some(file),
            path,
        })
    }

    /// Puts the complete file in the place of `target`.
    pub(crate) fn commit(self, target: &Path) -> Result<()> {
        self.commit_by(target, &win::rename_open)
    }

    /// [`Temporary::commit`], with what renames the open file.
    pub(crate) fn commit_by(
        mut self,
        target: &Path,
        rename_open: &dyn Fn(&File, &Path) -> std::io::Result<()>,
    ) -> Result<()> {
        if let Some(f) = self.file.take() {
            f.sync_all().map_err(chosen)?;
            let mut delays = HELD_DELAYS_MS.iter();
            loop {
                // Windows renames no file that it is about to delete. The
                // mark is off for the rename alone, not while a program
                // that holds the target is waited for.
                let _ = win::delete_on_close(&f, false);
                match rename_open(&f, target) {
                    Ok(()) => {
                        self.path = PathBuf::new();
                        return Ok(());
                    }
                    Err(e) if is_held(&e) => {
                        let _ = win::delete_on_close(&f, true);
                        match delays.next() {
                            Some(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                            None if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
                                self.file = Some(f);
                                return Err(chosen(e));
                            }
                            // "Access denied" is also how some file systems
                            // (of shares, of USB sticks) may refuse to
                            // rename an open file.
                            None => break,
                        }
                    }
                    // Not every file system renames an open file.
                    Err(_) => break,
                }
            }
            let _ = win::delete_on_close(&f, false);
        }
        rename_file(&self.path, target).map_err(chosen)?;
        self.path = PathBuf::new();
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        drop(self.file.take());
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The waits for a target that another program holds.
const HELD_DELAYS_MS: [u64; 5] = [20, 50, 100, 200, 400];

struct Nothing;

impl Visitor for Nothing {
    fn dir(&mut self, _: &Entry) -> Result<()> {
        Ok(())
    }
    fn file(&mut self, _: &Entry, _: u64, _: &mut File) -> Result<()> {
        Ok(())
    }
}

struct Copy<'a> {
    out: ArchiveWriter<BufWriter<&'a File>>,
    observer: &'a dyn Observer,
    done: u64,
    total: u64,
}

impl Visitor for Copy<'_> {
    fn dir(&mut self, e: &Entry) -> Result<()> {
        self.out.dir(e)
    }

    fn file(&mut self, e: &Entry, size: u64, content: &mut File) -> Result<()> {
        let (observer, done, total) = (self.observer, &mut self.done, self.total);
        self.out.file(e, size, content, &mut |n| {
            *done += n;
            observer.progress(Stage::Copying, *done, total);
            check(observer)
        })
    }
}

/// Writes the whole backup to `temporary`; its length. `found`: what the
/// app's data holds, which must still be so.
fn write(
    req: &Request<'_>,
    temporary: &Temporary,
    found: Walked,
    observer: &dyn Observer,
) -> Result<u64> {
    let Some(file) = &temporary.file else {
        return Err(chosen(std::io::ErrorKind::NotFound.into()));
    };
    let sealed = SealWriter::new(BufWriter::new(file), req.password, req.kdf)?;
    let mut copy = Copy {
        out: ArchiveWriter::new(sealed, &req.meta)?,
        observer,
        done: 0,
        total: found.totals.bytes,
    };
    observer.progress(Stage::Copying, 0, found.totals.bytes);
    let again = walk(req.data, req.choice, &mut copy, observer)?;
    if again != found {
        return Err(Error::InUse("files changed while they were saved".into()));
    }
    let (mut out, length) = copy.out.finish()?;
    out.flush().map_err(chosen)?;
    Ok(length)
}

/// Saves the app's data. The app does not run, and nothing else changes its
/// data: the caller sees to that. Nothing in the data directory is
/// changed.
pub fn backup(mut req: Request<'_>, observer: &dyn Observer) -> Result<Saved> {
    if !is_file_path(req.target) || req.target.is_dir() {
        return Err(chosen(std::io::ErrorKind::InvalidInput.into()));
    }
    observer.progress(Stage::Preparing, 0, 0);
    let found = walk(req.data, req.choice, &mut Nothing, observer)?;
    (req.meta.files, req.meta.dirs, req.meta.bytes) =
        (found.totals.files, found.totals.dirs, found.totals.bytes);
    let temporary = Temporary::create(req.target)?;
    if let Some(dir) = req.target.parent()
        && let Ok(free) = win::free_space(dir)
        && free < found.totals.bytes
    {
        return Err(Error::NoSpace);
    }
    let length = write(&req, &temporary, found, observer)?;
    check(observer)?;
    observer.progress(Stage::Finishing, 0, 0);
    temporary.commit(req.target)?;
    Ok(Saved {
        totals: found.totals,
        skipped: found.skipped,
        length,
    })
}
