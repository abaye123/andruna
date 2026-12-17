//! Raw `syscall` instructions in guest x86_64 code (ADR 0213).
//!
//! bionic's calls reach the host through `__andruna_syscall` (ADR 0016),
//! but an app's own library may execute the `syscall` instruction itself.
//! On Windows that enters the NT kernel with a Linux number, and the code
//! gets an `NTSTATUS` back. So the instruction is replaced before the code
//! runs:
//!
//! - [`scan`] finds the `syscall` instructions of an object's code: those
//!   in the functions `.eh_frame` describes (each decoded from its start)
//!   and those on the paths of recursive descent from the object's entry
//!   points. A byte pair `0f 05` that neither decodes as an instruction is
//!   left alone, and so is an instruction in bytes that look encrypted or
//!   compressed (entropy above [`ENTROPY_LIMIT`]).
//! - [`trap_object`] replaces each with `ud2` (also two bytes) after
//!   relocation and before the object's initializers, and records it.
//! - [`enter`], called by the loader's vectored handler for an illegal
//!   instruction at a recorded site, resumes the thread in [`trap_entry`],
//!   which makes the call through `__andruna_syscall` with the registers
//!   the instruction preserves kept, and returns after the site.

use std::collections::BTreeSet;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use andruna_lx::linux::mman::{PROT_EXEC, PROT_READ, PROT_WRITE};
use iced_x86::{Code, Decoder, DecoderOptions, FlowControl, Instruction};

use crate::elf::{PF_X, STT_FUNC, STT_GNU_IFUNC};
use crate::image::{PAGE, page_down};
use crate::object::Object;

/// `ud2`, which replaces a `syscall` (`0f 05`) of the same length.
const UD2: [u8; 2] = [0x0f, 0x0b];
const SYSCALL: [u8; 2] = [0x0f, 0x05];

/// Bits per byte above which a region is taken as encrypted or compressed
/// rather than code (compiled x86_64 code is below about 6.5).
pub const ENTROPY_LIMIT: f64 = 7.2;
/// The bytes around a site whose entropy is measured.
const ENTROPY_WINDOW: u64 = 4096;
/// The most instructions recursive descent decodes for one object.
const DESCENT_BUDGET: usize = 4_000_000;
/// The System V red zone below the stack pointer, which the trap keeps.
const RED_ZONE: u64 = 128;

/// An executable range of an object, as mapped.
#[derive(Clone, Copy)]
pub struct Range<'a> {
    pub addr: u64,
    pub bytes: &'a [u8],
}

/// What [`scan`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// The `syscall` instructions to trap, ascending.
    pub sites: Vec<u64>,
    /// `syscall` instructions left because their bytes look encrypted.
    pub high_entropy: Vec<u64>,
}

struct Text<'a> {
    ranges: &'a [Range<'a>],
}

impl<'a> Text<'a> {
    /// The range holding `addr` and the bytes from `addr` to its end.
    fn at(&self, addr: u64) -> Option<&'a [u8]> {
        self.ranges.iter().find_map(|r| {
            let off = addr.checked_sub(r.addr)?;
            (off < r.bytes.len() as u64).then(|| &r.bytes[off as usize..])
        })
    }

    fn window(&self, addr: u64) -> &'a [u8] {
        self.ranges
            .iter()
            .find(|r| addr >= r.addr && addr - r.addr < r.bytes.len() as u64)
            .map(|r| {
                let lo = page_down(addr).max(r.addr) - r.addr;
                let hi =
                    (page_down(addr) + ENTROPY_WINDOW).min(r.addr + r.bytes.len() as u64) - r.addr;
                &r.bytes[lo as usize..hi as usize]
            })
            .unwrap_or(&[])
    }
}

/// Decodes the instruction at `addr`; `None` outside the code or for an
/// invalid encoding.
fn decode(code: &Text<'_>, addr: u64) -> Option<Instruction> {
    let b = code.at(addr)?;
    let mut d = Decoder::with_ip(64, b, addr, DecoderOptions::NONE);
    let i = d.decode();
    (!i.is_invalid()).then_some(i)
}

/// The byte pairs `0f 05` of the code.
fn candidates(ranges: &[Range<'_>]) -> Vec<u64> {
    let mut v = vec![];
    for r in ranges {
        for (i, w) in r.bytes.windows(2).enumerate() {
            if w == SYSCALL {
                v.push(r.addr + i as u64);
            }
        }
    }
    v
}

/// The `syscall` instructions of the function `[start, end)`, decoded from
/// its start; `None` when an instruction does not decode.
fn sweep(code: &Text<'_>, start: u64, end: u64) -> Option<Vec<u64>> {
    let mut v = vec![];
    let mut ip = start;
    while ip < end {
        let i = decode(code, ip)?;
        if i.code() == Code::Syscall {
            v.push(ip);
        }
        ip = i.next_ip();
    }
    Some(v)
}

/// Instruction starts already decoded: a bit per byte of each range.
struct Seen {
    bits: Vec<Vec<u64>>,
}

impl Seen {
    fn new(ranges: &[Range<'_>]) -> Self {
        Self {
            bits: ranges
                .iter()
                .map(|r| vec![0; r.bytes.len().div_ceil(64)])
                .collect(),
        }
    }

    /// Marks `addr`; false when it was marked already or is not code.
    fn insert(&mut self, ranges: &[Range<'_>], addr: u64) -> bool {
        for (k, r) in ranges.iter().enumerate() {
            if let Some(off) = addr.checked_sub(r.addr)
                && off < r.bytes.len() as u64
            {
                let (w, m) = ((off / 64) as usize, 1u64 << (off % 64));
                let had = self.bits[k][w] & m != 0;
                self.bits[k][w] |= m;
                return !had;
            }
        }
        false
    }
}

/// The `syscall` instructions on the paths from `roots`: direct calls,
/// jumps and branches are followed; returns, indirect jumps, traps and
/// invalid encodings end a path.
fn descend(code: &Text<'_>, roots: impl IntoIterator<Item = u64>) -> BTreeSet<u64> {
    let mut found = BTreeSet::new();
    let mut seen = Seen::new(code.ranges);
    let mut work: Vec<u64> = roots.into_iter().collect();
    let mut budget = DESCENT_BUDGET;
    while let Some(mut ip) = work.pop() {
        loop {
            if budget == 0 || !seen.insert(code.ranges, ip) {
                break;
            }
            budget -= 1;
            let Some(i) = decode(code, ip) else {
                break;
            };
            if i.code() == Code::Syscall {
                found.insert(ip);
                ip = i.next_ip();
                continue;
            }
            match i.flow_control() {
                FlowControl::Next | FlowControl::IndirectCall | FlowControl::XbeginXabortXend => {}
                FlowControl::Call | FlowControl::ConditionalBranch => {
                    work.push(i.near_branch_target());
                }
                FlowControl::UnconditionalBranch => {
                    work.push(i.near_branch_target());
                    break;
                }
                FlowControl::IndirectBranch
                | FlowControl::Return
                | FlowControl::Interrupt
                | FlowControl::Exception => break,
            }
            ip = i.next_ip();
        }
    }
    found
}

/// Shannon entropy of `b`, in bits per byte.
pub fn entropy(b: &[u8]) -> f64 {
    if b.is_empty() {
        return 0.0;
    }
    let mut n = [0u32; 256];
    for &x in b {
        n[x as usize] += 1;
    }
    let len = b.len() as f64;
    n.iter()
        .filter(|&&c| c != 0)
        .map(|&c| {
            let p = c as f64 / len;
            -p * p.log2()
        })
        .sum()
}

/// Finds the `syscall` instructions of code `ranges`. `functions`: the
/// `(start, end)` ranges `.eh_frame` describes; `roots`: entry points
/// (exported functions, initializers, the entry).
pub fn scan(ranges: &[Range<'_>], roots: &[u64], functions: &[(u64, u64)]) -> Scan {
    let cands = candidates(ranges);
    if cands.is_empty() {
        return Scan::default();
    }
    let code = Text { ranges };
    let mut funcs = functions.to_vec();
    funcs.sort_unstable();
    let containing = |a: u64| -> Option<(u64, u64)> {
        let i = funcs.partition_point(|f| f.0 <= a);
        funcs[..i].iter().rev().take(4).find(|f| a < f.1).copied()
    };
    // Candidates in a function that decodes are decided by its sweep; the
    // rest by recursive descent.
    let mut sites: BTreeSet<u64> = BTreeSet::new();
    let mut swept: std::collections::HashMap<u64, Option<Vec<u64>>> = Default::default();
    let mut open = vec![];
    for &c in &cands {
        match containing(c) {
            Some((s, e)) => {
                let r = swept.entry(s).or_insert_with(|| sweep(&code, s, e));
                match r {
                    Some(v) => {
                        if v.binary_search(&c).is_ok() {
                            sites.insert(c);
                        }
                    }
                    None => open.push(c),
                }
            }
            None => open.push(c),
        }
    }
    if !open.is_empty() {
        let reached = descend(
            &code,
            roots.iter().copied().chain(funcs.iter().map(|f| f.0)),
        );
        sites.extend(open.iter().filter(|c| reached.contains(c)));
    }
    let mut out = Scan::default();
    for s in sites {
        if entropy(code.window(s)) > ENTROPY_LIMIT {
            out.high_entropy.push(s);
        } else {
            out.sites.push(s);
        }
    }
    out
}

/// Trapped sites of every loaded object.
static SITES: RwLock<BTreeSet<u64>> = RwLock::new(BTreeSet::new());

fn is_site(pc: u64) -> bool {
    SITES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&pc)
}

/// Replaces each site (a `syscall`) with `ud2` and records it. `prot`:
/// the protection each page gets back. Pages whose change fails are left
/// as they were; returns the sites trapped.
pub fn trap_sites(sites: &[u64], prot: impl Fn(u64) -> u32) -> Vec<u64> {
    let mut done = vec![];
    let mut i = 0;
    while i < sites.len() {
        let page = page_down(sites[i]);
        let mut j = i;
        while j < sites.len() && page_down(sites[j]) == page {
            j += 1;
        }
        // A site may end on the next page.
        let len = if page_down(sites[j - 1] + 1) != page {
            2 * PAGE
        } else {
            PAGE
        };
        if andruna_lx::mem::mprotect(
            page as usize,
            len as usize,
            PROT_READ | PROT_WRITE | PROT_EXEC,
        )
        .is_ok()
        {
            for &s in &sites[i..j] {
                let p = s as *mut [u8; 2];
                // SAFETY: the page was just made writable; `s` is a
                // `syscall` instruction of the object's code, which no
                // thread runs yet.
                unsafe {
                    if p.read_unaligned() == SYSCALL {
                        p.write_unaligned(UD2);
                        done.push(s);
                    }
                }
            }
            let _ = andruna_lx::mem::mprotect(page as usize, PAGE as usize, prot(page));
            if len > PAGE {
                let _ = andruna_lx::mem::mprotect(
                    (page + PAGE) as usize,
                    PAGE as usize,
                    prot(page + PAGE),
                );
            }
        }
        i = j;
    }
    SITES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .extend(done.iter().copied());
    done
}

/// Forgets the sites in `[start, end)` (the object is unloaded).
pub fn forget(start: u64, end: u64) {
    let mut s = SITES.write().unwrap_or_else(|e| e.into_inner());
    let gone: Vec<u64> = s.range(start..end).copied().collect();
    for g in gone {
        s.remove(&g);
    }
}

/// Whether the object is one of Andruna's own system libraries, whose
/// system calls all go through bionic's stubs (ADR 0016).
fn system_object(path: &str) -> bool {
    [
        "/system/",
        "/system_ext/",
        "/apex/",
        "/vendor/",
        "/product/",
        "/odm/",
    ]
    .iter()
    .any(|p| path.starts_with(p))
}

/// Scans a relocated object that is not yet initialized and traps its
/// `syscall` instructions; reports the result on standard error when it
/// found any.
pub fn trap_object(o: &Object, roots: &[u64]) {
    if system_object(&o.path) {
        return;
    }
    let ranges: Vec<Range<'_>> = o
        .headers
        .loads()
        .filter(|p| p.p_flags & PF_X != 0 && p.p_filesz != 0)
        .filter_map(|p| {
            let bytes = o.bytes(p.p_vaddr, p.p_filesz).ok()?;
            Some(Range {
                addr: o.addr(p.p_vaddr),
                bytes,
            })
        })
        .collect();
    if candidates(&ranges).is_empty() {
        return;
    }
    let t0 = std::time::Instant::now();
    let mut entry = roots.to_vec();
    if o.headers.ehdr.e_entry != 0 {
        entry.push(o.addr(o.headers.ehdr.e_entry));
    }
    for i in 0..o.nsyms {
        if let Ok(s) = o.sym(i)
            && s.is_defined()
            && matches!(s.kind(), STT_FUNC | STT_GNU_IFUNC)
            && s.st_value != 0
        {
            entry.push(o.addr(s.st_value));
        }
    }
    let functions = crate::unwind::functions(o);
    let found = scan(&ranges, &entry, &functions);
    crate::debug::trace(format_args!(
        "{}: raw system call scan, {} sites, {} us",
        o.name,
        found.sites.len() + found.high_entropy.len(),
        t0.elapsed().as_micros()
    ));
    if found.sites.is_empty() && found.high_entropy.is_empty() {
        return;
    }
    let trapped = trap_sites(&found.sites, |page| o.image.page_prot(&o.headers, page));
    crate::debug::report(format_args!(
        "{}: {} raw system call instructions trapped, {} left in encrypted-looking code, \
         {} not changed ({} ms, ADR 0213)",
        o.name,
        trapped.len(),
        found.high_entropy.len(),
        found.sites.len() - trapped.len(),
        t0.elapsed().as_millis()
    ));
}

/// How many trapped calls [`recent`] keeps.
const RECENT: usize = 16;

/// One trapped call: the site, the number, the first three arguments and
/// the thread (0: the slot is empty).
struct Recent {
    words: [AtomicU64; 6],
}

static RECENT_CALLS: [Recent; RECENT] = [const {
    Recent {
        words: [const { AtomicU64::new(0) }; 6],
    }
}; RECENT];
static RECENT_NEXT: AtomicUsize = AtomicUsize::new(0);

/// Records a trapped call for [`recent`]; lock-free, as it runs in the
/// exception handler. A slot that two threads fill at once may mix their
/// words, which costs a crash report one confused line at most.
fn record(words: [u64; 6]) {
    let i = RECENT_NEXT.fetch_add(1, Ordering::Relaxed) % RECENT;
    for (w, v) in RECENT_CALLS[i].words.iter().zip(words) {
        w.store(v, Ordering::Relaxed);
    }
}

/// The last trapped calls, oldest first: `[site, number, arg0, arg1,
/// arg2, thread]`. A crash report shows what an app's own system calls
/// did before it ended (reports #106 and #108: a packer that ended on an
/// illegal instruction in code it generated).
pub fn recent() -> Vec<[u64; 6]> {
    let next = RECENT_NEXT.load(Ordering::Relaxed);
    (0..RECENT)
        .map(|k| (next + k) % RECENT)
        .map(|i| {
            let mut w = [0u64; 6];
            for (o, a) in w.iter_mut().zip(&RECENT_CALLS[i].words) {
                *o = a.load(Ordering::Relaxed);
            }
            w
        })
        .filter(|w| w[0] != 0)
        .collect()
}

/// The trapped site that the bytes `window` around an illegal instruction
/// copy: `window[at..at + 2]` is a `ud2`, and the same bytes surround a
/// recorded site (read with `read(addr, len)`). Code that an app copied
/// from its own library after the loader trapped a `syscall` there, and
/// now runs at an address no site is recorded at.
pub fn copied_site(
    window: &[u8],
    at: usize,
    read: impl Fn(u64, usize) -> Option<Vec<u8>>,
) -> Option<u64> {
    if window.get(at..at + 2) != Some(&UD2[..]) {
        return None;
    }
    let sites: Vec<u64> = SITES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .copied()
        .collect();
    sites
        .into_iter()
        .find(|&s| s >= at as u64 && read(s - at as u64, window.len()).is_some_and(|b| b == window))
}

/// Called by the vectored handler for an illegal instruction: at a trapped
/// site, makes the thread continue in [`trap_entry`] with the address after
/// the site on its stack, below the red zone. Returns false elsewhere.
pub fn enter(ctx: &mut windows::Win32::System::Diagnostics::Debug::CONTEXT) -> bool {
    if !is_site(ctx.Rip) {
        return false;
    }
    record([
        ctx.Rip,
        ctx.Rax,
        ctx.Rdi,
        ctx.Rsi,
        ctx.Rdx,
        u64::from(andruna_lx::process::gettid() as u32),
    ]);
    let sp = ctx.Rsp - RED_ZONE - 8;
    // SAFETY: the thread's stack below its red zone is free, as for a
    // signal frame; a first touch of a lazily committed page faults and is
    // committed by the handler, as any stack access.
    unsafe { (sp as *mut u64).write(ctx.Rip + 2) };
    ctx.Rsp = sp;
    ctx.Rip = trap_entry as usize as u64;
    true
}

/// Bytes of the `XSAVE` area: the standard layout up to the AVX-512
/// state (0xa80), rounded up.
const XSAVE_SIZE: usize = 4096;

/// Where [`enter`] resumes a thread that reached a trapped `syscall`: the
/// address after the site at `[rsp]`, the caller's stack 128 bytes above
/// it, the number in `rax` and the arguments in `rdi rsi rdx r10 r8 r9`.
/// Makes the call through `__andruna_syscall` (which takes the fourth
/// argument in `rcx`), keeps every register the instruction keeps
/// (general, x87, SSE, AVX and AVX-512 state, flags), sets `rcx` to the
/// return address and `r11` to the flags as the instruction does, and
/// returns there. Keeps a frame record for the stack walker
/// ([`is_trap_entry`]).
///
/// # Safety
///
/// Entered only from [`enter`].
#[unsafe(naked)]
pub unsafe extern "sysv64" fn trap_entry() {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "pushfq",
        "push rdi",
        "push rsi",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push rax",
        "sub rsp, {size} + 64",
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
        "mov rax, [rbp - 64]",
        "mov rdx, [rbp - 32]",
        "mov rcx, [rbp - 56]",
        "call {syscall}",
        "mov [rbp - 64], rax",
        "mov eax, 0xe7",
        "xor edx, edx",
        "xrstor64 [rsp]",
        "lea rsp, [rbp - 64]",
        "pop rax",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "mov r11, [rsp]",
        "mov rcx, [rbp + 8]",
        "popfq",
        "pop rbp",
        "ret {red}",
        ".globl andruna_trap_entry_end",
        "andruna_trap_entry_end:",
        size = const XSAVE_SIZE,
        red = const RED_ZONE,
        syscall = sym crate::syscall::andruna_syscall,
    )
}

unsafe extern "C" {
    /// The end of [`trap_entry`]'s code.
    static andruna_trap_entry_end: u8;
}

/// Whether `pc` is in [`trap_entry`], which has no unwind data but keeps a
/// frame record whose caller's stack pointer is 128 bytes higher.
pub(crate) fn is_trap_entry(pc: u64) -> bool {
    (trap_entry as usize as u64..&raw const andruna_trap_entry_end as u64).contains(&pc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_one(bytes: &[u8], roots: &[u64], functions: &[(u64, u64)]) -> Scan {
        scan(
            &[Range {
                addr: 0x1000,
                bytes,
            }],
            roots,
            functions,
        )
    }

    // mov eax, 39; syscall; ret
    const GETPID: [u8; 8] = [0xb8, 0x27, 0, 0, 0, 0x0f, 0x05, 0xc3];

    #[test]
    fn a_reached_syscall_is_a_site() {
        assert_eq!(scan_one(&GETPID, &[0x1000], &[]).sites, vec![0x1005]);
    }

    #[test]
    fn a_syscall_in_a_described_function_is_a_site_without_roots() {
        assert_eq!(
            scan_one(&GETPID, &[], &[(0x1000, 0x1008)]).sites,
            vec![0x1005]
        );
    }

    #[test]
    fn bytes_inside_an_instruction_are_not_a_site() {
        // mov eax, 0x50f; ret: the pair is the immediate.
        let b = [0xb8, 0x0f, 0x05, 0, 0, 0xc3];
        assert_eq!(scan_one(&b, &[0x1000], &[]), Scan::default());
        assert_eq!(scan_one(&b, &[], &[(0x1000, 0x1006)]), Scan::default());
    }

    #[test]
    fn bytes_no_path_reaches_are_not_a_site() {
        // jmp +2 (over the pair); ret
        let b = [0xeb, 0x02, 0x0f, 0x05, 0xc3];
        assert_eq!(scan_one(&b, &[0x1000], &[]), Scan::default());
        // Nor without any root or function.
        assert_eq!(scan_one(&GETPID, &[], &[]), Scan::default());
    }

    #[test]
    fn branches_and_calls_are_followed() {
        // call +5 (to the getpid code); ret; then the getpid code.
        let mut b = vec![0xe8, 0x01, 0, 0, 0, 0xc3];
        b.extend_from_slice(&GETPID);
        assert_eq!(scan_one(&b, &[0x1000], &[]).sites, vec![0x100b]);
        // je to it.
        let mut b = vec![0x74, 0x01, 0xc3];
        b.extend_from_slice(&GETPID);
        assert_eq!(scan_one(&b, &[0x1000], &[]).sites, vec![0x1008]);
    }

    #[test]
    fn a_function_that_does_not_decode_decides_nothing() {
        // An invalid opcode (0x06 in 64-bit mode) before the pair: the
        // sweep fails, and with no root the pair stays.
        let mut b = vec![0x06];
        b.extend_from_slice(&GETPID);
        assert_eq!(scan_one(&b, &[], &[(0x1000, 0x1009)]), Scan::default());
        // A root that reaches it still finds it.
        assert_eq!(
            scan_one(&b, &[0x1001], &[(0x1000, 0x1009)]).sites,
            vec![0x1006]
        );
    }

    #[test]
    fn a_syscall_among_encrypted_bytes_is_left() {
        let mut b = GETPID.to_vec();
        // xorshift bytes: about 8 bits per byte.
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        while b.len() < 4096 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            b.push(x as u8);
        }
        assert!(entropy(&b) > ENTROPY_LIMIT);
        let s = scan_one(&b, &[0x1000], &[]);
        assert!(s.sites.is_empty());
        assert_eq!(s.high_entropy, vec![0x1005]);
    }

    #[test]
    fn system_libraries_are_not_scanned() {
        assert!(system_object("/system/lib64/libc.so"));
        assert!(system_object("/apex/com.android.art/lib64/libart.so"));
        assert!(!system_object(
            "/data/app/com.example/base.apk!/lib/x86_64/libfoo.so"
        ));
        assert!(!system_object("/data/user/0/com.example/files/libbar.so"));
    }

    // Guest code that executes `syscall` itself, as an app library or Go
    // runtime does. Copied into lx memory by the test; never run in place.

    /// `raw6(n, a1, a2, a3, a4, a5)`: a raw system call, the sixth
    /// argument 0.
    #[unsafe(naked)]
    unsafe extern "sysv64" fn raw6_code() {
        core::arch::naked_asm!(
            "mov rax, rdi",
            "mov rdi, rsi",
            "mov rsi, rdx",
            "mov rdx, rcx",
            "mov r10, r8",
            "mov r8, r9",
            "xor r9d, r9d",
            "syscall",
            "ret",
            ".globl andruna_test_raw6_end",
            "andruna_test_raw6_end:",
        )
    }

    /// `regs(out)`: `getpid` with known values in the registers the
    /// instruction keeps; stores `rdi rsi rdx r10 r8 r9 rcx r11`, `xmm0`,
    /// `xmm15` and `rax` after it to `out[0..11]`.
    #[unsafe(naked)]
    unsafe extern "sysv64" fn regs_code() {
        core::arch::naked_asm!(
            "push rbx",
            "mov rbx, rdi",
            "mov eax, 39",
            "mov rdi, 0x11",
            "mov rsi, 0x22",
            "mov rdx, 0x33",
            "mov r10, 0x44",
            "mov r8, 0x55",
            "mov r9, 0x66",
            "movq xmm0, rsi",
            "movq xmm15, rdx",
            "mov rcx, 0x77",
            "mov r11, 0x88",
            "syscall",
            "mov [rbx], rdi",
            "mov [rbx + 8], rsi",
            "mov [rbx + 16], rdx",
            "mov [rbx + 24], r10",
            "mov [rbx + 32], r8",
            "mov [rbx + 40], r9",
            "mov [rbx + 48], rcx",
            "mov [rbx + 56], r11",
            "movq [rbx + 64], xmm0",
            "movq [rbx + 72], xmm15",
            "mov [rbx + 80], rax",
            "pop rbx",
            "ret",
            ".globl andruna_test_regs_end",
            "andruna_test_regs_end:",
        )
    }

    unsafe extern "C" {
        static andruna_test_raw6_end: u8;
        static andruna_test_regs_end: u8;
    }

    type Raw6 = unsafe extern "sysv64" fn(i64, i64, i64, i64, i64, i64) -> i64;

    /// Code with raw `syscall` instructions, in lx memory as an object's
    /// code is, scanned and trapped by the loader's path: each call gets
    /// lx's Linux result, and the registers the instruction keeps are kept.
    #[test]
    fn trapped_raw_syscalls_reach_lx() {
        use andruna_lx::linux::mman::{MAP_ANONYMOUS, MAP_PRIVATE};
        crate::debug::install_handler();
        let m = andruna_lx::mem::mmap(
            0,
            PAGE as usize,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
        .unwrap() as u64;
        let raw6 = raw6_code as usize;
        let regs = regs_code as usize;
        let raw6_len = &raw const andruna_test_raw6_end as usize - raw6;
        let regs_len = &raw const andruna_test_regs_end as usize - regs;
        // SAFETY: the mapping holds both pieces of code (each is short);
        // the sources are this executable's code.
        unsafe {
            core::ptr::copy_nonoverlapping(raw6 as *const u8, m as *mut u8, raw6_len);
            core::ptr::copy_nonoverlapping(regs as *const u8, (m + 256) as *mut u8, regs_len);
        }
        andruna_lx::mem::mprotect(m as usize, PAGE as usize, PROT_READ | PROT_EXEC).unwrap();
        // SAFETY: the mapping is readable for a page.
        let bytes = unsafe { core::slice::from_raw_parts(m as *const u8, PAGE as usize) };
        let found = scan(&[Range { addr: m, bytes }], &[m, m + 256], &[]);
        assert_eq!(found.sites.len(), 2, "{found:?}");
        let trapped = trap_sites(&found.sites, |_| PROT_READ | PROT_EXEC);
        assert_eq!(trapped, found.sites);
        for &s in &trapped {
            // SAFETY: inside the readable mapping.
            assert_eq!(unsafe { (s as *const [u8; 2]).read() }, UD2);
        }

        // SAFETY: the mapping now holds `raw6_code`.
        let raw: Raw6 = unsafe { core::mem::transmute(m as usize) };
        // Every call below passes arguments that satisfy the call's
        // contract, as for the Linux kernel.
        let raw = |n: i64, a1: i64, a2: i64, a3: i64, a4: i64, a5: i64| -> i64 {
            // SAFETY: the code is `raw6_code`; the arguments are valid
            // (above).
            unsafe { raw(n, a1, a2, a3, a4, a5) }
        };
        // SAFETY: getpid has no arguments.
        let pid = unsafe { crate::syscall::dispatch(39, [0; 6]) };
        assert!(pid > 0);
        assert_eq!(raw(39, 0, 0, 0, 0, 0), pid, "getpid");
        // The crash report's list of recent trapped calls has it.
        assert!(
            recent()
                .iter()
                .any(|w| w[0] == found.sites[0] && w[1] == 39),
            "{:x?}",
            recent()
        );

        // The trapped code copied elsewhere (as a packer copies its own
        // code): the copy's ud2 is recognized as the site's.
        let copy = andruna_lx::mem::mmap(
            0,
            PAGE as usize,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
        .unwrap() as u64;
        // SAFETY: both mappings are a readable page; the copy is writable.
        unsafe { core::ptr::copy_nonoverlapping(m as *const u8, copy as *mut u8, PAGE as usize) };
        let read = |a: u64, n: usize| -> Option<Vec<u8>> {
            let inside = |base: u64| a >= base && a + n as u64 <= base + PAGE;
            if !inside(m) && !inside(copy) {
                return None;
            }
            // SAFETY: inside one of the two readable mappings (checked).
            Some(unsafe { core::slice::from_raw_parts(a as *const u8, n) }.to_vec())
        };
        let site = found.sites[0];
        let at = ((site - m) as usize).min(16);
        let copied_pc = copy + (site - m);
        let window = read(copied_pc - at as u64, 32).unwrap();
        assert_eq!(copied_site(&window, at, read), Some(site));
        // Not a ud2 at `at`: no site.
        assert_eq!(copied_site(&window, at + 1, read), None);
        andruna_lx::mem::munmap(copy as usize, PAGE as usize).unwrap();

        // mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE |
        // MAP_ANONYMOUS, -1, 0): an address, not an NTSTATUS.
        let a = raw(9, 0, 4096, 3, 0x22, -1);
        assert!(a > 0 && a % 4096 == 0, "mmap gave {a:#x}");
        // SAFETY: just mapped read-write.
        unsafe { (a as *mut u64).write(7) };
        assert_eq!(raw(11, a, 4096, 0, 0, 0), 0, "munmap");

        // A pipe: write, read.
        let mut fds = [0i32; 2];
        assert_eq!(raw(293, fds.as_mut_ptr() as i64, 0, 0, 0, 0), 0);
        let msg = b"raw";
        let w = raw(1, fds[1] as i64, msg.as_ptr() as i64, 3, 0, 0);
        assert_eq!(w, 3, "write");
        let mut buf = [0u8; 3];
        let r = raw(0, fds[0] as i64, buf.as_mut_ptr() as i64, 3, 0, 0);
        assert_eq!((r, &buf), (3, msg), "read");
        for fd in fds {
            assert_eq!(raw(3, fd as i64, 0, 0, 0, 0), 0, "close");
        }

        // openat(AT_FDCWD, a missing file): Linux's -ENOENT.
        let path = b"/andruna-no-such-file\0";
        let e = raw(257, -100, path.as_ptr() as i64, 0, 0, 0);
        assert_eq!(e, -2, "openat");

        // futex: a wait on a changed value fails with -EAGAIN, a wake with
        // no waiter wakes none.
        let word = 1u32;
        let p = &word as *const u32 as i64;
        let private = 128;
        assert_eq!(raw(202, p, private, 0, 0, 0), -11, "FUTEX_WAIT");
        assert_eq!(raw(202, p, 1 | private, 1, 0, 0), 0, "FUTEX_WAKE");

        // The registers.
        let mut out = [0u64; 11];
        // SAFETY: the mapping holds `regs_code` at +256.
        let regs_fn: unsafe extern "sysv64" fn(*mut u64) =
            unsafe { core::mem::transmute((m + 256) as usize) };
        // SAFETY: `out` has the 11 words the code stores.
        unsafe { regs_fn(out.as_mut_ptr()) };
        assert_eq!(&out[..6], &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66], "{out:x?}");
        assert_eq!(out[6], found.sites[1] + 2, "rcx: the next instruction");
        assert_eq!(out[7] & 0x202, 0x202, "r11: the flags");
        assert_eq!((out[8], out[9]), (0x22, 0x33), "xmm0, xmm15");
        assert_eq!(out[10] as i64, pid, "rax");

        // What a trapped call costs, for ADR 0213.
        let n = 20_000;
        let t = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(raw(39, 0, 0, 0, 0, 0));
        }
        let trapped_ns = t.elapsed().as_nanos() / n;
        let t = std::time::Instant::now();
        for _ in 0..n {
            // SAFETY: getpid.
            std::hint::black_box(unsafe { crate::syscall::dispatch(39, [0; 6]) });
        }
        let direct_ns = t.elapsed().as_nanos() / n;
        eprintln!("raw getpid: {trapped_ns} ns trapped, {direct_ns} ns dispatched");

        forget(m, m + PAGE);
        assert!(!is_site(found.sites[0]));
        andruna_lx::mem::munmap(m as usize, PAGE as usize).unwrap();
    }
}
