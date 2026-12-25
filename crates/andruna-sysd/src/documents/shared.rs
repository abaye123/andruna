//! The files of media store items, in an app's own shared storage
//! (ADR 0128, amendment of 2026-12-03; ADR 0146).
//!
//! The system server keeps the media store's rows; the files are in the
//! app's `sdcard` directory, which only the app's AppContainer and sysd
//! may open. The system server asks sysd for an item's file with a path
//! relative to that directory (`DCIM/Camera/IMG_1.jpg`); sysd checks the
//! path, makes the folders for a write, opens the file and checks that
//! Windows resolved every step inside the directory (an app could have
//! made a link in its own storage), then passes the handle.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{BACKUP_SEMANTICS, DocError, Mode, READ_ATTRIBUTES, SHARE_ALL};
use super::{starts_with_ci, win};
use crate::backup::DataUse;
use crate::user_folders::InUse;
use crate::warn;

/// The shared storage directory in an app's data directory (the guest's
/// `/sdcard`, andruna-app's `framework::SHARED_STORAGE`).
pub const DIR: &str = "sdcard";

/// `FILE_FLAG_OPEN_REPARSE_POINT`.
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// `DELETE`; `FILE_LIST_DIRECTORY`; `FILE_SHARE_READ | FILE_SHARE_WRITE`.
const DELETE: u32 = 0x0001_0000;
const LIST_DIRECTORY: u32 = 0x1;
const GENERIC_WRITE: u32 = 0x4000_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const SHARE_READ_WRITE: u32 = 0x1 | 0x2;

/// The deepest relative path accepted.
const MAX_DEPTH: usize = 16;
/// The longest relative path accepted, in bytes.
const MAX_LEN: usize = 1024;

/// The names Windows gives to devices, in any folder and with any
/// extension.
const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

/// Checks one name of a relative path: no separators, no names Windows
/// would change or treat as a device.
pub(crate) fn name_ok(n: &str) -> bool {
    if n.is_empty() || n == "." || n == ".." || n.len() > 255 {
        return false;
    }
    if n.ends_with('.') || n.ends_with(' ') {
        return false;
    }
    if n.chars()
        .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*'))
    {
        return false;
    }
    let stem = n.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return false;
    }
    let b = stem.as_bytes();
    !(b.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && b[3].is_ascii_digit())
}

/// The names of `path`, a relative path with `/` separators.
pub fn names(path: &str) -> Result<Vec<&str>, DocError> {
    let bad = || DocError::Invalid(format!("`{path}` is not a path in shared storage"));
    if path.is_empty() || path.len() > MAX_LEN || path.starts_with('/') {
        return Err(bad());
    }
    let names: Vec<&str> = path.split('/').collect();
    if names.len() > MAX_DEPTH || !names.iter().all(|n| name_ok(n)) {
        return Err(bad());
    }
    Ok(names)
}

/// Where a file of an app's shared storage is: below a directory of the
/// app's data, or below the app's folder in one of the user's folders
/// (ADR 0236).
pub struct Place {
    /// The directory; the file must resolve inside it.
    pub root: PathBuf,
    /// What the path has before the part below `root` (`Download/`).
    pub prefix: String,
    /// The file, relative to `root`.
    pub path: String,
    /// The app has a folder of the user's for it, which is not in use now:
    /// that a file is not here does not say that there is none.
    away: bool,
    /// Keeps the user's folder there while it is used.
    in_use: Option<InUse>,
    /// Keeps the app's data from being saved or restored meanwhile.
    data_use: Option<DataUse>,
}

impl Place {
    pub fn new(root: PathBuf, path: &str) -> Self {
        Self {
            root,
            prefix: String::new(),
            path: path.to_string(),
            away: false,
            in_use: None,
            data_use: None,
        }
    }

    /// This place, which holds `data_use` as long as it is used.
    pub(crate) fn holding(mut self, data_use: DataUse) -> Self {
        self.data_use = Some(data_use);
        self
    }

    /// [`Place::new`] in the app's data, for a file that may lie in a folder
    /// of the user's that cannot be used now.
    pub(crate) fn instead(root: PathBuf, path: &str) -> Self {
        Self {
            away: true,
            ..Self::new(root, path)
        }
    }

    /// The file `path` below `root`, which is the storage's directory
    /// `dir`.
    pub(crate) fn mapped(root: PathBuf, dir: &str, path: &str, in_use: InUse) -> Self {
        Self {
            root,
            prefix: format!("{dir}/"),
            path: path.to_string(),
            away: false,
            in_use: Some(in_use),
            data_use: None,
        }
    }

    /// The error `e` of a file here. `NotFound` says that the file is gone,
    /// and who asked forgets it; while the user's folder or its drive is not
    /// there, nobody knows.
    fn told(&self, e: DocError) -> DocError {
        let there = || self.in_use.is_none() || self.root.is_dir();
        match e {
            DocError::NotFound if self.away || !there() => DocError::Io(io::Error::new(
                io::ErrorKind::NotConnected,
                "the user's folder is not there now",
            )),
            e => e,
        }
    }

    /// [`open`] at this place.
    pub fn open(&self, mode: &str) -> Result<(File, u64), DocError> {
        open(&self.root, &self.path, mode).map_err(|e| self.told(e))
    }

    /// Makes a new file at this place and opens it for writing: an
    /// `AlreadyExists` error when something has that name.
    pub fn create(&self) -> Result<File, DocError> {
        open_as(&self.root, &self.path, "w", true).map(|(f, _)| f)
    }

    /// Deletes the file at this place; no file is not an error, a folder
    /// that is not there is.
    pub fn delete(&self) -> Result<(), DocError> {
        match delete_checked(&self.root, &self.path, &|_, _| Ok(())).map_err(|e| self.told(e)) {
            Err(DocError::NotFound) => Ok(()),
            r => r,
        }
    }
}

/// The place of a package's file in its shared storage.
pub type SharedStorage = Box<dyn Fn(&str, &str) -> Result<Place, DocError> + Send + Sync>;

/// The final path of `root`. The app may change its own directory: a link
/// in its place would make any other directory the root.
pub(crate) fn root_path(root: &Path) -> Result<PathBuf, DocError> {
    root_path_or(root, DocError::from)
}

fn root_path_or(root: &Path, error: fn(io::Error) -> DocError) -> Result<PathBuf, DocError> {
    // One handle for the check and the path: nothing can change in between.
    let f = File::options()
        .access_mode(READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(root)
        .map_err(error)?;
    if f.metadata().map_err(error)?.file_type().is_symlink() {
        warn!("shared_storage_link_refused", path = root.display());
        return Err(DocError::Denied);
    }
    win::final_path(&f).map_err(error)
}

fn open_dir(path: &Path) -> io::Result<File> {
    File::options()
        .access_mode(READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS)
        .open(path)
}

/// The path `f` resolved to; fails unless it is strictly below `root` (a
/// final path).
fn inside(f: &File, root: &Path) -> Result<PathBuf, DocError> {
    let at = win::final_path(f)?;
    if starts_with_ci(&at, root) && at.components().count() > root.components().count() {
        Ok(at)
    } else {
        warn!("shared_storage_escape_refused", root = root.display());
        Err(DocError::Denied)
    }
}

/// How a file is opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct How {
    pub read: bool,
    pub write: bool,
    pub append: bool,
    pub create: bool,
    /// Only a file that is not there yet.
    pub new: bool,
    pub truncate: bool,
    /// Make the folders above it.
    pub folders: bool,
}

/// Looks at a file that is open and inside its root, with the path Windows
/// resolved it to, before anything is done with it.
pub type Check<'a> = &'a dyn Fn(&File, &Path) -> Result<(), DocError>;

/// Opens the file at `path` below `root` in a `ParcelFileDescriptor`
/// mode; a write creates it and its folders. Returns the file and its
/// size.
pub fn open(root: &Path, path: &str, mode: &str) -> Result<(File, u64), DocError> {
    open_as(root, path, mode, false)
}

/// [`open`]; with `new`, only a file that is not there yet.
fn open_as(root: &Path, path: &str, mode: &str, new: bool) -> Result<(File, u64), DocError> {
    let m = Mode::parse(mode).ok_or_else(|| DocError::Invalid(format!("bad mode `{mode}`")))?;
    let how = How {
        read: m.read,
        write: m.write,
        append: m.append,
        create: m.write,
        new: m.write && new,
        truncate: m.truncate,
        folders: m.write,
    };
    open_checked(root, path, how, &|_, _| Ok(()))
}

/// Opens the file at `path` below `root`, once `check` agrees: before a
/// byte of it is read or cut. Returns the file and its size.
pub fn open_checked(
    root: &Path,
    path: &str,
    how: How,
    check: Check,
) -> Result<(File, u64), DocError> {
    let names = names(path)?;
    if how.folders {
        fs::create_dir_all(root)?;
    }
    let root_final = root_path(root)?;
    let mut at = PathBuf::from(root);
    for n in &names[..names.len() - 1] {
        at.push(n);
        if how.folders {
            match fs::create_dir(&at) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
        }
        inside(&open_dir(&at)?, &root_final)?;
    }
    at.push(names[names.len() - 1]);
    let mut o = OpenOptions::new();
    o.share_mode(SHARE_ALL);
    if how.write && how.append {
        o.read(how.read).append(true);
    } else {
        o.read(how.read).write(how.write);
    }
    if how.write && how.create {
        o.create(true).create_new(how.new);
    }
    let f = o.open(&at)?;
    let resolved = inside(&f, &root_final)?;
    check(&f, &resolved)?;
    let md = f.metadata()?;
    if md.is_dir() {
        return Err(DocError::Invalid(
            "a folder cannot be opened as a file".into(),
        ));
    }
    let truncate = how.write && how.truncate;
    if truncate && how.append {
        // A handle that only appends cannot shorten the file.
        let w = OpenOptions::new()
            .write(true)
            .share_mode(SHARE_ALL)
            .open(&at)?;
        if win::file_id(&w)? != win::file_id(&f)? {
            return Err(DocError::NotFound);
        }
        w.set_len(0)?;
    } else if truncate {
        f.set_len(0)?;
    }
    Ok((f, if truncate { 0 } else { md.len() }))
}

/// Makes the directory `path` below `root`, and those above it: an app
/// directory of `package` (`Android/data/<package>/cache`), which the
/// framework asks the system to make (`StorageManager.mkdirs`).
pub fn mkdirs(root: &Path, package: &str, path: &str) -> Result<(), DocError> {
    let names = names(path)?;
    let own = matches!(names.as_slice(), [android, kind, pkg, ..]
        if android.eq_ignore_ascii_case("Android")
            && ["data", "media", "obb", "sandbox"]
                .iter()
                .any(|k| kind.eq_ignore_ascii_case(k))
            && *pkg == package);
    if !own {
        return Err(DocError::Invalid(format!(
            "`{path}` is not an app directory of {package}"
        )));
    }
    fs::create_dir_all(root)?;
    let root_final = root_path(root)?;
    let mut at = PathBuf::from(root);
    for n in &names {
        at.push(n);
        match fs::create_dir(&at) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let d = open_dir(&at)?;
        inside(&d, &root_final)?;
        if !d.metadata()?.is_dir() {
            return Err(DocError::Invalid(format!("`{n}` is a file")));
        }
    }
    Ok(())
}

/// What is at `path` below `root` (an empty path: `root` itself), open for
/// its attributes only, and the path Windows resolved it to.
pub fn look(root: &Path, path: &str) -> Result<(File, PathBuf), DocError> {
    let root_final = root_path(root)?;
    let mut at = root.to_path_buf();
    if !path.is_empty() {
        names(path)?.iter().for_each(|n| at.push(n));
    }
    let f = File::options()
        .access_mode(READ_ATTRIBUTES | SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS)
        .open(&at)?;
    let resolved = if path.is_empty() {
        win::final_path(&f)?
    } else {
        inside(&f, &root_final)?
    };
    if path.is_empty() && !starts_with_ci(&resolved, &root_final) {
        return Err(DocError::Denied);
    }
    Ok((f, resolved))
}

/// The entries of the directory at `path` below `root` (an empty path:
/// `root` itself): of the one directory that was checked. `Denied` is a
/// link that leads out; that Windows refuses is an `Io` error.
pub fn list(root: &Path, path: &str) -> Result<Vec<win::Listed>, DocError> {
    fn refused(e: io::Error) -> DocError {
        match e.kind() {
            io::ErrorKind::PermissionDenied => DocError::Io(e),
            _ => e.into(),
        }
    }
    let root_final = root_path_or(root, refused)?;
    let mut at = root.to_path_buf();
    if !path.is_empty() {
        names(path)?.iter().for_each(|n| at.push(n));
    }
    let d = File::options()
        .access_mode(LIST_DIRECTORY | READ_ATTRIBUTES | SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS)
        .open(&at)
        .map_err(refused)?;
    if !starts_with_ci(&win::final_path(&d).map_err(refused)?, &root_final) {
        return Err(DocError::Denied);
    }
    win::list_open(&d).map_err(refused)
}

/// The file at `path` below `root`, open to be deleted or renamed: what is
/// done then is done to this file, also when an app puts a link in place of
/// one of its folders meanwhile. A link at the end is the link itself.
fn open_to_change(root: &Path, path: &str, check: Check) -> Result<(File, PathBuf), DocError> {
    let names = names(path)?;
    let root_final = root_path(root)?;
    let at = names.iter().fold(PathBuf::from(root), |p, n| p.join(n));
    let f = File::options()
        .access_mode(DELETE | READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(&at)?;
    let resolved = inside(&f, &root_final)?;
    if f.metadata()?.is_dir() {
        return Err(DocError::Invalid("a folder is not a media item".into()));
    }
    check(&f, &resolved)?;
    Ok((f, resolved))
}

/// Deletes the file at `path` below `root`; no file is not an error.
pub fn delete(root: &Path, path: &str) -> Result<(), DocError> {
    match delete_checked(root, path, &|_, _| Ok(())) {
        Err(DocError::NotFound) => Ok(()),
        r => r,
    }
}

/// Deletes the file at `path` below `root` once `check` agrees.
pub fn delete_checked(root: &Path, path: &str, check: Check) -> Result<(), DocError> {
    let (f, _) = open_to_change(root, path, check)?;
    Ok(win::delete_open(&f)?)
}

/// Renames the file `from` to `to` once `check` agrees, and makes the
/// folders of `to`. An `AlreadyExists` error when something has that name;
/// nothing is replaced.
pub fn rename_checked(from: &Place, to: &Place, check: Check) -> Result<(), DocError> {
    let (f, _) = open_to_change(&from.root, &from.path, check).map_err(|e| from.told(e))?;
    let names = names(&to.path)?;
    let (name, folders) = names.split_last().ok_or(DocError::NotFound)?;
    fs::create_dir_all(&to.root)?;
    let root_final = root_path(&to.root)?;
    let mut at = to.root.clone();
    // Open until the end: Windows does not rename or delete a folder that
    // is open without sharing that, so none becomes a link meanwhile.
    let mut held = vec![hold_dir(&at)?];
    for n in folders {
        at.push(n);
        match fs::create_dir(&at) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let d = hold_dir(&at)?;
        inside(&d, &root_final)?;
        held.push(d);
    }
    let last = held.last().ok_or(DocError::NotFound)?;
    let target = win::final_path(last)?;
    if !starts_with_ci(&target, &root_final) {
        return Err(DocError::Denied);
    }
    match win::rename_open(&f, &target.join(name)) {
        // The user has the two folders on two drives.
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            return move_across(&f, from, &target.join(name), &root_final, check);
        }
        r => r?,
    }
    // A folder without files can become a link while it is open: then the
    // file must not stay where that led.
    if let Err(e) = inside(&f, &root_final) {
        warn!("shared_storage_rename_escaped", path = to.root.display());
        let _ = win::delete_open(&f);
        return Err(e);
    }
    Ok(())
}

/// Moves the open file `f`, that at `from`, to `to` on another volume: a
/// copy, and only once that is whole and on the disk the original goes.
fn move_across(
    f: &File,
    from: &Place,
    to: &Path,
    root_final: &Path,
    check: Check,
) -> Result<(), DocError> {
    let read = How {
        read: true,
        ..How::default()
    };
    let (mut src, _) = open_checked(&from.root, &from.path, read, check)?;
    if win::file_id(&src)? != win::file_id(f)? {
        // Another file took its name meanwhile.
        return Err(DocError::NotFound);
    }
    let mut copy = File::options()
        .access_mode(GENERIC_WRITE | DELETE | READ_ATTRIBUTES)
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(to)?;
    let done = inside(&copy, root_final).and_then(|_| {
        let n = io::copy(&mut src, &mut copy)?;
        if n != src.metadata()?.len() {
            return Err(io::Error::other("the file changed while it was moved").into());
        }
        if let Ok(t) = src.metadata()?.modified() {
            let _ = copy.set_modified(t);
        }
        copy.sync_all()?;
        Ok(win::delete_open(f)?)
    });
    if done.is_err() {
        // The original is still there.
        let _ = win::delete_open(&copy);
    }
    done
}

fn hold_dir(path: &Path) -> io::Result<File> {
    File::options()
        .access_mode(READ_ATTRIBUTES | LIST_DIRECTORY)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(BACKUP_SEMANTICS)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("andruna-shared-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_move_to_another_volume_leaves_one_file() {
        let base = temp("across");
        let (a, b) = (base.join("a"), base.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("x.jpg"), b"data").unwrap();
        fs::write(b.join("taken.jpg"), b"other").unwrap();
        let from = Place::new(a.clone(), "x.jpg");
        let root = root_path(&b).unwrap();
        let ok: Check = &|_, _| Ok(());
        let go = |name: &str, root: &Path| {
            let (f, _) = open_to_change(&a, "x.jpg", ok).unwrap();
            move_across(&f, &from, &b.join(name), root, ok)
        };
        assert!(go("taken.jpg", &root).is_err());
        assert_eq!(fs::read(b.join("taken.jpg")).unwrap(), b"other");
        // Not where it should be: no copy stays, the original does.
        assert!(go("y.jpg", &root_path(&a).unwrap()).is_err());
        assert!(!b.join("y.jpg").exists());
        assert_eq!(fs::read(a.join("x.jpg")).unwrap(), b"data");
        go("y.jpg", &root).unwrap();
        assert_eq!(fs::read(b.join("y.jpg")).unwrap(), b"data");
        assert!(!a.join("x.jpg").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn paths_are_checked() {
        assert!(names("DCIM/Camera/IMG_1.jpg").is_ok());
        assert!(names("Pictures/a b (1).png").is_ok());
        for bad in [
            "",
            "/DCIM/a.jpg",
            "DCIM/../a.jpg",
            "DCIM//a.jpg",
            "DCIM/./a.jpg",
            "DCIM\\a.jpg",
            "DCIM/a.jpg:stream",
            "DCIM/a.",
            "DCIM/a ",
            "DCIM/con.jpg",
            "DCIM/COM1",
            "DCIM/lpt9.txt",
            "DCIM/a\u{1}.jpg",
        ] {
            assert!(names(bad).is_err(), "{bad:?}");
        }
        assert!(names("DCIM/COM10").is_ok());
        let deep = vec!["a"; MAX_DEPTH + 1].join("/");
        assert!(names(&deep).is_err());
    }

    #[test]
    fn a_write_makes_the_folders_and_the_file_reads_back() {
        let root = temp("write").join("sdcard");
        let (mut f, size) = open(&root, "DCIM/Camera/IMG_1.jpg", "w").unwrap();
        assert_eq!(size, 0);
        f.write_all(b"\xff\xd8jpeg").unwrap();
        drop(f);
        let (mut f, size) = open(&root, "DCIM/Camera/IMG_1.jpg", "r").unwrap();
        assert_eq!(size, 6);
        let mut got = Vec::new();
        f.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"\xff\xd8jpeg");
        // "rw" keeps the content and seeks, as ExifInterface does.
        let (mut f, size) = open(&root, "DCIM/Camera/IMG_1.jpg", "rw").unwrap();
        assert_eq!(size, 6);
        f.seek(SeekFrom::Start(2)).unwrap();
        f.write_all(b"JP").unwrap();
        drop(f);
        assert_eq!(
            fs::read(root.join("DCIM/Camera/IMG_1.jpg")).unwrap(),
            b"\xff\xd8JPeg"
        );
        // "wa" appends; "wt" truncates.
        open(&root, "DCIM/Camera/IMG_1.jpg", "wa")
            .unwrap()
            .0
            .write_all(b"!")
            .unwrap();
        assert_eq!(
            fs::read(root.join("DCIM/Camera/IMG_1.jpg")).unwrap().len(),
            7
        );
        assert_eq!(open(&root, "DCIM/Camera/IMG_1.jpg", "wt").unwrap().1, 0);
        delete(&root, "DCIM/Camera/IMG_1.jpg").unwrap();
        assert!(!root.join("DCIM/Camera/IMG_1.jpg").exists());
        delete(&root, "DCIM/Camera/IMG_1.jpg").unwrap();
        fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn app_directories_are_made_for_their_app_only() {
        let root = temp("mkdirs").join("sdcard");
        let pkg = "org.example.app";
        let cache = format!("Android/data/{pkg}/cache");
        mkdirs(&root, pkg, &cache).unwrap();
        assert!(root.join(&cache).is_dir());
        // Again, and after the app deleted it.
        mkdirs(&root, pkg, &cache).unwrap();
        fs::remove_dir(root.join(&cache)).unwrap();
        mkdirs(&root, pkg, &cache).unwrap();
        assert!(root.join(&cache).is_dir());
        mkdirs(&root, pkg, &format!("Android/media/{pkg}")).unwrap();
        for bad in [
            "Android/data/org.example.other/cache",
            "Android/data",
            "Download/org.example.app",
            "Android/data/org.example.app/../org.example.other",
        ] {
            assert!(
                matches!(mkdirs(&root, pkg, bad), Err(DocError::Invalid(_))),
                "{bad}"
            );
        }
        // A file in the way is not a directory.
        fs::write(root.join(format!("Android/data/{pkg}/files")), b"x").unwrap();
        assert!(mkdirs(&root, pkg, &format!("Android/data/{pkg}/files")).is_err());
        fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_read_of_no_file_is_not_found() {
        let root = temp("read").join("sdcard");
        fs::create_dir_all(&root).unwrap();
        assert!(matches!(
            open(&root, "Pictures/none.png", "r"),
            Err(DocError::NotFound)
        ));
        assert!(!root.join("Pictures").exists(), "a read makes no folder");
        fs::create_dir(root.join("Pictures")).unwrap();
        assert!(matches!(
            open(&root, "Pictures", "rw"),
            Err(DocError::Invalid(_)) | Err(DocError::Denied)
        ));
        fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_rename_makes_folders_and_replaces_nothing() {
        let root = temp("rename").join("sdcard");
        let place = |p: &str| Place::new(root.clone(), p);
        let ok: Check = &|_, _| Ok(());
        open(&root, "DCIM/a.jpg", "w")
            .unwrap()
            .0
            .write_all(b"a")
            .unwrap();
        open(&root, "DCIM/b.jpg", "w")
            .unwrap()
            .0
            .write_all(b"b")
            .unwrap();
        rename_checked(&place("DCIM/a.jpg"), &place("Pictures/New/c.jpg"), ok).unwrap();
        assert_eq!(fs::read(root.join("Pictures/New/c.jpg")).unwrap(), b"a");
        // The same call again: the file is not there any more.
        assert!(matches!(
            rename_checked(&place("DCIM/a.jpg"), &place("Pictures/New/c.jpg"), ok),
            Err(DocError::NotFound)
        ));
        let taken = rename_checked(&place("DCIM/b.jpg"), &place("Pictures/New/c.jpg"), ok);
        assert!(
            matches!(&taken, Err(DocError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists),
            "{taken:?}"
        );
        assert_eq!(fs::read(root.join("Pictures/New/c.jpg")).unwrap(), b"a");
        assert_eq!(fs::read(root.join("DCIM/b.jpg")).unwrap(), b"b");
        // A refused one changes nothing, nor does a refused delete or cut.
        let no: Check = &|_, _| Err(DocError::Denied);
        let how = How {
            write: true,
            truncate: true,
            ..How::default()
        };
        assert!(rename_checked(&place("DCIM/b.jpg"), &place("DCIM/d.jpg"), no).is_err());
        assert!(delete_checked(&root, "DCIM/b.jpg", no).is_err());
        assert!(open_checked(&root, "DCIM/b.jpg", how, no).is_err());
        assert_eq!(fs::read(root.join("DCIM/b.jpg")).unwrap(), b"b");
        fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_link_out_of_the_storage_is_refused() {
        let base = temp("link");
        let root = base.join("sdcard");
        let outside = base.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"x").unwrap();
        // A junction needs no privilege; skip where it cannot be made.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("DCIM"))
            .arg(&outside)
            .output()
            .is_ok_and(|o| o.status.success());
        if made {
            // A root that is itself a link: any directory would do.
            let r = open(&root.join("DCIM"), "secret.txt", "r");
            assert!(matches!(r, Err(DocError::Denied)));
            let r = delete(&root.join("DCIM"), "secret.txt");
            assert!(matches!(r, Err(DocError::Denied)));
            assert!(matches!(
                open(&root, "DCIM/secret.txt", "r"),
                Err(DocError::Denied)
            ));
            assert!(matches!(
                open(&root, "DCIM/new.jpg", "w"),
                Err(DocError::Denied)
            ));
            assert!(matches!(
                delete(&root, "DCIM/secret.txt"),
                Err(DocError::Denied)
            ));
            assert!(outside.join("secret.txt").exists());
            fs::create_dir(root.join("Android")).unwrap();
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(root.join("Android").join("data"))
                .arg(&outside)
                .output()
                .is_ok_and(|o| o.status.success());
            assert!(made);
            assert!(matches!(
                mkdirs(&root, "a.b", "Android/data/a.b/cache"),
                Err(DocError::Denied)
            ));
            assert!(!outside.join("a.b").exists());
            fs::remove_dir(root.join("Android").join("data")).unwrap();
            fs::remove_dir(root.join("DCIM")).unwrap();
        } else {
            eprintln!("skipped: no junction");
        }
        fs::remove_dir_all(&base).unwrap();
    }
}
