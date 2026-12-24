//! Memory: `mmap`, `munmap`, `mprotect`, `madvise`, `mremap`, `msync`.
//!
//! # Model
//!
//! lx owns parts of the address space as *reservations*: ranges that start
//! on a 64 KiB boundary (the Windows allocation granularity) and are made of
//! whole 64 KiB blocks. Inside a reservation every page is in one *span*:
//!
//! - a placeholder (`MEM_RESERVE_PLACEHOLDER`): unmapped from the Linux
//!   point of view, free for lx to map at 4 KiB granularity;
//! - a private allocation that replaced a placeholder
//!   (`MEM_REPLACE_PLACEHOLDER`): anonymous memory, a file mapping's copy
//!   ([`file`], where a view is not possible) or the pages of a file
//!   mapping past the end of the file. A `PROT_NONE` mapping that was never
//!   made accessible is reserved only and charges no commit, as Linux does
//!   not account `PROT_NONE` private mappings. Anonymous mappings of
//!   [`lazy::LAZY_MIN`] or more, and those made with `MAP_NORESERVE`, are
//!   *lazy*: reserved only, their pages are committed on first touch
//!   ([`lazy`], ADR 0143);
//! - part of a section view of a file (`MapViewOfFile3` replacing a
//!   placeholder; see [`file`]): a Linux file mapping, or a *hidden* page
//!   of a view, which Linux sees as unmapped (`PROT_NONE` in Windows) but
//!   which stays taken until the whole view is unmapped.
//!
//! Each placeholder span is exactly one Windows placeholder, each private
//! span lies inside one Windows allocation and each view span inside one
//! view, so every Windows call lx makes covers ranges Windows accepts.
//! `munmap` of part of a private allocation releases that part back to a
//! placeholder (`MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER`), which splits the
//! Windows allocation; this was verified on Windows 11 build 26300 (see the
//! tests) and gives true page-granular partial unmaps. When no mapping is
//! left in a reservation, it is returned to Windows.
//!
//! # Deviations from Linux
//!
//! - Memory lx does not own (Windows heaps, images, thread stacks) cannot be
//!   replaced by `MAP_FIXED` (`ENOMEM`) or unmapped by `munmap` (`EINVAL`).
//!   `mprotect` on it is passed to `VirtualProtect`.
//! - A fixed mapping in memory lx does not own yet needs the 64 KiB blocks
//!   around it to be free, since lx reserves whole blocks; otherwise it
//!   fails (`ENOMEM`, or `EEXIST` with `MAP_FIXED_NOREPLACE`).
//! - Small writable private mappings (below [`lazy::LAZY_MIN`], without
//!   `MAP_NORESERVE`) and file copies are committed when created, so they
//!   count against the Windows commit limit at once (Linux overcommits).
//!   Mappings made with `MAP_STACK`, `MAP_GROWSDOWN`, `MAP_POPULATE` or
//!   `MAP_LOCKED` are committed at once too.
//! - A lazy mapping that becomes a thread's stack or a signal stack is
//!   committed in full ([`commit_stack`]): Windows writes the exception
//!   record of a fault onto the faulting thread's stack and cannot fault
//!   in a page for that. A stack lx does not hear of (a guest switching
//!   to memory of a lazy mapping by itself) can end the process on its
//!   first fault, so for Go's goroutines new mappings are not lazy
//!   ([`commit_new_mappings_at_once`]).
//! - A first touch Windows cannot commit (the commit limit is reached)
//!   raises `SIGBUS`; an I/O buffer that cannot be committed fails the I/O
//!   with `EFAULT`.
//! - `madvise(MADV_DONTNEED)` on lazy mappings decommits their pages; on
//!   other anonymous mappings it decommits and recommits them.
//!   Another thread touching them during that window takes an access
//!   violation; the signal layer waits for the window to close and retries
//!   such faults ([`DISCARDS_ACTIVE`], [`DISCARDS_DONE`], `crate::signal`).
//! - The pages of a file mapping that `munmap` removes from the middle or
//!   the end of a view stay taken (hidden) until the rest of the view is
//!   unmapped; a later fixed mapping there first turns the view's other
//!   pages into copies ([`file`]).
//! - Shared anonymous mappings are views of a pagefile-backed section
//!   ([`crate::shm`]), shared inside this process (there is no `fork`).
//! - `MAP_32BIT` returns `ENOMEM` for now (TODO: `MEM_ADDRESS_REQUIREMENTS`).

mod file;
pub mod lazy;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::System::Memory::{
    MEM_COMMIT, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
    PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
};

use crate::errno::{Errno, SysResult};
use crate::fd::OpenFile;
use crate::linux::mman::*;
use crate::sys::mem as os;
pub use crate::sys::mem::{MemoryState, memory_state};
use crate::util::lock;

pub use file::{msync, release_views_of, sync_all};

/// Windows allocation granularity.
pub const GRANULARITY: usize = 0x1_0000;
/// Lowest address a fixed mapping may use (Windows never maps the first
/// 64 KiB; Linux reports `EPERM` below `mmap_min_addr`).
const MIN_ADDR: usize = GRANULARITY;
/// End of the user address space on x64 and ARM64 Windows (128 TiB).
const USER_END: usize = 0x7fff_ffff_0000;

/// `MAP_32BIT` (x86_64 only).
const MAP_32BIT: u32 = 0x40;

const MADV_FREE: i32 = 8;
/// Advice values that only describe expected use and need no action.
const MADV_HINTS: &[i32] = &[
    MADV_NORMAL,
    MADV_RANDOM,
    MADV_SEQUENTIAL,
    MADV_WILLNEED,
    10, // MADV_DONTFORK
    11, // MADV_DOFORK
    12, // MADV_MERGEABLE
    13, // MADV_UNMERGEABLE
    14, // MADV_HUGEPAGE
    15, // MADV_NOHUGEPAGE
    16, // MADV_DONTDUMP
    17, // MADV_DODUMP
    // No process is ever forked, so there is no child copy to wipe or keep.
    18, // MADV_WIPEONFORK
    19, // MADV_KEEPONFORK
];

/// Translates Linux `PROT_*` bits to a Windows page protection.
pub fn page_protection(prot: u32) -> PAGE_PROTECTION_FLAGS {
    let r = prot & PROT_READ != 0;
    let w = prot & PROT_WRITE != 0;
    let x = prot & PROT_EXEC != 0;
    match (r, w, x) {
        (false, false, false) => PAGE_NOACCESS,
        (true, false, false) => PAGE_READONLY,
        // Write implies read on both architectures.
        (_, true, false) => PAGE_READWRITE,
        // Execute implies read on x86_64; Windows offers no execute-only
        // protection that user code can rely on.
        (_, false, true) => PAGE_EXECUTE_READ,
        (_, true, true) => PAGE_EXECUTE_READWRITE,
    }
}

/// The protection of a view page: copy-on-write for writable private
/// mappings.
fn view_protection(prot: u32, shared: bool) -> PAGE_PROTECTION_FLAGS {
    match page_protection(prot) {
        p if shared => p,
        PAGE_READWRITE => PAGE_WRITECOPY,
        PAGE_EXECUTE_READWRITE => PAGE_EXECUTE_WRITECOPY,
        p => p,
    }
}

fn page_round_up(n: usize) -> Option<usize> {
    n.checked_add(PAGE_SIZE - 1).map(|v| v & !(PAGE_SIZE - 1))
}

fn is_page_aligned(n: usize) -> bool {
    n.is_multiple_of(PAGE_SIZE)
}

/// What backs a private allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Src {
    /// Anonymous memory.
    Anon,
    /// A copy of a file mapping (file id in [`AddressSpace::files`]).
    Copy(u32),
    /// Pages of a file mapping wholly past the end of the file: reserved
    /// and never accessible; an access raises `SIGBUS`.
    PastEof(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// One Windows placeholder, part of the reservation starting at
    /// `reservation`.
    Placeholder { reservation: usize },
    /// Part of the Windows private allocation starting at `alloc`.
    Mapped {
        alloc: usize,
        prot: u32,
        committed: bool,
        /// A read-only shared file mapping: `PROT_WRITE` is refused
        /// (`EACCES`).
        no_write: bool,
        src: Src,
        /// Committed on first touch ([`lazy`]); `committed` is unused.
        lazy: bool,
    },
    /// Part of the section view starting at `view`.
    View {
        view: usize,
        prot: u32,
        file: u32,
        /// Not a Linux mapping any more (unmapped, `PAGE_NOACCESS`).
        hidden: bool,
        /// A private page may have been written (made writable once).
        dirty: bool,
        /// The section cannot be written (a shared mapping of a read-only
        /// descriptor): `PROT_WRITE` is refused (`EACCES`).
        no_write: bool,
        /// The section was made without execute access.
        no_exec: bool,
    },
}

impl Kind {
    fn is_placeholder(&self) -> bool {
        matches!(self, Kind::Placeholder { .. })
    }

    /// A Linux mapping (not a placeholder or a hidden view page).
    fn is_mapping(&self) -> bool {
        match self {
            Kind::Placeholder { .. } => false,
            Kind::Mapped { .. } => true,
            Kind::View { hidden, .. } => !hidden,
        }
    }

    fn prot(&self) -> Option<u32> {
        match self {
            Kind::Mapped { prot, .. } | Kind::View { prot, .. } if self.is_mapping() => Some(*prot),
            _ => None,
        }
    }

    /// The file a span maps, if any.
    fn file(&self) -> Option<u32> {
        match *self {
            Kind::Mapped {
                src: Src::Copy(f) | Src::PastEof(f),
                ..
            } => Some(f),
            Kind::View { file, .. } => Some(file),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Span {
    end: usize,
    kind: Kind,
}

/// A piece of a queried range: owned by lx (a span) or not.
#[derive(Clone, Copy, Debug)]
enum Piece {
    Own {
        start: usize,
        end: usize,
        kind: Kind,
    },
    Foreign {
        start: usize,
        end: usize,
    },
}

/// The file of one file mapping (`mmap` call): file offset `off0` is at
/// address `addr0`.
#[derive(Clone, Debug)]
struct FileMap {
    file: Arc<OpenFile>,
    addr0: usize,
    off0: u64,
    shared: bool,
    /// (volume, file id), to find the views of a file.
    ident: (u64, u64),
}

impl FileMap {
    fn offset(&self, addr: usize) -> u64 {
        self.off0 + (addr - self.addr0) as u64
    }
}

/// The address-space table of one process (see the module documentation).
#[derive(Debug, Default)]
pub struct AddressSpace {
    /// Spans keyed by start address; they never overlap.
    spans: BTreeMap<usize, Span>,
    /// Reservations, start to end.
    reservations: BTreeMap<usize, usize>,
    /// Files of file mappings, by id.
    files: BTreeMap<u32, FileMap>,
    next_file: u32,
    /// Section views, start to end (page-rounded).
    views: BTreeMap<usize, usize>,
}

static SPACE: Mutex<AddressSpace> = Mutex::new(AddressSpace::new());

/// `MADV_DONTNEED` windows (decommitted, not yet recommitted) open now.
pub(crate) static DISCARDS_ACTIVE: AtomicU32 = AtomicU32::new(0);
/// `MADV_DONTNEED` windows closed so far.
pub(crate) static DISCARDS_DONE: AtomicU64 = AtomicU64::new(0);

/// Marks a decommit-recommit window for the signal layer's fault retry.
struct DiscardWindow;

impl DiscardWindow {
    fn open() -> Self {
        DISCARDS_ACTIVE.fetch_add(1, Ordering::SeqCst);
        DiscardWindow
    }
}

impl Drop for DiscardWindow {
    fn drop(&mut self) {
        DISCARDS_DONE.fetch_add(1, Ordering::SeqCst);
        DISCARDS_ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `mmap` on the process address space.
pub fn mmap(
    addr: usize,
    len: usize,
    prot: u32,
    flags: u32,
    fd: i32,
    offset: i64,
) -> SysResult<usize> {
    let a = if let Some(r) = crate::image::mmap(addr, len, prot, flags, fd, offset) {
        r?
    } else if flags & MAP_ANONYMOUS == 0 {
        map_file(None, addr, len, prot, flags, fd, offset)?
    } else if matches!(flags & MAP_TYPE, MAP_SHARED | MAP_SHARED_VALIDATE) {
        if !(offset as u64).is_multiple_of(PAGE_SIZE as u64) {
            return Err(Errno::EINVAL);
        }
        map_shared_anonymous(addr, len, prot, flags)?
    } else {
        lock(&SPACE).mmap(addr, len, prot, flags, fd, offset)?
    };
    name_mapping(a, len, flags, fd);
    if flags & MAP_FIXED != 0 {
        crate::stack::changed(a, a.saturating_add(len));
    }
    Ok(a)
}

/// Records the path of the file a new mapping shows, for `maps`.
fn name_mapping(a: usize, len: usize, flags: u32, fd: i32) {
    if let Some(l) = page_round_up(len) {
        clear_names(&mut lock(&NAMES), a, a + l);
        if flags & MAP_ANONYMOUS == 0
            && let Ok(f) = crate::fd::FDS.get(fd)
            && let Some(p) = f.ops().path()
        {
            lock(&NAMES).insert(a, (a + l, p));
        }
    }
}

/// `munmap(gap, addr - gap)` followed by the fixed file mapping
/// `mmap(addr, len, prot, flags, fd, offset)` (`MAP_FIXED` required), as
/// one step: no other thread can map anything in the gap in between.
///
/// An ELF loader leaves the pages between the 64 KiB block start `gap`
/// and a segment at `addr` unmapped this way, so that the segment can be
/// a view of the file whose hidden pages are the gap ([`file`]); with the
/// pages still mapped (for example a `PROT_NONE` reservation) the segment
/// would be a copy.
pub fn mmap_fixed_after_gap(
    gap: usize,
    addr: usize,
    len: usize,
    prot: u32,
    flags: u32,
    fd: i32,
    offset: i64,
) -> SysResult<usize> {
    if gap > addr
        || !is_page_aligned(gap)
        || flags & MAP_ANONYMOUS != 0
        || flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != MAP_FIXED
    {
        return Err(Errno::EINVAL);
    }
    if gap == addr || crate::image::touches(gap, addr.saturating_add(len)) {
        if gap < addr {
            munmap(gap, addr - gap)?;
        }
        return mmap(addr, len, prot, flags, fd, offset);
    }
    clear_names(&mut lock(&NAMES), gap, addr);
    let a = map_file(Some(gap), addr, len, prot, flags, fd, offset)?;
    name_mapping(a, len, flags, fd);
    Ok(a)
}

/// A file mapping: a section view of the file where Windows allows it,
/// a copy otherwise ([`file`]). `gap`: see [`mmap_fixed_after_gap`].
fn map_file(
    gap: Option<usize>,
    addr: usize,
    len: usize,
    prot: u32,
    flags: u32,
    fd: i32,
    offset: i64,
) -> SysResult<usize> {
    let shared = match flags & MAP_TYPE {
        MAP_PRIVATE => false,
        MAP_SHARED | MAP_SHARED_VALIDATE => true,
        _ => return Err(Errno::EINVAL),
    };
    if offset < 0 || !(offset as u64).is_multiple_of(PAGE_SIZE as u64) {
        return Err(Errno::EINVAL);
    }
    let file = crate::fd::FDS.get(fd)?;
    if let Some(r) = file
        .ops()
        .device_mmap(&file, addr, len, prot, flags, offset)
    {
        if r.is_ok()
            && let Some(g) = gap
        {
            lock(&SPACE).munmap(g, addr - g)?;
        }
        return r;
    }
    use crate::linux::fcntl::{O_RDONLY, O_RDWR};
    if !matches!(file.access(), O_RDONLY | O_RDWR) {
        return Err(Errno::EACCES);
    }
    if !file.ops().mappable() {
        return Err(Errno::ENODEV);
    }
    if shared && prot & PROT_WRITE != 0 && file.access() != O_RDWR {
        return Err(Errno::EACCES);
    }
    if let Some(s) = file.downcast::<crate::shm::Shm>() {
        s.check_map(prot, shared)?;
    }
    file::map(file, gap, addr, len, prot, flags, offset as u64, shared)
}

/// A shared anonymous mapping: a view of a new shared memory object
/// ([`crate::shm`]) of the mapping's size.
fn map_shared_anonymous(addr: usize, len: usize, prot: u32, flags: u32) -> SysResult<usize> {
    let len_p = match page_round_up(len) {
        Some(0) | None => return Err(Errno::EINVAL),
        Some(l) if l > USER_END => return Err(Errno::ENOMEM),
        Some(l) => l,
    };
    if flags & MAP_HUGETLB != 0 {
        return Err(Errno::ENOMEM);
    }
    let shm = crate::shm::Shm::anonymous(len_p as u64)?;
    shm.check_map(prot, true)?;
    let file = Arc::new(crate::fd::OpenFile::new(
        Box::new(shm),
        crate::linux::fcntl::O_RDWR,
    ));
    file::map(file, None, addr, len, prot, flags & !MAP_ANONYMOUS, 0, true)
}

/// Anonymous memory outside the boot image region, for the parts of a
/// request that straddle it ([`crate::image`]).
pub(crate) fn mmap_plain(addr: usize, len: usize, prot: u32, flags: u32) -> SysResult<usize> {
    lock(&SPACE).mmap(addr, len, prot, flags, -1, 0)
}

pub(crate) fn munmap_plain(addr: usize, len: usize) -> SysResult<()> {
    lock(&SPACE).munmap(addr, len)
}

/// Runs `f` on the parts of `[addr, addr+len)` outside the boot image
/// region after `image` handled the part inside it, or on the whole range
/// when it does not touch the region.
fn split_by_image(
    addr: usize,
    len: usize,
    image: impl FnOnce(usize, usize) -> Option<SysResult<Vec<(usize, usize)>>>,
    mut f: impl FnMut(usize, usize) -> SysResult<()>,
) -> SysResult<()> {
    let Ok((start, end)) = check_range(addr, len) else {
        return f(addr, len);
    };
    if start == end {
        return f(addr, len);
    }
    match image(start, end) {
        None => f(addr, len),
        Some(r) => {
            for (s, e) in r? {
                f(s, e - s)?;
            }
            Ok(())
        }
    }
}

/// `munmap` on the process address space.
pub fn munmap(addr: usize, len: usize) -> SysResult<()> {
    split_by_image(addr, len, crate::image::munmap, |a, l| {
        lock(&SPACE).munmap(a, l)
    })?;
    if let Some(l) = page_round_up(len) {
        clear_names(&mut lock(&NAMES), addr, addr.saturating_add(l));
    }
    crate::stack::changed(addr, addr.saturating_add(len));
    Ok(())
}

/// `mprotect` on the process address space.
pub fn mprotect(addr: usize, len: usize, prot: u32) -> SysResult<()> {
    split_by_image(
        addr,
        len,
        |s, e| crate::image::mprotect(s, e, prot),
        |a, l| lock(&SPACE).mprotect(a, l, prot),
    )?;
    crate::stack::changed(addr, addr.saturating_add(len));
    Ok(())
}

/// `mremap` flags.
pub const MREMAP_MAYMOVE: u32 = 1;
pub const MREMAP_FIXED: u32 = 2;

/// `mremap`: shrinking unmaps the tail; growing extends in place when the
/// pages after the mapping are free (anonymous memory), otherwise (with
/// `MREMAP_MAYMOVE`) maps a new range with the same protection and
/// contents and unmaps the old one. A file mapping that grows or moves is
/// mapped again from its file, with the old range's private changes
/// copied. `MREMAP_FIXED` and `MREMAP_DONTUNMAP` are not supported
/// (`EINVAL`).
pub fn mremap(addr: usize, old_len: usize, new_len: usize, flags: u32) -> SysResult<usize> {
    if flags & !MREMAP_MAYMOVE != 0 || !is_page_aligned(addr) {
        return Err(Errno::EINVAL);
    }
    if crate::image::touches(addr, addr.saturating_add(old_len.max(1))) {
        // The boot image region cannot be moved or grown.
        return Err(Errno::EINVAL);
    }
    let old = page_round_up(old_len).ok_or(Errno::EINVAL)?;
    let new = match page_round_up(new_len) {
        Some(0) | None => return Err(Errno::EINVAL),
        Some(n) => n,
    };
    let mut s = lock(&SPACE);
    if old == 0 {
        // Duplicating a shared mapping; lx does not.
        return Err(Errno::EINVAL);
    }
    let prot = s.protection_of(addr, old).ok_or(Errno::EFAULT)?;
    if new <= old {
        if new < old {
            s.munmap(addr + new, old - new)?;
        }
        return Ok(addr);
    }
    if let Some((fm, shared)) = s.file_of(addr, old) {
        drop(s);
        if flags & MREMAP_MAYMOVE == 0 {
            return Err(Errno::ENOMEM);
        }
        return file::remap(fm, shared, addr, old, new, prot);
    }
    let tail = addr.checked_add(old).ok_or(Errno::ENOMEM)?;
    // Grown or moved memory stays lazy if the mapping was.
    let lazy_old = s.is_lazy_at(tail - PAGE_SIZE);
    let anon = MAP_PRIVATE | MAP_ANONYMOUS | if lazy_old { MAP_NORESERVE } else { 0 };
    if s.mmap(tail, new - old, prot, anon | MAP_FIXED_NOREPLACE, -1, 0)
        .is_ok()
    {
        return Ok(addr);
    }
    if flags & MREMAP_MAYMOVE == 0 {
        return Err(Errno::ENOMEM);
    }
    let to = s.mmap(0, new, PROT_READ | PROT_WRITE, anon, -1, 0)?;
    if prot & PROT_READ == 0 {
        // Unreadable pages cannot be copied without changing them.
        let _ = s.munmap(to, new);
        return Err(Errno::EFAULT);
    }
    // Only committed pages hold data: the reserved pages of a lazy mapping
    // read as zero, as the new mapping's do, and stay untouched.
    let runs = if lazy_old {
        lazy::committed_runs(addr, tail)
    } else {
        vec![(addr, tail)]
    };
    for (a, e) in runs {
        // SAFETY: both ranges are lx mappings held under the address-space
        // lock; the old one is readable and `old` bytes long, the new one
        // is writable and longer. Lazy pages of the new one are committed
        // by the first-touch handler, which does not take this lock.
        unsafe {
            core::ptr::copy_nonoverlapping(a as *const u8, (to + (a - addr)) as *mut u8, e - a)
        };
    }
    if prot != PROT_READ | PROT_WRITE {
        s.mprotect(to, new, prot)?;
    }
    s.munmap(addr, old)?;
    Ok(to)
}

/// Names of mappings for `/proc/self/maps` (start -> (end, name)).
static NAMES: Mutex<BTreeMap<usize, (usize, Vec<u8>)>> = Mutex::new(BTreeMap::new());

/// Names `[addr, addr+len)` (`prctl(PR_SET_VMA_ANON_NAME)`, file paths).
/// An empty name removes it.
pub fn set_name(addr: usize, len: usize, name: &[u8]) -> SysResult<()> {
    let (start, end) = check_range(addr, len)?;
    if lock(&SPACE).require_mapped(start, end).is_err() {
        return Err(Errno::ENOMEM);
    }
    let mut n = lock(&NAMES);
    clear_names(&mut n, start, end);
    if !name.is_empty() {
        n.insert(start, (end, name.to_vec()));
    }
    Ok(())
}

/// Removes names in `[start, end)`, cutting names that overlap it.
fn clear_names(n: &mut BTreeMap<usize, (usize, Vec<u8>)>, start: usize, end: usize) {
    let hit: Vec<usize> = n
        .range(..end)
        .filter(|(_, (e, _))| *e > start)
        .map(|(s, _)| *s)
        .collect();
    for s in hit {
        let (e, name) = n.remove(&s).expect("present");
        if s < start {
            n.insert(s, (start, name.clone()));
        }
        if e > end {
            n.insert(end, (e, name));
        }
    }
}

/// A line of `/proc/self/maps`.
struct MapLine {
    start: usize,
    end: usize,
    prot: u32,
    shared: bool,
    /// The file offset of `start`.
    offset: Option<u64>,
    name: Option<Vec<u8>>,
}

impl MapLine {
    fn write(&self, out: &mut String) {
        let p = |bit: u32, c: char| if self.prot & bit != 0 { c } else { '-' };
        out.push_str(&format!(
            "{:08x}-{:08x} {}{}{}{} {:08x} 00:00 0",
            self.start,
            self.end,
            p(PROT_READ, 'r'),
            p(PROT_WRITE, 'w'),
            p(PROT_EXEC, 'x'),
            if self.shared { 's' } else { 'p' },
            self.offset.unwrap_or(0),
        ));
        if let Some(n) = &self.name {
            out.push_str("                          ");
            out.push_str(&String::from_utf8_lossy(n));
        }
        out.push('\n');
    }
}

/// `/proc/self/maps` for lx's mappings.
pub fn maps() -> Vec<u8> {
    let mut out = String::new();
    for l in map_lines() {
        l.write(&mut out);
    }
    out.into_bytes()
}

/// `/proc/self/smaps` for lx's mappings, or with `rollup` the sum of them
/// (`smaps_rollup`), from what Windows says of each page
/// ([`crate::sys::sysinfo::usage`]).
///
/// Windows does not tell a process which of its pages were written. A page
/// of its own (written memory, or a changed page of a file) counts as
/// dirty, as nothing else holds its content; so do the pages of shared
/// memory. A page of a file as it is on disk is clean. Pages in the page
/// file are not counted as swapped out: Windows does not tell those either.
pub fn smaps(rollup: bool) -> Vec<u8> {
    let mut out = String::new();
    let mut all = crate::sys::sysinfo::Usage::default();
    let lines = map_lines();
    for l in &lines {
        let u = crate::sys::sysinfo::usage(l.start, l.end);
        if rollup {
            all.add(&u);
        } else {
            l.write(&mut out);
            write_usage(&mut out, Some(l.end - l.start), &u, l.shared);
        }
    }
    if rollup {
        let (start, end) = match (lines.first(), lines.last()) {
            (Some(a), Some(b)) => (a.start, b.end),
            _ => (0, 0),
        };
        out.push_str(&format!(
            "{start:08x}-{end:08x} ---p 00000000 00:00 0                          [rollup]\n"
        ));
        write_usage(&mut out, None, &all, false);
    }
    out.into_bytes()
}

fn write_usage(
    out: &mut String,
    size: Option<usize>,
    u: &crate::sys::sysinfo::Usage,
    shared: bool,
) {
    let mut kb = |name: &str, bytes: u64| {
        out.push_str(&format!(
            "{:<16}{:>8} kB\n",
            format!("{name}:"),
            bytes / 1024
        ));
    };
    if let Some(s) = size {
        kb("Size", s as u64);
        kb("KernelPageSize", PAGE_SIZE as u64);
        kb("MMUPageSize", PAGE_SIZE as u64);
    }
    let dirty = |bytes: u64| if shared { (0, bytes) } else { (bytes, 0) };
    let (shared_clean, shared_dirty) = dirty(u.shared);
    let (single_clean, single_dirty) = dirty(u.single);
    kb("Rss", u.private + u.single + u.shared);
    kb("Pss", u.private + u.single + u.shared_part);
    kb("Shared_Clean", shared_clean);
    kb("Shared_Dirty", shared_dirty);
    kb("Private_Clean", single_clean);
    kb("Private_Dirty", u.private + single_dirty);
    kb("Referenced", u.private + u.single + u.shared);
    kb("Anonymous", u.private);
    kb("Swap", 0);
    kb("SwapPss", 0);
}

/// lx's mappings: one line per run of pages with the same protection,
/// sharing, file offset and name.
fn map_lines() -> Vec<MapLine> {
    // The region lock is taken before (never while holding) the table lock.
    let image = crate::image::mapped_runs();
    let s = lock(&SPACE);
    let names = lock(&NAMES);
    let name_at = |a: usize| {
        names
            .range(..=a)
            .next_back()
            .filter(|(_, (e, _))| *e > a)
            .map(|(_, (_, n))| n.clone())
    };
    let mut lines: Vec<MapLine> = Vec::new();
    // (start, end, protection, file of the span); the boot image region's
    // runs have no lx file.
    let mut all: Vec<(usize, usize, u32, Option<&FileMap>)> = s
        .spans
        .iter()
        .filter_map(|(&start, span)| {
            let prot = span.kind.prot()?;
            let fm = span.kind.file().and_then(|f| s.files.get(&f));
            Some((start, span.end, prot, fm))
        })
        .chain(image.into_iter().map(|(a, b, p)| (a, b, p, None)))
        .collect();
    all.sort_unstable_by_key(|x| x.0);
    for (start, span_end, prot, fm) in all {
        let shared = fm.is_some_and(|f| f.shared);
        // Split at name boundaries inside the span.
        let mut cuts = vec![start, span_end];
        for (&ns, (ne, _)) in names.range(start..span_end) {
            cuts.push(ns);
            cuts.push((*ne).min(span_end));
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let name = name_at(a);
            let off = fm.map(|f| f.offset(a));
            match lines.last_mut() {
                Some(l)
                    if l.end == a
                        && l.prot == prot
                        && l.shared == shared
                        && l.offset.map(|o| o + (a - l.start) as u64) == off
                        && l.name == name =>
                {
                    l.end = b
                }
                _ => lines.push(MapLine {
                    start: a,
                    end: b,
                    prot,
                    shared,
                    offset: off,
                    name,
                }),
            }
        }
    }
    lines
}

/// The table for the signal layer: waits a little for another thread to
/// release it, but never blocks (the faulting thread may hold it itself).
fn try_space() -> Option<std::sync::MutexGuard<'static, AddressSpace>> {
    for _ in 0..1000 {
        match SPACE.try_lock() {
            Ok(g) => return Some(g),
            Err(std::sync::TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => std::thread::yield_now(),
        }
    }
    None
}

/// The table, waited for; with `now` only a little, as [`try_space`].
fn space(now: bool) -> Option<std::sync::MutexGuard<'static, AddressSpace>> {
    if now { try_space() } else { Some(lock(&SPACE)) }
}

/// Keeps the table in use, as a thread that maps memory does.
#[cfg(test)]
pub(crate) fn hold_table() -> impl Drop {
    lock(&SPACE)
}

/// How the signal layer reports a fault at an lx address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// Not mapped (`SEGV_MAPERR`).
    Unmapped,
    /// Mapped, without the access (`SEGV_ACCERR`).
    Mapped,
    /// A file mapping's page past the end of the file (`SIGBUS`).
    PastEof,
}

/// What a fault at `addr` means, if lx owns `addr` (`None` also when the
/// table is busy, as it can be when a fault happens while it is locked).
pub fn fault_kind(addr: usize) -> Option<FaultKind> {
    // Windows reports a general protection fault (a non-canonical address)
    // at address usize::MAX; no mapping is there.
    let Some(end) = addr.checked_add(1) else {
        return Some(FaultKind::Unmapped);
    };
    let s = try_space()?;
    // Looked up without an allocation: the caller is the exception handler,
    // on the faulting stack.
    let (_, span) = s.spans.range(..end).next_back()?;
    if span.end <= addr {
        return None;
    }
    Some(match &span.kind {
        Kind::Mapped {
            src: Src::PastEof(_),
            ..
        } => FaultKind::PastEof,
        kind if kind.is_mapping() => FaultKind::Mapped,
        _ => FaultKind::Unmapped,
    })
}

/// Whether lx has a mapping at `addr` (`None` if the table is busy).
pub fn is_mapped(addr: usize) -> Option<bool> {
    let s = try_space()?;
    Some(matches!(
        s.pieces(addr, addr + 1).first(),
        Some(Piece::Own { kind, .. }) if kind.is_mapping()
    ))
}

/// Whether `addr` lies in memory that another process may have mapped too:
/// a shared mapping of a file or a shared memory object. A shared anonymous
/// mapping is this process's alone (there is no `fork`).
pub fn is_shared(addr: usize) -> bool {
    let s = lock(&SPACE);
    let Some((_, span)) = s.spans.range(..=addr).next_back() else {
        return false;
    };
    span.end > addr
        && span.kind.is_mapping()
        && span
            .kind
            .file()
            .and_then(|f| s.files.get(&f))
            .is_some_and(|f| {
                f.shared
                    && f.file
                        .downcast::<crate::shm::Shm>()
                        .is_none_or(|m| m.kind() != crate::shm::Kind::Anon)
            })
}

/// Whether every page of `[start, end)` is mapped (for `mincore`): an lx
/// mapping, or memory lx does not own that is not free (one query per
/// Windows region, not per page).
pub fn is_range_mapped(start: usize, end: usize) -> bool {
    lock(&SPACE).pieces(start, end).iter().all(|p| match p {
        Piece::Own { kind, .. } => kind.is_mapping(),
        Piece::Foreign { start, end } => {
            region_all(*start, *end, |r| r.state.0 != 0x10000 /* MEM_FREE */)
        }
    })
}

/// `madvise` on the process address space.
pub fn madvise(addr: usize, len: usize, advice: i32) -> SysResult<()> {
    let discard = match advice {
        MADV_DONTNEED | MADV_FREE => true,
        a if MADV_HINTS.contains(&a) => false,
        _ => return Err(Errno::EINVAL),
    };
    split_by_image(
        addr,
        len,
        |s, e| crate::image::madvise(s, e, discard),
        |a, l| lock(&SPACE).madvise(a, l, advice),
    )?;
    if discard {
        crate::stack::changed(addr, addr.saturating_add(len));
    }
    Ok(())
}

/// Whether a private anonymous mapping of `len` bytes made with `flags` is
/// committed on first touch ([`lazy`]).
fn wants_lazy(len: usize, flags: u32) -> bool {
    let eager = MAP_STACK | MAP_GROWSDOWN | MAP_POPULATE | MAP_LOCKED;
    flags & eager == 0 && (len >= lazy::LAZY_MIN || flags & MAP_NORESERVE != 0)
}

/// Set by [`commit_new_mappings_at_once`].
static AT_ONCE: AtomicBool = AtomicBool::new(false);

/// From now on a new mapping is committed when it is made, for a process
/// with code that runs on stacks of its own: Go's goroutines have a few KiB
/// each in the runtime's heap. A first touch raises an exception, whose
/// record Windows writes below the stack pointer, and there is no room for
/// it (ADR 0143). lx cannot tell such a stack from other memory.
///
/// Mappings made with `MAP_NORESERVE`, and those Windows has too little
/// memory for, are still committed on first touch.
pub fn commit_new_mappings_at_once() {
    AT_ONCE.store(true, Ordering::Relaxed);
}

/// What Windows has at `addr` and in the regions next to it, one line
/// each, for the report of a fault: whether an access ran past the end of
/// memory, into a hole or against a protection. Takes no lock of the
/// address space: the faulting thread may hold it.
pub fn around(addr: usize) -> Vec<String> {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_FREE};
    let line = |name: &str, r: &os::Region| {
        let state = if r.state == MEM_COMMIT {
            format!("committed, protection {:#x}", r.protect.0)
        } else if r.state == MEM_FREE {
            "free".to_string()
        } else {
            "reserved".to_string()
        };
        let mut s = format!("{name} {:#x}+{:#x} {state}", r.base, r.size);
        if r.state != MEM_FREE {
            s.push_str(&format!(", allocation {:#x}", r.alloc));
        }
        s
    };
    let Some(at) = os::query(addr) else {
        return vec![format!("memory at {addr:#x}: outside the address space")];
    };
    let mut out = Vec::new();
    if let Some(r) = at.base.checked_sub(1).and_then(os::query) {
        out.push(line("memory before:", &r));
    }
    let mut here = line("memory at the address:", &at);
    if let Some((s, e, prot)) = lazy::range_at(addr) {
        here.push_str(&format!(
            ", committed on first touch {s:#x}-{e:#x} protection {prot}"
        ));
    }
    out.push(here);
    if let Some(r) = at.base.checked_add(at.size).and_then(os::query) {
        out.push(line("memory after:", &r));
    }
    out
}

/// Commits in full the lazy memory a thread's stack lies in: the run of
/// lazy, accessible anonymous mappings around the address just below
/// `top`, the first byte the stack uses. Windows writes the exception
/// record of a fault onto the faulting thread's stack and cannot fault in
/// a page of it then, so a stack must never be lazy. The thread runtime
/// calls it before a thread starts on a stack it was given (`clone`), and
/// `sigaltstack` for a signal stack. Memory that is not lazy is left as
/// it is. `ENOMEM` when Windows cannot commit the pages.
pub fn commit_stack(top: usize) -> SysResult<()> {
    let Some(probe) = top.checked_sub(1) else {
        return Ok(());
    };
    let mut s = lock(&SPACE);
    match s.lazy_run(probe) {
        Some((start, end)) => s.commit_lazy(start, end),
        None => Ok(()),
    }
}

/// The extent `[start, end)` of the stack around `addr`, as Linux sees it:
/// the run of adjacent accessible mappings lx owns that contains `addr`,
/// bounded by a `PROT_NONE` guard or a gap. `None` when lx does not own
/// the page at `addr`.
///
/// The thread runtime describes a guest stack to Windows with it (the TEB
/// stack bounds). Windows allocations cannot serve for that: a mapping
/// made over placeholders that earlier unmaps split (thread stacks freed
/// and mapped again) is several Windows allocations, so the allocation
/// that holds the top of a stack can be a few pages long.
pub fn stack_region(addr: usize) -> Option<(usize, usize)> {
    lock(&SPACE).accessible_run(addr)
}

/// The table was in use.
#[derive(Debug)]
pub(crate) struct Busy;

/// [`stack_region`]. `now` is for the exception handling, which may run while
/// another thread, or this one, holds the table: it does not wait for it.
pub(crate) fn stack_region_or_busy(addr: usize, now: bool) -> Result<Option<(usize, usize)>, Busy> {
    Ok(space(now).ok_or(Busy)?.accessible_run(addr))
}

/// The protection of armed guard pages ([`crate::stack`]): the first access
/// raises an exception and opens the page.
const ARMED: PAGE_PROTECTION_FLAGS = PAGE_PROTECTION_FLAGS(PAGE_READWRITE.0 | PAGE_GUARD.0);

/// Arms the guard below a stack that starts at `stack`: the `PROT_NONE`
/// anonymous pages directly below it, at most [`crate::stack::MAX_ZONE`].
/// They are committed with [`ARMED`]; the table still says `PROT_NONE`.
/// Returns their extent, `None` when there are none or Windows cannot commit
/// them. With `clear`, their contents are discarded first; `now` as for
/// [`stack_region_or_busy`].
pub(crate) fn arm_guard(
    stack: usize,
    clear: bool,
    now: bool,
) -> Result<Option<(usize, usize)>, Busy> {
    let mut s = space(now).ok_or(Busy)?;
    let parts = s.guard_below(stack);
    let Some(&(lo, ..)) = parts.last() else {
        return Ok(None);
    };
    if os::query(lo).is_some_and(|l| os::query(stack - 1).is_some_and(|h| h.alloc != l.alloc)) {
        s.join_guard(lo, stack, clear);
    }
    for &(a, e, _) in &parts {
        if clear {
            let _ = os::decommit(a, e - a);
        }
        if os::commit(a, e - a, ARMED).is_err() {
            drop(s);
            disarm_guard(lo, stack);
            return Ok(None);
        }
    }
    Ok(Some((lo, stack)))
}

/// The armed pages of `[lo, hi)` become what the table says again: reserved
/// or inaccessible ones.
pub(crate) fn disarm_guard(lo: usize, hi: usize) {
    let s = lock(&SPACE);
    for (a, e, committed) in s.guard_below(hi) {
        if a < lo {
            continue;
        }
        let _ = if committed {
            os::protect(a, e - a, PAGE_NOACCESS)
        } else {
            os::decommit(a, e - a)
        };
    }
}

/// Whether the pages of a guard hold only zeros. Committed ones are readable
/// afterwards; the caller arms them.
fn is_zero(lo: usize, hi: usize) -> bool {
    let mut page = [0u8; PAGE_SIZE];
    (lo..hi).step_by(PAGE_SIZE).all(|a| {
        os::query(a).is_some_and(|q| q.state != MEM_COMMIT)
            || os::protect(a, PAGE_SIZE, PAGE_READWRITE).is_ok()
                && os::read_own(a, &mut page)
                && page.iter().all(|b| *b == 0)
    })
}

/// Arms the committed pages `[lo, hi)` again after an access opened them,
/// without the table (the caller handles an exception).
pub(crate) fn arm_pages(lo: usize, hi: usize) {
    protect_committed(lo, hi, ARMED);
}

/// Opens the committed pages `[lo, hi)` of a guard, as an access to each
/// would.
pub(crate) fn open_pages(lo: usize, hi: usize) {
    protect_committed(lo, hi, PAGE_READWRITE);
}

fn protect_committed(lo: usize, hi: usize, protection: PAGE_PROTECTION_FLAGS) {
    let mut a = lo;
    while a < hi {
        // A protection change must stay inside one Windows allocation, as a
        // region does.
        let Some(q) = os::query(a) else {
            return;
        };
        let e = (q.base + q.size).min(hi);
        if q.state == MEM_COMMIT {
            let _ = os::protect(a, e - a, protection);
        }
        a = e;
    }
}

/// Whether the page at `addr` is committed and takes any access.
pub(crate) fn is_open(addr: usize) -> bool {
    os::query(addr).is_some_and(|q| q.state == MEM_COMMIT && q.protect == PAGE_READWRITE)
}

#[cfg(test)]
pub(crate) fn is_armed(q: &os::Region) -> bool {
    q.state == MEM_COMMIT && q.protect == ARMED
}

/// Whether the guest mapped `addr` with `PROT_NONE` (false when the table is
/// in use).
pub(crate) fn is_prot_none(addr: usize) -> bool {
    let Some(s) = try_space() else {
        return false;
    };
    s.spans
        .range(..=addr)
        .next_back()
        .is_some_and(|(_, sp)| addr < sp.end && sp.kind.prot() == Some(PROT_NONE))
}

/// [`commit_stack`] for a signal stack `[sp, sp+size)`: its lazy pages.
pub(crate) fn commit_signal_stack(sp: usize, size: usize) -> SysResult<()> {
    let start = sp & !(PAGE_SIZE - 1);
    let end = sp
        .checked_add(size)
        .and_then(page_round_up)
        .ok_or(Errno::ENOMEM)?;
    lock(&SPACE).commit_lazy(start, end)
}

impl AddressSpace {
    pub const fn new() -> Self {
        Self {
            spans: BTreeMap::new(),
            reservations: BTreeMap::new(),
            files: BTreeMap::new(),
            next_file: 1,
            views: BTreeMap::new(),
        }
    }

    pub fn mmap(
        &mut self,
        addr: usize,
        len: usize,
        prot: u32,
        flags: u32,
        _fd: i32,
        offset: i64,
    ) -> SysResult<usize> {
        if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC | PROT_SEM) != 0 {
            return Err(Errno::EINVAL);
        }
        if !(offset as u64).is_multiple_of(PAGE_SIZE as u64) {
            return Err(Errno::EINVAL);
        }
        let len = match page_round_up(len) {
            Some(0) | None => return Err(Errno::EINVAL),
            Some(l) if l > USER_END => return Err(Errno::ENOMEM),
            Some(l) => l,
        };
        match flags & MAP_TYPE {
            MAP_PRIVATE => {}
            // Shared anonymous memory is a view of a section
            // (`map_shared_anonymous`), not a table allocation.
            MAP_SHARED | MAP_SHARED_VALIDATE => return Err(Errno::ENOSYS),
            _ => return Err(Errno::EINVAL),
        }
        if flags & MAP_ANONYMOUS == 0 {
            // File mappings go through `map_file`.
            return Err(Errno::EINVAL);
        }
        if flags & MAP_HUGETLB != 0 || cfg!(target_arch = "x86_64") && flags & MAP_32BIT != 0 {
            return Err(Errno::ENOMEM);
        }
        let lazy = wants_lazy(len, flags);
        let at_once = lazy && flags & MAP_NORESERVE == 0 && AT_ONCE.load(Ordering::Relaxed);
        match self.map_private(addr, len, prot, flags, Src::Anon, lazy && !at_once) {
            Err(Errno::ENOMEM) if at_once => {
                self.map_private(addr, len, prot, flags, Src::Anon, true)
            }
            r => r,
        }
    }

    /// Maps `len` (page-rounded) bytes of private memory: at `addr` with
    /// `MAP_FIXED`/`MAP_FIXED_NOREPLACE`, at the hint when it is free, or
    /// anywhere. `lazy`: committed on first touch.
    fn map_private(
        &mut self,
        addr: usize,
        len: usize,
        prot: u32,
        flags: u32,
        src: Src,
        lazy: bool,
    ) -> SysResult<usize> {
        let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
        if fixed {
            let end = check_fixed(addr, len)?;
            let noreplace = flags & MAP_FIXED_NOREPLACE != 0;
            self.prepare_fixed(addr, end, noreplace)?;
            if let Err(e) = self.map_placeholders(addr, end, prot, src, lazy) {
                let _ = self.unmap_range(addr, end);
                self.collect_reservations(addr, end);
                return Err(e);
            }
            return Ok(addr);
        }

        // A hint is used when the range is free, as on Linux.
        let hint = addr & !(PAGE_SIZE - 1);
        if hint >= MIN_ADDR
            && let Some(end) = hint.checked_add(len)
            && end <= USER_END
            && self.prepare_fixed(hint, end, true).is_ok()
        {
            if self.map_placeholders(hint, end, prot, src, lazy).is_ok() {
                return Ok(hint);
            }
            let _ = self.unmap_range(hint, end);
            self.collect_reservations(hint, end);
        }

        // Mappings of 64 KiB or more start on a 64 KiB boundary, so that
        // file views can later be mapped into them at matching offsets.
        let align = if len >= GRANULARITY {
            GRANULARITY
        } else {
            PAGE_SIZE
        };
        let start = match self.find_free(len, align) {
            Some(s) => s,
            None => self.new_reservation(None, len.next_multiple_of(GRANULARITY))?,
        };
        if let Err(e) = self.map_placeholders(start, start + len, prot, src, lazy) {
            let _ = self.unmap_range(start, start + len);
            self.collect_reservations(start, start + len);
            return Err(e);
        }
        Ok(start)
    }

    pub fn munmap(&mut self, addr: usize, len: usize) -> SysResult<()> {
        let (start, end) = check_range(addr, len)?;
        if start == end {
            return Err(Errno::EINVAL);
        }
        for p in self.pieces(start, end) {
            if let Piece::Foreign { start, end } = p
                && !is_free(start, end)
            {
                return Err(Errno::EINVAL);
            }
        }
        let r = self.unmap_range(start, end);
        self.collect_reservations(start, end);
        r
    }

    pub fn mprotect(&mut self, addr: usize, len: usize, prot: u32) -> SysResult<()> {
        if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC | PROT_SEM) != 0 {
            // PROT_GROWSDOWN/PROT_GROWSUP need a grows-down mapping, which
            // lx does not create.
            return Err(Errno::EINVAL);
        }
        let (start, end) = check_range(addr, len)?;
        let mut pieces = self.require_mapped(start, end)?;
        let no_write = |k: &Kind| {
            matches!(
                k,
                Kind::Mapped { no_write: true, .. } | Kind::View { no_write: true, .. }
            )
        };
        if prot & PROT_WRITE != 0
            && pieces
                .iter()
                .any(|p| matches!(p, Piece::Own { kind, .. } if no_write(kind)))
        {
            return Err(Errno::EACCES);
        }
        if prot & PROT_EXEC != 0 {
            // A view of a section without execute access cannot become
            // executable: it becomes a copy first.
            let views: Vec<usize> = pieces
                .iter()
                .filter_map(|p| match p {
                    Piece::Own {
                        kind:
                            Kind::View {
                                view,
                                no_exec: true,
                                ..
                            },
                        ..
                    } => Some(*view),
                    _ => None,
                })
                .collect();
            if !views.is_empty() {
                for v in views {
                    self.materialize(v)?;
                }
                pieces = self.require_mapped(start, end)?;
            }
        }
        let page_prot = page_protection(prot);
        for p in pieces {
            match p {
                Piece::Own { start, end, kind } => {
                    self.split_at(start)?;
                    self.split_at(end)?;
                    match kind {
                        Kind::Mapped {
                            src: Src::PastEof(_),
                            ..
                        } => {}
                        Kind::Mapped { lazy: true, .. } => lazy::protect(start, end, prot)?,
                        Kind::Mapped { committed, .. } => {
                            let make_accessible = prot != PROT_NONE && !committed;
                            if make_accessible {
                                os::commit(start, end - start, page_prot)?;
                            } else if committed {
                                os::protect(start, end - start, page_prot)?;
                            }
                        }
                        Kind::View { file, .. } => {
                            let shared = self.files.get(&file).is_some_and(|f| f.shared);
                            os::protect(start, end - start, view_protection(prot, shared))?;
                        }
                        Kind::Placeholder { .. } => {
                            unreachable!("require_mapped returned a placeholder")
                        }
                    }
                    self.update(start, end, |k| match k {
                        Kind::Mapped {
                            prot: p,
                            committed,
                            src,
                            lazy,
                            ..
                        } => {
                            *p = prot;
                            if !matches!(src, Src::PastEof(_)) && !*lazy {
                                *committed |= prot != PROT_NONE;
                            }
                        }
                        Kind::View { prot: p, dirty, .. } => {
                            *p = prot;
                            *dirty |= prot & PROT_WRITE != 0;
                        }
                        Kind::Placeholder { .. } => {}
                    });
                }
                Piece::Foreign { start, end } => os::protect(start, end - start, page_prot)?,
            }
        }
        self.merge_around(start, end);
        Ok(())
    }

    pub fn madvise(&mut self, addr: usize, len: usize, advice: i32) -> SysResult<()> {
        let (start, end) = check_range(addr, len)?;
        let discard = match advice {
            MADV_DONTNEED | MADV_FREE => true,
            a if MADV_HINTS.contains(&a) => false,
            _ => return Err(Errno::EINVAL),
        };
        let pieces = self.require_mapped(start, end)?;
        if !discard {
            return Ok(());
        }
        // Check everything before changing anything.
        if pieces.iter().any(|p| matches!(p, Piece::Foreign { .. })) {
            // Not lx's memory; zero-filling it is not possible.
            return Err(Errno::EINVAL);
        }
        if advice == MADV_FREE
            && pieces.iter().any(|p| {
                !matches!(
                    p,
                    Piece::Own {
                        kind: Kind::Mapped { src: Src::Anon, .. },
                        ..
                    }
                )
            })
        {
            // Linux takes MADV_FREE for private anonymous memory only.
            return Err(Errno::EINVAL);
        }
        for p in pieces {
            let Piece::Own { start, end, kind } = p else {
                continue;
            };
            match kind {
                Kind::Mapped {
                    src: Src::Anon,
                    lazy: true,
                    ..
                } => lazy::discard(start, end)?,
                Kind::Mapped {
                    prot,
                    committed,
                    src: Src::Anon,
                    ..
                } => {
                    if !committed {
                        continue;
                    }
                    let _window = DiscardWindow::open();
                    os::decommit(start, end - start)?;
                    if prot == PROT_NONE {
                        // Stays reserved; the next mprotect commits zero
                        // pages.
                        self.split_at(start)?;
                        self.split_at(end)?;
                        self.update(start, end, |k| {
                            if let Kind::Mapped { committed, .. } = k {
                                *committed = false;
                            }
                        });
                    } else {
                        os::commit(start, end - start, page_protection(prot))?;
                    }
                }
                // File pages go back to the file's contents.
                _ => self.discard_file_pages(start, end, kind)?,
            }
        }
        self.merge_around(start, end);
        Ok(())
    }

    /// Marks the mapped spans of `[start, end)` as read-only shared file
    /// mappings.
    fn set_no_write(&mut self, start: usize, end: usize) {
        self.update(start, end, |k| {
            if let Kind::Mapped { no_write, .. } = k {
                *no_write = true;
            }
        });
    }

    /// Whether `[addr, addr+len)` is entirely mapped by lx, and with what
    /// protection if it is uniform. For tests and diagnostics.
    pub fn protection_of(&self, addr: usize, len: usize) -> Option<u32> {
        let mut prot = None;
        for p in self.pieces(addr, addr + len) {
            match p {
                Piece::Own { kind, .. } => {
                    let q = kind.prot()?;
                    if prot.is_some_and(|p| p != q) {
                        return None;
                    }
                    prot = Some(q);
                }
                _ => return None,
            }
        }
        prot
    }

    /// The file mapping `[addr, addr+len)` belongs to, if it is one file
    /// mapping (for `mremap`): its file at `addr` and whether it is shared.
    fn file_of(&self, addr: usize, len: usize) -> Option<(FileMap, bool)> {
        let first = self.pieces(addr, addr + 1).first().copied()?;
        let Piece::Own { kind, .. } = first else {
            return None;
        };
        let fm = self.files.get(&kind.file()?)?.clone();
        let shared = fm.shared;
        let fm = FileMap {
            off0: fm.offset(addr),
            addr0: addr,
            ..fm
        };
        let _ = len;
        Some((fm, shared))
    }

    // ---- internals -------------------------------------------------------

    /// Whether the page at `addr` belongs to a lazy mapping.
    fn is_lazy_at(&self, addr: usize) -> bool {
        matches!(
            self.pieces(addr, addr + 1).first(),
            Some(Piece::Own {
                kind: Kind::Mapped { lazy: true, .. },
                ..
            })
        )
    }

    /// The run of adjacent accessible Linux mappings that contains `addr`.
    fn accessible_run(&self, addr: usize) -> Option<(usize, usize)> {
        let ok = |k: &Kind| k.prot().is_some_and(|p| p != PROT_NONE);
        let (&first, span) = self.spans.range(..=addr).next_back()?;
        if span.end <= addr || !ok(&span.kind) {
            return None;
        }
        let mut start = first;
        while let Some((&s, sp)) = self.spans.range(..start).next_back() {
            if sp.end != start || !ok(&sp.kind) {
                break;
            }
            start = s;
        }
        let mut end = span.end;
        while let Some(sp) = self.spans.get(&end) {
            if !ok(&sp.kind) {
                break;
            }
            end = sp.end;
        }
        Some((start, end))
    }

    /// The `PROT_NONE` anonymous spans directly below `stack`, from the top
    /// down to [`crate::stack::MAX_ZONE`]: (start, end, and whether the
    /// table takes their pages for committed).
    fn guard_below(&self, stack: usize) -> Vec<(usize, usize, bool)> {
        let least = stack.saturating_sub(crate::stack::MAX_ZONE);
        let mut out = Vec::new();
        let mut top = stack;
        while top > least
            && let Some((&start, sp)) = self.spans.range(..top).next_back()
            && sp.end >= top
            && let Kind::Mapped {
                prot: PROT_NONE,
                committed,
                src: Src::Anon,
                lazy,
                ..
            } = sp.kind
        {
            out.push((start.max(least), top, committed && !lazy));
            top = start;
        }
        out
    }

    /// Makes one Windows allocation of the guard `[lo, hi)` that lies in
    /// several. When an access hits a stack guard the kernel opens it only
    /// up to the end of the allocation; the dispatch of the exception can
    /// then run into the rest, and Windows ends the process.
    ///
    /// The contents must be zero or not matter (`discard`): they are lost.
    /// Otherwise, or if Windows refuses, the guard stays in pieces.
    fn join_guard(&mut self, lo: usize, hi: usize, discard: bool) {
        if !discard && !is_zero(lo, hi) || self.split_at(lo).is_err() || self.split_at(hi).is_err()
        {
            return;
        }
        let parts: Vec<(usize, usize)> = self
            .spans
            .range(lo..hi)
            .map(|(&s, sp)| (s, sp.end))
            .collect();
        let released = parts
            .iter()
            .take_while(|(s, e)| os::release_to_placeholder(*s, e - s).is_ok())
            .count();
        let joined = released == parts.len()
            && os::join_placeholders(lo, hi - lo).is_ok()
            && os::replace_placeholder(lo, hi - lo, None).is_ok();
        for (s, e) in parts.into_iter().take(released) {
            if !joined {
                // In pieces again. It takes address space only, so it is
                // not expected to fail; the pages are inaccessible then too.
                let _ = os::split_placeholder(s, e - s);
                let _ = os::replace_placeholder(s, e - s, None);
            }
            // For the table each part stays an allocation of its own: spans
            // of different reservations must not merge.
            let mut was = s;
            self.update(s, e, |k| {
                if let Kind::Mapped { alloc, .. } = k {
                    was = core::mem::replace(alloc, s);
                }
            });
            self.split_off(e, was);
        }
    }

    /// The run of adjacent lazy, accessible spans that contains `addr`.
    fn lazy_run(&self, addr: usize) -> Option<(usize, usize)> {
        let ok =
            |k: &Kind| matches!(k, Kind::Mapped { lazy: true, prot, .. } if *prot != PROT_NONE);
        let (&first, span) = self.spans.range(..=addr).next_back()?;
        if span.end <= addr || !ok(&span.kind) {
            return None;
        }
        let mut start = first;
        while let Some((&s, sp)) = self.spans.range(..start).next_back() {
            if sp.end != start || !ok(&sp.kind) {
                break;
            }
            start = s;
        }
        let mut end = span.end;
        while let Some(sp) = self.spans.get(&end) {
            if !ok(&sp.kind) {
                break;
            }
            end = sp.end;
        }
        Some((start, end))
    }

    /// Commits the lazy, accessible spans in `[start, end)` for good: they
    /// stop being lazy (their committed pages keep their contents).
    fn commit_lazy(&mut self, start: usize, end: usize) -> SysResult<()> {
        let targets: Vec<(usize, usize, u32)> = self
            .pieces(start, end)
            .into_iter()
            .filter_map(|p| match p {
                Piece::Own {
                    start,
                    end,
                    kind:
                        Kind::Mapped {
                            lazy: true, prot, ..
                        },
                } if prot != PROT_NONE => Some((start, end, prot)),
                _ => None,
            })
            .collect();
        for (s, e, prot) in targets {
            self.split_at(s)?;
            self.split_at(e)?;
            os::commit(s, e - s, page_protection(prot))?;
            lazy::remove(s, e);
            self.update(s, e, |k| {
                if let Kind::Mapped {
                    lazy, committed, ..
                } = k
                {
                    *lazy = false;
                    *committed = true;
                }
            });
        }
        self.merge_around(start, end);
        Ok(())
    }

    /// Makes `[start, end)` lx-owned placeholders for a fixed mapping: the
    /// 64 KiB blocks around free foreign pieces are reserved, existing
    /// mappings are unmapped, and views with hidden pages in the range
    /// are turned into copies. With `noreplace`, fails with `EEXIST` if
    /// anything is mapped there.
    fn prepare_fixed(&mut self, start: usize, end: usize, noreplace: bool) -> SysResult<()> {
        let occupied = |p: &Piece| match p {
            Piece::Own { kind, .. } => !kind.is_placeholder(),
            Piece::Foreign { start, end } => !is_free(*start, *end),
        };
        let pieces = self.pieces(start, end);
        if noreplace && pieces.iter().any(occupied) {
            return Err(Errno::EEXIST);
        }
        if pieces
            .iter()
            .any(|p| matches!(p, Piece::Foreign { .. }) && occupied(p))
        {
            // Replacing memory lx does not own would break its owner.
            return Err(Errno::ENOMEM);
        }

        // Make the whole range lx-owned: reserve the 64 KiB blocks around
        // the foreign (free) pieces.
        let mut created = Vec::new();
        for p in pieces {
            if let Piece::Foreign { start: s, end: e } = p {
                let rs = s & !(GRANULARITY - 1);
                let re = e.next_multiple_of(GRANULARITY);
                match self.new_reservation(Some(rs), re - rs) {
                    Ok(_) => created.push(rs),
                    Err(_) => {
                        for r in created {
                            self.drop_reservation(r);
                        }
                        return Err(if noreplace {
                            Errno::EEXIST
                        } else {
                            Errno::ENOMEM
                        });
                    }
                }
            }
        }

        // Linux replaces existing mappings in the range.
        self.unmap_range(start, end)?;
        let hidden: Vec<usize> = self
            .pieces(start, end)
            .iter()
            .filter_map(|p| match p {
                Piece::Own {
                    kind: Kind::View { view, .. },
                    ..
                } => Some(*view),
                _ => None,
            })
            .collect();
        for v in dedup(hidden) {
            if !self.split_shared_view(v, start, end)? {
                self.materialize(v)?;
            }
        }
        Ok(())
    }

    /// Replaces the placeholders that make up `[start, end)` with private
    /// allocations; `lazy` ones are reserved only ([`lazy`]).
    fn map_placeholders(
        &mut self,
        start: usize,
        end: usize,
        prot: u32,
        src: Src,
        lazy: bool,
    ) -> SysResult<()> {
        self.split_at(start)?;
        self.split_at(end)?;
        let keys: Vec<usize> = self.spans.range(start..end).map(|(k, _)| *k).collect();
        let commit = (!lazy && prot != PROT_NONE && !matches!(src, Src::PastEof(_)))
            .then(|| page_protection(prot));
        for s in keys {
            let span = self.spans[&s];
            debug_assert!(span.kind.is_placeholder());
            os::replace_placeholder(s, span.end - s, commit)?;
            if lazy {
                lazy::insert(s, span.end, prot);
            }
            self.spans.insert(
                s,
                Span {
                    end: span.end,
                    kind: Kind::Mapped {
                        alloc: s,
                        prot,
                        committed: commit.is_some(),
                        no_write: false,
                        src,
                        lazy,
                    },
                },
            );
        }
        Ok(())
    }

    /// Unmaps every mapping in `[start, end)`: private allocations become
    /// placeholders (shared file copies are written back first), view
    /// pages become hidden, and views with no Linux mapping left are
    /// unmapped. Reservations are kept; see [`Self::collect_reservations`].
    fn unmap_range(&mut self, start: usize, end: usize) -> SysResult<()> {
        let first = self
            .spans
            .range(..end)
            .next_back()
            .filter(|(_, s)| s.end > start)
            .map(|(k, _)| *k);
        if first.is_none() {
            return Ok(());
        }
        self.split_at(start)?;
        self.split_at(end)?;
        let keys: Vec<usize> = self.spans.range(start..end).map(|(k, _)| *k).collect();
        let mut files = Vec::new();
        let mut views = Vec::new();
        for s in keys {
            let span = self.spans[&s];
            match span.kind {
                Kind::Placeholder { .. } => {}
                Kind::Mapped {
                    alloc, src, lazy, ..
                } => {
                    if lazy {
                        lazy::remove(s, span.end);
                    }
                    if let Src::Copy(f) = src {
                        self.write_back(s, span.end, f);
                    }
                    if let Src::Copy(f) | Src::PastEof(f) = src {
                        files.push(f);
                    }
                    os::release_to_placeholder(s, span.end - s)?;
                    let reservation = self.reservation_of(s);
                    self.spans.insert(
                        s,
                        Span {
                            end: span.end,
                            kind: Kind::Placeholder { reservation },
                        },
                    );
                    self.split_off(span.end, alloc);
                }
                Kind::View { view, hidden, .. } => {
                    if !hidden {
                        os::protect(s, span.end - s, PAGE_NOACCESS)?;
                        if let Some(sp) = self.spans.get_mut(&s)
                            && let Kind::View { hidden, .. } = &mut sp.kind
                        {
                            *hidden = true;
                        }
                    }
                    views.push(view);
                }
            }
        }
        for v in dedup(views) {
            if let Some(f) = self.drop_view_if_hidden(v)? {
                files.push(f);
            }
        }
        self.forget_files(dedup(files));
        Ok(())
    }

    /// Windows split the allocation `alloc`: its part from `at` on is now an
    /// allocation of its own.
    fn split_off(&mut self, at: usize, alloc: usize) {
        let mut next = at;
        while let Some(n) = self.spans.get_mut(&next) {
            match &mut n.kind {
                Kind::Mapped { alloc: a, .. } if *a == alloc => {
                    *a = at;
                    next = n.end;
                }
                _ => break,
            }
        }
    }

    /// Unmaps the view at `view` if none of its pages is a Linux mapping
    /// any more; returns its file id then.
    fn drop_view_if_hidden(&mut self, view: usize) -> SysResult<Option<u32>> {
        let vend = self.views[&view];
        let mut file = None;
        for (_, sp) in self.spans.range(view..vend) {
            match sp.kind {
                Kind::View {
                    hidden: true,
                    file: f,
                    ..
                } => file = Some(f),
                _ => return Ok(None),
            }
        }
        crate::sys::section::unmap(view)?;
        self.replace_with_placeholder(view, vend);
        self.views.remove(&view);
        Ok(file)
    }

    /// Records `[start, end)`, now one Windows placeholder, as one
    /// placeholder span.
    fn replace_with_placeholder(&mut self, start: usize, end: usize) {
        let keys: Vec<usize> = self.spans.range(start..end).map(|(k, _)| *k).collect();
        for k in keys {
            self.spans.remove(&k);
        }
        let reservation = self.reservation_of(start);
        self.spans.insert(
            start,
            Span {
                end,
                kind: Kind::Placeholder { reservation },
            },
        );
    }

    /// Drops the files of `ids` that no span refers to any more.
    fn forget_files(&mut self, ids: Vec<u32>) {
        for id in ids {
            if !self.spans.values().any(|s| s.kind.file() == Some(id)) {
                self.files.remove(&id);
            }
        }
    }

    /// Returns to Windows every reservation overlapping `[start, end)` that
    /// no longer holds a mapping.
    fn collect_reservations(&mut self, start: usize, end: usize) {
        let candidates: Vec<usize> = self
            .reservations
            .range(..end)
            .rev()
            .take_while(|(_, e)| **e > start)
            .map(|(s, _)| *s)
            .collect();
        for r in candidates {
            let rend = self.reservations[&r];
            let in_use = self
                .spans
                .range(r..rend)
                .any(|(_, s)| !s.kind.is_placeholder());
            if !in_use {
                self.drop_reservation(r);
            }
        }
    }

    /// Releases an unused reservation (all its spans are placeholders).
    fn drop_reservation(&mut self, r: usize) {
        let Some(rend) = self.reservations.remove(&r) else {
            return;
        };
        let keys: Vec<usize> = self.spans.range(r..rend).map(|(k, _)| *k).collect();
        for k in keys {
            self.spans.remove(&k);
            // Each placeholder is released on its own. A failure leaves an
            // unused placeholder behind, which is harmless.
            let _ = os::release(k);
        }
    }

    fn new_reservation(&mut self, at: Option<usize>, size: usize) -> SysResult<usize> {
        debug_assert!(size.is_multiple_of(GRANULARITY));
        let start = os::reserve_placeholder(at, size)?;
        debug_assert!(start.is_multiple_of(GRANULARITY));
        self.reservations.insert(start, start + size);
        self.spans.insert(
            start,
            Span {
                end: start + size,
                kind: Kind::Placeholder { reservation: start },
            },
        );
        Ok(start)
    }

    fn reservation_of(&self, addr: usize) -> usize {
        let (s, e) = self
            .reservations
            .range(..=addr)
            .next_back()
            .expect("span outside any reservation");
        debug_assert!(addr < *e);
        *s
    }

    /// First run of adjacent placeholders of one reservation with `len`
    /// bytes from an `align`-aligned address.
    fn find_free(&self, len: usize, align: usize) -> Option<usize> {
        let mut run: Option<(usize, usize, usize)> = None;
        for (s, span) in &self.spans {
            if let Kind::Placeholder { reservation } = span.kind {
                run = match run {
                    Some((rs, re, r)) if re == *s && r == reservation => Some((rs, span.end, r)),
                    _ => Some((*s, span.end, reservation)),
                };
                if let Some((rs, re, _)) = run {
                    let a = rs.next_multiple_of(align);
                    if a + len <= re {
                        return Some(a);
                    }
                }
            } else {
                run = None;
            }
        }
        None
    }

    /// Makes `addr` a span boundary, splitting a span if needed (a
    /// placeholder is split in Windows too).
    fn split_at(&mut self, addr: usize) -> SysResult<()> {
        let Some((&s, &span)) = self.spans.range(..addr).next_back() else {
            return Ok(());
        };
        if span.end <= addr {
            return Ok(());
        }
        if let Kind::Placeholder { .. } = span.kind {
            os::split_placeholder(s, addr - s)?;
        }
        self.spans.get_mut(&s).expect("span exists").end = addr;
        self.spans.insert(
            addr,
            Span {
                end: span.end,
                kind: span.kind,
            },
        );
        Ok(())
    }

    /// Changes the kinds of the spans in `[start, end)`, which must be span
    /// boundaries.
    fn update(&mut self, start: usize, end: usize, mut f: impl FnMut(&mut Kind)) {
        for (_, span) in self.spans.range_mut(start..end) {
            f(&mut span.kind);
        }
    }

    /// Merges equal spans of one allocation or view around `[start, end)`
    /// so that repeated `mprotect` calls do not fragment the table.
    fn merge_around(&mut self, start: usize, end: usize) {
        let from = self
            .spans
            .range(..start)
            .next_back()
            .map_or(start, |(k, _)| *k);
        let keys: Vec<usize> = self.spans.range(from..=end).map(|(k, _)| *k).collect();
        let mut prev: Option<usize> = None;
        for k in keys {
            let Some(cur) = self.spans.get(&k).copied() else {
                continue;
            };
            if let Some(p) = prev {
                let ps = self.spans[&p];
                if ps.end == k && ps.kind == cur.kind && !cur.kind.is_placeholder() {
                    self.spans.remove(&k);
                    self.spans.get_mut(&p).expect("span exists").end = cur.end;
                    continue;
                }
            }
            prev = Some(k);
        }
    }

    /// The pieces of `[start, end)`: lx spans (clipped) and the gaps between
    /// them.
    fn pieces(&self, start: usize, end: usize) -> Vec<Piece> {
        let mut out = Vec::new();
        let mut pos = start;
        let first = self
            .spans
            .range(..=start)
            .next_back()
            .map_or(start, |(k, _)| *k);
        for (&s, span) in self.spans.range(first..end) {
            if span.end <= pos {
                continue;
            }
            if s > pos {
                out.push(Piece::Foreign { start: pos, end: s });
            }
            let ps = s.max(pos);
            let pe = span.end.min(end);
            out.push(Piece::Own {
                start: ps,
                end: pe,
                kind: span.kind,
            });
            pos = pe;
        }
        if pos < end {
            out.push(Piece::Foreign { start: pos, end });
        }
        out
    }

    /// The pieces of `[start, end)` if all of it is mapped (lx mappings or
    /// committed foreign memory), `ENOMEM` otherwise, as Linux reports for
    /// unmapped pages.
    fn require_mapped(&self, start: usize, end: usize) -> SysResult<Vec<Piece>> {
        let pieces = self.pieces(start, end);
        for p in &pieces {
            let ok = match p {
                Piece::Own { kind, .. } => kind.is_mapping(),
                Piece::Foreign { start, end } => is_committed(*start, *end),
            };
            if !ok {
                return Err(Errno::ENOMEM);
            }
        }
        Ok(pieces)
    }
}

fn dedup<T: Ord>(mut v: Vec<T>) -> Vec<T> {
    v.sort_unstable();
    v.dedup();
    v
}

/// Checks a fixed mapping's range and returns its end.
fn check_fixed(addr: usize, len: usize) -> SysResult<usize> {
    if !is_page_aligned(addr) {
        return Err(Errno::EINVAL);
    }
    let end = addr.checked_add(len).ok_or(Errno::ENOMEM)?;
    if end > USER_END {
        return Err(Errno::ENOMEM);
    }
    if addr < MIN_ADDR {
        return Err(Errno::EPERM);
    }
    Ok(end)
}

/// Validates an `munmap`/`mprotect`/`madvise` range and returns it rounded
/// to pages.
fn check_range(addr: usize, len: usize) -> SysResult<(usize, usize)> {
    if !is_page_aligned(addr) {
        return Err(Errno::EINVAL);
    }
    let len = page_round_up(len).ok_or(Errno::ENOMEM)?;
    let end = addr.checked_add(len).ok_or(Errno::ENOMEM)?;
    if end > USER_END {
        return Err(Errno::ENOMEM);
    }
    Ok((addr, end))
}

/// Whether every page of `[start, end)` is free in Windows.
fn is_free(start: usize, end: usize) -> bool {
    region_all(start, end, |r| r.state.0 == 0x10000 /* MEM_FREE */)
}

/// Whether every page of `[start, end)` is committed in Windows.
fn is_committed(start: usize, end: usize) -> bool {
    region_all(start, end, |r| r.state == MEM_COMMIT)
}

fn region_all(start: usize, end: usize, f: impl Fn(&os::Region) -> bool) -> bool {
    let mut a = start;
    while a < end {
        match os::query(a) {
            Some(r) if f(&r) => a = r.base + r.size,
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const RW: u32 = PROT_READ | PROT_WRITE;
    const ANON: u32 = MAP_PRIVATE | MAP_ANONYMOUS;

    fn write(addr: usize, v: u8) {
        // SAFETY: tests only write to pages they mapped read-write.
        unsafe { (addr as *mut u8).write_volatile(v) }
    }

    fn read(addr: usize) -> u8 {
        // SAFETY: tests only read pages they mapped readable.
        unsafe { (addr as *const u8).read_volatile() }
    }

    fn state(addr: usize) -> (u32, u32) {
        let r = os::query(addr).unwrap();
        (r.state.0, r.protect.0)
    }

    #[test]
    fn a_fault_at_the_last_address_is_unmapped() {
        // Windows' address for a general protection fault.
        assert_eq!(fault_kind(usize::MAX), Some(FaultKind::Unmapped));
    }

    #[test]
    fn protection_table() {
        assert_eq!(page_protection(PROT_NONE), PAGE_NOACCESS);
        assert_eq!(page_protection(PROT_READ), PAGE_READONLY);
        assert_eq!(page_protection(PROT_WRITE), PAGE_READWRITE);
        assert_eq!(page_protection(RW), PAGE_READWRITE);
        assert_eq!(page_protection(PROT_EXEC), PAGE_EXECUTE_READ);
        assert_eq!(page_protection(PROT_READ | PROT_EXEC), PAGE_EXECUTE_READ);
        assert_eq!(page_protection(RW | PROT_EXEC), PAGE_EXECUTE_READWRITE);
    }

    #[test]
    fn anonymous_mapping_is_zeroed_and_writable() {
        let mut s = AddressSpace::new();
        let a = s.mmap(0, 3 * PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        assert!(is_page_aligned(a));
        for i in 0..3 {
            assert_eq!(read(a + i * PAGE_SIZE), 0);
            write(a + i * PAGE_SIZE, i as u8 + 1);
        }
        assert_eq!(s.protection_of(a, 3 * PAGE_SIZE), Some(RW));
        s.munmap(a, 3 * PAGE_SIZE).unwrap();
        // The reservation is returned to Windows. (Its state is not checked:
        // another test thread may take the range at once.)
        assert!(s.spans.is_empty() && s.reservations.is_empty());
    }

    #[test]
    fn argument_errors() {
        let mut s = AddressSpace::new();
        assert_eq!(s.mmap(0, 0, RW, ANON, -1, 0), Err(Errno::EINVAL));
        assert_eq!(
            s.mmap(0, 4096, RW, MAP_ANONYMOUS, -1, 0),
            Err(Errno::EINVAL)
        );
        assert_eq!(s.mmap(0, 4096, RW, ANON, -1, 1), Err(Errno::EINVAL));
        assert_eq!(s.mmap(0, 4096, 0x10, ANON, -1, 0), Err(Errno::EINVAL));
        assert_eq!(
            s.mmap(0x1001, 4096, RW, ANON | MAP_FIXED, -1, 0),
            Err(Errno::EINVAL)
        );
        assert_eq!(
            s.mmap(0x1000, 4096, RW, ANON | MAP_FIXED, -1, 0),
            Err(Errno::EPERM)
        );
        assert_eq!(
            s.mmap(0, 4096, RW, MAP_SHARED | MAP_ANONYMOUS, -1, 0),
            Err(Errno::ENOSYS)
        );
        // File mappings go through `mmap`, not the table.
        assert_eq!(s.mmap(0, 4096, RW, MAP_PRIVATE, 3, 0), Err(Errno::EINVAL));
        assert_eq!(s.munmap(0x10001, 4096), Err(Errno::EINVAL));
        assert_eq!(s.munmap(0x10000, 0), Err(Errno::EINVAL));
        assert_eq!(s.mprotect(0x10001, 4096, RW), Err(Errno::EINVAL));
        assert_eq!(s.madvise(0x10000, 4096, 1234), Err(Errno::EINVAL));
        assert_eq!(
            s.mmap(0, usize::MAX - 10, RW, ANON, -1, 0),
            Err(Errno::EINVAL)
        );
        assert_eq!(s.mmap(0, 1 << 60, RW, ANON, -1, 0), Err(Errno::ENOMEM));
    }

    #[test]
    fn partial_unmap_keeps_the_rest() {
        let mut s = AddressSpace::new();
        let a = s.mmap(0, 4 * PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        for i in 0..4 {
            write(a + i * PAGE_SIZE, 10 + i as u8);
        }
        // Hole in the middle, then the first page.
        s.munmap(a + PAGE_SIZE, PAGE_SIZE).unwrap();
        // Placeholders show as reserved.
        assert_eq!(state(a + PAGE_SIZE).0, 0x2000, "placeholder again");
        assert_eq!(read(a), 10);
        assert_eq!(read(a + 2 * PAGE_SIZE), 12);
        assert_eq!(read(a + 3 * PAGE_SIZE), 13);
        s.munmap(a, PAGE_SIZE).unwrap();
        assert_eq!(read(a + 3 * PAGE_SIZE), 13);
        // Protection change across what is now a separate allocation.
        s.mprotect(a + 2 * PAGE_SIZE, 2 * PAGE_SIZE, PROT_READ)
            .unwrap();
        assert_eq!(state(a + 3 * PAGE_SIZE).1, PAGE_READONLY.0);
        // Unmapping a range with holes in it is fine.
        s.munmap(a, 4 * PAGE_SIZE).unwrap();
        assert!(s.spans.is_empty());
    }

    #[test]
    fn small_mappings_share_a_reservation() {
        let mut s = AddressSpace::new();
        let a = s.mmap(0, PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        let b = s.mmap(0, PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        assert_eq!(b, a + PAGE_SIZE);
        assert_eq!(s.reservations.len(), 1);
        s.munmap(a, PAGE_SIZE).unwrap();
        // The freed page is reused first.
        let c = s.mmap(0, PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        assert_eq!(c, a);
        s.munmap(a, 2 * PAGE_SIZE).unwrap();
        assert!(s.reservations.is_empty());
    }

    #[test]
    fn fixed_mappings() {
        let mut s = AddressSpace::new();
        let a = s.mmap(0, 4 * PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        write(a + PAGE_SIZE, 7);
        write(a + 2 * PAGE_SIZE, 8);
        // MAP_FIXED over an existing mapping replaces it with zero pages.
        let r = s
            .mmap(a + PAGE_SIZE, PAGE_SIZE, PROT_READ, ANON | MAP_FIXED, -1, 0)
            .unwrap();
        assert_eq!(r, a + PAGE_SIZE);
        assert_eq!(read(a + PAGE_SIZE), 0);
        assert_eq!(read(a + 2 * PAGE_SIZE), 8);
        assert_eq!(state(a + PAGE_SIZE).1, PAGE_READONLY.0);
        // MAP_FIXED_NOREPLACE over it fails.
        assert_eq!(
            s.mmap(a, PAGE_SIZE, RW, ANON | MAP_FIXED_NOREPLACE, -1, 0),
            Err(Errno::EEXIST)
        );
        s.munmap(a, 4 * PAGE_SIZE).unwrap();
        assert!(s.reservations.is_empty());

        // MAP_FIXED into free memory at a page (not 64 KiB) boundary.
        let f = a + 3 * PAGE_SIZE;
        let r = match s.mmap(f, 2 * PAGE_SIZE, RW, ANON | MAP_FIXED_NOREPLACE, -1, 0) {
            Ok(r) => r,
            // Another test thread mapped the block that was just freed:
            // nothing left to check here.
            Err(Errno::EEXIST) => return,
            Err(e) => panic!("{e:?}"),
        };
        assert_eq!(r, f);
        write(f + PAGE_SIZE, 1);
        assert_eq!(state(f - PAGE_SIZE).0, 0x2000, "rest stays placeholder");
        s.munmap(f, 2 * PAGE_SIZE).unwrap();
        assert!(s.reservations.is_empty());
    }

    #[test]
    fn hint_is_used_when_free() {
        let mut s = AddressSpace::new();
        // The pages freed stay in this table's reservation (its first pages
        // are still mapped), so no other thread can take them meanwhile.
        let a = s.mmap(0, 16 * PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        s.munmap(a + 4 * PAGE_SIZE, 12 * PAGE_SIZE).unwrap();
        let b = s
            .mmap(a + 9 * PAGE_SIZE, PAGE_SIZE, RW, ANON, -1, 0)
            .unwrap();
        assert_eq!(b, a + 9 * PAGE_SIZE);
        // A hint on occupied memory is ignored.
        let c = s.mmap(b, PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        assert_ne!(c, b);
        s.munmap(a, 4 * PAGE_SIZE).unwrap();
        s.munmap(b, PAGE_SIZE).unwrap();
        s.munmap(c, PAGE_SIZE).unwrap();
        assert!(s.reservations.is_empty());
    }

    #[test]
    fn fixed_over_foreign_memory_is_refused() {
        let mut s = AddressSpace::new();
        let v = vec![0u8; 1 << 20];
        let p = (v.as_ptr() as usize).next_multiple_of(PAGE_SIZE);
        assert_eq!(
            s.mmap(p, PAGE_SIZE, RW, ANON | MAP_FIXED, -1, 0),
            Err(Errno::ENOMEM)
        );
        assert_eq!(
            s.mmap(p, PAGE_SIZE, RW, ANON | MAP_FIXED_NOREPLACE, -1, 0),
            Err(Errno::EEXIST)
        );
        assert_eq!(s.munmap(p, PAGE_SIZE), Err(Errno::EINVAL));
        // mprotect on committed foreign memory is passed through.
        s.mprotect(p, PAGE_SIZE, PROT_READ).unwrap();
        s.mprotect(p, PAGE_SIZE, RW).unwrap();
        drop(v);
    }

    #[test]
    fn prot_none_is_reserved_until_made_accessible() {
        let mut s = AddressSpace::new();
        let a = s.mmap(0, 2 * PAGE_SIZE, PROT_NONE, ANON, -1, 0).unwrap();
        assert_eq!(state(a).0, 0x2000, "reserved, not committed");
        s.mprotect(a, PAGE_SIZE, RW).unwrap();
        assert_eq!(state(a).0, 0x1000);
        write(a, 5);
        // Back to PROT_NONE keeps the data, then readable again.
        s.mprotect(a, PAGE_SIZE, PROT_NONE).unwrap();
        assert_eq!(state(a).1, PAGE_NOACCESS.0);
        s.mprotect(a, PAGE_SIZE, PROT_READ).unwrap();
        assert_eq!(read(a), 5);
        assert_eq!(s.protection_of(a, PAGE_SIZE), Some(PROT_READ));
        assert_eq!(s.protection_of(a, 2 * PAGE_SIZE), None);
        s.munmap(a, 2 * PAGE_SIZE).unwrap();
    }

    #[test]
    fn mprotect_and_madvise_need_mapped_pages() {
        let mut s = AddressSpace::new();
        let a = s.mmap(0, 2 * PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        s.munmap(a + PAGE_SIZE, PAGE_SIZE).unwrap();
        assert_eq!(s.mprotect(a, 2 * PAGE_SIZE, PROT_READ), Err(Errno::ENOMEM));
        assert_eq!(
            s.madvise(a, 2 * PAGE_SIZE, MADV_DONTNEED),
            Err(Errno::ENOMEM)
        );
        assert_eq!(s.mprotect(a, PAGE_SIZE, PROT_GROWSDOWN), Err(Errno::EINVAL));
        s.munmap(a, PAGE_SIZE).unwrap();
    }

    #[test]
    fn dontneed_zeroes_pages() {
        let mut s = AddressSpace::new();
        let a = s.mmap(0, 3 * PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        for i in 0..3 {
            write(a + i * PAGE_SIZE, 0x5a);
        }
        s.madvise(a + PAGE_SIZE, PAGE_SIZE, MADV_DONTNEED).unwrap();
        assert_eq!(read(a), 0x5a);
        assert_eq!(read(a + PAGE_SIZE), 0);
        assert_eq!(read(a + 2 * PAGE_SIZE), 0x5a);
        write(a + PAGE_SIZE, 1);
        s.madvise(a, PAGE_SIZE, MADV_WILLNEED).unwrap();
        assert_eq!(read(a), 0x5a);
        s.munmap(a, 3 * PAGE_SIZE).unwrap();
    }

    #[test]
    fn repeated_mprotect_does_not_fragment() {
        let mut s = AddressSpace::new();
        let a = s.mmap(0, 8 * PAGE_SIZE, RW, ANON, -1, 0).unwrap();
        for i in 0..8 {
            s.mprotect(a + i * PAGE_SIZE, PAGE_SIZE, PROT_READ).unwrap();
        }
        for i in 0..8 {
            s.mprotect(a + i * PAGE_SIZE, PAGE_SIZE, RW).unwrap();
        }
        assert_eq!(s.spans.range(a..a + 8 * PAGE_SIZE).count(), 1);
        s.munmap(a, 8 * PAGE_SIZE).unwrap();
    }

    #[test]
    fn large_mapping_spans_reservations() {
        let mut s = AddressSpace::new();
        let len = 3 * GRANULARITY + PAGE_SIZE;
        let a = s.mmap(0, len, RW, ANON, -1, 0).unwrap();
        write(a + len - 1, 1);
        s.munmap(a + GRANULARITY, GRANULARITY).unwrap();
        assert_eq!(read(a + len - 1), 1);
        s.munmap(a, len).unwrap();
        assert!(s.reservations.is_empty());
    }

    // ---- commit on first touch (ADR 0143) -------------------------------

    const MEM_RESERVE_STATE: u32 = 0x2000;
    const MEM_COMMIT_STATE: u32 = 0x1000;
    const MIB: usize = 1 << 20;

    /// Installs lx's vectored handler, which commits first touches.
    fn touch_ready() {
        crate::signal::install_handler();
    }

    fn global(len: usize, prot: u32, flags: u32) -> usize {
        mmap(0, len, prot, flags, -1, 0).unwrap()
    }

    fn prot_of(addr: usize, len: usize) -> Option<u32> {
        lock(&SPACE).protection_of(addr, len)
    }

    #[test]
    fn the_report_of_a_fault_shows_the_memory_around_it() {
        let a = global(3 * PAGE_SIZE, RW, ANON);
        // SAFETY: the middle page of the mapping made above, unused.
        munmap(a + PAGE_SIZE, PAGE_SIZE).unwrap();
        let l = around(a + PAGE_SIZE + 8);
        assert_eq!(l.len(), 3, "{l:?}");
        assert!(l[0].starts_with("memory before: "), "{l:?}");
        assert!(l[0].contains("committed, protection 0x4"), "{l:?}");
        let hole = format!("memory at the address: {:#x}+", a + PAGE_SIZE);
        assert!(l[1].starts_with(&hole), "{l:?}");
        assert!(!l[1].contains("committed"), "{l:?}");
        assert!(l[2].contains("committed, protection 0x4"), "{l:?}");
        munmap(a, 3 * PAGE_SIZE).unwrap();

        let big = global(4 * MIB, RW, ANON);
        let l = around(big + MIB);
        let lazy = format!("committed on first touch {big:#x}-{:#x}", big + 4 * MIB);
        assert!(l.iter().any(|l| l.contains(&lazy)), "{l:?}");
        munmap(big, 4 * MIB).unwrap();
    }

    #[test]
    fn which_mappings_are_lazy() {
        assert!(wants_lazy(lazy::LAZY_MIN, ANON));
        assert!(!wants_lazy(lazy::LAZY_MIN - PAGE_SIZE, ANON));
        assert!(wants_lazy(PAGE_SIZE, ANON | MAP_NORESERVE));
        for eager in [MAP_STACK, MAP_GROWSDOWN, MAP_POPULATE, MAP_LOCKED] {
            assert!(!wants_lazy(64 * MIB, ANON | MAP_NORESERVE | eager));
        }
        let small = global(64 << 10, RW, ANON);
        assert_eq!(state(small).0, MEM_COMMIT_STATE, "small: committed at once");
        assert!(!lazy::is_lazy(small));
        let big = global(4 * MIB, RW, ANON);
        assert_eq!(state(big).0, MEM_RESERVE_STATE, "large: reserved only");
        assert!(lazy::is_lazy(big) && lazy::is_lazy(big + 4 * MIB - 1));
        let nores = global(2 * PAGE_SIZE, RW, ANON | MAP_NORESERVE);
        assert_eq!(state(nores).0, MEM_RESERVE_STATE, "MAP_NORESERVE honored");
        let stack = global(4 * MIB, RW, ANON | MAP_STACK);
        assert_eq!(state(stack).0, MEM_COMMIT_STATE);
        // /proc/self/maps shows lazy memory as any mapping.
        let maps = String::from_utf8(maps()).unwrap();
        assert!(maps.lines().any(|l| {
            let (range, rest) = l.split_once(' ').unwrap();
            let (s, e) = range.split_once('-').unwrap();
            let s = usize::from_str_radix(s, 16).unwrap();
            let e = usize::from_str_radix(e, 16).unwrap();
            s <= big && e >= big + 4 * MIB && rest.starts_with("rw-p")
        }));
        // smaps tells what of it is there: only the pages that were written.
        for i in 0..64 {
            // SAFETY: inside `big`, a live writable mapping.
            unsafe { ((big + i * PAGE_SIZE) as *mut u8).write_volatile(1) };
        }
        let kb = |usage: &str, field: &str| -> u64 {
            let l = usage.lines().find_map(|l| l.strip_prefix(field)).unwrap();
            let l = l.strip_prefix(':').unwrap().trim();
            l.strip_suffix(" kB").unwrap().parse().unwrap()
        };
        let u = crate::sys::sysinfo::usage(big, big + 4 * MIB);
        assert!(
            (64 * 4096..MIB as u64).contains(&u.private),
            "64 pages written: {u:?}"
        );
        assert_eq!((u.single, u.shared, u.shared_part), (0, 0, 0));
        let mut text = String::new();
        write_usage(&mut text, Some(4 * MIB), &u, false);
        assert_eq!(kb(&text, "Size"), 4096);
        assert_eq!(kb(&text, "Rss"), u.private / 1024);
        assert_eq!(kb(&text, "Pss"), u.private / 1024);
        assert_eq!(kb(&text, "Private_Dirty"), u.private / 1024);
        assert_eq!(kb(&text, "Private_Clean"), 0);
        // Every mapping has its sizes, and the rollup is one entry.
        let all = String::from_utf8(smaps(false)).unwrap();
        let count = |s: &str, field: &str| s.lines().filter(|l| l.starts_with(field)).count();
        let ranges = all
            .lines()
            .filter(|l| l.split(' ').next().is_some_and(|r| r.contains('-')))
            .count();
        assert!(ranges > 0);
        assert_eq!(count(&all, "Pss:"), ranges);
        assert_eq!(count(&all, "Private_Dirty:"), ranges);
        let sum = String::from_utf8(smaps(true)).unwrap();
        assert!(sum.lines().next().unwrap().ends_with("[rollup]"));
        assert_eq!(count(&sum, "Pss:"), 1);
        assert!(kb(&sum, "Private_Dirty") >= u.private / 1024);
        for (a, l) in [
            (small, 64 << 10),
            (big, 4 * MIB),
            (nores, 2 * PAGE_SIZE),
            (stack, 4 * MIB),
        ] {
            munmap(a, l).unwrap();
        }
        assert!(!lazy::is_lazy(big));
    }

    #[test]
    fn first_touch_commits_one_block_and_reads_zero() {
        touch_ready();
        let len = 8 * MIB;
        let a = global(len, RW, ANON);
        let before = lazy::TOUCH_COMMITS.load(Ordering::Relaxed);
        let p = a + 3 * MIB + 5 * PAGE_SIZE + 17;
        assert_eq!(read(p), 0);
        write(p, 0xa5);
        assert_eq!(read(p), 0xa5);
        // The block around the access is committed, its neighbors
        // are not.
        let block = p & !(lazy::CHUNK - 1);
        let r = os::query(block).unwrap();
        assert_eq!((r.base, r.size), (block, lazy::CHUNK));
        assert_eq!(r.state, MEM_COMMIT);
        assert_eq!(r.protect, PAGE_READWRITE);
        assert_eq!(state(block - PAGE_SIZE).0, MEM_RESERVE_STATE);
        assert_eq!(state(block + lazy::CHUNK).0, MEM_RESERVE_STATE);
        assert!(lazy::TOUCH_COMMITS.load(Ordering::Relaxed) > before);
        // Every page reads as zero and keeps what is written.
        for off in (0..len).step_by(256 << 10) {
            assert_eq!(read(a + off + 1), 0);
            write(a + off + 1, (off >> 18) as u8 ^ 0x3c);
        }
        for off in (0..len).step_by(256 << 10) {
            assert_eq!(read(a + off + 1), (off >> 18) as u8 ^ 0x3c);
        }
        assert_eq!(read(p), 0xa5);
        munmap(a, len).unwrap();
    }

    #[test]
    fn mprotect_on_lazy_memory() {
        touch_ready();
        let len = 2 * MIB;
        let a = global(len, RW, ANON);
        write(a, 7);
        // Read-only: committed pages change protection, the others are
        // committed read-only when read.
        mprotect(a, len, PROT_READ).unwrap();
        assert_eq!(state(a).1, PAGE_READONLY.0);
        assert_eq!(read(a), 7);
        assert_eq!(read(a + MIB), 0);
        assert_eq!(state(a + MIB), (MEM_COMMIT_STATE, PAGE_READONLY.0));
        // Back to read-write: the data stays, untouched pages stay lazy.
        mprotect(a, len, RW).unwrap();
        assert_eq!(state(a + MIB).1, PAGE_READWRITE.0);
        assert_eq!(state(a + MIB / 2).0, MEM_RESERVE_STATE);
        write(a + MIB / 2, 9);
        assert_eq!(read(a), 7);

        // A protection boundary inside a block: each side commits
        // its own pages with its own protection.
        // (Blocks are aligned to their size, mappings to 64 KiB only.)
        let b = ((a + MIB) & !(lazy::CHUNK - 1)) + 2 * lazy::CHUNK;
        mprotect(b + 3 * PAGE_SIZE, 2 * PAGE_SIZE, PROT_READ).unwrap();
        assert_eq!(prot_of(b + 3 * PAGE_SIZE, 2 * PAGE_SIZE), Some(PROT_READ));
        assert_eq!(read(b + 4 * PAGE_SIZE), 0);
        let r = os::query(b + 3 * PAGE_SIZE).unwrap();
        assert_eq!((r.base, r.size), (b + 3 * PAGE_SIZE, 2 * PAGE_SIZE));
        assert_eq!(r.protect, PAGE_READONLY);
        assert_eq!(state(b).0, MEM_RESERVE_STATE);
        write(b + PAGE_SIZE, 1);
        let r = os::query(b).unwrap();
        assert_eq!((r.base, r.size), (b, 3 * PAGE_SIZE));
        assert_eq!(r.protect, PAGE_READWRITE);
        write(b + 6 * PAGE_SIZE, 2);
        let r = os::query(b + 5 * PAGE_SIZE).unwrap();
        assert_eq!(
            (r.base, r.size),
            (b + 5 * PAGE_SIZE, lazy::CHUNK - 5 * PAGE_SIZE)
        );

        // PROT_NONE: an access is not a first touch (the signal tests
        // check the SIGSEGV); making it accessible again commits nothing.
        mprotect(a, len, PROT_NONE).unwrap();
        let untouched = a + MIB + 200 * PAGE_SIZE;
        assert_eq!(
            lazy::fault(untouched, lazy::Access::Read),
            lazy::Touch::NotLazy
        );
        assert_eq!(state(untouched).0, MEM_RESERVE_STATE);
        mprotect(a, len, RW).unwrap();
        assert_eq!(state(untouched).0, MEM_RESERVE_STATE);
        assert_eq!(read(a), 7);
        // A write to read-only lazy memory is not a first touch either.
        mprotect(a, len, PROT_READ).unwrap();
        assert_eq!(
            lazy::fault(untouched, lazy::Access::Write),
            lazy::Touch::NotLazy
        );
        assert_eq!(
            lazy::fault(untouched, lazy::Access::Execute),
            lazy::Touch::NotLazy
        );
        munmap(a, len).unwrap();
    }

    #[test]
    fn a_large_prot_none_reservation_stays_uncommitted_when_opened() {
        touch_ready();
        // ART and allocators reserve with PROT_NONE and open parts later.
        let len = 16 * MIB;
        let a = global(len, PROT_NONE, ANON | MAP_NORESERVE);
        mprotect(a + MIB, 4 * MIB, RW).unwrap();
        assert_eq!(state(a + MIB).0, MEM_RESERVE_STATE);
        write(a + 2 * MIB, 3);
        assert_eq!(read(a + 2 * MIB), 3);
        assert_eq!(state(a + 3 * MIB).0, MEM_RESERVE_STATE);
        munmap(a, len).unwrap();
    }

    #[test]
    fn munmap_of_part_of_lazy_memory() {
        touch_ready();
        let len = 4 * MIB;
        let a = global(len, RW, ANON);
        write(a, 1);
        write(a + 3 * MIB, 2);
        munmap(a + MIB, MIB + PAGE_SIZE).unwrap();
        assert!(!lazy::is_lazy(a + MIB) && !lazy::is_lazy(a + 2 * MIB));
        assert!(lazy::is_lazy(a + 2 * MIB + PAGE_SIZE));
        assert_eq!(is_mapped(a + MIB), Some(false));
        assert_eq!(
            lazy::fault(a + MIB + 8, lazy::Access::Write),
            lazy::Touch::NotLazy,
            "unmapped memory is not lazy"
        );
        assert_eq!(read(a), 1);
        assert_eq!(read(a + 3 * MIB), 2);
        write(a + 2 * MIB + PAGE_SIZE, 3);
        assert_eq!(read(a + 2 * MIB + PAGE_SIZE), 3);
        // MAP_FIXED over lazy memory replaces it with fresh memory.
        let f = mmap(a + 3 * MIB, PAGE_SIZE, RW, ANON | MAP_FIXED, -1, 0).unwrap();
        assert_eq!(f, a + 3 * MIB);
        assert_eq!(read(f), 0);
        assert!(!lazy::is_lazy(f), "a small fixed mapping is committed");
        assert!(lazy::is_lazy(f + PAGE_SIZE));
        // Not the part unmapped above: a test on another thread may have
        // it by now.
        munmap(a, MIB).unwrap();
        munmap(a + 2 * MIB + PAGE_SIZE, 2 * MIB - PAGE_SIZE).unwrap();
    }

    #[test]
    fn dontneed_and_free_decommit_lazy_pages() {
        touch_ready();
        let len = 2 * MIB;
        let a = global(len, RW, ANON);
        for off in (0..len).step_by(PAGE_SIZE) {
            write(a + off, 0x5a);
        }
        madvise(a + MIB, MIB, MADV_DONTNEED).unwrap();
        // Decommitted: no commit charge until touched again, then zero.
        assert_eq!(state(a + MIB).0, MEM_RESERVE_STATE);
        assert_eq!(state(a + len - PAGE_SIZE).0, MEM_RESERVE_STATE);
        assert_eq!(read(a + MIB - PAGE_SIZE), 0x5a);
        assert_eq!(read(a + MIB), 0);
        write(a + MIB, 1);
        assert_eq!(read(a + MIB), 1);
        // One page inside a committed block.
        madvise(a + 5 * PAGE_SIZE, PAGE_SIZE, MADV_FREE).unwrap();
        assert_eq!(state(a + 5 * PAGE_SIZE).0, MEM_RESERVE_STATE);
        assert_eq!(read(a + 4 * PAGE_SIZE), 0x5a);
        assert_eq!(read(a + 5 * PAGE_SIZE), 0);
        assert_eq!(read(a + 6 * PAGE_SIZE), 0x5a);
        munmap(a, len).unwrap();
    }

    #[test]
    fn mremap_keeps_lazy_memory_lazy() {
        touch_ready();
        let old = 2 * MIB;
        let a = global(old, RW, ANON);
        write(a + 10, 1);
        write(a + old - 1, 2);
        // Shrink, then grow (in place or moved).
        assert_eq!(mremap(a, old, MIB, MREMAP_MAYMOVE), Ok(a));
        let c = mremap(a, MIB, 6 * MIB, MREMAP_MAYMOVE).unwrap();
        assert_eq!(read(c + 10), 1);
        assert_eq!(read(c + old - 1), 0, "the part the shrink unmapped is gone");
        assert!(lazy::is_lazy(c + 5 * MIB));
        assert_eq!(state(c + 5 * MIB).0, MEM_RESERVE_STATE);
        // Occupy the page after the mapping so that it must move; moving
        // copies only the committed pages.
        let blocker = mmap(
            c + 6 * MIB,
            PAGE_SIZE,
            RW,
            ANON | MAP_FIXED_NOREPLACE,
            -1,
            0,
        );
        let d = mremap(c, 6 * MIB, 8 * MIB, MREMAP_MAYMOVE).unwrap();
        if let Ok(bl) = blocker {
            assert_ne!(d, c, "moved");
            munmap(bl, PAGE_SIZE).unwrap();
        }
        assert_eq!(read(d + 10), 1);
        assert!(lazy::is_lazy(d) && lazy::is_lazy(d + 8 * MIB - 1));
        assert_eq!(state(d + 3 * MIB).0, MEM_RESERVE_STATE);
        assert_eq!(read(d + 3 * MIB), 0);
        munmap(d, 8 * MIB).unwrap();
    }

    #[test]
    fn threads_touch_lazy_memory_at_once() {
        touch_ready();
        let len = 32 * MIB;
        let a = global(len, RW, ANON);
        let threads: Vec<_> = (0..8u8)
            .map(|t| {
                std::thread::spawn(move || {
                    // Every thread touches every block (racing for each
                    // first touch) and owns one byte per page.
                    for off in (0..len).step_by(PAGE_SIZE) {
                        write(a + off + t as usize, t + 1);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        for off in (0..len).step_by(PAGE_SIZE) {
            for t in 0..8u8 {
                assert_eq!(read(a + off + t as usize), t + 1);
            }
        }
        munmap(a, len).unwrap();
    }

    #[test]
    fn a_stack_in_lazy_memory_is_committed() {
        touch_ready();
        // bionic's thread mapping: guard, stack, thread data at the top.
        let len = 2 * MIB;
        let a = global(len, RW, ANON | MAP_NORESERVE);
        mprotect(a, PAGE_SIZE, PROT_NONE).unwrap();
        write(a + len - 100, 1);
        commit_stack(a + len - 8 * PAGE_SIZE).unwrap();
        assert!(!lazy::is_lazy(a + PAGE_SIZE) && !lazy::is_lazy(a + len - 1));
        let r = os::query(a + PAGE_SIZE).unwrap();
        assert_eq!(r.state, MEM_COMMIT);
        assert_eq!(r.base + r.size, a + len, "committed to the top");
        assert_eq!(read(a + len - 100), 1);
        assert_eq!(state(a).0, MEM_RESERVE_STATE, "the guard stays");
        // Discarding stack pages decommits and recommits them, as for any
        // committed memory.
        madvise(a + PAGE_SIZE, PAGE_SIZE, MADV_DONTNEED).unwrap();
        assert_eq!(state(a + PAGE_SIZE).0, MEM_COMMIT_STATE);
        // Memory that is not lazy is left alone.
        let v = [0u8; 64];
        commit_stack(v.as_ptr() as usize + 64).unwrap();
        munmap(a, len).unwrap();

        // A signal stack.
        let alt = global(MIB, RW, ANON | MAP_NORESERVE);
        let alt_stack = crate::linux::signal::StackT {
            ss_sp: alt as u64,
            ss_flags: 0,
            _pad: 0,
            ss_size: MIB as u64,
        };
        std::thread::spawn(move || {
            let here = &alt_stack as *const _ as u64;
            crate::signal::sigaltstack(Some(alt_stack), here).unwrap();
            assert!(!lazy::is_lazy(alt));
            assert_eq!(state(alt).0, MEM_COMMIT_STATE);
            let off = crate::linux::signal::StackT {
                ss_flags: crate::linux::signal::SS_DISABLE,
                ..Default::default()
            };
            crate::signal::sigaltstack(Some(off), here).unwrap();
        })
        .join()
        .unwrap();
        munmap(alt, MIB).unwrap();
    }

    /// A thread whose page is discarded and committed again by others each
    /// time before it looks goes on trying; one whose page faults while
    /// nothing changes does not.
    #[test]
    fn a_page_discarded_again_and_again_is_not_a_real_fault() {
        use super::lazy::{Access, Touch, fault};
        let a = global(2 * MIB, RW, ANON);
        for i in 0..50 {
            madvise(a, 2 * MIB, MADV_DONTNEED).unwrap();
            // Another thread's first touch, then this thread's fault, which
            // happened before it.
            assert_eq!(fault(a, Access::Write), Touch::Ready);
            assert_eq!(fault(a, Access::Write), Touch::Ready, "round {i}");
        }
        // Tests on other threads change lazy memory too: look for a run
        // without such a change.
        let gives_up = (0..1000).any(|_| (0..5).any(|_| fault(a, Access::Write) == Touch::NotLazy));
        assert!(
            gives_up,
            "an access that cannot succeed is retried for ever"
        );
        munmap(a, 2 * MIB).unwrap();
    }

    /// The cost of first touches against memory committed when mapped:
    /// maps 256 MiB, writes every page, discards it, writes it again, as
    /// a collector filling and freeing regions does. Run with
    /// `cargo test -p andruna-lx --release --lib -- --ignored --nocapture first_touch_cost`.
    #[test]
    #[ignore = "measurement"]
    fn first_touch_cost() {
        touch_ready();
        let len = 256 * MIB;
        let run = |flags: u32| {
            let t = std::time::Instant::now();
            let a = global(len, RW, flags);
            for round in 0..2u8 {
                for off in (0..len).step_by(PAGE_SIZE) {
                    write(a + off, round + 1);
                }
                madvise(a, len, MADV_DONTNEED).unwrap();
            }
            munmap(a, len).unwrap();
            t.elapsed().as_secs_f64() * 1e3
        };
        let mut eager = Vec::new();
        let mut lazy_ms = Vec::new();
        for _ in 0..7 {
            eager.push(run(ANON | MAP_POPULATE));
            lazy_ms.push(run(ANON));
        }
        let median = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        eprintln!(
            "256 MiB written twice with a discard between: committed at mmap {:.1} ms, \
             on first touch {:.1} ms (medians of 7; eager {eager:.1?}, lazy {lazy_ms:.1?})",
            median(&mut eager.clone()),
            median(&mut lazy_ms.clone()),
        );
    }
}
