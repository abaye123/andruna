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
use crate::user_folders::InUse;
use crate::warn;

/// The shared storage directory in an app's data directory (the guest's
/// `/sdcard`, andruna-app's `framework::SHARED_STORAGE`).
pub const DIR: &str = "sdcard";

/// `FILE_FLAG_OPEN_REPARSE_POINT`.
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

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
    /// Keeps the user's folder there while it is used.
    _in_use: Option<InUse>,
}

impl Place {
    pub fn new(root: PathBuf, path: &str) -> Self {
        Self {
            root,
            prefix: String::new(),
            path: path.to_string(),
            _in_use: None,
        }
    }

    /// The file `path` below `root`, which is the storage's directory
    /// `dir`.
    pub(crate) fn mapped(root: PathBuf, dir: &str, path: &str, in_use: InUse) -> Self {
        Self {
            root,
            prefix: format!("{dir}/"),
            path: path.to_string(),
            _in_use: Some(in_use),
        }
    }

    /// [`open`] at this place.
    pub fn open(&self, mode: &str) -> Result<(File, u64), DocError> {
        open(&self.root, &self.path, mode)
    }

    /// Makes a new file at this place and opens it for writing: an
    /// `AlreadyExists` error when something has that name.
    pub fn create(&self) -> Result<File, DocError> {
        open_as(&self.root, &self.path, "w", true).map(|(f, _)| f)
    }

    /// [`delete`] at this place.
    pub fn delete(&self) -> Result<(), DocError> {
        delete(&self.root, &self.path)
    }
}

/// The place of a package's file in its shared storage.
pub type SharedStorage = Box<dyn Fn(&str, &str) -> Result<Place, DocError> + Send + Sync>;

/// The final path of `root`. The app may change its own directory: a link
/// in its place would make any other directory the root.
pub(crate) fn root_path(root: &Path) -> Result<PathBuf, DocError> {
    // One handle for the check and the path: nothing can change in between.
    let f = File::options()
        .access_mode(READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(root)?;
    if f.metadata()?.file_type().is_symlink() {
        warn!("shared_storage_link_refused", path = root.display());
        return Err(DocError::Denied);
    }
    Ok(win::final_path(&f)?)
}

fn open_dir(path: &Path) -> io::Result<File> {
    File::options()
        .access_mode(READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS)
        .open(path)
}

/// Fails unless `f` resolved strictly below `root` (a final path).
fn inside(f: &File, root: &Path) -> Result<(), DocError> {
    let at = win::final_path(f)?;
    if starts_with_ci(&at, root) && at.components().count() > root.components().count() {
        Ok(())
    } else {
        warn!("shared_storage_escape_refused", path = at.display());
        Err(DocError::Denied)
    }
}

/// Opens the file at `path` below `root` in a `ParcelFileDescriptor`
/// mode; a write creates it and its folders. Returns the file and its
/// size.
pub fn open(root: &Path, path: &str, mode: &str) -> Result<(File, u64), DocError> {
    open_as(root, path, mode, false)
}

/// [`open`]; with `new`, only a file that is not there yet.
fn open_as(root: &Path, path: &str, mode: &str, new: bool) -> Result<(File, u64), DocError> {
    let m = Mode::parse(mode).ok_or_else(|| DocError::Invalid(format!("bad mode `{mode}`")))?;
    let names = names(path)?;
    if m.write {
        fs::create_dir_all(root)?;
    }
    let root_final = root_path(root)?;
    let mut at = PathBuf::from(root);
    for n in &names[..names.len() - 1] {
        at.push(n);
        if m.write {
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
    if m.append {
        o.append(true);
    } else {
        o.read(m.read).write(m.write);
    }
    if m.write {
        o.create(true).create_new(new);
    }
    let f = o.open(&at)?;
    inside(&f, &root_final)?;
    let md = f.metadata()?;
    if md.is_dir() {
        return Err(DocError::Invalid(
            "a folder cannot be opened as a file".into(),
        ));
    }
    if m.truncate {
        f.set_len(0)?;
    }
    Ok((f, if m.truncate { 0 } else { md.len() }))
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

/// Deletes the file at `path` below `root`; no file is not an error.
pub fn delete(root: &Path, path: &str) -> Result<(), DocError> {
    let names = names(path)?;
    let root_final = match root_path(root) {
        Err(DocError::NotFound) => return Ok(()),
        r => r?,
    };
    let at = names.iter().fold(PathBuf::from(root), |p, n| p.join(n));
    let f = match File::options()
        .access_mode(READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(&at)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    inside(&f, &root_final)?;
    if f.metadata()?.is_dir() {
        return Err(DocError::Invalid("a folder is not a media item".into()));
    }
    drop(f);
    match fs::remove_file(&at) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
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
