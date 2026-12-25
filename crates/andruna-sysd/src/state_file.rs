//! A small file whose newest state is kept before the file is replaced
//! (ADR 0204).
//!
//! The first rename over an existing file can wait 20 s where a virus
//! scanner looks at it; one to a name that no file has does not. So a new
//! state is written to a temporary file, synced and renamed to
//! `<name>.next.<n>` with the next number (`keep`). From then on it is the
//! newest state: a reader takes the highest number before the file itself
//! ([`read`]). Replacing the file with it (`settle`) is for a thread that
//! nobody waits for, also after the next start.
//!
//! A lower number is deleted before the highest one goes. An old state can
//! then neither be read again nor land on the file late: the rename of a
//! process that still ends fails once its state is deleted.
//!
//! The system server does the same with its files (java/services
//! `StateFile`), of which sysd reads `component-states.txt`.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often a read is tried while states move.
const READS: usize = 5;

fn next(path: &Path, n: u64) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".next.{n}"));
    name.into()
}

/// The numbers of the states kept beside `path`, the newest last.
fn kept(path: &Path) -> Vec<u64> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return Vec::new();
    };
    let mut v: Vec<u64> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name();
            let n = n.to_str()?.strip_prefix(name)?.strip_prefix(".next.")?;
            let digits = n.len() <= 18 && !n.starts_with('0');
            (digits && n.bytes().all(|b| b.is_ascii_digit()))
                .then(|| n.parse().ok())
                .flatten()
        })
        .collect();
    v.sort_unstable();
    v
}

/// The newest state of `path`; whether it still has to be put in the
/// file's place.
pub fn read(path: &Path) -> io::Result<(Vec<u8>, bool)> {
    let mut left = READS;
    loop {
        let newest = kept(path).last().copied();
        let r = match newest {
            Some(n) => std::fs::read(next(path, n)),
            None => std::fs::read(path),
        };
        left -= 1;
        match r {
            Ok(data) => return Ok((data, newest.is_some())),
            Err(e) if left == 0 => return Err(e),
            // No file, or a kept state is in its place by now.
            Err(e) if newest.is_none() && kept(path).is_empty() => return Err(e),
            Err(_) if left == READS - 1 => {}
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Makes `data` the newest state of `path`. One thread at a time.
pub(crate) fn keep(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    let n = kept(path).last().map_or(1, |n| n + 1);
    std::fs::rename(&tmp, next(path, n))
}

/// Replaces `path` with the newest state kept beside it, if any.
pub(crate) fn settle(path: &Path) -> io::Result<()> {
    let kept = kept(path);
    let Some((newest, older)) = kept.split_last() else {
        return Ok(());
    };
    for n in older {
        match std::fs::remove_file(next(path, *n)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    std::fs::rename(next(path, *newest), path)
}

/// Deletes `path` with every state kept beside it. Those go first: a rename
/// that is still to come then fails, and one that came is deleted as the
/// file. On the thread that keeps the file's states.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    let gone = |p: &Path| match std::fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    for n in kept(path) {
        gone(&next(path, n))?;
    }
    gone(&path.with_extension("tmp"))?;
    gone(path)
}
