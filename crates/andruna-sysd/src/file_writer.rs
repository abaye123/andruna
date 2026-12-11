//! One thread that writes the small files of sysd's stores (ADR 0206).
//!
//! Replacing a file can take seconds (ADR 0204), so a store that changes
//! while a client, an app or a window's messages wait gives its new content
//! to [`writer`] and goes on. Of each file only the newest content waits: an
//! older one never replaces it. The content goes to `<name>.tmp`, is synced
//! and renamed over the file, so a reader sees the old or the new one.
//!
//! A write that fails is tried again, soon and then at doubling times up to
//! a minute, until it succeeds or a newer content takes its place. sysd
//! waits for what is left before it exits ([`FileWriter::flush`]); what a
//! kill loses is the change whose write had not ended.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::warn;

/// The first wait after a failed write; a virus scanner can hold a file
/// open for a moment.
const RETRY_FIRST: Duration = Duration::from_millis(50);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// From this failure on the disk refuses rather than waits: it is logged.
const FAILURES_LOGGED: u32 = 4;

/// The new content of a file.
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

struct Waiting {
    path: PathBuf,
    content: Content,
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

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
}

/// See the module's documentation; [`writer`] is sysd's.
#[derive(Clone, Default)]
pub struct FileWriter(Arc<Shared>);

/// sysd's writer.
pub fn writer() -> &'static FileWriter {
    static WRITER: LazyLock<FileWriter> = LazyLock::new(FileWriter::default);
    &WRITER
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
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
            let r = replace(&w.path, &w.content.data).map(|()| (w.content.written)());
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
    /// Writes `content` to `path` later, in place of one that waits. Call it
    /// with the store's lock held, so contents come in the order of the
    /// changes; it never waits for the disk.
    pub fn save(&self, path: &Path, content: Content) {
        let mut g = self.0.queue();
        let due = Instant::now();
        match g.waiting.iter_mut().find(|w| w.path == path) {
            Some(w) => {
                w.content = content;
                w.due = due;
                w.failures = 0;
            }
            None => g.waiting.push(Waiting {
                path: path.to_path_buf(),
                content,
                due,
                failures: 0,
            }),
        }
        if g.running {
            self.0.changed.notify_all();
            return;
        }
        g.running = true;
        let shared = self.0.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("file-writer".into())
            .spawn(move || shared.run())
        {
            // It stays in the queue: the next change starts the thread.
            g.running = false;
            warn!("file_not_written", file = path.display(), error = e);
        }
    }

    /// Waits until every file is written, at most `limit`; returns those
    /// that are not. Failed writes are tried again at once.
    pub fn flush(&self, limit: Duration) -> Vec<PathBuf> {
        let end = Instant::now() + limit;
        let mut g = self.0.queue();
        for w in &mut g.waiting {
            w.due = Instant::now();
            w.failures = 0;
        }
        self.0.changed.notify_all();
        while g.running {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            g = self
                .0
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
        d
    }

    #[test]
    fn a_held_disk_holds_nobody_and_the_newest_content_wins() {
        let d = dir("held");
        let (a, b) = (d.join("a.txt"), d.join("sub").join("b.txt"));
        let w = FileWriter::default();
        w.save(&a, Content::new("0"));
        assert!(w.flush(LONG).is_empty());
        let held = HeldFile::hold(&a).unwrap();
        let told = Arc::new(Mutex::new(Vec::new()));
        let content = |n: u32| {
            let told = told.clone();
            Content::new(n.to_string()).then(move || told.lock().unwrap().push(n))
        };
        w.save(&a, content(1));
        assert!(held.wait_asked(LONG));
        // The writer waits in its rename; the stores go on.
        let t = Instant::now();
        for n in 2..200 {
            w.save(&a, content(n));
        }
        w.save(&b, Content::new("b"));
        assert!(t.elapsed() < Duration::from_secs(2));
        let left = w.flush(Duration::from_millis(50));
        assert_eq!(left, [a.clone(), a.clone(), b.clone()]);
        assert!(told.lock().unwrap().is_empty());
        drop(held);
        assert!(w.flush(LONG).is_empty());
        assert_eq!(fs::read_to_string(&a).unwrap(), "199");
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
        // The contents between were never written.
        assert_eq!(*told.lock().unwrap(), [1, 199]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_write_is_tried_again_until_it_succeeds() {
        let d = dir("fails");
        let a = d.join("a.txt");
        let w = FileWriter::default();
        w.save(&a, Content::new("old"));
        assert!(w.flush(LONG).is_empty());
        // Shared for reading only: nobody can replace it.
        const FILE_SHARE_READ: u32 = 1;
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&a)
            .unwrap();
        w.save(&a, Content::new("new"));
        let left = w.flush(Duration::from_millis(300));
        assert_eq!(left, std::slice::from_ref(&a));
        assert_eq!(fs::read_to_string(&a).unwrap(), "old");
        drop(open);
        assert!(w.flush(LONG).is_empty());
        assert_eq!(fs::read_to_string(&a).unwrap(), "new");
        assert_eq!(retry_after(1), RETRY_FIRST);
        assert_eq!(retry_after(99), RETRY_MAX);
        fs::remove_dir_all(&d).unwrap();
    }
}
