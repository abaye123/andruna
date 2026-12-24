//! Native stacks for crash reports.
//!
//! Every frame is unwound by what describes its code: guest ELF code by
//! its DWARF call frame information (`.eh_frame`, found through
//! `.eh_frame_hdr`), host code by Windows' unwind tables, and code with
//! neither (the assembly entry of system calls, managed code) by the frame
//! pointer, while it still looks like one. App libraries are usually built
//! without frame pointers, so following those alone ended most reports at
//! the first frame.
//!
//! The walk runs in a process that is about to end, perhaps with a damaged
//! stack: guest memory is read through the kernel ([`read`]), which fails
//! instead of faulting, and nothing here waits for a lock.

use windows::Win32::System::Diagnostics::Debug::CONTEXT;

/// Most frames of one stack.
pub const MAX_FRAMES: usize = 48;

/// Registers by their DWARF number (x64: 16 is the return address; arm64:
/// 31 is the stack pointer).
#[derive(Clone, Copy, Debug)]
pub struct Regs {
    r: [u64; 33],
    pub pc: u64,
}

#[cfg(target_arch = "x86_64")]
mod arch {
    pub const SP: usize = 7;
    pub const FP: usize = 6;
    pub const RA: usize = 16;
    /// What `__andruna_syscall` saves next, and how far below its frame.
    pub const SAVED: usize = 3;
    pub const SAVED_BELOW: u64 = 8;
}
#[cfg(target_arch = "aarch64")]
mod arch {
    pub const SP: usize = 31;
    pub const FP: usize = 29;
    pub const RA: usize = 30;
    /// What `__andruna_syscall` saves next, and how far below its frame.
    pub const SAVED: usize = 19;
    pub const SAVED_BELOW: u64 = 16;
}
use arch::{FP, RA, SAVED, SAVED_BELOW, SP};

/// The DWARF number of a register by its name in
/// [`andruna_lx::signal::FAULT_REGISTERS`].
fn dwarf_number(name: &str) -> usize {
    match name {
        "rax" => 0,
        "rdx" => 1,
        "rcx" => 2,
        "rbx" => 3,
        "rsi" => 4,
        "rdi" => 5,
        "rbp" | "fp" => FP,
        "rsp" | "sp" => SP,
        // r8 to r15, x0 to x13
        _ => name[1..].parse().expect("a numbered register"),
    }
}

/// A CONTEXT as the system's functions want it aligned.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

impl Regs {
    /// The registers of an exception's context.
    pub fn of(c: &CONTEXT) -> Self {
        let mut r = [0u64; 33];
        #[cfg(target_arch = "x86_64")]
        {
            r[..16].copy_from_slice(&[
                c.Rax, c.Rdx, c.Rcx, c.Rbx, c.Rsi, c.Rdi, c.Rbp, c.Rsp, c.R8, c.R9, c.R10, c.R11,
                c.R12, c.R13, c.R14, c.R15,
            ]);
            Self { r, pc: c.Rip }
        }
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: the X array view of the register union.
            r[..31].copy_from_slice(unsafe { &c.Anonymous.X });
            r[SP] = c.Sp;
            Self { r, pc: c.Pc }
        }
    }

    /// The registers of a fault an app's handler was given.
    pub fn of_fault(f: &andruna_lx::signal::FaultNote) -> Self {
        let mut r = [0u64; 33];
        for (name, v) in andruna_lx::signal::FAULT_REGISTERS.iter().zip(f.regs) {
            r[dwarf_number(name)] = v;
        }
        Self { r, pc: f.pc }
    }

    pub fn sp(&self) -> u64 {
        self.r[SP]
    }

    /// The function that calls this one, where this call returns to. Not
    /// this function: its frame is gone, and written over, when a walk
    /// starts.
    #[inline(never)]
    pub fn here() -> Self {
        let mut c = Aligned(CONTEXT::default());
        // SAFETY: an aligned, writable context record.
        unsafe { windows::Win32::System::Diagnostics::Debug::RtlCaptureContext(&mut c.0) };
        let here = Self::of(&c.0);
        host_step(&here, here.pc, true).unwrap_or(here)
    }

    fn write(&self, c: &mut CONTEXT) {
        let r = &self.r;
        #[cfg(target_arch = "x86_64")]
        {
            (c.Rax, c.Rdx, c.Rcx, c.Rbx) = (r[0], r[1], r[2], r[3]);
            (c.Rsi, c.Rdi, c.Rbp, c.Rsp) = (r[4], r[5], r[6], r[7]);
            (c.R8, c.R9, c.R10, c.R11) = (r[8], r[9], r[10], r[11]);
            (c.R12, c.R13, c.R14, c.R15) = (r[12], r[13], r[14], r[15]);
            c.Rip = self.pc;
        }
        #[cfg(target_arch = "aarch64")]
        {
            let mut x = [0; 31];
            x.copy_from_slice(&r[..31]);
            c.Anonymous.X = x;
            c.Sp = r[SP];
            c.Pc = self.pc;
        }
    }
}

/// Reads this process's memory through the kernel; false when any of it is
/// not readable.
pub fn read(addr: u64, buf: &mut [u8]) -> bool {
    use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: writes at most `buf.len()` bytes to `buf`; a bad address
    // fails the call.
    addr != 0
        && unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                addr as *const _,
                buf.as_mut_ptr().cast(),
                buf.len(),
                None,
            )
        }
        .is_ok()
}

fn read_u64(addr: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    read(addr, &mut b).then(|| u64::from_le_bytes(b))
}

fn read_u32(addr: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    read(addr, &mut b).then(|| u32::from_le_bytes(b))
}

/// The code addresses from `regs` outwards: the current one, then return
/// addresses.
pub fn walk(mut regs: Regs) -> Vec<u64> {
    let mut out = vec![regs.pc];
    while out.len() < MAX_FRAMES {
        let sp = regs.r[SP];
        let Some(next) = step(&regs, out.len() == 1) else {
            break;
        };
        // Stacks grow down: a caller's frame is above. (The entry of system
        // calls changes stacks, so only a repeated frame ends the walk.)
        if next.pc == 0 || (next.pc == regs.pc && next.r[SP] == sp) {
            break;
        }
        regs = next;
        out.push(regs.pc);
    }
    out
}

/// The frames from the caller of a function that faulted at its first
/// instruction, as a call through a bad pointer into memory that happens
/// to be executable does: the return address is at the top of the stack
/// (x86-64) or in the link register (arm64). `None` when that is no code.
pub fn walk_from_caller(regs: &Regs) -> Option<Vec<u64>> {
    let mut n = *regs;
    #[cfg(target_arch = "x86_64")]
    {
        n.pc = read_u64(regs.r[SP])?;
        n.r[SP] += 8;
    }
    #[cfg(target_arch = "aarch64")]
    {
        n.pc = regs.r[RA];
    }
    is_code(n.pc).then(|| walk(n))
}

fn step(regs: &Regs, first: bool) -> Option<Regs> {
    // A return address is after the call, which may be the last
    // instruction of its function.
    let at = if first {
        regs.pc
    } else {
        regs.pc.wrapping_sub(1)
    };
    if let Some(hdr) = crate::debug::eh_frame_hdr(at) {
        if hdr != 0
            && let Some(n) = cfi::step(regs, at, hdr)
        {
            return Some(n);
        }
        return by_frame_pointer(regs);
    }
    #[cfg(target_arch = "x86_64")]
    if crate::rawsys::is_trap_entry(at) {
        // The guest code's stack pointer is above the red zone the trap
        // kept (ADR 0213).
        let mut n = by_frame_pointer(regs)?;
        n.r[SP] += 128;
        return Some(n);
    }
    #[cfg(target_arch = "x86_64")]
    if crate::rawsys::is_direct_entry(at) {
        // The guest code's stack pointer follows the frame record, which is
        // on another stack.
        let mut n = by_frame_pointer(regs)?;
        n.r[SP] = read_u64(regs.r[FP] + 16)?;
        return Some(n);
    }
    if crate::syscall::is_entry(at) {
        let mut n = by_frame_pointer(regs)?;
        // The entry's frame has the one other register it changes.
        n.r[SAVED] = read_u64(regs.r[FP].wrapping_sub(SAVED_BELOW))?;
        return Some(n);
    }
    if let Some(n) = host_step(regs, at, first) {
        return Some(n);
    }
    // A call to an address that is no code: the caller is on the stack (or
    // in the link register).
    if first && !is_code(at) {
        let mut n = *regs;
        #[cfg(target_arch = "x86_64")]
        {
            n.pc = read_u64(regs.r[SP])?;
            n.r[SP] += 8;
        }
        #[cfg(target_arch = "aarch64")]
        {
            n.pc = regs.r[RA];
        }
        if is_code(n.pc) {
            return Some(n);
        }
    }
    by_frame_pointer(regs)
}

/// Follows the frame record the frame pointer points to.
fn by_frame_pointer(regs: &Regs) -> Option<Regs> {
    let fp = regs.r[FP];
    if fp & 7 != 0 || fp < regs.r[SP] {
        return None;
    }
    let (next, ret) = (read_u64(fp)?, read_u64(fp + 8)?);
    if !is_code(ret) {
        return None;
    }
    let mut n = *regs;
    n.pc = ret;
    n.r[FP] = next;
    n.r[SP] = fp + 16;
    Some(n)
}

/// Whether `addr` is in executable memory.
fn is_code(addr: u64) -> bool {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut m = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries the address space only.
    let n = unsafe { VirtualQuery(Some(addr as *const _), &mut m, size_of_val(&m)) };
    n != 0 && m.State == MEM_COMMIT && m.Protect.0 & 0xf0 != 0
}

/// A frame of host code, by Windows' unwind tables.
fn host_step(regs: &Regs, at: u64, first: bool) -> Option<Regs> {
    use windows::Win32::System::Diagnostics::Debug::{
        RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    let mut base = 0usize as _;
    // SAFETY: looks up loaded images and registered tables.
    let f = unsafe { RtlLookupFunctionEntry(at as _, &mut base, None) };
    if f.is_null() {
        // A function without unwind data in an image is a leaf: it has not
        // moved the stack.
        if !first || base == 0 {
            return None;
        }
        let mut n = *regs;
        #[cfg(target_arch = "x86_64")]
        {
            n.pc = read_u64(regs.r[SP])?;
            n.r[SP] += 8;
        }
        #[cfg(target_arch = "aarch64")]
        {
            n.pc = regs.r[RA];
        }
        return is_code(n.pc).then_some(n);
    }
    // The stack of the frame is read by the system without a check: the
    // part it can use must be there.
    let mut probe = [0u8; 64];
    if !read(regs.r[SP], &mut probe) {
        return None;
    }
    let mut c = Aligned(CONTEXT::default());
    regs.write(&mut c.0);
    let (mut data, mut frame) = (core::ptr::null_mut(), 0);
    // SAFETY: the function's own entry, a context that describes a point
    // in it, and local out parameters.
    unsafe {
        RtlVirtualUnwind(
            UNW_FLAG_NHANDLER,
            base,
            at as _,
            f,
            &mut c.0,
            &mut data,
            &mut frame,
            None,
        )
    };
    Some(Regs::of(&c.0))
}

/// Whether Windows' search for a structured exception handler, from the
/// code at `regs` outwards, reaches one: a handler of another module (a
/// system function that probes memory, a window procedure's caller) or the
/// thread's start, which runs the unhandled exception filter.
///
/// It does not when a frame on the way has no unwind table. Windows takes
/// such code (guest ELF code whose call frame information `unwind.rs` did
/// not translate, assembly) for a leaf function, reads a wrong return
/// address and gives the process to Windows Error Reporting, without
/// calling the filter. The handlers of this executable do not count: they
/// are the C++ runtime's and pass a fault on.
pub fn windows_finds_handler(regs: Regs) -> bool {
    use windows::Win32::System::Diagnostics::Debug::{
        RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_EHANDLER,
    };
    /// More than any real chain; a longer one is a damaged stack.
    const LIMIT: usize = 1024;
    let own = image_base(windows_finds_handler as *const () as u64);
    let mut regs = regs;
    for i in 0..LIMIT {
        let at = if i == 0 {
            regs.pc
        } else {
            regs.pc.wrapping_sub(1)
        };
        let mut base = 0usize as _;
        // SAFETY: looks up loaded images and registered tables.
        let f = unsafe { RtlLookupFunctionEntry(at as _, &mut base, None) };
        if f.is_null() {
            // Only the innermost function can be a leaf.
            match host_step(&regs, at, i == 0) {
                Some(n) => regs = n,
                None => return false,
            }
            continue;
        }
        let mut probe = [0u8; 64];
        if !read(regs.r[SP], &mut probe) {
            return false;
        }
        let mut c = Aligned(CONTEXT::default());
        regs.write(&mut c.0);
        let (mut data, mut frame) = (core::ptr::null_mut(), 0);
        // SAFETY: as in `host_step`.
        let handler = unsafe {
            RtlVirtualUnwind(
                UNW_FLAG_EHANDLER,
                base,
                at as _,
                f,
                &mut c.0,
                &mut data,
                &mut frame,
                None,
            )
        };
        let image = image_base(at);
        if handler.is_some() && image.is_some() && image != own {
            return true;
        }
        let next = Regs::of(&c.0);
        if next.pc == 0 || (next.pc == regs.pc && next.r[SP] == regs.r[SP]) {
            return false;
        }
        regs = next;
    }
    false
}

/// The base of the Windows image `addr` lies in.
fn image_base(addr: u64) -> Option<u64> {
    use windows::Win32::System::Memory::{MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut m = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries the address space only.
    let n = unsafe { VirtualQuery(Some(addr as *const _), &mut m, size_of_val(&m)) };
    (n != 0 && m.Type == MEM_IMAGE).then_some(m.AllocationBase as u64)
}

/// The interpreter of DWARF call frame information.
pub(crate) mod cfi {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Rule {
        Same,
        /// Saved at the CFA plus this.
        At(i64),
        /// The CFA plus this.
        Value(i64),
        /// In another register.
        In(usize),
        Undefined,
    }

    #[derive(Clone, Copy)]
    struct Row {
        reg: usize,
        off: i64,
        rules: [Rule; 33],
    }

    struct Reader<'a> {
        d: &'a [u8],
        p: usize,
        /// The address of `d`.
        base: u64,
    }

    impl Reader<'_> {
        fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
            let b = self.d.get(self.p..self.p + N)?.try_into().ok()?;
            self.p += N;
            Some(b)
        }
        fn u8(&mut self) -> Option<u8> {
            Some(self.bytes::<1>()?[0])
        }
        fn u16(&mut self) -> Option<u16> {
            Some(u16::from_le_bytes(self.bytes()?))
        }
        fn u32(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.bytes()?))
        }
        fn u64(&mut self) -> Option<u64> {
            Some(u64::from_le_bytes(self.bytes()?))
        }
        fn leb(&mut self, signed: bool) -> Option<u64> {
            let (mut v, mut s) = (0u64, 0u32);
            loop {
                let b = self.u8()?;
                if s < 64 {
                    v |= u64::from(b & 0x7f) << s;
                }
                s += 7;
                if b & 0x80 == 0 {
                    if signed && b & 0x40 != 0 && s < 64 {
                        v |= u64::MAX << s;
                    }
                    return Some(v);
                }
            }
        }
        fn uleb(&mut self) -> Option<u64> {
            self.leb(false)
        }
        fn sleb(&mut self) -> Option<i64> {
            Some(self.leb(true)? as i64)
        }
        fn reg(&mut self) -> Option<usize> {
            Some(self.uleb()? as usize)
        }
        /// A pointer in the DW_EH_PE encoding `enc`.
        fn ptr(&mut self, enc: u8) -> Option<u64> {
            let here = self.base.wrapping_add(self.p as u64);
            let v = match enc & 0x0f {
                0x00 | 0x04 | 0x0c => self.u64()?,
                0x01 => self.uleb()?,
                0x02 => self.u16()?.into(),
                0x03 => self.u32()?.into(),
                0x09 => self.sleb()? as u64,
                0x0a => self.u16()? as i16 as u64,
                0x0b => self.u32()? as i32 as u64,
                _ => return None,
            };
            match enc & 0x70 {
                0x00 => Some(v),
                0x10 => Some(here.wrapping_add(v)),
                _ => None,
            }
        }
    }

    /// An `.eh_frame` record at `addr` with its length word.
    fn record(addr: u64) -> Option<Vec<u8>> {
        let len = read_u32(addr)? as usize;
        // 0xffffffff (64-bit DWARF) and 0 (the end) are not used.
        if len == 0 || len > 1 << 20 {
            return None;
        }
        let mut v = vec![0u8; len + 4];
        read(addr, &mut v).then_some(v)
    }

    /// The FDE for `pc`, through the sorted table of `.eh_frame_hdr`.
    fn find_fde(pc: u64, hdr: u64) -> Option<u64> {
        let mut h = [0u8; 20];
        if !read(hdr, &mut h) {
            return None;
        }
        let mut r = Reader {
            d: &h,
            p: 0,
            base: hdr,
        };
        let (version, frame, count, table) = (r.u8()?, r.u8()?, r.u8()?, r.u8()?);
        // datarel | sdata4, which every linker writes.
        if version != 1 || table != 0x3b {
            return None;
        }
        r.ptr(frame)?;
        let n = r.ptr(count)?;
        let at = hdr + r.p as u64;
        let entry = |i: u64| -> Option<(u64, u64)> {
            let v = read_u64(at.checked_add(8 * i)?)?;
            let rel = |x: u32| hdr.wrapping_add(x as i32 as u64);
            Some((rel(v as u32), rel((v >> 32) as u32)))
        };
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if entry(mid)?.0 <= pc {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Some(entry(lo.checked_sub(1)?)?.1)
    }

    /// The caller's registers, for code at `pc` whose object has its
    /// `.eh_frame_hdr` at `hdr`.
    pub fn step(regs: &Regs, pc: u64, hdr: u64) -> Option<Regs> {
        let fde_at = find_fde(pc, hdr)?;
        let fde = record(fde_at)?;
        let cie_at =
            (fde_at + 4).checked_sub(u32::from_le_bytes(fde.get(4..8)?.try_into().ok()?).into())?;
        let cie = record(cie_at)?;

        let mut c = Reader {
            d: &cie,
            p: 8,
            base: cie_at,
        };
        let _version = c.u8()?;
        let mut aug = Vec::new();
        loop {
            match c.u8()? {
                0 => break,
                b => aug.push(b),
            }
        }
        let code_align = c.uleb()?;
        let data_align = c.sleb()?;
        let ra = c.reg()?;
        let mut enc = 0u8;
        if aug.first() == Some(&b'z') {
            let len = c.uleb()? as usize;
            let end = c.p.checked_add(len)?;
            for a in &aug[1..] {
                match a {
                    b'R' => enc = c.u8()?,
                    b'L' => {
                        c.u8()?;
                    }
                    b'P' => {
                        // An indirect pointer; only its size matters.
                        let e = c.u8()?;
                        c.ptr(e & 0x0f)?;
                    }
                    _ => {}
                }
            }
            c.p = end;
        }

        let mut f = Reader {
            d: &fde,
            p: 8,
            base: fde_at,
        };
        let begin = f.ptr(enc)?;
        let size = f.ptr(enc & 0x0f)?;
        if !(begin..begin.checked_add(size)?).contains(&pc) {
            return None;
        }
        if aug.first() == Some(&b'z') {
            let len = f.uleb()? as usize;
            f.p = f.p.checked_add(len)?;
        }

        let mut row = Row {
            reg: SP,
            off: 0,
            rules: [Rule::Same; 33],
        };
        let aligns = (code_align, data_align);
        run(&mut c, &mut row, None, aligns, u64::MAX, 0)?;
        let initial = row;
        run(&mut f, &mut row, Some(&initial), aligns, pc, begin)?;

        let cfa = regs.r.get(row.reg)?.wrapping_add_signed(row.off);
        let mut n = *regs;
        for (i, rule) in row.rules.iter().enumerate() {
            n.r[i] = match *rule {
                Rule::Same => regs.r[i],
                Rule::At(o) => read_u64(cfa.wrapping_add_signed(o))?,
                Rule::Value(o) => cfa.wrapping_add_signed(o),
                Rule::In(r) => *regs.r.get(r)?,
                // The outermost frame says so of its return address.
                Rule::Undefined => 0,
            };
        }
        if ra == RA && row.rules[RA] == Rule::Same && cfg!(target_arch = "x86_64") {
            return None;
        }
        n.pc = *n.r.get(ra)?;
        // A signed return address (arm64 PAC) has its signature in the
        // bits above the user address space.
        #[cfg(target_arch = "aarch64")]
        {
            n.pc &= (1 << 48) - 1;
        }
        n.r[SP] = cfa;
        Some(n)
    }

    /// Runs a call frame program until the row for `pc`.
    fn run(
        r: &mut Reader<'_>,
        row: &mut Row,
        initial: Option<&Row>,
        (code, data): (u64, i64),
        pc: u64,
        mut at: u64,
    ) -> Option<()> {
        let mut saved: Vec<Row> = Vec::new();
        while r.p < r.d.len() {
            let b = r.u8()?;
            let low = usize::from(b & 0x3f);
            let set = |row: &mut Row, reg: usize, rule: Rule| {
                // Registers this does not follow (vectors) have no entry.
                if let Some(x) = row.rules.get_mut(reg) {
                    *x = rule;
                }
            };
            match b >> 6 {
                1 => at += low as u64 * code,
                2 => {
                    let o = (r.uleb()? as i64).wrapping_mul(data);
                    set(row, low, Rule::At(o));
                }
                3 => {
                    let old = initial?.rules.get(low).copied().unwrap_or(Rule::Same);
                    set(row, low, old);
                }
                _ => match b {
                    // nop; the GNU argument size
                    0x00 => {}
                    0x2e => {
                        r.uleb()?;
                    }
                    0x02 => at += u64::from(r.u8()?) * code,
                    0x03 => at += u64::from(r.u16()?) * code,
                    0x04 => at += u64::from(r.u32()?) * code,
                    // offset_extended, offset_extended_sf
                    0x05 => {
                        let reg = r.reg()?;
                        let o = (r.uleb()? as i64).wrapping_mul(data);
                        set(row, reg, Rule::At(o));
                    }
                    0x11 => {
                        let reg = r.reg()?;
                        let o = r.sleb()? * data;
                        set(row, reg, Rule::At(o));
                    }
                    0x06 => {
                        let reg = r.reg()?;
                        let old = initial?.rules.get(reg).copied().unwrap_or(Rule::Same);
                        set(row, reg, old);
                    }
                    0x07 => {
                        let reg = r.reg()?;
                        set(row, reg, Rule::Undefined);
                    }
                    0x08 => {
                        let reg = r.reg()?;
                        set(row, reg, Rule::Same);
                    }
                    0x09 => {
                        let (reg, other) = (r.reg()?, r.reg()?);
                        set(row, reg, Rule::In(other));
                    }
                    0x0a => {
                        if saved.len() > 64 {
                            return None;
                        }
                        saved.push(*row);
                    }
                    0x0b => *row = saved.pop()?,
                    0x0c => (row.reg, row.off) = (r.reg()?, r.uleb()? as i64),
                    0x12 => (row.reg, row.off) = (r.reg()?, r.sleb()? * data),
                    0x0d => row.reg = r.reg()?,
                    0x0e => row.off = r.uleb()? as i64,
                    0x13 => row.off = r.sleb()? * data,
                    // val_offset, val_offset_sf
                    0x14 => {
                        let reg = r.reg()?;
                        let o = (r.uleb()? as i64).wrapping_mul(data);
                        set(row, reg, Rule::Value(o));
                    }
                    0x15 => {
                        let reg = r.reg()?;
                        let o = r.sleb()? * data;
                        set(row, reg, Rule::Value(o));
                    }
                    // arm64: the return address is signed from here on.
                    0x2d => {}
                    // Expressions (PLT entries, some assembly): the frame
                    // pointer may still help.
                    _ => return None,
                },
            }
            // The row that starts after `pc` is not this one.
            if at > pc {
                return Some(());
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[inline(never)]
    fn inner() -> Vec<u64> {
        walk(std::hint::black_box(Regs::here()))
    }

    /// Writes over the stack below the caller.
    #[inline(never)]
    fn overwrite_the_stack() {
        std::hint::black_box(&mut [0x5a5a_5a5a_5a5a_5a5au64; 1024]);
    }

    /// The captured registers describe a function that still runs: what
    /// capturing them had on the stack is gone by the time of the walk.
    #[test]
    fn captured_registers_outlive_the_capture() {
        let r = std::hint::black_box(Regs::here());
        overwrite_the_stack();
        let s = walk(r);
        assert!(s.len() > 3, "{s:x?}");
        assert!(s[..3].iter().all(|pc| is_code(*pc)), "{s:x?}");
    }

    /// Host code is unwound by the system's tables.
    #[test]
    fn walks_host_frames() {
        let s = inner();
        assert!(s.len() > 3, "{s:x?}");
        let here = inner as fn() -> Vec<u64> as usize as u64;
        assert!(
            s[..2].iter().any(|pc| (here..here + 512).contains(pc)),
            "{here:#x} {s:x?}"
        );
    }

    /// A corrupt frame pointer and an unreadable stack end the walk; they
    /// do not fault.
    #[test]
    fn a_damaged_stack_ends_the_walk() {
        let mut r = Regs {
            r: [0xdead_beef_0000; 33],
            pc: 0x10,
        };
        assert_eq!(walk(r), [0x10]);
        r.pc = 0xffff_ffff_ffff_fff0;
        assert_eq!(walk(r).len(), 1);
        assert!(!read(0, &mut [0; 8]));
        assert!(!read(8, &mut [0; 8]));
    }
}
