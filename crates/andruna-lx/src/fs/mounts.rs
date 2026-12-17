//! `/proc/mounts` (`/proc/self/mounts`) and `/proc/self/mountinfo`: lx's
//! mount table ([`super::mount`]) as Linux describes mounts.
//!
//! Every lx mount is a directory of a Windows volume, so it is described
//! as a bind mount of that volume: the source is the volume (`C:`, or
//! `//server/share`), the type the volume's file system
//! ([`super::statfs::fs_type`]), the device number the one `stat`
//! reports for files under it, and `mountinfo`'s root field the
//! directory's path inside the volume. Mounts on the same volume share
//! the device number, as bind mounts do on Linux. `/proc` itself is
//! listed as `proc`.
//!
//! # Deviations from Linux
//!
//! - Options are `rw` or `ro` and `nosuid,nodev` (lx has no set-user-id
//!   files or device files on disk); access time behavior is Windows' and
//!   is not stated. `ro` is a read-only volume, and for an app the trees
//!   Android mounts read-only (`/system`, `/vendor`, `/apex` and the
//!   like), which its container may not write either (ADR 0036). A write
//!   there fails with `EACCES` where Linux says `EROFS`.
//! - A mount whose Windows directory cannot be opened is left out (its
//!   volume cannot be described).
//! - Mount ids are positions in the table (the root is 20, its parent 1
//!   is not listed, as on Linux); propagation fields are empty.

use std::fmt::Write as _;

use super::*;
use crate::linux::stat::{dev_major, dev_minor};
use crate::sys::volume;

/// Escapes a field as the kernel does (`\040` for a space, and tab,
/// newline and backslash).
fn escape(out: &mut String, b: &[u8]) {
    for &c in String::from_utf8_lossy(b).as_bytes() {
        match c {
            b' ' | b'\t' | b'\n' | b'\\' => {
                let _ = write!(out, "\\{c:03o}");
            }
            c => out.push(c as char),
        }
    }
}

/// One described mount.
struct Described {
    point: Vec<u8>,
    source: Vec<u8>,
    fstype: String,
    read_only: bool,
    dev: u64,
    /// The directory inside the volume, with `/` separators.
    root: Vec<u8>,
}

/// Splits a `\\?\` path into the volume and the rest.
fn split_volume(w: &[u16]) -> (Vec<u8>, Vec<u8>) {
    let s = String::from_utf16_lossy(w);
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let (vol, rest) = if let Some(unc) = s.strip_prefix(r"UNC\") {
        let mut it = unc.splitn(3, '\\');
        let server = it.next().unwrap_or("");
        let share = it.next().unwrap_or("");
        (
            format!("//{server}/{share}"),
            it.next().unwrap_or("").to_string(),
        )
    } else {
        match s.split_once('\\') {
            Some((v, r)) => (v.to_string(), r.to_string()),
            None => (s.to_string(), String::new()),
        }
    };
    let mut root = String::from("/");
    root.push_str(&rest.trim_end_matches('\\').replace('\\', "/"));
    (vol.into_bytes(), root.into_bytes())
}

fn describe() -> Vec<Described> {
    let entries = util::read(&MOUNTS).entries();
    let mut v = Vec::new();
    for (point, windows) in entries {
        let mut nul = windows.clone();
        nul.push(0);
        let Ok(h) = os::create(
            &nul,
            FILE_READ_ATTRIBUTES.0,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
        ) else {
            continue;
        };
        let (Ok(vol), Ok(info)) = (volume::query(h.raw()), os::info(h.raw())) else {
            continue;
        };
        let (source, root) = split_volume(&windows);
        let read_only = vol.read_only || super::names::read_only_for(crate::process::uid(), &point);
        v.push(Described {
            point,
            source,
            fstype: super::statfs::fs_type(&vol.fs_name).0,
            read_only,
            dev: info.volume,
            root,
        });
    }
    v
}

fn options(read_only: bool) -> &'static str {
    if read_only {
        "ro,nosuid,nodev"
    } else {
        "rw,nosuid,nodev"
    }
}

const PROC_OPTIONS: &str = "rw,nosuid,nodev,noexec,relatime";

/// `/proc/self/mounts`: one `fstab`-style line per mount.
pub fn proc_mounts() -> Vec<u8> {
    let mut s = String::new();
    for d in describe() {
        escape(&mut s, &d.source);
        s.push(' ');
        escape(&mut s, &d.point);
        let _ = writeln!(s, " {} {} 0 0", d.fstype, options(d.read_only));
    }
    let _ = writeln!(s, "proc /proc proc {PROC_OPTIONS} 0 0");
    s.into_bytes()
}

/// `/proc/self/mountinfo`.
pub fn proc_mountinfo() -> Vec<u8> {
    let ds = describe();
    let mut s = String::new();
    let id = |i: usize| 20 + i;
    // The parent of a mount: the mount whose point is the longest proper
    // prefix of it (entries come parents first).
    let parent = |i: usize| -> usize {
        let p = &ds[i].point;
        (0..i)
            .rev()
            .find(|&j| {
                let q = &ds[j].point;
                q.as_slice() == b"/" || (p.starts_with(q) && p.get(q.len()) == Some(&b'/'))
            })
            .map_or(1, id)
    };
    for (i, d) in ds.iter().enumerate() {
        let _ = write!(
            s,
            "{} {} {}:{} ",
            id(i),
            parent(i),
            dev_major(d.dev),
            dev_minor(d.dev)
        );
        escape(&mut s, &d.root);
        s.push(' ');
        escape(&mut s, &d.point);
        let _ = write!(s, " {} - {} ", options(d.read_only), d.fstype);
        escape(&mut s, &d.source);
        let _ = writeln!(s, " {}", if d.read_only { "ro" } else { "rw" });
    }
    let pdev = proc::stat_dev();
    let proc_parent = if ds.is_empty() { 1 } else { id(0) };
    let _ = writeln!(
        s,
        "{} {} {}:{} / /proc {PROC_OPTIONS} - proc proc rw",
        id(ds.len()),
        proc_parent,
        dev_major(pdev),
        dev_minor(pdev)
    );
    s.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_and_escapes() {
        let w: Vec<u16> = r"\\?\C:\Users\a b\data".encode_utf16().collect();
        let (v, r) = split_volume(&w);
        assert_eq!(
            (v.as_slice(), r.as_slice()),
            (&b"C:"[..], &b"/Users/a b/data"[..])
        );
        let w: Vec<u16> = r"\\?\UNC\srv\share\x".encode_utf16().collect();
        let (v, r) = split_volume(&w);
        assert_eq!(
            (v.as_slice(), r.as_slice()),
            (&b"//srv/share"[..], &b"/x"[..])
        );
        let w: Vec<u16> = r"\\?\C:\".encode_utf16().collect();
        assert_eq!(split_volume(&w).1, b"/");
        let mut s = String::new();
        escape(&mut s, b"/a b\\c");
        assert_eq!(s, r"/a\040b\134c");
    }

    #[test]
    fn root_is_listed_with_the_stat_device() {
        let d = super::super::tests::test_dir("mounts");
        let m = String::from_utf8(proc_mounts()).unwrap();
        let root = m
            .lines()
            .find(|l| l.split(' ').nth(1) == Some("/"))
            .unwrap_or_else(|| panic!("{m}"));
        let f: Vec<&str> = root.split(' ').collect();
        assert_eq!(f.len(), 6);
        assert!(f[3].starts_with("rw,") || f[3].starts_with("ro,"));
        assert!(
            m.lines()
                .any(|l| l == format!("proc /proc proc {PROC_OPTIONS} 0 0"))
        );
        // mountinfo's device of / is what stat reports there.
        let st = fstatat(AT_FDCWD, d.as_bytes(), 0).unwrap();
        let mi = String::from_utf8(proc_mountinfo()).unwrap();
        let line = mi
            .lines()
            .find(|l| l.split(' ').nth(4) == Some("/"))
            .unwrap();
        let f: Vec<&str> = line.split(' ').collect();
        assert_eq!(f[0], "20");
        assert_eq!(f[2], format!("{}:{}", dev_major(st.dev), dev_minor(st.dev)));
        assert_eq!(f[6], "-");
        assert!(
            mi.lines()
                .any(|l| l.contains(" / /proc ") && l.contains(" - proc proc rw"))
        );
        // Through the file system, as getmntent reads it.
        let fd = openat(AT_FDCWD, b"/proc/mounts", O_RDONLY, 0).unwrap();
        let mut b = vec![0u8; 65536];
        let n = read(fd, UserBuf::from_mut(&mut b)).unwrap();
        assert!(n > 0 && b[..n].ends_with(b"0 0\n"));
        close(fd).unwrap();
        let fd = openat(AT_FDCWD, b"/proc/self/mountinfo", O_RDONLY, 0).unwrap();
        close(fd).unwrap();
    }

    /// An app's process sees `/system` read-only, as on Android, in
    /// `/proc/mounts`, `mountinfo` and `statfs`; its data stays writable.
    /// The ids are the process's, so the test runs alone.
    #[test]
    fn system_is_read_only_for_an_app() {
        const CHILD: &str = "ANDRUNA_LX_TEST_RO_SYSTEM";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "fs::mounts::tests::system_is_read_only_for_an_app",
                    "--exact",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        let d = super::super::tests::test_dir("ro-system");
        let system =
            std::env::temp_dir().join(format!("andruna-lx-test-system-{}", std::process::id()));
        std::fs::create_dir_all(system.join("bin")).unwrap();
        super::super::mount::mount("/system", &system).unwrap();
        let options = |text: &str, point: &str| -> String {
            text.lines()
                .find(|l| l.split(' ').nth(1) == Some(point))
                .unwrap_or_else(|| panic!("{point}: {text}"))
                .split(' ')
                .nth(3)
                .unwrap()
                .to_string()
        };
        // Not an app: what the volume allows.
        let m = String::from_utf8(proc_mounts()).unwrap();
        assert!(options(&m, "/system").starts_with("rw,"), "{m}");
        crate::process::set_ids(10_123, 10_123);
        let m = String::from_utf8(proc_mounts()).unwrap();
        assert_eq!(options(&m, "/system"), "ro,nosuid,nodev", "{m}");
        assert_eq!(options(&m, "/"), "rw,nosuid,nodev", "{m}");
        let mi = String::from_utf8(proc_mountinfo()).unwrap();
        let line = mi
            .lines()
            .find(|l| l.split(' ').nth(4) == Some("/system"))
            .unwrap_or_else(|| panic!("{mi}"));
        assert!(
            line.contains(" ro,nosuid,nodev - ") && line.ends_with(" ro"),
            "{line}"
        );
        use crate::linux::stat::ST_RDONLY;
        let ro = |p: &[u8]| super::super::statfs(p).unwrap().f_flags & ST_RDONLY != 0;
        assert!(ro(b"/system"));
        assert!(ro(b"/system/bin"));
        assert!(!ro(d.as_bytes()));
        let fd = openat(AT_FDCWD, b"/system/bin", O_RDONLY | O_DIRECTORY, 0).unwrap();
        assert_ne!(super::super::fstatfs(fd).unwrap().f_flags & ST_RDONLY, 0);
        close(fd).unwrap();
    }
}
