//! Extended attributes: `setxattr`, `getxattr`, `listxattr` and
//! `removexattr`, with their `l` and `f` forms.
//!
//! The framework keeps the inode numbers of an app's cache and code cache
//! directories in `user.inode_cache` and `user.inode_code_cache` of its data
//! directory, so installd finds them without a path, and apps may keep
//! attributes of their own in the `user.` namespace.
//!
//! The attributes of the `user.` namespace are kept with the file, all in
//! one NTFS extended attribute (`ANDRUNA.XATTR`, [`crate::sys::ea`]), because
//! NTFS does not keep the case of attribute names. On disk: for each
//! attribute a `u8` name length, a little-endian `u16` value length, the
//! name without `user.`, and the value.
//!
//! Other namespaces answer as Android answers an app: `trusted.` cannot be
//! written (`EPERM`) and shows nothing (`ENODATA`), `security.` is read as
//! not set and cannot be written (`EPERM`; SELinux's label does not exist
//! here), `system.` and unknown names are not supported (`EOPNOTSUPP`).
//!
//! # Deviations from Linux
//!
//! - All attributes of a file share less than 64 KiB (the limit of NTFS's
//!   extended attributes); more is `ENOSPC`.
//! - Two processes that change attributes of one file at the same time can
//!   lose one of the changes. Within a process the changes are serialized.
//! - A volume without extended attributes answers `EOPNOTSUPP`.

use std::sync::Mutex;

use super::*;
use crate::linux::stat::{S_IFDIR, S_IFMT, S_IFREG};
use crate::sys::ea;
use crate::util::lock;

const XATTR_CREATE: u32 = 1;
const XATTR_REPLACE: u32 = 2;
/// The longest attribute name, with its namespace.
const NAME_MAX: usize = 255;
/// The longest value Linux accepts.
pub const VALUE_MAX: usize = 65536;
/// The most this module stores in the NTFS attribute.
const STORE_MAX: usize = 60 * 1024;
const USER: &[u8] = b"user.";

/// Serializes changes (each reads, changes and writes a file's record).
static CHANGES: Mutex<()> = Mutex::new(());

/// The file an attribute call names.
#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    Path { path: &'a [u8], follow: bool },
    Fd(i32),
}

/// An attribute name as an access sees it.
enum Name<'a> {
    /// The name without `user.`.
    User(&'a [u8]),
    /// Privileged: not there for an app.
    Privileged,
}

fn name_of(name: &[u8]) -> SysResult<Name<'_>> {
    if name.is_empty() || name.len() > NAME_MAX {
        return Err(Errno::ERANGE);
    }
    if let Some(n) = name.strip_prefix(USER) {
        if n.is_empty() {
            return Err(Errno::EINVAL);
        }
        return Ok(Name::User(n));
    }
    if name.starts_with(b"trusted.") || name.starts_with(b"security.") {
        return Ok(Name::Privileged);
    }
    Err(Errno::EOPNOTSUPP)
}

/// A handle to the target with `access`, and whether it is a regular file
/// or a directory (other types have no `user.` attributes, xattr(7)).
/// `None` for lx's own files, which have no attributes.
fn open_target(t: Target, access: u32) -> SysResult<Option<(OwnedHandle, bool)>> {
    let (h, info) = match t {
        Target::Path { path, follow } => {
            let found = super::links::following(AT_FDCWD, path, follow, |d, p| {
                if proc_lookup(d, p, !follow)?.is_some() {
                    return Ok(None);
                }
                open_handle(
                    &resolve_at(d, p)?,
                    FILE_READ_ATTRIBUTES.0 | access,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    !follow,
                )
                .map(Some)
            })?;
            let Some(found) = found else {
                return Ok(None);
            };
            found
        }
        Target::Fd(fd) => {
            let f = FDS.get(fd)?;
            if f.access() == O_PATH {
                return Err(Errno::EBADF);
            }
            let h = if let Some(r) = f.downcast::<RegularFile>() {
                r.raw_handle()
            } else if let Some(d) = f.downcast::<Directory>() {
                d.raw_handle()
            } else {
                return Ok(None);
            };
            let info = os::info(h)?;
            (ea::reopen(h, access)?, info)
        }
    };
    let kind = stat_from_info(&info).mode & S_IFMT;
    Ok(Some((h, kind == S_IFREG || kind == S_IFDIR)))
}

type Attributes = Vec<(Vec<u8>, Vec<u8>)>;

fn decode(mut b: &[u8]) -> Option<Attributes> {
    let mut v = Vec::new();
    while !b.is_empty() {
        let (head, rest) = b.split_at_checked(3)?;
        let (name, rest) = rest.split_at_checked(usize::from(head[0]))?;
        let len = usize::from(u16::from_le_bytes([head[1], head[2]]));
        let (value, rest) = rest.split_at_checked(len)?;
        v.push((name.to_vec(), value.to_vec()));
        b = rest;
    }
    Some(v)
}

fn encode(v: &Attributes) -> Vec<u8> {
    let mut b = Vec::new();
    for (name, value) in v {
        b.push(name.len() as u8);
        b.extend_from_slice(&(value.len() as u16).to_le_bytes());
        b.extend_from_slice(name);
        b.extend_from_slice(value);
    }
    b
}

fn load(h: &OwnedHandle) -> SysResult<Attributes> {
    match ea::read(h.raw(), ea::XATTR)? {
        Some(b) => decode(&b).ok_or(Errno::EIO),
        None => Ok(Vec::new()),
    }
}

fn store(h: &OwnedHandle, v: &Attributes) -> SysResult<()> {
    let b = encode(v);
    if b.len() > STORE_MAX {
        return Err(Errno::ENOSPC);
    }
    ea::write(h.raw(), ea::XATTR, &b)
}

/// `setxattr`, `lsetxattr`, `fsetxattr`.
pub fn set(t: Target, name: &[u8], value: &[u8], flags: u32) -> SysResult<()> {
    if flags & !(XATTR_CREATE | XATTR_REPLACE) != 0 || flags == XATTR_CREATE | XATTR_REPLACE {
        return Err(Errno::EINVAL);
    }
    let name = name_of(name)?;
    if value.len() > VALUE_MAX {
        return Err(Errno::E2BIG);
    }
    let access = FILE_READ_EA.0 | FILE_WRITE_EA.0;
    let Some((h, ordinary)) = open_target(t, access)? else {
        return Err(Errno::EOPNOTSUPP);
    };
    let Name::User(name) = name else {
        return Err(Errno::EPERM);
    };
    if !ordinary {
        return Err(Errno::EPERM);
    }
    if value.len() > usize::from(u16::MAX) {
        return Err(Errno::ENOSPC);
    }
    let _g = lock(&CHANGES);
    let mut v = load(&h)?;
    match v.iter_mut().find(|(n, _)| n == name) {
        Some(_) if flags & XATTR_CREATE != 0 => return Err(Errno::EEXIST),
        Some((_, old)) => *old = value.to_vec(),
        None if flags & XATTR_REPLACE != 0 => return Err(Errno::ENODATA),
        None => v.push((name.to_vec(), value.to_vec())),
    }
    store(&h, &v)
}

/// `getxattr`, `lgetxattr`, `fgetxattr`: the value.
pub fn get(t: Target, name: &[u8]) -> SysResult<Vec<u8>> {
    let name = name_of(name)?;
    let Some((h, ordinary)) = open_target(t, FILE_READ_EA.0)? else {
        return Err(Errno::ENODATA);
    };
    let Name::User(name) = name else {
        return Err(Errno::ENODATA);
    };
    if !ordinary {
        return Err(Errno::ENODATA);
    }
    load(&h)?
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v)
        .ok_or(Errno::ENODATA)
}

/// `listxattr`, `llistxattr`, `flistxattr`: the names, each with its NUL.
pub fn list(t: Target) -> SysResult<Vec<u8>> {
    let Some((h, _)) = open_target(t, FILE_READ_EA.0)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (n, _) in load(&h)? {
        out.extend_from_slice(USER);
        out.extend_from_slice(&n);
        out.push(0);
    }
    Ok(out)
}

/// `removexattr`, `lremovexattr`, `fremovexattr`.
pub fn remove(t: Target, name: &[u8]) -> SysResult<()> {
    let name = name_of(name)?;
    let access = FILE_READ_EA.0 | FILE_WRITE_EA.0;
    let Some((h, ordinary)) = open_target(t, access)? else {
        return Err(Errno::EOPNOTSUPP);
    };
    let Name::User(name) = name else {
        return Err(Errno::EPERM);
    };
    if !ordinary {
        return Err(Errno::EPERM);
    }
    let _g = lock(&CHANGES);
    let mut v = load(&h)?;
    let before = v.len();
    v.retain(|(n, _)| n != name);
    if v.len() == before {
        return Err(Errno::ENODATA);
    }
    store(&h, &v)
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_dir;
    use super::*;

    fn at(p: &str) -> Target<'_> {
        Target::Path {
            path: p.as_bytes(),
            follow: true,
        }
    }

    #[test]
    fn user_attributes_are_kept_with_the_file() {
        let d = test_dir("xattr");
        // What ContextImpl does with an app's data directory.
        let inode = 0x1234_5678_9abc_u64.to_le_bytes();
        set(at(&d), b"user.inode_cache", &inode, 0).unwrap();
        assert_eq!(get(at(&d), b"user.inode_cache"), Ok(inode.to_vec()));

        let p = format!("{d}/f");
        let fd = openat(AT_FDCWD, p.as_bytes(), O_RDWR | O_CREAT, 0o640).unwrap();
        assert_eq!(get(at(&p), b"user.a"), Err(Errno::ENODATA));
        assert_eq!(list(at(&p)), Ok(Vec::new()));
        // The case of names is kept, and an empty value is a value.
        set(Target::Fd(fd), b"user.Aa", b"1", 0).unwrap();
        set(at(&p), b"user.aa", b"", 0).unwrap();
        assert_eq!(get(Target::Fd(fd), b"user.Aa"), Ok(b"1".to_vec()));
        assert_eq!(get(at(&p), b"user.aa"), Ok(Vec::new()));
        assert_eq!(list(at(&p)), Ok(b"user.Aa\0user.aa\0".to_vec()));
        assert_eq!(
            set(at(&p), b"user.aa", b"2", XATTR_CREATE),
            Err(Errno::EEXIST)
        );
        assert_eq!(
            set(at(&p), b"user.b", b"2", XATTR_REPLACE),
            Err(Errno::ENODATA)
        );
        set(at(&p), b"user.aa", &[7; 4000], XATTR_REPLACE).unwrap();
        assert_eq!(get(at(&p), b"user.aa"), Ok(vec![7; 4000]));
        // Not in the way of the stored mode.
        let mode = fstatat(AT_FDCWD, p.as_bytes(), 0).unwrap().mode;
        fchmodat(AT_FDCWD, p.as_bytes(), 0o600, 0).unwrap();
        assert_eq!(
            fstatat(AT_FDCWD, p.as_bytes(), 0).unwrap().mode,
            (mode & S_IFMT) | 0o600
        );
        assert_eq!(get(at(&p), b"user.aa"), Ok(vec![7; 4000]));
        remove(at(&p), b"user.aa").unwrap();
        assert_eq!(remove(at(&p), b"user.aa"), Err(Errno::ENODATA));
        remove(Target::Fd(fd), b"user.Aa").unwrap();
        assert_eq!(list(at(&p)), Ok(Vec::new()));
        close(fd).unwrap();
    }

    #[test]
    fn other_names_answer_as_for_an_app() {
        let d = test_dir("xattr-names");
        assert_eq!(get(at(&d), b"security.selinux"), Err(Errno::ENODATA));
        assert_eq!(set(at(&d), b"security.selinux", b"x", 0), Err(Errno::EPERM));
        assert_eq!(set(at(&d), b"trusted.x", b"x", 0), Err(Errno::EPERM));
        assert_eq!(
            get(at(&d), b"system.posix_acl_access"),
            Err(Errno::EOPNOTSUPP)
        );
        assert_eq!(set(at(&d), b"user.", b"x", 0), Err(Errno::EINVAL));
        assert_eq!(set(at(&d), b"", b"x", 0), Err(Errno::ERANGE));
        assert_eq!(set(at(&d), &[b'u'; 256], b"x", 0), Err(Errno::ERANGE));
        assert_eq!(set(at(&d), b"user.x", b"x", 3), Err(Errno::EINVAL));
        assert_eq!(
            set(at(&d), b"user.x", &vec![0; VALUE_MAX + 1], 0),
            Err(Errno::E2BIG)
        );
        assert_eq!(
            set(at(&d), b"user.x", &vec![0; STORE_MAX], 0),
            Err(Errno::ENOSPC)
        );
        assert_eq!(get(at(&format!("{d}/none")), b"user.x"), Err(Errno::ENOENT));
        assert_eq!(get(at("/proc/self/maps"), b"user.x"), Err(Errno::ENODATA));
    }

    #[test]
    fn a_damaged_record_is_not_read() {
        assert_eq!(decode(&[1, 0]), None);
        assert_eq!(decode(&[2, 0, 0, b'a']), None);
        assert_eq!(decode(&[1, 9, 0, b'a', 1]), None);
        let v: Attributes = vec![(b"n".to_vec(), b"value".to_vec()), (b"m".to_vec(), vec![])];
        assert_eq!(decode(&encode(&v)), Some(v));
    }
}
