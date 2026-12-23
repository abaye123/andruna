//! The mount table: which Windows directory holds each part of the Linux
//! file tree.
//!
//! A mount maps a normalized Linux directory (`/`, `/data/user/0/pkg`, ...)
//! to an absolute Windows directory. A path is resolved through the mount
//! with the longest matching prefix; the remaining components are escaped
//! ([`super::path::encode_component`]) and appended. Windows paths are
//! produced in the `\\?\` form, so they are not limited to `MAX_PATH` and
//! Windows does not reinterpret them.
//!
//! This round sets up one root mapping; the full Android layout
//! (`/system`, `/data`, `/storage`, ...) is configured by the host process
//! when it exists.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::RwLock;

use super::path::{LinuxPath, encode_component, normalize};
use crate::errno::{Errno, SysResult};
use crate::util;

#[derive(Clone, Debug)]
struct Mount {
    /// Normalized Linux components of the mount point.
    linux: Vec<Vec<u8>>,
    /// Absolute Windows directory in `\\?\` form, without a trailing
    /// separator (except a drive root, `\\?\C:\`).
    windows: Vec<u16>,
    /// More directories of a search mount ([`mount_search`]), in the same
    /// form: a name directly below the mount point is taken from the first
    /// of `windows` and these that has it.
    more: Vec<Vec<u16>>,
}

/// A set of mounts.
#[derive(Clone, Debug, Default)]
pub struct MountTable {
    mounts: Vec<Mount>,
}

/// The process's mount table.
pub static MOUNTS: RwLock<MountTable> = RwLock::new(MountTable::new());

/// Adds or replaces a mount in the process's table.
pub fn mount(linux_dir: &str, windows_dir: &Path) -> SysResult<()> {
    util::write(&MOUNTS).add(linux_dir, windows_dir)
}

/// Adds or replaces a search mount in the process's table: the Linux
/// directory shows, by name, the entries of several Windows directories,
/// the first that has a name winning, as a library search path finds a
/// library. `/system/lib64` is one: the system's libraries are in the
/// directories the linker searches, and apps look for them there by path
/// (ADR 0219).
pub fn mount_search(linux_dir: &str, windows_dirs: &[&Path]) -> SysResult<()> {
    util::write(&MOUNTS).add_search(linux_dir, windows_dirs)
}

/// The Linux path of normalized components (`/` for none).
fn join(components: &[Vec<u8>]) -> Vec<u8> {
    let mut p = Vec::new();
    for c in components {
        p.push(b'/');
        p.extend_from_slice(c);
    }
    if p.is_empty() {
        p.push(b'/');
    }
    p
}

/// Whether the mount point `m` holds `path`. Names on shared storage have
/// no case on Android (`/sdcard/download` is `/sdcard/Download`): below its
/// roots, mount points are found without it too.
fn holds(m: &[Vec<u8>], path: &[Vec<u8>]) -> bool {
    path.len() >= m.len()
        && match m.first() {
            Some(root) if root == b"sdcard" || root == b"storage" => {
                path[0] == *root && m.iter().zip(path).all(|(a, b)| a.eq_ignore_ascii_case(b))
            }
            _ => path.starts_with(m),
        }
}

/// Converts an absolute Windows path to the `\\?\` form with backslashes.
fn verbatim(windows_dir: &Path) -> SysResult<Vec<u16>> {
    let s: Vec<u16> = windows_dir
        .as_os_str()
        .encode_wide()
        .map(|c| {
            if c == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                c
            }
        })
        .collect();
    let text = String::from_utf16_lossy(&s);
    let mut out: Vec<u16> = if text.starts_with(r"\\?\") {
        s
    } else if let Some(unc) = text.strip_prefix(r"\\") {
        r"\\?\UNC\"
            .encode_utf16()
            .chain(unc.encode_utf16())
            .collect()
    } else if text.len() >= 3 && text.as_bytes()[1] == b':' && text.as_bytes()[2] == b'\\' {
        r"\\?\".encode_utf16().chain(s).collect()
    } else {
        // Relative or drive-relative paths are not allowed.
        return Err(Errno::EINVAL);
    };
    // Remove `.` and `..` (the `\\?\` form is taken literally) and repeated
    // separators.
    let prefix_len = 4;
    let rest = String::from_utf16_lossy(&out[prefix_len..]);
    let mut parts: Vec<&str> = Vec::new();
    for p in rest.split('\\') {
        match p {
            "" | "." => {}
            ".." => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            p => parts.push(p),
        }
    }
    let mut joined = parts.join("\\");
    if parts.len() == 1 && joined.ends_with(':') {
        joined.push('\\');
    }
    out.truncate(prefix_len);
    out.extend(joined.encode_utf16());
    Ok(out)
}

impl MountTable {
    pub const fn new() -> Self {
        Self { mounts: Vec::new() }
    }

    /// Maps the Linux directory `linux_dir` (absolute) to the absolute
    /// Windows directory `windows_dir`. Replaces an existing mount at the
    /// same Linux directory.
    pub fn add(&mut self, linux_dir: &str, windows_dir: &Path) -> SysResult<()> {
        if !linux_dir.starts_with('/') {
            return Err(Errno::EINVAL);
        }
        self.add_search(linux_dir, &[windows_dir])
    }

    /// [`MountTable::add`] for a search mount ([`mount_search`]):
    /// `windows_dirs` in the order they are searched; at least one.
    pub fn add_search(&mut self, linux_dir: &str, windows_dirs: &[&Path]) -> SysResult<()> {
        if !linux_dir.starts_with('/') {
            return Err(Errno::EINVAL);
        }
        let linux = normalize(b"/", linux_dir.as_bytes())?.components;
        let (first, rest) = windows_dirs.split_first().ok_or(Errno::EINVAL)?;
        let windows = verbatim(first)?;
        let more = rest
            .iter()
            .map(|d| verbatim(d))
            .collect::<SysResult<Vec<_>>>()?;
        self.mounts.retain(|m| m.linux != linux);
        self.mounts.push(Mount {
            linux,
            windows,
            more,
        });
        // Longest prefix first.
        self.mounts
            .sort_by_key(|m| core::cmp::Reverse(m.linux.len()));
        Ok(())
    }

    /// The Linux path of a Windows path in `\\?\` form (not
    /// NUL-terminated), through the mount whose Windows directory is its
    /// longest prefix; `None` when no mount holds it.
    pub fn unresolve(&self, windows: &[u16]) -> Option<Vec<u8>> {
        // Windows compares names without case (ASCII is enough for the
        // prefixes lx creates).
        let fold = |c: u16| {
            if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) {
                c + 32
            } else {
                c
            }
        };
        let sep = u16::from(b'\\');
        let m = self
            .mounts
            .iter()
            // A search mount's files have their own places, by which they
            // are named (ADR 0219).
            .filter(|m| m.more.is_empty())
            .filter(|m| {
                let mw = &m.windows;
                windows.len() >= mw.len()
                    && windows.iter().zip(mw).all(|(a, b)| fold(*a) == fold(*b))
                    && (windows.len() == mw.len()
                        || mw.last() == Some(&sep)
                        || windows[mw.len()] == sep)
            })
            .max_by_key(|m| m.windows.len())?;
        let mut out = Vec::new();
        for c in &m.linux {
            out.push(b'/');
            out.extend_from_slice(c);
        }
        let rest = &windows[m.windows.len()..];
        for c in rest
            .split(|&c| c == u16::from(b'\\'))
            .filter(|c| !c.is_empty())
        {
            out.push(b'/');
            out.extend(super::path::decode_component(c));
        }
        if out.is_empty() {
            out.push(b'/');
        }
        Some(out)
    }

    /// The mounts, parents before children: (Linux mount point, Windows
    /// directory in `\\?\` form, not NUL-terminated).
    pub fn entries(&self) -> Vec<(Vec<u8>, Vec<u16>)> {
        let mut v: Vec<&Mount> = self.mounts.iter().collect();
        v.sort_by(|a, b| {
            a.linux
                .len()
                .cmp(&b.linux.len())
                .then(a.linux.cmp(&b.linux))
        });
        v.into_iter()
            .map(|m| {
                let mut p = Vec::new();
                for c in &m.linux {
                    p.push(b'/');
                    p.extend_from_slice(c);
                }
                if p.is_empty() {
                    p.push(b'/');
                }
                (p, m.windows.clone())
            })
            .collect()
    }

    /// Every mount with all its Windows directories (the search order of a
    /// search mount), parents before children, for handing the table to a
    /// child process (ADR 0225).
    pub fn all(&self) -> Vec<(Vec<u8>, Vec<Vec<u16>>)> {
        let mut v: Vec<&Mount> = self.mounts.iter().collect();
        v.sort_by(|a, b| {
            a.linux
                .len()
                .cmp(&b.linux.len())
                .then(a.linux.cmp(&b.linux))
        });
        v.into_iter()
            .map(|m| {
                let dirs = std::iter::once(m.windows.clone())
                    .chain(m.more.iter().cloned())
                    .collect();
                (join(&m.linux), dirs)
            })
            .collect()
    }

    /// The Linux mount point whose mount holds `path`; `None` when no
    /// mount covers it.
    pub fn mount_point_of(&self, path: &LinuxPath) -> Option<Vec<u8>> {
        self.mounts
            .iter()
            .find(|m| holds(&m.linux, &path.components))
            .map(|m| join(&m.linux))
    }

    /// The Windows path of `path`, NUL-terminated. `ENOENT` when no mount
    /// covers it.
    pub fn resolve(&self, path: &LinuxPath) -> SysResult<Vec<u16>> {
        let m = self
            .mounts
            .iter()
            .find(|m| holds(&m.linux, &path.components))
            .ok_or(Errno::ENOENT)?;
        let rest = &path.components[m.linux.len()..];
        let mut out = match rest.first() {
            Some(name) if !m.more.is_empty() => {
                let has = |dir: &Vec<u16>| {
                    let mut p = dir.clone();
                    if p.last() != Some(&u16::from(b'\\')) {
                        p.push(u16::from(b'\\'));
                    }
                    p.extend(encode_component(name));
                    p.push(0);
                    crate::sys::file::attributes(&p).is_some()
                };
                // The first directory that has the name; else the first,
                // where a new name would go.
                std::iter::once(&m.windows)
                    .chain(m.more.iter())
                    .find(|d| has(d))
                    .unwrap_or(&m.windows)
                    .clone()
            }
            _ => m.windows.clone(),
        };
        for c in rest {
            if out.last() != Some(&u16::from(b'\\')) {
                out.push(u16::from(b'\\'));
            }
            out.extend(encode_component(c));
        }
        out.push(0);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(t: &MountTable, p: &str) -> SysResult<String> {
        let lp = normalize(b"/", p.as_bytes())?;
        let w = t.resolve(&lp)?;
        Ok(String::from_utf16(&w[..w.len() - 1]).unwrap())
    }

    #[test]
    fn mounts_on_shared_storage_have_no_case() {
        let mut t = MountTable::new();
        t.add("/", Path::new(r"C:\d")).unwrap();
        t.add("/sdcard/Download", Path::new(r"C:\u\App")).unwrap();
        t.add("/system/lib64", Path::new(r"C:\s")).unwrap();
        for p in [
            "/sdcard/Download/A",
            "/sdcard/download/A",
            "/sdcard/DOWNLOAD/A",
        ] {
            assert_eq!(resolve(&t, p).unwrap(), r"\\?\C:\u\App\A", "{p}");
        }
        for (p, w) in [
            ("/sdcard/Downloads/A", r"\\?\C:\d\sdcard\Downloads\A"),
            ("/system/LIB64/a", r"\\?\C:\d\system\LIB64\a"),
        ] {
            assert_eq!(resolve(&t, p).unwrap(), w);
        }
    }

    #[test]
    fn root_mount() {
        let mut t = MountTable::new();
        assert_eq!(resolve(&t, "/a"), Err(Errno::ENOENT));
        t.add("/", Path::new(r"C:\andruna\root\")).unwrap();
        assert_eq!(resolve(&t, "/").unwrap(), r"\\?\C:\andruna\root");
        assert_eq!(
            resolve(&t, "/data/a:b").unwrap(),
            "\\\\?\\C:\\andruna\\root\\data\\a\u{f03a}b"
        );
    }

    #[test]
    fn longest_prefix_wins() {
        let mut t = MountTable::new();
        t.add("/", Path::new(r"C:\r")).unwrap();
        t.add("/data/user", Path::new("D:/u/./x/../y")).unwrap();
        assert_eq!(resolve(&t, "/data/user/0").unwrap(), r"\\?\D:\u\y\0");
        assert_eq!(
            resolve(&t, "/data/username").unwrap(),
            r"\\?\C:\r\data\username"
        );
        assert_eq!(resolve(&t, "/data").unwrap(), r"\\?\C:\r\data");
        // Replacing a mount.
        t.add("/data/user/", Path::new(r"E:\z")).unwrap();
        assert_eq!(resolve(&t, "/data/user/1").unwrap(), r"\\?\E:\z\1");
    }

    #[test]
    fn windows_forms() {
        let mut t = MountTable::new();
        t.add("/", Path::new(r"C:\")).unwrap();
        assert_eq!(resolve(&t, "/").unwrap(), r"\\?\C:\");
        assert_eq!(resolve(&t, "/x").unwrap(), r"\\?\C:\x");
        t.add("/", Path::new(r"\\server\share\dir")).unwrap();
        assert_eq!(resolve(&t, "/x").unwrap(), r"\\?\UNC\server\share\dir\x");
        t.add("/", Path::new(r"\\?\C:\v")).unwrap();
        assert_eq!(resolve(&t, "/x").unwrap(), r"\\?\C:\v\x");
        assert_eq!(t.add("/", Path::new("relative")), Err(Errno::EINVAL));
        assert_eq!(t.add("/", Path::new("C:rel")), Err(Errno::EINVAL));
        assert_eq!(t.add("rel", Path::new(r"C:\x")), Err(Errno::EINVAL));
    }

    /// A search mount (`/system/lib64`, ADR 0219): a name below it is the
    /// first directory's that has it, as the linker's search finds it; a
    /// name none has resolves into the first. Paths of its files are not
    /// named through it.
    #[test]
    fn a_search_mount_takes_each_name_from_the_first_directory_that_has_it() {
        let base = std::env::temp_dir().join(format!("andruna-lx-search-{}", std::process::id()));
        let (a, b) = (base.join("system"), base.join("art"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.join("sub")).unwrap();
        std::fs::write(a.join("libc.so"), b"a").unwrap();
        std::fs::write(b.join("libc.so"), b"b").unwrap();
        std::fs::write(b.join("libz.so"), b"b").unwrap();
        let w = |p: &Path| {
            verbatim(p)
                .map(|v| String::from_utf16(&v).unwrap())
                .unwrap()
        };
        let mut t = MountTable::new();
        t.add("/", Path::new(r"C:\r")).unwrap();
        t.add_search("/system/lib64", &[a.as_path(), b.as_path()])
            .unwrap();
        t.add("/system/lib64/andruna", Path::new(r"C:\g")).unwrap();
        assert_eq!(
            resolve(&t, "/system/lib64/libc.so").unwrap(),
            format!(r"{}\libc.so", w(&a))
        );
        assert_eq!(
            resolve(&t, "/system/lib64/libz.so").unwrap(),
            format!(r"{}\libz.so", w(&b))
        );
        assert_eq!(
            resolve(&t, "/system/lib64/sub/x").unwrap(),
            format!(r"{}\sub\x", w(&b))
        );
        assert_eq!(
            resolve(&t, "/system/lib64/libnone.so").unwrap(),
            format!(r"{}\libnone.so", w(&a))
        );
        assert_eq!(resolve(&t, "/system/lib64").unwrap(), w(&a));
        // A mount below it stays its own.
        assert_eq!(
            resolve(&t, "/system/lib64/andruna/libEGL.so").unwrap(),
            r"\\?\C:\g\libEGL.so"
        );
        // The files keep the names of their own places.
        assert_eq!(t.unresolve(&verbatim(&a.join("libc.so")).unwrap()), None);
        assert_eq!(t.add_search("/x", &[]), Err(Errno::EINVAL));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn all_and_mount_point_of() {
        let mut t = MountTable::new();
        t.add("/", Path::new(r"C:\r")).unwrap();
        t.add_search("/system/lib64", &[Path::new(r"C:\a"), Path::new(r"C:\b")])
            .unwrap();
        let all = t.all();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].0, b"/");
        assert_eq!(all[1].0, b"/system/lib64");
        assert_eq!(all[1].1.len(), 2);
        assert_eq!(String::from_utf16(&all[1].1[1]).unwrap(), r"\\?\C:\b");
        let lp = |p: &str| normalize(b"/", p.as_bytes()).unwrap();
        assert_eq!(
            t.mount_point_of(&lp("/system/lib64/libc.so")).unwrap(),
            b"/system/lib64"
        );
        assert_eq!(t.mount_point_of(&lp("/data/x")).unwrap(), b"/");
        assert_eq!(MountTable::new().mount_point_of(&lp("/x")), None);
        // A copy rebuilt from `all` resolves the same way.
        let mut copy = MountTable::new();
        for (l, dirs) in &all {
            let paths: Vec<std::path::PathBuf> = dirs
                .iter()
                .map(|d| std::path::PathBuf::from(String::from_utf16(d).unwrap()))
                .collect();
            let refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
            copy.add_search(std::str::from_utf8(l).unwrap(), &refs)
                .unwrap();
        }
        assert_eq!(
            resolve(&copy, "/data/x").unwrap(),
            resolve(&t, "/data/x").unwrap()
        );
    }
}
