//! What an install reports while it runs, and how it is cancelled.
//!
//! [`crate::store::Store::install_observed`] calls an [`InstallObserver`]
//! at each step with the work done and the work to do in the step's own
//! unit (bytes). A `total` of 0 means the step cannot say how far it is
//! (one APK's signature check, dex2oat, the final registration): the
//! dialog shows the step without a fraction. No fraction is ever made up.
//!
//! The observer is also asked whether the install was cancelled, between
//! files, between chunks of a copy and while dex2oat runs (which is then
//! stopped). A cancelled install fails with [`crate::Code::Cancelled`] and
//! rolls back as any failed install does: nothing of it stays. The store
//! asks a last time right after it reported [`Step::Registering`]; from
//! then on the package is moved into place and the install finishes. An
//! observer that tells its user whether a cancel will work therefore
//! accepts cancels only until it has seen that report.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Code, Error, Result};

/// The steps of an install, in the order they run. A step that has
/// nothing to do (no native libraries) is not reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    /// Another install or uninstall runs; this one waits for it.
    Waiting,
    /// The given files (or the APKs a bundle holds) are copied into the
    /// staging directory, so the files verified are the files installed.
    /// Unit: bytes of the given files.
    Copying,
    /// The APKs are parsed and their signatures verified; the icon and
    /// labels are read. Unit: bytes of the APKs (none for a single APK).
    Verifying,
    /// Native libraries are extracted. Unit: uncompressed bytes.
    ExtractingLibraries,
    /// dex2oat compiles the code (no fraction: it reports none).
    Compiling,
    /// The package is moved into place, secured and recorded; it can no
    /// longer be cancelled.
    Registering,
    /// The package is installed.
    Finished,
}

impl Step {
    /// A short stable identifier, used in logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Copying => "copying",
            Self::Verifying => "verifying",
            Self::ExtractingLibraries => "extracting_libraries",
            Self::Compiling => "compiling",
            Self::Registering => "registering",
            Self::Finished => "finished",
        }
    }
}

/// One progress report: `done` of `total` in the step's unit; `total` 0
/// when the step cannot tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub step: Step,
    pub done: u64,
    pub total: u64,
}

/// Receives an install's progress and answers whether it was cancelled.
/// Called on the installing thread.
pub trait InstallObserver: Sync {
    fn progress(&self, _p: Progress) {}

    /// True once the install should stop.
    fn cancelled(&self) -> bool {
        false
    }

    /// The data the user had kept of `package` is deleted for this install
    /// ([`crate::store::InstallPart::delete_data_of`]), and the package is
    /// not in place yet: what belongs to that data elsewhere goes now. The
    /// install can still fail, for one when another program holds a file.
    fn data_deleted(&self, _package: &str) {}
}

/// An install nobody watches.
pub struct NoObserver;

impl InstallObserver for NoObserver {}

/// A cancel flag an observer can hold.
#[derive(Debug, Default)]
pub struct CancelFlag(AtomicBool);

impl CancelFlag {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The error of a cancelled install.
pub fn cancelled_error() -> Error {
    Error::new(Code::Cancelled, "the install was cancelled")
}

/// Reports progress and checks for a cancel; the cumulative count of one
/// step.
pub(crate) struct Tracker<'a> {
    observer: &'a dyn InstallObserver,
    step: Step,
    done: u64,
    total: u64,
}

impl<'a> Tracker<'a> {
    /// Starts `step` with `total` units (0: no fraction) and reports it.
    pub fn start(observer: &'a dyn InstallObserver, step: Step, total: u64) -> Result<Self> {
        let t = Self {
            observer,
            step,
            done: 0,
            total,
        };
        t.report();
        t.check()?;
        Ok(t)
    }

    fn report(&self) {
        self.observer.progress(Progress {
            step: self.step,
            done: self.done.min(self.total),
            total: self.total,
        });
    }

    /// Fails when the install was cancelled.
    pub fn check(&self) -> Result<()> {
        if self.observer.cancelled() {
            Err(cancelled_error())
        } else {
            Ok(())
        }
    }

    /// `n` more units are done.
    pub fn advance(&mut self, n: u64) -> Result<()> {
        if self.total > 0 && n > 0 {
            self.done = self.done.saturating_add(n);
            self.report();
        }
        self.check()
    }

    /// Sets the units done to `done` (never backwards).
    pub fn advance_to(&mut self, done: u64) -> Result<()> {
        let n = done.saturating_sub(self.done);
        self.advance(n)
    }
}

/// Copies `from` to `to` in chunks, reporting each chunk to `t` and
/// stopping when the install is cancelled (the partial file is removed).
pub(crate) fn copy_file(
    from: &std::path::Path,
    to: &std::path::Path,
    t: &mut Tracker<'_>,
) -> Result<u64> {
    use std::io::{Read, Write};
    let io = |p: &std::path::Path| {
        let p = p.to_path_buf();
        move |e: std::io::Error| Error::new(Code::Io, format!("{}: {e}", p.display()))
    };
    let result = (|| {
        let mut src = std::fs::File::open(from).map_err(io(from))?;
        let dst = std::fs::File::create(to).map_err(io(to))?;
        let mut dst = std::io::BufWriter::with_capacity(1 << 20, dst);
        let mut buf = vec![0u8; 1 << 20];
        let mut copied = 0u64;
        loop {
            let n = src.read(&mut buf).map_err(io(from))?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n]).map_err(io(to))?;
            copied += n as u64;
            t.advance(n as u64)?;
        }
        dst.flush().map_err(io(to))?;
        Ok(copied)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Record {
        seen: Mutex<Vec<Progress>>,
        cancel_after: Option<usize>,
    }

    impl InstallObserver for Record {
        fn progress(&self, p: Progress) {
            self.seen.lock().unwrap().push(p);
        }
        fn cancelled(&self) -> bool {
            self.cancel_after
                .is_some_and(|n| self.seen.lock().unwrap().len() >= n)
        }
    }

    #[test]
    fn a_tracker_reports_cumulative_bytes_and_stops_on_cancel() {
        let r = Record::default();
        let mut t = Tracker::start(&r, Step::Copying, 10).unwrap();
        t.advance(4).unwrap();
        t.advance_to(10).unwrap();
        // Never past the total, never backwards.
        t.advance_to(3).unwrap();
        let seen: Vec<(u64, u64)> = r
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|p| (p.done, p.total))
            .collect();
        assert_eq!(seen, [(0, 10), (4, 10), (10, 10)]);

        // No fraction: only the start is reported.
        let r = Record::default();
        let mut t = Tracker::start(&r, Step::Compiling, 0).unwrap();
        t.advance(5).unwrap();
        assert_eq!(r.seen.lock().unwrap().len(), 1);

        let r = Record {
            cancel_after: Some(2),
            ..Default::default()
        };
        let mut t = Tracker::start(&r, Step::Copying, 10).unwrap();
        let e = t.advance(1).unwrap_err();
        assert_eq!(e.code, Code::Cancelled);
    }

    #[test]
    fn a_cancelled_copy_leaves_no_file() {
        let d = std::env::temp_dir().join(format!("andruna-pkg-progress-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let src = d.join("src.bin");
        std::fs::write(&src, vec![7u8; (3 << 20) + 5]).unwrap();
        let r = Record {
            cancel_after: Some(2),
            ..Default::default()
        };
        let mut t = Tracker::start(&r, Step::Copying, (3 << 20) + 5).unwrap();
        let dst = d.join("dst.bin");
        assert_eq!(
            copy_file(&src, &dst, &mut t).unwrap_err().code,
            Code::Cancelled
        );
        assert!(!dst.exists());

        let r = Record::default();
        let mut t = Tracker::start(&r, Step::Copying, (3 << 20) + 5).unwrap();
        assert_eq!(copy_file(&src, &dst, &mut t).unwrap(), (3 << 20) + 5);
        assert_eq!(std::fs::read(&dst).unwrap(), std::fs::read(&src).unwrap());
        let last = *r.seen.lock().unwrap().last().unwrap();
        assert_eq!((last.done, last.total), ((3 << 20) + 5, (3 << 20) + 5));
        let _ = std::fs::remove_dir_all(&d);
    }
}
