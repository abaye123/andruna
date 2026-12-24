//! Reads a backup file and puts its files in the place of an app's data.

use std::collections::HashSet;
use std::fs::{File, FileTimes, OpenOptions};
use std::io::{self, BufReader, Write as _};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zeroize::Zeroizing;

use crate::archive::{ArchiveReader, Entry, Meta, Record, Root, Totals};
use crate::stream::{CHUNK, OpenReader};
use crate::swap::{Staging, Step};
use crate::walk::{Choice, Visitor, walk_all};
use crate::{Error, Observer, Result, Stage, check, chosen, data_error, win};

const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const SHARE_READ: u32 = 1;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;

/// Room each file and directory takes beside its bytes.
const ENTRY_ROOM: u64 = 4096;
/// Left free on the drive.
const SPARE_ROOM: u64 = 64 << 20;

/// A backup file whose password was right. It is read once, from here to
/// its end; nobody can write to it meanwhile.
pub struct Opened {
    archive: ArchiveReader<BufReader<File>>,
    length: u64,
}

/// Opens the backup file `source`.
pub fn open(source: &Path, password: &[u8]) -> Result<Opened> {
    if !crate::backup::is_file_path(source) {
        return Err(chosen(io::ErrorKind::InvalidInput.into()));
    }
    let f = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ)
        .open(source)
        .map_err(chosen)?;
    let length = f.metadata().map_err(chosen)?.len();
    let stream = OpenReader::new(BufReader::new(f), password)?;
    Ok(Opened {
        archive: ArchiveReader::new(stream, length)?,
        length,
    })
}

pub struct Request<'a> {
    /// The directory of all apps' data directories.
    pub data_root: &'a Path,
    /// The app, and which files it lets back.
    pub choice: Choice<'a>,
    /// Makes an empty data directory for the app, with its security.
    pub make_dir: &'a dyn Fn(&Path) -> io::Result<()>,
}

/// A finished restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Restored {
    /// What was put back.
    pub totals: Totals,
}

impl Opened {
    /// What the backup says it is of. The caller checks it before
    /// [`Opened::restore`].
    pub fn meta(&self) -> &Meta {
        self.archive.meta()
    }

    /// Replaces the app's data with the backup's. The app does not run, and
    /// nothing else changes its data: the caller sees to that. The whole
    /// file is read and checked first; after an error the app's data is as
    /// it was.
    pub fn restore(self, req: &Request<'_>, observer: &dyn Observer) -> Result<Restored> {
        self.restore_with(req, observer, &|_| Ok(()))
    }

    pub(crate) fn restore_with(
        mut self,
        req: &Request<'_>,
        observer: &dyn Observer,
        step: &dyn Fn(Step) -> Result<()>,
    ) -> Result<Restored> {
        if self.meta().package != req.choice.package {
            return Err(Error::Data("the backup is of another app".into()));
        }
        observer.progress(Stage::Preparing, 0, 0);
        let staging = Staging::create(req.data_root, req.choice.package)?;
        let staged = self.stage(req, &staging.new_dir(), observer);
        let totals = match staged {
            Ok(t) => t,
            Err(e) => {
                staging.discard();
                return Err(e);
            }
        };
        observer.progress(Stage::Finishing, 0, 0);
        staging.commit(step)?;
        Ok(Restored { totals })
    }

    fn stage(&mut self, req: &Request<'_>, new: &Path, observer: &dyn Observer) -> Result<Totals> {
        let m = self.meta();
        let need = (m.files + m.dirs)
            .saturating_mul(ENTRY_ROOM)
            .saturating_add(m.bytes)
            .saturating_add(SPARE_ROOM);
        let free = win::free_space(req.data_root).map_err(data_error("free space"))?;
        if free < need {
            return Err(Error::NoSpace);
        }
        (req.make_dir)(new).map_err(data_error(new.display()))?;
        let mut out = Extract {
            package: req.choice.package,
            new,
            roots: HashSet::new(),
        };
        let mut put = Totals::default();
        let mut buf = Zeroizing::new(vec![0u8; CHUNK]);
        loop {
            check(observer)?;
            match self.archive.record()? {
                Record::Dir(e) => {
                    if req.choice.takes(e.root, &e.names(), true) {
                        out.dir(&e)?;
                        put.dirs += 1;
                    }
                }
                Record::File(e, size) => {
                    let mut file = if req.choice.takes(e.root, &e.names(), false) {
                        put.files += 1;
                        put.bytes += size;
                        Some(out.file(&e)?)
                    } else {
                        None
                    };
                    loop {
                        let n = self.archive.content(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        if let Some(f) = &mut file {
                            f.write_all(&buf[..n]).map_err(data_error("a new file"))?;
                        }
                        observer.progress(Stage::Copying, self.archive.position(), self.length);
                        check(observer)?;
                    }
                    if let Some(f) = file {
                        finish(&f, &e).map_err(data_error("a new file"))?;
                    }
                }
                Record::End(_) => break,
            }
        }
        carry_expansion_files(req, new, observer)?;
        Ok(put)
    }
}

/// Writes a backup's files below a new directory.
struct Extract<'a> {
    package: &'a str,
    new: &'a Path,
    /// The roots that were made.
    roots: HashSet<u8>,
}

/// An error of making `at`, whose name came from the backup.
fn made(at: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |e| match e.kind() {
        // A file in the place of a directory is "access denied".
        _ if at.symlink_metadata().is_ok() => {
            Error::Damaged("two files in it have one name".into())
        }
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            Error::Damaged("a file in it is in no directory".into())
        }
        _ => data_error("a new file")(e),
    }
}

impl Extract<'_> {
    fn path(&self, e: &Entry) -> Result<PathBuf> {
        let mut p = self.new.to_path_buf();
        p.extend(e.root.dir(self.package));
        if !e.path.is_empty() && !self.roots.contains(&(e.root as u8)) {
            return Err(Error::Damaged("a file in it is in no directory".into()));
        }
        p.extend(&e.path);
        Ok(p)
    }

    fn dir(&mut self, e: &Entry) -> Result<()> {
        let p = self.path(e)?;
        if e.path.is_empty() {
            if !self.roots.insert(e.root as u8) {
                return Err(Error::Damaged("two files in it have one name".into()));
            }
            std::fs::create_dir_all(&p).map_err(made(&p))?;
        } else {
            std::fs::create_dir(&p).map_err(made(&p))?;
        }
        if let Some(mode) = e.mode {
            let d = OpenOptions::new()
                .access_mode(GENERIC_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(&p)
                .map_err(data_error("a new directory"))?;
            win::set_mode(&d, S_IFDIR | mode).map_err(data_error("a new directory"))?;
        }
        Ok(())
    }

    fn file(&self, e: &Entry) -> Result<File> {
        let p = self.path(e)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p)
            .map_err(made(&p))
    }
}

/// The time a FILETIME means; none for one that no file has.
fn time(filetime: u64) -> Option<SystemTime> {
    /// Seconds from 1601 to 1970.
    const TO_1970: u64 = 11_644_473_600;
    if filetime == 0 || filetime > i64::MAX as u64 {
        return None;
    }
    UNIX_EPOCH
        .checked_sub(Duration::from_secs(TO_1970))?
        .checked_add(Duration::new(
            filetime / 10_000_000,
            (filetime % 10_000_000) as u32 * 100,
        ))
}

/// Gives a written file its permissions and its time, and puts it on the
/// disk.
fn finish(f: &File, e: &Entry) -> io::Result<()> {
    if let Some(mode) = e.mode {
        win::set_mode(f, S_IFREG | mode)?;
    }
    if let Some(t) = time(e.modified) {
        f.set_times(FileTimes::new().set_modified(t))?;
    }
    f.sync_all()
}

/// Gives the new data directory the app's present expansion files, which
/// belong to its install and are in no backup.
fn carry_expansion_files(req: &Request<'_>, new: &Path, observer: &dyn Observer) -> Result<()> {
    struct Carry {
        from: PathBuf,
        to: PathBuf,
    }
    impl Carry {
        fn at(&self, base: &Path, e: &Entry) -> PathBuf {
            let mut p = base.to_path_buf();
            p.extend(&e.path);
            p
        }
    }
    impl Visitor for Carry {
        fn dir(&mut self, e: &Entry) -> Result<()> {
            let to = self.at(&self.to, e);
            std::fs::create_dir_all(&to).map_err(data_error(to.display()))
        }
        fn file(&mut self, e: &Entry, _: u64, content: &mut File) -> Result<()> {
            let (from, to) = (self.at(&self.from, e), self.at(&self.to, e));
            // Gigabytes are not copied when the drive can give the file a
            // second name.
            if std::fs::hard_link(&from, &to).is_ok() {
                return Ok(());
            }
            let at = || data_error(to.display().to_string());
            let mut f = File::create_new(&to).map_err(at())?;
            io::copy(content, &mut f).map_err(at())?;
            f.sync_all().map_err(at())
        }
    }
    let package = req.choice.package;
    let data = req.data_root.join(package);
    let mut names = Root::Fixed.dir(package);
    names.extend(["Android", "obb", package]);
    let join = |base: &Path| names.iter().fold(base.to_path_buf(), |p, n| p.join(n));
    walk_all(
        &data,
        &names,
        &mut Carry {
            from: join(&data),
            to: join(new),
        },
        observer,
    )?;
    Ok(())
}
