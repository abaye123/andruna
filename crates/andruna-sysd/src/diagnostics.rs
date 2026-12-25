//! Missing-function counters per package
//! ([03-components.md](../../docs/spec/03-components.md#cross-cutting-missing-function-counters)).
//!
//! A host process reports the stubbed or unimplemented entry points its app
//! called (`ReportMissingFunctions`); sysd adds them to the package's
//! counters in `diagnostics\<package>.missing` and the manager's
//! Diagnostics page reads them (`GetMissingFunctions`). The file is UTF-8,
//! one `<calls>\t<name>` line per entry, most-called first; it survives
//! restarts and is removed with the package's data.
//!
//! The reports come on threads that must not wait for the disk (one reads
//! every line of the system server), so [`add`] only counts in memory and
//! sysd's file writer reads and writes the file. [`read`] gives what is
//! counted by now, written or not. sysd's normal end waits for the writer; a
//! kill loses the reports that were not written yet.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use andruna_ipc::{MissingFunction, is_valid_package_name};

use crate::file_writer::writer;

/// Entries kept per package; the least-called are dropped beyond this.
pub const MAX_ENTRIES: usize = 500;

/// Longest accepted entry name, in bytes.
pub const MAX_NAME: usize = 200;

/// The counters of one file.
#[derive(Default)]
struct Counters {
    /// The calls by name: those of the file as well once it was read.
    calls: HashMap<String, u64>,
    /// What the file held is in `calls`; nobody else writes it from then on.
    loaded: bool,
    /// The last change, in milliseconds since the Unix epoch; 0: none.
    updated_ms: u64,
}

/// The counters by their file. Held for moments, never while the disk works.
static COUNTERS: Mutex<Option<HashMap<PathBuf, Counters>>> = Mutex::new(None);

/// One file is read at a time, and none twice.
static LOADING: Mutex<()> = Mutex::new(());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` on the counters of `path`.
fn with<R>(path: &Path, f: impl FnOnce(&mut Counters) -> R) -> R {
    let mut all = lock(&COUNTERS);
    let all = all.get_or_insert_default();
    f(all.entry(path.to_path_buf()).or_default())
}

fn millis(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn file(dir: &Path, package: &str) -> io::Result<PathBuf> {
    if !is_valid_package_name(package) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid package name",
        ));
    }
    Ok(dir.join(format!("{package}.missing")))
}

fn parse(text: &str) -> impl Iterator<Item = (String, u64)> {
    text.lines().filter_map(|l| {
        let (calls, name) = l.split_once('\t')?;
        Some((name.to_string(), calls.parse().ok()?))
    })
}

impl Counters {
    fn count(&mut self, name: String, calls: u64) {
        let c = self.calls.entry(name).or_default();
        *c = c.saturating_add(calls);
    }

    /// The entries, most-called first; those beyond [`MAX_ENTRIES`] go.
    fn entries(&mut self) -> Vec<MissingFunction> {
        let mut v: Vec<MissingFunction> = self
            .calls
            .iter()
            .map(|(name, calls)| MissingFunction {
                name: name.clone(),
                calls: *calls,
            })
            .collect();
        v.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.name.cmp(&b.name)));
        for e in v.drain(MAX_ENTRIES.min(v.len())..) {
            self.calls.remove(&e.name);
        }
        v
    }
}

/// Adds what the file at `path` holds to its counters, once.
fn load(path: &Path) -> io::Result<()> {
    let _one = lock(&LOADING);
    if with(path, |c| c.loaded) {
        return Ok(());
    }
    let (text, written) = match writer().load(path) {
        Ok(t) => {
            // A state that is not in the file's place yet is about now.
            let at = std::fs::metadata(path).and_then(|m| m.modified());
            (t, millis(at.unwrap_or_else(|_| SystemTime::now())))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (String::new(), 0),
        Err(e) => return Err(e),
    };
    with(path, |c| {
        for (name, calls) in parse(&text) {
            c.count(name, calls);
        }
        c.loaded = true;
        c.updated_ms = c.updated_ms.max(written);
    });
    Ok(())
}

/// The counters of `package`, most-called first, and when they last changed
/// (milliseconds since the Unix epoch, 0 when there are none). May wait for
/// the disk the first time.
pub fn read(dir: &Path, package: &str) -> io::Result<(u64, Vec<MissingFunction>)> {
    let path = file(dir, package)?;
    load(&path)?;
    Ok(with(&path, |c| (c.updated_ms, c.entries())))
}

/// Adds a report to the counters of `package`, without waiting for the disk.
/// Entries with an empty, over-long or multi-line name are ignored.
pub fn add(dir: &Path, package: &str, report: &[MissingFunction]) -> io::Result<()> {
    let path = file(dir, package)?;
    let good = |e: &&MissingFunction| {
        !e.name.is_empty() && e.name.len() <= MAX_NAME && !e.name.contains(['\t', '\n', '\r'])
    };
    with(&path, |c| {
        for e in report.iter().filter(good) {
            c.count(e.name.clone(), e.calls);
            // Not without a limit while the writer waits for the disk.
            if c.calls.len() >= 2 * MAX_ENTRIES {
                c.entries();
            }
        }
        c.updated_ms = millis(SystemTime::now());
    });
    let of = path.clone();
    writer().keep_made(&path, move || {
        load(&of)?;
        let entries = with(&of, Counters::entries);
        let text: String = entries
            .iter()
            .map(|e| format!("{}\t{}\n", e.calls, e.name))
            .collect();
        Ok(text.into_bytes())
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use andruna_pkg::testkit::disk::HeldFile;

    use super::*;

    const LONG: Duration = Duration::from_secs(60);

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("andruna-diag-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    /// What the files say, in a sysd that did not count anything itself.
    fn next_run(dir: &Path, package: &str) -> Vec<MissingFunction> {
        assert!(writer().flush_files(LONG).is_empty());
        lock(&COUNTERS)
            .get_or_insert_default()
            .remove(&file(dir, package).unwrap());
        read(dir, package).unwrap().1
    }

    /// The thread that reads the system server's lines reports: while the
    /// disk holds the file, every report is taken at once and is in what is
    /// read, and all of them are in the file in the end.
    #[test]
    fn a_held_disk_holds_up_no_report() {
        let dir = dir("held");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.b.missing");
        fs::write(&path, "5\tlx:x\n").unwrap();
        let held = HeldFile::hold(&path).unwrap();
        let (tx, taken) = mpsc::channel();
        let d = Arc::new(dir.clone());
        let reports = {
            let d = d.clone();
            std::thread::spawn(move || {
                for i in 0..200 {
                    add(
                        &d,
                        "a.b",
                        &[mf("lx:x", 1), mf(&format!("lx:f{}", i % 3), 1)],
                    )
                    .unwrap();
                }
                tx.send(()).unwrap();
            })
        };
        let in_time = taken.recv_timeout(Duration::from_secs(10));
        drop(held);
        reports.join().unwrap();
        assert!(in_time.is_ok(), "a report waited for the disk");
        let all = vec![
            mf("lx:x", 205),
            mf("lx:f0", 67),
            mf("lx:f1", 67),
            mf("lx:f2", 66),
        ];
        assert_eq!(read(&dir, "a.b").unwrap().1, all);
        assert_eq!(next_run(&dir, "a.b"), all);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn mf(name: &str, calls: u64) -> MissingFunction {
        MissingFunction {
            name: name.into(),
            calls,
        }
    }

    #[test]
    fn reports_add_up_most_called_first() {
        let dir = dir("test");
        assert_eq!(read(&dir, "a.b").unwrap(), (0, vec![]));
        add(
            &dir,
            "a.b",
            &[mf("lx:x", 2), mf("service:y", 1), mf("bad\tname", 9)],
        )
        .unwrap();
        add(&dir, "a.b", &[mf("service:y", 5), mf("", 3)]).unwrap();
        let (updated, entries) = read(&dir, "a.b").unwrap();
        assert!(updated > 0);
        assert_eq!(entries, vec![mf("service:y", 6), mf("lx:x", 2)]);
        assert!(read(&dir, "..").is_err());
        assert!(add(&dir, "a/b", &[]).is_err());

        let many: Vec<_> = (0..MAX_ENTRIES as u64 + 20)
            .map(|i| mf(&format!("lx:f{i}"), i + 10))
            .collect();
        add(&dir, "c.d", &many).unwrap();
        let (_, entries) = read(&dir, "c.d").unwrap();
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0].calls, MAX_ENTRIES as u64 + 29);
        assert_eq!(next_run(&dir, "c.d"), entries);
        assert_eq!(
            next_run(&dir, "a.b"),
            vec![mf("service:y", 6), mf("lx:x", 2)]
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
