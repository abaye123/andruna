//! Symbolic links. lx makes and follows them itself.
//!
//! A link is a file with WSL's reparse tag (`IO_REPARSE_TAG_LX_SYMLINK`),
//! which holds the Linux target as it was given. Any process that may write
//! to the directory can make one, where a Windows symbolic link needs
//! developer mode or a privilege that users do not have. Windows does not
//! follow it: a call on a path that leads through one fails with `ELOOP`
//! (`ERROR_CANT_ACCESS_FILE`), and only then is the path walked
//! ([`following`]), so a path without links costs nothing more.
//!
//! A target is a Linux path, which goes through the mount table as every
//! path of the process does: a link reaches nothing that the process could
//! not name. For a Windows program a link is a file that it cannot open.
//!
//! # Deviations from Linux
//!
//! - Windows' own symbolic links (made by an earlier version in developer
//!   mode, or from outside) are followed by Windows, and by lx when the
//!   path goes on through one of lx's; `readlink` gives their target.
//! - Shared storage has no links, as on Android, and neither has a volume
//!   without reparse points (FAT, exFAT): `symlink` fails with `EPERM`.

use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::path::PATH_MAX;
use super::*;
use crate::sys::file::LinkTarget;

/// How many links one path may lead through (Linux's `MAXSYMLINKS`).
const MAX_LINKS: usize = 40;

/// The roots of shared storage.
const SHARED_STORAGE: [&[u8]; 3] = [b"/sdcard", b"/storage", b"/mnt"];

/// Whether `path` (absolute) is on shared storage, which Android mounts
/// `noexec` and whose file system has no links.
pub fn on_shared_storage(path: &[u8]) -> bool {
    SHARED_STORAGE
        .iter()
        .any(|r| path.starts_with(r) && matches!(path.get(r.len()), None | Some(b'/')))
}

/// The Linux form of a stored target; `None` for a Windows path that no
/// mount holds.
fn linux_target(t: &LinkTarget) -> Option<Vec<u8>> {
    match t {
        LinkTarget::Linux(b) => Some(b.clone()),
        LinkTarget::Windows { name, relative } => {
            if *relative {
                let mut out = Vec::new();
                for (i, c) in name.split(|&c| c == u16::from(b'\\')).enumerate() {
                    if i > 0 {
                        out.push(b'/');
                    }
                    out.extend(path::decode_component(c));
                }
                return Some(out);
            }
            // `\??\C:\dir\name` -> `\\?\C:\dir\name`, then back through the
            // mount table.
            let mut w = name.clone();
            if w.starts_with(&[92, 63, 63, 92]) {
                w[1] = 92;
            }
            util::read(&MOUNTS).unresolve(&w)
        }
    }
}

/// The target of the link open as `h`, as `readlink` gives it.
pub(super) fn target_of(h: &OwnedHandle) -> SysResult<Vec<u8>> {
    let t = os::read_link(h.raw())?;
    Ok(linux_target(&t).unwrap_or_else(|| match t {
        LinkTarget::Windows { name, .. } => String::from_utf16_lossy(&name).into_bytes(),
        LinkTarget::Linux(b) => b,
    }))
}

/// The target of `path` when it is a symbolic link.
fn target_at(path: &LinuxPath) -> SysResult<Option<Vec<u8>>> {
    // A name without a place on the disk, such as a socket that the host
    // answers, is no link.
    let Ok(w) = util::read(&MOUNTS).resolve(path) else {
        return Ok(None);
    };
    if os::attributes(&w).is_none_or(|a| a & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0) {
        return Ok(None);
    }
    let h = os::create(
        &w,
        FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )
    .map_err(Errno::from_win32)?;
    if !is_symlink_tag(os::info(h.raw())?.reparse_tag) {
        return Ok(None);
    }
    Ok(linux_target(&os::read_link(h.raw())?))
}

/// `path` with its symbolic links followed, the last name's only when
/// `last` or when a slash follows it; `None` when it has none.
pub(crate) fn follow(path: &LinuxPath, last: bool) -> SysResult<Option<LinuxPath>> {
    let mut linux = path.clone();
    let mut followed = 0;
    let mut n = 1;
    while n < linux.components.len() + usize::from(last || linux.trailing_slash) {
        let Some(target) = target_at(&linux.prefix(n))? else {
            n += 1;
            continue;
        };
        followed += 1;
        if followed > MAX_LINKS {
            return Err(Errno::ELOOP);
        }
        let mut next = normalize(&linux.prefix(n - 1).to_bytes(), &target)?;
        if n < linux.components.len() {
            next.components.extend_from_slice(&linux.components[n..]);
            next.trailing_slash = false;
        }
        next.trailing_slash |= linux.trailing_slash;
        linux = next;
        n = 1;
    }
    Ok((followed > 0).then_some(linux))
}

/// The error of a path that ends in a slash and is no directory; a link
/// before the slash is followed first ([`following`]).
pub(super) fn no_directory(info: &os::Info) -> Errno {
    if is_symlink_tag(info.reparse_tag) {
        Errno::ELOOP
    } else {
        Errno::ENOTDIR
    }
}

/// Runs `op`, a call on `path` relative to `dirfd`, and when it ends at a
/// symbolic link that Windows does not follow, runs it on the path the
/// links lead to (the last name's link only when `last`).
pub(super) fn following<T>(
    dirfd: i32,
    path: &[u8],
    last: bool,
    op: impl Fn(i32, &[u8]) -> SysResult<T>,
) -> SysResult<T> {
    match op(dirfd, path) {
        Err(Errno::ELOOP) => {
            let Some(real) = follow(&linux_at(dirfd, path)?, last)? else {
                return Err(Errno::ELOOP);
            };
            let mut p = real.to_bytes();
            if real.trailing_slash && p.last() != Some(&b'/') {
                p.push(b'/');
            }
            op(AT_FDCWD, &p)
        }
        r => r,
    }
}

/// [`normalize`] with `..` behind a symbolic link leading out of the
/// directory that the link leads to, not of the one that holds the link.
pub(super) fn normalize_through(base: &[u8], path: &[u8]) -> SysResult<LinuxPath> {
    if path.len() >= PATH_MAX {
        return Err(Errno::ENAMETOOLONG);
    }
    let (mut base, mut path) = (base.to_vec(), path);
    // Not recursive: a path has room for more than a thousand `..`.
    'path: loop {
        let mut named = false;
        let mut at = 0;
        for part in path.split(|&b| b == b'/') {
            if part == b".." && named {
                let dir = normalize(&base, &path[..at])?;
                let dir = follow(&dir, true)?.unwrap_or(dir);
                let mut up = dir.prefix(dir.components.len().saturating_sub(1));
                let rest = &path[at + part.len()..];
                let Some(from) = rest.iter().position(|&b| b != b'/') else {
                    up.trailing_slash = true;
                    return Ok(up);
                };
                base = up.to_bytes();
                path = &rest[from..];
                continue 'path;
            }
            named |= !matches!(part, b"" | b"." | b"..");
            at += part.len() + 1;
        }
        return normalize(&base, path);
    }
}

/// `symlinkat`.
pub fn symlinkat(target: &[u8], newdirfd: i32, linkpath: &[u8]) -> SysResult<()> {
    if target.is_empty() {
        return Err(Errno::ENOENT);
    }
    if target.len() >= PATH_MAX {
        return Err(Errno::ENAMETOOLONG);
    }
    following(newdirfd, linkpath, false, |dirfd, p| {
        let link = resolve_at(dirfd, p)?;
        if os::attributes(&link.windows).is_some() {
            return Err(Errno::EEXIST);
        }
        if link.linux.trailing_slash {
            return Err(Errno::ENOENT);
        }
        if on_shared_storage(&link.linux.to_bytes()) {
            return Err(Errno::EPERM);
        }
        os::create_link(&link.windows, target).map_err(|c| names::name_error(c, &link))
    })
}

/// `readlinkat`: the target without a terminating NUL, at most `size`
/// bytes.
pub fn readlinkat(dirfd: i32, path: &[u8], size: usize) -> SysResult<Vec<u8>> {
    if size == 0 || size > i32::MAX as usize {
        return Err(Errno::EINVAL);
    }
    following(dirfd, path, false, |dirfd, path| {
        let mut t = if let Some((_, node)) = proc_lookup(dirfd, path, true)? {
            let proc::Node::Link(t) = node else {
                return Err(Errno::EINVAL);
            };
            t
        } else {
            let r = resolve_at(dirfd, path)?;
            let (h, info) = names::open_name(&r, 0)?;
            if !is_symlink_tag(info.reparse_tag) {
                return Err(Errno::EINVAL);
            }
            target_of(&h)?
        };
        t.truncate(size);
        Ok(t)
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_dir;
    use super::*;
    use crate::linux::stat::{S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};

    fn link(target: &str, at: &str) -> SysResult<()> {
        symlinkat(target.as_bytes(), AT_FDCWD, at.as_bytes())
    }

    fn open(p: &str, flags: u32) -> SysResult<i32> {
        openat(AT_FDCWD, p.as_bytes(), flags, 0o644)
    }

    fn put(p: &str, data: &[u8]) {
        let fd = open(p, O_CREAT | O_WRONLY | O_TRUNC).unwrap();
        assert_eq!(write(fd, UserBuf::from_ref(data)), Ok(data.len()));
        close(fd).unwrap();
    }

    fn get(p: &str) -> SysResult<Vec<u8>> {
        let fd = open(p, O_RDONLY)?;
        let mut b = vec![0; 64];
        let n = read(fd, UserBuf::from_mut(&mut b))?;
        close(fd)?;
        b.truncate(n);
        Ok(b)
    }

    fn target(p: &str) -> SysResult<String> {
        readlinkat(AT_FDCWD, p.as_bytes(), 8192).map(|t| String::from_utf8(t).unwrap())
    }

    fn stat(p: &str) -> SysResult<StatData> {
        fstatat(AT_FDCWD, p.as_bytes(), 0)
    }

    fn lstat(p: &str) -> SysResult<StatData> {
        fstatat(AT_FDCWD, p.as_bytes(), AT_SYMLINK_NOFOLLOW)
    }

    /// The path a descriptor was opened at, as bionic's `realpath` asks.
    fn real(p: &str) -> SysResult<String> {
        let fd = open(p, O_PATH)?;
        let r = target(&format!("/proc/self/fd/{fd}"));
        close(fd)?;
        r
    }

    #[test]
    fn a_link_leads_to_its_file() {
        let d = test_dir("links-file");
        let (t, l) = (format!("{d}/t.txt"), format!("{d}/l"));
        put(&t, b"file");
        // Without a privilege, whatever Windows' settings are.
        assert_eq!(link("t.txt", &l), Ok(()));
        assert_eq!(target(&l).unwrap(), "t.txt");
        assert_eq!(
            readlinkat(AT_FDCWD, l.as_bytes(), 2),
            Ok(b"t.".to_vec()),
            "cut to the buffer"
        );
        assert_eq!(target(&t), Err(Errno::EINVAL));
        assert_eq!(link("t.txt", &l), Err(Errno::EEXIST));
        assert_eq!(link("", &format!("{d}/e")), Err(Errno::ENOENT));
        let st = lstat(&l).unwrap();
        assert_eq!((st.mode, st.size), (S_IFLNK | 0o777, 5));
        assert_eq!(stat(&l).unwrap().ino, stat(&t).unwrap().ino);
        assert_eq!(get(&l).unwrap(), b"file");
        put(&l, b"by link");
        assert_eq!(get(&t).unwrap(), b"by link");
        assert_eq!(real(&l).unwrap(), t);
        assert_eq!(open(&l, O_RDONLY | O_NOFOLLOW), Err(Errno::ELOOP));
        // The link itself, as `O_PATH | O_NOFOLLOW` opens it.
        let fd = open(&l, O_PATH | O_NOFOLLOW).unwrap();
        assert_eq!(fstat(fd).unwrap().size, 5);
        close(fd).unwrap();
        assert_eq!(open(&l, O_CREAT | O_EXCL | O_WRONLY), Err(Errno::EEXIST));
        assert_eq!(mkdirat(AT_FDCWD, l.as_bytes(), 0o755), Err(Errno::EEXIST));
        // An absolute target, and one that leaves the directory.
        let (a, r) = (format!("{d}/abs"), format!("{d}/rel"));
        link(&t, &a).unwrap();
        link("../links-file/t.txt", &r).unwrap();
        assert_eq!(target(&a).unwrap(), t);
        assert_eq!(get(&a).unwrap(), b"by link");
        assert_eq!(get(&r).unwrap(), b"by link");
        // The calls that change a file change the target.
        fchmodat(AT_FDCWD, l.as_bytes(), 0o600, 0).unwrap();
        assert_eq!(stat(&t).unwrap().mode, S_IFREG | 0o600);
        truncate(l.as_bytes(), 2).unwrap();
        assert_eq!(stat(&t).unwrap().size, 2);
        faccessat(AT_FDCWD, l.as_bytes(), R_OK | W_OK, 0).unwrap();
        statfs(l.as_bytes()).unwrap();
        let at = |p: &str, follow| xattr::Target::Path {
            path: p.as_bytes().to_vec().leak(),
            follow,
        };
        xattr::set(at(&l, true), b"user.k", b"v", 0).unwrap();
        assert_eq!(xattr::get(at(&t, false), b"user.k").unwrap(), b"v");
        utimensat(AT_FDCWD, Some(l.as_bytes()), None, 0).unwrap();
        // `rename` and `unlink` take the link.
        let m = format!("{d}/moved");
        renameat2(AT_FDCWD, l.as_bytes(), AT_FDCWD, m.as_bytes(), 0).unwrap();
        assert_eq!(target(&m).unwrap(), "t.txt");
        unlinkat(AT_FDCWD, m.as_bytes(), 0).unwrap();
        assert_eq!(lstat(&m), Err(Errno::ENOENT));
        assert!(stat(&t).is_ok());
    }

    #[test]
    fn a_link_to_nothing_and_links_in_a_circle() {
        let d = test_dir("links-none");
        let (l, t) = (format!("{d}/l"), format!("{d}/later"));
        link("later", &l).unwrap();
        assert_eq!(stat(&l), Err(Errno::ENOENT));
        assert_eq!(get(&l), Err(Errno::ENOENT));
        assert_eq!(
            faccessat(AT_FDCWD, l.as_bytes(), F_OK, 0),
            Err(Errno::ENOENT)
        );
        assert_eq!(lstat(&l).unwrap().mode & S_IFMT, S_IFLNK);
        // Creating through it makes the target.
        put(&l, b"now");
        assert_eq!(get(&t).unwrap(), b"now");
        let (a, b) = (format!("{d}/a"), format!("{d}/b"));
        link("b", &a).unwrap();
        link("a", &b).unwrap();
        assert_eq!(stat(&a), Err(Errno::ELOOP));
        assert_eq!(get(&format!("{b}/x")), Err(Errno::ELOOP));
        assert_eq!(target(&a).unwrap(), "b");
        // As many in a row as Linux follows, and one more.
        put(&format!("{d}/n0"), b"end");
        for n in 1..=41 {
            link(&format!("n{}", n - 1), &format!("{d}/n{n}")).unwrap();
        }
        assert_eq!(get(&format!("{d}/n40")).unwrap(), b"end");
        assert_eq!(get(&format!("{d}/n41")), Err(Errno::ELOOP));
        // The longest target.
        let (long, p) = ("x/".repeat(2047) + "x", format!("{d}/long"));
        link(&long, &p).unwrap();
        assert_eq!(target(&p).unwrap(), long);
        assert_eq!(lstat(&p).unwrap().size, 4095);
        assert_eq!(
            link(&(long + "x"), &format!("{d}/longer")),
            Err(Errno::ENAMETOOLONG)
        );
    }

    #[test]
    fn paths_go_through_a_link_to_a_directory() {
        let d = test_dir("links-dir");
        let sub = format!("{d}/real/sub");
        for p in [format!("{d}/real"), sub.clone(), format!("{d}/other")] {
            mkdirat(AT_FDCWD, p.as_bytes(), 0o755).unwrap();
        }
        link("real/sub", &format!("{d}/dir")).unwrap();
        link(&format!("{d}/dir"), &format!("{d}/twice")).unwrap();
        for l in ["dir", "twice"] {
            let l = format!("{d}/{l}");
            put(&format!("{l}/f"), l.as_bytes());
            assert_eq!(get(&format!("{sub}/f")).unwrap(), l.as_bytes());
            assert_eq!(real(&format!("{l}/f")).unwrap(), format!("{sub}/f"));
            assert_eq!(stat(&l).unwrap().mode & S_IFMT, S_IFDIR);
            // A slash asks for the directory, also of `lstat`.
            assert_eq!(lstat(&format!("{l}/")).unwrap().mode & S_IFMT, S_IFDIR);
            assert_eq!(lstat(&l).unwrap().mode & S_IFMT, S_IFLNK);
            assert_eq!(directory(l.as_bytes()).unwrap(), sub.as_bytes());
            assert_eq!(get(&format!("{l}/none")), Err(Errno::ENOENT));
            assert_eq!(get(&format!("{l}/f/x")), Err(Errno::ENOTDIR));
            // `..` is where the directory is, not where the link is.
            put(&format!("{d}/real/up"), b"real");
            put(&format!("{d}/up"), b"here");
            assert_eq!(get(&format!("{l}/../up")).unwrap(), b"real");
            assert_eq!(get(&format!("{d}/other/../up")).unwrap(), b"here");
            assert_eq!(real(&format!("{l}/..")).unwrap(), format!("{d}/real"));
            // Names made, moved and removed below it.
            let (n, m) = (format!("{l}/n"), format!("{d}/other/m"));
            mkdirat(AT_FDCWD, n.as_bytes(), 0o755).unwrap();
            renameat2(AT_FDCWD, n.as_bytes(), AT_FDCWD, m.as_bytes(), 0).unwrap();
            renameat2(AT_FDCWD, m.as_bytes(), AT_FDCWD, n.as_bytes(), 0).unwrap();
            assert_eq!(stat(&format!("{sub}/n")).unwrap().mode & S_IFMT, S_IFDIR);
            unlinkat(AT_FDCWD, n.as_bytes(), AT_REMOVEDIR).unwrap();
            link("f", &format!("{l}/inner")).unwrap();
            assert_eq!(get(&format!("{l}/inner")).unwrap(), l.as_bytes());
            unlinkat(AT_FDCWD, format!("{l}/inner").as_bytes(), 0).unwrap();
            // A descriptor of the directory is of the real one.
            let dfd = open(&l, O_RDONLY | O_DIRECTORY).unwrap();
            assert_eq!(fstatat(dfd, b"../up", 0).unwrap().size, 4);
            close(dfd).unwrap();
        }
        // Removing the directory's link leaves the directory.
        assert_eq!(
            unlinkat(AT_FDCWD, format!("{d}/dir").as_bytes(), AT_REMOVEDIR),
            Err(Errno::ENOTDIR)
        );
        unlinkat(AT_FDCWD, format!("{d}/dir").as_bytes(), 0).unwrap();
        assert!(get(&format!("{sub}/f")).is_ok());
        assert_eq!(stat(&format!("{d}/twice")), Err(Errno::ENOENT));
        // The listing names the kind.
        // A pipe with a name is made below a link, not in place of one.
        let node = |p: &str| {
            let mode = crate::linux::stat::S_IFIFO | 0o600;
            mknodat(AT_FDCWD, p.as_bytes(), mode)
        };
        link("real/sub", &format!("{d}/again")).unwrap();
        node(&format!("{d}/again/pipe")).unwrap();
        assert!(stat(&format!("{sub}/pipe")).is_ok());
        assert_eq!(node(&format!("{d}/again")), Err(Errno::EEXIST));
        let fd = open(&d, O_RDONLY | O_DIRECTORY).unwrap();
        let b = getdents64(fd, 4096).unwrap();
        close(fd).unwrap();
        let at = b.windows(6).position(|w| w == b"twice\0").unwrap();
        assert_eq!(b[at - 1], file::DT_LNK);
    }

    #[test]
    fn a_link_may_lead_to_what_lx_makes() {
        let d = test_dir("links-lx");
        put(&format!("{d}/t"), b"open");
        let fd = open(&format!("{d}/t"), O_RDONLY).unwrap();
        for (n, to) in [
            ("status", "/proc/self/status".to_string()),
            ("fd", format!("/proc/self/fd/{fd}")),
            ("self", "/proc/self".to_string()),
        ] {
            link(&to, &format!("{d}/{n}")).unwrap();
        }
        assert!(get(&format!("{d}/status")).unwrap().starts_with(b"Name:"));
        assert!(
            get(&format!("{d}/self/status"))
                .unwrap()
                .starts_with(b"Name:")
        );
        assert_eq!(get(&format!("{d}/fd")).unwrap(), b"open");
        assert_eq!(stat(&format!("{d}/fd")).unwrap().size, 4);
        close(fd).unwrap();
    }

    /// The longest path of `..` on a thread with a small stack.
    #[test]
    fn many_names_and_ways_back() {
        let d = test_dir("links-back");
        mkdirat(AT_FDCWD, format!("{d}/a").as_bytes(), 0o755).unwrap();
        put(&format!("{d}/f"), b"back");
        let path = format!("{d}/{}f", "a/../".repeat((PATH_MAX - 64) / 5));
        let t = std::thread::Builder::new().stack_size(256 << 10);
        let r = t.spawn(move || get(&path)).unwrap().join().unwrap();
        assert_eq!(r.unwrap(), b"back");
    }

    #[test]
    fn shared_storage_has_no_links() {
        let d = test_dir("sdcard/links");
        assert_eq!(link("t", &format!("{d}/l")), Err(Errno::EPERM));
        assert_eq!(lstat(&format!("{d}/l")), Err(Errno::ENOENT));
        // Nor does one come there by a rename.
        let (own, there) = (test_dir("links-own") + "/l", format!("{d}/l"));
        link("t", &own).unwrap();
        assert_eq!(
            renameat2(AT_FDCWD, own.as_bytes(), AT_FDCWD, there.as_bytes(), 0),
            Err(Errno(crate::linux::errno::EXDEV))
        );
        assert_eq!(target(&own).unwrap(), "t");
        for (p, shared) in [
            (&b"/sdcard"[..], true),
            (b"/storage/emulated/0/x", true),
            (b"/storagex", false),
            (b"/data/user/0/p/sdcard", false),
        ] {
            assert_eq!(on_shared_storage(p), shared);
        }
    }

    /// Links that Windows made (an earlier version in developer mode) still
    /// lead where they led, also on the way through one of lx's.
    #[test]
    fn windows_links_are_read_and_followed() {
        let d = test_dir("links-windows");
        put(&format!("{d}/t"), b"file");
        let w = util::read(&MOUNTS)
            .resolve(&normalize(b"/", d.as_bytes()).unwrap())
            .unwrap();
        let w = std::path::PathBuf::from(String::from_utf16(&w[..w.len() - 1]).unwrap());
        let (file, dir) = (w.join("wf"), w.join("wd"));
        if std::os::windows::fs::symlink_file(w.join("t"), &file).is_err()
            || std::os::windows::fs::symlink_dir(".", &dir).is_err()
        {
            eprintln!("this user may not make Windows links");
            return;
        }
        assert_eq!(target(&format!("{d}/wf")).unwrap(), format!("{d}/t"));
        assert_eq!(lstat(&format!("{d}/wf")).unwrap().mode & S_IFMT, S_IFLNK);
        assert_eq!(get(&format!("{d}/wf")).unwrap(), b"file");
        link("wf", &format!("{d}/l")).unwrap();
        assert_eq!(get(&format!("{d}/l")).unwrap(), b"file");
        assert_eq!(get(&format!("{d}/wd/l")).unwrap(), b"file");
    }
}
