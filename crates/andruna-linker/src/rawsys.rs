//! Raw `syscall` instructions in guest x86_64 code (ADR 0213).
//!
//! bionic's calls reach the host through `__andruna_syscall` (ADR 0016),
//! but an app's own library may execute the `syscall` instruction itself.
//! On Windows that enters the NT kernel with a Linux number, and the code
//! gets an `NTSTATUS` back. So the instruction is replaced before the code
//! runs:
//!
//! - [`scan`] finds the `syscall` instructions of an object's code: those
//!   in the functions `.eh_frame` describes (each decoded from its start),
//!   those on the paths of recursive descent from the object's entry
//!   points, and those in code that neither covers whose neighbours are
//!   those of a call ([`is_call_context`]). Any other byte pair `0f 05` is
//!   left alone, and so is an instruction in bytes that look encrypted or
//!   compressed (entropy above [`ENTROPY_LIMIT`]).
//! - [`trap_object`] replaces each with `ud2` (also two bytes) after
//!   relocation and before the object's initializers, and records it.
//! - [`enter`], called by the loader's vectored handler for an illegal
//!   instruction at a recorded site, resumes the thread in [`trap_entry`],
//!   which makes the call through `__andruna_syscall` with the registers
//!   the instruction preserves kept, and returns after the site.
//! - Code that is in no object: [`code_became_executable`] looks at memory
//!   the app makes executable (`mprotect`), and [`enter`] also takes a
//!   `ud2` that the app copied from a trapped site with the code around it.
//! - In a library made with Go, whose stacks have no room for an exception,
//!   [`direct`] makes the call a jump where it can, and [`goroutine`] moves
//!   the pointer to the running goroutine to where reading it raises none.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use andruna_lx::linux::mman::{PROT_EXEC, PROT_READ, PROT_WRITE};
use iced_x86::{Code, Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, Register};

use crate::elf::{PF_X, STT_FUNC, STT_GNU_IFUNC};
use crate::image::{PAGE, page_down};
use crate::object::Object;

mod direct;
mod goroutine;

pub(crate) use direct::{Gate, is_entry as is_direct_entry};

/// `ud2`, which replaces a `syscall` (`0f 05`) of the same length.
const UD2: [u8; 2] = [0x0f, 0x0b];
const SYSCALL: [u8; 2] = [0x0f, 0x05];

/// Bits per byte above which a region is taken as encrypted or compressed
/// rather than code (compiled x86_64 code is below about 6.5).
pub const ENTROPY_LIMIT: f64 = 7.2;
/// The bytes around a site whose entropy is measured (1 KiB: large enough
/// that random or compressed bytes stay well above [`ENTROPY_LIMIT`], small
/// enough that a short unpacker stub beside compressed data stays below it).
const ENTROPY_WINDOW: u64 = 1024;
/// Fewest bytes a one-sided window needs before it is trusted as a sample
/// of the surrounding code (smaller samples under-estimate random entropy).
const ENTROPY_SIDE_MIN: u64 = 512;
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

    /// Whether `addr` lies inside encrypted or compressed bytes rather than
    /// code. Looks at up to [`ENTROPY_WINDOW`] bytes centered on `addr`, and
    /// at the same span starting or ending at `addr` when at least
    /// [`ENTROPY_SIDE_MIN`] bytes are available on that side, so an unpacker
    /// stub sitting right beside compressed data is judged by its own code
    /// while a pair inside compressed data stays high on every window.
    fn is_high_entropy(&self, addr: u64) -> bool {
        let Some(r) = self
            .ranges
            .iter()
            .find(|r| addr >= r.addr && addr - r.addr < r.bytes.len() as u64)
        else {
            return false;
        };
        let end = r.addr.saturating_add(r.bytes.len() as u64);
        let half = ENTROPY_WINDOW / 2;
        let slice = |lo: u64, hi: u64| &r.bytes[(lo - r.addr) as usize..(hi - r.addr) as usize];
        let center = slice(
            addr.saturating_sub(half).max(r.addr),
            addr.saturating_add(half).min(end),
        );
        if entropy(center) <= ENTROPY_LIMIT {
            return false;
        }
        // Right-sided window [addr .. addr + ENTROPY_WINDOW], when enough bytes follow.
        if end - addr >= ENTROPY_SIDE_MIN
            && entropy(slice(addr, addr.saturating_add(ENTROPY_WINDOW).min(end))) <= ENTROPY_LIMIT
        {
            return false;
        }
        // Left-sided window [addr + 2 - ENTROPY_WINDOW .. addr + 2], when enough bytes precede.
        let after = addr.saturating_add(2).min(end);
        if after - r.addr >= ENTROPY_SIDE_MIN
            && entropy(slice(
                after.saturating_sub(ENTROPY_WINDOW).max(r.addr),
                after,
            )) <= ENTROPY_LIMIT
        {
            return false;
        }
        true
    }

    /// The bytes before the pair at `addr` and those after it, up to
    /// [`CONTEXT`] on each side.
    fn around(&self, addr: u64) -> (&'a [u8], &'a [u8]) {
        self.ranges
            .iter()
            .find(|r| addr >= r.addr && addr - r.addr < r.bytes.len() as u64)
            .map(|r| {
                let (before, rest) = r.bytes.split_at((addr - r.addr) as usize);
                let after = rest.get(2..).unwrap_or(&[]);
                (
                    &before[before.len().saturating_sub(CONTEXT)..],
                    &after[..after.len().min(CONTEXT)],
                )
            })
            .unwrap_or((&[], &[]))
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
/// invalid encodings end a path. Also those of the byte pairs `cands`
/// (ascending) that begin inside an instruction of these paths.
fn descend(
    code: &Text<'_>,
    roots: impl IntoIterator<Item = u64>,
    cands: &[u64],
) -> (BTreeSet<u64>, BTreeSet<u64>) {
    let mut found = BTreeSet::new();
    let mut inside = BTreeSet::new();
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
            let next = cands.partition_point(|&c| c <= ip);
            inside.extend(cands[next..].iter().take_while(|&&c| c < i.next_ip()));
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
    (found, inside)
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
    // rest by recursive descent and, where no path from the roots leads, by
    // their neighbours. Go's runtime makes a quarter of its calls in
    // functions that only a pointer leads to.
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
        let (reached, inside) = descend(
            &code,
            roots.iter().copied().chain(funcs.iter().map(|f| f.0)),
            &open,
        );
        // What follows a pair says nothing when the pair is part of an
        // instruction: a call to a function that makes the system call, whose
        // distance is 0x050f...., has the same comparison after it.
        sites.extend(open.iter().filter(|c| {
            let (before, after) = code.around(**c);
            reached.contains(c)
                || number_reaches(before)
                || (!inside.contains(c) && is_call_end(after))
        }));
    }
    let mut out = Scan::default();
    for s in sites {
        if code.is_high_entropy(s) {
            out.high_entropy.push(s);
        } else {
            out.sites.push(s);
        }
    }
    out
}

/// Trapped sites of every loaded object.
static SITES: RwLock<Sites> = RwLock::new(Sites::new());

/// Trapped sites in memory of no object. The app may write other code
/// there at any time, so each is checked again when it is reached
/// ([`is_runtime_site`]).
static RUNTIME_SITES: RwLock<Sites> = RwLock::new(Sites::new());

/// Trapped sites by address, each with the bytes around it as they were
/// when it was trapped ([`context`]): an app that copied its code may have
/// written other bytes over the site before the copy runs.
type Sites = BTreeMap<u64, (Vec<u8>, usize)>;

/// `sites` with the bytes that are around them now.
fn with_contexts(sites: &[u64]) -> Sites {
    sites
        .iter()
        .map(|&s| (s, context(s).unwrap_or_default()))
        .collect()
}

/// Bytes looked at on each side of a pair in memory of no object, and
/// compared between a copied `ud2` and the site it was copied from.
const CONTEXT: usize = 16;

/// The most bytes of one `mprotect` that are looked at.
const RUNTIME_LIMIT: u64 = 64 << 20;

/// Above every system call number of x86_64 Linux.
const NUMBERS: u32 = 600;

/// Whether the bytes around a pair `0f 05` (or the `ud2` that replaced it)
/// say that it is a system call: the instructions before it load the number
/// ([`number_reaches`]), or the comparison with Linux's error range follows
/// it, perhaps after the result was put elsewhere, or it is the end of an
/// unpacker. There is no entry point to decode generated code from, nor for
/// a function of an object that is called through a pointer only, so this
/// takes the place of the scan's decoding. The shortest forms ask for two
/// particular bytes besides the pair (`push imm8; pop rax`), the others for
/// three or more.
fn is_call_context(before: &[u8], after: &[u8]) -> bool {
    is_call_end(after) || number_reaches(before)
}

/// The part of [`is_call_context`] about the bytes after the pair.
fn is_call_end(after: &[u8]) -> bool {
    // cmp rax, -4095 (or -4096).
    let checks = |b: &[u8]| {
        b.starts_with(&[0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff])
            || b.starts_with(&[0x48, 0x3d, 0x00, 0xf0, 0xff, 0xff])
    };
    // pop rdi; pop rsi; ret: an unpacker jumps to the call at the end of
    // the code it unpacked, to unmap itself and return.
    if checks(after) || after.starts_with(&[0x5f, 0x5e, 0xc3]) {
        return true;
    }
    // A compiler that writes the call into a function may keep the result
    // first: mov r/m, rax (or eax).
    let i = Decoder::new(64, after, DecoderOptions::NONE).decode();
    let keeps = matches!(i.code(), Code::Mov_rm64_r64 | Code::Mov_rm32_r32)
        && i.op1_register().full_register() == Register::RAX;
    keeps && checks(&after[i.len()..])
}

/// Whether some instructions at the end of `before` load a system call
/// number into rax and leave it there: the load, then only moves into other
/// registers, up to the very end.
fn number_reaches(before: &[u8]) -> bool {
    (0..before.len()).any(|start| {
        let code = &before[start..];
        let mut d = Decoder::new(64, code, DecoderOptions::NONE);
        let first = d.decode();
        let number = match first.code() {
            // mov eax, imm32; mov rax, imm32.
            Code::Mov_r32_imm32 | Code::Mov_rm64_imm32
                if first.op0_register().full_register() == Register::RAX =>
            {
                first.immediate32()
            }
            // push imm8; pop rax. A negative number is above every call's.
            Code::Pushq_imm8 => {
                let pop = d.decode();
                if pop.code() != Code::Pop_r64 || pop.op0_register() != Register::RAX {
                    return false;
                }
                first.immediate8to64() as u32
            }
            // xor eax, eax: read, number 0.
            _ if first.mnemonic() == Mnemonic::Xor
                && first.op0_register() == first.op1_register()
                && matches!(first.op0_register(), Register::EAX | Register::RAX) =>
            {
                0
            }
            _ => return false,
        };
        while number < NUMBERS && d.position() < code.len() {
            let i = d.decode();
            let moves = matches!(
                i.mnemonic(),
                Mnemonic::Mov | Mnemonic::Movsxd | Mnemonic::Lea | Mnemonic::Xor
            );
            let to = i.op0_register().full_register();
            if !moves || to == Register::None || to == Register::RAX {
                return false;
            }
        }
        number < NUMBERS
    })
}

/// The pairs `0f 05` of `bytes` that [`is_call_context`] takes as system
/// calls, as offsets.
fn runtime_scan(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(2)
        .enumerate()
        .filter(|(i, w)| {
            *w == SYSCALL && {
                let after = &bytes[i + 2..bytes.len().min(i + 2 + CONTEXT)];
                is_call_context(&bytes[i.saturating_sub(CONTEXT)..*i], after)
            }
        })
        .map(|(i, _)| i)
        .collect()
}

/// Called after the app's `mprotect(addr, len, prot)` with `PROT_EXEC`
/// succeeded: traps the system calls of the code there. Packers unpack and
/// JIT compilers write code into anonymous memory, which no load-time scan
/// saw (reports #106 and #108).
pub fn code_became_executable(addr: u64, len: u64, prot: u32) {
    let start = page_down(addr);
    let Some(end) = addr.checked_add(len).and_then(|e| e.checked_add(PAGE - 1)) else {
        return;
    };
    let end = page_down(end).min(start.saturating_add(RUNTIME_LIMIT));
    const CHUNK: u64 = 1 << 20;
    let mut sites = BTreeSet::new();
    let mut a = start;
    while a < end {
        // Each piece starts a little before the last one's end, so that a
        // site on the border is seen with what surrounds it.
        let lo = a.saturating_sub(2 * CONTEXT as u64).max(start);
        let hi = (a + CHUNK).min(end);
        let mut look = |from: u64, to: u64| -> bool {
            let b = crate::debug::read_bytes(from, (to - from) as usize);
            if let Some(b) = &b {
                sites.extend(runtime_scan(b).into_iter().map(|i| from + i as u64));
            }
            b.is_some()
        };
        if !look(lo, hi) {
            // Some page of it was never touched (lx commits large mappings
            // on first use, ADR 0143): page by page.
            let mut p = a;
            while p < hi {
                let to = (p + PAGE).min(hi);
                let from = p.saturating_sub(2 * CONTEXT as u64).max(start);
                if !look(from, to) {
                    look(p, to);
                }
                p = to;
            }
        }
        a = hi;
    }
    if sites.is_empty() {
        return;
    }
    let sites: Vec<u64> = sites.into_iter().collect();
    // Known before the first can be reached. A site trapped earlier keeps
    // its bytes: a copy of it may run meanwhile.
    let mut new = BTreeSet::new();
    {
        let mut known = RUNTIME_SITES.write().unwrap_or_else(|e| e.into_inner());
        for &s in &sites {
            known.entry(s).or_insert_with(|| {
                new.insert(s);
                Default::default()
            });
        }
    }
    let done = replace(&sites, |_| prot);
    let trapped = with_contexts(&done);
    {
        let mut known = RUNTIME_SITES.write().unwrap_or_else(|e| e.into_inner());
        for s in new.iter().filter(|s| !trapped.contains_key(s)) {
            known.remove(s);
        }
        known.extend(trapped);
    }
    crate::debug::report(format_args!(
        "{} raw system call instructions trapped in code the app made executable at \
         {start:#x}+{:#x} (ADR 0213)",
        done.len(),
        end - start
    ));
}

/// The bytes around the instruction at `pc` and where it is in them; on a
/// side whose memory cannot be read, only those of the instruction's page.
pub(crate) fn context(pc: u64) -> Option<(Vec<u8>, usize)> {
    let far = CONTEXT as u64;
    // The instruction's two bytes may lie on two pages.
    let page_end = page_down(pc.checked_add(1)?).checked_add(PAGE)?;
    let end = pc.checked_add(2 + far)?;
    [
        pc.saturating_sub(far),
        page_down(pc).max(pc.saturating_sub(far)),
    ]
    .into_iter()
    .flat_map(|from| [(from, end), (from, end.min(page_end))])
    .find_map(|(from, to)| {
        let w = crate::debug::read_bytes(from, (to - from) as usize)?;
        Some((w, (pc - from) as usize))
    })
}

/// Whether the `ud2` at `pc`, in memory of no object, is a system call: one
/// [`code_became_executable`] replaced that is still there, or a copy of a
/// trapped site. Any other `ud2` is the app's own and stays an illegal
/// instruction.
fn is_runtime_site(pc: u64) -> bool {
    let Some((w, at)) = context(pc) else {
        return false;
    };
    if w[at..at + 2] != UD2 {
        return false;
    }
    let known = RUNTIME_SITES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&pc);
    // Once the app has written other code over a site, its bytes no longer
    // say that it is a call; the record alone, or the site as a copy of
    // itself, decides nothing.
    if is_call_context(&w[..at], &w[at + 2..]) {
        known || copied_site(&w, at).is_some()
    } else {
        copy_of(&SITES, &w, at).is_some()
    }
}

fn is_site(pc: u64) -> bool {
    SITES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&pc)
}

/// Replaces each site (a `syscall`) with `ud2` and records it. `prot`:
/// the protection each page gets back. Pages whose change fails are left
/// as they were; returns the sites trapped.
pub fn trap_sites(sites: &[u64], prot: impl Fn(u64) -> u32) -> Vec<u64> {
    let done = replace(sites, prot);
    let trapped = with_contexts(&done);
    SITES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .extend(trapped);
    done
}

/// [`trap_sites`] without the record.
fn replace(sites: &[u64], prot: impl Fn(u64) -> u32) -> Vec<u64> {
    let edits: Vec<_> = sites.iter().map(|&s| Edit::call(s, UD2.to_vec())).collect();
    rewrite(&edits, prot)
}

/// A change of code.
struct Edit {
    at: u64,
    /// What stands there, at least its start.
    old: Vec<u8>,
    new: Vec<u8>,
}

impl Edit {
    /// Of the `syscall` at `at` and what follows it.
    fn call(at: u64, new: Vec<u8>) -> Self {
        let old = SYSCALL.to_vec();
        Self { at, old, new }
    }
}

/// Makes each edit where the old bytes still are; the edits are ascending
/// and shorter than a page. Returns the addresses written.
fn rewrite(edits: &[Edit], prot: impl Fn(u64) -> u32) -> Vec<u64> {
    let mut done = vec![];
    let mut i = 0;
    while i < edits.len() {
        let page = page_down(edits[i].at);
        let mut j = i;
        while j < edits.len() && page_down(edits[j].at) == page {
            j += 1;
        }
        // An edit may end on the next page.
        let last = &edits[j - 1];
        let len = if page_down(last.at + last.new.len() as u64 - 1) != page {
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
            for e in &edits[i..j] {
                let p = e.at as *mut u8;
                // SAFETY: the pages were just made writable; they are of an
                // object that no thread runs yet, or of memory the app is
                // making executable.
                unsafe {
                    if core::slice::from_raw_parts(p, e.old.len()) == e.old {
                        core::ptr::copy_nonoverlapping(e.new.as_ptr(), p, e.new.len());
                        done.push(e.at);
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
    done
}

/// Forgets the sites in `[start, end)` (the object is unloaded).
pub fn forget(start: u64, end: u64) {
    for sites in [&SITES, &RUNTIME_SITES] {
        let mut s = sites.write().unwrap_or_else(|e| e.into_inner());
        let gone: Vec<u64> = s.range(start..end).map(|(&a, _)| a).collect();
        for g in gone {
            s.remove(&g);
        }
    }
    direct::forget(start);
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
    let prot = |page| o.image.page_prot(&o.headers, page);
    let mut sites = found.sites;
    let all = sites.len();
    let jumps = if direct::made_with_go(o) {
        // The runtime's stacks lie in memory it maps from now on.
        andruna_lx::mem::commit_new_mappings_at_once();
        redirect_goroutine(o, &ranges, prot);
        let library = (o.image.base, o.image.base + o.image.size);
        direct::install(&direct::plan(&ranges, &sites), library, prot)
    } else {
        vec![]
    };
    sites.retain(|s| jumps.binary_search(s).is_err());
    let trapped = trap_sites(&sites, prot);
    crate::debug::report(format_args!(
        "{}: {} raw system call instructions trapped, {} made jumps, {} left in \
         encrypted-looking code, {} not changed ({} ms, ADR 0213)",
        o.name,
        trapped.len(),
        jumps.len(),
        found.high_entropy.len(),
        all - trapped.len() - jumps.len(),
        t0.elapsed().as_millis()
    ));
}

/// [`goroutine`] for a library made with Go; reports the result.
fn redirect_goroutine(o: &Object, ranges: &[Range<'_>], prot: impl Fn(u64) -> u32) {
    let word = |at: u64| {
        let b = o.bytes(at.checked_sub(o.addr(0))?, 8).ok()?;
        Some(u64::from_le_bytes(b.try_into().ok()?))
    };
    let uses = goroutine::find(ranges, word);
    let done = uses
        .as_ref()
        .is_some_and(|u| goroutine::redirect(ranges, u, prot));
    crate::debug::report(format_args!(
        "{}: the goroutine pointer is {} (ADR 0213)",
        o.name,
        match uses {
            Some(u) if done => format!(
                "in the TEB, {} loads and {} accesses changed",
                u.loads.len(),
                u.accesses.len()
            ),
            _ => "where the library has it".into(),
        }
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
/// copy: `window[at..at + 2]` is a `ud2`, and the bytes around it are those
/// of a recorded site ([`is_copy`]). Code that an app copied from its own
/// library after the loader trapped a `syscall` there, and now runs at an
/// address no site is recorded at.
pub fn copied_site(window: &[u8], at: usize) -> Option<u64> {
    copy_of(&SITES, window, at).or_else(|| copy_of(&RUNTIME_SITES, window, at))
}

/// The fewest bytes around a copied `ud2` that must be the site's.
const COPIED: usize = 16;

/// Whether `copy`, with a `ud2` at `at`, holds the code of `site`, with its
/// own at `site_at`: the same bytes on each side, up to where the copy ends.
/// An app copies the piece it needs, which may start or end right by the
/// instruction; beyond it is memory that nothing was written to. Zeros at
/// the ends of what is the same do not count: they may be that memory.
fn is_copy(copy: &[u8], at: usize, site: &[u8], site_at: usize) -> bool {
    if copy.get(at..at + 2) != Some(&UD2[..]) || site.get(site_at..site_at + 2) != Some(&UD2[..]) {
        return false;
    }
    // The bytes that are the same from the instruction on, up to the last
    // one that is not zero, and whether the
    // copy has nothing where they end.
    fn side<'a>(
        copy: impl Iterator<Item = &'a u8>,
        site: impl Iterator<Item = &'a u8>,
    ) -> (usize, bool) {
        let mut pairs = copy.zip(site).peekable();
        let (mut seen, mut same) = (0, 0);
        while let Some((&a, _)) = pairs.next_if(|(a, b)| a == b) {
            seen += 1;
            if a != 0 {
                same = seen;
            }
        }
        (same, pairs.all(|(&a, _)| a == 0))
    }
    let (before, starts) = side(copy[..at].iter().rev(), site[..site_at].iter().rev());
    let (after, ends) = side(copy[at + 2..].iter(), site[site_at + 2..].iter());
    before + after >= COPIED && starts && ends
}

/// The site of `sites` that `window` copies.
fn copy_of(sites: &RwLock<Sites>, window: &[u8], at: usize) -> Option<u64> {
    let s = sites.read().unwrap_or_else(|e| e.into_inner());
    s.iter()
        .find(|(_, (site, site_at))| is_copy(window, at, site, *site_at))
        .map(|(&a, _)| a)
}

/// Called by the vectored handler for an illegal instruction: at a trapped
/// site, makes the thread continue in [`trap_entry`] with the address after
/// the site on its stack, below the red zone. Returns false elsewhere.
pub fn enter(ctx: &mut windows::Win32::System::Diagnostics::Debug::CONTEXT) -> bool {
    if !is_site(ctx.Rip) && !is_runtime_site(ctx.Rip) {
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
        assert_eq!(scan_one(&b, &[], &[]), Scan::default());
    }

    #[test]
    fn a_call_only_a_pointer_leads_to_is_a_site() {
        // Go's runtime.usleep and runtime.Syscall6, which the library calls
        // through pointers and has no `.eh_frame` for: ret; the functions.
        // mov eax, 35; syscall; add rsp, 16; pop rbp; ret
        let mut b = vec![0xc3, 0xb8, 0x23, 0, 0, 0, 0x0f, 0x05];
        b.extend_from_slice(&[0x48, 0x83, 0xc4, 0x10, 0x5d, 0xc3]);
        // mov rdi, rbx; syscall; cmp rax, -4095
        b.extend_from_slice(&[0x48, 0x89, 0xdf, 0x0f, 0x05]);
        b.extend_from_slice(&[0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff, 0xc3]);
        assert_eq!(scan_one(&b, &[0x1000], &[]).sites, vec![0x1006, 0x1011]);
        // A described function decides about its own bytes: the pair is the
        // immediate of mov eax, imm32 behind what looks like a number.
        let b = [0xb8, 0xb8, 0x0f, 0x05, 0, 0xc3];
        let within = [0xb9, 0xb8, 0x23, 0, 0, 0x90, 0xc3];
        assert_eq!(scan_one(&b, &[], &[(0x1000, 0x1006)]), Scan::default());
        assert_eq!(scan_one(&within, &[], &[(0x1000, 0x1007)]), Scan::default());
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
        // sweep fails, and with no root the pair stays, as nothing around
        // it says that it is a call.
        let b = [0x06, 0x89, 0xf8, 0x0f, 0x05, 0xc3];
        assert_eq!(scan_one(&b, &[], &[(0x1000, 0x1006)]), Scan::default());
        // A root that reaches it still finds it.
        assert_eq!(
            scan_one(&b, &[0x1001], &[(0x1000, 0x1006)]).sites,
            vec![0x1003]
        );
        // So does the number loaded before it.
        let mut b = vec![0x06];
        b.extend_from_slice(&GETPID);
        assert_eq!(scan_one(&b, &[], &[(0x1000, 0x1009)]).sites, vec![0x1006]);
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

    fn random_bytes(len: usize, mut x: u64) -> Vec<u8> {
        let mut b = Vec::with_capacity(len);
        for _ in 0..len {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            b.push(x as u8);
        }
        b
    }

    /// Valid x86_64 instructions with moderate code-like entropy (about 4.5
    /// bits per byte) for tests of code sitting next to encrypted bytes.
    fn filler_code(len: usize) -> Vec<u8> {
        // mov ecx, 0x12345678; add edx, 0x23456789; sub esi, 0x3456789a;
        // xor edi, 0x456789ab; push rbx (24 bytes, all valid).
        const PATTERN: [u8; 24] = [
            0xb9, 0x78, 0x56, 0x34, 0x12, // mov ecx, 0x12345678
            0x81, 0xc2, 0x89, 0x67, 0x45, 0x23, // add edx, 0x23456789
            0x81, 0xee, 0x9a, 0x78, 0x56, 0x34, // sub esi, 0x3456789a
            0x81, 0xf7, 0xab, 0x89, 0x67, 0x45, // xor edi, 0x456789ab
            0x53, // push rbx
        ];
        let mut out = Vec::with_capacity(len);
        while out.len() + PATTERN.len() <= len {
            out.extend_from_slice(&PATTERN);
        }
        out.resize(len, 0x90);
        out
    }

    #[test]
    fn a_short_unpacker_stub_sharing_a_page_with_encrypted_bytes_is_trapped() {
        // 3300 bytes of encrypted-looking data followed by a 796-byte unpacker
        // stub on the same 4 KiB page (as in packed libraries like
        // libijm-emulator.so).
        let stub_off = 3300usize;
        let mut b = random_bytes(stub_off, 0x9e37_79b9_7f4a_7c15);
        b.extend_from_slice(&filler_code(24));
        let first_call_off = b.len();
        // mov eax, 39; syscall (no ret, so descent continues to the second call).
        b.extend_from_slice(&GETPID[..7]);
        let pad = 4096 - b.len() - GETPID.len();
        b.extend_from_slice(&filler_code(pad));
        let second_call_off = b.len();
        b.extend_from_slice(&GETPID);
        assert_eq!(b.len(), 4096);
        // The whole 4 KiB page exceeds ENTROPY_LIMIT, as before the fix.
        assert!(entropy(&b) > ENTROPY_LIMIT);
        let s = scan_one(&b, &[0x1000 + stub_off as u64], &[]);
        assert!(s.high_entropy.is_empty(), "{s:?}");
        assert_eq!(
            s.sites,
            vec![
                0x1000 + first_call_off as u64 + 5,
                0x1000 + second_call_off as u64 + 5,
            ]
        );
    }

    #[test]
    fn a_syscall_right_before_encrypted_bytes_is_trapped() {
        // 600 bytes of code ending with GETPID, followed by 4 KiB of
        // high-entropy bytes: the left-sided window stays in code.
        let mut b = filler_code(600 - GETPID.len());
        let call_off = b.len();
        b.extend_from_slice(&GETPID);
        b.extend_from_slice(&random_bytes(4096, 0xd1b5_4a32_d192_ed03));
        let s = scan_one(&b, &[0x1000], &[]);
        assert!(s.high_entropy.is_empty(), "{s:?}");
        assert_eq!(s.sites, vec![0x1000 + call_off as u64 + 5]);
    }

    #[test]
    fn a_syscall_buried_in_encrypted_bytes_is_left() {
        let mut b = random_bytes(2048, 0x9e37_79b9_7f4a_7c15);
        let call_off = b.len();
        b.extend_from_slice(&GETPID);
        b.extend_from_slice(&random_bytes(2048, 0x2545_f491_4f6c_dd1d));
        let s = scan_one(&b, &[0x1000 + call_off as u64], &[]);
        assert!(s.sites.is_empty(), "{s:?}");
        assert_eq!(s.high_entropy, vec![0x1000 + call_off as u64 + 5]);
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

    #[test]
    fn a_pair_in_generated_code_needs_a_call_around_it() {
        // mov eax, 39; syscall / push 9; pop rax; syscall (report #106) /
        // mov eax, 9; mov r10, rcx; syscall.
        assert_eq!(runtime_scan(&[0xb8, 39, 0, 0, 0, 0x0f, 0x05]), vec![5]);
        assert_eq!(runtime_scan(&[0x6a, 9, 0x58, 0x0f, 0x05]), vec![3]);
        assert_eq!(
            runtime_scan(&[0xb8, 9, 0, 0, 0, 0x49, 0x89, 0xca, 0x0f, 0x05]),
            vec![8]
        );
        // syscall; cmp rax, -4095, whatever loaded the number.
        assert_eq!(
            runtime_scan(&[0x90, 0x0f, 0x05, 0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff]),
            vec![1]
        );
        // No number, a number no call has, a bare pair, nothing.
        assert!(runtime_scan(&[0xb8, 0, 0, 1, 0, 0x0f, 0x05]).is_empty());
        assert!(runtime_scan(&[0x6a, 0x90, 0x58, 0x0f, 0x05]).is_empty());
        assert!(runtime_scan(&[0x90, 0x90, 0x0f, 0x05, 0xc3]).is_empty());
        assert!(runtime_scan(&[]).is_empty());
        assert!(runtime_scan(&[0x0f]).is_empty());
    }

    /// The forms in the code that report #108's app unpacks, as a compiler
    /// writes calls into the middle of a function.
    #[test]
    fn a_call_a_compiler_wrote_inline_is_a_call() {
        let calls: [(&[u8], &[u8]); 10] = [
            // mov eax, 257; mov rdi, -100; mov rsi, r13; xor edx, edx;
            // mov r10, rbx; syscall; mov rbx, rax; cmp rax, -4095.
            (
                &[
                    0xb8, 1, 1, 0, 0, 0x48, 0xc7, 0xc7, 0x9c, 0xff, 0xff, 0xff, 0x4c, 0x89, 0xee,
                    0x31, 0xd2, 0x49, 0x89, 0xda,
                ],
                &[0x48, 0x89, 0xc3, 0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff],
            ),
            // mov rdi, r12; xor eax, eax; syscall; mov r13, rax; cmp.
            (
                &[0x4c, 0x89, 0xe7, 0x31, 0xc0],
                &[0x49, 0x89, 0xc5, 0x48, 0x3d, 0x00, 0xf0, 0xff, 0xff],
            ),
            // syscall; mov ebx, eax; cmp.
            (&[0x90], &[0x89, 0xc3, 0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff]),
            // syscall; mov [rsp + 32], rax; cmp.
            (
                &[0x90],
                &[
                    0x48, 0x89, 0x44, 0x24, 0x20, 0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff,
                ],
            ),
            // mov eax, 62; mov esi, 9; syscall; jmp.
            (&[0xb8, 62, 0, 0, 0, 0xbe, 9, 0, 0, 0], &[0xeb, 0x75]),
            // mov eax, 62; mov rdi, r14; syscall; jmp.
            (
                &[0xb8, 62, 0, 0, 0, 0x4c, 0x89, 0xf7],
                &[0xe9, 0xf8, 0, 0, 0],
            ),
            // mov rax, 56; mov r8, rbx; mov r10, rbx; syscall; test rax, rax.
            (
                &[
                    0x48, 0xc7, 0xc0, 56, 0, 0, 0, 0x49, 0x89, 0xd8, 0x49, 0x89, 0xda,
                ],
                &[0x48, 0x85, 0xc0],
            ),
            // push 11; pop rax; lea rdi, [rbp + 8]; syscall.
            (&[0x6a, 11, 0x58, 0x48, 0x8d, 0x7d, 8], &[0xc3]),
            // The end of an unpacker, jumped to with the number of munmap:
            // jmp; syscall; pop rdi; pop rsi; ret.
            (&[0xe9, 0x20, 0xf4, 0xff, 0xff], &[0x5f, 0x5e, 0xc3]),
            // xor eax, eax; syscall; mov [rsp + 32], eax; ret: read, whose
            // number is 0.
            (&[0x31, 0xc0], &[0x89, 0x44, 0x24, 0x20, 0xc3]),
        ];
        for (before, after) in calls {
            let code = [before, &SYSCALL, after].concat();
            assert_eq!(runtime_scan(&code), vec![before.len()], "{code:x?}");
        }
        let others: [(&[u8], &[u8]); 7] = [
            // The pair is part of an instruction: movzx eax, byte ptr
            // [rdi + rcx + 5] in a table lookup; mov edi, imm32.
            (
                &[0x0f, 0xb6, 0x04, 0x02, 0x88, 0x44],
                &[0x0f, 0xb6, 0x04, 0x02],
            ),
            (&[0xb8, 1, 0, 0, 0, 0xbf, 0x11], &[0x00, 0xb8, 1, 0, 0, 0]),
            // rax is overwritten in between: mov eax, 9; mov rax, rcx.
            (&[0xb8, 9, 0, 0, 0, 0x48, 0x89, 0xc8], &[0x90]),
            // A branch in between.
            (&[0xb8, 9, 0, 0, 0, 0xeb, 0x00], &[0x90]),
            // Zeros after a number, as in a table.
            (&[0xb8, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[0, 0]),
            // Another register is kept, or compared with another number.
            (
                &[0x90],
                &[0x48, 0x89, 0xcb, 0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff],
            ),
            (&[0x90], &[0x48, 0x89, 0xc3, 0x48, 0x3d, 0x01, 0x10, 0, 0]),
        ];
        for (before, after) in others {
            let code = [before, &SYSCALL, after].concat();
            assert!(runtime_scan(&code).is_empty(), "{code:x?}");
        }
    }

    /// Code an app writes and makes executable: its system calls reach lx,
    /// more than one and on both sides of a page border, and a `ud2` of the
    /// app's own in the same memory is not taken for one.
    #[test]
    fn generated_code_is_trapped_when_it_becomes_executable() {
        use andruna_lx::linux::mman::{MAP_ANONYMOUS, MAP_PRIVATE};
        const MPROTECT: i64 = 10;
        crate::debug::install_handler();
        let len = 2 * PAGE;
        let m = andruna_lx::mem::mmap(
            0,
            len as usize,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
        .unwrap() as u64;
        // mov eax, 39; syscall; ret
        let getpid = [0xb8u8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3];
        // The pair of the second one lies across the border.
        let at = [m, m + PAGE - 6, m + PAGE + 64];
        let own_ud2 = m + 128;
        // SAFETY: inside the writable mapping.
        unsafe {
            for a in at {
                (a as *mut [u8; 8]).write_unaligned(getpid);
            }
            (own_ud2 as *mut [u8; 2]).write_unaligned(UD2);
        }
        let exec = (PROT_READ | PROT_EXEC) as i64;
        // SAFETY: the mapping is this test's.
        let r =
            unsafe { crate::syscall::dispatch(MPROTECT, [m as i64, len as i64, exec, 0, 0, 0]) };
        assert_eq!(r, 0);
        // SAFETY: getpid has no arguments.
        let pid = unsafe { crate::syscall::dispatch(39, [0; 6]) };
        for a in at {
            // SAFETY: the code written above.
            let f: extern "sysv64" fn() -> i64 = unsafe { core::mem::transmute(a as usize) };
            assert_eq!(f(), pid, "at {a:#x}");
        }
        assert!(!is_runtime_site(own_ud2));

        // Other code in the same place: its ud2 is its own.
        let site = m + 5;
        assert!(is_runtime_site(site));
        andruna_lx::mem::mprotect(m as usize, PAGE as usize, PROT_READ | PROT_WRITE).unwrap();
        // SAFETY: writable again.
        unsafe { (m as *mut [u8; 5]).write([0x90; 5]) };
        assert!(!is_runtime_site(site));
        andruna_lx::mem::munmap(m as usize, len as usize).unwrap();
        assert!(!is_runtime_site(site));
    }

    /// A call whose distance holds the pair, followed by the comparison that
    /// follows a system call too: its bytes stay. The same bytes that no path
    /// reaches are a call by what follows them.
    #[test]
    fn a_pair_inside_an_instruction_of_a_path_is_left() {
        // call +0x050f2010; mov rbx, rax; cmp rax, -4095; ret.
        let code = [
            0xe8, 0x10, 0x20, 0x0f, 0x05, 0x48, 0x89, 0xc3, 0x48, 0x3d, 0x01, 0xf0, 0xff, 0xff,
            0xc3,
        ];
        let r = [Range {
            addr: 0x1000,
            bytes: &code,
        }];
        assert!(scan(&r, &[0x1000], &[]).sites.is_empty());
        // syscall; mov rbx, rax; cmp rax, -4095, after a ret.
        let code = [&[0xc3, 0x90, 0x90][..], &code[3..]].concat();
        let r = [Range {
            addr: 0x1000,
            bytes: &code,
        }];
        assert_eq!(scan(&r, &[0x1000], &[]).sites, vec![0x1003]);
    }

    /// What surrounds a site reaches as far behind the pair as the scan
    /// looked, so that whatever it found is found again.
    #[test]
    fn a_site_is_seen_with_all_that_the_scan_saw() {
        let b = [0x90u8; 64];
        let pc = b.as_ptr() as u64 + 24;
        let (w, at) = context(pc).unwrap();
        assert!(at + 2 + CONTEXT == w.len() || page_down(pc) != page_down(pc + 1 + CONTEXT as u64));
    }

    /// The unpacking code of report #108's app: it copies itself up to the
    /// `ret` eight bytes after the call.
    #[test]
    fn a_copy_may_end_right_after_the_call() {
        let before = [
            0x48, 0x85, 0xc9, 0x74, 0x02, 0xff, 0xd0, 0x59, 0x5f, 0x5e, 0x6a, 0x05, 0x5a, 0x6a,
            0x0a, 0x58,
        ];
        let end = [0x5f, 0x5e, 0x6a, 0x0b, 0x58, 0x5d, 0x5a, 0xc3];
        let site = [&before[..], &UD2, &end, &[0x41, 0x57, 0x41, 0x56, 1, 2]].concat();
        let copy = [&before[..], &UD2, &end, &[0; 6]].concat();
        assert!(is_copy(&site, 16, &site, 16));
        assert!(is_copy(&copy, 16, &site, 16));
        // Other code follows: not this site.
        let mut other = copy.clone();
        other[31] = 0x90;
        assert!(!is_copy(&other, 16, &site, 16));
        // A byte before the call differs, and what is before it is no
        // empty memory.
        let mut other = copy.clone();
        other[15] = 0x59;
        assert!(!is_copy(&other, 16, &site, 16));
        // Too little of the site's code.
        let mut other = copy;
        other[..12].fill(0);
        assert!(!is_copy(&other, 16, &site, 16));
        // Nothing is known around the site.
        assert!(!is_copy(&site, 16, &[], 0));
        // The site at a page's start: what is before it is not known.
        assert!(is_copy(&site, 16, &site[14..], 2));
        // No site.
        assert!(!is_copy(&site, 16, &[0x90; 32], 16));
        // The app's own ud2 in empty memory, and a site that is the last code
        // before empty memory: zeros are no code they share.
        let last = [&before[..9], &[0xb8, 231, 0, 0, 0], &UD2, &[0; 16]].concat();
        let own = [&[0; 16][..], &UD2, &[0; 16]].concat();
        assert!(!is_copy(&own, 16, &last, 14));
    }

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
            // Something follows the code, as in a library.
            core::ptr::write_bytes(m as *mut u8, 0xcc, 256);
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
        // code), up to its last instruction: the copy's ud2 is recognized
        // as the site's.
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
        unsafe { core::ptr::copy_nonoverlapping(m as *const u8, copy as *mut u8, raw6_len) };
        let site = found.sites[0];
        let (window, at) = context(copy + (site - m)).unwrap();
        assert_eq!(copied_site(&window, at), Some(site));
        // Not a ud2 at `at`: no site.
        assert_eq!(copied_site(&window, at + 1), None);
        // And it works there, as the instruction it replaced would.
        andruna_lx::mem::mprotect(copy as usize, PAGE as usize, PROT_READ | PROT_EXEC).unwrap();
        // SAFETY: the copy holds `raw6_code` too.
        let copied: Raw6 = unsafe { core::mem::transmute(copy as usize) };
        // SAFETY: getpid has no arguments.
        assert_eq!(unsafe { copied(39, 0, 0, 0, 0, 0) }, pid, "copied getpid");
        // Also when the app wrote over the original meanwhile, as a packer
        // that unpacks a library into its own place does.
        let original = bytes[..256].to_vec();
        let write = |b: &[u8]| {
            andruna_lx::mem::mprotect(m as usize, PAGE as usize, PROT_READ | PROT_WRITE).unwrap();
            // SAFETY: the page is writable, and nothing runs in it now.
            unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), m as *mut u8, b.len()) };
            andruna_lx::mem::mprotect(m as usize, PAGE as usize, PROT_READ | PROT_EXEC).unwrap();
        };
        write(&[0x90; 256]);
        // SAFETY: getpid has no arguments.
        let from_copy = unsafe { copied(39, 0, 0, 0, 0, 0) };
        write(&original);
        assert_eq!(from_copy, pid, "copied getpid, the original overwritten");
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
