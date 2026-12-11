//! What happened to descriptors lately, for crash reports.
//!
//! bionic's fdsan ends a process that closes or adopts a descriptor another
//! owner holds. The stack of that moment shows who found the conflict, not
//! who caused it: typically an earlier close of a descriptor the closer did
//! not own. This keeps the last opens, closes and duplications, with the
//! thread that made them.
//!
//! The standard descriptors (0 to 2) also keep the caller's stack and have
//! their own list, which other descriptors cannot push out: the process
//! starts with them and nothing has to close them. Where their numbers are
//! kept ([`crate::fd::FdTable::keep_standard`]), a close of one is told at
//! once too, since no conflict follows that would name the closer. A stack
//! costs too much for every descriptor.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};

/// Operations kept for all descriptors, and for the standard ones.
const KEPT: usize = 256;
const KEPT_STANDARD: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// `open`, `socket`, `dup` and the like: the number is in use.
    Opened,
    Closed,
    /// `dup2`, `dup3`: the number refers to something else from here on.
    Replaced,
}

impl Op {
    pub fn word(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Closed => "closed",
            Self::Replaced => "replaced",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Record {
    pub fd: i32,
    pub op: Op,
    /// What it is ([`crate::fd::FileOps::kind_name`]).
    pub kind: &'static str,
    pub tid: i32,
    pub at: Instant,
    /// Code addresses, innermost first; standard descriptors only.
    pub stack: Vec<u64>,
}

impl Record {
    pub fn age(&self) -> Duration {
        self.at.elapsed()
    }
}

#[derive(Default)]
struct History {
    all: VecDeque<Record>,
    standard: VecDeque<Record>,
}

static HISTORY: Mutex<History> = Mutex::new(History {
    all: VecDeque::new(),
    standard: VecDeque::new(),
});

static STACK: OnceLock<fn() -> Vec<u64>> = OnceLock::new();

/// Registers the function that returns the calling guest code's stack. The
/// first registration stays.
pub fn set_stack_hook(f: fn() -> Vec<u64>) {
    let _ = STACK.set(f);
}

static CLOSED: OnceLock<fn(&Record)> = OnceLock::new();

/// Registers what hears that a standard descriptor was closed whose number
/// is kept. The first registration stays.
pub fn set_standard_closed_hook(f: fn(&Record)) {
    let _ = CLOSED.set(f);
}

pub(crate) fn record(fd: i32, op: Op, kind: &'static str, kept: bool) {
    let standard = (0..3).contains(&fd);
    let stack = match STACK.get() {
        Some(f) if standard => f(),
        _ => Vec::new(),
    };
    let r = Record {
        fd,
        op,
        kind,
        tid: crate::process::gettid(),
        at: Instant::now(),
        stack,
    };
    if standard
        && kept
        && op == Op::Closed
        && let Some(f) = CLOSED.get()
    {
        f(&r);
    }
    let mut g = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let (list, kept) = if standard {
        (&mut g.standard, KEPT_STANDARD)
    } else {
        (&mut g.all, KEPT)
    };
    if list.len() == kept {
        list.pop_front();
    }
    list.push_back(r);
}

/// The kept operations on `fd`, oldest first. Empty too when another thread
/// is recording (a crash report must not wait).
pub fn of(fd: i32) -> Vec<Record> {
    let g = match HISTORY.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return Vec::new(),
    };
    let list = if (0..3).contains(&fd) {
        &g.standard
    } else {
        &g.all
    };
    list.iter().filter(|r| r.fd == fd).cloned().collect()
}
