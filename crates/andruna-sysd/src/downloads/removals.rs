//! Downloaded files that could not be deleted when their download was
//! removed, because the app's data was being saved or restored (ADR 0263).
//! The provider has forgotten the download by then, so nobody else would
//! delete them. The list is on disk: a restore that was cut off can take
//! until sysd's next start to settle.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{state_file, warn};

/// How many files are remembered at most.
const MAX: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Removal {
    /// Only a file made before this is the download's: one that is there
    /// later came from the backup or from the app.
    pub made_before: SystemTime,
    pub package: String,
    pub path: String,
}

#[derive(Default)]
pub(super) struct List {
    pub files: Vec<Removal>,
    /// A thread tries them again.
    pub waited_for: bool,
}

pub(super) struct Removals {
    file: PathBuf,
    list: Mutex<List>,
}

impl Removals {
    pub fn new(file: PathBuf) -> Self {
        let files = match state_file::read(&file) {
            Ok((data, _)) => parse(&String::from_utf8_lossy(&data)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                warn!("download_removals_not_read", error = e);
                Vec::new()
            }
        };
        Self {
            file,
            list: Mutex::new(List {
                files,
                waited_for: false,
            }),
        }
    }

    pub fn list(&self) -> MutexGuard<'_, List> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds `r`; false when there are too many.
    pub fn add(&self, r: Removal) -> bool {
        let mut list = self.list();
        let known = |f: &Removal| f.package == r.package && f.path.eq_ignore_ascii_case(&r.path);
        list.files.retain(|f| !known(f));
        if list.files.len() >= MAX {
            return false;
        }
        list.files.push(r);
        self.keep(&list);
        true
    }

    /// Writes the list. Without the file it still holds until sysd ends.
    pub fn keep(&self, list: &List) {
        let text: String = list.files.iter().map(line).collect();
        let kept = state_file::keep(&self.file, text.as_bytes())
            .and_then(|()| state_file::settle(&self.file));
        if let Err(e) = kept {
            warn!("download_removals_not_kept", error = e);
        }
    }
}

/// Neither a package name nor a path that is valid has a control character.
fn line(r: &Removal) -> String {
    let ms = r
        .made_before
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    format!("{ms}\t{}\t{}\n", r.package, r.path)
}

fn parse(text: &str) -> Vec<Removal> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let ms = f.next()?.parse().ok()?;
            let (package, path) = (f.next()?, f.next()?);
            super::shared_path_ok(package, path).then(|| Removal {
                made_before: UNIX_EPOCH + Duration::from_millis(ms),
                package: package.into(),
                path: path.into(),
            })
        })
        .take(MAX)
        .collect()
}
