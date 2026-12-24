//! `statfs` and `fstatfs` (bionic's `statvfs` and `fstatvfs` call them).
//!
//! A file on a mounted Windows directory reports its volume: the cluster
//! size as block size, the volume's total, free and (for this process,
//! with quotas) available clusters, the file system's type, and `f_fsid`
//! from the volume serial number that `stat` reports as `st_dev`. lx's
//! own trees report Linux's pseudo file systems: `proc` for `/proc`,
//! `devtmpfs` for lx's devices, `pipefs`, `sockfs` and `anon_inodefs`
//! for pipes, sockets and the other descriptor objects.
//!
//! # Deviations from Linux
//!
//! - `f_files` and `f_ffree` are 0: NTFS and ReFS have no fixed number of
//!   files, which Linux reports as 0 too for such file systems.
//! - `f_type` of NTFS, FAT and exFAT volumes is Linux's magic number for
//!   them; other Windows file systems (ReFS, network redirectors) get the
//!   first four bytes of their Windows name, which no Linux file system
//!   uses.
//! - `f_flags` are `ST_NOSUID | ST_NODEV` (lx has neither set-user-id
//!   files nor device files on disk), plus `ST_RDONLY` for a read-only
//!   volume and, for an app, on the trees Android mounts read-only
//!   (`/system`, `/vendor`, `/apex` and the like); the same options
//!   appear in `/proc/mounts`.

use super::*;
use crate::linux::stat::*;
use crate::sys::volume;
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;

/// The Linux name and magic number of a Windows file system.
pub fn fs_type(windows_name: &str) -> (String, i64) {
    match windows_name.to_ascii_uppercase().as_str() {
        "NTFS" => ("ntfs".into(), NTFS_SB_MAGIC),
        "FAT" | "FAT32" => ("vfat".into(), MSDOS_SUPER_MAGIC),
        "EXFAT" => ("exfat".into(), EXFAT_SUPER_MAGIC),
        other => {
            let mut b = [0u8; 4];
            for (d, s) in b.iter_mut().zip(windows_name.bytes()) {
                *d = s;
            }
            (other.to_ascii_lowercase(), i64::from(u32::from_le_bytes(b)))
        }
    }
}

/// The mount flags lx reports for a disk volume.
pub fn disk_flags(read_only: bool) -> i64 {
    ST_NOSUID | ST_NODEV | if read_only { ST_RDONLY } else { 0 }
}

/// `statfs` of an open Windows file or directory handle, opened by the
/// Linux path `path` when that is known.
fn of_handle(h: windows::Win32::Foundation::HANDLE, path: Option<&[u8]>) -> SysResult<Statfs> {
    let v = volume::query(h)?;
    let dev = os::info(h)?.volume;
    let (_, magic) = fs_type(&v.fs_name);
    let unit = v.unit.max(512);
    Ok(Statfs {
        f_type: magic,
        f_bsize: unit as i64,
        f_blocks: v.total_units,
        f_bfree: v.free_units,
        f_bavail: v.avail_units,
        f_files: 0,
        f_ffree: 0,
        f_fsid: [dev as u32 as i32, (dev >> 32) as u32 as i32],
        f_namelen: i64::from(if v.max_name == 0 { 255 } else { v.max_name }),
        f_frsize: unit as i64,
        f_flags: ST_VALID
            | disk_flags(
                v.read_only
                    || path.is_some_and(|p| super::names::read_only_for(crate::process::uid(), p)),
            ),
        f_spare: [0; 4],
    })
}

/// A pseudo file system of lx's own.
fn pseudo(magic: i64, flags: i64) -> Statfs {
    Statfs {
        f_type: magic,
        f_bsize: 4096,
        f_namelen: 255,
        f_frsize: 4096,
        f_flags: ST_VALID | flags,
        ..Statfs::default()
    }
}

/// The mount flags of `/proc`.
pub const PROC_FLAGS: i64 = ST_NOSUID | ST_NODEV | ST_NOEXEC | ST_RELATIME;

/// `/proc` as `proc`; lx's devices (and the property area) as `devtmpfs`.
fn of_proc(linux: &LinuxPath) -> Statfs {
    if linux.components.first().is_some_and(|c| c == b"proc") {
        pseudo(PROC_SUPER_MAGIC, PROC_FLAGS)
    } else {
        pseudo(DEVTMPFS_MAGIC, ST_NOSUID)
    }
}

/// `statfs`.
pub fn statfs(path: &[u8]) -> SysResult<Statfs> {
    super::links::following(AT_FDCWD, path, true, |_, p| statfs_of(p))
}

fn statfs_of(path: &[u8]) -> SysResult<Statfs> {
    if let Some((linux, _)) = proc_lookup(AT_FDCWD, path, false)? {
        if !proc::is_proc(&linux) {
            return statfs(&linux.to_bytes());
        }
        return Ok(of_proc(&linux));
    }
    if let Ok(linux) = linux_at(AT_FDCWD, path)
        && dev::registered_stat(&linux).is_some()
    {
        return Ok(pseudo(DEVTMPFS_MAGIC, ST_NOSUID));
    }
    let r = resolve_at(AT_FDCWD, path)?;
    let (h, info) = open_handle(
        &r,
        FILE_READ_ATTRIBUTES.0,
        OPEN_EXISTING,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        false,
    )?;
    if r.linux.trailing_slash && !info.directory {
        return Err(Errno::ENOTDIR);
    }
    of_handle(h.raw(), Some(&r.linux.to_bytes()))
}

/// `fstatfs`.
pub fn fstatfs(fd: i32) -> SysResult<Statfs> {
    let f = FDS.get(fd)?;
    if let Some(r) = f.downcast::<RegularFile>() {
        return of_handle(r.raw_handle(), crate::fd::FileOps::path(r).as_deref());
    }
    if let Some(d) = f.downcast::<Directory>() {
        return of_handle(d.raw_handle(), crate::fd::FileOps::path(d).as_deref());
    }
    if f.downcast::<proc::ProcDir>().is_some() {
        return Ok(pseudo(PROC_SUPER_MAGIC, PROC_FLAGS));
    }
    let st = f.stat()?;
    if f.downcast::<proc::ProcFile>().is_some() && st.dev == proc::stat_dev() {
        return Ok(pseudo(PROC_SUPER_MAGIC, PROC_FLAGS));
    }
    Ok(match st.mode & S_IFMT {
        S_IFIFO => pseudo(PIPEFS_MAGIC, 0),
        S_IFSOCK => pseudo(SOCKFS_MAGIC, 0),
        S_IFCHR | S_IFBLK => pseudo(DEVTMPFS_MAGIC, ST_NOSUID),
        _ => pseudo(ANON_INODE_FS_MAGIC, 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_proc_and_objects() {
        let d = super::super::tests::test_dir("statfs");
        let s = statfs(d.as_bytes()).unwrap();
        assert!(s.f_bsize >= 512 && s.f_bsize == s.f_frsize);
        assert!(s.f_blocks > 0);
        assert!(s.f_bfree <= s.f_blocks && s.f_bavail <= s.f_bfree);
        assert_eq!(s.f_flags & ST_VALID, ST_VALID);
        assert_eq!(s.f_namelen, 255);
        // f_fsid is st_dev.
        let st = fstatat(AT_FDCWD, d.as_bytes(), 0).unwrap();
        assert_eq!(s.f_fsid[0] as u32, st.dev as u32);
        let fd = openat(AT_FDCWD, d.as_bytes(), O_RDONLY | O_DIRECTORY, 0).unwrap();
        let fs = fstatfs(fd).unwrap();
        assert_eq!(
            (fs.f_type, fs.f_blocks, fs.f_fsid),
            (s.f_type, s.f_blocks, s.f_fsid)
        );
        close(fd).unwrap();
        assert_eq!(statfs(b"/proc/version").unwrap().f_type, PROC_SUPER_MAGIC);
        assert_eq!(statfs(b"/proc").unwrap().f_type, PROC_SUPER_MAGIC);
        assert_eq!(statfs(b"/dev/null").unwrap().f_type, DEVTMPFS_MAGIC);
        let missing = format!("{d}/missing");
        assert_eq!(statfs(missing.as_bytes()), Err(Errno::ENOENT));
        let [r, w] = crate::pipe::pipe2(0).unwrap();
        assert_eq!(fstatfs(r).unwrap().f_type, PIPEFS_MAGIC);
        close(r).unwrap();
        close(w).unwrap();
        let p = openat(AT_FDCWD, b"/proc/self/status", O_RDONLY, 0).unwrap();
        assert_eq!(fstatfs(p).unwrap().f_type, PROC_SUPER_MAGIC);
        close(p).unwrap();
        assert_eq!(fstatfs(9999), Err(Errno::EBADF));
        assert_eq!(fs_type("NTFS"), ("ntfs".into(), NTFS_SB_MAGIC));
        assert_eq!(fs_type("ReFS").1, 0x5346_6552);
    }
}
