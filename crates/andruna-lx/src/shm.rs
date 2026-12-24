//! Shared memory objects: `memfd_create` (with file seals), the ashmem
//! device (`/dev/ashmem`) and shared anonymous mappings.
//!
//! Each object is a pagefile-backed Windows section ([`crate::sys::shm`])
//! holding the object's bytes. `read`, `write` and `ftruncate` act on the
//! section; `mmap` maps views of it ([`crate::mem`]), so every mapping in
//! this process and in any process the descriptor is passed to (binder
//! duplicates the section handle) shares the same pages, as on Linux.
//!
//! The section is made when the object first needs storage, at the
//! object's size then. While nothing has mapped or passed it, a size
//! change replaces it with one of the new size (contents kept). Once it is
//! mapped or passed, it stays: shrinking zeroes the bytes cut off, and
//! growing works up to the section's size.
//!
//! The ashmem requests (`ASHMEM_SET_NAME`, `GET_NAME`, `SET_SIZE`,
//! `GET_SIZE`, `SET_PROT_MASK`, `GET_PROT_MASK`, `PIN`, `UNPIN`,
//! `GET_PIN_STATUS`, `PURGE_ALL_CACHES`, `GET_FILE_ID`) are answered on
//! ashmem descriptors and, as newer Linux kernels do for compatibility,
//! on memfd descriptors.
//!
//! # Deviations from Linux
//!
//! - A memfd that is mapped or was passed to another process cannot grow
//!   past the size it had then (`EBUSY` from `ftruncate`, `write`); Linux
//!   grows it. Android sizes its regions once, before mapping them.
//! - After a shrink of such a memfd, mapped pages past the new end stay
//!   accessible (zeroed) instead of raising `SIGBUS`.
//! - ashmem never purges: `ASHMEM_UNPIN` keeps the pages,
//!   `ASHMEM_GET_PIN_STATUS` reports them pinned and `ASHMEM_PIN`
//!   reports them not purged.
//! - `F_SEAL_WRITE` fails with `EBUSY` once the object was ever mapped
//!   shared and writable (Linux checks the mappings that still exist).
//! - An object received from another process knows its size (rounded up
//!   to pages) but not its name or seals. One sent with `F_SEAL_WRITE` or
//!   `F_SEAL_FUTURE_WRITE` arrives as a read-only section, and the
//!   receiver reports those seals; size changes are refused there
//!   (`F_SEAL_GROW`, `F_SEAL_SHRINK`).
//! - A shared anonymous mapping is shared inside the process only (there
//!   is no `fork`).

use std::sync::{Arc, Mutex};

use crate::errno::{Errno, SysResult};
use crate::fd::{FDS, FileOps, OpenFile};
use crate::linux::fcntl::{O_CLOEXEC, O_RDWR};
use crate::linux::mman::PROT_WRITE;
use crate::linux::stat::{S_IFCHR, S_IFREG, StatData};
use crate::sys::OwnedHandle;
use crate::sys::shm as os;
use crate::util::{UserBuf, lock};

pub const MFD_CLOEXEC: u32 = 0x1;
pub const MFD_ALLOW_SEALING: u32 = 0x2;
pub const MFD_HUGETLB: u32 = 0x4;
pub const MFD_NOEXEC_SEAL: u32 = 0x8;
pub const MFD_EXEC: u32 = 0x10;

pub const F_ADD_SEALS: i32 = 1033;
pub const F_GET_SEALS: i32 = 1034;
pub const F_SEAL_SEAL: u32 = 0x1;
pub const F_SEAL_SHRINK: u32 = 0x2;
pub const F_SEAL_GROW: u32 = 0x4;
pub const F_SEAL_WRITE: u32 = 0x8;
pub const F_SEAL_FUTURE_WRITE: u32 = 0x10;
pub const F_SEAL_EXEC: u32 = 0x20;
const ALL_SEALS: u32 =
    F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE | F_SEAL_EXEC;

/// `linux/ashmem.h` requests.
pub const ASHMEM_NAME_LEN: usize = 256;
pub const ASHMEM_SET_NAME: u32 = 0x4100_7701;
pub const ASHMEM_GET_NAME: u32 = 0x8100_7702;
pub const ASHMEM_SET_SIZE: u32 = 0x4008_7703;
pub const ASHMEM_GET_SIZE: u32 = 0x7704;
pub const ASHMEM_SET_PROT_MASK: u32 = 0x4008_7705;
pub const ASHMEM_GET_PROT_MASK: u32 = 0x7706;
pub const ASHMEM_PIN: u32 = 0x4008_7707;
pub const ASHMEM_UNPIN: u32 = 0x4008_7708;
pub const ASHMEM_GET_PIN_STATUS: u32 = 0x7709;
pub const ASHMEM_PURGE_ALL_CACHES: u32 = 0x770a;
pub const ASHMEM_GET_FILE_ID: u32 = 0x8008_770b;
const ASHMEM_NOT_PURGED: i64 = 0;
const ASHMEM_IS_PINNED: i64 = 1;

/// The longest memfd name (Linux: 249 bytes, `NAME_MAX` less `memfd:`).
const MFD_NAME_MAX: usize = 249;

/// `PROT_READ | PROT_WRITE | PROT_EXEC`.
const PROT_MASK_ALL: u32 = 0x7;

/// What kind of object a [`Shm`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Memfd,
    Ashmem,
    /// The memory of a shared anonymous mapping.
    Anon,
    /// A section received from another process.
    Received,
}

#[derive(Debug)]
struct State {
    size: u64,
    section: Option<Arc<OwnedHandle>>,
    /// The section's size.
    cap: u64,
    /// Mapped or passed: the section can no longer be replaced.
    pinned: bool,
    /// Mapped shared and writable at least once.
    mapped_writable: bool,
    /// ashmem: mapped at least once (name and size are then fixed).
    mapped: bool,
    /// Only a read-only handle is held (a sealed object received).
    read_only: bool,
    seals: u32,
    name: Vec<u8>,
    prot_mask: u32,
    /// The read-only handle passed for a write-sealed object.
    ro_export: Option<Arc<OwnedHandle>>,
}

/// A shared memory object (see the module documentation).
#[derive(Debug)]
pub struct Shm {
    kind: Kind,
    ino: u64,
    st: Mutex<State>,
    pos: Mutex<u64>,
}

/// The device number of lx's shared memory objects (Linux's internal shm
/// mount is an anonymous device too).
const SHM_DEV: u64 = 0x1;

impl Shm {
    fn new(kind: Kind, name: Vec<u8>, seals: u32) -> Self {
        Self {
            kind,
            ino: crate::pipe::next_ino(),
            st: Mutex::new(State {
                size: 0,
                section: None,
                cap: 0,
                pinned: false,
                mapped_writable: false,
                mapped: false,
                read_only: false,
                seals,
                name,
                prot_mask: PROT_MASK_ALL,
                ro_export: None,
            }),
            pos: Mutex::new(0),
        }
    }

    /// The memory of a shared anonymous mapping of `len` bytes.
    pub fn anonymous(len: u64) -> SysResult<Self> {
        let s = Self::new(Kind::Anon, Vec::new(), F_SEAL_SEAL);
        s.set_size(len)?;
        Ok(s)
    }

    /// An object for a section handle received from another process
    /// (`read_only` when the handle maps for reading only). `None` if
    /// `h` is not a section.
    pub(crate) fn from_section(h: OwnedHandle, read_only: bool) -> Option<Self> {
        let size = os::size_of_section(h.raw())?;
        let mut seals = F_SEAL_GROW | F_SEAL_SHRINK;
        if read_only {
            seals |= F_SEAL_FUTURE_WRITE;
        }
        let s = Self::new(Kind::Received, Vec::new(), seals);
        {
            let mut st = lock(&s.st);
            st.size = size;
            st.cap = size;
            st.section = Some(Arc::new(h));
            st.pinned = true;
            st.read_only = read_only;
        }
        Some(s)
    }

    /// The section handle to pass to another process (binder duplicates
    /// it into the receiver): see [`Self::export_handle`]. It stays valid
    /// while the object exists.
    pub fn export_raw(&self) -> SysResult<windows::Win32::Foundation::HANDLE> {
        Ok(self.export_handle()?.raw())
    }

    /// An object for a handle another process passed (duplicated into this
    /// one), if it is a section; `None` leaves the handle to the caller.
    ///
    /// # Safety
    ///
    /// `h` is a valid handle that the caller owns; on `Some` the object
    /// owns and closes it.
    pub unsafe fn adopt_raw(h: windows::Win32::Foundation::HANDLE) -> Option<Self> {
        os::size_of_section(h)?;
        let read_only = !os::writable(h);
        Self::from_section(OwnedHandle::from_raw(h), read_only)
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn size(&self) -> u64 {
        lock(&self.st).size
    }

    /// The section's handle, made now if needed, for passing the object
    /// to another process: read-only when the object is write-sealed.
    /// The object is pinned from then on. The handle stays owned by the
    /// object; the caller duplicates it.
    pub fn export_handle(&self) -> SysResult<Arc<OwnedHandle>> {
        let mut st = lock(&self.st);
        let need = st.size.max(1);
        let sec = Self::storage(&mut st, need)?;
        st.pinned = true;
        if st.read_only || st.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
            if let Some(h) = &st.ro_export {
                return Ok(h.clone());
            }
            let h = Arc::new(os::duplicate(sec.raw(), true)?);
            st.ro_export = Some(h.clone());
            return Ok(h);
        }
        Ok(sec)
    }

    /// The section, with at least `need` bytes (made or replaced if the
    /// object is not pinned).
    fn storage(st: &mut State, need: u64) -> SysResult<Arc<OwnedHandle>> {
        if let Some(s) = &st.section
            && st.cap >= need
        {
            return Ok(s.clone());
        }
        if st.pinned {
            return Err(Errno::EBUSY);
        }
        let cap = need.max(1).next_multiple_of(4096);
        let new = Arc::new(os::create(cap)?);
        if let Some(old) = &st.section {
            os::copy(old.raw(), new.raw(), st.size.min(st.cap).min(cap))?;
        }
        st.section = Some(new.clone());
        st.cap = cap;
        Ok(new)
    }

    /// Changes the size (`ftruncate`, `ASHMEM_SET_SIZE`).
    pub fn set_size(&self, len: u64) -> SysResult<()> {
        let mut st = lock(&self.st);
        if len > i64::MAX as u64 {
            return Err(Errno::EINVAL);
        }
        if (len > st.size && st.seals & F_SEAL_GROW != 0)
            || (len < st.size && st.seals & F_SEAL_SHRINK != 0)
        {
            return Err(Errno::EPERM);
        }
        Self::resize(&mut st, len)
    }

    fn resize(st: &mut State, len: u64) -> SysResult<()> {
        if len == st.size {
            return Ok(());
        }
        if st.section.is_none() {
            st.size = len;
            return Ok(());
        }
        if !st.pinned {
            // A section of the new size, the contents kept up to it.
            let keep = st.size.min(len);
            let new = Arc::new(os::create(len.max(1).next_multiple_of(4096))?);
            if let Some(old) = &st.section {
                os::copy(old.raw(), new.raw(), keep.min(st.cap))?;
            }
            st.cap = len.max(1).next_multiple_of(4096);
            st.section = Some(new);
            st.size = len;
            return Ok(());
        }
        if len > st.cap {
            return Err(Errno::EBUSY);
        }
        if len < st.size {
            // The bytes cut off read as zero if the object grows again.
            let sec = st.section.clone().expect("checked");
            let zeros = vec![0u8; (st.size.min(st.cap) - len) as usize];
            os::write(sec.raw(), len, &zeros)?;
        }
        st.size = len;
        Ok(())
    }

    fn read_at(&self, buf: UserBuf, off: u64) -> SysResult<usize> {
        let st = lock(&self.st);
        if off >= st.size {
            return Ok(0);
        }
        let n = ((st.size - off) as usize).min(buf.len());
        let mut tmp = vec![0u8; n];
        if let Some(s) = &st.section {
            let avail = st.cap.saturating_sub(off).min(n as u64) as usize;
            os::read(s.raw(), off, &mut tmp[..avail])?;
        }
        crate::pipe::copy_to_user(buf, 0, &tmp)?;
        Ok(n)
    }

    fn write_at(&self, buf: UserBuf, off: u64) -> SysResult<usize> {
        let data = crate::pipe::copy_from_user(buf, 0, buf.len())?;
        let mut st = lock(&self.st);
        if self.kind == Kind::Ashmem {
            return Err(Errno::EINVAL);
        }
        if st.read_only || st.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
            return Err(Errno::EPERM);
        }
        if data.is_empty() {
            return Ok(0);
        }
        let end = off.checked_add(data.len() as u64).ok_or(Errno::EFBIG)?;
        if end > st.size {
            if st.seals & F_SEAL_GROW != 0 {
                return Err(Errno::EPERM);
            }
            Self::resize(&mut st, end)?;
        }
        let sec = Self::storage(&mut st, end)?;
        os::write(sec.raw(), off, &data)?;
        Ok(data.len())
    }

    /// Checks a mapping of the object with `prot` (shared or private) and
    /// records it; Linux's errors for refused mappings.
    pub fn check_map(&self, prot: u32, shared: bool) -> SysResult<()> {
        let mut st = lock(&self.st);
        if self.kind == Kind::Ashmem {
            if st.size == 0 {
                return Err(Errno::EINVAL);
            }
            if prot & !st.prot_mask != 0 {
                return Err(Errno::EPERM);
            }
        }
        if prot & crate::linux::mman::PROT_EXEC != 0 && st.seals & F_SEAL_EXEC != 0 {
            // A memfd made with MFD_NOEXEC_SEAL.
            return Err(Errno::EPERM);
        }
        let writable = shared && prot & PROT_WRITE != 0;
        if writable && (st.read_only || st.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0) {
            return Err(Errno::EPERM);
        }
        if st.size > 0 {
            let size = st.size;
            Self::storage(&mut st, size)?;
            st.pinned = true;
        }
        st.mapped = true;
        st.mapped_writable |= writable;
        Ok(())
    }

    /// A handle to the section for a view ([`crate::mem`]).
    pub fn section(&self) -> SysResult<OwnedHandle> {
        let st = lock(&self.st);
        let s = st.section.as_ref().ok_or(Errno::ENODEV)?;
        os::duplicate(s.raw(), false)
    }

    /// The object's identity for the mapping table.
    pub fn identity(&self) -> (u64, u64) {
        (SHM_DEV, self.ino)
    }

    /// Writes `buf` at `off` for a mapping's copy written back (inside the
    /// object's size; seals do not apply to an existing mapping).
    pub fn write_back(&self, buf: UserBuf, off: u64) -> SysResult<usize> {
        let data = crate::pipe::copy_from_user(buf, 0, buf.len())?;
        let st = lock(&self.st);
        let Some(s) = &st.section else {
            return Ok(0);
        };
        let n = st
            .cap
            .min(st.size)
            .saturating_sub(off)
            .min(data.len() as u64) as usize;
        os::write(s.raw(), off, &data[..n])?;
        Ok(n)
    }

    /// `F_ADD_SEALS`.
    pub fn add_seals(&self, seals: u32) -> SysResult<()> {
        if seals & !ALL_SEALS != 0 {
            return Err(Errno::EINVAL);
        }
        let mut st = lock(&self.st);
        if self.kind != Kind::Memfd && self.kind != Kind::Received {
            return Err(Errno::EINVAL);
        }
        if st.seals & F_SEAL_SEAL != 0 {
            return Err(Errno::EPERM);
        }
        if seals & F_SEAL_WRITE != 0 && st.mapped_writable {
            return Err(Errno::EBUSY);
        }
        st.seals |= seals;
        Ok(())
    }

    /// `F_GET_SEALS`.
    pub fn seals(&self) -> SysResult<u32> {
        if self.kind == Kind::Ashmem || self.kind == Kind::Anon {
            return Err(Errno::EINVAL);
        }
        Ok(lock(&self.st).seals)
    }

    fn ashmem_ioctl(&self, cmd: u32, arg: usize) -> SysResult<i64> {
        let mut st = lock(&self.st);
        match cmd {
            ASHMEM_SET_NAME => {
                if st.mapped {
                    return Err(Errno::EINVAL);
                }
                // SAFETY: the caller's name buffer (the request's contract).
                let b = unsafe { UserBuf::new(arg as *mut u8, ASHMEM_NAME_LEN) };
                let raw = crate::pipe::copy_from_user(b, 0, ASHMEM_NAME_LEN)?;
                let n = raw
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(ASHMEM_NAME_LEN - 1);
                st.name = raw[..n].to_vec();
                Ok(0)
            }
            ASHMEM_GET_NAME => {
                let mut v = if st.name.is_empty() {
                    b"dev/ashmem".to_vec()
                } else {
                    st.name.clone()
                };
                v.truncate(ASHMEM_NAME_LEN - 1);
                v.push(0);
                // SAFETY: as for SET_NAME.
                let b = unsafe { UserBuf::new(arg as *mut u8, v.len()) };
                crate::pipe::copy_to_user(b, 0, &v)?;
                Ok(0)
            }
            ASHMEM_SET_SIZE => {
                if st.mapped {
                    return Err(Errno::EINVAL);
                }
                if st.seals & (F_SEAL_GROW | F_SEAL_SHRINK) != 0 {
                    return Err(Errno::EPERM);
                }
                Self::resize(&mut st, arg as u64)?;
                Ok(0)
            }
            ASHMEM_GET_SIZE => Ok(st.size as i64),
            ASHMEM_SET_PROT_MASK => {
                let m = arg as u32;
                // Bits can only be taken away.
                if (arg as u64) > u64::from(PROT_MASK_ALL) || m & !st.prot_mask != 0 {
                    return Err(Errno::EINVAL);
                }
                st.prot_mask = m;
                if self.kind == Kind::Memfd && m & PROT_WRITE == 0 {
                    st.seals |= F_SEAL_FUTURE_WRITE;
                }
                Ok(0)
            }
            ASHMEM_GET_PROT_MASK => Ok(i64::from(st.prot_mask)),
            ASHMEM_PIN => Ok(ASHMEM_NOT_PURGED),
            ASHMEM_UNPIN => Ok(0),
            ASHMEM_GET_PIN_STATUS => Ok(ASHMEM_IS_PINNED),
            ASHMEM_PURGE_ALL_CACHES => Ok(0),
            ASHMEM_GET_FILE_ID => {
                drop(st);
                // SAFETY: the caller's `unsigned long`.
                let b = unsafe { UserBuf::new(arg as *mut u8, 8) };
                crate::pipe::copy_to_user(b, 0, &self.ino.to_ne_bytes())?;
                Ok(0)
            }
            _ => Err(Errno::ENOTTY),
        }
    }
}

impl FileOps for Shm {
    fn read(&self, _file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let mut pos = lock(&self.pos);
        let n = self.read_at(buf, *pos)?;
        *pos += n as u64;
        Ok(n)
    }

    fn write(&self, file: &OpenFile, buf: UserBuf) -> SysResult<usize> {
        let mut pos = lock(&self.pos);
        if file.status_flags() & crate::linux::fcntl::O_APPEND != 0 {
            *pos = self.size();
        }
        let n = self.write_at(buf, *pos)?;
        *pos += n as u64;
        Ok(n)
    }

    fn pread(&self, buf: UserBuf, offset: u64) -> SysResult<usize> {
        self.read_at(buf, offset)
    }

    fn pwrite(&self, _file: &OpenFile, buf: UserBuf, offset: u64) -> SysResult<usize> {
        self.write_at(buf, offset)
    }

    fn seek(&self, offset: i64, whence: i32) -> SysResult<u64> {
        use crate::linux::fcntl::{SEEK_CUR, SEEK_END, SEEK_SET};
        let mut pos = lock(&self.pos);
        let base = match whence {
            SEEK_SET => 0,
            SEEK_CUR => *pos as i64,
            SEEK_END => self.size() as i64,
            _ => return Err(Errno::EINVAL),
        };
        let new = base.checked_add(offset).ok_or(Errno::EOVERFLOW)?;
        *pos = u64::try_from(new).map_err(|_| Errno::EINVAL)?;
        Ok(*pos)
    }

    fn stat(&self) -> SysResult<StatData> {
        let size = self.size();
        let (mode, rdev, size) = match self.kind {
            // The misc character device, as ashmem's descriptors report.
            Kind::Ashmem => (S_IFCHR | 0o666, (10 << 8) | 58, 0),
            _ => (S_IFREG | 0o777, 0, size),
        };
        Ok(StatData {
            dev: SHM_DEV,
            ino: self.ino,
            mode,
            nlink: if self.kind == Kind::Ashmem { 1 } else { 0 },
            uid: crate::process::uid(),
            gid: crate::process::gid(),
            rdev,
            size: size as i64,
            blksize: 4096,
            blocks: (size as i64 + 511) / 512,
            ..StatData::default()
        })
    }

    fn truncate(&self, len: u64) -> SysResult<()> {
        if self.kind == Kind::Ashmem {
            return Err(Errno::EINVAL);
        }
        self.set_size(len)
    }

    fn allocate(&self, end: u64) -> SysResult<()> {
        if self.kind == Kind::Ashmem {
            return Err(Errno::ENODEV);
        }
        let mut st = lock(&self.st);
        if end <= st.size {
            return Ok(());
        }
        if st.seals & F_SEAL_GROW != 0 {
            return Err(Errno::EPERM);
        }
        Self::resize(&mut st, end)
    }

    fn sync(&self) -> SysResult<()> {
        Ok(())
    }

    fn path(&self) -> Option<Vec<u8>> {
        let name = String::from_utf8_lossy(&lock(&self.st).name).into_owned();
        Some(
            match self.kind {
                Kind::Memfd => format!("/memfd:{name} (deleted)"),
                Kind::Ashmem if name.is_empty() => "/dev/ashmem (deleted)".to_string(),
                Kind::Ashmem => format!("/dev/ashmem/{name} (deleted)"),
                Kind::Anon => "/dev/zero (deleted)".to_string(),
                Kind::Received => "/memfd: (deleted)".to_string(),
            }
            .into_bytes(),
        )
    }

    fn kind_name(&self) -> &'static str {
        "memfd"
    }

    fn mappable(&self) -> bool {
        true
    }

    fn ioctl(&self, _file: &OpenFile, cmd: u32, arg: usize) -> SysResult<i64> {
        self.ashmem_ioctl(cmd, arg)
    }
}

/// `memfd_create`.
pub fn memfd_create(name: &[u8], flags: u32) -> SysResult<i32> {
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING | MFD_HUGETLB | MFD_NOEXEC_SEAL | MFD_EXEC) != 0
        || flags & MFD_NOEXEC_SEAL != 0 && flags & MFD_EXEC != 0
    {
        return Err(Errno::EINVAL);
    }
    if flags & MFD_HUGETLB != 0 {
        // No huge page pool, as on a kernel without hugetlbfs pages.
        return Err(Errno::EINVAL);
    }
    if name.len() > MFD_NAME_MAX {
        return Err(Errno::EINVAL);
    }
    let seals = if flags & MFD_NOEXEC_SEAL != 0 {
        F_SEAL_EXEC
    } else if flags & MFD_ALLOW_SEALING != 0 {
        0
    } else {
        F_SEAL_SEAL
    };
    let shm = Shm::new(Kind::Memfd, name.to_vec(), seals);
    let file = Arc::new(OpenFile::new(Box::new(shm), O_RDWR));
    FDS.insert(file, flags & MFD_CLOEXEC != 0, 0)
}

/// Opens `/dev/ashmem`.
pub fn open_ashmem(flags: u32) -> SysResult<Box<dyn FileOps>> {
    let _ = flags & O_CLOEXEC;
    Ok(Box::new(Shm::new(Kind::Ashmem, Vec::new(), F_SEAL_SEAL)))
}

/// `F_ADD_SEALS` / `F_GET_SEALS` on descriptor `fd`.
pub fn fcntl_seals(fd: i32, cmd: i32, arg: u64) -> SysResult<i32> {
    let f = FDS.get(fd)?;
    let s = f.downcast::<Shm>().ok_or(Errno::EINVAL)?;
    match cmd {
        F_ADD_SEALS => {
            if f.access() == crate::linux::fcntl::O_RDONLY {
                return Err(Errno::EPERM);
            }
            s.add_seals(arg as u32).map(|()| 0)
        }
        _ => s.seals().map(|v| v as i32),
    }
}

#[cfg(test)]
mod tests;
