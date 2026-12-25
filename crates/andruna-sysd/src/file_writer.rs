//! The threads that write the small files of sysd's stores (ADR 0206).
//!
//! Replacing a file can take seconds (ADR 0204), so a store that changes
//! while a client, an app or a window's messages wait gives its new content
//! to [`writer`] and goes on. Of each file only the newest content waits: an
//! older one never replaces it.
//!
//! A store's state goes through [`FileWriter::keep`]: one thread writes it
//! beside the file ([`state_file`]), which is soon done, and another one
//! replaces the file with it. sysd waits for the first only before it exits
//! ([`FileWriter::flush`]); the next start finds what the second did not
//! come to. What a kill loses is the change that was not written yet.
//! [`FileWriter::save`] is for a file that another program reads: it
//! replaces the file at once and then tells.
//!
//! A write that fails is tried again, soon and then at doubling times up to
//! a minute, until it succeeds or a newer content takes its place.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{state_file, warn};

/// The first wait after a failed write; a virus scanner can hold a file
/// open for a moment.
const RETRY_FIRST: Duration = Duration::from_millis(50);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// From this failure on the disk refuses rather than waits: it is logged.
const FAILURES_LOGGED: u32 = 4;

/// The new content of a file for [`FileWriter::save`].
pub struct Content {
    data: Vec<u8>,
    written: Box<dyn Fn() + Send>,
}

impl Content {
    pub fn new(data: impl Into<Vec<u8>>) -> Self {
        Self {
            data: data.into(),
            written: Box::new(|| {}),
        }
    }

    /// Runs `f` on the writer's thread once the file has the content. Not
    /// for one that a newer content replaced while it waited.
    pub fn then(mut self, f: impl Fn() + Send + 'static) -> Self {
        self.written = Box::new(f);
        self
    }
}

/// What a thread does for a file; tried again when it fails.
type Job = Box<dyn Fn() -> io::Result<()> + Send>;

struct Waiting {
    path: PathBuf,
    job: Job,
    due: Instant,
    failures: u32,
}

#[derive(Default)]
struct Queue {
    /// At most one for each file, the one that waits longest first.
    waiting: Vec<Waiting>,
    writing: Option<PathBuf>,
    /// The thread runs; it ends when nothing waits.
    running: bool,
}

/// A thread and what waits for it.
#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
}

/// See the module's documentation; [`writer`] is sysd's.
#[derive(Clone, Default)]
pub struct FileWriter {
    keeper: Arc<Shared>,
    replacer: Arc<Shared>,
}

/// sysd's writer.
pub fn writer() -> &'static FileWriter {
    static WRITER: LazyLock<FileWriter> = LazyLock::new(FileWriter::default);
    &WRITER
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `job` is the next one for `path`, in place of one that waits.
    fn add(self: &Arc<Self>, name: &str, path: &Path, job: Job) {
        let mut g = self.queue();
        let due = Instant::now();
        match g.waiting.iter_mut().find(|w| w.path == path) {
            Some(w) => {
                w.job = job;
                w.due = due;
                w.failures = 0;
            }
            None => g.waiting.push(Waiting {
                path: path.to_path_buf(),
                job,
                due,
                failures: 0,
            }),
        }
        if g.running {
            self.changed.notify_all();
            return;
        }
        g.running = true;
        let shared = self.clone();
        if let Err(e) = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || shared.run())
        {
            // It stays in the queue: the next change starts the thread.
            g.running = false;
            warn!("file_not_written", file = path.display(), error = e);
        }
    }

    fn run(&self) {
        let mut g = self.queue();
        loop {
            let now = Instant::now();
            let Some(i) = g.waiting.iter().position(|w| w.due <= now) else {
                let Some(next) = g.waiting.iter().map(|w| w.due).min() else {
                    break;
                };
                g = self
                    .changed
                    .wait_timeout(g, next.saturating_duration_since(now))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            };
            let mut w = g.waiting.remove(i);
            g.writing = Some(w.path.clone());
            drop(g);
            let r = (w.job)();
            if let Err(e) = &r {
                w.failures += 1;
                if w.failures == FAILURES_LOGGED {
                    warn!("file_not_written", file = w.path.display(), error = e);
                }
            }
            g = self.queue();
            g.writing = None;
            if r.is_err() && !g.waiting.iter().any(|n| n.path == w.path) {
                w.due = Instant::now() + retry_after(w.failures);
                g.waiting.push(w);
            }
            self.changed.notify_all();
        }
        g.running = false;
        self.changed.notify_all();
    }

    /// Waits until nothing is left, at most `limit`; returns the files that
    /// are. Failed jobs are tried again at once.
    fn flush(&self, limit: Duration) -> Vec<PathBuf> {
        let end = Instant::now() + limit;
        let mut g = self.queue();
        for w in &mut g.waiting {
            w.due = Instant::now();
            w.failures = 0;
        }
        self.changed.notify_all();
        while g.running {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            g = self
                .changed
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let writing = g.writing.iter().cloned();
        let waiting = g.waiting.iter().map(|w| w.path.clone());
        writing.chain(waiting).collect()
    }
}

fn retry_after(failures: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << (failures - 1).min(16))
        .min(RETRY_MAX)
}

/// Writes `path` through a temporary file beside it.
fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)
}

impl FileWriter {
    /// Makes `data` the state of `path` later, in place of one that waits.
    /// Call it with the store's lock held, so states come in the order of
    /// the changes; it never waits for the disk. [`FileWriter::load`] reads
    /// it.
    pub fn keep(&self, path: &Path, data: impl Into<Vec<u8>>) {
        let (file, data, after) = (path.to_path_buf(), data.into(), self.clone());
        let job = move || {
            state_file::keep(&file, &data)?;
            after.settle(&file);
            Ok(())
        };
        self.keeper.add("file-writer", path, Box::new(job));
    }

    /// As [`FileWriter::keep`], with a state that `make` gives on the
    /// writer's thread, when its turn comes: it may read from the disk, and a
    /// burst of changes makes one state. An error of `make` is one of the
    /// write.
    pub fn keep_made(&self, path: &Path, make: impl Fn() -> io::Result<Vec<u8>> + Send + 'static) {
        let (file, after) = (path.to_path_buf(), self.clone());
        let job = move || {
            state_file::keep(&file, &make()?)?;
            after.settle(&file);
            Ok(())
        };
        self.keeper.add("file-writer", path, Box::new(job));
    }

    /// Deletes `path` and its states later, in place of a state that waits
    /// and after one that is being written. A state given after this one is
    /// written as usual.
    pub fn remove(&self, path: &Path) {
        let file = path.to_path_buf();
        let job = move || state_file::remove(&file);
        self.keeper.add("file-writer", path, Box::new(job));
    }

    /// The newest state of `path`. One that a run before did not put in the
    /// file's place goes there now, in the background.
    pub fn load(&self, path: &Path) -> io::Result<String> {
        let (data, beside) = state_file::read(path)?;
        if beside {
            self.settle(path);
        }
        String::from_utf8(data).map_err(io::Error::other)
    }

    fn settle(&self, path: &Path) {
        let file = path.to_path_buf();
        let job = Box::new(move || state_file::settle(&file));
        self.replacer.add("file-replacer", path, job);
    }

    /// Writes `content` to `path` later, in place of one that waits, as
    /// [`FileWriter::keep`] but without a state beside the file.
    pub fn save(&self, path: &Path, content: Content) {
        let file = path.to_path_buf();
        let job = move || replace(&file, &content.data).map(|()| (content.written)());
        self.replacer.add("file-replacer", path, Box::new(job));
    }

    /// Waits until every state is kept, at most `limit`; returns the files
    /// whose newest state is not. Failed writes are tried again at once.
    pub fn flush(&self, limit: Duration) -> Vec<PathBuf> {
        self.keeper.flush(limit)
    }

    /// Waits until the files themselves are written, at most `limit`;
    /// returns those that are not. Nothing in sysd has to wait for that.
    pub fn flush_files(&self, limit: Duration) -> Vec<PathBuf> {
        let end = Instant::now() + limit;
        let mut left = self.keeper.flush(limit);
        let rest = end.saturating_duration_since(Instant::now());
        left.extend(self.replacer.flush(rest));
        left
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;

    use andruna_pkg::testkit::disk::HeldFile;

    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("andruna-file-writer-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_held_disk_holds_nobody_and_the_newest_content_wins() {
        let d = dir("held");
        let (a, b) = (d.join("a.txt"), d.join("sub").join("b.txt"));
        let w = FileWriter::default();
        w.save(&a, Content::new("0"));
        assert!(w.flush_files(LONG).is_empty());
        let held = HeldFile::hold(&a).unwrap();
        let told = Arc::new(Mutex::new(Vec::new()));
        let content = |n: u32| {
            let told = told.clone();
            Content::new(n.to_string()).then(move || told.lock().unwrap().push(n))
        };
        w.save(&a, content(1));
        assert!(held.wait_asked(LONG));
        // The thread waits in its rename; the callers go on.
        let t = Instant::now();
        for n in 2..200 {
            w.save(&a, content(n));
        }
        w.save(&b, Content::new("b"));
        assert!(t.elapsed() < Duration::from_secs(2));
        let left = w.flush_files(Duration::from_millis(50));
        assert_eq!(left, [a.clone(), a.clone(), b.clone()]);
        assert!(told.lock().unwrap().is_empty());
        drop(held);
        assert!(w.flush_files(LONG).is_empty());
        assert_eq!(fs::read_to_string(&a).unwrap(), "199");
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        // The contents between were never written.
        assert_eq!(*told.lock().unwrap(), [1, 199]);
        fs::remove_dir_all(&d).unwrap();
    }

    /// sysd ends while the disk holds up the replacement, and starts again:
    /// nothing is lost, and the old process's rename, which is still under
    /// way, does not bring its state back.
    #[test]
    fn a_state_outlives_an_end_while_its_replacement_is_held() {
        let d = dir("end");
        let a = d.join("a.txt");
        let old = FileWriter::default();
        old.keep(&a, "0");
        assert!(old.flush_files(LONG).is_empty());
        assert_eq!(names(&d), ["a.txt"]);
        let held = HeldFile::hold(&a).unwrap();
        old.keep(&a, "1");
        assert!(held.wait_asked(LONG));
        // A change during the wait is kept as well, and soon.
        old.keep(&a, "2");
        assert!(old.flush(LONG).is_empty());
        assert_eq!(
            old.flush_files(Duration::from_millis(50)),
            [a.clone(), a.clone()]
        );

        // The next run, with the old one's rename still waiting.
        let new = FileWriter::default();
        assert_eq!(new.load(&a).unwrap(), "2");
        new.keep(&a, "3");
        assert!(new.flush(LONG).is_empty());
        let again = FileWriter::default();
        assert_eq!(again.load(&a).unwrap(), "3");
        drop(held);
        for w in [&old, &new, &again] {
            assert!(w.flush_files(LONG).is_empty());
        }
        assert_eq!(fs::read_to_string(&a).unwrap(), "3");
        assert_eq!(names(&d), ["a.txt"]);
        fs::remove_dir_all(&d).unwrap();
    }

    /// A rename that waits fails once the state it moves is deleted.
    #[test]
    fn a_deleted_state_does_not_land() {
        let d = dir("late");
        let a = d.join("a.txt");
        fs::write(&a, "file").unwrap();
        let held = HeldFile::hold(&a).unwrap();
        state_file::keep(&a, b"old").unwrap();
        let late = {
            let a = a.clone();
            std::thread::spawn(move || state_file::settle(&a))
        };
        assert!(held.wait_asked(LONG));
        state_file::keep(&a, b"new").unwrap();
        assert_eq!(names(&d), ["a.txt", "a.txt.next.1", "a.txt.next.2"]);
        fs::remove_file(d.join("a.txt.next.1")).unwrap();
        drop(held);
        let r = late.join().unwrap();
        println!("the late rename: {r:?}");
        assert_eq!(fs::read_to_string(&a).unwrap(), "file");
        assert_eq!(state_file::read(&a).unwrap(), (b"new".to_vec(), true));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn states_left_by_an_earlier_run() {
        let d = dir("left");
        let a = d.join("a.txt");
        let w = FileWriter::default();
        assert!(w.load(&a).is_err());
        fs::write(&a, "0").unwrap();
        // Not states: other names, and a cut temporary file.
        for n in ["a.txt.next.x", "a.txt.next.07", "a.tmp", "b.txt.next.99"] {
            fs::write(d.join(n), "cut").unwrap();
        }
        assert_eq!(w.load(&a).unwrap(), "0");
        fs::write(d.join("a.txt.next.9"), "nine").unwrap();
        fs::write(d.join("a.txt.next.10"), "ten").unwrap();
        // Read, then the next write comes before anything was replaced.
        assert_eq!(state_file::read(&a).unwrap(), (b"ten".to_vec(), true));
        state_file::keep(&a, b"eleven").unwrap();
        assert_eq!(
            fs::read_to_string(d.join("a.txt.next.11")).unwrap(),
            "eleven"
        );
        assert_eq!(w.load(&a).unwrap(), "eleven");
        assert!(w.flush_files(LONG).is_empty());
        assert_eq!(fs::read_to_string(&a).unwrap(), "eleven");
        assert_eq!(
            names(&d),
            ["a.txt", "a.txt.next.07", "a.txt.next.x", "b.txt.next.99"]
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_write_is_tried_again_until_it_succeeds() {
        let d = dir("fails");
        let a = d.join("a.txt");
        let w = FileWriter::default();
        w.keep(&a, "old");
        assert!(w.flush_files(LONG).is_empty());
        // Shared for reading only: nobody can replace it.
        const FILE_SHARE_READ: u32 = 1;
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&a)
            .unwrap();
        w.keep(&a, "new");
        assert!(w.flush(LONG).is_empty());
        let left = w.flush_files(Duration::from_millis(300));
        assert_eq!(left, std::slice::from_ref(&a));
        assert_eq!(fs::read_to_string(&a).unwrap(), "old");
        assert_eq!(w.load(&a).unwrap(), "new");
        drop(open);
        assert!(w.flush_files(LONG).is_empty());
        assert_eq!(fs::read_to_string(&a).unwrap(), "new");
        assert_eq!(retry_after(1), RETRY_FIRST);
        assert_eq!(retry_after(99), RETRY_MAX);
        fs::remove_dir_all(&d).unwrap();
    }
}
