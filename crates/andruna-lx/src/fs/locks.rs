//! Advisory record locks: `fcntl` `F_GETLK`, `F_SETLK`, `F_SETLKW` (POSIX
//! locks, owned by the process) and `F_OFD_GETLK`, `F_OFD_SETLK`,
//! `F_OFD_SETLKW` (owned by the open file description).
//!
//! Locks are kept per file (`st_dev`, `st_ino`) in a table of this process.
//! As on Linux, the POSIX locks of one process never conflict with each
//! other (a new lock replaces the process's own on the same bytes), OFD
//! locks conflict with every lock of another owner, a process's POSIX
//! locks on a file are released when any of its descriptors of that file
//! is closed, and an OFD lock when its description is released.
//!
//! `flock` locks (whole file, owned by the open file description) are a
//! separate namespace, as on Linux: they never conflict with record locks.
//!
//! # Other processes
//!
//! Linux locks are advisory; Windows byte-range locks are mandatory (they
//! block reads and writes of other handles). So this process's locks are
//! mirrored on a *shadow* range that no I/O reaches: record lock bytes
//! `[s, e)` are a Windows lock of `[2^63 + s, 2^63 + e)` (Linux offsets are
//! below 2^63), and a `flock` lock is the byte at `2^63 - 1` (the largest
//! Linux offset, which no file reaches). Each locked file has one shadow
//! handle in the process (opened again by id, with read else write access)
//! holding the union of the process's locks as maximal shared or exclusive
//! segments. Another process's lock in the way makes the Windows lock
//! fail: `EAGAIN`, or for `F_SETLKW` and a blocking `flock` a wait that
//! looks again every 10 ms and ends with `EINTR` when a signal arrives. A
//! file whose shadow handle cannot be opened has in-process locks only.
//!
//! Windows can neither convert a lock nor grow one, so a change releases a
//! range and takes the new one. Whoever takes a lock holds the *guard* byte
//! at `2^63 - 2` for that long: no other process of Andruna's sees the gap,
//! and what was released can always be taken back.
//!
//! Deviations:
//! `F_GETLK` reports another process's lock with the requested range and
//! `l_pid` 0 (Windows does not say who holds it), and looks at other
//! processes only for a range this process holds nothing in; no deadlock
//! detection (`EDEADLK`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::HANDLE;

use crate::errno::{Errno, SysResult};
use crate::fd::OpenFile;
use crate::fs::file::{Directory, RegularFile};
use crate::linux::fcntl::{SEEK_CUR, SEEK_END, SEEK_SET};
use crate::sys::OwnedHandle;
use crate::sys::file as os;
use crate::util::{UserBuf, lock};

pub const F_GETLK: i32 = 5;
pub const F_SETLK: i32 = 6;
pub const F_SETLKW: i32 = 7;
pub const F_OFD_GETLK: i32 = 36;
pub const F_OFD_SETLK: i32 = 37;
pub const F_OFD_SETLKW: i32 = 38;

pub const F_RDLCK: i16 = 0;
pub const F_WRLCK: i16 = 1;
pub const F_UNLCK: i16 = 2;

pub const LOCK_SH: i32 = 1;
pub const LOCK_EX: i32 = 2;
pub const LOCK_NB: i32 = 4;
pub const LOCK_UN: i32 = 8;

/// Where record locks are mirrored for other processes.
const SHADOW: u64 = 1 << 63;
/// The byte `flock` locks are mirrored on.
const FLOCK_BYTE: u64 = i64::MAX as u64;
/// Held while the Windows locks of a file change.
const GUARD_BYTE: u64 = FLOCK_BYTE - 1;
/// How long another process may hold the guard before a lock is refused (it
/// holds it for microseconds, unless it is suspended just then).
const GUARD_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
/// How long a blocked lock waits for in-process changes before it looks
/// at other processes' locks again.
const RETRY_NS: i128 = 10_000_000;

/// `struct flock` of the 64-bit ABIs (x86_64 and arm64 share it): `l_type`
/// at 0, `l_whence` at 2, `l_start` at 8, `l_len` at 16, `l_pid` at 24.
pub const FLOCK_SIZE: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Owner {
    /// The process's POSIX locks.
    Process,
    /// An open file description (its address while it lives).
    Ofd(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lock {
    owner: Owner,
    write: bool,
    /// `[start, end)`; `end` is `u64::MAX` for "to the end of the file
    /// and beyond".
    start: u64,
    end: u64,
}

impl Lock {
    fn overlaps(&self, start: u64, end: u64) -> bool {
        self.start < end && start < self.end
    }
}

type FileKey = (u64, u64);

/// The two namespaces: record locks (`fcntl`) and `flock` locks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Space {
    Record,
    Flock,
}

/// One file's locks and their mirror for other processes.
#[derive(Default)]
struct Entry {
    record: Vec<Lock>,
    flock: Vec<Lock>,
    /// The shadow handle; None: in-process locks only.
    shadow: Option<OwnedHandle>,
    /// Windows locks held on it, per namespace: (offset, length, exclusive).
    held_record: Vec<(u64, u64, bool)>,
    held_flock: Vec<(u64, u64, bool)>,
}

impl Entry {
    fn list(&mut self, space: Space) -> &mut Vec<Lock> {
        match space {
            Space::Record => &mut self.record,
            Space::Flock => &mut self.flock,
        }
    }

    fn is_empty(&self) -> bool {
        self.record.is_empty() && self.flock.is_empty()
    }
}

static LOCKS: Mutex<Option<HashMap<FileKey, Entry>>> = Mutex::new(None);
/// Number of locks held, so that closing a descriptor costs nothing while
/// nobody uses locks.
static HELD: AtomicUsize = AtomicUsize::new(0);

/// The parsed `struct flock`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flock {
    pub kind: i16,
    pub whence: i16,
    pub start: i64,
    pub len: i64,
    pub pid: i32,
}

impl Flock {
    pub fn from_bytes(b: &[u8]) -> Self {
        let i16_at = |o: usize| i16::from_ne_bytes([b[o], b[o + 1]]);
        let i64_at = |o: usize| i64::from_ne_bytes(b[o..o + 8].try_into().unwrap());
        Self {
            kind: i16_at(0),
            whence: i16_at(2),
            start: i64_at(8),
            len: i64_at(16),
            pid: i32::from_ne_bytes(b[24..28].try_into().unwrap()),
        }
    }

    pub fn to_bytes(self) -> [u8; FLOCK_SIZE] {
        let mut b = [0u8; FLOCK_SIZE];
        b[0..2].copy_from_slice(&self.kind.to_ne_bytes());
        b[2..4].copy_from_slice(&self.whence.to_ne_bytes());
        b[8..16].copy_from_slice(&self.start.to_ne_bytes());
        b[16..24].copy_from_slice(&self.len.to_ne_bytes());
        b[24..28].copy_from_slice(&self.pid.to_ne_bytes());
        b
    }
}

fn key(file: &OpenFile) -> SysResult<FileKey> {
    let s = file.ops().stat()?;
    Ok((s.dev, s.ino))
}

/// The byte range of `l`: `l_whence` resolved against the offset or the
/// size; a negative length is the range before the start; a length of 0
/// runs to the end of the file and beyond.
fn range(file: &OpenFile, l: &Flock) -> SysResult<(u64, u64)> {
    let base: i64 = match i32::from(l.whence) {
        SEEK_SET => 0,
        SEEK_CUR => file.ops().seek(0, SEEK_CUR)? as i64,
        SEEK_END => file.ops().stat()?.size,
        _ => return Err(Errno::EINVAL),
    };
    let start = base.checked_add(l.start).ok_or(Errno::EOVERFLOW)?;
    let (start, end) = if l.len > 0 {
        (start, start.checked_add(l.len).ok_or(Errno::EOVERFLOW)?)
    } else if l.len < 0 {
        (start.checked_add(l.len).ok_or(Errno::EINVAL)?, start)
    } else {
        (start, i64::MAX)
    };
    if start < 0 {
        return Err(Errno::EINVAL);
    }
    let end = if end == i64::MAX {
        u64::MAX
    } else {
        end as u64
    };
    Ok((start as u64, end))
}

fn conflicts(a: Owner, b: Owner) -> bool {
    // A process's POSIX locks never conflict with each other.
    a != b && !(a == Owner::Process && b == Owner::Process)
}

/// The first lock of another owner that conflicts with `want`.
fn conflict(locks: &[Lock], want: &Lock) -> Option<Lock> {
    locks
        .iter()
        .find(|l| {
            conflicts(l.owner, want.owner)
                && l.overlaps(want.start, want.end)
                && (l.write || want.write)
        })
        .copied()
}

/// Removes `owner`'s locks on `[start, end)`, keeping the parts outside.
fn clear(locks: &mut Vec<Lock>, owner: Owner, start: u64, end: u64) {
    let mut out = Vec::with_capacity(locks.len() + 1);
    for l in locks.drain(..) {
        if l.owner != owner || !l.overlaps(start, end) {
            out.push(l);
            continue;
        }
        if l.start < start {
            out.push(Lock { end: start, ..l });
        }
        if l.end > end {
            out.push(Lock { start: end, ..l });
        }
    }
    *locks = out;
}

/// Joins an owner's adjacent or overlapping locks of one kind, as Linux
/// does (F_GETLK then reports the joined range).
fn merge(locks: &mut Vec<Lock>) {
    locks.sort_by_key(|l| (l.start, l.end));
    let mut out: Vec<Lock> = Vec::with_capacity(locks.len());
    for l in locks.drain(..) {
        if let Some(m) = out
            .iter_mut()
            .rev()
            .find(|m| m.owner == l.owner && m.write == l.write)
            && m.end >= l.start
        {
            m.end = m.end.max(l.end);
            continue;
        }
        out.push(l);
    }
    *locks = out;
}

fn recount(table: &HashMap<FileKey, Entry>) {
    HELD.store(
        table.values().map(|e| e.record.len() + e.flock.len()).sum(),
        Ordering::Relaxed,
    );
}

/// The Windows handle of a file or directory description.
fn handle_of(file: &OpenFile) -> Option<HANDLE> {
    if let Some(r) = file.downcast::<RegularFile>() {
        return Some(r.raw_handle());
    }
    file.downcast::<Directory>().map(|d| d.raw_handle())
}

/// A file's shadow handle: opened again by id with read (else write)
/// access, never used for I/O.
fn open_shadow(h: HANDLE) -> Option<OwnedHandle> {
    use windows::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE};
    os::reopen(h, FILE_GENERIC_READ.0)
        .or_else(|_| os::reopen(h, FILE_GENERIC_WRITE.0))
        .ok()
}

/// The maximal segments of the union of `locks`: `[start, end)` and
/// whether any lock on them is a write lock.
fn segments(locks: &[Lock]) -> Vec<(u64, u64, bool)> {
    let mut cuts: Vec<u64> = locks.iter().flat_map(|l| [l.start, l.end]).collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut out: Vec<(u64, u64, bool)> = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let mut covered = false;
        let mut write = false;
        for l in locks.iter().filter(|l| l.overlaps(a, b)) {
            covered = true;
            write |= l.write;
        }
        if !covered {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.2 == write && last.1 == a => last.1 = b,
            _ => out.push((a, b, write)),
        }
    }
    out
}

/// The Windows locks a namespace's locks need on the shadow handle.
fn windows_ranges(space: Space, locks: &[Lock]) -> Vec<(u64, u64, bool)> {
    match space {
        Space::Record => segments(locks)
            .into_iter()
            .map(|(s, e, w)| (SHADOW + s, e.min(SHADOW) - s, w))
            .filter(|r| r.1 > 0)
            .collect(),
        Space::Flock if locks.is_empty() => Vec::new(),
        Space::Flock => vec![(FLOCK_BYTE, 1, locks.iter().any(|l| l.write))],
    }
}

/// The guard of a file's Windows locks, on the handle it was taken with.
struct Guard(HANDLE);

impl Guard {
    fn take(shadow: HANDLE) -> Option<Guard> {
        let start = std::time::Instant::now();
        let mut tries = 0u32;
        while !os::try_lock_range(shadow, GUARD_BYTE, 1, true) {
            if start.elapsed() > GUARD_WAIT {
                return None;
            }
            tries += 1;
            if tries < 100 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        Some(Guard(shadow))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        os::unlock_range(self.0, GUARD_BYTE, 1);
    }
}

/// Makes the Windows locks of `space` match the entry's locks; false (and
/// the previous Windows locks back, as far as possible) when another
/// process holds a conflicting lock.
fn sync_windows(e: &mut Entry, space: Space) -> bool {
    let Some(shadow) = e.shadow.as_ref().map(|h| h.raw()) else {
        return true;
    };
    let want = windows_ranges(
        space,
        match space {
            Space::Record => &e.record,
            Space::Flock => &e.flock,
        },
    );
    let held = match space {
        Space::Record => &mut e.held_record,
        Space::Flock => &mut e.held_flock,
    };
    let gone: Vec<_> = held.iter().filter(|h| !want.contains(h)).copied().collect();
    let new: Vec<_> = want.iter().filter(|w| !held.contains(w)).copied().collect();
    // Only locks that are taken need the guard. Without it nothing is taken
    // or given up; giving up a part of a range (`shrinks`) goes on, as
    // unlocking cannot fail.
    let guard = (!new.is_empty()).then(|| Guard::take(shadow));
    let covered = |&(o, l, x): &(u64, u64, bool)| {
        held.iter()
            .any(|h| h.2 == x && h.0 <= o && o + l <= h.0 + h.1)
    };
    let shrinks = new.iter().all(covered);
    if matches!(guard, Some(None)) && !shrinks {
        return false;
    }
    for &(o, l, _) in &gone {
        os::unlock_range(shadow, o, l);
    }
    let mut done = Vec::new();
    for &(o, l, x) in &new {
        if os::try_lock_range(shadow, o, l, x) {
            done.push((o, l));
            continue;
        }
        for &(o, l) in &done {
            os::unlock_range(shadow, o, l);
        }
        for &(o, l, x) in &gone {
            if !os::try_lock_range(shadow, o, l, x) {
                eprintln!("lx: a file lock could not be taken back");
            }
        }
        return false;
    }
    *held = want;
    true
}

/// Tries to set (or clear, with `F_UNLCK`) a lock; false when a
/// conflicting lock is held, in this process or another.
#[allow(clippy::too_many_arguments)]
fn try_set(
    k: FileKey,
    space: Space,
    handle: Option<HANDLE>,
    owner: Owner,
    kind: i16,
    start: u64,
    end: u64,
) -> bool {
    let mut g = lock(&LOCKS);
    let table = g.get_or_insert_with(HashMap::new);
    let e = table.entry(k).or_default();
    if e.shadow.is_none()
        && kind != F_UNLCK
        && let Some(h) = handle
    {
        e.shadow = open_shadow(h);
    }
    let before = e.list(space).clone();
    let locks = e.list(space);
    if kind != F_UNLCK {
        let want = Lock {
            owner,
            write: kind == F_WRLCK,
            start,
            end,
        };
        if conflict(locks, &want).is_some() {
            if e.is_empty() {
                table.remove(&k);
            }
            return false;
        }
        clear(locks, owner, start, end);
        locks.push(want);
        merge(locks);
    } else {
        clear(locks, owner, start, end);
    }
    let ok = sync_windows(e, space);
    if !ok {
        *e.list(space) = before;
    }
    if e.is_empty() {
        table.remove(&k);
    }
    recount(table);
    if ok && kind == F_UNLCK {
        crate::waitq::notify();
    }
    ok
}

/// Sets a lock, waiting with `wait` until conflicting locks go: in-process
/// changes wake the wait at once, other processes' are looked at every
/// 10 ms. A signal ends the wait with `EINTR`.
#[allow(clippy::too_many_arguments)]
fn set(
    k: FileKey,
    space: Space,
    handle: Option<HANDLE>,
    owner: Owner,
    kind: i16,
    start: u64,
    end: u64,
    wait: bool,
) -> SysResult<()> {
    if try_set(k, space, handle, owner, kind, start, end) {
        return Ok(());
    }
    if !wait {
        return Err(Errno::EAGAIN);
    }
    loop {
        let deadline = Some(crate::time::monotonic_ns() + RETRY_NS);
        match crate::waitq::wait_until(deadline, || {
            Ok(try_set(k, space, handle, owner, kind, start, end).then_some(()))
        }) {
            Err(Errno::ETIMEDOUT) => continue,
            r => return r,
        }
    }
}

/// Another process's lock in the way of `[start, end)` of `kind`, for
/// F_GETLK, when this process holds nothing there (its own Windows locks
/// could not be told apart).
fn other_process_lock(handle: Option<HANDLE>, write: bool, start: u64, end: u64) -> Option<bool> {
    let shadow = open_shadow(handle?)?;
    let (o, l) = (SHADOW + start, end.min(SHADOW) - start);
    if l == 0 {
        return None;
    }
    // So that the probe refuses nobody else's lock, and sees no gap.
    let _guard = Guard::take(shadow.raw());
    let probe = |x: bool| {
        let ok = os::try_lock_range(shadow.raw(), o, l, x);
        if ok {
            os::unlock_range(shadow.raw(), o, l);
        }
        ok
    };
    if probe(write) {
        return None;
    }
    // The other lock is a write lock unless a read lock still fits.
    Some(!(write && probe(false)))
}

/// `fcntl` for the record lock commands. `arg` points at the caller's
/// `struct flock`.
pub fn fcntl(file: &OpenFile, cmd: i32, arg: u64) -> SysResult<i32> {
    if arg == 0 {
        return Err(Errno::EFAULT);
    }
    // SAFETY: the caller's `struct flock` (the command's contract); lx
    // reads and writes it as bytes.
    let buf = unsafe { UserBuf::new(arg as *mut u8, FLOCK_SIZE) };
    let raw = crate::pipe::copy_from_user(buf, 0, FLOCK_SIZE)?;
    let l = Flock::from_bytes(&raw);
    let ofd = matches!(cmd, F_OFD_GETLK | F_OFD_SETLK | F_OFD_SETLKW);
    if ofd && l.pid != 0 {
        return Err(Errno::EINVAL);
    }
    if !matches!(l.kind, F_RDLCK | F_WRLCK | F_UNLCK) {
        return Err(Errno::EINVAL);
    }
    let owner = if ofd {
        Owner::Ofd(file as *const OpenFile as usize)
    } else {
        Owner::Process
    };
    let (start, end) = range(file, &l)?;
    let k = key(file)?;
    match cmd {
        F_GETLK | F_OFD_GETLK => {
            if l.kind == F_UNLCK {
                return Err(Errno::EINVAL);
            }
            let want = Lock {
                owner,
                write: l.kind == F_WRLCK,
                start,
                end,
            };
            let (found, mine) = {
                let g = lock(&LOCKS);
                let e = g.as_ref().and_then(|t| t.get(&k));
                (
                    e.and_then(|e| conflict(&e.record, &want)),
                    e.is_some_and(|e| e.record.iter().any(|l| l.overlaps(start, end))),
                )
            };
            let other = if found.is_none() && !mine {
                other_process_lock(handle_of(file), want.write, start, end)
            } else {
                None
            };
            let out = match (found, other) {
                (None, None) => Flock { kind: F_UNLCK, ..l },
                (None, Some(write)) => Flock {
                    kind: if write { F_WRLCK } else { F_RDLCK },
                    whence: SEEK_SET as i16,
                    start: start as i64,
                    len: if end == u64::MAX {
                        0
                    } else {
                        (end - start) as i64
                    },
                    // Windows does not say which process holds it.
                    pid: 0,
                },
                (Some(c), _) => Flock {
                    kind: if c.write { F_WRLCK } else { F_RDLCK },
                    whence: SEEK_SET as i16,
                    start: c.start as i64,
                    len: if c.end == u64::MAX {
                        0
                    } else {
                        (c.end - c.start) as i64
                    },
                    // An OFD lock reports -1, a POSIX lock its process.
                    pid: match c.owner {
                        Owner::Process => crate::process::getpid(),
                        Owner::Ofd(_) => -1,
                    },
                },
            };
            crate::pipe::copy_to_user(buf, 0, &out.to_bytes())?;
            Ok(0)
        }
        F_SETLK | F_OFD_SETLK | F_SETLKW | F_OFD_SETLKW => {
            match l.kind {
                F_RDLCK => file.readable()?,
                F_WRLCK => file.writable()?,
                _ => {}
            }
            let wait = matches!(cmd, F_SETLKW | F_OFD_SETLKW);
            set(
                k,
                Space::Record,
                handle_of(file),
                owner,
                l.kind,
                start,
                end,
                wait,
            )?;
            Ok(0)
        }
        _ => Err(Errno::EINVAL),
    }
}

fn release(which: impl Fn(&FileKey, &Lock) -> bool) {
    {
        let mut g = lock(&LOCKS);
        let Some(table) = g.as_mut() else {
            return;
        };
        for (k, e) in table.iter_mut() {
            for space in [Space::Record, Space::Flock] {
                let n = e.list(space).len();
                e.list(space).retain(|l| !which(k, l));
                if e.list(space).len() != n {
                    sync_windows(e, space);
                }
            }
        }
        table.retain(|_, e| !e.is_empty());
        recount(table);
    }
    // Waiters in F_SETLKW and flock look again.
    crate::waitq::notify();
}

/// `flock`: a whole-file lock owned by the open file description, in its
/// own namespace. `LOCK_NB` gives `EAGAIN` instead of waiting.
pub fn flock(fd: i32, op: i32) -> SysResult<()> {
    let file = crate::fd::FDS.get(fd)?;
    let kind = match op & !LOCK_NB {
        LOCK_SH => F_RDLCK,
        LOCK_EX => F_WRLCK,
        LOCK_UN => F_UNLCK,
        _ => return Err(Errno::EINVAL),
    };
    let k = key(&file)?;
    let owner = Owner::Ofd(&*file as *const OpenFile as usize);
    set(
        k,
        Space::Flock,
        handle_of(&file),
        owner,
        kind,
        0,
        u64::MAX,
        op & LOCK_NB == 0,
    )
}

/// A descriptor of `file` is being closed: the process's POSIX locks on
/// the file are released (Linux releases them on any close).
pub fn closing(file: &OpenFile) {
    if HELD.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Ok(k) = key(file) {
        release(|fk, l| *fk == k && l.owner == Owner::Process);
    }
}

/// The open file description at `addr` is released: its OFD locks go.
pub fn released(addr: usize) {
    if HELD.load(Ordering::Relaxed) == 0 {
        return;
    }
    release(|_, l| l.owner == Owner::Ofd(addr));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(owner: Owner, write: bool, start: u64, end: u64) -> Lock {
        Lock {
            owner,
            write,
            start,
            end,
        }
    }

    #[test]
    fn flock_layout_round_trips() {
        let f = Flock {
            kind: F_WRLCK,
            whence: SEEK_END as i16,
            start: -5,
            len: 1 << 40,
            pid: 77,
        };
        let b = f.to_bytes();
        assert_eq!(&b[0..2], &1i16.to_ne_bytes());
        assert_eq!(&b[8..16], &(-5i64).to_ne_bytes());
        assert_eq!(Flock::from_bytes(&b), f);
    }

    #[test]
    fn posix_locks_of_the_process_never_conflict() {
        let locks = vec![l(Owner::Process, true, 0, 10)];
        assert_eq!(conflict(&locks, &l(Owner::Process, true, 5, 6)), None);
        // An OFD lock conflicts with the process's write lock.
        assert!(conflict(&locks, &l(Owner::Ofd(1), false, 5, 6)).is_some());
        // Readers share.
        let readers = vec![l(Owner::Ofd(1), false, 0, u64::MAX)];
        assert_eq!(conflict(&readers, &l(Owner::Ofd(2), false, 3, 4)), None);
        assert!(conflict(&readers, &l(Owner::Ofd(2), true, 3, 4)).is_some());
        // Disjoint ranges do not conflict.
        assert_eq!(conflict(&readers[..0], &l(Owner::Ofd(2), true, 3, 4)), None);
    }

    #[test]
    fn unlocking_the_middle_splits_a_lock() {
        let mut locks = vec![l(Owner::Process, true, 0, 100)];
        clear(&mut locks, Owner::Process, 40, 60);
        assert_eq!(
            locks,
            vec![
                l(Owner::Process, true, 0, 40),
                l(Owner::Process, true, 60, 100)
            ]
        );
        // Another owner's locks stay.
        let mut locks = vec![l(Owner::Ofd(9), false, 0, 100)];
        clear(&mut locks, Owner::Process, 0, u64::MAX);
        assert_eq!(locks.len(), 1);
    }
}

/// Through `fcntl` and `flock` on real files: ownership, release, flock's
/// namespace, and other processes (a second Windows handle stands for one).
#[cfg(test)]
mod process_tests;
