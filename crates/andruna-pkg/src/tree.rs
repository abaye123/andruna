//! Moving package files between directories without renaming directories.
//!
//! On Windows, renaming a directory whose files were written moments ago
//! can block for up to a minute while an on-access scanner (antivirus)
//! still holds the new files open: a directory with open files below it
//! cannot be renamed, and the scanner's file system filter holds the
//! rename until its scans finish instead of failing it. Renaming the files
//! themselves is not held (measured on the development machine: 46.6 s for
//! the rename of a directory holding one freshly written 8 MB file, 1 to
//! 3 ms for the rename of the file; see `docs/plan/phase2/pkg.md`).
//!
//! So the store never renames a directory of fresh files: an install
//! builds the package in a staging directory and then moves the files one
//! by one into the package directory, which keeps its name. Every move is
//! recorded so a failure can put each file back ([`Moves::undo`]).

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// `ERROR_SHARING_VIOLATION`: another handle denies the access a rename
/// needs. Short-lived (a scanner opening the file without
/// `FILE_SHARE_DELETE`), so the rename is tried again.
const ERROR_SHARING_VIOLATION: i32 = 32;

/// `ERROR_ACCESS_DENIED`: also what a rename of a file another program
/// holds can report (for example a file already marked for deletion).
const ERROR_ACCESS_DENIED: i32 = 5;

/// `DELETE` access: what a rename or delete of a file needs.
const DELETE: u32 = 0x0001_0000;

/// All sharing modes: the probe of [`held`] blocks nobody.
const SHARE_ALL: u32 = 7;

/// Whether an error of a rename or delete means that another program holds
/// the file open (without `FILE_SHARE_DELETE`), rather than that it cannot
/// be done at all.
pub fn is_held(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
    )
}

/// The files below `dir` (relative to it) that another program holds open
/// so that they cannot be renamed or deleted: opening them for `DELETE`
/// fails with a sharing violation. The probe shares everything, so it
/// holds up no one.
pub fn held(dir: &Path) -> Vec<PathBuf> {
    use std::os::windows::fs::OpenOptionsExt;
    files(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|rel| {
            let r = std::fs::OpenOptions::new()
                .access_mode(DELETE)
                .share_mode(SHARE_ALL)
                .open(dir.join(rel));
            matches!(r, Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
        })
        .collect()
}

/// How long [`rename_file`] tries.
const RENAME_WAIT: Duration = Duration::from_millis(2550);

/// Renames file `from` to `to` (replacing `to`), trying again with backoff
/// while Windows reports a sharing violation, for about 2.5 s. Other errors
/// are returned at once.
pub fn rename_file(from: &Path, to: &Path) -> io::Result<()> {
    rename_file_until(from, to, Instant::now() + RENAME_WAIT)
}

/// [`rename_file`] that tries until `until`, and once when that is past.
/// The waits are 10, 20, 40, ... ms, 1.28 s at most.
fn rename_file_until(from: &Path, to: &Path, until: Instant) -> io::Result<()> {
    let mut wait = Duration::from_millis(10);
    loop {
        match std::fs::rename(from, to) {
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(e);
                }
                std::thread::sleep(wait.min(left));
                wait = (wait * 2).min(Duration::from_millis(1280));
            }
            r => return r,
        }
    }
}

/// The files below `dir` (not directories), as paths relative to it,
/// sorted. A missing `dir` has none.
pub fn files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    fn walk(base: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
        let rd = match std::fs::read_dir(base.join(rel)) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound && rel.as_os_str().is_empty() => {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        for e in rd {
            let e = e?;
            let path = rel.join(e.file_name());
            if e.file_type()?.is_dir() {
                walk(base, &path, out)?;
            } else {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, Path::new(""), &mut out)?;
    out.sort();
    Ok(out)
}

/// A file as it was when a [`Listing`] was made.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct Seen {
    /// Relative to the listed directory; empty for that itself.
    path: String,
    size: u64,
    created: u64,
    written: u64,
}

/// The files below a directory with their sizes and times, to tell later
/// whether anything was added or written since.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing(Vec<Seen>);

impl Listing {
    /// Of the files below `dir`; empty when there are none. A directory
    /// that cannot be read is listed itself, and so is `dir` when it is a
    /// link: nothing is looked at through one.
    pub fn of(dir: &Path) -> Self {
        let mut l = Self::default();
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => l.walk(dir, Path::new("")),
            Ok(m) => l.add(Path::new(""), Some(&m)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => l.add(Path::new(""), None),
        }
        l
    }

    fn walk(&mut self, base: &Path, rel: &Path) {
        // The entry's own metadata can be old for a file that is open.
        let look = |rel: &Path| std::fs::symlink_metadata(base.join(rel));
        let Ok(entries) = std::fs::read_dir(base.join(rel)).and_then(Iterator::collect) else {
            return self.add(rel, look(rel).ok().as_ref());
        };
        let entries: Vec<std::fs::DirEntry> = entries;
        for e in entries {
            let path = rel.join(e.file_name());
            match look(&path) {
                Ok(m) if m.is_dir() => self.walk(base, &path),
                Ok(m) => self.add(&path, Some(&m)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => self.add(&path, None),
            }
        }
    }

    fn add(&mut self, rel: &Path, m: Option<&std::fs::Metadata>) {
        use std::os::windows::fs::MetadataExt;
        self.0.push(Seen {
            path: rel.to_string_lossy().into_owned(),
            size: m.map_or(0, |m| m.file_size()),
            created: m.map_or(0, |m| m.creation_time()),
            written: m.map_or(0, |m| m.last_write_time()),
        });
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether each file of `later` is here and as it was.
    pub fn covers(&self, later: &Self) -> bool {
        let known: std::collections::HashSet<&Seen> = self.0.iter().collect();
        later.0.iter().all(|f| known.contains(f))
    }
}

/// Removes the empty directories below `dir` (deepest first), keeping
/// `dir` itself. Directories that still hold files stay.
pub fn remove_empty_dirs(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let p = e.path();
            remove_empty_dirs(&p);
            let _ = std::fs::remove_dir(&p);
        }
    }
}

/// File moves done so far, in order, so they can be undone.
#[derive(Debug, Default)]
pub struct Moves {
    done: Vec<(PathBuf, PathBuf)>,
}

impl Moves {
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves every file below `src` to the same relative path below `dst`,
    /// creating directories in `dst` as needed. Stops at the first error
    /// (the moves before it stay recorded). Empty directories of `src`
    /// stay behind.
    pub fn move_tree(&mut self, src: &Path, dst: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dst)?;
        for rel in files(src)? {
            let from = src.join(&rel);
            let to = dst.join(&rel);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            rename_file(&from, &to).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("{} -> {}: {e}", from.display(), to.display()),
                )
            })?;
            self.done.push((from, to));
        }
        Ok(())
    }

    /// Moves every file below `src` that can be moved to the same relative
    /// path below `dst`, as [`Moves::move_tree`], except that a file another
    /// program holds ([`is_held`]) stays where it is and the moves go on.
    /// All held files together are waited for until `until`; from then on
    /// each is tried once. Returns the files that stayed (relative to
    /// `src`); other errors end the moves.
    pub fn move_tree_around_held(
        &mut self,
        src: &Path,
        dst: &Path,
        until: Instant,
    ) -> io::Result<Vec<PathBuf>> {
        std::fs::create_dir_all(dst)?;
        let mut stayed = Vec::new();
        for rel in files(src)? {
            let from = src.join(&rel);
            let to = dst.join(&rel);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            match rename_file_until(&from, &to, until) {
                Ok(()) => self.done.push((from, to)),
                Err(e) if is_held(&e) => stayed.push(rel),
                Err(e) => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("{} -> {}: {e}", from.display(), to.display()),
                    ));
                }
            }
        }
        Ok(stayed)
    }

    /// Puts every moved file back where it was, last move first. Returns
    /// the number of files that could not be moved back.
    pub fn undo(&mut self) -> usize {
        let mut failed = 0;
        while let Some((from, to)) = self.done.pop() {
            if let Some(parent) = from.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if rename_file(&to, &from).is_err() {
                failed += 1;
            }
        }
        failed
    }

    /// Forgets the recorded moves (they are final).
    pub fn commit(&mut self) {
        self.done.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("andruna-pkg-tree-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn moves_files_and_undoes_them() {
        let d = tmp("moves");
        let src = d.join("src");
        let dst = d.join("dst");
        std::fs::create_dir_all(src.join("oat").join("x86_64")).unwrap();
        std::fs::create_dir_all(src.join("empty")).unwrap();
        std::fs::write(src.join("base.apk"), b"apk").unwrap();
        std::fs::write(src.join("oat").join("x86_64").join("base.odex"), b"odex").unwrap();
        let expected = vec![
            PathBuf::from("base.apk"),
            Path::new("oat").join("x86_64").join("base.odex"),
        ];
        assert_eq!(files(&src).unwrap(), expected);
        assert!(files(&d.join("missing")).unwrap().is_empty());

        let mut m = Moves::new();
        m.move_tree(&src, &dst).unwrap();
        assert_eq!(files(&dst).unwrap(), expected);
        assert!(files(&src).unwrap().is_empty());
        assert_eq!(m.undo(), 0);
        assert_eq!(files(&src).unwrap(), expected);
        assert!(files(&dst).unwrap().is_empty());
        assert_eq!(std::fs::read(src.join("base.apk")).unwrap(), b"apk");

        remove_empty_dirs(&dst);
        assert!(dst.is_dir());
        assert_eq!(std::fs::read_dir(&dst).unwrap().count(), 0);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_failed_move_keeps_the_earlier_ones_recorded() {
        let d = tmp("fail");
        let src = d.join("src");
        let dst = d.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.apk"), b"a").unwrap();
        std::fs::write(src.join("b.apk"), b"b").unwrap();
        // A directory where `b.apk` would go: the rename fails.
        std::fs::create_dir_all(dst.join("b.apk").join("x")).unwrap();
        let mut m = Moves::new();
        assert!(m.move_tree(&src, &dst).is_err());
        assert!(dst.join("a.apk").is_file());
        assert_eq!(m.undo(), 0);
        assert!(src.join("a.apk").is_file() && src.join("b.apk").is_file());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_listing_knows_what_changed_since() {
        let d = tmp("listing");
        std::fs::create_dir_all(d.join("a").join("empty")).unwrap();
        assert!(Listing::of(&d).is_empty() && Listing::of(&d.join("none")).is_empty());
        std::fs::write(d.join("a").join("one"), b"1").unwrap();
        std::fs::write(d.join("two"), b"2").unwrap();
        let before = Listing::of(&d);
        let text = serde_json::to_string(&before).unwrap();
        let read: Listing = serde_json::from_str(&text).unwrap();
        assert_eq!(read, before);
        assert!(before.covers(&Listing::of(&d)));
        std::fs::remove_file(d.join("two")).unwrap();
        assert!(before.covers(&Listing::of(&d)), "less is no change");
        // Another file of the same size under that name.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(d.join("a").join("one"), b"3").unwrap();
        assert!(!before.covers(&Listing::of(&d)));
        assert!(!Listing::default().covers(&before));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_held_file_stays_and_the_others_move() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = tmp("held");
        let src = d.join("src");
        let dst = d.join("dst");
        std::fs::create_dir_all(src.join("lib")).unwrap();
        std::fs::write(src.join("base.apk"), b"a").unwrap();
        std::fs::write(src.join("lib").join("x.so"), b"b").unwrap();
        // As an outside reader (a scanner, a preview) opens it: no
        // FILE_SHARE_DELETE.
        let open = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(src.join("base.apk"))
            .unwrap();
        assert_eq!(held(&src), [PathBuf::from("base.apk")]);
        let mut m = Moves::new();
        let stayed = m.move_tree_around_held(&src, &dst, Instant::now()).unwrap();
        assert_eq!(stayed, [PathBuf::from("base.apk")]);
        assert!(dst.join("lib").join("x.so").is_file());
        assert!(src.join("base.apk").is_file());
        drop(open);
        assert!(held(&src).is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
