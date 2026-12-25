//! Structured logging to `%LOCALAPPDATA%\Andruna\logs`.
//!
//! One line per event in logfmt style:
//!
//! ```text
//! ts=2026-11-27T10:00:00.123Z level=info pid=1234 event=start_package package=com.example.app
//! ```
//!
//! Each process kind writes its own file (`sysd.log`, `host.log`). When a
//! file passes [`MAX_FILE_BYTES`], it is renamed to `<name>.1.log` (older
//! files shift up to `<name>.<KEEP_FILES>.log`, the oldest is deleted) and a
//! new file is started. A program that holds the file open and does not
//! share its deletion puts that off. Before [`init`] runs, events are dropped, so library
//! code used by tests logs nothing.
//!
//! A line is in the file when [`emit`] returns, also in a panic and when the
//! process is ended right after it: the lines before a crash are what the log
//! is for, and one write takes about 2 us, less than to format the line. The
//! renames of a rotation take about 1000 times that, so they are done on a
//! thread of their own while the lines go on.

use std::fmt::{Display, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Size at which a log file is rotated.
pub const MAX_FILE_BYTES: u64 = 1 << 20;
/// Rotated files kept next to the current one.
pub const KEEP_FILES: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

struct Sink {
    dir: PathBuf,
    stem: String,
    file: File,
    size: u64,
    max: u64,
    /// The size from which on the file is to be rotated.
    rotate_at: u64,
    rotating: bool,
}

static SINK: OnceLock<Arc<Mutex<Sink>>> = OnceLock::new();

fn path_of(dir: &Path, stem: &str, n: u32) -> PathBuf {
    if n == 0 {
        dir.join(format!("{stem}.log"))
    } else {
        dir.join(format!("{stem}.{n}.log"))
    }
}

fn open(dir: &Path, stem: &str) -> std::io::Result<(File, u64)> {
    let f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path_of(dir, stem, 0))?;
    let size = f.metadata()?.len();
    Ok((f, size))
}

/// Whether `path` can be renamed: not while a program has it open without
/// sharing its deletion.
fn movable(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    OpenOptions::new()
        .access_mode(DELETE)
        .open(path)
        .map(|_| ())
}

/// Shifts `<stem>.log` to `<stem>.1.log` and so on; whether `<stem>.log` is
/// free for a new file. The oldest one goes only when a file below needs its
/// place and every one of them can move: while somebody holds one, all stay
/// as they are. A second process may be rotating the same files at the same
/// moment, so a shift can still fail; the files below it then stay.
fn rotate(dir: &Path, stem: &str) -> bool {
    // The files up to the first gap, or all with the one that goes.
    let mut moved = 0;
    for n in 0..=KEEP_FILES {
        match movable(&path_of(dir, stem, n)) {
            Ok(()) => moved = n.min(KEEP_FILES - 1) + 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return false,
        }
    }
    for n in (0..moved).rev() {
        match fs::rename(path_of(dir, stem, n), path_of(dir, stem, n + 1)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return false,
            _ => {}
        }
    }
    true
}

impl Sink {
    fn new(dir: &Path, stem: &str, max: u64) -> std::io::Result<Self> {
        fs::create_dir_all(dir)?;
        let (mut file, mut size) = open(dir, stem)?;
        if size >= max {
            drop(file);
            rotate(dir, stem);
            (file, size) = open(dir, stem)?;
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            stem: stem.to_string(),
            file,
            size,
            max,
            rotate_at: max.max(size),
            rotating: false,
        })
    }

    /// Writes a line; whether the caller has to see to the rotation.
    fn write(&mut self, line: &str) -> bool {
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.size += line.len() as u64;
        }
        let full = self.size + line.len() as u64 > self.rotate_at && !self.rotating;
        self.rotating |= full;
        full
    }

    /// The rotation did not come to a new file: it is tried again when the
    /// file grew by some more, not at every line.
    fn rotate_later(&mut self) {
        self.rotate_at = self.size + self.max / 16;
        self.rotating = false;
    }
}

fn lock(sink: &Mutex<Sink>) -> MutexGuard<'_, Sink> {
    sink.lock().unwrap_or_else(|e| e.into_inner())
}

/// Rotates the files. The lines of the meantime go to the file that is
/// renamed, whose handle stays good, and are in order before those of the
/// new one.
fn renew(sink: &Mutex<Sink>) {
    let (dir, stem) = {
        let s = lock(sink);
        (s.dir.clone(), s.stem.clone())
    };
    let fresh = rotate(&dir, &stem).then(|| open(&dir, &stem));
    let mut s = lock(sink);
    if let Some(Ok((file, size))) = fresh {
        let old = std::mem::replace(&mut s.file, file);
        s.size = size;
        s.rotate_at = s.max;
        s.rotating = false;
        drop(s);
        // Closed without the lock.
        drop(old);
    } else {
        s.rotate_later();
    }
}

fn put(sink: &Arc<Mutex<Sink>>, line: &str) {
    if !lock(sink).write(line) {
        return;
    }
    let of = sink.clone();
    let started = std::thread::Builder::new()
        .name("log-rotate".into())
        .spawn(move || renew(&of));
    if started.is_err() {
        lock(sink).rotate_later();
    }
}

/// Starts logging to `<dir>\<stem>.log`. Only the first call has an effect.
pub fn init(dir: &Path, stem: &str) -> std::io::Result<()> {
    let sink = Sink::new(dir, stem, MAX_FILE_BYTES)?;
    let _ = SINK.set(Arc::new(Mutex::new(sink)));
    Ok(())
}

/// Writes `v` as a logfmt value: bare when it has no spaces, quotes, `=`
/// or control characters, otherwise quoted with escapes.
fn push_value(out: &mut String, v: &str) {
    let bare = !v.is_empty()
        && !v
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '=');
    if bare {
        out.push_str(v);
        return;
    }
    out.push('"');
    for c in v.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Formats one log line (with the trailing newline).
pub fn format_line(ts: &str, level: Level, event: &str, fields: &[(&str, &dyn Display)]) -> String {
    let mut line = format!(
        "ts={ts} level={} pid={} event=",
        level.as_str(),
        std::process::id()
    );
    push_value(&mut line, event);
    let mut buf = String::new();
    for (k, v) in fields {
        buf.clear();
        let _ = write!(buf, "{v}");
        line.push(' ');
        line.push_str(k);
        line.push('=');
        push_value(&mut line, &buf);
    }
    line.push('\n');
    line
}

/// Writes one event. Use the [`info!`](crate::info), [`warn!`](crate::warn)
/// and [`error!`](crate::error) macros.
pub fn emit(level: Level, event: &str, fields: &[(&str, &dyn Display)]) {
    let Some(sink) = SINK.get() else { return };
    let line = format_line(&crate::sys::utc_timestamp(), level, event, fields);
    put(sink, &line);
}

#[macro_export]
macro_rules! info {
    ($event:expr $(, $k:ident = $v:expr)* $(,)?) => {
        $crate::log::emit($crate::log::Level::Info, $event,
            &[$((stringify!($k), &$v as &dyn ::std::fmt::Display)),*])
    };
}

#[macro_export]
macro_rules! warn {
    ($event:expr $(, $k:ident = $v:expr)* $(,)?) => {
        $crate::log::emit($crate::log::Level::Warn, $event,
            &[$((stringify!($k), &$v as &dyn ::std::fmt::Display)),*])
    };
}

#[macro_export]
macro_rules! error {
    ($event:expr $(, $k:ident = $v:expr)* $(,)?) => {
        $crate::log::emit($crate::log::Level::Error, $event,
            &[$((stringify!($k), &$v as &dyn ::std::fmt::Display)),*])
    };
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use andruna_pkg::testkit::disk::HeldFile;

    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn line_format_quotes_values() {
        let line = format_line(
            "T",
            Level::Warn,
            "host exited",
            &[("package", &"com.example"), ("msg", &"a \"b\"\n=c")],
        );
        let pid = std::process::id();
        assert_eq!(
            line,
            format!(
                "ts=T level=warn pid={pid} event=\"host exited\" package=com.example msg=\"a \\\"b\\\"\\n=c\"\n"
            )
        );
        assert!(format_line("T", Level::Info, "x", &[("e", &"")]).contains("e=\"\""));
    }

    #[test]
    fn rotation_keeps_a_bounded_set() {
        let dir = std::env::temp_dir().join(format!("andruna-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut sink = Sink::new(&dir, "t", 100).unwrap();
        let line = format!("{}\n", "x".repeat(39));
        // An even number would end with a rotation, whose file is empty.
        for _ in 0..41 {
            if sink.write(&line) {
                let full = Mutex::new(sink);
                renew(&full);
                sink = full.into_inner().unwrap();
            }
        }
        drop(sink);
        for n in 0..=KEEP_FILES {
            let p = path_of(&dir, "t", n);
            let len = fs::metadata(&p).unwrap().len();
            assert!(len > 0 && len <= 100, "{} has {len} bytes", p.display());
        }
        assert!(!path_of(&dir, "t", KEEP_FILES + 1).exists());
        // A full file is rotated at open.
        fs::write(path_of(&dir, "t", 0), "y".repeat(200)).unwrap();
        let sink = Sink::new(&dir, "t", 100).unwrap();
        assert_eq!(sink.size, 0);
        assert_eq!(fs::metadata(path_of(&dir, "t", 1)).unwrap().len(), 200);
        drop(sink);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("andruna-log-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sink(dir: &Path, max: u64) -> Arc<Mutex<Sink>> {
        Arc::new(Mutex::new(Sink::new(dir, "t", max).unwrap()))
    }

    fn settled(sink: &Mutex<Sink>) {
        let end = Instant::now() + LONG;
        while lock(sink).rotating {
            assert!(Instant::now() < end, "the rotation does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The numbers of the lines `<thread> <n>` in every file, the oldest
    /// file first.
    fn lines(dir: &Path) -> Vec<(u32, u32)> {
        (0..=KEEP_FILES)
            .rev()
            .filter_map(|n| fs::read_to_string(path_of(dir, "t", n)).ok())
            .flat_map(|t| {
                t.lines()
                    .map(|l| {
                        let mut w = l.split(' ').map(|w| w.parse().unwrap());
                        (w.next().unwrap(), w.next().unwrap())
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The disk holds up the renames: whoever logs goes on, what is logged is
    /// in a file at once, and nothing is lost or out of order.
    #[test]
    fn a_held_rotation_holds_up_no_line() {
        let d = dir("held");
        let older = path_of(&d, "t", 1);
        fs::write(&older, "").unwrap();
        let held = HeldFile::hold(&older).unwrap();
        let s = sink(&d, 100);
        let (tx, written) = mpsc::channel();
        let writer = {
            let s = s.clone();
            std::thread::spawn(move || {
                for n in 0..200 {
                    put(&s, &format!("0 {n}\n"));
                }
                tx.send(()).unwrap();
            })
        };
        let in_time = written.recv_timeout(Duration::from_secs(10));
        // Only the current file: whoever opens the held one waits.
        let now = in_time
            .is_ok()
            .then(|| fs::read_to_string(path_of(&d, "t", 0)).unwrap());
        assert!(held.wait_asked(LONG));
        drop(held);
        writer.join().unwrap();
        let all: String = (0..200).map(|n| format!("0 {n}\n")).collect();
        assert_eq!(now.expect("a line waited for the rotation"), all);
        settled(&s);
        put(&s, "0 200\n");
        settled(&s);
        assert_eq!(lines(&d), (0..=200).map(|n| (0, n)).collect::<Vec<_>>());
        assert!(fs::metadata(path_of(&d, "t", 0)).unwrap().len() < 100);
        drop(s);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Many threads, over the first rotations: every line once, those of
    /// each thread in order.
    #[test]
    fn lines_of_many_threads_stay_whole_and_in_order() {
        let d = dir("many");
        // About 28,000 bytes, which take three files.
        let s = sink(&d, 10_000);
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let s = s.clone();
                std::thread::spawn(move || {
                    for n in 0..500 {
                        put(&s, &format!("{t} {n}\n"));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        settled(&s);
        let got = lines(&d);
        assert_eq!(got.len(), 8 * 500);
        for t in 0..8 {
            let of: Vec<u32> = got.iter().filter(|l| l.0 == t).map(|l| l.1).collect();
            assert_eq!(of, (0..500).collect::<Vec<_>>());
        }
        assert!(path_of(&d, "t", 1).exists());
        drop(s);
        fs::remove_dir_all(&d).unwrap();
    }

    /// A viewer has the full file open: the older ones are not shifted out
    /// for nothing, and the rotation comes when the viewer is gone.
    #[test]
    fn a_file_somebody_holds_costs_no_older_one() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_WRITE: u32 = 3;
        let d = dir("viewer");
        for n in 1..=KEEP_FILES {
            fs::write(path_of(&d, "t", n), format!("9 {n}\n")).unwrap();
        }
        let s = sink(&d, 1000);
        put(&s, "0 0\n");
        let viewer = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .open(path_of(&d, "t", 0))
            .unwrap();
        for n in 1..500 {
            put(&s, &format!("0 {n}\n"));
        }
        settled(&s);
        for n in 1..=KEEP_FILES {
            let old = fs::read_to_string(path_of(&d, "t", n)).unwrap();
            assert_eq!(old, format!("9 {n}\n"));
        }
        drop(viewer);
        for n in 500..600 {
            put(&s, &format!("0 {n}\n"));
            settled(&s);
        }
        assert_eq!(fs::read_to_string(path_of(&d, "t", 2)).unwrap(), "9 1\n");
        let ours: Vec<_> = lines(&d).into_iter().filter(|l| l.0 == 0).collect();
        assert_eq!(ours, (0..600).map(|n| (0, n)).collect::<Vec<_>>());
        drop(s);
        fs::remove_dir_all(&d).unwrap();
    }

    /// The same for each of the older files: none is deleted, replaced or
    /// moved while one of them is held, and every line is kept.
    #[test]
    fn an_older_file_somebody_holds_costs_none() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_WRITE: u32 = 3;
        for held in 1..=KEEP_FILES {
            let d = dir(&format!("viewer-{held}"));
            for n in 1..=KEEP_FILES {
                fs::write(path_of(&d, "t", n), format!("9 {n}\n")).unwrap();
            }
            let s = sink(&d, 1000);
            let viewer = OpenOptions::new()
                .read(true)
                .share_mode(SHARE_READ_WRITE)
                .open(path_of(&d, "t", held))
                .unwrap();
            for n in 0..500 {
                put(&s, &format!("0 {n}\n"));
            }
            settled(&s);
            for n in 1..=KEEP_FILES {
                let old = fs::read_to_string(path_of(&d, "t", n)).unwrap_or_default();
                assert_eq!(old, format!("9 {n}\n"), "file {n} while {held} is held");
            }
            drop(viewer);
            for n in 500..600 {
                put(&s, &format!("0 {n}\n"));
                settled(&s);
            }
            for n in 2..=KEEP_FILES {
                let old = fs::read_to_string(path_of(&d, "t", n)).unwrap();
                assert_eq!(old, format!("9 {}\n", n - 1), "after {held} was held");
            }
            let ours: Vec<_> = lines(&d).into_iter().filter(|l| l.0 == 0).collect();
            assert_eq!(ours, (0..600).map(|n| (0, n)).collect::<Vec<_>>());
            drop(s);
            fs::remove_dir_all(&d).unwrap();
        }
    }

    /// A file that is not there takes the one below it; none above moves.
    #[test]
    fn a_gap_costs_no_older_file() {
        for gap in 1..=KEEP_FILES {
            let d = dir(&format!("gap-{gap}"));
            for n in (0..=KEEP_FILES).filter(|n| *n != gap) {
                fs::write(path_of(&d, "t", n), format!("9 {n}\n")).unwrap();
            }
            assert!(rotate(&d, "t"));
            assert!(!path_of(&d, "t", 0).exists());
            for n in 1..=KEEP_FILES {
                let from = if n <= gap { n - 1 } else { n };
                let now = fs::read_to_string(path_of(&d, "t", n)).unwrap();
                assert_eq!(now, format!("9 {from}\n"), "file {n}, gap {gap}");
            }
            fs::remove_dir_all(&d).unwrap();
        }
    }
}
