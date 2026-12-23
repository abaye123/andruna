//! `/sdcard/Andruna`: the shared storage of the other apps (ADR 0255).
//!
//! Android's shared storage is one tree that an app with the permission
//! reads by path. Here each app's own part is mounted at `/sdcard`; the
//! folders of all apps are below `Andruna` in it, and their files are not
//! open to the app's container. The host process asks sysd for each one
//! ([`Tree`]), which decides what this app may do now.
//!
//! Only opening (and creating) files, `stat`, `access`, listing and
//! `unlink` work there; the other operations on names fail with `EACCES`.
//! A path sysd does not show to the app (`ENOENT`) is looked up as any
//! other path.

use std::sync::{Arc, Mutex, OnceLock};

use super::file::{DT_DIR, DT_REG, DirEntry, RegularFile, stat_from_info, write_dirents};
use super::path::LinuxPath;
use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, FileOps, OpenFile};
use crate::linux::fcntl::*;
use crate::linux::stat::{S_IFDIR, StatData};
use crate::linux::time::Timespec;
use crate::sys::OwnedHandle;
use crate::sys::file as os;
use crate::util::{UserBuf, lock};

/// The directory's name, below the roots of shared storage.
pub const NAME: &str = "Andruna";

/// The roots of shared storage, as components.
const ROOTS: [&[&[u8]]; 2] = [&[b"sdcard"], &[b"storage", b"emulated", b"0"]];

/// The most entries a listing takes from sysd.
const MAX_ENTRIES: usize = 200_000;

/// How a file is opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Open {
    pub read: bool,
    pub write: bool,
    pub append: bool,
    pub create: bool,
    pub new: bool,
    pub truncate: bool,
}

/// What a path names.
#[derive(Debug)]
pub enum Found {
    /// A handle that reads the file's attributes.
    File(std::os::windows::io::OwnedHandle),
    Directory {
        modified_ms: i64,
    },
}

/// The host's way to the files. Paths begin with [`NAME`] and have no `.`,
/// `..` or empty names. Errors are Linux errnos.
pub trait Tree: Send + Sync {
    fn open(&self, path: &str, how: Open) -> Result<std::os::windows::io::OwnedHandle, i32>;
    fn find(&self, path: &str) -> Result<Found, i32>;
    /// The entries from number `from` on (name, whether a directory), and
    /// whether there are more.
    fn list(&self, path: &str, from: usize) -> Result<(Vec<(String, bool)>, bool), i32>;
    fn delete(&self, path: &str) -> Result<(), i32>;
}

static TREE: OnceLock<Box<dyn Tree>> = OnceLock::new();

/// Gives the process the tree, once.
pub fn set(tree: Box<dyn Tree>) {
    let _ = TREE.set(tree);
}

/// The tree and the path in it, when `p` is one.
fn at(p: &LinuxPath) -> Option<(&'static dyn Tree, String)> {
    let tree = TREE.get()?;
    let rest = below_root(p)?;
    let (first, more) = rest.split_first()?;
    if !first.eq_ignore_ascii_case(NAME.as_bytes()) {
        return None;
    }
    let mut path = NAME.to_string();
    for c in more {
        path.push('/');
        path.push_str(std::str::from_utf8(c).ok()?);
    }
    Some((tree.as_ref(), path))
}

/// The components of `p` below a root of shared storage. Names on shared
/// storage have no case.
fn below_root(p: &LinuxPath) -> Option<&[Vec<u8>]> {
    let c = &p.components;
    ROOTS.iter().find_map(|r| {
        (c.len() >= r.len() && r.iter().zip(c).all(|(a, b)| b.eq_ignore_ascii_case(a)))
            .then(|| &c[r.len()..])
    })
}

/// `Err(ENOENT)` as "not here".
fn shown<T>(r: Result<T, i32>) -> Option<SysResult<T>> {
    match r {
        Err(e) if e == Errno::ENOENT.0 => None,
        r => Some(r.map_err(Errno)),
    }
}

/// `open` of `p`; `None` when it is not in the tree or not shown.
pub(super) fn open(p: &LinuxPath, flags: u32) -> Option<SysResult<i32>> {
    let (tree, path) = at(p)?;
    open_in(tree, &path, p, flags).transpose()
}

fn open_in(tree: &dyn Tree, path: &str, p: &LinuxPath, flags: u32) -> SysResult<Option<i32>> {
    let creat = flags & O_CREAT != 0;
    let acc = flags & O_ACCMODE;
    let found = shown(tree.find(path)).transpose()?;
    let ops: Box<dyn FileOps> = match found {
        None if !creat => return Ok(None),
        Some(Found::Directory { modified_ms }) => {
            if flags & O_PATH == 0 && (acc != O_RDONLY || creat || flags & O_TRUNC != 0) {
                return Err(Errno::EISDIR);
            }
            Box::new(TreeDir {
                tree_path: path.to_string(),
                path: p.to_bytes(),
                modified_ms,
                pos: Mutex::new((0, None)),
            })
        }
        found => {
            if flags & O_DIRECTORY != 0 || p.trailing_slash {
                return Err(Errno::ENOTDIR);
            }
            let handle = match found {
                Some(Found::File(h)) if flags & O_PATH != 0 => h,
                _ => {
                    let how = Open {
                        read: acc != O_WRONLY,
                        write: acc != O_RDONLY,
                        append: flags & O_APPEND != 0,
                        create: creat,
                        new: creat && flags & O_EXCL != 0,
                        truncate: flags & O_TRUNC != 0,
                    };
                    match shown(tree.open(path, how)) {
                        None => return Ok(None),
                        Some(h) => h?,
                    }
                }
            };
            Box::new(RegularFile::with_path(own(handle), p.to_bytes()))
        }
    };
    let file = Arc::new(OpenFile::new(ops, flags));
    FDS.insert(file, flags & O_CLOEXEC != 0, 0).map(Some)
}

fn own(h: std::os::windows::io::OwnedHandle) -> OwnedHandle {
    use std::os::windows::io::IntoRawHandle;
    OwnedHandle::from_raw(windows::Win32::Foundation::HANDLE(h.into_raw_handle()))
}

/// `stat` of `p`; `None` when it is not in the tree or not shown.
pub(super) fn stat(p: &LinuxPath) -> Option<SysResult<StatData>> {
    let (tree, path) = at(p)?;
    Some(match shown(tree.find(&path))? {
        Err(e) => Err(e),
        Ok(Found::File(_)) if p.trailing_slash => Err(Errno::ENOTDIR),
        Ok(Found::File(h)) => os::info(own(h).raw()).map(|i| stat_from_info(&i)),
        Ok(Found::Directory { modified_ms }) => Ok(dir_stat(&path, modified_ms)),
    })
}

/// `unlink` of `p`; `None` when it is not in the tree or not shown.
pub(super) fn unlink(p: &LinuxPath, directory: bool) -> Option<SysResult<()>> {
    let (tree, path) = at(p)?;
    Some(match shown(tree.find(&path))? {
        Err(e) => Err(e),
        Ok(Found::Directory { .. }) if !directory => Err(Errno::EISDIR),
        Ok(Found::Directory { .. }) => Err(Errno::EACCES),
        Ok(Found::File(_)) if directory => Err(Errno::ENOTDIR),
        // The handle would keep the file.
        Ok(Found::File(h)) => {
            drop(h);
            tree.delete(&path).map_err(Errno)
        }
    })
}

/// Whether `p` is something the app sees in the tree: the operations that
/// do not know the tree refuse it.
pub(super) fn shows(p: &LinuxPath) -> bool {
    at(p).is_some_and(|(tree, path)| !matches!(tree.find(&path), Err(e) if e == Errno::ENOENT.0))
}

/// What the tree adds to the listing of the directory `path`: itself, at
/// the roots of shared storage.
pub(super) fn entry_in(path: &[u8]) -> Option<DirEntry> {
    let tree = TREE.get()?;
    let p = super::normalize(b"/", path).ok()?;
    if !below_root(&p)?.is_empty() || tree.find(NAME).is_err() {
        return None;
    }
    Some(DirEntry {
        ino: ino(NAME),
        kind: DT_DIR,
        name: NAME.as_bytes().to_vec(),
    })
}

/// A number for a directory that has none: FNV-1a of its path.
fn ino(path: &str) -> u64 {
    path.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x100_0000_01b3)
    })
}

fn dir_stat(path: &str, modified_ms: i64) -> StatData {
    let t = Timespec::from_nanos(i128::from(modified_ms) * 1_000_000);
    StatData {
        // No volume has it.
        dev: 0x416e_6472,
        ino: ino(path),
        mode: S_IFDIR | 0o755,
        nlink: 2,
        uid: crate::process::uid(),
        gid: crate::process::gid(),
        blksize: 4096,
        atime: t,
        mtime: t,
        ctime: t,
        ..StatData::default()
    }
}

/// An open directory of the tree.
#[derive(Debug)]
struct TreeDir {
    tree_path: String,
    path: Vec<u8>,
    modified_ms: i64,
    pos: Mutex<(u64, Option<Vec<DirEntry>>)>,
}

impl TreeDir {
    fn list(&self) -> SysResult<Vec<DirEntry>> {
        let tree = TREE.get().ok_or(Errno::ENOENT)?;
        let dot = |name: &[u8]| DirEntry {
            ino: ino(&self.tree_path),
            kind: DT_DIR,
            name: name.to_vec(),
        };
        let mut out = vec![dot(b"."), dot(b"..")];
        loop {
            let (entries, more) = tree.list(&self.tree_path, out.len() - 2).map_err(Errno)?;
            let none = entries.is_empty();
            out.extend(entries.into_iter().map(|(name, directory)| DirEntry {
                ino: ino(&format!("{}/{name}", self.tree_path)),
                kind: if directory { DT_DIR } else { DT_REG },
                name: name.into_bytes(),
            }));
            if !more || none || out.len() > MAX_ENTRIES {
                return Ok(out);
            }
        }
    }
}

impl FileOps for TreeDir {
    fn read(&self, _file: &OpenFile, _buf: UserBuf) -> SysResult<usize> {
        Err(Errno::EISDIR)
    }

    fn pread(&self, _buf: UserBuf, _offset: u64) -> SysResult<usize> {
        Err(Errno::EISDIR)
    }

    fn seek(&self, offset: i64, whence: i32) -> SysResult<u64> {
        let mut pos = lock(&self.pos);
        let new = match whence {
            SEEK_SET => offset,
            SEEK_CUR => (pos.0 as i64).checked_add(offset).ok_or(Errno::EINVAL)?,
            _ => return Err(Errno::EINVAL),
        };
        pos.0 = u64::try_from(new).map_err(|_| Errno::EINVAL)?;
        if pos.0 == 0 {
            pos.1 = None;
        }
        Ok(pos.0)
    }

    fn sync(&self) -> SysResult<()> {
        Ok(())
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.path.clone())
    }

    fn getdents(&self, out: &mut Vec<u8>, max: usize) -> SysResult<()> {
        let mut pos = lock(&self.pos);
        if pos.1.is_none() || pos.0 == 0 {
            pos.1 = Some(self.list()?);
        }
        let (p, list) = &mut *pos;
        write_dirents(list.as_deref().unwrap_or_default(), p, out, max)
    }

    fn stat(&self) -> SysResult<StatData> {
        Ok(dir_stat(&self.tree_path, self.modified_ms))
    }

    fn dir_path(&self) -> Option<&[u8]> {
        Some(&self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_dir;
    use super::super::*;
    use super::*;
    use std::path::PathBuf;

    /// A tree over a directory, whose folder `Hidden` is not shown.
    struct Disk(PathBuf);

    fn code(e: std::io::Error) -> i32 {
        Errno::from_win32(e.raw_os_error().unwrap_or(5) as u32).0
    }

    impl Disk {
        fn at(&self, path: &str) -> Result<PathBuf, i32> {
            let rest = path.strip_prefix(NAME).unwrap().trim_start_matches('/');
            if rest.starts_with("Hidden") {
                return Err(Errno::ENOENT.0);
            }
            Ok(self.0.join(rest))
        }
    }

    impl Tree for Disk {
        fn open(&self, path: &str, o: Open) -> Result<std::os::windows::io::OwnedHandle, i32> {
            if o.write && path.contains("ReadOnly") {
                return Err(Errno::EACCES.0);
            }
            std::fs::OpenOptions::new()
                .read(o.read)
                .write(o.write)
                .create(o.create)
                .create_new(o.new)
                .truncate(o.truncate)
                .open(self.at(path)?)
                .map(Into::into)
                .map_err(code)
        }
        fn find(&self, path: &str) -> Result<Found, i32> {
            let p = self.at(path)?;
            if p.metadata().map_err(code)?.is_dir() {
                return Ok(Found::Directory { modified_ms: 5000 });
            }
            Ok(Found::File(std::fs::File::open(p).map_err(code)?.into()))
        }
        /// Two at a time.
        fn list(&self, path: &str, from: usize) -> Result<(Vec<(String, bool)>, bool), i32> {
            let mut v: Vec<_> = std::fs::read_dir(self.at(path)?)
                .map_err(code)?
                .map(|e| e.unwrap())
                .map(|e| {
                    let d = e.file_type().unwrap().is_dir();
                    (e.file_name().into_string().unwrap(), d)
                })
                .filter(|e| e.0 != "Hidden")
                .collect();
            v.sort();
            let more = v.len() > from + 2;
            Ok((v.into_iter().skip(from).take(2).collect(), more))
        }
        fn delete(&self, path: &str) -> Result<(), i32> {
            if path.contains("ReadOnly") {
                return Err(Errno::EACCES.0);
            }
            std::fs::remove_file(self.at(path)?).map_err(code)
        }
    }

    fn names(fd: i32) -> Vec<String> {
        let b = getdents64(fd, 65536).unwrap();
        let (mut i, mut out) = (0, Vec::new());
        while i < b.len() {
            let len = u16::from_le_bytes([b[i + 16], b[i + 17]]) as usize;
            let name = &b[i + 19..i + len];
            let end = name.iter().position(|&c| c == 0).unwrap();
            out.push(String::from_utf8(name[..end].to_vec()).unwrap());
            i += len;
        }
        out
    }

    #[test]
    fn other_apps_files_are_reached_through_the_tree_only() {
        let _ = test_dir("sdcard");
        let host = std::env::temp_dir().join(format!("andruna-lx-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&host);
        for d in ["A/DCIM", "Hidden", "ReadOnly"] {
            std::fs::create_dir_all(host.join(d)).unwrap();
        }
        for i in 0..5 {
            std::fs::write(host.join(format!("A/DCIM/{i}.jpg")), b"pic").unwrap();
        }
        std::fs::write(host.join("Hidden/x"), b"x").unwrap();
        std::fs::write(host.join("ReadOnly/x"), b"x").unwrap();
        set(Box::new(Disk(host.clone())));

        let open = |p: &str, f: u32| openat(AT_FDCWD, p.as_bytes(), f, 0o644);
        let stat = |p: &str| fstatat(AT_FDCWD, p.as_bytes(), 0);
        // The roots list it, and only once.
        let fd = open("/sdcard", O_RDONLY | O_DIRECTORY).unwrap();
        let n = names(fd).iter().filter(|n| *n == NAME).count();
        assert_eq!(n, 1);
        close(fd).unwrap();
        // Listings come in pieces; `*at` calls go on from a directory.
        let fd = open("/storage/emulated/0/andruna/A/DCIM", O_RDONLY).unwrap();
        assert_eq!(
            names(fd),
            [".", "..", "0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"]
        );
        let f = openat(fd, b"3.jpg", O_RDONLY, 0).unwrap();
        let mut b = [0u8; 8];
        assert_eq!(read(f, UserBuf::from_mut(&mut b)), Ok(3));
        let st = fstat(f).unwrap();
        assert_eq!((st.size, st.ino), {
            let s = stat("/sdcard/Andruna/A/DCIM/3.jpg").unwrap();
            (3, s.ino)
        });
        close(f).unwrap();
        close(fd).unwrap();
        // What sysd does not show is not there; what it refuses is refused.
        assert_eq!(
            open("/sdcard/Andruna/Hidden/x", O_RDONLY),
            Err(Errno::ENOENT)
        );
        assert!(stat("/sdcard/Andruna/Hidden").is_err());
        assert_eq!(
            open("/sdcard/Andruna/ReadOnly/x", O_RDWR),
            Err(Errno::EACCES)
        );
        assert_eq!(
            unlinkat(AT_FDCWD, b"/sdcard/Andruna/ReadOnly/x", 0),
            Err(Errno::EACCES)
        );
        // `..` does not lead anywhere else.
        assert!(stat("/sdcard/Andruna/A/../Hidden/x").is_err());
        // Other operations do not work in it.
        for r in [
            renameat2(
                AT_FDCWD,
                b"/sdcard/Andruna/A/DCIM/0.jpg",
                AT_FDCWD,
                b"/sdcard/0.jpg",
                0,
            ),
            mkdirat(AT_FDCWD, b"/sdcard/Andruna/A", 0o755),
            unlinkat(AT_FDCWD, b"/sdcard/Andruna/A", AT_REMOVEDIR),
        ] {
            assert_eq!(r, Err(Errno::EACCES));
        }
        assert_eq!(open("/sdcard/Andruna/A", O_RDWR), Err(Errno::EISDIR));
        assert_eq!(
            open("/sdcard/Andruna/A/DCIM/0.jpg", O_RDONLY | O_DIRECTORY),
            Err(Errno::ENOTDIR)
        );
        // Writing, creating and deleting.
        let f = open("/sdcard/Andruna/A/new.txt", O_WRONLY | O_CREAT | O_EXCL).unwrap();
        assert_eq!(write(f, UserBuf::from_ref(b"hi")), Ok(2));
        close(f).unwrap();
        assert_eq!(
            open("/sdcard/Andruna/A/new.txt", O_WRONLY | O_CREAT | O_EXCL),
            Err(Errno::EEXIST)
        );
        assert_eq!(unlinkat(AT_FDCWD, b"/sdcard/Andruna/A/new.txt", 0), Ok(()));
        assert!(!host.join("A/new.txt").exists());
        std::fs::remove_dir_all(&host).unwrap();
    }
}
