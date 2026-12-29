//! Copies of pictures and videos without the place they were taken, for
//! apps that may not know it ([`andruna_media::filelocation`]).
//!
//! Android's file system leaves the bytes out while an app reads. Here an
//! app reads with a handle of Windows, so it gets one of a copy. That of a
//! small file is made for one open, and gone when the last handle to it is
//! closed, also when sysd ends.
//!
//! Looking at a large file and copying it takes longer than a call to sysd
//! may, so it is done beside the calls: until it is ready an open is
//! answered with [`Wait`], and the system server or the app's process asks
//! again. That ends: the work gives up when the drive gives nothing for a
//! while, and stops when nobody asks any more. The copy stays for a moment,
//! as a player opens a video several times.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use andruna_media::filelocation::{self, Cut, Fill};

use crate::documents::{SHARE_ALL, win as files};
use crate::{info, warn};

/// `FILE_FLAG_DELETE_ON_CLOSE`; `FILE_ATTRIBUTE_TEMPORARY`: kept in memory
/// where there is room.
const DELETE_ON_CLOSE: u32 = 0x0400_0000;
const TEMPORARY: u32 = 0x100;
/// What stays free on the drive.
const KEEP_FREE: u64 = 512 << 20;
/// How much is copied at a time.
const BLOCK: usize = 1 << 20;
/// Most large files looked at or copied at a time.
const MAX_WORKING: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The size of a file that is copied within the call.
    pub small: u64,
    /// How long a call waits for a larger one.
    pub wait: Duration,
    /// How long the drive may give nothing.
    pub stall: Duration,
    /// How long the work goes on when nobody asks for it.
    pub unasked: Duration,
    /// How long a result stays at least and at most, and between them so
    /// many times as long as it took.
    pub keep: (Duration, Duration, u32),
}

pub const LIMITS: Limits = Limits {
    small: 32 << 20,
    // A process' questions about files are answered one after another.
    wait: Duration::from_millis(100),
    stall: Duration::from_secs(30),
    unasked: Duration::from_secs(30),
    keep: (Duration::from_secs(5), Duration::from_secs(120), 10),
};

/// What an app without the permission gets.
#[derive(Debug)]
pub enum Redacted {
    /// The file itself says no place.
    Itself,
    /// It does; no copy was asked for.
    Located,
    /// A copy to read, and its size.
    Copy(File, u64),
}

/// The work is not done yet: ask again.
#[derive(Debug, PartialEq, Eq)]
pub struct Wait;

/// A file by its identity, and whether a copy is wanted.
type Key = ((u64, u128), bool);

/// A file's size, and when its bytes and when anything of it changed.
type Stamp = (u64, i64, i64);

/// A large file that is looked at beside the calls.
trait Source: Read + Seek + Send + 'static {
    fn stamp(&self) -> io::Result<Stamp>;
}

/// An open file read at a position of its own: Windows keeps one for all the
/// handles that were duplicated from each other, which a later call moves.
struct Positioned {
    file: File,
    at: u64,
}

impl Read for Positioned {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.file.seek_read(b, self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Positioned {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
            SeekFrom::End(n) => self.file.metadata()?.len().checked_add_signed(n),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

impl Source for Positioned {
    fn stamp(&self) -> io::Result<Stamp> {
        let (written, changed) = files::changed(&self.file)?;
        Ok((self.file.metadata()?.len(), written, changed))
    }
}

/// What was made of a large file.
enum Made {
    Itself,
    Located,
    /// The handle keeps the copy; each reader gets one of its own.
    Copy(
        PathBuf,
        #[expect(dead_code, reason = "the copy goes when it is closed")] File,
        u64,
    ),
    Failed(io::ErrorKind, String),
}

enum Job {
    Working {
        number: u64,
        asked: Instant,
        /// When the drive last gave something.
        moved: Instant,
    },
    Done {
        number: u64,
        made: Made,
        /// The file it was made of.
        stamp: Stamp,
        since: Instant,
        /// Whether one who waited for it has it.
        given: bool,
        keep: Duration,
        until: Instant,
    },
}

impl Job {
    fn number(&self) -> u64 {
        match self {
            Self::Working { number, .. } | Self::Done { number, .. } => *number,
        }
    }
}

#[derive(Default)]
struct State {
    jobs: HashMap<Key, Job>,
    next: u64,
    closed: bool,
}

struct Shared {
    dir: PathBuf,
    limits: Limits,
    state: Mutex<State>,
    changed: Condvar,
}

pub struct Copies(Arc<Shared>);

impl Drop for Copies {
    fn drop(&mut self) {
        let mut s = self.0.state();
        s.closed = true;
        s.jobs.clear();
        self.0.changed.notify_all();
    }
}

impl Copies {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_limits(dir, LIMITS)
    }

    pub fn with_limits(dir: PathBuf, limits: Limits) -> Self {
        Self(Arc::new(Shared {
            dir,
            limits,
            state: Mutex::default(),
            changed: Condvar::new(),
        }))
    }

    /// What an app may read of `f`, which has `size` bytes and is at its
    /// start again after; a copy only when `copy`.
    pub fn of(&self, f: &mut File, size: u64, copy: bool) -> io::Result<Result<Redacted, Wait>> {
        if size <= self.0.limits.small {
            let cuts = filelocation::find(f)?;
            f.seek(SeekFrom::Start(0))?;
            return Ok(Ok(match (cuts.is_empty(), copy) {
                (true, _) => Redacted::Itself,
                (false, false) => Redacted::Located,
                (false, true) => {
                    let modified = f.metadata()?.modified()?;
                    // Kept by its reader alone.
                    let (path, _keep, size) =
                        self.0.copy(f, size, modified, TEMPORARY, &mut || Ok(()))?;
                    Redacted::Copy(reader(&path)?, size)
                }
            }));
        }
        let key = (files::file_id(f)?, copy);
        let modified = f.metadata()?.modified()?;
        let source = Positioned {
            file: f.try_clone()?,
            at: 0,
        };
        let r = self.ask(key, source, modified)?;
        // Reads at a position move that of `f` too. With an answer the work
        // on it is over.
        f.seek(SeekFrom::Start(0))?;
        Ok(r)
    }

    /// The result of the work on `key`, which starts with `source` unless it
    /// goes on already.
    fn ask(
        &self,
        key: Key,
        source: impl Source,
        modified: SystemTime,
    ) -> io::Result<Result<Redacted, Wait>> {
        let me = &self.0;
        let stamp = source.stamp()?;
        let end = Instant::now() + me.limits.wait;
        let mut s = me.state();
        me.end_stalled(&mut s);
        if let Some(Job::Done {
            made,
            stamp: of,
            since,
            given,
            ..
        }) = s.jobs.get(&key)
            && *of != stamp
        {
            // One who waited for a copy gets it: a file that is being
            // written would never be ready.
            let waited = !given && since.elapsed() < me.limits.keep.0;
            if !waited || matches!(made, Made::Itself) {
                s.jobs.remove(&key);
            }
        }
        if !s.jobs.contains_key(&key) {
            let working = |j: &&Job| matches!(j, Job::Working { .. });
            if s.jobs.values().filter(working).count() >= MAX_WORKING {
                return Ok(Err(Wait));
            }
            s.next += 1;
            let number = s.next;
            let shared = me.clone();
            std::thread::Builder::new()
                .name("media-copy".into())
                .spawn(move || shared.work(&key, number, source, stamp, modified))?;
            let now = Instant::now();
            s.jobs.insert(
                key,
                Job::Working {
                    number,
                    asked: now,
                    moved: now,
                },
            );
        }
        loop {
            let now = Instant::now();
            match s.jobs.get_mut(&key) {
                // It ended while this call waited, long ago.
                None => return Ok(Err(Wait)),
                Some(Job::Working { asked, .. }) => *asked = now,
                Some(Job::Done {
                    made,
                    keep,
                    until,
                    given,
                    ..
                }) => {
                    *given = true;
                    *until = now + *keep;
                    return Ok(Ok(match made {
                        Made::Itself => Redacted::Itself,
                        Made::Located => Redacted::Located,
                        Made::Copy(path, _, size) => Redacted::Copy(reader(path)?, *size),
                        Made::Failed(kind, why) => return Err(io::Error::new(*kind, why.clone())),
                    }));
                }
            }
            if now >= end {
                return Ok(Err(Wait));
            }
            s = me
                .changed
                .wait_timeout(s, end - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// The app's own handle to a copy, which does not write.
fn reader(path: &std::path::Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(SHARE_ALL)
        .open(path)
}

/// A file whose every read asks `step` whether to go on.
struct Watched<'a, S>(&'a mut S, &'a mut dyn FnMut() -> io::Result<()>);

impl<S: Read> Read for Watched<'_, S> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.1()?;
        self.0.read(b)
    }
}

impl<S: Seek> Seek for Watched<'_, S> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.0.seek(to)
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Work whose drive gives nothing has failed, also when its thread
    /// never comes back from it.
    fn end_stalled(&self, s: &mut State) {
        let now = Instant::now();
        for job in s.jobs.values_mut() {
            if let Job::Working { number, moved, .. } = job
                && moved.elapsed() >= self.limits.stall
            {
                warn!("media_copy_stalled");
                let keep = self.limits.keep.0;
                *job = Job::Done {
                    number: *number,
                    stamp: Stamp::default(),
                    since: now,
                    given: false,
                    made: Made::Failed(
                        io::ErrorKind::TimedOut,
                        "the drive with the file does not answer".into(),
                    ),
                    keep,
                    until: now + keep,
                };
            }
        }
    }

    /// The thread of one job: does it, and keeps the result for a while.
    fn work(
        &self,
        key: &Key,
        number: u64,
        mut source: impl Source,
        stamp: Stamp,
        modified: SystemTime,
    ) {
        let begin = Instant::now();
        let mut step = || {
            let mut s = self.state();
            match s.jobs.get_mut(key) {
                Some(Job::Working {
                    number: n,
                    asked,
                    moved,
                }) if *n == number && asked.elapsed() < self.limits.unasked => {
                    *moved = Instant::now();
                    Ok(())
                }
                _ => Err(io::Error::other("nobody waits for the copy")),
            }
        };
        let made = self
            .make(key.1, &mut source, stamp, modified, &mut step)
            .unwrap_or_else(|e| Made::Failed(e.kind(), e.to_string()));
        drop(source);
        let took = begin.elapsed();
        let what = match &made {
            Made::Itself => "itself",
            Made::Located => "located",
            Made::Copy(..) => "copied",
            Made::Failed(..) => "failed",
        };
        info!(
            "media_without_location",
            made = what,
            bytes = stamp.0,
            ms = took.as_millis()
        );
        let (least, most, times) = self.limits.keep;
        // A file that changes says so late: only a copy stays for longer.
        let keep = match made {
            Made::Copy(..) => took.saturating_mul(times).clamp(least, most),
            _ => least,
        };
        let mut s = self.state();
        match s.jobs.get_mut(key) {
            Some(job) if job.number() == number && matches!(job, Job::Working { .. }) => {
                *job = Job::Done {
                    number,
                    made,
                    stamp,
                    since: Instant::now(),
                    given: false,
                    keep,
                    until: Instant::now() + keep,
                };
            }
            // It was given up; the copy goes with `made`.
            _ => return,
        }
        self.changed.notify_all();
        loop {
            let now = Instant::now();
            let left = match s.jobs.get(key) {
                Some(Job::Done {
                    number: n, until, ..
                }) if *n == number => until.saturating_duration_since(now),
                _ => return,
            };
            if left.is_zero() {
                s.jobs.remove(key);
                return;
            }
            s = self
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn make(
        &self,
        copy: bool,
        source: &mut impl Source,
        stamp: Stamp,
        modified: SystemTime,
        step: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Made> {
        let none = filelocation::find(&mut Watched(source, step))?.is_empty();
        // What was written meanwhile may say it.
        if none && source.stamp()? == stamp {
            return Ok(Made::Itself);
        }
        if !copy {
            return Ok(Made::Located);
        }
        source.seek(SeekFrom::Start(0))?;
        let (path, copy, size) = self.copy(source, stamp.0, modified, 0, step)?;
        Ok(Made::Copy(path, copy, size))
    }

    /// A new file for a copy of `size` bytes, which it takes from the drive
    /// now. Results that are only kept make room.
    fn create(&self, size: u64, attributes: u32) -> io::Result<(PathBuf, File)> {
        fs::create_dir_all(&self.dir)?;
        let mut s = self.state();
        let short =
            || crate::sys::disk_free(&self.dir).map(|free| free < size.saturating_add(KEEP_FREE));
        if short()? {
            s.jobs.retain(|_, j| {
                !matches!(
                    j,
                    Job::Done {
                        made: Made::Copy(..),
                        ..
                    }
                )
            });
            if short()? {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "no room for a copy without the place it was taken",
                ));
            }
        }
        s.next += 1;
        let path = self.dir.join(format!("{}-{}", std::process::id(), s.next));
        let copy = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(SHARE_ALL)
            .attributes(attributes)
            .custom_flags(DELETE_ON_CLOSE)
            .open(&path)?;
        copy.set_len(size)?;
        Ok((path, copy))
    }

    /// A copy of the first `size` bytes of `from` without the place, the
    /// handle that keeps it, and its size.
    fn copy(
        &self,
        from: &mut impl Read,
        size: u64,
        modified: SystemTime,
        attributes: u32,
        step: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<(PathBuf, File, u64)> {
        let (path, mut copy) = self.create(size, attributes)?;
        let mut block = vec![0; BLOCK.min(size as usize)];
        let mut done = 0;
        while done < size {
            step()?;
            let n = block.len().min((size - done) as usize);
            match from.read(&mut block[..n]) {
                // Shorter than it was.
                Ok(0) => break,
                Ok(n) => {
                    copy.write_all(&block[..n])?;
                    done += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        copy.set_len(done)?;
        // Of the copy: the file may have changed since it was looked at.
        for Cut { at, len, fill } in filelocation::find(&mut Watched(&mut copy, step))? {
            copy.seek(SeekFrom::Start(at))?;
            let mut left = len.min(done.saturating_sub(at));
            // Of the block, no more than is written of it.
            let n = block.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            match fill {
                Fill::Free => block[..n].copy_from_slice(&b"free"[..n]),
                Fill::Zero => block[..n].fill(0),
                Fill::Space => block[..n].fill(b' '),
            }
            while left > 0 {
                step()?;
                let n = block.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                copy.write_all(&block[..n])?;
                left -= n as u64;
            }
        }
        copy.set_modified(modified)?;
        Ok((path, copy, done))
    }
}

#[cfg(test)]
#[path = "redacted_tests.rs"]
mod tests;
