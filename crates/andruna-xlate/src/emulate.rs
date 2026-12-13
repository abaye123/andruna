//! Instructions the JIT has no implementation of, emulated one at a time
//! (dynarmic's `InterpreterFallback`, ADR 0216):
//!
//! - The ARMv8.1 LSE atomics: CAS, CASP, the LD<op> family (LDADD, LDCLR,
//!   LDEOR, LDSET, LDSMAX, LDSMIN, LDUMAX, LDUMIN, and their ST<op>
//!   aliases) and SWP, in every size and ordering variant, as
//!   compare-and-swap loops on the host (sequentially consistent, so every
//!   acquire and release variant holds). `AT_HWCAP` does not report them
//!   (`HWCAP_ATOMICS`): each costs a stop of the JIT, so code that asks
//!   keeps its LDXR/STXR path; code that uses them without asking runs.
//!   A misaligned access is an alignment fault (SIGBUS), as without LSE2.
//! - LDAPR (RCpc load-acquire), the same way (`HWCAP_LRCPC` not reported).
//! - `mrs` of the ID registers Linux lets EL0 read (`HWCAP_CPUID`, which
//!   Linux always reports): MIDR_EL1, MPIDR_EL1, REVIDR_EL1 and the
//!   ID_AA64* registers, with values that describe exactly the features
//!   `AT_HWCAP` reports; and of CNTVCT_EL0 (the virtual counter, the same
//!   clock as CNTPCT_EL0 and CNTFRQ_EL0).
//!
//! Anything else stays undefined: SIGILL, as on Linux.

use crate::asm;
use crate::cpu::Cpu;

/// What became of an instruction.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Emulated; the registers and the PC are set.
    Done,
    /// Not an instruction the translator emulates: SIGILL.
    Undefined,
    /// A data abort at the address: SIGSEGV.
    Fault { addr: u64, write: bool },
    /// A misaligned atomic access: SIGBUS.
    Misaligned { addr: u64 },
}

/// The registers an emulated instruction reads and writes. `reg(31)` is
/// SP (as a base register); data registers 31 are XZR, handled here.
pub trait Regs {
    fn reg(&self, i: u32) -> u64;
    fn set_reg(&mut self, i: u32, v: u64);
}

impl Regs for Cpu {
    fn reg(&self, i: u32) -> u64 {
        Cpu::reg(self, i)
    }
    fn set_reg(&mut self, i: u32, v: u64) {
        Cpu::set_reg(self, i, v)
    }
}

fn x(r: &impl Regs, i: u32) -> u64 {
    if i == 31 { 0 } else { r.reg(i) }
}

fn set_x(r: &mut impl Regs, i: u32, v: u64) {
    if i != 31 {
        r.set_reg(i, v);
    }
}

fn mask(bytes: usize) -> u64 {
    if bytes >= 8 {
        u64::MAX
    } else {
        (1u64 << (8 * bytes)) - 1
    }
}

/// Emulates `insn`; on [`Outcome::Done`] the caller moves the PC past it.
pub fn instruction(r: &mut impl Regs, insn: u32, counter: impl Fn() -> u64) -> Outcome {
    if insn & 0x3fa0_7c00 == 0x08a0_7c00 {
        return cas(r, insn);
    }
    if insn & 0xbfa0_7c00 == 0x0820_7c00 {
        return casp(r, insn);
    }
    if insn & 0x3f20_0c00 == 0x3820_0000 {
        return atomic_op(r, insn);
    }
    if insn & 0xfff0_0000 == 0xd530_0000 {
        return mrs(r, insn, counter);
    }
    Outcome::Undefined
}

// ---- memory ----------------------------------------------------------------

fn load(addr: u64, bytes: usize) -> Result<u64, Outcome> {
    let mut b = [0u8; 8];
    if asm::load(addr, &mut b[..bytes]) {
        Ok(u64::from_le_bytes(b))
    } else {
        Err(Outcome::Fault { addr, write: false })
    }
}

/// Atomically replaces the value at `addr` with `f(old)`; returns `old`.
fn update(addr: u64, bytes: usize, f: impl Fn(u64) -> u64) -> Result<u64, Outcome> {
    if !addr.is_multiple_of(bytes as u64) {
        return Err(Outcome::Misaligned { addr });
    }
    loop {
        let old = load(addr, bytes)?;
        let new = f(old) & mask(bytes);
        let (o, n) = (old.to_le_bytes(), new.to_le_bytes());
        match asm::cmpxchg(addr, &o[..bytes], &n[..bytes]) {
            1 => return Ok(old),
            0 => continue,
            _ => return Err(Outcome::Fault { addr, write: true }),
        }
    }
}

// ---- LSE -------------------------------------------------------------------

/// CAS, CASA, CASL, CASAL in B, H, W and X sizes:
/// `size 001000 1 L 1 Rs o0 11111 Rn Rt`.
fn cas(r: &mut impl Regs, insn: u32) -> Outcome {
    let bytes = 1usize << (insn >> 30);
    let (rs, rn, rt) = ((insn >> 16) & 31, (insn >> 5) & 31, insn & 31);
    let addr = r.reg(rn);
    let cmp = x(r, rs) & mask(bytes);
    let new = x(r, rt) & mask(bytes);
    if !addr.is_multiple_of(bytes as u64) {
        return Outcome::Misaligned { addr };
    }
    let old = loop {
        let cur = match load(addr, bytes) {
            Ok(v) => v,
            Err(o) => return o,
        };
        if cur != cmp {
            // An aligned load of up to 8 bytes is single-copy atomic.
            break cur;
        }
        let (c, n) = (cur.to_le_bytes(), new.to_le_bytes());
        match asm::cmpxchg(addr, &c[..bytes], &n[..bytes]) {
            1 => break cur,
            0 => continue,
            _ => return Outcome::Fault { addr, write: true },
        }
    };
    set_x(r, rs, old);
    Outcome::Done
}

/// CASP, CASPA, CASPL, CASPAL (pairs of W or X registers):
/// `0 sz 001000 0 L 1 Rs o0 11111 Rn Rt`, Rs and Rt even.
fn casp(r: &mut impl Regs, insn: u32) -> Outcome {
    let wide = insn & (1 << 30) != 0;
    let (rs, rn, rt) = ((insn >> 16) & 31, (insn >> 5) & 31, insn & 31);
    if rs & 1 != 0 || rt & 1 != 0 {
        return Outcome::Undefined;
    }
    let addr = r.reg(rn);
    let size = if wide { 16 } else { 8 };
    if !addr.is_multiple_of(size) {
        return Outcome::Misaligned { addr };
    }
    let pair = |lo: u64, hi: u64| -> [u8; 16] {
        let mut b = [0u8; 16];
        if wide {
            b[..8].copy_from_slice(&lo.to_le_bytes());
            b[8..].copy_from_slice(&hi.to_le_bytes());
        } else {
            b[..4].copy_from_slice(&(lo as u32).to_le_bytes());
            b[4..8].copy_from_slice(&(hi as u32).to_le_bytes());
        }
        b
    };
    let n = size as usize;
    let cmp = pair(x(r, rs), x(r, rs + 1));
    let new = pair(x(r, rt), x(r, rt + 1));
    let old = loop {
        let mut cur = [0u8; 16];
        if !asm::load(addr, &mut cur[..n]) {
            return Outcome::Fault { addr, write: false };
        }
        // A swap with itself on a mismatch: the value read is then known
        // to be one the memory held (a 16-byte load is not atomic).
        let want = if cur[..n] == cmp[..n] { &new } else { &cur };
        match asm::cmpxchg(addr, &cur[..n], &want[..n]) {
            1 => break cur,
            0 => continue,
            _ => return Outcome::Fault { addr, write: true },
        }
    };
    let (lo, hi) = if wide {
        (
            u64::from_le_bytes(old[..8].try_into().expect("8")),
            u64::from_le_bytes(old[8..].try_into().expect("8")),
        )
    } else {
        (
            u64::from(u32::from_le_bytes(old[..4].try_into().expect("4"))),
            u64::from(u32::from_le_bytes(old[4..8].try_into().expect("4"))),
        )
    };
    set_x(r, rs, lo);
    set_x(r, rs + 1, hi);
    Outcome::Done
}

fn sign_extend(v: u64, bytes: usize) -> i64 {
    let shift = 64 - 8 * bytes as u32;
    ((v << shift) as i64) >> shift
}

/// The atomic memory operations: `size 111 0 00 A R 1 Rs o3 opc 00 Rn Rt`
/// (LD<op> and SWP; LDAPR is the o3 = 1, opc = 100 form).
fn atomic_op(r: &mut impl Regs, insn: u32) -> Outcome {
    let bytes = 1usize << (insn >> 30);
    let (rs, rn, rt) = ((insn >> 16) & 31, (insn >> 5) & 31, insn & 31);
    let o3 = insn & (1 << 15) != 0;
    let opc = (insn >> 12) & 7;
    let (a, rbit) = (insn & (1 << 23) != 0, insn & (1 << 22) != 0);
    let addr = r.reg(rn);
    if o3 && opc == 0b100 {
        // LDAPR: A = 1, R = 0, Rs = 11111.
        if !a || rbit || rs != 31 {
            return Outcome::Undefined;
        }
        if !addr.is_multiple_of(bytes as u64) {
            return Outcome::Misaligned { addr };
        }
        // x86 loads are acquire loads.
        return match load(addr, bytes) {
            Ok(v) => {
                set_x(r, rt, v);
                Outcome::Done
            }
            Err(o) => o,
        };
    }
    let s = x(r, rs) & mask(bytes);
    let op: fn(u64, u64, usize) -> u64 = match (o3, opc) {
        (false, 0) => |m, s, _| m.wrapping_add(s),
        (false, 1) => |m, s, _| m & !s,
        (false, 2) => |m, s, _| m ^ s,
        (false, 3) => |m, s, _| m | s,
        (false, 4) => |m, s, b| {
            if sign_extend(m, b) >= sign_extend(s, b) {
                m
            } else {
                s
            }
        },
        (false, 5) => |m, s, b| {
            if sign_extend(m, b) <= sign_extend(s, b) {
                m
            } else {
                s
            }
        },
        (false, 6) => |m, s, _| m.max(s),
        (false, 7) => |m, s, _| m.min(s),
        (true, 0) => |_, s, _| s,
        _ => return Outcome::Undefined,
    };
    match update(addr, bytes, |m| op(m, s, bytes)) {
        Ok(old) => {
            set_x(r, rt, old);
            Outcome::Done
        }
        Err(o) => o,
    }
}

// ---- MRS -------------------------------------------------------------------

/// `mrs Xt, <reg>`: `1101 0101 0011 o0 op1 CRn CRm op2 Rt` (op0 = 2 + o0).
fn mrs(r: &mut impl Regs, insn: u32, counter: impl Fn() -> u64) -> Outcome {
    let op0 = 2 + ((insn >> 19) & 1);
    let op1 = (insn >> 16) & 7;
    let crn = (insn >> 12) & 15;
    let crm = (insn >> 8) & 15;
    let op2 = (insn >> 5) & 7;
    let rt = insn & 31;
    let v = match (op0, op1, crn, crm, op2) {
        (3, 0, 0, _, _) => match id_register(crm, op2) {
            Some(v) => v,
            None => return Outcome::Undefined,
        },
        // CNTVCT_EL0.
        (3, 3, 14, 0, 2) => counter(),
        _ => return Outcome::Undefined,
    };
    set_x(r, rt, v);
    Outcome::Done
}

/// The value Linux gives EL0 for the ID register `op0 = 3, op1 = 0,
/// CRn = 0, CRm, op2` of this CPU, or None where Linux raises SIGILL
/// (it emulates CRm 0 for MIDR, MPIDR and REVIDR, and CRm 2 to 7).
///
/// Fields Linux shows describe the translator's CPU, which runs what
/// [`crate::HWCAP`] reports: FP and AdvSIMD without half precision, AES
/// with PMULL, SHA1, SHA256 and CRC32. Every other field reads as no
/// feature. Of the fields Linux hides, only those with a fixed value are
/// given: EL0 and EL1 are AArch64 only (ID_AA64PFR0_EL1, as Linux's safe
/// value), the rest read as 0.
pub fn id_register(crm: u32, op2: u32) -> Option<u64> {
    match (crm, op2) {
        // MIDR_EL1: implementer 0 ("reserved for software use", which
        // a translator is), architecture 0xf (features in the ID
        // registers), part, variant and revision 0.
        (0, 0) => Some(MIDR),
        // MPIDR_EL1: Linux's safe value, bit 31 (RES1) only.
        (0, 5) => Some(1 << 31),
        // REVIDR_EL1: implementation defined, 0 under Linux.
        (0, 6) => Some(0),
        (0, _) | (1, _) => None,
        (4, 0) => Some(ID_AA64PFR0),
        (6, 0) => Some(ID_AA64ISAR0),
        (2..=7, _) => Some(0),
        _ => None,
    }
}

pub const MIDR: u64 = 0x000f_0000;
/// EL0 = 1 and EL1 = 1 (AArch64 only); FP = 0 and AdvSIMD = 0
/// (implemented, no half precision).
pub const ID_AA64PFR0: u64 = 0x11;
/// AES = 2 (with PMULL), SHA1 = 1, SHA2 = 1 (SHA256), CRC32 = 1.
pub const ID_AA64ISAR0: u64 = (2 << 4) | (1 << 8) | (1 << 12) | (1 << 16);

#[cfg(test)]
mod tests {
    use super::*;

    struct File {
        x: [u64; 32],
    }

    impl Regs for File {
        fn reg(&self, i: u32) -> u64 {
            self.x[i as usize]
        }
        fn set_reg(&mut self, i: u32, v: u64) {
            self.x[i as usize] = v;
        }
    }

    fn run(f: &mut File, insn: u32) -> Outcome {
        instruction(f, insn, || 1234)
    }

    /// Two words of 16-byte aligned memory, reached only through its
    /// pointer, since the emulation writes it behind the compiler's back.
    struct Mem(*mut Cells);

    #[repr(align(16))]
    struct Cells {
        _words: [u64; 2],
    }

    impl Mem {
        fn new() -> Mem {
            Mem(Box::into_raw(Box::new(Cells { _words: [0; 2] })))
        }
        fn get(&self, i: usize) -> u64 {
            // SAFETY: one of the two words of the live allocation.
            unsafe { (self.0 as *const u64).add(i).read_volatile() }
        }
        fn set(&self, i: usize, v: u64) {
            // SAFETY: as above.
            unsafe { (self.0 as *mut u64).add(i).write_volatile(v) }
        }
    }

    impl Drop for Mem {
        fn drop(&mut self) {
            // SAFETY: made by Box::into_raw in `new`.
            drop(unsafe { Box::from_raw(self.0) });
        }
    }

    fn file(mem: &Mem) -> File {
        let mut f = File { x: [0; 32] };
        f.x[0] = mem.0 as u64;
        f
    }

    /// The `AT_HWCAP` Linux derives from the ID registers
    /// (arch/arm64/kernel/cpufeature.c), with CPUID, which it always sets.
    #[test]
    fn id_registers_tell_what_hwcap_tells() {
        let f = |v: u64, shift: u32| (v >> shift) & 15;
        let pfr0 = id_register(4, 0).unwrap();
        let isar0 = id_register(6, 0).unwrap();
        let mut h = crate::HWCAP_CPUID;
        if f(pfr0, 16) != 15 {
            h |= crate::HWCAP_FP;
        }
        if f(pfr0, 20) != 15 {
            h |= crate::HWCAP_ASIMD;
        }
        assert_eq!(f(pfr0, 16), 0, "no FPHP");
        assert_eq!(f(pfr0, 20), 0, "no ASIMDHP");
        if f(isar0, 4) >= 1 {
            h |= crate::HWCAP_AES;
        }
        if f(isar0, 4) >= 2 {
            h |= crate::HWCAP_PMULL;
        }
        if f(isar0, 8) >= 1 {
            h |= crate::HWCAP_SHA1;
        }
        if f(isar0, 12) >= 1 {
            h |= crate::HWCAP_SHA2;
        }
        assert!(f(isar0, 12) < 2, "no SHA512");
        if f(isar0, 16) >= 1 {
            h |= crate::HWCAP_CRC32;
        }
        if f(isar0, 20) >= 2 {
            h |= crate::HWCAP_ATOMICS;
        }
        if f(isar0, 28) >= 1 {
            h |= crate::HWCAP_ASIMDRDM;
        }
        assert_eq!(h, crate::HWCAP);
        for crm in 2..=7 {
            for op2 in 0..8 {
                if (crm, op2) != (4, 0) && (crm, op2) != (6, 0) {
                    assert_eq!(id_register(crm, op2), Some(0), "{crm} {op2}");
                }
            }
        }
        assert_eq!(id_register(1, 0), None);
        assert_eq!(
            id_register(0, 1),
            None,
            "CTR_EL0 is not an ID register here"
        );
        assert_eq!(id_register(8, 0), None);
    }

    #[test]
    fn mrs_reads_id_registers_and_the_counter() {
        let m = Mem::new();
        let mut f = file(&m);
        assert_eq!(run(&mut f, 0xd538_0600), Outcome::Done);
        assert_eq!(f.x[0], ID_AA64ISAR0);
        assert_eq!(run(&mut f, 0xd538_0000), Outcome::Done);
        assert_eq!(f.x[0], MIDR);
        assert_eq!(run(&mut f, 0xd538_00a0), Outcome::Done);
        assert_eq!(f.x[0], 1 << 31);
        assert_eq!(run(&mut f, 0xd538_0621), Outcome::Done);
        assert_eq!(f.x[1], 0, "ID_AA64ISAR1_EL1");
        assert_eq!(run(&mut f, 0xd53b_e040), Outcome::Done);
        assert_eq!(f.x[0], 1234, "CNTVCT_EL0");
        // CurrentEL (op0 3, op1 0, CRn 4) is not readable at EL0.
        assert_eq!(run(&mut f, 0xd538_4240), Outcome::Undefined);
        // ID_PFR0_EL1 (CRm 1): Linux does not emulate it.
        assert_eq!(run(&mut f, 0xd538_0100), Outcome::Undefined);
    }

    #[test]
    fn ld_ops_and_swp() {
        let m = Mem::new();
        let mut f = file(&m);
        let cases: &[(u32, u64, u64, u64)] = &[
            // insn (x1 operand, x2 result, [x0]), memory before, x1, memory after
            (0xf821_0002, 40, 2, 42),             // ldadd
            (0xf821_1002, 0xff, 0x0f, 0xf0),      // ldclr
            (0xf821_2002, 0xff, 0x0f, 0xf0),      // ldeor
            (0xf821_3002, 0xf0, 0x0f, 0xff),      // ldset
            (0xf821_4002, 5, u64::MAX, 5),        // ldsmax: 5 > -1
            (0xf821_5002, 5, u64::MAX, u64::MAX), // ldsmin
            (0xf821_6002, 5, u64::MAX, u64::MAX), // ldumax
            (0xf821_7002, 5, u64::MAX, 5),        // ldumin
            (0xf821_8002, 7, 9, 9),               // swp
            (0xf8e1_0002, 1, 1, 2),               // ldaddal
        ];
        for &(insn, before, s, after) in cases {
            m.set(0, before);
            f.x[1] = s;
            f.x[2] = 0xdead;
            assert_eq!(run(&mut f, insn), Outcome::Done, "{insn:#x}");
            assert_eq!(m.get(0), after, "{insn:#x}");
            assert_eq!(f.x[2], before, "{insn:#x}");
        }
        // Sizes: ldaddb wraps in its byte and leaves the next one alone.
        m.set(0, 0x11ff);
        f.x[1] = 2;
        assert_eq!(run(&mut f, 0x3821_0002), Outcome::Done);
        assert_eq!((m.get(0), f.x[2]), (0x1101, 0xff));
        // ldsmaxb compares signed bytes: 0x80 (-128) < 0x01.
        m.set(0, 0x80);
        f.x[1] = 1;
        assert_eq!(run(&mut f, 0x3821_4002), Outcome::Done);
        assert_eq!(m.get(0), 1);
        // ldsminh: 0x8000 (-32768) stays.
        m.set(0, 0x8000);
        f.x[1] = 1;
        assert_eq!(run(&mut f, 0x7821_5002), Outcome::Done);
        assert_eq!(m.get(0), 0x8000);
        // A W form zero-extends its result; swpal w1, w2, [x0].
        m.set(0, 0xaaaa_bbbb_cccc_dddd);
        f.x[1] = 0x1_0000_0001;
        assert_eq!(run(&mut f, 0xb8e1_8002), Outcome::Done);
        assert_eq!((m.get(0), f.x[2]), (0xaaaa_bbbb_0000_0001, 0xcccc_dddd));
        // stadd: Rt is XZR, nothing written.
        m.set(0, 1);
        f.x[1] = 2;
        assert_eq!(run(&mut f, 0xf821_001f), Outcome::Done);
        assert_eq!(m.get(0), 3);
        // Misaligned.
        f.x[0] += 4;
        assert!(matches!(
            run(&mut f, 0xf821_0002),
            Outcome::Misaligned { .. }
        ));
        // A load-acquire: ldapr x2, [x0] and ldaprb w2, [x0].
        f.x[0] -= 4;
        m.set(0, 0x1234_5678_9abc_def0);
        assert_eq!(run(&mut f, 0xf8bf_c002), Outcome::Done);
        assert_eq!(f.x[2], 0x1234_5678_9abc_def0);
        assert_eq!(run(&mut f, 0x38bf_c002), Outcome::Done);
        assert_eq!(f.x[2], 0xf0);
        // An unallocated o3 = 1 form.
        assert_eq!(run(&mut f, 0xf821_9002), Outcome::Undefined);
    }

    #[test]
    fn cas_and_casp() {
        let m = Mem::new();
        let mut f = file(&m);
        // cas x1, x2, [x0]: equal, swapped.
        m.set(0, 5);
        (f.x[1], f.x[2]) = (5, 9);
        assert_eq!(run(&mut f, 0xc8a1_7c02), Outcome::Done);
        assert_eq!((m.get(0), f.x[1]), (9, 5));
        // casal: different, memory kept, x1 gets it.
        (f.x[1], f.x[2]) = (5, 7);
        assert_eq!(run(&mut f, 0xc8e1_fc02), Outcome::Done);
        assert_eq!((m.get(0), f.x[1]), (9, 9));
        // casb compares a byte only.
        m.set(0, 0x1234);
        (f.x[1], f.x[2]) = (0xff34, 0x56);
        assert_eq!(run(&mut f, 0x08a1_7c02), Outcome::Done);
        assert_eq!((m.get(0), f.x[1]), (0x1256, 0x34));
        // casp x2, x3, x4, x5, [x0].
        m.set(0, 1);
        m.set(1, 2);
        (f.x[2], f.x[3], f.x[4], f.x[5]) = (1, 2, 30, 40);
        assert_eq!(run(&mut f, 0x4822_7c04), Outcome::Done);
        assert_eq!([m.get(0), m.get(1)], [30, 40]);
        assert_eq!((f.x[2], f.x[3]), (1, 2));
        (f.x[2], f.x[3]) = (1, 2);
        assert_eq!(run(&mut f, 0x4822_7c04), Outcome::Done);
        assert_eq!([m.get(0), m.get(1)], [30, 40], "no match, no write");
        assert_eq!((f.x[2], f.x[3]), (30, 40));
        // casp w2, w3, w4, w5, [x0].
        m.set(0, 0x0000_0002_0000_0001);
        (f.x[2], f.x[3], f.x[4], f.x[5]) = (1, 2, 7, 8);
        assert_eq!(run(&mut f, 0x0822_7c04), Outcome::Done);
        assert_eq!(m.get(0), 0x0000_0008_0000_0007);
        // Odd registers are unallocated.
        assert_eq!(run(&mut f, 0x4823_7c04), Outcome::Undefined);
    }
}
