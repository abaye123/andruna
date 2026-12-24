//! Go's pointer to the running goroutine, in a place that needs no
//! exception (ADR 0213, amendment of 2026-12-24).
//!
//! Go keeps it in bionic's `TLS_SLOT_APP`. Its code loads the offset of the
//! slot from a variable (`runtime.tls_g`) and accesses `fs:[offset]`, after
//! every call of code that is not its own among others:
//!
//! ```text
//!     mov  r14, [rip + tls_g]
//!     mov  r14, fs:[r14]
//! ```
//!
//! Windows sets the base of FS to 0 when it takes the processor from a
//! thread, and the next access is an exception that sets it again
//! ([`crate::tls`]). Here that is an exception on a goroutine's stack, which
//! has no room for one ([`super::direct`]). The base of GS always stays: it
//! is the TEB, which has slots for each thread too. So in a library made
//! with Go the goroutine pointer lives in one of those. [`find`] finds the
//! loads of the offset and the accesses that use it, and [`redirect`] makes
//! the load one of the TEB slot's offset and the access one by GS. Both
//! instructions keep their length and do nothing else than before.

use std::collections::{BTreeSet, HashSet};

use iced_x86::{
    Code, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register,
};

use super::{Edit, Range, Text, decode, direct, rewrite};

/// The offset of `TLS_SLOT_APP` from the thread pointer, which
/// `runtime.tls_g` has from the start on Android 10 and later.
const APP_SLOT: u64 = 16;

/// `mov r64, [rip + distance]`.
const LOAD: usize = 7;

/// The most instructions looked at after one load.
const STEPS: usize = 256;

/// The instructions that access the goroutine pointer, ascending.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Uses {
    /// Those that load the offset of its slot into a register.
    pub loads: Vec<u64>,
    /// Those that access the slot at that offset.
    pub accesses: Vec<u64>,
}

/// What a load of the offset is for.
enum Use {
    /// These accesses of the slot.
    Slot(Vec<u64>),
    /// Other slots: `runtime.rt0_go` finds the thread pointer itself with
    /// `fs:[offset - 16]`.
    Other(Vec<u64>),
}

/// Finds them in the code `ranges` of a library made with Go; `word` reads
/// 8 bytes of its data. `None` when there are none, or when one of them is
/// not understood: then all of them must stay as they are, since they all
/// have to mean the same slot.
pub(super) fn find(ranges: &[Range<'_>], word: impl Fn(u64) -> Option<u64>) -> Option<Uses> {
    let code = Text { ranges };
    let variable = variable(ranges, word)?;
    let mut uses = Uses::default();
    let mut accesses = BTreeSet::new();
    let mut others = BTreeSet::new();
    let mut functions = vec![];
    for load in loads(ranges).filter(|l| l.1 == variable).map(|l| l.0) {
        match follow(&code, load)? {
            Use::Slot(v) => {
                // What the compiler makes; the runtime's assembly code does
                // more with the offset.
                if v != [load + LOAD as u64] || !is_whole(&code, v[0]) {
                    functions.push(load);
                }
                uses.loads.push(load);
                accesses.extend(v);
            }
            Use::Other(v) => {
                functions.push(load);
                others.extend(v);
            }
        }
    }
    // Every access in the functions the runtime wrote by hand has its load.
    for load in functions {
        let all = direct::function(&code, load)?;
        let known = |i: &Instruction| accesses.contains(&i.ip()) || others.contains(&i.ip());
        if all.iter().any(|i| by_fs(i) && !known(i)) || accesses.intersection(&others).count() != 0
        {
            return None;
        }
    }
    uses.accesses = accesses.into_iter().collect();
    (!uses.loads.is_empty()).then_some(uses)
}

/// Whether the access at `ip` overwrites the register with the offset, so
/// that nothing after it uses that.
fn is_whole(code: &Text<'_>, ip: u64) -> bool {
    decode(code, ip)
        .is_some_and(|i| i.op0_kind() == OpKind::Register && i.op0_register() == i.memory_base())
}

/// The instructions `mov r64, [rip + distance]` and the addresses they read.
/// Every place with their bytes counts, whether or not one starts there; the
/// address tells.
fn loads<'a>(ranges: &'a [Range<'a>]) -> impl Iterator<Item = (u64, u64)> + 'a {
    ranges.iter().flat_map(|r| {
        r.bytes
            .windows(LOAD)
            .enumerate()
            .filter(|(_, w)| w[1] == 0x8b && matches!(w[0], 0x48 | 0x4c) && w[2] & 0xc7 == 0x05)
            .map(|(i, w)| {
                let at = r.addr + i as u64;
                let distance = i64::from(i32::from_le_bytes([w[3], w[4], w[5], w[6]]));
                (at, (at + LOAD as u64).wrapping_add_signed(distance))
            })
    })
}

/// The address of `runtime.tls_g`: the variable whose value is followed by
/// an access of FS at that offset. Code in C that uses thread-local
/// variables looks the same, but the offsets of those are others.
fn variable(ranges: &[Range<'_>], word: impl Fn(u64) -> Option<u64>) -> Option<u64> {
    let code = Text { ranges };
    let mut found = HashSet::new();
    for (at, target) in loads(ranges) {
        let next = at + LOAD as u64;
        if !found.contains(&target)
            && code.at(next).is_some_and(|b| b[0] == 0x64)
            && decode(&code, next)
                .is_some_and(|i| is_access(&i) && i.memory_base() == loaded(&code, at))
            && word(target) == Some(APP_SLOT)
        {
            found.insert(target);
        }
    }
    let mut found = found.into_iter();
    let one = found.next()?;
    found.next().is_none().then_some(one)
}

/// The register the load at `at` writes.
fn loaded(code: &Text<'_>, at: u64) -> Register {
    decode(code, at).map_or(Register::None, |i| i.op0_register())
}

/// Whether `i` accesses memory by FS and a register.
fn by_fs(i: &Instruction) -> bool {
    i.segment_prefix() == Register::FS && i.memory_base() != Register::None
}

/// Whether `i` is a `mov` from or to `fs:[register]`.
fn is_access(i: &Instruction) -> bool {
    by_fs(i)
        && i.mnemonic() == Mnemonic::Mov
        && i.memory_index() == Register::None
        && i.memory_displacement64() == 0
}

/// Follows the offset the load at `load` puts into a register to all its
/// uses. A call ends a path, unless the function called [`keeps`] it.
fn follow(code: &Text<'_>, load: u64) -> Option<Use> {
    let first = decode(code, load)?;
    let register = first.op0_register();
    let mut info = InstructionInfoFactory::new();
    let (mut slot, mut other) = (BTreeSet::new(), BTreeSet::new());
    let mut seen = BTreeSet::new();
    let mut work = vec![first.next_ip()];
    while let Some(mut ip) = work.pop() {
        while seen.insert(ip) {
            if seen.len() > STEPS {
                return None;
            }
            let i = decode(code, ip)?;
            let used: Vec<OpAccess> = info
                .info(&i)
                .used_registers()
                .iter()
                .filter(|u| u.register().full_register() == register)
                .map(|u| u.access())
                .collect();
            let writes = used.iter().any(|a| {
                matches!(
                    a,
                    OpAccess::Write
                        | OpAccess::ReadWrite
                        | OpAccess::CondWrite
                        | OpAccess::ReadCondWrite
                )
            });
            if by_fs(&i) && i.memory_base() == register {
                // Not the offset itself stored there.
                if i.op1_kind() == OpKind::Register && i.op1_register().full_register() == register
                {
                    return None;
                }
                if is_access(&i) && code.at(ip)?[0] == 0x64 {
                    slot.insert(ip);
                } else {
                    other.insert(ip);
                }
            } else if used.iter().any(|a| !matches!(a, OpAccess::Write)) {
                return None;
            }
            if writes {
                break;
            }
            ip = i.next_ip();
            match i.flow_control() {
                FlowControl::Next => {}
                FlowControl::ConditionalBranch => work.push(i.near_branch_target()),
                FlowControl::UnconditionalBranch => ip = i.near_branch_target(),
                // It keeps the registers.
                FlowControl::Call if i.code() == Code::Syscall => {}
                FlowControl::Call if keeps(code, i.near_branch_target(), register) => {}
                _ => break,
            }
        }
    }
    match (slot.is_empty(), other.is_empty()) {
        (false, true) => Some(Use::Slot(slot.into_iter().collect())),
        (_, false) if slot.is_empty() => Some(Use::Other(other.into_iter().collect())),
        // Both, or a load for nothing that is seen here.
        _ => None,
    }
}

/// Whether the function at `start` leaves `register` as it is, as
/// `gosave_systemstack_switch` does for `runtime.systemstack` and
/// `runtime.asmcgocall`: it does not write it, and calls at most
/// `runtime.abort`, a breakpoint that nothing comes back from.
fn keeps(code: &Text<'_>, start: u64, register: Register) -> bool {
    let mut info = InstructionInfoFactory::new();
    let mut keeps = |i: &Instruction| match i.flow_control() {
        FlowControl::Call | FlowControl::IndirectCall => i
            .is_call_near()
            .then(|| decode(code, i.near_branch_target()))
            .flatten()
            .is_some_and(|i| i.mnemonic() == Mnemonic::Int && i.immediate8() == 3),
        _ => info.info(i).used_registers().iter().all(|u| {
            u.register().full_register() != register
                || matches!(u.access(), OpAccess::Read | OpAccess::CondRead)
        }),
    };
    direct::function(code, start)
        .is_some_and(|all| all[0].ip() == start && all.iter().all(&mut keeps))
}

/// Moves the goroutine pointer to the calling thread's slot in the TEB, the
/// same one for all libraries, as they have one on Android too. No code of
/// the library has run yet. Returns whether that is done; if not, nothing is
/// changed.
pub(super) fn redirect(ranges: &[Range<'_>], uses: &Uses, prot: impl Fn(u64) -> u32) -> bool {
    let Some(offset) = direct::goroutine_slot() else {
        return false;
    };
    let edits = edits(&Text { ranges }, uses, offset);
    let Some(edits) = edits else {
        return false;
    };
    let done = rewrite(&edits, &prot);
    if done.len() == edits.len() {
        return true;
    }
    // A page could not be changed: back to how it was.
    let back: Vec<Edit> = edits
        .into_iter()
        .filter(|e| done.binary_search(&e.at).is_ok())
        .map(|e| Edit {
            at: e.at,
            old: e.new,
            new: e.old,
        })
        .collect();
    let undone = rewrite(&back, &prot).len();
    assert_eq!(undone, back.len(), "Go code half changed");
    false
}

/// The changes: `mov r64, offset` for each load, a GS prefix for each access.
fn edits(code: &Text<'_>, uses: &Uses, offset: u32) -> Option<Vec<Edit>> {
    let load = |&at: &u64| {
        let old = code.at(at)?.get(..LOAD)?.to_vec();
        // The register moves from ModRM's `reg` to its `rm`, and its fourth
        // bit from REX.R to REX.B.
        let mut new = vec![0x48 | (old[0] >> 2) & 1, 0xc7, 0xc0 | (old[2] >> 3) & 7];
        new.extend_from_slice(&offset.to_le_bytes());
        Some(Edit { at, old, new })
    };
    let access = |&at: &u64| {
        (code.at(at)?[0] == 0x64).then(|| Edit {
            at,
            old: vec![0x64],
            new: vec![0x65],
        })
    };
    let mut v = uses.loads.iter().map(load).collect::<Option<Vec<_>>>()?;
    v.extend(
        uses.accesses
            .iter()
            .map(access)
            .collect::<Option<Vec<_>>>()?,
    );
    v.sort_unstable_by_key(|e| e.at);
    Some(v)
}

#[cfg(test)]
mod tests {
    use andruna_lx::linux::mman::{MAP_ANONYMOUS, MAP_PRIVATE, PROT_EXEC, PROT_READ, PROT_WRITE};
    use andruna_lx::mem;

    use super::*;

    const AT: u64 = 0x10000;
    /// Where the hand-made code has `runtime.tls_g`.
    const VARIABLE: u64 = AT + 0x800;

    /// Code at [`AT`] with the padding of Go's linker between functions.
    struct Asm(Vec<u8>);

    impl Asm {
        fn new() -> Self {
            Self(vec![0xcc; 16])
        }

        fn here(&self) -> u64 {
            AT + self.0.len() as u64
        }

        fn put(&mut self, b: &[u8]) -> u64 {
            let at = self.here();
            self.0.extend_from_slice(b);
            at
        }

        /// `mov r64, [rip + distance]` with the first three bytes `b`.
        fn load(&mut self, b: [u8; 3], from: u64) -> u64 {
            let at = self.put(&b);
            let distance = (from as i64 - at as i64 - 7) as i32;
            self.put(&distance.to_le_bytes());
            at
        }

        fn call(&mut self, to: u64) {
            let at = self.put(&[0xe8]);
            let distance = (to as i64 - at as i64 - 5) as i32;
            self.put(&distance.to_le_bytes());
        }

        fn end(&mut self) {
            self.put(&[0xc3, 0xcc, 0xcc, 0xcc, 0xcc]);
        }

        fn find(&self) -> Option<Uses> {
            let bytes = &self.0;
            find(&[Range { addr: AT, bytes }], |at| match at {
                VARIABLE => Some(APP_SLOT),
                // A thread-local variable of C code.
                0x20000 => Some(0x40),
                _ => None,
            })
        }
    }

    const R14: [u8; 3] = [0x4c, 0x8b, 0x35];
    const RCX: [u8; 3] = [0x48, 0x8b, 0x0d];
    const RAX: [u8; 3] = [0x48, 0x8b, 0x05];
    /// `mov r14, fs:[r14]`
    const R14_BY_R14: [u8; 4] = [0x64, 0x4d, 0x8b, 0x36];
    /// `mov rax, fs:[rcx]`
    const RAX_BY_RCX: [u8; 4] = [0x64, 0x48, 0x8b, 0x01];
    /// `mov fs:[rcx], rsi`
    const RSI_TO_RCX: [u8; 4] = [0x64, 0x48, 0x89, 0x31];

    /// Code with a function as the compiler makes it, and the pair in it.
    fn compiled() -> (Asm, u64, u64) {
        let mut a = Asm::new();
        // xorps xmm15, xmm15
        a.put(&[0x45, 0x0f, 0x57, 0xff]);
        let load = a.load(R14, VARIABLE);
        let access = a.put(&R14_BY_R14);
        a.end();
        (a, load, access)
    }

    #[test]
    fn the_loads_of_the_offset_and_the_accesses_are_found() {
        let (mut a, load, access) = compiled();
        // The runtime's own: a test in between, and two accesses.
        let load2 = a.load(RCX, VARIABLE);
        let access2 = a.put(&RAX_BY_RCX);
        // test rax, rax; je over the store
        a.put(&[0x48, 0x85, 0xc0, 0x74, 0x04]);
        let access3 = a.put(&RSI_TO_RCX);
        a.end();
        // runtime.rt0_go: the thread pointer, then the slot.
        a.load(RCX, VARIABLE);
        // mov rcx, fs:[rcx - 16]
        a.put(&[0x64, 0x48, 0x8b, 0x49, 0xf0]);
        let load4 = a.load([0x48, 0x8b, 0x1d], VARIABLE);
        // mov qword ptr fs:[rbx], 0x123
        let access4 = a.put(&[0x64, 0x48, 0xc7, 0x03, 0x23, 1, 0, 0]);
        a.end();
        // A thread-local variable of C code: mov rax, fs:[rax].
        a.load(RAX, 0x20000);
        a.put(&[0x64, 0x48, 0x8b, 0x00]);
        a.end();
        let found = Uses {
            loads: vec![load, load2, load4],
            accesses: vec![access, access2, access3, access4],
        };
        assert_eq!(a.find(), Some(found));
    }

    /// `runtime.systemstack` and `runtime.asmcgocall` use the offset again
    /// after they called `gosave_systemstack_switch`.
    #[test]
    fn a_called_function_can_keep_the_offset() {
        // A function that saves something, then calls runtime.abort when the
        // next instruction does not jump over that.
        let called = |save: &[u8], abort: &[u8]| {
            let mut a = Asm::new();
            let stop = a.put(abort);
            a.end();
            let saves = a.here();
            a.put(save);
            // test r9, r9; je over the call
            a.put(&[0x4d, 0x85, 0xc9, 0x74, 0x05]);
            a.call(stop);
            a.end();
            let load = a.load(RCX, VARIABLE);
            let first = a.put(&RAX_BY_RCX);
            a.call(saves);
            let second = a.put(&RSI_TO_RCX);
            a.end();
            let uses = Uses {
                loads: vec![load],
                accesses: vec![first, second],
            };
            (a.find(), Some(uses))
        };
        // mov [r14 + 0x60], rbp
        let save = [0x49, 0x89, 0x6e, 0x60];
        // int 3; jmp to itself
        let abort = [0xcd, 0x03, 0xeb, 0xfe];
        let (found, uses) = called(&save, &abort);
        assert_eq!(found, uses);
        // It writes the register: xor ecx, ecx.
        assert_eq!(called(&[0x31, 0xc9], &abort).0, None);
        // What it calls comes back: nop; nop.
        assert_eq!(called(&save, &[0x90, 0x90]).0, None);
    }

    #[test]
    fn a_library_with_a_use_that_is_not_understood_stays() {
        assert!(compiled().0.find().is_some());
        let with = |f: &dyn Fn(&mut Asm)| {
            let (mut a, ..) = compiled();
            f(&mut a);
            a.end();
            a.find()
        };
        // The offset as a number: add rax, rcx.
        let sum = with(&|a| {
            a.load(RCX, VARIABLE);
            a.put(&[0x48, 0x01, 0xc8]);
        });
        assert_eq!(sum, None);
        // Stored in its own slot: mov fs:[rcx], rcx.
        let own = with(&|a| {
            a.load(RCX, VARIABLE);
            a.put(&[0x64, 0x48, 0x89, 0x09]);
        });
        assert_eq!(own, None);
        // Used once more after a call.
        let later = with(&|a| {
            a.load(RCX, VARIABLE);
            a.put(&RAX_BY_RCX);
            a.put(&[0xe8, 0, 0, 0, 0]);
            a.put(&RSI_TO_RCX);
        });
        assert_eq!(later, None);
        // One load for the slot and for another one.
        let both = with(&|a| {
            a.load(RCX, VARIABLE);
            a.put(&RAX_BY_RCX);
            a.put(&[0x64, 0x48, 0x8b, 0x49, 0xf0]);
        });
        assert_eq!(both, None);
        // Never used.
        let idle = with(&|a| {
            a.load(RCX, VARIABLE);
        });
        assert_eq!(idle, None);
        // Before Android 10 the slot is chosen when the library starts.
        let (a, ..) = compiled();
        let ranges = [Range {
            addr: AT,
            bytes: &a.0,
        }];
        assert_eq!(find(&ranges, |_| Some(0)), None);
        assert_eq!(find(&ranges, |_| None), None);
    }

    #[test]
    fn the_changed_instructions_have_the_same_registers_and_lengths() {
        let mut a = Asm::new();
        let mut loads = vec![];
        for (rex, reg) in (0..16u8).map(|r| (0x48 | (r >> 3) << 2, r & 7)) {
            loads.push(a.load([rex, 0x8b, 0x05 | reg << 3], VARIABLE));
        }
        let ranges = [Range {
            addr: AT,
            bytes: &a.0,
        }];
        let code = Text { ranges: &ranges };
        let uses = Uses {
            loads,
            accesses: vec![],
        };
        for e in edits(&code, &uses, 0x1498).unwrap() {
            let bytes = &e.new[..];
            let changed = [Range { addr: e.at, bytes }];
            let i = decode(&Text { ranges: &changed }, e.at).unwrap();
            assert_eq!((e.old.len(), i.len()), (LOAD, LOAD));
            assert_eq!(i.op0_register(), loaded(&code, e.at));
            assert_eq!(i.immediate(1), 0x1498);
        }
    }

    /// The changed code runs without the base of FS, which this thread does
    /// not have, and gives each thread a pointer of its own.
    #[test]
    fn every_thread_has_its_own_goroutine() {
        let rwx = PROT_READ | PROT_WRITE | PROT_EXEC;
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let at = mem::mmap(0, 0x2000, rwx, anon, -1, 0).unwrap() as u64;
        // The hand-made code works at any address.
        let mut a = Asm::new();
        let set = a.load(RCX, VARIABLE);
        // mov fs:[rcx], rdi
        a.put(&[0x64, 0x48, 0x89, 0x39]);
        a.end();
        let get = a.load(R14, VARIABLE);
        a.put(&R14_BY_R14);
        // mov rax, r14
        a.put(&[0x4c, 0x89, 0xf0]);
        a.end();
        a.0.resize((VARIABLE - AT) as usize, 0xcc);
        a.put(&APP_SLOT.to_le_bytes());
        // SAFETY: the mapping made above.
        let bytes = unsafe {
            core::ptr::copy_nonoverlapping(a.0.as_ptr(), at as *mut u8, a.0.len());
            core::slice::from_raw_parts(at as *const u8, (VARIABLE - AT) as usize)
        };
        let ranges = [Range { addr: at, bytes }];
        let word = |p: u64| (p == at + VARIABLE - AT).then_some(APP_SLOT);
        let uses = find(&ranges, word).expect("the uses");
        assert_eq!((uses.loads.len(), uses.accesses.len()), (2, 2));
        assert!(redirect(&ranges, &uses, |_| PROT_READ | PROT_EXEC));

        // SAFETY: the functions above; `r14` is one the caller keeps.
        let set = |v: u64| unsafe {
            core::arch::asm!("call {}", in(reg) at + set - AT, in("rdi") v, out("rcx") _, clobber_abi("sysv64"));
        };
        let get = || {
            let v: u64;
            // SAFETY: as above.
            unsafe {
                core::arch::asm!("call {}", in(reg) at + get - AT, out("rax") v, out("r14") _, clobber_abi("sysv64"));
            }
            v
        };
        set(0x1111);
        std::thread::scope(|s| {
            for k in 1..4u64 {
                s.spawn(move || {
                    assert_eq!(get(), 0);
                    for n in 0..20 {
                        set(k << 32 | n);
                        // The thread is switched out.
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        assert_eq!(get(), k << 32 | n);
                    }
                });
            }
        });
        assert_eq!(get(), 0x1111);
        mem::munmap(at as usize, 0x2000).unwrap();
    }
}
