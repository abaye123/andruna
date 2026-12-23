//! Commit on first touch (ADR 0143).
//!
//! Large private anonymous mappings, and those made with `MAP_NORESERVE`,
//! are reserved only when they are created. A *lazy range* is a part of
//! one such Windows allocation with one protection; the table of lazy
//! ranges lives here, apart from the address-space table, because the
//! access violation handler reads it and the faulting thread may hold the
//! address-space lock (lx copies guest memory under it).
//!
//! An access to a reserved page of a lazy range whose protection allows
//! the access commits the 256 KiB block around it (clipped to the range)
//! and the access is retried; that is the work Linux does when it first
//! faults in an anonymous page. When Windows refuses the commit (the
//! commit limit is reached) the access is not retried and the signal layer
//! raises `SIGBUS`, as Linux raises it for a fault it cannot back.
//!
//! Buffers lx hands to Windows I/O ([`crate::util::UserBuf`]) are
//! committed first ([`populate`]): Windows fails I/O on reserved pages
//! with `ERROR_NOACCESS` instead of raising an exception.
//!
//! Lock order: the address-space lock, then this table's. The fault path
//! takes only this table's lock, for reading. No code that holds it
//! touches memory that could be lazy, so a fault never waits for itself.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE};

use super::page_protection;
use crate::errno::SysResult;
use crate::linux::mman::{PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE};
use crate::sys::mem as os;
use crate::util::{read, write};

/// What a first touch commits: 256 KiB, the region size of ART's heap.
/// Smaller blocks cost more exceptions (measured in ADR 0143).
pub const CHUNK: usize = 0x4_0000;

/// Private anonymous mappings of this size or more are lazy; smaller ones
/// are committed when they are created unless they ask for
/// `MAP_NORESERVE`.
pub const LAZY_MIN: usize = 1 << 20;

#[derive(Clone, Copy, Debug)]
struct Range {
    end: usize,
    prot: u32,
}

/// Lazy ranges by start address. They never overlap and each lies inside
/// one Windows allocation.
static LAZY: RwLock<BTreeMap<usize, Range>> = RwLock::new(BTreeMap::new());
/// Number of lazy ranges: lets [`populate`] and the fault path skip the
/// lock when there are none.
static COUNT: AtomicUsize = AtomicUsize::new(0);
/// Counts the changes to lazy memory that can make a page fault which was
/// committed before: discards, protection changes and new or dropped
/// ranges. It changes only with the table locked for writing.
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// Blocks committed by a first touch, and first touches Windows refused.
pub(crate) static TOUCH_COMMITS: AtomicU64 = AtomicU64::new(0);
pub(crate) static TOUCH_FAILURES: AtomicU64 = AtomicU64::new(0);
/// Tests only: first touches fail as if the commit limit were reached
/// (reaching the real limit would starve the machine).
#[cfg(test)]
pub(crate) static REFUSE_TOUCHES: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The kind of access that faulted (the access violation's first
/// parameter).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

impl Access {
    /// From `EXCEPTION_RECORD.ExceptionInformation[0]` of an access
    /// violation.
    pub fn from_exception(code: usize) -> Self {
        match code {
            1 => Access::Write,
            8 => Access::Execute,
            _ => Access::Read,
        }
    }
}

/// The outcome of a fault at an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touch {
    /// Not a first touch of a lazy page: the ordinary fault path decides.
    NotLazy,
    /// The page is committed now; the access can be retried.
    Ready,
    /// A first touch Windows could not commit (commit limit).
    Failed,
}

fn allows(prot: u32, access: Access) -> bool {
    match access {
        // Write and execute imply read on both architectures.
        Access::Read => prot & (PROT_READ | PROT_WRITE | PROT_EXEC) != 0,
        Access::Write => prot & PROT_WRITE != 0,
        Access::Execute => prot & PROT_EXEC != 0,
    }
}

thread_local! {
    /// (page, [`CHANGES`], count) of the last fault this thread found
    /// committed already.
    static SEEN: Cell<(usize, u64, u32)> = const { Cell::new((0, 0, 0)) };
}

/// Handles a fault at `addr`: commits the block around it if it is a
/// first touch of a lazy page.
pub fn fault(addr: usize, access: Access) -> Touch {
    if COUNT.load(Ordering::Acquire) == 0 {
        return Touch::NotLazy;
    }
    let t = read(&LAZY);
    let Some((&start, r)) = t.range(..=addr).next_back() else {
        return Touch::NotLazy;
    };
    if addr >= r.end || !allows(r.prot, access) {
        return Touch::NotLazy;
    }
    let Some(q) = os::query(addr) else {
        return Touch::NotLazy;
    };
    if q.state == MEM_COMMIT {
        // Another thread committed the block between the fault and this
        // lookup: retry. That explains one such fault for each time the
        // page was discarded, however often that happens in a row (a
        // collector discards pages other threads are writing to); a page
        // that keeps faulting while nothing changed is a real fault.
        let page = addr & !(crate::linux::mman::PAGE_SIZE - 1);
        let changes = CHANGES.load(Ordering::Relaxed);
        let n = SEEN.with(|c| {
            let (p, d, n) = c.get();
            let n = if p == page && d == changes { n + 1 } else { 1 };
            c.set((page, changes, n));
            n
        });
        return if n <= 4 { Touch::Ready } else { Touch::NotLazy };
    }
    if q.state != MEM_RESERVE {
        return Touch::NotLazy;
    }
    let block = addr & !(CHUNK - 1);
    let cs = block.max(start);
    let ce = (block + CHUNK).min(r.end);
    #[cfg(test)]
    if REFUSE_TOUCHES.load(Ordering::SeqCst) {
        TOUCH_FAILURES.fetch_add(1, Ordering::Relaxed);
        return Touch::Failed;
    }
    match os::commit(cs, ce - cs, page_protection(r.prot)) {
        Ok(()) => {
            TOUCH_COMMITS.fetch_add(1, Ordering::Relaxed);
            Touch::Ready
        }
        Err(_) => {
            TOUCH_FAILURES.fetch_add(1, Ordering::Relaxed);
            Touch::Failed
        }
    }
}

/// Commits the reserved pages of lazy ranges in `[start, start+len)` that
/// allow access, by whole blocks, before Windows uses the range as an I/O
/// buffer. Errors are left to the I/O, which then fails with `EFAULT`.
pub fn populate(start: usize, len: usize) {
    if len == 0 || COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(end) = start.checked_add(len) else {
        return;
    };
    let t = read(&LAZY);
    for (rs, r) in overlapping(&t, start, end) {
        if r.prot != PROT_NONE {
            let _ = commit_reserved(rs, r, start.max(rs), end.min(r.end));
        }
    }
}

/// The lazy ranges that overlap `[start, end)`.
fn overlapping(
    t: &BTreeMap<usize, Range>,
    start: usize,
    end: usize,
) -> impl Iterator<Item = (usize, Range)> + '_ {
    let first = t
        .range(..start)
        .next_back()
        .filter(|(_, r)| r.end > start)
        .map_or(start, |(k, _)| *k);
    t.range(first..end).map(|(k, r)| (*k, *r))
}

/// Commits the reserved parts of `[s, e)` inside the range at `rs`,
/// widened to whole blocks inside the range.
fn commit_reserved(rs: usize, r: Range, s: usize, e: usize) -> SysResult<()> {
    let mut a = s;
    while a < e {
        let Some(q) = os::query(a) else {
            break;
        };
        let qe = (q.base + q.size).min(e);
        if q.state == MEM_RESERVE {
            let cs = (a & !(CHUNK - 1)).max(rs);
            let ce = qe.next_multiple_of(CHUNK).min(r.end);
            os::commit(cs, ce - cs, page_protection(r.prot))?;
        }
        a = qe;
    }
    Ok(())
}

/// Records `[start, end)`, one reserved Windows allocation (or part of
/// one), as a lazy range.
pub fn insert(start: usize, end: usize, prot: u32) {
    let mut t = write(&LAZY);
    CHANGES.fetch_add(1, Ordering::Relaxed);
    t.insert(start, Range { end, prot });
    COUNT.store(t.len(), Ordering::Release);
}

/// Makes `at` a range boundary.
fn split(t: &mut BTreeMap<usize, Range>, at: usize) {
    if let Some((&s, &r)) = t.range(..at).next_back()
        && r.end > at
    {
        t.insert(s, Range { end: at, ..r });
        t.insert(at, r);
    }
}

/// Forgets the lazy ranges in `[start, end)` (before the pages are
/// released or committed for good).
pub fn remove(start: usize, end: usize) {
    let mut t = write(&LAZY);
    CHANGES.fetch_add(1, Ordering::Relaxed);
    split(&mut t, start);
    split(&mut t, end);
    let keys: Vec<usize> = t.range(start..end).map(|(k, _)| *k).collect();
    for k in keys {
        t.remove(&k);
    }
    COUNT.store(t.len(), Ordering::Release);
}

/// `mprotect` of `[start, end)`, all of it lazy ranges of one allocation:
/// committed pages change protection, reserved ones get it when touched.
pub fn protect(start: usize, end: usize, prot: u32) -> SysResult<()> {
    let mut t = write(&LAZY);
    CHANGES.fetch_add(1, Ordering::Relaxed);
    for (a, e) in committed_runs(start, end) {
        os::protect(a, e - a, page_protection(prot))?;
    }
    split(&mut t, start);
    split(&mut t, end);
    for (_, r) in t.range_mut(start..end) {
        r.prot = prot;
    }
    Ok(())
}

/// `madvise(MADV_DONTNEED)` on lazy ranges: the pages are decommitted and
/// read as zero when touched again. No recommit follows, so another
/// thread touching them meanwhile simply commits fresh zero pages.
pub fn discard(start: usize, end: usize) -> SysResult<()> {
    let _t = write(&LAZY);
    CHANGES.fetch_add(1, Ordering::Relaxed);
    os::decommit(start, end - start)
}

/// The committed runs of `[start, end)` (Windows' view).
pub fn committed_runs(start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut a = start;
    while a < end {
        let Some(q) = os::query(a) else {
            break;
        };
        let qe = (q.base + q.size).min(end);
        if q.state == MEM_COMMIT {
            match out.last_mut() {
                Some(l) if l.1 == a => l.1 = qe,
                _ => out.push((a, qe)),
            }
        }
        a = qe;
    }
    out
}

/// The lazy range that holds `addr`, as (start, end, protection), for the
/// report of a fault: `None` also while another thread, or this one, is
/// changing the table.
pub fn range_at(addr: usize) -> Option<(usize, usize, u32)> {
    let t = LAZY.try_read().ok()?;
    let (&s, r) = t.range(..=addr).next_back()?;
    (addr < r.end).then_some((s, r.end, r.prot))
}

/// Whether `addr` is in a lazy range (for tests and diagnostics).
pub fn is_lazy(addr: usize) -> bool {
    let t = read(&LAZY);
    t.range(..=addr)
        .next_back()
        .is_some_and(|(_, r)| addr < r.end)
}
