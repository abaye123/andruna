//! `futex` on `WaitOnAddress` / `WakeByAddress*`.
//!
//! Supported: `FUTEX_WAIT`, `FUTEX_WAKE`, `FUTEX_WAIT_BITSET` and
//! `FUTEX_WAKE_BITSET` (bionic uses `FUTEX_BITSET_MATCH_ANY` for absolute
//! timeouts), private or not, with `FUTEX_CLOCK_REALTIME`.
//!
//! As in Linux, the waiters of an address are in a queue: a waiter checks
//! the value and joins the queue under the queue's lock, and a wake takes
//! waiters from it, oldest first, under the same lock. So a waiter that saw
//! the expected value cannot miss a wake that follows a store, a wake
//! returns how many waiters it woke, and a wait returns 0 only when a wake
//! took it.
//!
//! Each waiter sleeps with `WaitOnAddress` on a word of its own, which the
//! wake sets. Sleeping on the futex word itself is not enough:
//! `WaitOnAddress` may return for no reason, and a wait that returns early
//! reaches applications, because ART's `Object.wait(timeout)` returns when
//! its futex wait does (an application that treats the return as its
//! timeout then reports one that did not happen).
//!
//! # Deviations
//!
//! - A wake does not reach waiters in other processes. A wait on a word in
//!   memory that another process may have mapped too (without
//!   `FUTEX_PRIVATE_FLAG`) therefore looks at the word again every
//!   [`LOOK_MS`] and returns 0, as after a wake, when it changed: whoever
//!   wakes changes the word first, in bionic's process-shared mutexes,
//!   conditions, semaphores and barriers too. `FUTEX_WAKE` returns how many
//!   waiters it woke in its own process. PI futexes know the threads of
//!   their own process only (`ESRCH` for another owner).
//! - An unmapped `uaddr` faults instead of returning `EFAULT`.
//! - Waits time out with millisecond granularity (rounded up). A queued
//!   signal makes a wait return `EINTR` ([`crate::signal`]), also with
//!   `SA_RESTART` (callers in bionic retry).
//! - `FUTEX_REQUEUE` and `FUTEX_CMP_REQUEUE` wake the waiters to be moved
//!   instead of moving them ([`requeue`]).
//! - PI futexes (`FUTEX_LOCK_PI`, `FUTEX_LOCK_PI2`, `FUTEX_TRYLOCK_PI`,
//!   `FUTEX_UNLOCK_PI`) keep Linux's word protocol (owner tid,
//!   `FUTEX_WAITERS`, `FUTEX_OWNER_DIED`) and mutual exclusion, but no
//!   priority is inherited: Windows has no way to lend a thread's priority
//!   to another. Unlocking frees the word and wakes one waiter instead of
//!   handing the lock to the highest-priority waiter, so a thread that
//!   arrives then can take it first. A lock wait is not ended by signals
//!   (Linux restarts it after the handler); `FUTEX_WAIT_REQUEUE_PI` and
//!   `FUTEX_CMP_REQUEUE_PI` return `ENOSYS`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::errno::{Errno, SysResult};
use crate::linux::futex::*;
use crate::linux::time::{CLOCK_MONOTONIC, CLOCK_REALTIME, Timespec};
use crate::sys::sync as os;
use crate::time::clock_gettime;
use crate::util::lock;

const SHARDS: usize = 64;

/// How often a wait on shared memory looks at the word: as often as a wait
/// for another process's file lock ([`crate::fs::locks`]).
const LOOK_MS: u32 = 10;
/// It looks every millisecond this many times first: most waits are short.
const QUICK_LOOKS: u32 = 10;

/// A thread waiting on a futex word.
struct Waiter {
    /// The futex word's address.
    addr: usize,
    /// The bits a `FUTEX_WAKE_BITSET` must share with the waiter's.
    bitset: u32,
    /// The waiter's own word, on its stack: 0 while it waits, 1 once a wake
    /// took it. Valid while the entry is in the queue: the waiter leaves
    /// [`sleep`] only after it removed the entry, or after a wake did.
    word: *const AtomicU32,
}

// SAFETY: `word` points to an atomic, which any thread may use while the
// entry is in the queue (see `Waiter::word`).
unsafe impl Send for Waiter {}

/// The waiting threads, oldest first, sharded by address.
static WAITERS: [Mutex<Vec<Waiter>>; SHARDS] = [const { Mutex::new(Vec::new()) }; SHARDS];

fn shard(addr: usize) -> &'static Mutex<Vec<Waiter>> {
    &WAITERS[(addr >> 2) % SHARDS]
}

/// Number of threads waiting on `addr`.
fn waiters(addr: usize) -> u32 {
    lock(shard(addr)).iter().filter(|w| w.addr == addr).count() as u32
}

/// Takes the waiter that sleeps on `word` out of the queue of `addr`;
/// `false` when a wake took it before.
fn leave(addr: usize, word: &AtomicU32) -> bool {
    let mut q = lock(shard(addr));
    match q.iter().position(|w| core::ptr::eq(w.word, word)) {
        Some(i) => {
            q.remove(i);
            true
        }
        None => false,
    }
}

/// A wait deadline: an instant on a clock, in nanoseconds.
#[derive(Clone, Copy, Debug)]
pub struct Deadline {
    clock: i32,
    ns: i128,
}

impl Deadline {
    /// `timeout` from now on `CLOCK_MONOTONIC` (`FUTEX_WAIT`).
    pub fn relative(timeout: &Timespec) -> SysResult<Self> {
        if !timeout.is_valid_duration() {
            return Err(Errno::EINVAL);
        }
        let now = clock_gettime(CLOCK_MONOTONIC)?.as_nanos();
        Ok(Self {
            clock: CLOCK_MONOTONIC,
            ns: now + timeout.as_nanos(),
        })
    }

    /// `at` on the given clock (`FUTEX_WAIT_BITSET`).
    pub fn absolute(at: &Timespec, realtime: bool) -> SysResult<Self> {
        if !at.is_valid_duration() {
            return Err(Errno::EINVAL);
        }
        Ok(Self {
            clock: if realtime {
                CLOCK_REALTIME
            } else {
                CLOCK_MONOTONIC
            },
            ns: at.as_nanos(),
        })
    }

    /// Milliseconds left, rounded up; `None` once expired.
    fn remaining_ms(&self) -> SysResult<Option<u32>> {
        let left = self.ns - clock_gettime(self.clock)?.as_nanos();
        if left <= 0 {
            return Ok(None);
        }
        let ms = (left + 999_999) / 1_000_000;
        // u32::MAX means INFINITE to WaitOnAddress.
        Ok(Some(ms.min(i128::from(u32::MAX - 1)) as u32))
    }
}

/// `FUTEX_WAIT`: sleeps while `*word == val`. `Ok` when a wake took the
/// thread, `EAGAIN` if the value differed, `ETIMEDOUT`, or `EINTR` for a
/// signal.
pub fn wait(word: &AtomicU32, val: u32, deadline: Option<Deadline>) -> SysResult<()> {
    sleep(word, val, deadline, FUTEX_BITSET_MATCH_ANY, true, false)
}

/// Joins the queue of `word` if it still holds `val` and sleeps until a
/// wake takes the thread, `deadline`, or (with `signals`) a signal; with
/// `shared` also until the word changes.
fn sleep(
    word: &AtomicU32,
    val: u32,
    deadline: Option<Deadline>,
    bitset: u32,
    signals: bool,
    shared: bool,
) -> SysResult<()> {
    // Read before the lock is taken: an unmapped word faults here.
    if word.load(Ordering::SeqCst) != val {
        return Err(Errno::EAGAIN);
    }
    let addr = word.as_ptr() as usize;
    let mine = AtomicU32::new(0);
    // A thread with signal state can be interrupted: senders wake it on
    // its own word. Such a wake that comes between the check and the sleep
    // is lost, so the thread sleeps at most a second at a time.
    let interruptible = if signals {
        crate::signal::sleeping_on(mine.as_ptr() as usize)
    } else {
        None
    };
    {
        let mut q = lock(shard(addr));
        if word.load(Ordering::SeqCst) != val {
            return Err(Errno::EAGAIN);
        }
        q.push(Waiter {
            addr,
            bitset,
            word: &mine,
        });
    }
    let mut looks = 0;
    let e = loop {
        if mine.load(Ordering::SeqCst) != 0 {
            return Ok(());
        }
        if shared && word.load(Ordering::SeqCst) != val {
            // Another process changed it: as if its wake had come.
            leave(addr, &mine);
            return Ok(());
        }
        if interruptible.is_some() && crate::signal::interrupted() {
            break Errno::EINTR;
        }
        let ms = match deadline {
            None => None,
            Some(d) => match d.remaining_ms() {
                Ok(Some(ms)) => Some(ms),
                Ok(None) => break Errno::ETIMEDOUT,
                Err(e) => break e,
            },
        };
        let ms = if interruptible.is_some() {
            Some(ms.unwrap_or(1000).min(1000))
        } else {
            ms
        };
        let ms = if shared {
            looks += 1;
            let look = if looks <= QUICK_LOOKS { 1 } else { LOOK_MS };
            Some(ms.unwrap_or(look).min(look))
        } else {
            ms
        };
        // The loop checks what ended the sleep: it can be a wake, a signal,
        // the timeout (a little early on the Linux clock) or nothing.
        os::wait_on_address(&mine, 0, ms);
    };
    // A wake that took the thread at the last moment counts, as on Linux:
    // the waker was told that it woke a thread.
    if leave(addr, &mine) { Err(e) } else { Ok(()) }
}

/// `FUTEX_WAKE`: wakes up to `n` waiters on `addr`, oldest first; returns
/// how many.
pub fn wake(addr: usize, n: i32) -> u32 {
    wake_matching(addr, n, FUTEX_BITSET_MATCH_ANY)
}

/// Wakes up to `n` waiters on `addr` whose bitset shares a bit with
/// `bitset`.
fn wake_matching(addr: usize, n: i32, bitset: u32) -> u32 {
    // Linux wakes at least one waiter even for n <= 0.
    let n = n.max(1) as u32;
    let mut woken = 0;
    loop {
        // Taken under the lock, woken after it. The sleeping threads' words
        // are only keys then: a thread that saw its word set may be gone.
        let mut keys = [0usize; 16];
        let mut taken = 0;
        {
            let mut q = lock(shard(addr));
            q.retain(|w| {
                let take = w.addr == addr
                    && w.bitset & bitset != 0
                    && taken < keys.len()
                    && woken + (taken as u32) < n;
                if take {
                    // SAFETY: the entry is in the queue, so its thread is
                    // still in `sleep` and the word is alive.
                    unsafe { &*w.word }.store(1, Ordering::SeqCst);
                    keys[taken] = w.word as usize;
                    taken += 1;
                }
                !take
            });
        }
        for k in &keys[..taken] {
            os::wake_one(*k);
        }
        woken += taken as u32;
        if taken < keys.len() || woken >= n {
            return woken;
        }
    }
}

/// `FUTEX_LOCK_PI` / `FUTEX_TRYLOCK_PI` (`try_only`): takes the PI futex
/// `word` for the calling thread.
pub fn lock_pi(word: &AtomicU32, deadline: Option<Deadline>, try_only: bool) -> SysResult<i64> {
    let me = crate::process::gettid() as u32;
    let addr = word.as_ptr() as usize;
    loop {
        let v = word.load(Ordering::SeqCst);
        let owner = v & FUTEX_TID_MASK;
        if owner == 0 {
            let others = waiters(addr);
            let mut new = me | (v & FUTEX_OWNER_DIED);
            if others > 0 {
                new |= FUTEX_WAITERS;
            }
            if word
                .compare_exchange(v, new, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break Ok(0);
            }
            continue;
        }
        if owner == me {
            break Err(Errno::EDEADLK);
        }
        if try_only {
            break Err(Errno::EAGAIN);
        }
        if !crate::sys::thread::is_own_thread(owner) {
            // The owner is gone and nobody marked the word.
            break Err(Errno::ESRCH);
        }
        let want = v | FUTEX_WAITERS;
        if v != want
            && word
                .compare_exchange(v, want, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            continue;
        }
        if let Some(d) = deadline
            && d.remaining_ms()?.is_none()
        {
            break Err(Errno::ETIMEDOUT);
        }
        // Bounded, so that an owner that ends without unlocking is noticed.
        // The loop checks the word and the deadline again, whatever ended
        // the sleep.
        let bound = Deadline::relative(&Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        })?;
        let until = match deadline {
            Some(d) if d.remaining_ms()?.is_none_or(|ms| ms < 1000) => d,
            _ => bound,
        };
        let _ = sleep(
            word,
            want,
            Some(until),
            FUTEX_BITSET_MATCH_ANY,
            false,
            false,
        );
    }
}

/// `FUTEX_UNLOCK_PI`: releases `word`, which the calling thread owns, and
/// wakes a waiter.
pub fn unlock_pi(word: &AtomicU32) -> SysResult<i64> {
    let me = crate::process::gettid() as u32;
    let v = word.load(Ordering::SeqCst);
    if v & FUTEX_TID_MASK != me {
        return Err(Errno::EPERM);
    }
    word.store(0, Ordering::SeqCst);
    wake(word.as_ptr() as usize, 1);
    Ok(0)
}

/// The `futex` system call. `word` is `uaddr` as a reference; the caller
/// checks it for NULL and alignment ([`check_uaddr`]).
pub fn futex(
    word: &AtomicU32,
    op: i32,
    val: u32,
    timeout: Option<&Timespec>,
    val3: u32,
) -> SysResult<i64> {
    let realtime = op & FUTEX_CLOCK_REALTIME != 0;
    let shared = || op & FUTEX_PRIVATE_FLAG == 0 && crate::mem::is_shared(word.as_ptr() as usize);
    match op & FUTEX_CMD_MASK {
        FUTEX_WAIT => {
            let d = timeout.map(Deadline::relative).transpose()?;
            sleep(word, val, d, FUTEX_BITSET_MATCH_ANY, true, shared()).map(|()| 0)
        }
        FUTEX_WAIT_BITSET => {
            if val3 == 0 {
                return Err(Errno::EINVAL);
            }
            let d = timeout
                .map(|t| Deadline::absolute(t, realtime))
                .transpose()?;
            sleep(word, val, d, val3, true, shared()).map(|()| 0)
        }
        FUTEX_WAKE | FUTEX_WAKE_BITSET => {
            if realtime {
                return Err(Errno::ENOSYS);
            }
            let bitset = if op & FUTEX_CMD_MASK == FUTEX_WAKE_BITSET {
                val3
            } else {
                FUTEX_BITSET_MATCH_ANY
            };
            if bitset == 0 {
                return Err(Errno::EINVAL);
            }
            Ok(i64::from(wake_matching(
                word.as_ptr() as usize,
                val as i32,
                bitset,
            )))
        }
        // FUTEX_LOCK_PI's timeout is on CLOCK_REALTIME; FUTEX_LOCK_PI2's on
        // CLOCK_MONOTONIC unless FUTEX_CLOCK_REALTIME is given.
        FUTEX_LOCK_PI | FUTEX_LOCK_PI2 => {
            let rt = realtime || op & FUTEX_CMD_MASK == FUTEX_LOCK_PI;
            let d = timeout.map(|t| Deadline::absolute(t, rt)).transpose()?;
            lock_pi(word, d, false)
        }
        FUTEX_TRYLOCK_PI => lock_pi(word, None, true),
        FUTEX_UNLOCK_PI => unlock_pi(word),
        _ => Err(Errno::ENOSYS),
    }
}

/// Wakes up to `n` waiters on `addr` (none for `n == 0`).
fn wake_n(addr: usize, n: u32) -> u32 {
    if n == 0 {
        0
    } else {
        wake(addr, n.min(i32::MAX as u32) as i32)
    }
}

/// `FUTEX_REQUEUE` / `FUTEX_CMP_REQUEUE` (with `expected`): wakes up to
/// `n_wake` waiters on `word` and moves up to `n_requeue` others to
/// `word2`. The ones to move are woken instead: a futex waiter treats that as a
/// spurious wake-up, checks its condition and waits again (on `word2`, if
/// that is where its condition now lives). Returns the number woken plus
/// the number "moved", as Linux does.
pub fn requeue(
    word: &AtomicU32,
    _word2: &AtomicU32,
    n_wake: u32,
    n_requeue: u32,
    expected: Option<u32>,
) -> SysResult<i64> {
    if n_wake > i32::MAX as u32 || n_requeue > i32::MAX as u32 {
        return Err(Errno::EINVAL);
    }
    if let Some(v) = expected
        && word.load(Ordering::SeqCst) != v
    {
        return Err(Errno::EAGAIN);
    }
    let addr = word.as_ptr() as usize;
    let woken = wake_n(addr, n_wake);
    let moved = wake_n(addr, n_requeue);
    Ok(i64::from(woken + moved))
}

/// `FUTEX_WAKE_OP`: applies the operation encoded in `val3` to `word2`
/// atomically, wakes up to `n` waiters on `word`, and up to `n2` on
/// `word2` if the old value of `word2` passes the encoded comparison.
pub fn wake_op(word: &AtomicU32, word2: &AtomicU32, n: u32, n2: u32, val3: u32) -> SysResult<i64> {
    let sext12 = |v: u32| (((v & 0xfff) << 20) as i32) >> 20;
    let op = (val3 >> 28) & 0xf;
    let cmp = (val3 >> 24) & 0xf;
    let mut oparg = sext12(val3 >> 12) as u32;
    let cmparg = sext12(val3);
    if op & 8 != 0 {
        // FUTEX_OP_OPARG_SHIFT
        if oparg > 31 {
            return Err(Errno::EINVAL);
        }
        oparg = 1 << oparg;
    }
    let f = |old: u32| -> Option<u32> {
        match op & 7 {
            0 => Some(oparg),
            1 => Some(old.wrapping_add(oparg)),
            2 => Some(old | oparg),
            3 => Some(old & !oparg),
            4 => Some(old ^ oparg),
            _ => None,
        }
    };
    if f(0).is_none() || cmp > 5 {
        return Err(Errno::ENOSYS);
    }
    let old = word2
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, f)
        .expect("operation checked above") as i32;
    let mut r = wake_n(word.as_ptr() as usize, n);
    let pass = match cmp {
        0 => old == cmparg,
        1 => old != cmparg,
        2 => old < cmparg,
        3 => old <= cmparg,
        4 => old > cmparg,
        _ => old >= cmparg,
    };
    if pass {
        r += wake_n(word2.as_ptr() as usize, n2);
    }
    Ok(i64::from(r))
}

/// Validates `uaddr` as Linux does before touching it.
pub fn check_uaddr(uaddr: usize) -> SysResult<()> {
    if uaddr == 0 {
        Err(Errno::EFAULT)
    } else if !uaddr.is_multiple_of(4) {
        Err(Errno::EINVAL)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const PRIV: i32 = FUTEX_PRIVATE_FLAG;

    #[test]
    fn pi_lock_protocol() {
        let word = Arc::new(AtomicU32::new(0));
        let me = crate::process::gettid() as u32;
        let op = |o: i32| o | PRIV;
        assert_eq!(futex(&word, op(FUTEX_LOCK_PI), 0, None, 0), Ok(0));
        assert_eq!(word.load(Ordering::SeqCst), me);
        assert_eq!(
            futex(&word, op(FUTEX_LOCK_PI), 0, None, 0),
            Err(Errno::EDEADLK)
        );
        // Another thread waits; its timeout passes first.
        let w = word.clone();
        let t = std::thread::spawn(move || {
            let past = Timespec::default();
            let r = futex(&w, op(FUTEX_LOCK_PI), 0, Some(&past), 0);
            assert_eq!(r, Err(Errno::ETIMEDOUT));
            assert_eq!(
                futex(&w, op(FUTEX_TRYLOCK_PI), 0, None, 0),
                Err(Errno::EAGAIN)
            );
            let r = futex(&w, op(FUTEX_LOCK_PI), 0, None, 0);
            let tid = crate::process::gettid() as u32;
            (r, w.load(Ordering::SeqCst) & FUTEX_TID_MASK == tid)
        });
        // Wait until it marks the word.
        let start = Instant::now();
        while word.load(Ordering::SeqCst) & FUTEX_WAITERS == 0 {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(word.load(Ordering::SeqCst) & FUTEX_TID_MASK, me);
        assert_eq!(futex(&word, op(FUTEX_UNLOCK_PI), 0, None, 0), Ok(0));
        let (r, owns) = t.join().unwrap();
        assert_eq!(r, Ok(0));
        assert!(owns);
        // Not the owner: EPERM; the owner ended: ESRCH.
        assert_eq!(
            futex(&word, op(FUTEX_UNLOCK_PI), 0, None, 0),
            Err(Errno::EPERM)
        );
        assert_eq!(
            futex(&word, op(FUTEX_LOCK_PI), 0, None, 0),
            Err(Errno::ESRCH)
        );
    }

    /// A word in shared memory that another mapping of it changes, as
    /// another process would: no wake comes.
    #[test]
    fn a_wait_on_shared_memory_sees_the_word_change() {
        use crate::linux::mman::{MAP_SHARED, PROT_READ, PROT_WRITE};
        let fd = crate::shm::memfd_create(b"futex", 0).unwrap();
        let f = crate::fd::FDS.get(fd).unwrap();
        f.downcast::<crate::shm::Shm>()
            .unwrap()
            .set_size(4096)
            .unwrap();
        let map = || crate::mem::mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0).unwrap();
        let (a, b) = (map(), map());
        // SAFETY: two live mappings of the same page, unmapped at the end.
        let (wa, wb) = unsafe { (&*(a as *const AtomicU32), &*(b as *const AtomicU32)) };
        assert!(crate::mem::is_shared(a));
        let t = std::thread::spawn(move || futex(wa, FUTEX_WAIT, 0, None, 0));
        let start = Instant::now();
        while waiters(a) < 1 {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::yield_now();
        }
        wb.store(1, Ordering::SeqCst);
        // Its waiters are those of another address.
        assert_eq!(futex(wb, FUTEX_WAKE, 1, None, 0), Ok(0));
        assert_eq!(t.join().unwrap(), Ok(0));
        assert_eq!(waiters(a), 0);
        // Without a change it still waits its whole time.
        let ms = Timespec {
            tv_sec: 0,
            tv_nsec: 60_000_000,
        };
        let start = Instant::now();
        assert_eq!(
            futex(wa, FUTEX_WAIT, 1, Some(&ms), 0),
            Err(Errno::ETIMEDOUT)
        );
        assert!(start.elapsed() >= Duration::from_millis(60));
        for m in [a, b] {
            crate::mem::munmap(m, 4096).unwrap();
        }
        crate::fd::FDS.close(fd).unwrap();
    }

    #[test]
    fn requeue_and_wake_op() {
        let w = Arc::new(AtomicU32::new(0));
        let w2 = AtomicU32::new(5);
        let mut threads = Vec::new();
        for _ in 0..3 {
            let w = w.clone();
            threads.push(std::thread::spawn(move || wait(&w, 0, None)));
        }
        while waiters(w.as_ptr() as usize) < 3 {
            std::thread::yield_now();
        }
        assert_eq!(requeue(&w, &w2, 1, 1, Some(7)), Err(Errno::EAGAIN));
        // One woken, two "moved" (woken as well).
        assert_eq!(requeue(&w, &w2, 1, 5, Some(0)), Ok(3));
        for t in threads {
            assert_eq!(t.join().unwrap(), Ok(()));
        }
        assert_eq!(requeue(&w, &w2, 1, 1, None), Ok(0));

        // FUTEX_OP(ADD, 3, CMP_EQ, 5): w2 += 3, wake on w2 if it was 5.
        let val3 = (1 << 28) | (3 << 12) | 5;
        assert_eq!(wake_op(&w, &w2, 1, 1, val3), Ok(0));
        assert_eq!(w2.load(Ordering::SeqCst), 8);
        // OPARG_SHIFT: w2 |= 1 << 4.
        let val3 = ((8 | 2) << 28) | (4 << 12);
        wake_op(&w, &w2, 1, 1, val3).unwrap();
        assert_eq!(w2.load(Ordering::SeqCst), 24);
        assert_eq!(wake_op(&w, &w2, 1, 1, 7 << 28), Err(Errno::ENOSYS));
    }

    #[test]
    fn wait_value_mismatch() {
        let w = AtomicU32::new(1);
        assert_eq!(futex(&w, FUTEX_WAIT | PRIV, 0, None, 0), Err(Errno::EAGAIN));
    }

    #[test]
    fn wait_times_out() {
        let w = AtomicU32::new(0);
        let start = Instant::now();
        let t = Timespec {
            tv_sec: 0,
            tv_nsec: 30_000_000,
        };
        assert_eq!(
            futex(&w, FUTEX_WAIT | PRIV, 0, Some(&t), 0),
            Err(Errno::ETIMEDOUT)
        );
        assert!(start.elapsed() >= Duration::from_millis(30));
        // Absolute deadline in the past, realtime clock.
        assert_eq!(
            futex(
                &w,
                FUTEX_WAIT_BITSET | PRIV | FUTEX_CLOCK_REALTIME,
                0,
                Some(&Timespec::default()),
                FUTEX_BITSET_MATCH_ANY
            ),
            Err(Errno::ETIMEDOUT)
        );
    }

    #[test]
    fn wake_without_waiters() {
        let w = AtomicU32::new(0);
        assert_eq!(futex(&w, FUTEX_WAKE | PRIV, 10, None, 0), Ok(0));
    }

    #[test]
    fn wake_counts_and_wakes() {
        let w = Arc::new(AtomicU32::new(0));
        let n = 4;
        let returned = Arc::new(AtomicU32::new(0));
        let threads: Vec<_> = (0..n)
            .map(|_| {
                let (w, returned) = (w.clone(), returned.clone());
                std::thread::spawn(move || {
                    while w.load(Ordering::SeqCst) == 0 {
                        let r = futex(&w, FUTEX_WAIT | PRIV, 0, None, 0);
                        assert!(matches!(r, Ok(0) | Err(Errno::EAGAIN)), "{r:?}");
                        returned.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        // Wait until all four are registered.
        let addr = w.as_ptr() as usize;
        let start = Instant::now();
        while waiters(addr) < n {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::yield_now();
        }
        // One wake without changing the value: exactly one returns and goes
        // back to sleep.
        assert_eq!(futex(&w, FUTEX_WAKE | PRIV, 1, None, 0), Ok(1));
        while returned.load(Ordering::SeqCst) < 1 || waiters(addr) < n {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::yield_now();
        }
        assert_eq!(returned.load(Ordering::SeqCst), 1);
        w.store(1, Ordering::SeqCst);
        assert_eq!(
            futex(&w, FUTEX_WAKE | PRIV, i32::MAX as u32, None, 0),
            Ok(i64::from(n))
        );
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(waiters(addr), 0);
    }

    #[test]
    fn bitset_rules() {
        let w = AtomicU32::new(0);
        assert_eq!(futex(&w, FUTEX_WAIT_BITSET, 0, None, 0), Err(Errno::EINVAL));
        assert_eq!(futex(&w, FUTEX_WAKE_BITSET, 1, None, 0), Err(Errno::EINVAL));
        assert_eq!(
            futex(&w, FUTEX_WAKE_BITSET, 1, None, FUTEX_BITSET_MATCH_ANY),
            Ok(0)
        );
        assert_eq!(
            futex(&w, FUTEX_WAKE | FUTEX_CLOCK_REALTIME, 1, None, 0),
            Err(Errno::ENOSYS)
        );
        assert_eq!(
            futex(&w, 11 /* WAIT_REQUEUE_PI */, 0, None, 0),
            Err(Errno::ENOSYS)
        );
        let bad = Timespec {
            tv_sec: 0,
            tv_nsec: -1,
        };
        assert_eq!(futex(&w, FUTEX_WAIT, 0, Some(&bad), 0), Err(Errno::EINVAL));
        assert_eq!(check_uaddr(0), Err(Errno::EFAULT));
        assert_eq!(check_uaddr(2), Err(Errno::EINVAL));
    }

    #[test]
    fn a_bitset_wake_takes_only_matching_waiters() {
        let w = Arc::new(AtomicU32::new(0));
        let waiter = |bits: u32| {
            let w = w.clone();
            std::thread::spawn(move || futex(&w, FUTEX_WAIT_BITSET | PRIV, 0, None, bits))
        };
        let (reader, writer) = (waiter(1), waiter(2));
        while waiters(w.as_ptr() as usize) < 2 {
            std::thread::yield_now();
        }
        let op = FUTEX_WAKE_BITSET | PRIV;
        assert_eq!(futex(&w, op, 10, None, 4), Ok(0));
        assert_eq!(futex(&w, op, 10, None, 2), Ok(1));
        assert_eq!(writer.join().unwrap(), Ok(0));
        assert_eq!(waiters(w.as_ptr() as usize), 1);
        assert_eq!(futex(&w, FUTEX_WAKE | PRIV, 10, None, 0), Ok(1));
        assert_eq!(reader.join().unwrap(), Ok(0));
    }

    /// A timed wait nobody wakes lasts its whole time, whatever wakes of
    /// other words and of its own sleeping word arrive: ART's
    /// `Object.wait(timeout)` returns when this does.
    #[test]
    fn a_wait_without_a_wake_never_returns_early() {
        let w = Arc::new(AtomicU32::new(0));
        let addr = w.as_ptr() as usize;
        let t = {
            let w = w.clone();
            std::thread::spawn(move || {
                let t = Timespec {
                    tv_sec: 0,
                    tv_nsec: 300_000_000,
                };
                let start = Instant::now();
                (
                    futex(&w, FUTEX_WAIT | PRIV, 0, Some(&t), 0),
                    start.elapsed(),
                )
            })
        };
        while waiters(addr) < 1 && !t.is_finished() {
            std::thread::yield_now();
        }
        // What made `WaitOnAddress` return on the futex word.
        while !t.is_finished() {
            os::wake_all(addr);
            for q in lock(shard(addr)).iter().filter(|q| q.addr == addr) {
                os::wake_one(q.word as usize);
            }
            wake(addr + 4, 1);
            std::thread::yield_now();
        }
        let (r, took) = t.join().unwrap();
        assert_eq!(r, Err(Errno::ETIMEDOUT));
        assert!(took >= Duration::from_millis(300), "{took:?}");
    }

    /// Wakes and timeouts that race: every wake that says it took a waiter
    /// is seen by one, so no wake-up is lost.
    #[test]
    fn wakes_and_timeouts_agree() {
        let w = Arc::new(AtomicU32::new(0));
        let woken = Arc::new(AtomicU32::new(0));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (w, woken) = (w.clone(), woken.clone());
                std::thread::spawn(move || {
                    let t = Timespec {
                        tv_sec: 0,
                        tv_nsec: 500_000,
                    };
                    for _ in 0..300 {
                        match futex(&w, FUTEX_WAIT | PRIV, 0, Some(&t), 0) {
                            Ok(_) => {
                                woken.fetch_add(1, Ordering::SeqCst);
                            }
                            r => assert_eq!(r, Err(Errno::ETIMEDOUT)),
                        }
                    }
                })
            })
            .collect();
        let mut sent = 0;
        while threads.iter().any(|t| !t.is_finished()) {
            sent += wake(w.as_ptr() as usize, 1);
            std::thread::yield_now();
        }
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(woken.load(Ordering::SeqCst), sent);
        assert_eq!(waiters(w.as_ptr() as usize), 0);
    }
}
