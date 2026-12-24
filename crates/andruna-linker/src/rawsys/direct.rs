//! System calls of code on stacks of its own, without an exception
//! (ADR 0213, amendment of 2026-12-24).
//!
//! Go runs its code on goroutine stacks of 2 KiB and more in the runtime's
//! heap, and makes its system calls there with a few hundred bytes left.
//! The trap that serves other libraries raises an exception: Windows writes
//! its record, 1.8 KiB and more, below the stack pointer, over whatever
//! lies there. So in a library made with Go ([`made_with_go`]) a call
//! becomes a jump where its neighbours allow it ([`plan`]): to a piece of
//! code of its own ([`install`]), which makes the call through [`entry`]
//! and goes on with the instructions the jump took the place of.
//!
//! [`entry`] leaves the caller's stack at once, for the thread's *gate*
//! ([`Gate`]): a small part of its Windows stack that holds the caller's
//! registers. From there the call goes on to the Windows stack, as
//! bionic's do. Nothing is written to the caller's stack, not even for a
//! signal: its handler starts from the registers in the gate
//! ([`signal::start_handler`]).

use core::cell::Cell;
use core::mem::MaybeUninit;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use andruna_lx::linux::mman::{MAP_ANONYMOUS, MAP_PRIVATE, PROT_EXEC, PROT_READ, PROT_WRITE};
use andruna_lx::stack::{Bounds, set_bounds};
use andruna_lx::{mem, signal};
use iced_x86::{Code, FlowControl, Instruction};
use windows::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_FLAGS, CONTEXT_FLOATING_POINT_AMD64,
    CONTEXT_INTEGER_AMD64, CONTEXT_SEGMENTS_AMD64, CONTEXT_XSTATE_AMD64, InitializeContext2,
    LocateXStateFeature, RtlCaptureContext, RtlRestoreContext, SetXStateFeaturesMask,
};
use windows::Win32::System::Threading::{TLS_OUT_OF_INDEXES, TlsAlloc, TlsSetValue};

use super::{Edit, Range, Text, decode, rewrite};
use crate::elf::PF_X;
use crate::image::{PAGE, page_down};
use crate::object::Object;

/// The jump that takes the place of a call: `jmp rel32`.
const JUMP: usize = 5;

// ---- which libraries, which calls --------------------------------------------

/// What the linker of every Go program and library puts before the build
/// information, at a multiple of 16 bytes in its data (Go's
/// `debug/buildinfo` finds it this way).
const GO_BUILD_INFO: &[u8] = b"\xff Go buildinf:";

/// Whether the library contains a Go runtime.
pub(super) fn made_with_go(o: &Object) -> bool {
    o.headers
        .loads()
        .filter(|p| p.p_flags & PF_X == 0 && p.p_filesz != 0)
        .filter_map(|p| Some((o.addr(p.p_vaddr), o.bytes(p.p_vaddr, p.p_filesz).ok()?)))
        .any(|(addr, bytes)| has_build_info(addr, bytes))
}

fn has_build_info(addr: u64, bytes: &[u8]) -> bool {
    let skip = (addr.next_multiple_of(16) - addr) as usize;
    bytes
        .get(skip..)
        .is_some_and(|b| b.chunks(16).any(|c| c.starts_with(GO_BUILD_INFO)))
}

/// A call that becomes a jump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Jump {
    /// The `syscall` instruction.
    pub site: u64,
    /// The bytes of the instructions after it that move to its own code.
    pub moved: usize,
    /// All the bytes that are replaced.
    pub len: usize,
    /// Where its own code goes on after those instructions.
    pub then: u64,
}

/// The calls among `sites` that a jump can take the place of: the
/// instructions after it can move, and no branch leads between them.
pub(super) fn plan(ranges: &[Range<'_>], sites: &[u64]) -> Vec<Jump> {
    let code = Text { ranges };
    let mut jumps: Vec<Jump> = sites
        .iter()
        .filter_map(|&site| {
            let jump = movable(&code, site)?;
            let inside = site + 1..site + jump.len as u64;
            let leads = |i: &Instruction| inside.contains(&i.near_branch_target());
            (!function(&code, site)?.iter().any(leads)).then_some(jump)
        })
        .collect();
    let taken = far_branches_to(ranges, &jumps);
    jumps.retain(|j| !taken.contains(&j.site));
    jumps
}

/// The jump for the `syscall` at `site` with the instructions after it that
/// make room for it. `None` when one of them cannot run elsewhere.
fn movable(code: &Text<'_>, site: u64) -> Option<Jump> {
    let after = site + 2;
    let end = site + JUMP as u64;
    // Whether only the padding between functions follows what ends at `ip`.
    let padded = |ip: u64| -> Option<bool> {
        let rest = code.at(ip)?.get(..end.saturating_sub(ip) as usize)?;
        Some(rest.iter().all(|&b| b == 0xcc))
    };
    let mut ip = after;
    while ip < end {
        let i = decode(code, ip)?;
        if i.code() == Code::Syscall || i.is_ip_rel_memory_operand() {
            return None;
        }
        let next = i.next_ip();
        match i.flow_control() {
            FlowControl::Next => {}
            FlowControl::Return if padded(next)? => {
                ip = next;
                break;
            }
            // The code of the call jumps there itself.
            FlowControl::UnconditionalBranch if padded(next)? => {
                return Some(Jump {
                    site,
                    moved: (ip - after) as usize,
                    len: (next.max(end) - site) as usize,
                    then: i.near_branch_target(),
                });
            }
            _ => return None,
        }
        ip = next;
    }
    Some(Jump {
        site,
        moved: (ip - after) as usize,
        len: (ip.max(end) - site) as usize,
        then: ip,
    })
}

/// The farthest a function's start or end is looked for from a place in it.
const FUNCTION: u64 = 4096;

/// The instructions of the function around the one at `site`. `None` when
/// the function is not found: Go's linker fills the space between functions
/// with `int3`, so it starts after some, at a place from where decoding
/// meets `site`.
pub(super) fn function(code: &Text<'_>, site: u64) -> Option<Vec<Instruction>> {
    let first = site.saturating_sub(FUNCTION);
    let byte = |a: u64| code.at(a).map(|b| b[0]);
    let starts = (first..=site)
        .rev()
        .filter(|&a| byte(a) != Some(0xcc) && (a == first || byte(a - 1) == Some(0xcc)));
    'start: for start in starts {
        let mut all = vec![];
        let mut met = false;
        let mut ip = start;
        loop {
            let Some(i) = decode(code, ip).filter(|_| ip < site + FUNCTION) else {
                continue 'start;
            };
            met |= ip == site;
            if ip >= site && !met {
                continue 'start;
            }
            all.push(i);
            ip = i.next_ip();
            let ends = matches!(
                i.flow_control(),
                FlowControl::UnconditionalBranch | FlowControl::Return
            ) && ip > site;
            match byte(ip) {
                Some(0xcc) if ends => return Some(all),
                Some(_) => {}
                None => return met.then_some(all),
            }
        }
    }
    None
}

/// The sites whose replaced bytes a `call`, `jmp` or `jcc` with a 32-bit
/// distance anywhere in the code leads to. Every place the bytes of such an
/// instruction are at counts, whether or not one starts there.
fn far_branches_to(ranges: &[Range<'_>], jumps: &[Jump]) -> Vec<u64> {
    let (Some(first), Some(last)) = (jumps.first(), jumps.last()) else {
        return vec![];
    };
    let (lo, span) = (first.site, last.site + last.len as u64 - first.site);
    let mut taken = vec![];
    for r in ranges {
        for (i, w) in r.bytes.windows(5).enumerate() {
            let near = matches!(w[0], 0xe8 | 0xe9 | 0x80..=0x8f);
            if !near {
                continue;
            }
            let distance = i64::from(i32::from_le_bytes([w[1], w[2], w[3], w[4]]));
            let to = (r.addr + i as u64 + 5).wrapping_add_signed(distance);
            if to.wrapping_sub(lo) >= span || (w[0] < 0xe8 && (i == 0 || r.bytes[i - 1] != 0x0f)) {
                continue;
            }
            let k = jumps.partition_point(|j| j.site < to);
            if let Some(j) = k.checked_sub(1).map(|k| jumps[k])
                && to < j.site + j.len as u64
            {
                taken.push(j.site);
            }
        }
    }
    taken
}

// ---- the code of each call ---------------------------------------------------

/// The code of a library's calls: `(address, length)` by the library's
/// address.
static CODE: Mutex<BTreeMap<u64, (usize, usize)>> = Mutex::new(BTreeMap::new());

/// The room for one call's code: at most 6 + 5 + 2 + 15 bytes of its own
/// instructions, the moved ones and the address between them.
const PIECE: usize = 80;

/// The most the code may be away from the library, so that a 32-bit
/// distance reaches from every byte of one to every byte of the other.
const REACH: u64 = 1 << 30;

/// Makes the calls of `jumps` jumps. `library` is the memory range of the
/// object, `prot` the protection each of its pages gets back. Returns the
/// sites that were changed.
pub(super) fn install(jumps: &[Jump], library: (u64, u64), prot: impl Fn(u64) -> u32) -> Vec<u64> {
    if jumps.is_empty() || gate_index().is_none() {
        return vec![];
    }
    // The address of `entry` first, then the pieces.
    let len = ((jumps.len() + 1) * PIECE).next_multiple_of(PAGE as usize);
    let Some(at) = map_near(library, len) else {
        return vec![];
    };
    let mut text = vec![0xcc_u8; len];
    text[..8].copy_from_slice(&(entry as *const () as u64).to_le_bytes());
    let mut edits = vec![];
    for (k, j) in jumps.iter().enumerate() {
        let start = (k + 1) * PIECE;
        // SAFETY: the instructions after the call, mapped and readable: the
        // plan decoded them.
        let moved =
            unsafe { core::slice::from_raw_parts((j.site + 2) as *const u8, j.moved) }.to_vec();
        let code = piece(at as u64 + start as u64, at as u64, j, &moved);
        text[start..start + code.len()].copy_from_slice(&code);
        let mut jump = vec![0xcc_u8; j.len];
        jump[0] = 0xe9;
        let to = at as u64 + start as u64;
        jump[1..JUMP].copy_from_slice(&distance(j.site + JUMP as u64, to));
        edits.push(Edit::call(j.site, jump));
    }
    // SAFETY: the mapping made above, writable and nobody else's.
    unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), at as *mut u8, len) };
    let done = match mem::mprotect(at, len, PROT_READ | PROT_EXEC) {
        Ok(()) => rewrite(&edits, prot),
        Err(_) => vec![],
    };
    if done.is_empty() {
        let _ = mem::munmap(at, len);
        return done;
    }
    CODE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(library.0, (at, len));
    done
}

/// The library at `start` is unloaded.
pub(super) fn forget(start: u64) {
    let gone = CODE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&start);
    if let Some((at, len)) = gone {
        let _ = mem::munmap(at, len);
    }
}

/// The 32-bit distance to `to` for an instruction that ends at `from`.
fn distance(from: u64, to: u64) -> [u8; 4] {
    (to.wrapping_sub(from) as i64 as i32).to_le_bytes()
}

/// The code at `at` of the call `j`; the address of [`entry`] is at `table`.
/// ```text
///     lea  r11, [rip + address]
///     jmp  [rip + table]
/// address:                       what entry gets in r11
///     dq   site + 2
///     lea  rcx, [rip + site + 2] entry returns here
///     (the moved instructions)
///     jmp  then
/// ```
fn piece(at: u64, table: u64, j: &Jump, moved: &[u8]) -> Vec<u8> {
    let after = j.site + 2;
    let mut c = vec![0x4c, 0x8d, 0x1d];
    c.extend_from_slice(&6u32.to_le_bytes());
    c.extend_from_slice(&[0xff, 0x25]);
    c.extend_from_slice(&distance(at + 13, table));
    c.extend_from_slice(&after.to_le_bytes());
    c.extend_from_slice(&[0x48, 0x8d, 0x0d]);
    c.extend_from_slice(&distance(at + 28, after));
    c.extend_from_slice(moved);
    c.push(0xe9);
    let end = at + c.len() as u64 + 4;
    c.extend_from_slice(&distance(end, j.then));
    debug_assert!(c.len() <= PIECE);
    c
}

/// Maps `len` writable bytes within [`REACH`] of the library `(start, end)`.
fn map_near(library: (u64, u64), len: usize) -> Option<usize> {
    const STEP: u64 = 16 << 20;
    let anon = MAP_PRIVATE | MAP_ANONYMOUS;
    let above = (0..REACH / STEP).map(|k| library.1.next_multiple_of(64 << 10) + k * STEP);
    let below = (1..REACH / STEP)
        .filter_map(|k| page_down(library.0).checked_sub(k * STEP))
        .filter(|&a| a >= 64 << 10);
    for hint in above.chain(below) {
        // Not every hint costs a mapping: a range in use is seen first.
        let a = mem::mmap(hint as usize, len, PROT_READ | PROT_WRITE, anon, -1, 0).ok()?;
        let (lo, hi) = (
            library.0.min(a as u64),
            library.1.max(a as u64 + len as u64),
        );
        if hi - lo < i32::MAX as u64 {
            return Some(a);
        }
        let _ = mem::munmap(a, len);
    }
    None
}

// ---- the thread's gate -------------------------------------------------------

/// Bytes of the `XSAVE` area: the standard layout up to the AVX-512 state
/// (0xa80), rounded up.
const VECTORS: usize = 0xb00;
/// The gate: the registers, the vector state, and the frames of the two
/// host functions that change the stack.
const GATE: usize = 8 << 10;

/// Where [`entry`] keeps the caller's registers, at the top of a thread's
/// Windows stack.
#[repr(C, align(64))]
pub(crate) struct Gate(MaybeUninit<[u8; GATE]>);

impl Gate {
    pub(crate) fn new() -> Self {
        Self(MaybeUninit::uninit())
    }

    /// Makes this the calling thread's gate, for good: the thread does not
    /// return from the function that has it.
    pub(crate) fn open(&mut self) {
        if let Some(i) = gate_index() {
            let top = &raw mut self.0 as u64 + GATE as u64;
            END.with(|c| c.set(top));
            // SAFETY: an index allocated for this; the value is only read by
            // `entry` on this thread.
            let _ = unsafe { TlsSetValue(i, Some(top as *const _)) };
        }
    }
}

/// `TlsSlots` in the TEB: the values of the first 64 indexes of `TlsAlloc`,
/// the same in every 64-bit Windows.
const TEB_TLS_SLOTS: u32 = 0x1480;

/// The place in the TEB of the calling thread's free gate: the address of
/// its end, or 0 while a call uses it or the thread has none.
static GATE_AT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The end of the thread's gate, whether or not it is free.
    static END: Cell<u64> = const { Cell::new(0) };
}

/// The `TlsAlloc` indexes of the gate and of Go's goroutine pointer,
/// allocated once and early: only the values of the first ones are in the
/// TEB.
fn indexes() -> [Option<u32>; 2] {
    static INDEXES: OnceLock<[Option<u32>; 2]> = OnceLock::new();
    *INDEXES.get_or_init(|| {
        let [gate, goroutine] = core::array::from_fn(|_| {
            // SAFETY: allocates an index, 0 in every thread.
            let i = unsafe { TlsAlloc() };
            (i != TLS_OUT_OF_INDEXES && i < 64).then_some(i)
        });
        if let Some(i) = gate {
            GATE_AT.store(u64::from(teb_offset(i)), Ordering::Release);
        }
        [gate, goroutine]
    })
}

fn teb_offset(index: u32) -> u32 {
    TEB_TLS_SLOTS + index * 8
}

fn gate_index() -> Option<u32> {
    indexes()[0]
}

/// The offset in the TEB of the calling thread's goroutine pointer
/// ([`super::goroutine`]), 0 at first in every thread.
pub(super) fn goroutine_slot() -> Option<u32> {
    indexes()[1].map(teb_offset)
}

// ---- the call ----------------------------------------------------------------

/// What [`entry`] keeps of the caller, below the address of the gate's end.
/// The part from `rbp` on is a frame record for the stack walker
/// ([`is_entry`]).
#[repr(C)]
struct Frame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    rbx: u64,
    /// `address` in the call's code ([`piece`]).
    piece: u64,
    /// The number, then the result.
    rax: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rdx: u64,
    rsi: u64,
    rdi: u64,
    /// The end of the gate, or 0 when it was in use.
    gate: u64,
    flags: u64,
    rbp: u64,
    /// The address after the `syscall`.
    after: u64,
    rsp: u64,
}

const _: () = assert!(core::mem::offset_of!(Frame, rbp) == BELOW);

/// The bytes of [`Frame`] below its `rbp`.
const BELOW: usize = 120;
const _: () = assert!(BELOW + 24 + 64 + VECTORS + (4 << 10) < GATE);

/// In what [`enter`] returns: the thread was in a system call already and
/// stays on the stack it is on.
const STAY: u64 = 1;

/// Makes the system call of a [`piece`]: `r11` points to the address after
/// the `syscall`, which the code to return to follows; every other register
/// is as at the instruction. Keeps what the instruction keeps (general,
/// x87, SSE, AVX and AVX-512 state, flags) and sets `r11` to the flags.
///
/// `rcx` and `r11` are the only registers it may change, and it must not
/// use the caller's stack: it takes the gate from the TEB, and marks it as
/// used. A signal handler that runs in the middle of a call and makes one
/// itself (`rt_sigsuspend`) finds none and uses its own stack, below the
/// red zone.
///
/// # Safety
///
/// Entered only from a [`piece`].
#[unsafe(naked)]
unsafe extern "sysv64" fn entry() {
    core::arch::naked_asm!(
        "mov rcx, [rip + {at}]",
        "mov rcx, gs:[rcx]",
        "jrcxz 2f",
        "mov [rcx - 8], rsp",
        "lea rsp, [rcx - 8]",
        "push qword ptr [r11]",
        "push rbp",
        "mov rbp, rsp",
        "pushfq",
        "push rcx",
        "mov rcx, [rip + {at}]",
        "mov qword ptr gs:[rcx], 0",
        "jmp 3f",
        "2:",
        "mov rcx, rsp",
        "lea rsp, [rsp - 128]",
        "push rcx",
        "push qword ptr [r11]",
        "push rbp",
        "mov rbp, rsp",
        "pushfq",
        "push 0",
        "3:",
        "push rdi",
        "push rsi",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push rax",
        "push r11",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "cld",
        "sub rsp, {vectors} + 64",
        "and rsp, -64",
        // The XSAVE header must be clear for XRSTOR.
        "xor eax, eax",
        "mov [rsp + 512], rax",
        "mov [rsp + 520], rax",
        "mov [rsp + 528], rax",
        "mov [rsp + 536], rax",
        "mov [rsp + 544], rax",
        "mov [rsp + 552], rax",
        "mov [rsp + 560], rax",
        "mov [rsp + 568], rax",
        // x87, SSE, AVX and AVX-512 (those the system enabled).
        "mov eax, 0xe7",
        "xor edx, edx",
        "xsave64 [rsp]",
        "lea rdi, [rbp - {below}]",
        "mov rsi, rsp",
        "call {enter}",
        "mov rbx, rax",
        "mov rdi, [rbp - 24]",
        "mov rsi, [rbp - 32]",
        "mov rdx, [rbp - 40]",
        "mov rcx, [rbp - 64]",
        "mov r8, [rbp - 48]",
        "mov r9, [rbp - 56]",
        "mov rax, [rbp - 72]",
        "mov rsp, rbx",
        "and rsp, -16",
        // The number becomes the seventh (stack) argument.
        "sub rsp, 8",
        "push rax",
        "call {dispatch}",
        "add rsp, 16",
        "mov [rbp - 72], rax",
        "lea rdi, [rbp - {below}]",
        "lea rsi, [rbp - {below} - {vectors} - 64]",
        "and rsi, -64",
        "mov rdx, rbx",
        "call {leave}",
        "test rax, rax",
        "jnz 4f",
        "lea rsp, [rbp - {below} - {vectors} - 64]",
        "and rsp, -64",
        "mov eax, 0xe7",
        "xor edx, edx",
        "xrstor64 [rsp]",
        // The gate is free again.
        "mov rcx, [rip + {at}]",
        "mov rax, [rbp - 16]",
        "mov gs:[rcx], rax",
        "mov rbx, [rbp - 88]",
        "mov rcx, [rbp - 80]",
        "mov rax, [rbp - 72]",
        "mov r10, [rbp - 64]",
        "mov r9, [rbp - 56]",
        "mov r8, [rbp - 48]",
        "mov rdx, [rbp - 40]",
        "mov rsi, [rbp - 32]",
        "mov rdi, [rbp - 24]",
        "mov r11, [rbp - 8]",
        "lea rsp, [rbp - 8]",
        "popfq",
        "pop rbp",
        "mov rsp, [rsp + 8]",
        "lea rcx, [rcx + 8]",
        "jmp rcx",
        // The call ended a vfork child (rax: the parent's context).
        "4:",
        "jmp {resume}",
        ".globl andruna_direct_entry_end",
        "andruna_direct_entry_end:",
        at = sym GATE_AT,
        vectors = const VECTORS,
        below = const BELOW,
        enter = sym enter,
        dispatch = sym crate::syscall::raw_entry,
        leave = sym leave,
        resume = sym crate::syscall::resume_parent,
    )
}

unsafe extern "C" {
    /// The end of [`entry`]'s code.
    static andruna_direct_entry_end: u8;
}

/// Whether `pc` is in [`entry`], which has no unwind data but keeps a frame
/// record with the caller's stack pointer after it.
pub(crate) fn is_entry(pc: u64) -> bool {
    (entry as *const () as u64..&raw const andruna_direct_entry_end as u64).contains(&pc)
}

gfn! {
    /// Before the call, on the gate: the TEB describes the thread's Windows
    /// stack from here on. Returns the stack pointer for the call; `here`
    /// is the one of [`entry`].
    unsafe fn enter(frame: *mut Frame, here: u64) -> u64 {
        // SAFETY: `entry`'s frame.
        let f = unsafe { &mut *frame };
        match crate::thread::enter_host_stack_from(f.rsp) {
            Some(sp) => {
                // Not nested: if the gate is not free, a handler left the
                // call that used it with `siglongjmp`.
                f.gate = END.with(Cell::get);
                sp
            }
            // On the caller's stack, not in the small gate.
            None if f.gate != 0 => ((f.rsp - super::RED_ZONE) & !15) | STAY,
            None => (here & !15) | STAY,
        }
    }
}

gfn! {
    /// After the call, on the stack it ran on (`sp`: what [`enter`]
    /// returned): goes on to a signal's handler if one waits, and does not
    /// return then; otherwise the TEB describes the caller's stack again.
    /// Returns 0, or the context of a `vfork` parent to resume.
    unsafe fn leave(frame: *const Frame, vectors: *const u8, sp: u64) -> u64 {
        // SAFETY: `entry`'s frame.
        let f = unsafe { &*frame };
        let mut resume = 0;
        let mut signals = signal::waiting();
        match crate::vfork::after_syscall() {
            crate::vfork::After::Normal => {}
            crate::vfork::After::Child => signals = false,
            crate::vfork::After::Resume(ctx) => {
                set_gate(f.gate);
                resume = ctx as u64;
                signals = false;
            }
        }
        if sp & STAY == 0 {
            // This is the Windows stack, and the TEB says so until the end.
            if let Some(caller) = crate::thread::take_caller() {
                if signals {
                    // SAFETY: `entry`'s frame and vector state.
                    unsafe { deliver(f, vectors, caller) };
                }
                set_bounds(caller);
            }
        } else if signals {
            // The stack of a handler or of a thread of the host, below the
            // caller's part, has room for an exception.
            signal::deliver_after_syscall();
        }
        resume
    }
}

/// The calling thread's gate is free again (`gate`: its end) or was in use
/// already (0).
fn set_gate(gate: u64) {
    if let Some(i) = gate_index() {
        // SAFETY: as in `Gate::open`.
        let _ = unsafe { TlsSetValue(i, Some(gate as *const _)) };
    }
}

/// Room for a context record with the AVX-512 state.
#[repr(C, align(64))]
struct Room(MaybeUninit<[u8; 8192]>);

/// Continues with the handler of a queued signal, with the caller's
/// registers after the call as the interrupted ones, on its stack
/// `caller`; returns when no signal has one.
///
/// # Safety
///
/// `vectors` is the `XSAVE` area that belongs to `f`, and the thread is on
/// its Windows stack.
#[inline(never)]
unsafe fn deliver(f: &Frame, vectors: *const u8, caller: Bounds) {
    let mut room = Room(MaybeUninit::uninit());
    // SAFETY: forwarded from this function's contract.
    let Some(ctx) = (unsafe { context(&mut room, f, vectors) }) else {
        return;
    };
    // The handler's frame may go where `f` is.
    let gate = f.gate;
    // SAFETY: the caller's registers, on its stack.
    if let Some(b) = unsafe { signal::start_handler(ctx, caller) } {
        set_gate(gate);
        set_bounds(b);
        // SAFETY: the registers of the handler.
        unsafe { RtlRestoreContext(ctx, None) };
    }
}

/// The caller's registers after the call as a Windows context record.
///
/// # Safety
///
/// As for [`deliver`].
unsafe fn context<'a>(
    room: &'a mut Room,
    f: &Frame,
    vectors: *const u8,
) -> Option<&'a mut CONTEXT> {
    /// The XSAVE features after SSE: AVX, and the three of AVX-512.
    const FEATURES: [u32; 4] = [2, 5, 6, 7];
    let flags = CONTEXT_FLAGS(
        CONTEXT_CONTROL_AMD64.0
            | CONTEXT_INTEGER_AMD64.0
            | CONTEXT_SEGMENTS_AMD64.0
            | CONTEXT_FLOATING_POINT_AMD64.0,
    );
    let all = CONTEXT_FLAGS(flags.0 | CONTEXT_XSTATE_AMD64.0);
    // SAFETY: the header of the XSAVE area: the features that are not in
    // their initial state.
    let used = unsafe { vectors.add(512).cast::<u64>().read() };
    let mask = FEATURES.iter().fold(0, |m, i| m | 1u64 << i) & used;
    let mut ctx: *mut CONTEXT = core::ptr::null_mut();
    let mut len = size_of::<Room>() as u32;
    let buffer = Some(room.0.as_mut_ptr().cast());
    // Without the state this has no room for (AMX), which is not saved.
    let kept = FEATURES.iter().fold(0b11, |m, i| m | 1u64 << i);
    // SAFETY: the buffer is `len` bytes long.
    unsafe { InitializeContext2(buffer, all, &mut ctx, &mut len, kept) }.ok()?;
    // SAFETY: the record InitializeContext made in the buffer.
    let c = unsafe { &mut *ctx };
    // The segment registers.
    // SAFETY: a context record.
    unsafe { RtlCaptureContext(c) };
    c.ContextFlags = all;
    (c.Rax, c.Rbx, c.Rcx, c.Rdx) = (f.rax, f.rbx, f.after, f.rdx);
    (c.Rsi, c.Rdi, c.Rbp, c.Rsp) = (f.rsi, f.rdi, f.rbp, f.rsp);
    (c.R8, c.R9, c.R10, c.R11) = (f.r8, f.r9, f.r10, f.flags);
    (c.R12, c.R13, c.R14, c.R15) = (f.r12, f.r13, f.r14, f.r15);
    c.EFlags = f.flags as u32;
    // Not `after`, which lies in the jump.
    c.Rip = f.piece + 8;
    // SAFETY: both hold the 512 bytes of FXSAVE.
    unsafe {
        core::ptr::copy_nonoverlapping(vectors, &raw mut c.Anonymous as *mut u8, 512);
        c.MxCsr = vectors.add(24).cast::<u32>().read();
        SetXStateFeaturesMask(c, mask).ok().ok()?;
    }
    for i in FEATURES.into_iter().filter(|i| mask & 1 << i != 0) {
        let mut len = 0;
        // SAFETY: a record with the feature in its mask.
        let to = unsafe { LocateXStateFeature(c, i, Some(&mut len)) }.cast::<u8>();
        // SAFETY: every x86_64 processor has CPUID, and one with XSAVE this
        // leaf: the feature's place in the standard layout.
        let from = unsafe { core::arch::x86_64::__cpuid_count(0xD, i) }.ebx as usize;
        if to.is_null() || from + len as usize > VECTORS {
            return None;
        }
        // SAFETY: the feature's bytes in both.
        unsafe { core::ptr::copy_nonoverlapping(vectors.add(from), to, len as usize) };
    }
    Some(c)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI32, AtomicU32};
    use std::sync::mpsc;
    use std::time::Duration;

    use andruna_lx::linux::mman::PROT_NONE;
    use andruna_lx::linux::signal::x86_64::{
        REG_R11, REG_R12, REG_RAX, REG_RBP, REG_RIP, REG_RSP, UContext,
    };
    use andruna_lx::linux::signal::{KernelSigaction, SA_ONSTACK, SA_SIGINFO, StackT, sigbit};

    use super::*;

    const AT: u64 = 0x1000;

    /// The plan for hand-made code at [`AT`], with the site at `site` in it.
    fn plan_one(bytes: &[u8], site: u64) -> Vec<Jump> {
        plan(&[Range { addr: AT, bytes }], &[AT + site])
    }

    /// `mov eax, 39; syscall` and then `rest`, as one function between the
    /// padding of Go's linker.
    fn function(rest: &[u8]) -> (Vec<u8>, u64) {
        let mut b = vec![0xcc, 0xcc, 0xb8, 39, 0, 0, 0, 0x0f, 0x05];
        b.extend_from_slice(rest);
        b.extend_from_slice(&[0xcc; 8]);
        (b, 7)
    }

    fn jump_of(rest: &[u8]) -> Option<(usize, usize)> {
        let (b, site) = function(rest);
        plan_one(&b, site).first().map(|j| (j.moved, j.len))
    }

    #[test]
    fn the_calls_of_go_become_jumps() {
        // runtime.Syscall6: cmp rax, -4095; jbe +1; ret; ret
        let b = [0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff, 0x76, 0x01, 0xc3, 0xc3];
        assert_eq!(jump_of(&b), Some((6, 8)));
        // runtime.futex: mov [rsp + 0x28], eax; ret
        assert_eq!(jump_of(&[0x89, 0x44, 0x24, 0x28, 0xc3]), Some((4, 6)));
        // runtime.usleep: add rsp, 16; pop rbp; ret
        let b = [0x48, 0x83, 0xc4, 0x10, 0x5d, 0xc3];
        assert_eq!(jump_of(&b), Some((4, 6)));
        // runtime.osyield: ret, and only padding after it.
        assert_eq!(jump_of(&[0xc3]), Some((1, 5)));
        // runtime.nanotime1 without a vDSO: jmp back into the function, which
        // the code of the call does.
        let (b, site) = function(&[0xeb, 0xf7]);
        let [j] = plan_one(&b, site)[..] else {
            panic!("no jump");
        };
        assert_eq!((j.moved, j.len, j.then), (0, 5, AT + 2));
        let code = piece(0x2000, 0x1f00, &j, &[]);
        let to = i32::from_le_bytes(code[code.len() - 4..].try_into().unwrap());
        assert_eq!(0x2000 + code.len() as i64 + i64::from(to), AT as i64 + 2);
        // nop; jmp rel32
        assert_eq!(jump_of(&[0x90, 0xe9, 0, 1, 0, 0]), Some((1, 8)));
    }

    #[test]
    fn a_call_whose_neighbours_cannot_move_stays() {
        // ret; the next function right after it.
        assert_eq!(jump_of(&[0xc3, 0x90, 0x90, 0xc3]), None);
        // jmp to the start with other code after it; je; call; int3
        // (runtime.sigreturn).
        assert_eq!(jump_of(&[0xeb, 0xf7, 0xc3]), None);
        assert_eq!(jump_of(&[0x74, 0xf7, 0xc3]), None);
        assert_eq!(jump_of(&[0xe8, 0, 0, 0, 0, 0xc3]), None);
        assert_eq!(jump_of(&[]), None);
        // mov eax, [rip + 0]
        assert_eq!(jump_of(&[0x8b, 0x05, 0, 0, 0, 0, 0xc3]), None);
        // nop; syscall
        assert_eq!(jump_of(&[0x90, 0x0f, 0x05, 0x90, 0x90, 0xc3]), None);
        // An invalid opcode.
        assert_eq!(jump_of(&[0x06, 0x90, 0x90, 0xc3]), None);
    }

    #[test]
    fn a_branch_between_the_moved_instructions_keeps_the_call() {
        // nop; nop; nop; dec ecx; jne to one of them; ret
        let to = |distance: u8| [0x90, 0x90, 0x90, 0xff, 0xc9, 0x75, distance, 0xc3];
        // To the first instruction after the jump, and before the call.
        assert_eq!(jump_of(&to(0xfc)), Some((3, 5)), "to dec ecx");
        assert_eq!(jump_of(&to(0xf2)), Some((3, 5)), "to the mov");
        // To each instruction that moves, and to the one after the call.
        for d in 0xf9..=0xfb {
            assert_eq!(jump_of(&to(d)), None, "{d:#x}");
        }
        // The same from another function, with a 32-bit distance: jmp, jne.
        let (mut b, site) = function(&[0x90, 0x90, 0x90, 0xc3]);
        let from = b.len() as i64;
        let far = |b: &mut Vec<u8>, opcode: &[u8], to: u64| {
            b.extend_from_slice(opcode);
            let end = b.len() as i64 + 4;
            b.extend_from_slice(&((to as i64 - end) as i32).to_le_bytes());
        };
        let plain = b.clone();
        for (opcode, to, stays) in [
            (&[0xe9][..], site, false),
            (&[0xe9], site + 3, true),
            (&[0xe8], site + 4, true),
            (&[0x0f, 0x85], site + 2, true),
            (&[0x0f, 0x85], site + 5, false),
            (&[0x85], site + 2, false),
        ] {
            b.truncate(plain.len());
            assert_eq!(b.len() as i64, from);
            far(&mut b, opcode, to);
            b.extend_from_slice(&[0xc3, 0xcc]);
            assert_eq!(plan_one(&b, site).is_empty(), stays, "{opcode:x?} {to}");
        }
    }

    #[test]
    fn go_code_is_told_by_its_build_information() {
        let mut data = vec![0u8; 256];
        assert!(!has_build_info(0x2000, &data));
        data[48..64].copy_from_slice(b"\xff Go buildinf:\x08\x02");
        assert!(has_build_info(0x2000, &data));
        // Only at a multiple of 16.
        assert!(!has_build_info(0x2008, &data));
        assert!(has_build_info(0x2010, &data));
        // The text alone, as in a program that looks for it.
        data[48] = 0;
        assert!(!has_build_info(0x2000, &data));
        assert!(!has_build_info(0x2001, &[]));
    }

    // ---- calls -----------------------------------------------------------

    /// What [`calling`] takes and leaves.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Work {
        /// The stack to make the call on, and room for the thread's own.
        sp: u64,
        old: u64,
        n: i64,
        args: [i64; 6],
        /// The vector registers there are: 1 with AVX, 2 with AVX-512.
        wide: u64,
        result: i64,
        /// `rdi rsi rdx r10 r8 r9 rcx r11 rbp r12 r13 r14 r15 rsp` after it.
        after: [u64; 14],
        /// `zmm3` and `k1` before and after it, as far as there are.
        given: [u64; 9],
        kept: [u64; 9],
    }

    /// What `calling` has in `rbp` and `r12` to `r15` at the call.
    const HELD: [u64; 5] = [0x1b, 0x2c, 0x3d, 0x4e, 0x5f];

    // Guest code that executes `syscall` itself on another stack than the
    // thread's, as Go's runtime does. Copied into lx memory by the test.
    #[unsafe(naked)]
    unsafe extern "sysv64" fn calling_code() {
        core::arch::naked_asm!(
            "push rbx",
            "push rbp",
            "push r12",
            "push r13",
            "push r14",
            "push r15",
            "mov rbx, rdi",
            "mov [rbx + {old}], rsp",
            "mov rsp, [rbx + {sp}]",
            "cmp qword ptr [rbx + {wide}], 1",
            "jb 3f",
            "ja 2f",
            "vmovdqu ymm3, ymmword ptr [rbx + {given}]",
            "jmp 3f",
            "2:",
            "vmovdqu64 zmm3, zmmword ptr [rbx + {given}]",
            "kmovw k1, [rbx + {given} + 64]",
            "3:",
            "mov rax, [rbx + {n}]",
            "mov rdi, [rbx + {args}]",
            "mov rsi, [rbx + {args} + 8]",
            "mov rdx, [rbx + {args} + 16]",
            "mov r10, [rbx + {args} + 24]",
            "mov r8, [rbx + {args} + 32]",
            "mov r9, [rbx + {args} + 40]",
            "mov ebp, 0x1b",
            "mov r12d, 0x2c",
            "mov r13d, 0x3d",
            "mov r14d, 0x4e",
            "mov r15d, 0x5f",
            "stc",
            "syscall",
            "mov [rbx + {result}], rax",
            "mov [rbx + {after}], rdi",
            "mov [rbx + {after} + 8], rsi",
            "mov [rbx + {after} + 16], rdx",
            "mov [rbx + {after} + 24], r10",
            "mov [rbx + {after} + 32], r8",
            "mov [rbx + {after} + 40], r9",
            "mov [rbx + {after} + 48], rcx",
            "mov [rbx + {after} + 56], r11",
            "mov [rbx + {after} + 64], rbp",
            "mov [rbx + {after} + 72], r12",
            "mov [rbx + {after} + 80], r13",
            "mov [rbx + {after} + 88], r14",
            "mov [rbx + {after} + 96], r15",
            "mov [rbx + {after} + 104], rsp",
            "cmp qword ptr [rbx + {wide}], 1",
            "jb 5f",
            "ja 4f",
            "vmovdqu ymmword ptr [rbx + {kept}], ymm3",
            "jmp 5f",
            "4:",
            "vmovdqu64 zmmword ptr [rbx + {kept}], zmm3",
            "kmovw [rbx + {kept} + 64], k1",
            "5:",
            "mov rsp, [rbx + {old}]",
            "pop r15",
            "pop r14",
            "pop r13",
            "pop r12",
            "pop rbp",
            "pop rbx",
            "ret",
            // As between Go's functions.
            "int3",
            ".globl andruna_test_calling_end",
            "andruna_test_calling_end:",
            old = const core::mem::offset_of!(Work, old),
            sp = const core::mem::offset_of!(Work, sp),
            n = const core::mem::offset_of!(Work, n),
            args = const core::mem::offset_of!(Work, args),
            wide = const core::mem::offset_of!(Work, wide),
            result = const core::mem::offset_of!(Work, result),
            after = const core::mem::offset_of!(Work, after),
            given = const core::mem::offset_of!(Work, given),
            kept = const core::mem::offset_of!(Work, kept),
        )
    }

    unsafe extern "C" {
        static andruna_test_calling_end: u8;
    }

    /// `calling_code` in lx memory, its call made a jump by the loader's
    /// functions: `(address, address after the call)`.
    fn calling() -> (u64, u64) {
        static CODE: OnceLock<(u64, u64)> = OnceLock::new();
        *CODE.get_or_init(|| {
            crate::debug::install_handler();
            let m = anon(PAGE as usize);
            // The padding before the function.
            let at = m + 16;
            let from = calling_code as *const () as usize;
            let len = &raw const andruna_test_calling_end as usize - from;
            // SAFETY: a page of new memory holds the padding and the code.
            unsafe {
                core::ptr::write_bytes(m as *mut u8, 0xcc, PAGE as usize);
                core::ptr::copy_nonoverlapping(from as *const u8, at as *mut u8, len);
            }
            let rx = PROT_READ | PROT_EXEC;
            mem::mprotect(m as usize, PAGE as usize, rx).unwrap();
            // SAFETY: the page is readable.
            let bytes = unsafe { core::slice::from_raw_parts(m as *const u8, PAGE as usize) };
            let ranges = [Range { addr: m, bytes }];
            let sites = super::super::scan(&ranges, &[at], &[]).sites;
            assert_eq!(sites.len(), 1);
            let jumps = plan(&ranges, &sites);
            assert_eq!(jumps.len(), 1, "the call can be a jump");
            assert_eq!(install(&jumps, (m, m + PAGE), |_| rx), sites);
            assert_eq!(bytes[(sites[0] - m) as usize], 0xe9);
            (at, sites[0] + 2)
        })
    }

    fn anon(len: usize) -> u64 {
        let flags = MAP_PRIVATE | MAP_ANONYMOUS;
        mem::mmap(0, len, PROT_READ | PROT_WRITE, flags, -1, 0).unwrap() as u64
    }

    /// Memory of the size of a new goroutine's stack that shows every byte
    /// written to it.
    struct SmallStack(u64);

    impl SmallStack {
        const SIZE: usize = 2 << 10;
        const FILL: u8 = 0xa5;
        /// The bytes in use at the call.
        const USED: u64 = 1500;

        fn new() -> Self {
            let m = anon(4 * PAGE as usize);
            // SAFETY: new memory.
            unsafe { core::ptr::write_bytes(m as *mut u8, Self::FILL, 4 * PAGE as usize) };
            Self(m)
        }

        /// The stack pointer of the calls: 16-byte aligned plus 8, as in a
        /// function.
        fn sp(&self) -> u64 {
            self.0 + 4 * PAGE - Self::USED - 4
        }

        /// How many bytes were written to it and to the memory below it.
        fn written(&self) -> usize {
            // SAFETY: the mapping made in `new`.
            let b = unsafe { core::slice::from_raw_parts(self.0 as *const u8, 4 * PAGE as usize) };
            b.iter().filter(|&&b| b != Self::FILL).count()
        }
    }

    const _: () = assert!(SmallStack::USED < SmallStack::SIZE as u64);

    impl Drop for SmallStack {
        fn drop(&mut self) {
            mem::munmap(self.0 as usize, 4 * PAGE as usize).unwrap();
        }
    }

    fn wide() -> u64 {
        if is_x86_feature_detected!("avx512f") {
            2
        } else {
            u64::from(is_x86_feature_detected!("avx"))
        }
    }

    /// Makes the call `n` with the stack pointer `sp`, and checks that it
    /// kept every register the instruction keeps.
    fn call_at(sp: u64, n: i64, args: [i64; 6]) -> i64 {
        let (at, after) = calling();
        let given = [1, 2, 3, 4, 5, 6, 7, 8, 0xbeef].map(|v| v | (n as u64) << 32);
        let mut w = Work {
            sp,
            n,
            args,
            wide: wide(),
            given,
            ..Work::default()
        };
        // SAFETY: the copy of `calling_code`.
        let f: unsafe extern "sysv64" fn(*mut Work) = unsafe { core::mem::transmute(at) };
        // SAFETY: the code writes only to `w`; the callers' arguments are
        // valid for the call.
        unsafe { f(&mut w) };
        let given = args.map(|a| a as u64);
        let [rdi, rsi, rdx, r10, r8, r9] = given;
        let regs = [rdi, rsi, rdx, r10, r8, r9];
        assert_eq!(w.after[..6], regs, "arguments of {n}");
        assert_eq!(w.after[6], after, "rcx: the next instruction");
        assert_eq!(w.after[7] & 0x203, 0x203, "r11: the flags");
        assert_eq!(w.after[8..13], HELD, "rbp, r12 to r15");
        assert_eq!(w.after[13], sp, "rsp");
        let words = [0, 4, 8][w.wide as usize];
        assert_eq!(w.kept[..words], w.given[..words], "zmm3");
        if w.wide == 2 {
            assert_eq!(w.kept[8] as u16, w.given[8] as u16, "k1");
        }
        w.result
    }

    /// The same on `stack`, which it must leave alone.
    fn call_on(stack: &SmallStack, n: i64, args: [i64; 6]) -> i64 {
        let r = call_at(stack.sp(), n, args);
        assert_eq!(stack.written(), 0, "bytes written by the call {n}");
        r
    }

    type Test = (fn(), mpsc::Sender<std::thread::Result<()>>);

    gfn! {
        unsafe fn guest_child(test: *mut Test) -> () {
            // SAFETY: the box `on_guest_thread` gave this thread.
            let (f, done) = *unsafe { Box::from_raw(test) };
            let _ = done.send(std::panic::catch_unwind(f));
            drop(done);
            crate::thread::exit_current(0, None)
        }
    }

    /// Runs `f` on a guest thread, with a guest stack and a gate.
    fn on_guest_thread(f: fn()) {
        crate::debug::install_handler();
        let (done, result) = mpsc::channel();
        let stack = crate::thread::GuestStack::new(1 << 20).unwrap();
        let test = Box::into_raw(Box::new((f, done)));
        crate::thread::spawn_on_stack(stack.top(), guest_child as usize as u64, test as u64)
            .unwrap();
        match result.recv_timeout(Duration::from_secs(60)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => std::panic::resume_unwind(e),
            Err(e) => panic!("the guest thread did not end its test: {e}"),
        }
    }

    const GETPID: i64 = 39;
    const FUTEX: i64 = 202;
    const TGKILL: i64 = 234;
    const RT_SIGPROCMASK: i64 = 14;
    const RT_SIGSUSPEND: i64 = 130;

    #[test]
    fn a_call_leaves_a_small_stack_alone() {
        on_guest_thread(|| {
            let s = SmallStack::new();
            let pid = i64::from(std::process::id());
            assert_eq!(call_on(&s, GETPID, [1, 2, 3, 4, 5, 6]), pid);
            // An anonymous mapping, a page of it touched, and away again.
            let a = call_on(&s, 9, [0, 4096, 3, 0x22, -1, 0]);
            assert!(a > 0 && a % 4096 == 0, "mmap gave {a:#x}");
            // SAFETY: just mapped read-write.
            unsafe { (a as *mut u64).write(7) };
            assert_eq!(call_on(&s, 11, [a, 4096, 0, 0, 0, 0]), 0, "munmap");
            // openat(AT_FDCWD, a missing file): -ENOENT.
            let path = b"/andruna-no-such-file\0";
            let e = call_on(&s, 257, [-100, path.as_ptr() as i64, 0, 0, 0, 0]);
            assert_eq!(e, -2, "openat");
            // A futex wait that times out: -ETIMEDOUT.
            let word = 1u32;
            let time = [0i64, 1_000_000];
            let a = [&raw const word as i64, 128, 1, time.as_ptr() as i64, 0, 0];
            assert_eq!(call_on(&s, FUTEX, a), -110, "FUTEX_WAIT");
            // Unknown: -ENOSYS.
            assert_eq!(call_on(&s, 100_000, [0; 6]), -38);
        });
    }

    #[test]
    fn a_thread_of_the_host_can_make_the_call_too() {
        // It has no gate: the call uses its stack, below the red zone.
        let pid = i64::from(std::process::id());
        let stack = [0u64; 4096];
        let sp = stack.as_ptr() as u64 + 8 * 4096 - 1024;
        assert_eq!(call_at(sp & !15, GETPID, [0; 6]), pid);
        std::hint::black_box(&stack);
    }

    /// What a handler of these tests saw.
    static HANDLER_SP: AtomicU64 = AtomicU64::new(0);
    static SAW: Mutex<Vec<(i32, [u64; 6])>> = Mutex::new(vec![]);

    fn saw() -> Vec<(i32, [u64; 6])> {
        core::mem::take(&mut SAW.lock().unwrap_or_else(|e| e.into_inner()))
    }

    gfn! {
        /// Notes the interrupted registers and makes a system call itself.
        unsafe fn on_signal(sig: i32, _info: u64, uc: *const UContext) -> () {
            let local = 0u8;
            HANDLER_SP.store(&raw const local as u64, Ordering::SeqCst);
            // SAFETY: the ucontext of the running handler.
            let g = unsafe { &(*uc).gregs };
            let regs = [REG_RSP, REG_RIP, REG_RAX, REG_RBP, REG_R12, REG_R11].map(|i| g[i] as u64);
            let pid = call_at(regs[0] - 4096, GETPID, [0; 6]);
            let ok = pid == i64::from(std::process::id());
            let mut saw = SAW.lock().unwrap_or_else(|e| e.into_inner());
            saw.push((if ok { sig } else { -1 }, regs));
        }
    }

    gfn! {
        /// The same on the stack the handler is on.
        unsafe fn on_nested_signal(sig: i32, _info: u64, _uc: *const UContext) -> () {
            let room = [0u64; 2048];
            let sp = room.as_ptr() as u64 + 8 * 2048 - 1024;
            let pid = call_at(sp & !15, GETPID, [0; 6]);
            std::hint::black_box(&room);
            let ok = pid == i64::from(std::process::id());
            let mut saw = SAW.lock().unwrap_or_else(|e| e.into_inner());
            saw.push((if ok { sig } else { -1 }, [0; 6]));
        }
    }

    gfn! {
        /// Leaves the call it interrupts with the result 77, as a handler
        /// that ends with `siglongjmp` does.
        unsafe fn leave_the_call(_sig: i32, _info: u64, _uc: *const UContext) -> () {
            let w = LEFT.load(Ordering::SeqCst) as *mut Work;
            // SAFETY: the running call's `Work`; `calling_code` goes on
            // from it with what it pushed.
            unsafe {
                (*w).result = 77;
                core::arch::asm!(
                    "mov rbx, {w}",
                    "jmp {out}",
                    w = in(reg) w,
                    out = in(reg) LEFT_AT.load(Ordering::SeqCst),
                    options(noreturn)
                )
            }
        }
    }

    /// The `Work` of the call [`leave_the_call`] leaves, and where
    /// `calling_code` goes on.
    static LEFT: AtomicU64 = AtomicU64::new(0);
    static LEFT_AT: AtomicU64 = AtomicU64::new(0);

    /// Actions are the process's: the tests with signals run one by one.
    static SIGNALS: Mutex<()> = Mutex::new(());

    /// Lets the calling guest thread run the handlers of `signals` on an
    /// alternate stack, and gives the range of that.
    fn handle(signals: &[i32], handler: u64) -> core::ops::Range<u64> {
        let size = 64 << 10;
        let alternate = anon(size);
        let ss = StackT {
            ss_sp: alternate,
            ss_flags: 0,
            _pad: 0,
            ss_size: size as u64,
        };
        signal::sigaltstack(Some(ss), 0).unwrap();
        for &sig in signals {
            let act = KernelSigaction {
                handler,
                flags: SA_SIGINFO | SA_ONSTACK,
                restorer: 0,
                // As Go's: a handler that leaves the alternate stack for a
                // call would lose its frame to the next one.
                mask: !0,
            };
            signal::sigaction(sig, Some(act), 8).unwrap();
        }
        alternate..alternate + size as u64
    }

    /// `tgkill` of the calling thread with `sig`: the arguments.
    fn to_self(sig: i32) -> [i64; 6] {
        let pid = i64::from(andruna_lx::process::getpid());
        let tid = i64::from(andruna_lx::process::gettid());
        [pid, tid, i64::from(sig), 0, 0, 0]
    }

    #[test]
    fn a_handler_starts_from_the_registers_of_the_call() {
        let _one = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        on_guest_thread(|| {
            let alternate = handle(&[40], on_signal as usize as u64);
            let s = SmallStack::new();
            // Twice: the gate is free again after a handler.
            for _ in 0..2 {
                assert_eq!(call_on(&s, TGKILL, to_self(40)), 0);
                let seen = saw();
                assert_eq!(seen.len(), 1, "{seen:x?}");
                let (sig, [rsp, rip, rax, rbp, r12, r11]) = seen[0];
                assert_eq!((sig, rsp, rax), (40, s.sp(), 0));
                assert_eq!([rbp, r12], HELD[..2]);
                assert_eq!(r11 & 0x203, 0x203);
                // Tests that run at the same time have code of their own.
                let code: Vec<_> = CODE.lock().unwrap().values().copied().collect();
                assert!(
                    code.iter()
                        .any(|c| (c.0..c.0 + c.1).contains(&(rip as usize))),
                    "{rip:#x} is not in the calls' own code {code:x?}"
                );
                let at = HANDLER_SP.load(Ordering::SeqCst);
                assert!(alternate.contains(&at), "{at:#x} not on {alternate:x?}");
                assert_eq!(signal::sigprocmask(0, None, 8), Ok(0));
            }
            assert_eq!(call_on(&s, GETPID, [0; 6]), to_self(0)[0]);
        });
    }

    #[test]
    fn every_waiting_signal_gets_its_handler() {
        let _one = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        on_guest_thread(|| {
            const SIG_SETMASK: i64 = 2;
            handle(&[40, 41, 42], on_signal as usize as u64);
            let s = SmallStack::new();
            let mask = [sigbit(40) | sigbit(41) | sigbit(42), 0];
            let set = |m: &u64| [SIG_SETMASK, m as *const u64 as i64, 0, 8, 0, 0];
            assert_eq!(call_on(&s, RT_SIGPROCMASK, set(&mask[0])), 0);
            for sig in [41, 40, 42] {
                assert_eq!(call_on(&s, TGKILL, to_self(sig)), 0);
            }
            assert_eq!(saw(), vec![], "blocked");
            assert_eq!(call_on(&s, RT_SIGPROCMASK, set(&mask[1])), 0);
            let mut seen = saw();
            seen.sort();
            let signals: Vec<_> = seen.iter().map(|s| s.0).collect();
            assert_eq!(signals, vec![40, 41, 42]);
            for (_, regs) in seen {
                assert_eq!((regs[0], regs[2], regs[3]), (s.sp(), 0, HELD[0]));
            }
            assert_eq!(signal::sigprocmask(0, None, 8), Ok(0));
        });
    }

    #[test]
    fn a_handler_inside_a_call_can_make_calls() {
        let _one = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        on_guest_thread(|| {
            handle(&[40], on_nested_signal as usize as u64);
            let s = SmallStack::new();
            signal::sigprocmask(0, Some(sigbit(40)), 8).unwrap();
            let none = 0u64;
            for _ in 0..2 {
                assert_eq!(call_on(&s, TGKILL, to_self(40)), 0);
                // rt_sigsuspend runs the handler before it ends: -EINTR.
                let r = call_on(&s, RT_SIGSUSPEND, [&raw const none as i64, 8, 0, 0, 0, 0]);
                assert_eq!(r, -4);
                assert_eq!(saw(), vec![(40, [0; 6])]);
            }
        });
    }

    #[test]
    fn a_call_a_handler_never_came_back_to_is_over() {
        let _one = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        on_guest_thread(|| {
            handle(&[40], leave_the_call as usize as u64);
            let s = SmallStack::new();
            signal::sigprocmask(0, Some(sigbit(40)), 8).unwrap();
            assert_eq!(call_on(&s, TGKILL, to_self(40)), 0);
            let (at, _) = calling();
            LEFT_AT.store(epilogue(at), Ordering::SeqCst);
            let none = 0u64;
            let mut w = Work {
                sp: s.sp(),
                n: RT_SIGSUSPEND,
                args: [&raw const none as i64, 8, 0, 0, 0, 0],
                ..Work::default()
            };
            LEFT.store(&raw mut w as u64, Ordering::SeqCst);
            // SAFETY: as in `call_at`.
            let f: unsafe extern "sysv64" fn(*mut Work) = unsafe { core::mem::transmute(at) };
            // SAFETY: as in `call_at`.
            unsafe { f(&raw mut w) };
            // SAFETY: the handler wrote it.
            assert_eq!(unsafe { (&raw const w.result).read_volatile() }, 77);
            // The next call has no gate and uses its own stack; it is not
            // taken for one inside the other, and the gate is free again
            // for the ones after it.
            let stack = [0u64; 4096];
            let sp = stack.as_ptr() as u64 + 8 * 4096 - 1024;
            assert_eq!(call_at(sp & !15, GETPID, [0; 6]), to_self(0)[0]);
            std::hint::black_box(&stack);
            assert_eq!(call_on(&s, GETPID, [0; 6]), to_self(0)[0]);
        });
    }

    /// Where `calling_code` at `at` takes its own stack back.
    fn epilogue(at: u64) -> u64 {
        // mov rsp, [rbx + 8]
        let first = [0x48, 0x8b, 0x63, 0x08];
        let len = &raw const andruna_test_calling_end as usize - calling_code as *const () as usize;
        // SAFETY: the copy of the code.
        let b = unsafe { core::slice::from_raw_parts(at as *const u8, len) };
        let found = b.windows(4).rposition(|w| w == first);
        at + found.expect("mov rsp, [rbx + 8]") as u64
    }

    /// A garbage collection stops its threads with signals while they make
    /// calls: many threads, calls and signals at the same time.
    #[test]
    fn signals_from_other_threads_find_the_calls() {
        static TIDS: [AtomicI32; 4] = [const { AtomicI32::new(0) }; 4];
        static RAN: AtomicU32 = AtomicU32::new(0);
        gfn! {
            unsafe fn count(_sig: i32, _info: u64, _uc: *const UContext) -> () {
                RAN.fetch_add(1, Ordering::SeqCst);
            }
        }
        let _one = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
        let threads: Vec<_> = (0..TIDS.len())
            .map(|_| {
                std::thread::spawn(|| {
                    on_guest_thread(|| {
                        handle(&[43], count as usize as u64);
                        let s = SmallStack::new();
                        let me = to_self(43)[1] as i32;
                        let mine = TIDS.iter().find(|t| {
                            let empty =
                                t.compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst);
                            empty.is_ok()
                        });
                        let word = 1u32;
                        let time = [0i64, 100_000];
                        let wait = [&raw const word as i64, 128, 1, time.as_ptr() as i64, 0, 0];
                        for k in 0..400 {
                            let r = call_on(&s, FUTEX, wait);
                            assert!([-110, -4].contains(&r), "FUTEX_WAIT gave {r}");
                            let other = TIDS[k % TIDS.len()].load(Ordering::SeqCst);
                            if other > 0 {
                                let mut to = to_self(43);
                                to[1] = i64::from(other);
                                assert_eq!(call_on(&s, TGKILL, to), 0);
                            }
                        }
                        // Nobody sends to a thread that is gone.
                        mine.unwrap().store(-1, Ordering::SeqCst);
                        for _ in 0..20 {
                            call_on(&s, FUTEX, wait);
                        }
                    })
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(RAN.load(Ordering::SeqCst) > 100, "{RAN:?}");
    }

    /// What such a call costs, for ADR 0213.
    #[test]
    fn a_jump_costs_less_than_a_trap() {
        on_guest_thread(|| {
            let (at, _) = calling();
            let s = SmallStack::new();
            let mut w = Work {
                sp: s.sp(),
                n: GETPID,
                ..Work::default()
            };
            // SAFETY: as in `call_at`.
            let f: unsafe extern "sysv64" fn(*mut Work) = unsafe { core::mem::transmute(at) };
            let n = 100_000;
            let t = std::time::Instant::now();
            for _ in 0..n {
                // SAFETY: as in `call_at`.
                unsafe { f(&mut w) };
            }
            let ns = t.elapsed().as_nanos() / n;
            eprintln!("raw getpid: {ns} ns as a jump");
            // A trap takes a microsecond and more.
            assert!(ns < 1000 || cfg!(debug_assertions), "{ns} ns");
        });
    }

    #[test]
    fn an_unloaded_library_takes_its_code_along() {
        // mov eax, 39; syscall; mov ecx, eax; mov eax, ecx; ret
        let code = [
            0xcc, 0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0x89, 0xc1, 0x89, 0xc8, 0xc3, 0xcc,
        ];
        let m = anon(PAGE as usize);
        // SAFETY: a page of new memory.
        unsafe { core::ptr::copy_nonoverlapping(code.as_ptr(), m as *mut u8, code.len()) };
        let ranges = [Range {
            addr: m,
            bytes: &code,
        }];
        let jumps = plan(&ranges, &[m + 6]);
        assert_eq!(jumps.len(), 1);
        let rx = PROT_READ | PROT_EXEC;
        assert_eq!(install(&jumps, (m, m + PAGE), |_| rx), vec![m + 6]);
        let (at, len) = CODE.lock().unwrap()[&m];
        assert!(mem::mprotect(at, len, rx).is_ok());
        // SAFETY: the code above.
        let f: extern "sysv64" fn() -> i64 = unsafe { core::mem::transmute(m + 1) };
        assert_eq!(f(), i64::from(std::process::id()));
        forget(m);
        assert!(!CODE.lock().unwrap().contains_key(&m));
        assert!(mem::mprotect(at, len, PROT_NONE).is_err(), "still mapped");
        mem::munmap(m as usize, PAGE as usize).unwrap();
    }
}
