//! Code the guest makes executable at run time (ADR 0216).
//!
//! Guest code that writes arm64 instructions into memory and runs them
//! (JIT compilers, game engines, packers that unpack themselves) makes the
//! memory executable with `mmap` or `mprotect`, through libc or directly
//! (`syscall()`, `svc #0`). The translator sees those calls, as overrides
//! and in its system call table, and keeps the registry of guest code in
//! step with them:
//!
//! - `PROT_EXEC` in an `mmap`, `mprotect` or `pkey_mprotect`: the pages
//!   become guest code; translations made of them before are dropped.
//! - `PROT_EXEC` taken away (the write half of a W^X flip), `munmap`, an
//!   `mmap` that replaces the pages, or `mremap`: the pages stop being
//!   guest code and their translations are dropped; `mremap` moves the
//!   code with the mapping. `madvise` that discards the pages drops the
//!   translations.
//! - Code changed in place (`PROT_WRITE | PROT_EXEC`, or a second mapping
//!   of the same memory) is dropped by the guest's own cache maintenance
//!   (`ic ivau`), as the architecture requires (`cpu.rs`, `cb_icache`).
//!
//! The host never gets `PROT_EXEC` from guest code: arm64 code is never
//! run by the x64 processor, and x64 code calling into it must fault on
//! the page so that the translator takes the call (`entry.rs`), as for
//! the libraries the loader maps. Executable pages stay readable, since
//! the JIT reads the instructions.
//!
//! Pages that hold x64 code are not guest code, whatever the guest asks
//! for them: an `mprotect` with `PROT_EXEC` on a page of an x86_64
//! library (libart's text, which an arm64 hooking library finds with
//! `dlsym` and makes writable to patch) keeps the page x64 code, and the
//! host gets the protection as asked, execute included. Registering such
//! a page took execute from the host, so the next x64 call into it
//! faulted into the translator, which ran x64 bytes as arm64 and raised
//! SIGILL (report #110, `com.dreame.smartlife`). A page is x64 code when
//! the host can execute it now (guest code never is), or when the guest
//! took execute from such a page before (the write half of a W^X flip on
//! x64 code), until it is unmapped or mapped over.

use std::sync::RwLock;

use crate::registry;

pub const PROT_READ: u64 = 1;
pub const PROT_EXEC: u64 = 4;
/// `MAP_FIXED` and `MAP_FIXED_NOREPLACE` (the same on arm64 and x86_64).
const MAP_FIXED: u64 = 0x10;
const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;
/// `madvise` advice that discards the contents of private pages.
const MADV_DONTNEED: u64 = 4;
const MADV_FREE: u64 = 8;
const MADV_REMOVE: u64 = 9;

const PAGE: u64 = 4096;

fn page_end(addr: u64, len: u64) -> u64 {
    addr.saturating_add(len).saturating_add(PAGE - 1) & !(PAGE - 1)
}

/// The protection the host gets for a guest request.
pub fn host_prot(prot: u64) -> u64 {
    let prot = prot & 0xffff_ffff;
    if prot & PROT_EXEC != 0 {
        (prot & !PROT_EXEC) | PROT_READ
    } else {
        prot
    }
}

/// Ranges of x64 code the guest took `PROT_EXEC` from, sorted and
/// without overlaps: a later `PROT_EXEC` gives them back to the host.
static HOST_CODE_HELD: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

fn held_in(start: u64, end: u64) -> Vec<(u64, u64)> {
    HOST_CODE_HELD
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|r| r.0 < end && r.1 > start)
        .copied()
        .collect()
}

fn hold(start: u64, end: u64) {
    let mut v = HOST_CODE_HELD.write().unwrap_or_else(|e| e.into_inner());
    v.push((start, end));
    *v = merge(std::mem::take(&mut *v));
}

fn release(start: u64, end: u64) {
    let mut v = HOST_CODE_HELD.write().unwrap_or_else(|e| e.into_inner());
    if !v.iter().any(|r| r.0 < end && r.1 > start) {
        return;
    }
    let mut out = Vec::with_capacity(v.len() + 1);
    for &(s, e) in v.iter() {
        if e <= start || s >= end {
            out.push((s, e));
            continue;
        }
        if s < start {
            out.push((s, start));
        }
        if e > end {
            out.push((end, e));
        }
    }
    *v = out;
}

/// Sorts `v` and merges ranges that overlap or touch.
fn merge(mut v: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    v.retain(|r| r.1 > r.0);
    v.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(v.len());
    for (s, e) in v {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// The parts of `[start, end)` the host can execute now: committed pages
/// with any execute protection.
fn host_executable(start: u64, end: u64) -> Vec<(u64, u64)> {
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, VirtualQuery,
    };
    let exec =
        PAGE_EXECUTE.0 | PAGE_EXECUTE_READ.0 | PAGE_EXECUTE_READWRITE.0 | PAGE_EXECUTE_WRITECOPY.0;
    let mut out = vec![];
    let mut a = start;
    while a < end {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries the address; writes only `mbi`.
        let n = unsafe {
            VirtualQuery(
                Some(a as *const core::ffi::c_void),
                &mut mbi,
                core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 {
            break;
        }
        let region_end = (mbi.BaseAddress as u64).saturating_add(mbi.RegionSize as u64);
        if region_end <= a {
            break;
        }
        if mbi.State == MEM_COMMIT && mbi.Protect.0 & exec != 0 {
            out.push((a, region_end.min(end)));
        }
        a = region_end;
    }
    out
}

/// One host call of a guest `mprotect`: `len` bytes at `addr`, which hold
/// x64 code (`host_code`) or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub addr: u64,
    pub len: u64,
    pub host_code: bool,
}

impl Piece {
    /// The protection the host gets for the guest's `prot`: as asked for
    /// x64 code, else without execute ([`host_prot`]).
    pub fn host_prot(&self, prot: u64) -> u64 {
        if self.host_code {
            prot & 0xffff_ffff
        } else {
            host_prot(prot)
        }
    }
}

/// Cuts `[start, end)` into runs that lie in `host` (sorted ranges
/// without overlaps) and runs that do not, in address order.
fn split(start: u64, end: u64, host: &[(u64, u64)]) -> Vec<Piece> {
    let mut out: Vec<Piece> = vec![];
    let mut push = |s: u64, e: u64, host_code: bool| {
        if e <= s {
            return;
        }
        match out.last_mut() {
            Some(p) if p.host_code == host_code && p.addr + p.len == s => p.len += e - s,
            _ => out.push(Piece {
                addr: s,
                len: e - s,
                host_code,
            }),
        }
    };
    let mut a = start;
    for &(s, e) in host {
        let (s, e) = (s.max(start), e.min(end));
        if e <= s {
            continue;
        }
        push(a, s, false);
        push(s, e, true);
        a = e;
    }
    push(a, end, false);
    out
}

/// How a guest `mprotect(addr, len, ..)` reaches the host: one piece per
/// run of pages that hold x64 code or not. A call the host refuses
/// anyway (a misaligned address) or one without x64 code is one piece
/// with the guest's own arguments.
pub fn protect_pieces(addr: u64, len: u64) -> Vec<Piece> {
    let end = page_end(addr, len);
    let whole = vec![Piece {
        addr,
        len,
        host_code: false,
    }];
    if !addr.is_multiple_of(PAGE) || end <= addr {
        return whole;
    }
    let mut host = host_executable(addr, end);
    host.extend(held_in(addr, end));
    if host.is_empty() {
        return whole;
    }
    split(addr, end, &merge(host))
}

/// The host applied `pieces` of a guest `mprotect` with `prot`.
pub fn protected_pieces(pieces: &[Piece], prot: u64) {
    for p in pieces {
        if p.host_code {
            let end = page_end(p.addr, p.len);
            if prot & 0xffff_ffff & PROT_EXEC != 0 {
                release(p.addr, end);
            } else {
                hold(p.addr, end);
            }
        } else {
            protected(p.addr, p.len, prot);
        }
    }
}

/// A guest `mmap(.., len, prot, flags, ..)` returned `addr`.
pub fn mapped(addr: u64, len: u64, prot: u64, flags: u64) {
    let end = page_end(addr, len);
    release(addr, end);
    if prot & PROT_EXEC != 0 {
        registry::register_run_time_code(addr, end);
    } else if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 || registry::any_code_in(addr, end) {
        // New memory over old code (or over a range the guest's code
        // was released from without the translator seeing it).
        registry::remove_code(addr, end);
    }
}

/// A guest `mprotect(addr, len, prot)` succeeded.
pub fn protected(addr: u64, len: u64, prot: u64) {
    let end = page_end(addr, len);
    if prot & 0xffff_ffff & PROT_EXEC != 0 {
        registry::register_run_time_code(addr, end);
    } else {
        registry::remove_code(addr, end);
    }
}

/// A guest `munmap(addr, len)` succeeded.
pub fn unmapped(addr: u64, len: u64) {
    release(addr, page_end(addr, len));
    registry::remove_code(addr, page_end(addr, len));
}

/// Whether `[addr, addr + len)` held guest code before an `mremap`.
pub fn was_code(addr: u64, len: u64) -> bool {
    registry::any_code_in(addr, page_end(addr, len))
}

/// A guest `mremap(old, old_len, new_len, ..)` returned `new`; `code`:
/// what [`was_code`] said before the call.
pub fn remapped(old: u64, old_len: u64, new: u64, new_len: u64, code: bool) {
    release(old, page_end(old, old_len));
    release(new, page_end(new, new_len));
    registry::remove_code(old, page_end(old, old_len));
    if code {
        registry::register_run_time_code(new, page_end(new, new_len));
    }
}

/// A guest `madvise(addr, len, advice)` succeeded: advice that discards
/// pages changes the code in them.
pub fn advised(addr: u64, len: u64, advice: u64) {
    let end = page_end(addr, len);
    if matches!(
        advice & 0xffff_ffff,
        MADV_DONTNEED | MADV_FREE | MADV_REMOVE
    ) && registry::any_code_in(addr, end)
    {
        registry::invalidate_all(addr, end - addr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_never_gets_exec() {
        assert_eq!(host_prot(PROT_READ | PROT_EXEC), PROT_READ);
        assert_eq!(host_prot(PROT_EXEC), PROT_READ);
        assert_eq!(host_prot(3 | PROT_EXEC), 3);
        assert_eq!(host_prot(3), 3);
        assert_eq!(host_prot(0), 0);
    }

    #[test]
    fn regions_follow_the_guests_calls() {
        let a = 0x5_0000_0000u64;
        mapped(a, 3 * PAGE, PROT_READ | PROT_EXEC, 0x22);
        assert!(registry::is_code(a) && registry::is_code(a + 3 * PAGE - 1));
        assert!(!registry::is_code(a + 3 * PAGE));
        // The write half of a W^X flip on the middle page.
        protected(a + PAGE, PAGE, 3);
        assert!(registry::is_code(a));
        assert!(!registry::is_code(a + PAGE));
        assert!(registry::is_code(a + 2 * PAGE));
        protected(a + PAGE, 10, PROT_READ | PROT_EXEC);
        assert!(registry::is_code(a + PAGE + 4000));
        // Moved by mremap.
        let code = was_code(a, 3 * PAGE);
        assert!(code);
        let b = 0x6_0000_0000u64;
        remapped(a, 3 * PAGE, b, 4 * PAGE, code);
        assert!(!registry::is_code(a));
        assert!(registry::is_code(b + 4 * PAGE - 1));
        // Replaced by a fixed data mapping, then unmapped.
        mapped(b, PAGE, 3, 0x32);
        assert!(!registry::is_code(b));
        assert!(registry::is_code(b + PAGE));
        unmapped(b, 4 * PAGE);
        assert!(!registry::any_code_in(b, b + 4 * PAGE));
        assert!(registry::code_at(a).is_none());
    }

    fn piece(addr: u64, len: u64, host_code: bool) -> Piece {
        Piece {
            addr,
            len,
            host_code,
        }
    }

    #[test]
    fn split_cuts_runs_of_x64_code() {
        let a = 0x10_0000u64;
        // Nothing is x64 code.
        assert_eq!(split(a, a + 3 * PAGE, &[]), vec![piece(a, 3 * PAGE, false)]);
        // All of it, from a host range that is larger.
        assert_eq!(
            split(a, a + 2 * PAGE, &[(a - PAGE, a + 5 * PAGE)]),
            vec![piece(a, 2 * PAGE, true)]
        );
        // The middle page, then the last two.
        assert_eq!(
            split(
                a,
                a + 5 * PAGE,
                &[(a + PAGE, a + 2 * PAGE), (a + 3 * PAGE, a + 9 * PAGE)]
            ),
            vec![
                piece(a, PAGE, false),
                piece(a + PAGE, PAGE, true),
                piece(a + 2 * PAGE, PAGE, false),
                piece(a + 3 * PAGE, 2 * PAGE, true),
            ]
        );
        assert_eq!(
            merge(vec![(5, 9), (1, 3), (3, 4), (8, 12), (20, 20)]),
            vec![(1, 4), (5, 12)]
        );
    }

    /// An `mprotect` with `PROT_EXEC` on a page the host executes (as an
    /// x86_64 library's text) keeps it x64 code: the host gets execute and
    /// no guest code is registered. A W^X flip on it (execute taken away,
    /// then given back) stays x64 code too.
    #[test]
    fn x64_code_stays_x64_code() {
        use windows::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
        };
        // SAFETY: fresh private pages the test keeps.
        let code = unsafe {
            VirtualAlloc(
                None,
                2 * PAGE as usize,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_EXECUTE_READ,
            )
        } as u64;
        // SAFETY: as above.
        let data = unsafe {
            VirtualAlloc(
                None,
                PAGE as usize,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as u64;
        assert!(code != 0 && data != 0);
        let rwx = 3 | PROT_EXEC;

        let p = protect_pieces(code, 2 * PAGE);
        assert_eq!(p, vec![piece(code, 2 * PAGE, true)]);
        assert_eq!(p[0].host_prot(rwx), rwx, "the host keeps execute");
        protected_pieces(&p, rwx);
        assert!(!registry::any_code_in(code, code + 2 * PAGE));

        // The write half of a W^X flip: remembered as x64 code even
        // though the host (after the real call) no longer executes it.
        let p = protect_pieces(code, PAGE);
        assert_eq!(p, vec![piece(code, PAGE, true)]);
        assert_eq!(p[0].host_prot(3), 3);
        protected_pieces(&p, 3);
        assert_eq!(held_in(code, code + PAGE), vec![(code, code + PAGE)]);
        // SAFETY: the test's own page; what the host's mprotect does.
        unsafe {
            let mut old = windows::Win32::System::Memory::PAGE_PROTECTION_FLAGS(0);
            windows::Win32::System::Memory::VirtualProtect(
                code as *const _,
                PAGE as usize,
                PAGE_READWRITE,
                &mut old,
            )
            .unwrap();
        }
        let p = protect_pieces(code, PAGE);
        assert_eq!(p, vec![piece(code, PAGE, true)]);
        assert_eq!(p[0].host_prot(PROT_READ | PROT_EXEC), PROT_READ | PROT_EXEC);
        protected_pieces(&p, PROT_READ | PROT_EXEC);
        assert!(held_in(code, code + PAGE).is_empty());
        assert!(!registry::is_code(code));

        // Data memory made executable is guest code, as before.
        let p = protect_pieces(data, PAGE);
        assert_eq!(p, vec![piece(data, PAGE, false)]);
        assert_eq!(p[0].host_prot(rwx), 3);
        protected_pieces(&p, rwx);
        assert!(registry::is_code(data));
        unmapped(data, PAGE);
        assert!(!registry::is_code(data));

        // Unmapping forgets a held range.
        protected_pieces(&[piece(code + PAGE, PAGE, true)], 3);
        assert!(!held_in(code, code + 2 * PAGE).is_empty());
        unmapped(code, 2 * PAGE);
        assert!(held_in(code, code + 2 * PAGE).is_empty());

        // A misaligned address goes to the host as it is (EINVAL there).
        assert_eq!(
            protect_pieces(code + 1, 10),
            vec![piece(code + 1, 10, false)]
        );
    }
}
