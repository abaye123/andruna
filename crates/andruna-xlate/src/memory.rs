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

/// A guest `mmap(.., len, prot, flags, ..)` returned `addr`.
pub fn mapped(addr: u64, len: u64, prot: u64, flags: u64) {
    let end = page_end(addr, len);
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
    registry::remove_code(addr, page_end(addr, len));
}

/// Whether `[addr, addr + len)` held guest code before an `mremap`.
pub fn was_code(addr: u64, len: u64) -> bool {
    registry::any_code_in(addr, page_end(addr, len))
}

/// A guest `mremap(old, old_len, new_len, ..)` returned `new`; `code`:
/// what [`was_code`] said before the call.
pub fn remapped(old: u64, old_len: u64, new: u64, new_len: u64, code: bool) {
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
}
