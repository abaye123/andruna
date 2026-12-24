//! Directories of an app's data that keep their place while the store or
//! sysd works in them.
//!
//! An app can write in its data directory, so it could put a junction in
//! the place of a directory there, or of one above it, and what is done
//! there for the app would happen in the junction's target, with the
//! user's rights. An open file in the directory prevents that: Windows
//! renames no directory with an open file below it, and makes no junction
//! of one that is not empty.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HANDLE, MAX_PATH};
use windows::Win32::Storage::FileSystem::{
    FILE_NAME_NORMALIZED, GETFINALPATHNAMEBYHANDLE_FLAGS, GetFinalPathNameByHandleW,
    VOLUME_NAME_DOS,
};

const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
/// Windows does not follow the reparse point.
const ERROR_CANT_ACCESS_FILE: i32 = 1920;
const DELETE: u32 = 0x0001_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

/// The directory is not where its name says.
#[derive(Debug)]
struct LeadsOut;

impl std::fmt::Display for LeadsOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a link leads out of the app's data")
    }
}

impl std::error::Error for LeadsOut {}

/// Whether `e` says that a link is in the place of the directory or of one
/// above it.
pub fn leads_out(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|e| e.is::<LeadsOut>())
}

/// A directory of an app's data that stays what it is until this is
/// dropped.
pub struct HeldDir {
    /// Deleted when it is closed.
    _guard: File,
    name: OsString,
}

impl HeldDir {
    /// Holds `dir`, which is the app's `data` directory or below it.
    /// `None`: there is no such directory. An error ([`leads_out`]) when it
    /// is not where its name says, below the parent of `data`, which is not
    /// the app's.
    pub fn open(data: &Path, dir: &Path) -> io::Result<Option<Self>> {
        match std::fs::metadata(dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            // A link as lx makes them (ADR 0275) is in its place or above.
            Err(e) if e.raw_os_error() == Some(ERROR_CANT_ACCESS_FILE) => {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, LeadsOut));
            }
            Err(e) => return Err(e),
        }
        let own = data.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let below = dir
            .strip_prefix(own)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let own = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(own)?;
        // Name by name: a caller's `a/b` is `a\b` in the path Windows gives.
        let mut want = final_path(&own)?;
        want.extend(below.components());
        let mut id = [0u8; 8];
        crate::sys::random_bytes(&mut id).map_err(|e| io::Error::other(e.to_string()))?;
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let name = OsString::from(format!(".andruna-held-{id}"));
        let guard = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(dir.join(&name))?;
        let at = final_path(&guard)?;
        let same = at.parent().is_some_and(|p| {
            p.to_string_lossy().to_lowercase() == want.to_string_lossy().to_lowercase()
        });
        if !same {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, LeadsOut));
        }
        Ok(Some(Self {
            _guard: guard,
            name,
        }))
    }

    /// [`HeldDir::open`], and makes `dir` and what is missing above it, each
    /// in a directory that is held.
    pub fn create(data: &Path, dir: &Path) -> io::Result<Self> {
        let below = dir
            .strip_prefix(data)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let open = |at: &Path| {
            Self::open(data, at)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("{} is not a directory", at.display()),
                )
            })
        };
        let mut at = data.to_path_buf();
        std::fs::create_dir_all(&at)?;
        let mut held = open(&at)?;
        for c in below.components() {
            at.push(c);
            match std::fs::create_dir(&at) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
            // The one above stays held until this one is.
            held = open(&at)?;
        }
        Ok(held)
    }

    /// The file in the directory that holds it.
    pub fn name(&self) -> &OsStr {
        &self.name
    }
}

/// The path Windows resolves an open file or folder to (junctions and
/// symbolic links followed), as a DOS path without the `\\?\` prefix.
pub fn final_path(f: &File) -> io::Result<PathBuf> {
    let h = HANDLE(f.as_raw_handle());
    let mut buf = vec![0u16; MAX_PATH as usize];
    loop {
        // SAFETY: `h` is an open handle borrowed from `f`; the buffer is
        // valid for its length.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                h,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
            )
        } as usize;
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if n < buf.len() {
            buf.truncate(n);
            break;
        }
        buf.resize(n + 1, 0);
    }
    let s = OsString::from_wide(&buf).to_string_lossy().into_owned();
    let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    };
    Ok(PathBuf::from(s))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    /// A junction needs no privilege, so an app could make one.
    pub(crate) fn junction(at: &Path, to: &Path) {
        let o = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(at)
            .arg(to)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }

    #[test]
    fn a_directory_is_made_in_its_place_or_not_at_all() {
        let d = std::env::temp_dir().join(format!("andruna-pkg-held-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let (data, other) = (d.join("data").join("a.b"), d.join("other"));
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(data.parent().unwrap()).unwrap();
        let dir = data.join("x").join("y");
        assert!(HeldDir::open(&data, &dir).unwrap().is_none());
        // Made twice: it is there the second time.
        for _ in 0..2 {
            let held = HeldDir::create(&data, &dir).unwrap();
            assert!(fs::rename(data.join("x"), data.join("z")).is_err());
            assert!(fs::rename(&dir, data.join("z")).is_err());
            assert!(fs::remove_file(dir.join(held.name())).is_err());
            drop(held);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }
        // However the caller separates the names; never by a way out.
        assert!(HeldDir::open(&data, &data.join("x/y")).unwrap().is_some());
        assert!(HeldDir::open(&data, &data.join("x/../../../other")).is_err());
        for at in [dir.clone(), data.join("x"), data.clone()] {
            fs::remove_dir_all(&at).unwrap();
            junction(&at, &other);
            let e = HeldDir::create(&data, &dir).err().unwrap();
            assert!(leads_out(&e), "{e}");
            assert_eq!(fs::read_dir(&other).unwrap().count(), 0, "{at:?}");
            fs::remove_dir(&at).unwrap();
            fs::create_dir_all(&dir).unwrap();
        }
        assert!(HeldDir::open(&data, &other).is_err());
        fs::remove_dir_all(&d).unwrap();
    }
}
