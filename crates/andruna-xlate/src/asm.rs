//! The machine-level pieces, all in assembly in this one module:
//!
//! - [`call_host`]: calls a host (x64, System V) function with the
//!   arguments of an AAPCS64 call (`xlate_call_host`). A call whose host
//!   function faulted can be abandoned from the signal path
//!   (`xlate_call_host_abandoned`, see `signal.rs`).
//! - `xlate_enter_guest`: where an x64 call into arm64 code is redirected
//!   (see `entry.rs`); it saves the System V argument registers and calls
//!   `xlate_enter_rust`.
//! - Probes: guest memory accesses that may fault. A fault inside a probe
//!   is turned into a failed return by [`fixup_probe_fault`] from the
//!   vectored exception handler.

use core::arch::global_asm;

/// The arguments and results of a host call; offsets are used by the
/// assembly below.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub struct HostFrame {
    pub func: u64,
    pub gpr: [u64; 6],
    pub nstack: u64,
    pub stack: u64,
    /// The trampoline's frame pointer while the host function runs (0
    /// before): what [`abandon`] needs to return from the call.
    pub frame: u64,
    pub xmm: [[u64; 2]; 8],
    pub rax: u64,
    pub rdx: u64,
    pub xmm0: [u64; 2],
    pub xmm1: [u64; 2],
}

const _: () = {
    assert!(core::mem::offset_of!(HostFrame, nstack) == 56);
    assert!(core::mem::offset_of!(HostFrame, stack) == 64);
    assert!(core::mem::offset_of!(HostFrame, frame) == 72);
    assert!(core::mem::offset_of!(HostFrame, xmm) == 80);
    assert!(core::mem::offset_of!(HostFrame, rax) == 208);
    assert!(core::mem::offset_of!(HostFrame, rdx) == 216);
    assert!(core::mem::offset_of!(HostFrame, xmm0) == 224);
    assert!(core::mem::offset_of!(HostFrame, xmm1) == 240);
};

/// What `xlate_enter_guest` saves of an x64 call into arm64 code, and the
/// results it returns.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub struct EntryFrame {
    pub target: u64,
    pub gpr: [u64; 6],
    /// The caller's stack arguments (System V: at `rsp + 8` on entry).
    pub stack: u64,
    pub xmm: [[u64; 2]; 8],
    pub rax: u64,
    pub rdx: u64,
    pub xmm0: [u64; 2],
    pub xmm1: [u64; 2],
}

const _: () = {
    assert!(core::mem::offset_of!(EntryFrame, stack) == 56);
    assert!(core::mem::offset_of!(EntryFrame, xmm) == 64);
    assert!(core::mem::offset_of!(EntryFrame, rax) == 192);
    assert!(core::mem::offset_of!(EntryFrame, rdx) == 200);
    assert!(core::mem::offset_of!(EntryFrame, xmm0) == 208);
    assert!(core::mem::offset_of!(EntryFrame, xmm1) == 224);
    assert!(core::mem::size_of::<EntryFrame>() <= 256);
};

global_asm!(
    // ---- xlate_call_host(frame: *mut HostFrame), System V ----
    ".text",
    ".globl xlate_call_host",
    ".p2align 4",
    ".seh_proc xlate_call_host",
    "xlate_call_host:",
    // Every callee-saved register is saved here, so that a call abandoned
    // in the middle of the host function (`xlate_call_host_abandoned`)
    // still returns them intact to the caller.
    "push rbp",
    ".seh_pushreg rbp",
    "push rbx",
    ".seh_pushreg rbx",
    "push r12",
    ".seh_pushreg r12",
    "push r13",
    ".seh_pushreg r13",
    "push r14",
    ".seh_pushreg r14",
    "push r15",
    ".seh_pushreg r15",
    "lea rbp, [rsp + 32]",
    ".seh_setframe rbp, 32",
    ".seh_endprologue",
    "mov rbx, rdi",
    "mov [rbx + 72], rbp",
    "mov rcx, [rbx + 56]",
    "lea rax, [rcx*8 + 15]",
    "and rax, -16",
    "sub rsp, rax",
    "and rsp, -16",
    "mov rsi, [rbx + 64]",
    "xor edx, edx",
    ".Lxch_copy:",
    "cmp rdx, rcx",
    "jae .Lxch_args",
    "mov rax, [rsi + rdx*8]",
    "mov [rsp + rdx*8], rax",
    "inc rdx",
    "jmp .Lxch_copy",
    ".Lxch_args:",
    "movdqu xmm0, [rbx + 80]",
    "movdqu xmm1, [rbx + 96]",
    "movdqu xmm2, [rbx + 112]",
    "movdqu xmm3, [rbx + 128]",
    "movdqu xmm4, [rbx + 144]",
    "movdqu xmm5, [rbx + 160]",
    "movdqu xmm6, [rbx + 176]",
    "movdqu xmm7, [rbx + 192]",
    "mov rdi, [rbx + 8]",
    "mov rsi, [rbx + 16]",
    "mov rdx, [rbx + 24]",
    "mov rcx, [rbx + 32]",
    "mov r8, [rbx + 40]",
    "mov r9, [rbx + 48]",
    "mov r11, [rbx]",
    // An upper bound of the vector registers used, for variadic callees.
    "mov eax, 8",
    "call r11",
    "mov [rbx + 208], rax",
    "mov [rbx + 216], rdx",
    "movdqu [rbx + 224], xmm0",
    "movdqu [rbx + 240], xmm1",
    "lea rsp, [rbp - 32]",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    // The host function faulted and its frames were given up (`abandon`):
    // the thread resumes here with rbp the trampoline's frame and rbx its
    // HostFrame, as they were at the call. The results read as zero.
    ".globl xlate_call_host_abandoned",
    "xlate_call_host_abandoned:",
    "xor eax, eax",
    "mov [rbx + 208], rax",
    "mov [rbx + 216], rax",
    "lea rsp, [rbp - 32]",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".seh_endproc",
    // ---- xlate_enter_guest: an x64 call into arm64 code, target in r11 ----
    ".globl xlate_enter_guest",
    ".p2align 4",
    ".seh_proc xlate_enter_guest",
    "xlate_enter_guest:",
    "push rbp",
    ".seh_pushreg rbp",
    "mov rbp, rsp",
    "sub rsp, 256",
    ".seh_stackalloc 256",
    ".seh_endprologue",
    "mov [rsp], r11",
    "mov [rsp + 8], rdi",
    "mov [rsp + 16], rsi",
    "mov [rsp + 24], rdx",
    "mov [rsp + 32], rcx",
    "mov [rsp + 40], r8",
    "mov [rsp + 48], r9",
    "lea rax, [rbp + 16]",
    "mov [rsp + 56], rax",
    "movdqu [rsp + 64], xmm0",
    "movdqu [rsp + 80], xmm1",
    "movdqu [rsp + 96], xmm2",
    "movdqu [rsp + 112], xmm3",
    "movdqu [rsp + 128], xmm4",
    "movdqu [rsp + 144], xmm5",
    "movdqu [rsp + 160], xmm6",
    "movdqu [rsp + 176], xmm7",
    "mov rdi, rsp",
    "call xlate_enter_rust",
    "mov rax, [rsp + 192]",
    "mov rdx, [rsp + 200]",
    "movdqu xmm0, [rsp + 208]",
    "movdqu xmm1, [rsp + 224]",
    "add rsp, 256",
    "pop rbp",
    "ret",
    ".seh_endproc",
    // ---- probes (Windows x64 convention) ----
    // xlate_probe_load(addr: rcx, out: rdx, size: r8d) -> eax 1 (0 on fault)
    // xlate_probe_store(addr: rcx, in: rdx, size: r8d) -> eax 1 (0 on fault)
    // xlate_probe_cmpxchg(addr: rcx, expected: rdx, desired: r8, size: r9d)
    //   -> eax 1 swapped, 0 mismatch (-1 on fault)
    // A faulting instruction lies between xlate_probe_begin and
    // xlate_probe_end; the cmpxchg16b one between xlate_probe16_begin and
    // xlate_probe16_end (rbx is saved in r11 there).
    ".globl xlate_probe_load",
    ".globl xlate_probe_store",
    ".globl xlate_probe_cmpxchg",
    ".globl xlate_probe_begin",
    ".globl xlate_probe_end",
    ".globl xlate_probe16_begin",
    ".globl xlate_probe16_end",
    ".p2align 4",
    "xlate_probe_begin:",
    "xlate_probe_load:",
    "cmp r8d, 1",
    "je .Lxpl1",
    "cmp r8d, 2",
    "je .Lxpl2",
    "cmp r8d, 4",
    "je .Lxpl4",
    "cmp r8d, 8",
    "je .Lxpl8",
    "movdqu xmm0, [rcx]",
    "movdqu [rdx], xmm0",
    "mov eax, 1",
    "ret",
    ".Lxpl1:",
    "movzx eax, byte ptr [rcx]",
    "mov [rdx], al",
    "mov eax, 1",
    "ret",
    ".Lxpl2:",
    "movzx eax, word ptr [rcx]",
    "mov [rdx], ax",
    "mov eax, 1",
    "ret",
    ".Lxpl4:",
    "mov eax, dword ptr [rcx]",
    "mov [rdx], eax",
    "mov eax, 1",
    "ret",
    ".Lxpl8:",
    "mov rax, qword ptr [rcx]",
    "mov [rdx], rax",
    "mov eax, 1",
    "ret",
    "xlate_probe_store:",
    "cmp r8d, 1",
    "je .Lxps1",
    "cmp r8d, 2",
    "je .Lxps2",
    "cmp r8d, 4",
    "je .Lxps4",
    "cmp r8d, 8",
    "je .Lxps8",
    "movdqu xmm0, [rdx]",
    "movdqu [rcx], xmm0",
    "mov eax, 1",
    "ret",
    ".Lxps1:",
    "mov al, [rdx]",
    "mov byte ptr [rcx], al",
    "mov eax, 1",
    "ret",
    ".Lxps2:",
    "mov ax, [rdx]",
    "mov word ptr [rcx], ax",
    "mov eax, 1",
    "ret",
    ".Lxps4:",
    "mov eax, [rdx]",
    "mov dword ptr [rcx], eax",
    "mov eax, 1",
    "ret",
    ".Lxps8:",
    "mov rax, [rdx]",
    "mov qword ptr [rcx], rax",
    "mov eax, 1",
    "ret",
    "xlate_probe_cmpxchg:",
    "cmp r9d, 16",
    "je .Lxpc16",
    "mov r10, [r8]",
    "mov rax, [rdx]",
    "cmp r9d, 1",
    "je .Lxpc1",
    "cmp r9d, 2",
    "je .Lxpc2",
    "cmp r9d, 4",
    "je .Lxpc4",
    "lock cmpxchg qword ptr [rcx], r10",
    "sete al",
    "movzx eax, al",
    "ret",
    ".Lxpc1:",
    "lock cmpxchg byte ptr [rcx], r10b",
    "sete al",
    "movzx eax, al",
    "ret",
    ".Lxpc2:",
    "lock cmpxchg word ptr [rcx], r10w",
    "sete al",
    "movzx eax, al",
    "ret",
    ".Lxpc4:",
    "lock cmpxchg dword ptr [rcx], r10d",
    "sete al",
    "movzx eax, al",
    "ret",
    ".Lxpc16:",
    "mov r10, rdx",
    "mov r9, rcx",
    "mov r11, rbx",
    "mov rax, [r10]",
    "mov rdx, [r10 + 8]",
    "mov rbx, [r8]",
    "mov rcx, [r8 + 8]",
    "xlate_probe16_begin:",
    "lock cmpxchg16b xmmword ptr [r9]",
    "xlate_probe16_end:",
    "mov rbx, r11",
    "sete al",
    "movzx eax, al",
    "ret",
    "xlate_probe_end:",
);

unsafe extern "sysv64" {
    fn xlate_call_host(frame: *mut HostFrame);
    fn xlate_call_host_abandoned();
    pub fn xlate_enter_guest();
}

unsafe extern "C" {
    fn xlate_probe_load(addr: u64, out: *mut u8, size: u32) -> i32;
    fn xlate_probe_store(addr: u64, input: *const u8, size: u32) -> i32;
    fn xlate_probe_cmpxchg(addr: u64, expected: *const u8, desired: *const u8, size: u32) -> i32;
    static xlate_probe_begin: u8;
    static xlate_probe_end: u8;
    static xlate_probe16_begin: u8;
    static xlate_probe16_end: u8;
}

/// Calls the host function `frame.func` with the System V convention.
///
/// # Safety
///
/// `frame` is a valid HostFrame for the duration of the call, and
/// `frame.func` a host function that can be called with the registers and
/// `frame.nstack` words at `frame.stack` as its arguments.
pub unsafe fn call_host(frame: *mut HostFrame) {
    // SAFETY: the caller guarantees the frame and the callee; the
    // trampoline reads only the frame and the stack words it names.
    unsafe { xlate_call_host(frame) }
}

/// Linux x86_64 `ucontext_t`: `uc_mcontext.gregs` starts at byte 40.
const GREGS: usize = 40;
const REG_RBP: usize = 10;
const REG_RBX: usize = 11;
const REG_RSP: usize = 15;
const REG_RIP: usize = 16;
/// How far below its trampoline a host function's stack pointer may be
/// for a fault to count as the function's own (a larger distance is
/// another stack).
const HOST_CALL_STACK: u64 = 256 << 20;

/// Reads register `reg` of a Linux x86_64 `ucontext_t`.
///
/// # Safety
///
/// `uc` points to a readable `ucontext_t` (andruna-lx's signal frame).
pub(crate) unsafe fn greg(uc: *const u8, reg: usize) -> u64 {
    // SAFETY: gregs lie inside the ucontext (contract).
    unsafe { uc.add(GREGS + reg * 8).cast::<u64>().read_unaligned() }
}

/// Points the interrupted context `uc` of a fault inside the host call
/// `frame` at the call's return: when the signal handler that has `uc`
/// returns, the host function's frames are given up and
/// [`call_host`] returns with zero results, its caller's registers
/// intact. Returns false, changing nothing, when the interrupted stack
/// pointer is not below the call's trampoline on its stack (the fault is
/// not the host function's).
///
/// # Safety
///
/// `uc` is the writable `ucontext_t` of a signal frame of the calling
/// thread, and `frame` the HostFrame of a call made with [`call_host`]
/// that is still in progress on this thread.
pub(crate) unsafe fn abandon(uc: *mut u8, frame: *const HostFrame) -> bool {
    // SAFETY: a live HostFrame (contract).
    let rbp = unsafe { (*frame).frame };
    // SAFETY: a readable ucontext (contract).
    let rsp = unsafe { greg(uc, REG_RSP) };
    if rbp == 0 || rsp >= rbp || rbp - rsp > HOST_CALL_STACK {
        return false;
    }
    let set = |reg: usize, v: u64| {
        // SAFETY: gregs lie inside the writable ucontext (contract).
        unsafe { uc.add(GREGS + reg * 8).cast::<u64>().write_unaligned(v) }
    };
    set(REG_RBP, rbp);
    set(REG_RBX, frame as u64);
    set(REG_RSP, rbp - 32);
    set(REG_RIP, xlate_call_host_abandoned as usize as u64);
    true
}

/// The interrupted instruction of a Linux x86_64 `ucontext_t`, 0 for none.
pub(crate) fn interrupted_pc(uc: *const u8) -> u64 {
    if uc.is_null() {
        return 0;
    }
    // SAFETY: the host passes its ucontext, which holds gregs.
    unsafe { greg(uc, REG_RIP) }
}

/// Reads `size` (1, 2, 4, 8, 16) bytes of guest memory; false on a fault.
pub fn load(addr: u64, out: &mut [u8]) -> bool {
    // The probe reads `addr` with fault recovery and writes at most
    // `out.len()` bytes (sizes are 1, 2, 4, 8 or 16).
    debug_assert!(matches!(out.len(), 1 | 2 | 4 | 8 | 16));
    // SAFETY: as above.
    unsafe { xlate_probe_load(addr, out.as_mut_ptr(), out.len() as u32) == 1 }
}

/// Writes guest memory; false on a fault.
pub fn store(addr: u64, input: &[u8]) -> bool {
    debug_assert!(matches!(input.len(), 1 | 2 | 4 | 8 | 16));
    // SAFETY: the probe writes `addr` with fault recovery.
    unsafe { xlate_probe_store(addr, input.as_ptr(), input.len() as u32) == 1 }
}

/// An atomic compare-and-swap on guest memory: 1 swapped, 0 mismatch, -1
/// fault.
pub fn cmpxchg(addr: u64, expected: &[u8], desired: &[u8]) -> i32 {
    debug_assert_eq!(expected.len(), desired.len());
    // SAFETY: the probe accesses `addr` with fault recovery and reads the
    // two buffers of the given size.
    unsafe {
        xlate_probe_cmpxchg(
            addr,
            expected.as_ptr(),
            desired.as_ptr(),
            expected.len() as u32,
        )
    }
}

/// If `ctx` faulted inside a probe, makes the probe return its failure
/// value and returns true.
pub fn fixup_probe_fault(ctx: &mut windows::Win32::System::Diagnostics::Debug::CONTEXT) -> bool {
    // Only the addresses of the labels are taken.
    let (b, e, b16, e16) = (
        &raw const xlate_probe_begin as u64,
        &raw const xlate_probe_end as u64,
        &raw const xlate_probe16_begin as u64,
        &raw const xlate_probe16_end as u64,
    );
    let rip = ctx.Rip;
    if !(b..e).contains(&rip) {
        return false;
    }
    let fail: u64 = if (b16..e16).contains(&rip) {
        ctx.Rbx = ctx.R11;
        u64::MAX
    } else if rip >= xlate_probe_cmpxchg as usize as u64 {
        u64::MAX
    } else {
        0
    };
    // The probes push nothing: [rsp] is the return address.
    // SAFETY: rsp of the faulting probe points at its return address on
    // this thread's stack.
    let ret = unsafe { *(ctx.Rsp as *const u64) };
    ctx.Rsp += 8;
    ctx.Rip = ret;
    ctx.Rax = fail & 0xffff_ffff;
    true
}
