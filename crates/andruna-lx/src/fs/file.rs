//! File objects backed by Windows file handles: regular files and
//! directories.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::errno::{Errno, SysResult};
use crate::fd::{FileOps, OpenFile};
use crate::linux::fcntl::*;
use crate::linux::stat::*;
use crate::linux::time::Timespec;
use crate::process;
use crate::sys::OwnedHandle;
use crate::sys::file::{self as os, REPARSE_TAG_LX_SYMLINK, REPARSE_TAG_SYMLINK, WriteAt};

use crate::sys::time::UNIX_EPOCH_AS_FILETIME;
use crate::util::{UserBuf, lock};

/// `FILE_ATTRIBUTE_READONLY`.
const ATTR_READONLY: u32 = 0x1;

/// A regular file. The offset is kept by lx, so positional I/O never moves
/// it (Windows moves a synchronous handle's position on every transfer).
///
/// Once a child process has a handle to it ([`RegularFile::share`]), the
/// offset is in the Windows file object, which is the one thing both
/// processes have: on Linux they share the description, so what one reads
/// or writes moves the other. Windows serializes their reads and writes;
/// only a positional transfer or `O_APPEND` at the same moment as one of the
/// other process can misplace the offset.
#[derive(Debug)]
pub struct RegularFile {
    handle: OwnedHandle,
    pos: Mutex<u64>,
    /// The offset is the file object's.
    shared: AtomicBool,
    /// The Linux path it was opened by (empty if unknown).
    path: Vec<u8>,
    /// Handles with execute access for executable mappings, opened again
    /// from `handle` on first use: (with write access, handle).
    exec: Mutex<Vec<(bool, OwnedHandle)>>,
    /// Opening the file for read and execute failed once (its ACL does not
    /// allow it): later read-only executable sections fail at once.
    exec_denied: AtomicBool,
}

impl RegularFile {
    pub fn new(handle: OwnedHandle) -> Self {
        Self::with_path(handle, Vec::new())
    }

    /// The Windows handle, for calls that act on the file itself.
    pub fn raw_handle(&self) -> windows::Win32::Foundation::HANDLE {
        self.handle.raw()
    }

    pub fn with_path(handle: OwnedHandle, path: Vec<u8>) -> Self {
        Self {
            handle,
            pos: Mutex::new(0),
            shared: AtomicBool::new(false),
            path,
            exec: Mutex::new(Vec::new()),
            exec_denied: AtomicBool::new(false),
        }
    }

    /// The offset is shared with another process from now on: the one that
    /// gets a duplicate of the handle, or that it comes from.
    pub(crate) fn share(&self) -> SysResult<()> {
        let pos = lock(&self.pos);
        if !self.shared.load(Ordering::Relaxed) {
            os::set_position(self.handle.raw(), *pos)?;
            self.shared.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// As [`RegularFile::share`], for the process that got the handle: the
    /// file object has the offset already.
    pub(crate) fn join(&self) {
        let _pos = lock(&self.pos);
        self.shared.store(true, Ordering::Relaxed);
    }

    /// The offset, held until the transfer that moves it is done.
    fn offset(&self) -> SysResult<MutexGuard<'_, u64>> {
        let mut pos = lock(&self.pos);
        if self.shared.load(Ordering::Relaxed) {
            *pos = os::position(self.handle.raw())?;
        }
        Ok(pos)
    }

    /// Sets the offset, for the other process as well.
    fn set_offset(&self, pos: &mut u64, new: u64) -> SysResult<()> {
        if self.shared.load(Ordering::Relaxed) {
            os::set_position(self.handle.raw(), new)?;
        }
        *pos = new;
        Ok(())
    }

    /// Runs a transfer at an offset of its own, which leaves the offset of
    /// the description where it is.
    fn aside<T>(&self, f: impl FnOnce() -> SysResult<T>) -> SysResult<T> {
        if !self.shared.load(Ordering::Relaxed) {
            return f();
        }
        let pos = self.offset()?;
        let r = f();
        os::set_position(self.handle.raw(), *pos)?;
        r
    }

    /// Takes ownership of the Windows file handle `h` (for example one
    /// another process passed in, as binder does with file descriptors).
    ///
    /// # Safety
    ///
    /// `h` must be a valid file handle that nothing else closes.
    pub unsafe fn from_raw_handle(h: windows::Win32::Foundation::HANDLE) -> Self {
        Self::new(OwnedHandle::from_raw(h))
    }

    /// A section of the file for a mapping ([`crate::mem`]): shared
    /// (`writable` when the description is open for writing) or
    /// copy-on-write, executable when `exec`. An executable section needs a
    /// handle with execute access, which is opened once per description.
    pub fn section(&self, shared: bool, writable: bool, exec: bool) -> SysResult<OwnedHandle> {
        use windows::Win32::Foundation::{GENERIC_EXECUTE, GENERIC_READ, GENERIC_WRITE};
        use windows::Win32::System::Memory::{
            PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_READONLY,
            PAGE_READWRITE, PAGE_WRITECOPY,
        };
        let protect = match (shared, writable, exec) {
            (false, _, false) => PAGE_WRITECOPY,
            (false, _, true) => PAGE_EXECUTE_WRITECOPY,
            (true, false, false) => PAGE_READONLY,
            (true, false, true) => PAGE_EXECUTE_READ,
            (true, true, false) => PAGE_READWRITE,
            (true, true, true) => PAGE_EXECUTE_READWRITE,
        };
        if !exec {
            return crate::sys::section::create(self.handle.raw(), protect);
        }
        let write = shared && writable;
        let mut cache = lock(&self.exec);
        if let Some((_, h)) = cache.iter().find(|(w, _)| *w == write) {
            return crate::sys::section::create(h.raw(), protect);
        }
        let mut access = GENERIC_READ.0 | GENERIC_EXECUTE.0;
        if write {
            access |= GENERIC_WRITE.0;
        }
        use std::sync::atomic::Ordering::Relaxed;
        if !write && self.exec_denied.load(Relaxed) {
            return Err(Errno::EACCES);
        }
        let h = os::reopen(self.handle.raw(), access).inspect_err(|_| {
            if !write {
                self.exec_denied.store(true, Relaxed);
            }
        })?;
        let s = crate::sys::section::create(h.raw(), protect)?;
        cache.push((write, h));
        Ok(s)
    }

    /// Writes `buf` at `offset`, ignoring `O_APPEND` (a mapping's pages
    /// written back to the file).
    pub fn write_back(&self, buf: UserBuf, offset: u64) -> SysResult<usize> {
        self.aside(|| os::write_at(self.handle.raw(), buf, WriteAt::Offset(offset)))
    }

    /// The file's identity: (volume, file id).
    pub fn identity(&self) -> SysResult<(u64, u64)> {
        let i = os::info(self.handle.raw())?;
        Ok((i.volume, i.file_id))
    }

    fn size(&self) -> SysResult<u64> {
        Ok(os::info(self.handle.raw())?.size as u64)
    }
}

impl FileOps for RegularFile {
    fn read(&self, _file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        // Holding the offset lock across the transfer serializes reads and
        // writes on one description, as Linux does with `f_pos_lock`.
        let mut pos = lock(&self.pos);
        if self.shared.load(Ordering::Relaxed) {
            return os::read_position(self.handle.raw(), buf);
        }
        let n = os::read_at(self.handle.raw(), buf, *pos)?;
        *pos += n as u64;
        Ok(n)
    }

    fn write(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let mut pos = lock(&self.pos);
        if file.status_flags() & O_APPEND != 0 {
            let n = os::write_at(self.handle.raw(), buf, WriteAt::End)?;
            let end = self.size()?;
            self.set_offset(&mut pos, end)?;
            Ok(n)
        } else if self.shared.load(Ordering::Relaxed) {
            os::write_at(self.handle.raw(), buf, WriteAt::Position)
        } else {
            let n = os::write_at(self.handle.raw(), buf, WriteAt::Offset(*pos))?;
            *pos += n as u64;
            Ok(n)
        }
    }

    fn pread(&self, buf: UserBuf, offset: u64) -> SysResult<usize> {
        self.aside(|| os::read_at(self.handle.raw(), buf, offset))
    }

    fn pwrite(&self, file: &OpenFile, buf: UserBuf, offset: u64) -> SysResult<usize> {
        // Linux appends even for pwrite when O_APPEND is set.
        let at = if file.status_flags() & O_APPEND != 0 {
            WriteAt::End
        } else {
            WriteAt::Offset(offset)
        };
        self.aside(|| os::write_at(self.handle.raw(), buf, at))
    }

    fn seek(&self, offset: i64, whence: i32) -> SysResult<u64> {
        let mut pos = self.offset()?;
        let new = match whence {
            SEEK_SET => offset,
            SEEK_CUR => (*pos as i64).checked_add(offset).ok_or(Errno::EOVERFLOW)?,
            SEEK_END => (self.size()? as i64)
                .checked_add(offset)
                .ok_or(Errno::EOVERFLOW)?,
            // The file has no holes as far as lx reports: all data up to
            // the end, one hole at the end.
            SEEK_DATA | SEEK_HOLE => {
                let size = self.size()?;
                let off = u64::try_from(offset).map_err(|_| Errno::ENXIO)?;
                if off >= size {
                    return Err(Errno::ENXIO);
                }
                if whence == SEEK_DATA {
                    offset
                } else {
                    size as i64
                }
            }
            _ => return Err(Errno::EINVAL),
        };
        let new = u64::try_from(new).map_err(|_| Errno::EINVAL)?;
        self.set_offset(&mut pos, new)?;
        Ok(new)
    }

    fn stat(&self) -> SysResult<StatData> {
        stat_of(&self.handle, &os::info(self.handle.raw())?)
    }

    /// `FIONREAD`: the bytes from the offset to the end of the file, as
    /// Linux answers for regular files.
    fn ioctl(&self, _file: &OpenFile, cmd: u32, arg: usize) -> SysResult<i64> {
        match cmd {
            crate::linux::ioctl::FIONREAD => {
                let pos = *self.offset()?;
                let n = (self.size()? as i64).saturating_sub(pos as i64);
                crate::fd::put_int(arg, n.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
            }
            _ => Err(Errno::ENOTTY),
        }
    }

    /// Windows refuses to cut a file below a mapped view; Linux allows it
    /// (the pages past the new end raise `SIGBUS`). lx then turns its views
    /// of the file into copies ([`crate::mem::release_views_of`]) and
    /// truncates.
    fn truncate(&self, len: u64) -> SysResult<()> {
        match os::set_len(self.handle.raw(), len) {
            Err(Errno::ETXTBSY) => {
                crate::mem::release_views_of(self.identity()?);
                os::set_len(self.handle.raw(), len)
            }
            r => r,
        }
    }

    /// NTFS gives a file the space of its whole length, so a length of
    /// `end` is what is asked for. A section longer than the file makes it
    /// that long; setting the length instead could cut off what another
    /// writer adds at the same time.
    fn allocate(&self, end: u64) -> SysResult<()> {
        use crate::sys::section::extend_file;
        use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
        if end <= self.size()? {
            return Ok(());
        }
        match extend_file(self.handle.raw(), end) {
            // Opened for writing only; a section reads as well.
            Err(Errno::EACCES) => {
                let h = os::reopen(self.handle.raw(), GENERIC_READ.0 | GENERIC_WRITE.0)?;
                extend_file(h.raw(), end)
            }
            r => r,
        }
    }

    /// A handle without write access cannot be flushed on Windows; Linux
    /// allows `fsync` on any descriptor, so that case succeeds (nothing was
    /// written through it).
    fn sync(&self) -> SysResult<()> {
        match os::flush(self.handle.raw()) {
            Err(Errno::EACCES) | Err(Errno::EBADF) => Ok(()),
            r => r,
        }
    }

    fn mappable(&self) -> bool {
        true
    }

    /// The path the file was opened by; `" (deleted)"` is appended, as on
    /// Linux, once that name no longer refers to this file.
    fn path(&self) -> Option<Vec<u8>> {
        if self.path.is_empty() {
            return None;
        }
        let mut p = self.path.clone();
        let same = match (
            os::info(self.handle.raw()),
            super::fstatat(
                crate::linux::fcntl::AT_FDCWD,
                &self.path,
                AT_SYMLINK_NOFOLLOW,
            ),
        ) {
            (Ok(mine), Ok(st)) => st.ino == mine.file_id && st.dev == mine.volume,
            (Ok(_), Err(_)) => false,
            _ => true,
        };
        if !same {
            p.extend_from_slice(b" (deleted)");
        }
        Some(p)
    }
}

impl RegularFile {
    /// The raw handle, for lx's own use.
    pub fn handle(&self) -> &OwnedHandle {
        &self.handle
    }
}

/// A directory. Its Linux path is kept for `*at` calls relative to it.
///
/// `getdents64` reads the whole listing when it starts at offset 0 and
/// returns it from that snapshot; the offset is the index of the next
/// entry. `.` and `..` come first, as Linux file systems report them.
#[derive(Debug)]
pub struct Directory {
    handle: OwnedHandle,
    path: Vec<u8>,
    pos: Mutex<(u64, Option<Vec<DirEntry>>)>,
}

/// One entry of a listing: inode, `d_type`, name.
#[derive(Clone, Debug)]
pub struct DirEntry {
    pub ino: u64,
    pub kind: u8,
    pub name: Vec<u8>,
}

pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;
pub const DT_LNK: u8 = 10;

impl Directory {
    /// The Windows handle, for calls that act on the directory itself.
    pub fn raw_handle(&self) -> windows::Win32::Foundation::HANDLE {
        self.handle.raw()
    }

    pub fn new(handle: OwnedHandle, path: Vec<u8>) -> Self {
        Self {
            handle,
            path,
            pos: Mutex::new((0, None)),
        }
    }

    fn list(&self) -> SysResult<Vec<DirEntry>> {
        let me = os::info(self.handle.raw())?.file_id;
        let mut out = vec![
            DirEntry {
                ino: me,
                kind: DT_DIR,
                name: b".".to_vec(),
            },
            DirEntry {
                ino: me,
                kind: DT_DIR,
                name: b"..".to_vec(),
            },
        ];
        for e in os::read_dir(self.handle.raw())? {
            let dot = [u16::from(b'.')];
            let dotdot = [u16::from(b'.'), u16::from(b'.')];
            if e.name == dot || e.name == dotdot {
                if e.name == dotdot {
                    out[1].ino = e.file_id;
                }
                continue;
            }
            let reparse = e.attributes & 0x400 != 0;
            let kind = if reparse && is_symlink_tag(e.reparse_tag) {
                DT_LNK
            } else if e.attributes & 0x10 != 0 {
                DT_DIR
            } else {
                DT_REG
            };
            out.push(DirEntry {
                ino: e.file_id,
                kind,
                name: super::path::decode_component(&e.name),
            });
        }
        if let Some(e) = super::shared::entry_in(&self.path)
            && !out.iter().any(|o| o.name.eq_ignore_ascii_case(&e.name))
        {
            out.push(e);
        }
        Ok(out)
    }
}

impl FileOps for Directory {
    fn read(&self, _file: &OpenFile, _buf: UserBuf) -> SysResult<usize> {
        Err(Errno::EISDIR)
    }

    fn pread(&self, _buf: UserBuf, _offset: u64) -> SysResult<usize> {
        Err(Errno::EISDIR)
    }

    fn seek(&self, offset: i64, whence: i32) -> SysResult<u64> {
        // Offsets are entry indexes; seeking to 0 starts a new listing.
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
        write_dirents(list.as_ref().expect("listed"), p, out, max)
    }

    fn stat(&self) -> SysResult<StatData> {
        stat_of(&self.handle, &os::info(self.handle.raw())?)
    }

    fn dir_path(&self) -> Option<&[u8]> {
        Some(&self.path)
    }
}

/// Appends `linux_dirent64` records for `entries[*pos..]` to `out`, at most
/// `max` bytes, and advances `pos` (the index of the next entry, also the
/// `d_off` of the previous one). `EINVAL` if not even one record fits.
pub fn write_dirents(
    entries: &[DirEntry],
    pos: &mut u64,
    out: &mut Vec<u8>,
    max: usize,
) -> SysResult<()> {
    let mut i = *pos as usize;
    while let Some(e) = entries.get(i) {
        // d_ino, d_off, d_reclen, d_type, name, NUL, padded to 8.
        let len = (19 + e.name.len() + 1).next_multiple_of(8);
        if out.len() + len > max {
            if out.is_empty() {
                return Err(Errno::EINVAL);
            }
            break;
        }
        let start = out.len();
        out.extend_from_slice(&e.ino.to_le_bytes());
        out.extend_from_slice(&(i as i64 + 1).to_le_bytes());
        out.extend_from_slice(&(len as u16).to_le_bytes());
        out.push(e.kind);
        out.extend_from_slice(&e.name);
        out.resize(start + len, 0);
        i += 1;
    }
    *pos = i as u64;
    Ok(())
}

/// Whether a reparse tag is a symbolic link in the Linux sense.
pub fn is_symlink_tag(tag: u32) -> bool {
    tag == REPARSE_TAG_SYMLINK || tag == REPARSE_TAG_LX_SYMLINK
}

fn filetime_to_timespec(ft: i64) -> Timespec {
    Timespec::from_nanos((i128::from(ft) - i128::from(UNIX_EPOCH_AS_FILETIME)) * 100)
}

/// Converts Windows metadata to `stat` fields.
///
/// Windows does not store Linux permission bits. lx reports 0644 for files
/// (0444 when read-only), 0755 for directories and 0777 for symbolic links,
/// owned by the process's ids ([`process::set_ids`]).
pub fn stat_from_info(info: &os::Info) -> StatData {
    let mode = if is_symlink_tag(info.reparse_tag) {
        S_IFLNK | 0o777
    } else if let Some(m) = info.mode {
        // The stored mode ([`super::modes`]): its permission bits, and its
        // type for special files kept as regular files.
        let kind = if info.directory {
            S_IFDIR
        } else if matches!(m & S_IFMT, S_IFSOCK | S_IFIFO) {
            m & S_IFMT
        } else {
            S_IFREG
        };
        kind | (m & 0o7777)
    } else if info.directory {
        S_IFDIR | 0o755
    } else if info.attributes & ATTR_READONLY != 0 {
        S_IFREG | 0o444
    } else {
        S_IFREG | 0o644
    };
    StatData {
        dev: info.volume,
        ino: info.file_id,
        mode,
        nlink: info.links.max(1),
        uid: process::uid(),
        // A group the process is in: another app's copy of the data (or a
        // changed uid) does not bring a foreign group with it.
        gid: info
            .gid
            .filter(|g| process::in_group(*g))
            .unwrap_or_else(process::gid),
        rdev: 0,
        size: info.size,
        blksize: 4096,
        blocks: (info.allocation + 511) / 512,
        atime: filetime_to_timespec(info.access),
        mtime: filetime_to_timespec(info.write),
        ctime: filetime_to_timespec(info.change),
    }
}

/// [`stat_from_info`] for the open file `h`: a symbolic link's size is its
/// target's length.
pub(super) fn stat_of(h: &OwnedHandle, info: &os::Info) -> SysResult<StatData> {
    let mut st = stat_from_info(info);
    if is_symlink_tag(info.reparse_tag) {
        st.size = super::links::target_of(h)?.len() as i64;
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_conversion() {
        assert_eq!(
            filetime_to_timespec(UNIX_EPOCH_AS_FILETIME),
            Timespec::default()
        );
        assert_eq!(
            filetime_to_timespec(UNIX_EPOCH_AS_FILETIME + 10_000_001),
            Timespec {
                tv_sec: 1,
                tv_nsec: 100
            }
        );
        assert_eq!(
            filetime_to_timespec(UNIX_EPOCH_AS_FILETIME - 1),
            Timespec {
                tv_sec: -1,
                tv_nsec: 999_999_900
            }
        );
    }

    #[test]
    fn modes() {
        let mut i = os::Info::default();
        assert_eq!(stat_from_info(&i).mode, S_IFREG | 0o644);
        i.attributes = ATTR_READONLY;
        assert_eq!(stat_from_info(&i).mode, S_IFREG | 0o444);
        i.directory = true;
        assert_eq!(stat_from_info(&i).mode, S_IFDIR | 0o755);
        i.reparse_tag = REPARSE_TAG_SYMLINK;
        assert_eq!(stat_from_info(&i).mode, S_IFLNK | 0o777);
        i.allocation = 513;
        assert_eq!(stat_from_info(&i).blocks, 2);
    }
}

#[cfg(test)]
mod offset_tests {
    use super::*;
    use crate::linux::fcntl::{O_APPEND, O_RDWR};
    use crate::sys::file::create;
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CREATE_ALWAYS, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAGS_AND_ATTRIBUTES,
    };

    /// A file and a second description on a duplicate of its handle, as a
    /// child process has it.
    fn pair(name: &str, second_flags: u32) -> (OpenFile, OpenFile) {
        let path = std::env::temp_dir().join(format!("andruna-lx-{name}-{}", std::process::id()));
        let w: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let h = create(
            &w,
            GENERIC_READ.0 | GENERIC_WRITE.0 | windows::Win32::Storage::FileSystem::DELETE.0,
            CREATE_ALWAYS,
            FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_DELETE_ON_CLOSE.0),
        )
        .unwrap();
        let other = RegularFile::new(crate::sys::shm::duplicate(h.raw(), false).unwrap());
        other.join();
        let first = OpenFile::new(Box::new(RegularFile::new(h)), O_RDWR);
        (first, OpenFile::new(Box::new(other), second_flags))
    }

    fn read(f: &OpenFile, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        let k = f.read(UserBuf::from_mut(&mut b)).unwrap();
        b.truncate(k);
        b
    }

    #[test]
    fn a_shared_file_has_one_offset() {
        let (a, b) = pair("shared-offset", O_RDWR);
        a.write(UserBuf::from_ref(b"one ")).unwrap();
        a.downcast::<RegularFile>().unwrap().share().unwrap();
        b.write(UserBuf::from_ref(b"two ")).unwrap();
        a.write(UserBuf::from_ref(b"three ")).unwrap();
        assert_eq!(b.seek(0, SEEK_CUR), Ok(14));
        a.seek(0, SEEK_SET).unwrap();
        assert_eq!(read(&b, 4), b"one ");
        // A positional transfer leaves the offset alone.
        let mut p = [0u8; 5];
        b.pread(UserBuf::from_mut(&mut p), 8).unwrap();
        assert_eq!(&p, b"three");
        assert_eq!(read(&a, 100), b"two three ");
        assert_eq!(read(&b, 1), b"");
        assert_eq!(b.seek(-2, SEEK_END), Ok(12));
        assert_eq!(read(&a, 9), b"e ");
    }

    #[test]
    fn appending_moves_the_shared_offset_to_the_end() {
        let (a, b) = pair("shared-append", O_RDWR | O_APPEND);
        a.write(UserBuf::from_ref(b"abc")).unwrap();
        a.downcast::<RegularFile>().unwrap().share().unwrap();
        a.seek(0, SEEK_SET).unwrap();
        b.write(UserBuf::from_ref(b"def")).unwrap();
        assert_eq!(a.seek(0, SEEK_CUR), Ok(6));
    }
}
