//! An app's saved files, read without following a link.
//!
//! The app writes in its data directory, so any name in it can be a
//! junction or a symbolic link to a place outside. Every directory and file
//! is therefore opened without following a link at its own name, a
//! directory stays open (so it cannot be renamed or deleted) while the ones
//! in it are read, and Windows is asked for the path each handle leads to:
//! one that is not below the app's data directory is an error, before a
//! byte of it is read.
//!
//! Links, sockets and pipes are left out and counted, as Android leaves
//! them out.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use andruna_pkg::backup_rules::{Area, Rules};
use andruna_pkg::held::final_path;

use crate::archive::{Entry, MAX_ENTRIES, Root, Totals};
use crate::names::MAX_DEPTH;
use crate::{Error, Observer, Result, check, data_error, win};

const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const GENERIC_READ: u32 = 0x8000_0000;
const SHARE_READ: u32 = 1;
const SHARE_WRITE: u32 = 2;
const SHARE_DELETE: u32 = 4;
const ERROR_SHARING_VIOLATION: i32 = 32;

const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;

/// Directories of a WebView profile that hold only what can be fetched or
/// made again.
const WEBVIEW_CACHES: [&str; 13] = [
    "cache",
    "code cache",
    "gpucache",
    "dawncache",
    "dawngraphitecache",
    "dawnwebgpucache",
    "graphitedawncache",
    "shadercache",
    "grshadercache",
    "component_crx_cache",
    "extensions_crx_cache",
    "crashpad",
    "browsermetrics",
];

/// Which files of an app are in a backup.
#[derive(Clone, Copy)]
pub struct Choice<'a> {
    pub package: &'a str,
    pub rules: &'a Rules,
}

impl Choice<'_> {
    /// Whether `path` below `root` is saved, or put back. A directory: whether
    /// something in it can be.
    pub fn takes(&self, root: Root, path: &[&str], dir: bool) -> bool {
        let by_rule = |area: Area, path: &[&str]| {
            if dir {
                self.rules.allows_dir(area, path)
            } else {
                self.rules.allows_file(area, path)
            }
        };
        let is = |at: usize, name: &str| path.get(at).is_some_and(|n| n.eq_ignore_ascii_case(name));
        match root {
            Root::Credential => by_rule(Area::Credential, path),
            Root::Device => by_rule(Area::Device, path),
            Root::Shared | Root::Fixed => {
                if !is(0, "Android") {
                    return true;
                }
                // The app's expansion files are part of its install.
                if is(1, "obb") {
                    return false;
                }
                if !(is(1, "data") && is(2, self.package)) {
                    return true;
                }
                match path.get(3) {
                    Some(_) if is(3, "cache") => false,
                    Some(_) if is(3, "files") => by_rule(Area::External, &path[4..]),
                    _ => true,
                }
            }
            // On Android it is `app_webview` in the data directory.
            Root::WebView => {
                let cache = path
                    .iter()
                    .take(3)
                    .any(|n| WEBVIEW_CACHES.contains(&n.to_lowercase().as_str()));
                let mut on_android = vec!["app_webview"];
                on_android.extend(path);
                !cache && by_rule(Area::Credential, &on_android)
            }
        }
    }
}

/// Is told of every saved file and directory, a directory before what is in
/// it.
pub trait Visitor {
    fn dir(&mut self, e: &Entry) -> Result<()>;
    fn file(&mut self, e: &Entry, size: u64, content: &mut File) -> Result<()>;
}

/// What a walk found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Walked {
    pub totals: Totals,
    /// Links, sockets and pipes, which are not saved.
    pub skipped: u64,
}

/// How long a file another program has open for writing is waited for.
const RETRY_MS: [u64; 7] = [20, 40, 80, 160, 320, 640, 1280];

/// Opens a file or directory itself, not what it leads to.
fn open(at: &Path, share: u32) -> io::Result<File> {
    let mut delays = RETRY_MS.iter();
    loop {
        let r = OpenOptions::new()
            .access_mode(GENERIC_READ)
            .share_mode(share)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(at);
        match r {
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => match delays.next() {
                Some(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                None => return Err(e),
            },
            r => return r,
        }
    }
}

/// Whether two paths are the same to Windows.
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// A directory that stays where it is while this lives.
struct Dir {
    /// Shares neither renaming nor deleting it.
    _open: File,
    /// Where Windows says it is.
    real: PathBuf,
}

enum Opened {
    Dir(Dir, File),
    File(File, u64),
    /// A link.
    Link,
}

/// Opens `name` in `parent`, and checks that it is there.
fn open_in(parent: &Dir, at: &Path, name: &str) -> io::Result<Opened> {
    // A writer would change the file while it is read.
    let f = open(at, SHARE_READ | SHARE_DELETE)?;
    let m = f.metadata()?;
    if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(Opened::Link);
    }
    let real = final_path(&f)?;
    if !same_path(&real, &parent.real.join(name)) {
        return Err(io::Error::other("it is not where its name says"));
    }
    if m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Ok(Opened::File(f, m.len()));
    }
    let hold = open(at, SHARE_READ | SHARE_WRITE)?;
    if !same_path(&final_path(&hold)?, &real)
        || hold.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(io::Error::other("it is not where its name says"));
    }
    Ok(Opened::Dir(Dir { _open: hold, real }, f))
}

fn hold_data(data: &Path) -> io::Result<Option<Dir>> {
    let own = data.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = data.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let own = open(own, SHARE_READ | SHARE_WRITE | SHARE_DELETE)?;
    let parent = Dir {
        real: final_path(&own)?,
        _open: own,
    };
    match open_in(&parent, data, &name.to_string_lossy()) {
        Ok(Opened::Dir(d, _)) => Ok(Some(d)),
        Ok(_) => Err(io::Error::other("a link or a file is in its place")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

struct Walk<'a> {
    choice: Option<Choice<'a>>,
    root: Root,
    path: Vec<String>,
    visitor: &'a mut dyn Visitor,
    observer: &'a dyn Observer,
    found: Walked,
}

impl Walk<'_> {
    fn count(&mut self) -> Result<()> {
        if self.found.totals.files + self.found.totals.dirs >= MAX_ENTRIES {
            return Err(Error::Data("too many files for one backup".into()));
        }
        check(self.observer)
    }

    fn entry(&self, f: &File) -> io::Result<Entry> {
        Ok(Entry {
            root: self.root,
            path: self.path.clone(),
            mode: win::mode(f)?.map(|m| m & 0o777),
            modified: f.metadata()?.last_write_time(),
        })
    }

    fn below(&mut self, dir: &Dir, own: &File, at: &Path) -> Result<()> {
        let err = |p: &Path| data_error(p.display().to_string());
        self.count()?;
        let e = self.entry(own).map_err(err(at))?;
        self.found.totals.dirs += 1;
        self.visitor.dir(&e)?;
        let mut names = Vec::new();
        for e in std::fs::read_dir(at).map_err(err(at))? {
            let name = e.map_err(err(at))?.file_name().into_string();
            names.push(name.map_err(|_| {
                Error::Data(format!("a name in {} is not valid text", at.display()))
            })?);
        }
        names.sort();
        for name in names {
            let p = at.join(&name);
            self.path.push(name);
            let r = self.one(dir, &p);
            self.path.pop();
            r?;
        }
        Ok(())
    }

    fn takes(&self, dir: bool) -> bool {
        let names: Vec<&str> = self.path.iter().map(String::as_str).collect();
        self.choice.is_none_or(|c| c.takes(self.root, &names, dir))
    }

    fn one(&mut self, parent: &Dir, at: &Path) -> Result<()> {
        let err = |p: &Path| data_error(p.display().to_string());
        // Not opened at all when neither a file nor a directory of the name
        // would be saved.
        if !self.takes(false) && !self.takes(true) {
            return Ok(());
        }
        let name = self.path.last().map_or("", String::as_str);
        match open_in(parent, at, name).map_err(err(at))? {
            Opened::Link => self.found.skipped += 1,
            Opened::Dir(d, own) => {
                if !self.takes(true) {
                    return Ok(());
                }
                if self.path.len() >= MAX_DEPTH {
                    return Err(Error::Data(format!(
                        "{} is nested too deeply",
                        at.display()
                    )));
                }
                self.below(&d, &own, at)?;
            }
            Opened::File(mut f, size) => {
                if !self.takes(false) {
                    return Ok(());
                }
                self.count()?;
                let kind = win::mode(&f).map_err(err(at))?.unwrap_or(S_IFREG) & S_IFMT;
                if !matches!(kind, 0 | S_IFREG | S_IFDIR) {
                    self.found.skipped += 1;
                    return Ok(());
                }
                let e = self.entry(&f).map_err(err(at))?;
                self.found.totals.files += 1;
                self.found.totals.bytes += size;
                self.visitor.file(&e, size, &mut f)?;
            }
        }
        Ok(())
    }
}

/// Opens the directories from `data` down to the one named by `names`.
/// `None`: it is not there.
fn hold_chain(data: &Path, names: &[&str]) -> io::Result<Option<(Vec<Dir>, File, PathBuf)>> {
    let Some(first) = hold_data(data)? else {
        return Ok(None);
    };
    let mut held = vec![first];
    let mut at = data.to_path_buf();
    let mut own = None;
    for n in names {
        at.push(n);
        let parent = held.last().ok_or(io::ErrorKind::InvalidInput)?;
        match open_in(parent, &at, n) {
            Ok(Opened::Dir(d, f)) => {
                held.push(d);
                own = Some(f);
            }
            Ok(Opened::File(..)) => return Ok(None),
            Ok(Opened::Link) => return Err(io::Error::other("a link is in its place")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    Ok(own.map(|f| (held, f, at)))
}

/// Walks the files of the app whose data directory is `data` that `choice`
/// takes.
pub fn walk(
    data: &Path,
    choice: Choice<'_>,
    visitor: &mut dyn Visitor,
    observer: &dyn Observer,
) -> Result<Walked> {
    let mut w = Walk {
        choice: Some(choice),
        root: Root::Credential,
        path: Vec::new(),
        visitor,
        observer,
        found: Walked::default(),
    };
    for root in Root::ALL {
        if !choice.takes(root, &[], true) {
            continue;
        }
        let names = root.dir(choice.package);
        let chain =
            hold_chain(data, &names).map_err(data_error(data.join(names.join("\\")).display()))?;
        let Some((held, own, at)) = chain else {
            continue;
        };
        w.root = root;
        if let Some(dir) = held.last() {
            w.below(dir, &own, &at)?;
        }
    }
    Ok(w.found)
}

/// Walks everything below `names` in the data directory `data`.
pub fn walk_all(
    data: &Path,
    names: &[&str],
    visitor: &mut dyn Visitor,
    observer: &dyn Observer,
) -> Result<Walked> {
    let chain =
        hold_chain(data, names).map_err(data_error(data.join(names.join("\\")).display()))?;
    let Some((held, own, at)) = chain else {
        return Ok(Walked::default());
    };
    let mut w = Walk {
        choice: None,
        root: Root::Fixed,
        path: Vec::new(),
        visitor,
        observer,
        found: Walked::default(),
    };
    if let Some(dir) = held.last() {
        w.below(dir, &own, &at)?;
    }
    Ok(w.found)
}
