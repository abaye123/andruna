//! Exceptions and debugging support for guest ELF code.
//!
//! - The first vectored exception handler: the lazy FS-base restore (x64,
//!   [`crate::tls::lazy_restore`]), the cache maintenance instructions
//!   Windows does not allow at EL0 (arm64, [`emulate_cache_op`]), then
//!   andruna-lx's signal delivery, then a crash report for faults in guest
//!   code (object, offset, nearest `.symtab` symbol, the stack by
//!   [`crate::stack`]), since Windows debuggers know nothing about ELF.
//! - Aborts: a signal that ends the process without a fault is reported
//!   with the stack that raised it, and after an fdsan error with the
//!   history of the descriptor; so is `abort()` in host code, and an
//!   allocation of the host that failed, with its size. Every report has
//!   the memory state.
//! - The last-chance filter: a fault no handler took (in practice a fault
//!   in host code) is reported with its image and offset and ends the
//!   process by the fault's signal, not by Windows Error Reporting.
//! - Every frame of a crash report names its module's file, its build id
//!   (the GNU build id of an ELF object, the CodeView id of a PE image) and
//!   the offset in it, so the report can be resolved to functions, files
//!   and lines later with the symbol archive of the build
//!   (`cargo xtask symbolize`, docs/plan/phase4/symbols.md):
//!
//!   ```text
//!   [andruna-linker]   #0 0x1ea4fd303b0 libfoo.so+0x3b0 (foo+0x0) build-id=877e...f6 path=C:\...\libfoo.so
//!   [andruna-linker]   #2 0x7ff71f4d6d81 host andruna-app.exe+0x6d81 pdb-id=441C...2E1 path=C:\...\andruna-app.exe
//!   ```
//! - LLDB: when `ANDRUNA_LLDB_FILE` names a file, the loader keeps the
//!   `target modules add` / `target modules load --slide` commands for every
//!   loaded object in it; `command source <file>` in llvm-mingw's
//!   `lldb.exe` then shows guest symbols, DWARF lines and unwinds guest
//!   frames (S8.md, "Debugging").

use std::io::Write as _;
use std::path::Path;
use std::sync::{Mutex, Once};

use windows::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
};

use crate::object::Object;
use crate::stack;

const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

struct Range {
    base: u64,
    end: u64,
    bias: u64,
    name: String,
    path: String,
    /// The GNU build id in hex, `none` when the object has none.
    build_id: String,
    /// Address of `.eh_frame_hdr`; 0 when there is none, or when the code
    /// is not this processor's.
    eh_frame_hdr: u64,
    syms: Symbols,
}

/// Function symbols of an object's `.symtab`, sorted by address, for crash
/// reports: one string table and a fixed-size record per symbol (a
/// `String` per symbol cost about 24 MiB per process, kept twice; see
/// docs/plan/memory-baseline.md).
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Symbols {
    entries: Vec<SymbolEntry>,
    names: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SymbolEntry {
    start: u64,
    size: u64,
    /// Offset and length of the name in `names`.
    name: u32,
    len: u32,
}

impl Symbols {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn name(&self, e: &SymbolEntry) -> &str {
        &self.names[e.name as usize..e.name as usize + e.len as usize]
    }

    /// `(start, size, name)` of the `i`-th symbol in address order.
    pub fn get(&self, i: usize) -> Option<(u64, u64, &str)> {
        self.entries.get(i).map(|e| (e.start, e.size, self.name(e)))
    }

    /// Adds a symbol; [`Symbols::finish`] sorts them.
    pub fn push(&mut self, start: u64, size: u64, name: &str) {
        let (Ok(off), Ok(len)) = (u32::try_from(self.names.len()), u32::try_from(name.len()))
        else {
            return;
        };
        if off.checked_add(len).is_none() {
            return;
        }
        self.names.push_str(name);
        self.entries.push(SymbolEntry {
            start,
            size,
            name: off,
            len,
        });
    }

    /// Sorts by address, then size, then name (the order a sorted
    /// `(start, size, name)` list had), and gives back unused capacity.
    pub fn finish(&mut self) {
        let mut v = std::mem::take(&mut self.entries);
        v.sort_by(|a, b| (a.start, a.size, self.name(a)).cmp(&(b.start, b.size, self.name(b))));
        v.shrink_to_fit();
        self.entries = v;
        self.names.shrink_to_fit();
    }

    /// `(start, name)` of the symbol whose range holds `off`: the last one
    /// starting at or before it, if `off` is within its size (a symbol of
    /// size 0 covers its first byte).
    pub fn containing(&self, off: u64) -> Option<(u64, &str)> {
        let i = self.entries.partition_point(|e| e.start <= off);
        let e = self.entries.get(i.checked_sub(1)?)?;
        (off < e.start + e.size.max(1)).then(|| (e.start, self.name(e)))
    }
}

/// Address ranges of loaded objects, for the handler (which only uses
/// `try_lock`, so a fault while the list is being changed cannot
/// deadlock).
static RANGES: Mutex<Vec<Range>> = Mutex::new(Vec::new());

/// Prints a loader diagnostic on standard error.
pub fn report(args: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr().lock(), "[andruna-linker] {args}");
}

/// `ANDRUNA_TRACE`: loader progress on standard error.
pub fn tracing() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("ANDRUNA_TRACE").is_some())
}

pub fn trace(args: std::fmt::Arguments<'_>) {
    if tracing() {
        report(args);
    }
}

/// Adds a linked object to the crash handler's ranges; `syms` is its
/// `.symtab` symbols, moved out of the object (nothing else reads them).
pub fn register(o: &Object, syms: Symbols) {
    let build_id = object_build_id(o).unwrap_or_else(|| "none".into());
    let mut r = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    r.push(Range {
        base: o.image.base,
        end: o.image.base + o.image.size,
        bias: o.image.bias,
        name: o.name.clone(),
        path: o.path.clone(),
        build_id,
        eh_frame_hdr: o
            .headers
            .find(crate::elf::PT_GNU_EH_FRAME)
            .filter(|_| o.machine == crate::elf::EM_NATIVE)
            .map_or(0, |p| o.addr(p.p_vaddr)),
        syms,
    });
    write_lldb_file(&r);
}

pub fn unregister(o: &Object) {
    let mut r = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    r.retain(|x| x.base != o.image.base);
    write_lldb_file(&r);
}

fn write_lldb_file(r: &[Range]) {
    let Some(f) = std::env::var_os("ANDRUNA_LLDB_FILE") else {
        return;
    };
    let mut cmds = String::new();
    for o in r {
        let p = o.path.replace('\\', "/");
        cmds.push_str(&format!("target modules add \"{p}\"\n"));
        cmds.push_str(&format!(
            "target modules load --file \"{}\" --slide {:#x}\n",
            Path::new(&p)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| o.name.clone()),
            o.bias
        ));
    }
    let _ = std::fs::write(f, cmds);
}

/// The GNU build id of a loaded object, from its `PT_NOTE` segments.
pub(crate) fn object_build_id(o: &Object) -> Option<String> {
    o.headers
        .phdrs
        .iter()
        .filter(|p| p.p_type == crate::elf::PT_NOTE)
        .find_map(|p| {
            let notes = o.bytes(p.p_vaddr, p.p_filesz).ok()?;
            gnu_build_id(notes).map(hex)
        })
}

const NT_GNU_BUILD_ID: u32 = 3;

/// The descriptor of the `NT_GNU_BUILD_ID` note in a note segment.
fn gnu_build_id(mut notes: &[u8]) -> Option<&[u8]> {
    let word = |b: &[u8], i: usize| -> Option<u32> {
        Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
    };
    let pad = |n: usize| n.checked_add(3).map(|n| n & !3);
    while notes.len() >= 12 {
        let namesz = word(notes, 0)? as usize;
        let descsz = word(notes, 4)? as usize;
        let ty = word(notes, 8)?;
        let name_end = 12usize.checked_add(pad(namesz)?)?;
        let desc_end = name_end.checked_add(descsz)?;
        if desc_end > notes.len() {
            return None;
        }
        if ty == NT_GNU_BUILD_ID && notes[12..12 + namesz] == *b"GNU\0" && descsz > 0 {
            return Some(&notes[name_end..desc_end]);
        }
        notes = notes.get(name_end.checked_add(pad(descsz)?)?..)?;
    }
    None
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `object+offset (symbol+off)` for an address in guest code.
pub fn describe(addr: u64) -> Option<String> {
    describe_with(addr, false)
}

/// [`describe`], with ` build-id=<id> path=<file>` after it when `full`.
fn describe_with(addr: u64, full: bool) -> Option<String> {
    let r = RANGES.try_lock().ok()?;
    let o = r.iter().find(|o| addr >= o.base && addr < o.end)?;
    let off = addr - o.bias;
    let sym = o
        .syms
        .containing(off)
        .map(|(start, name)| format!(" ({}+{:#x})", name, off - start))
        .unwrap_or_default();
    let mut s = format!("{}+{:#x}{}", o.name, off, sym);
    if full {
        s.push_str(&format!(" build-id={} path={}", o.build_id, o.path));
    }
    Some(s)
}

/// The `.eh_frame_hdr` address (0: none) of the guest object `addr` lies
/// in; `None` outside guest objects.
pub(crate) fn eh_frame_hdr(addr: u64) -> Option<u64> {
    let r = RANGES.try_lock().ok()?;
    r.iter()
        .find(|o| addr >= o.base && addr < o.end)
        .map(|o| o.eh_frame_hdr)
}

/// One frame of a crash report: a guest object, a host PE image, or
/// `(host)` for an address in neither.
fn describe_frame(addr: u64) -> String {
    describe_with(addr, true)
        .or_else(|| host_image::describe(addr))
        .unwrap_or_else(|| "(host)".into())
}

static INSTALL: Once = Once::new();

/// Installs the first vectored exception handler (once per process).
pub fn install_handler() {
    INSTALL.call_once(|| {
        // SAFETY: a valid handler that is never removed.
        let h = unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
        assert!(!h.is_null(), "AddVectoredExceptionHandler failed");
        // SAFETY: a valid filter that stays for the life of the process.
        unsafe { SetUnhandledExceptionFilter(Some(last_chance)) };
        andruna_lx::signal::set_fatal_hook(|sig, info| {
            if info.is_null() {
                abort_report(sig);
            } else {
                // SAFETY: lx passes the live records of the fault.
                unsafe { fatal_fault_report(info) }
            }
        });
        andruna_lx::fd_history::set_stack_hook(|| {
            let s = stack::walk(stack::Regs::here());
            s[guest_start(&s)..].iter().take(12).copied().collect()
        });
        andruna_lx::fd_history::set_standard_closed_hook(standard_closed);
        andruna_xlate::set_no_memory_hook(|size| no_memory(size as usize));
        host_abort::install();
    });
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: called by the system with its records; `handle` is sound with
    // them.
    unsafe { andruna_lx::stack::handle_exception(info, handle) }
}

/// The handlers in their order, with room on the stack: near the end of a
/// guest stack, and for its overflow, andruna-lx moves them to the thread's
/// Windows stack (ADR 0232).
///
/// # Safety
///
/// `info` is the exception information Windows passed to the vectored
/// handler that calls this.
#[inline(never)]
unsafe fn handle(info: *mut EXCEPTION_POINTERS) -> i32 {
    // A first touch of lazily committed guest memory (andruna-lx, ADR
    // 0143) before anything else: the translator's memory probes and
    // guest code expect the page to be there.
    // SAFETY: called from the vectored handler with the system's records.
    if unsafe { andruna_lx::signal::commit_on_access(info) } {
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    // The arm64 translator's exceptions first: entries into translated
    // code, faults of its memory probes, faults in its generated code
    // (resolved by the JIT's own frame handler).
    // SAFETY: called from the vectored handler with the system's records.
    match unsafe { andruna_xlate::handle_exception(info) } {
        andruna_xlate::Disposition::Continue => return EXCEPTION_CONTINUE_EXECUTION,
        andruna_xlate::Disposition::Search => return EXCEPTION_CONTINUE_SEARCH,
        andruna_xlate::Disposition::NotMine => {}
    }
    // SAFETY: the system passes valid records.
    let code = unsafe { (*(*info).ExceptionRecord).ExceptionCode.0 as u32 };
    #[cfg(target_arch = "x86_64")]
    // SAFETY: as above.
    if code == 0xC000_0005 && crate::tls::lazy_restore(unsafe { (*(*info).ContextRecord).Rip }) {
        crate::profile::exception(crate::profile::Exception::Restore);
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    #[cfg(target_arch = "x86_64")]
    if code == 0xC000_001D {
        // A raw `syscall` the loader replaced (ADR 0213).
        // SAFETY: the system passes a valid, writable context record.
        let ctx = unsafe { &mut *(*info).ContextRecord };
        if crate::rawsys::enter(ctx) {
            crate::profile::exception(crate::profile::Exception::Emulated);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if code == 0xC000_001D {
        // SAFETY: the system passes a valid, writable context record.
        let ctx = unsafe { &mut *(*info).ContextRecord };
        if emulate_cache_op(ctx) {
            crate::profile::exception(crate::profile::Exception::Emulated);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
    }
    // Guest signal handlers (andruna-lx) come before the crash report.
    // SAFETY: called from the vectored handler with the system's records.
    if unsafe { andruna_lx::signal::handle_exception(info) } {
        crate::profile::exception(crate::profile::Exception::Signal);
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    crate::profile::exception(crate::profile::Exception::Other);
    // SAFETY: the system's records, as above.
    let (rec, ctx) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    if let Some(sig) = fault_signal(code)
        && !stack::windows_finds_handler(stack::Regs::of(ctx))
    {
        // A fault in host code called from guest code: Windows would not
        // get past the guest frames to the last-chance filter.
        end_by_host_fault(sig, rec, ctx);
    }
    // SAFETY: the system's records, as above.
    unsafe { crash_report(info) };
    EXCEPTION_CONTINUE_SEARCH
}

/// Prints the guest crash report of a fatal exception (a fault in guest
/// code, with its backtrace) or, with `ANDRUNA_TRACE`, of a fault in host
/// code. andruna-lx calls it too, before a signal's default action ends
/// the process ([`andruna_lx::signal::set_fatal_hook`]).
///
/// # Safety
///
/// `info` is null or the exception records Windows passed to a vectored
/// handler, still live.
unsafe fn crash_report(info: *mut EXCEPTION_POINTERS) -> bool {
    if info.is_null() {
        return false;
    }
    // SAFETY: valid records (contract).
    let (rec, ctx) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    let code = rec.ExceptionCode.0 as u32;
    #[cfg(target_arch = "x86_64")]
    let pc = ctx.Rip;
    #[cfg(target_arch = "aarch64")]
    let pc = ctx.Pc;
    let fatal = matches!(
        code,
        0xC000_0005 | 0xC000_001D | 0xC000_0094 | 0xC000_00FD | 0xC000_0096
    );
    if fatal
        && std::env::var_os("ANDRUNA_NO_CRASH_REPORT").is_none()
        && let Some(d) = describe(pc)
    {
        let mut e = std::io::stderr().lock();
        let _ = writeln!(e, "[andruna-linker] guest fault {code:#x} at {pc:#x} {d}");
        if code == 0xC000_0005 {
            let _ = writeln!(
                e,
                "[andruna-linker]   {} address {:#x}",
                if rec.ExceptionInformation[0] == 1 {
                    "write to"
                } else {
                    "read from"
                },
                rec.ExceptionInformation[1]
            );
            if is_windows_status(rec.ExceptionInformation[1] as u64) {
                let _ = writeln!(
                    e,
                    "[andruna-linker]   the address is a Windows status: a system call \
                     instruction in the app's own code may have reached Windows"
                );
            }
        }
        write_overflow(&mut e, ctx);
        write_frames(&mut e, &stack::walk(stack::Regs::of(ctx)));
        write_memory(&mut e);
        write_fault_context(&mut e, rec, ctx);
        true
    } else if fatal && tracing() {
        // A fault in host code (ANDRUNA_TRACE): the guest frames above it
        // are still worth seeing.
        host_fault_report(rec, ctx);
        true
    } else {
        false
    }
}

/// The report of a fault whose signal ends the process (lx's fatal hook):
/// [`crash_report`], and when the faulting instruction is in no object
/// it knows, the report of such a fault ([`stray_fault_report`]), which
/// said nothing before (issue 94: a SIGSEGV with no frame at all). A fault
/// of a handler is followed by the one the handler was called for.
///
/// # Safety
///
/// As for [`crash_report`].
unsafe fn fatal_fault_report(info: *mut EXCEPTION_POINTERS) {
    if info.is_null() || std::env::var_os("ANDRUNA_NO_CRASH_REPORT").is_some() {
        return;
    }
    // SAFETY: forwarded from this function's contract.
    if !unsafe { crash_report(info) } {
        // SAFETY: valid records (contract).
        let (rec, ctx) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
        unknown_fault_report(rec, ctx);
    }
    if let Some(f) = andruna_lx::signal::last_fault().filter(|f| !f.handled && recent(f)) {
        write_first_fault(&mut std::io::stderr().lock(), &f);
    }
}

/// The report of a fault at an instruction in no guest object.
fn unknown_fault_report(
    rec: &windows::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD,
    ctx: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
) {
    if host_image::describe(stack::Regs::of(ctx).pc).is_some() {
        // Host code that ran on the guest's stack and exhausted it.
        write_overflow(&mut std::io::stderr().lock(), ctx);
        host_fault_report(rec, ctx);
    } else {
        stray_fault_report(rec, ctx);
    }
}

/// The cause, when the fault is the end of the thread's stack.
fn write_overflow(
    e: &mut impl std::io::Write,
    ctx: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
) {
    let sp = stack::Regs::of(ctx).sp();
    if let Some((lo, hi)) = andruna_lx::stack::overflowed(sp) {
        let _ = writeln!(
            e,
            "[andruna-linker]   stack overflow: thread {} exhausted its {} KiB stack \
             {lo:#x}-{hi:#x} (sp {sp:#x})",
            thread(),
            (hi - lo) >> 10
        );
    }
}

/// A fault at an instruction outside every guest object and host image:
/// code the app generated (ART's JIT), or a call through a bad or freed
/// function pointer. Where it was, the address accessed and the frames the
/// stack still has (the walk takes the return address of a call to an
/// address that is no code).
fn stray_fault_report(
    rec: &windows::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD,
    ctx: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
) {
    let regs = stack::Regs::of(ctx);
    let pc = regs.pc;
    let code = rec.ExceptionCode.0 as u32;
    let mut e = std::io::stderr().lock();
    let _ = writeln!(
        e,
        "[andruna-linker] fault {code:#x} at {pc:#x} outside every loaded object (generated \
         code, or a call through a bad pointer) on thread {}",
        thread()
    );
    if code == 0xC000_0005 && rec.NumberParameters >= 2 {
        let _ = writeln!(
            e,
            "[andruna-linker]   {} address {:#x}",
            match rec.ExceptionInformation[0] {
                1 => "write to",
                8 => "execute at",
                _ => "read from",
            },
            rec.ExceptionInformation[1]
        );
    }
    let frames = stack::walk(regs);
    write_frames(&mut e, &frames);
    if frames.len() < 2
        && let Some(caller) = stack::walk_from_caller(&regs)
    {
        let _ = writeln!(
            e,
            "[andruna-linker]   if it faulted at its first instruction, it was called from:"
        );
        write_frames(&mut e, &caller);
    }
    #[cfg(target_arch = "x86_64")]
    if matches!(code, 0xC000_001D | 0xC000_0096) {
        write_stray_code(&mut e, pc, ctx);
    }
    write_memory(&mut e);
}

/// `len` bytes at `addr`, when every page of them is committed and
/// readable (a crash report reads memory it knows nothing about).
#[cfg(target_arch = "x86_64")]
pub(crate) fn read_bytes(addr: u64, len: usize) -> Option<Vec<u8>> {
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
        VirtualQuery,
    };
    let readable = PAGE_READONLY.0
        | PAGE_READWRITE.0
        | PAGE_WRITECOPY.0
        | PAGE_EXECUTE_READ.0
        | PAGE_EXECUTE_READWRITE.0
        | PAGE_EXECUTE_WRITECOPY.0;
    let end = addr.checked_add(len as u64)?;
    let mut a = addr;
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
        if n == 0
            || mbi.State != MEM_COMMIT
            || mbi.Protect.0 & readable == 0
            || mbi.Protect.0 & PAGE_GUARD.0 != 0
        {
            return None;
        }
        let region_end = (mbi.BaseAddress as u64).saturating_add(mbi.RegionSize as u64);
        if region_end <= a {
            return None;
        }
        a = region_end;
    }
    // SAFETY: every page of the range is committed and readable (above).
    Some(unsafe { core::slice::from_raw_parts(addr as *const u8, len) }.to_vec())
}

/// The bytes before the faulting instruction that a crash report shows
/// and compares with trapped sites.
#[cfg(target_arch = "x86_64")]
const STRAY_BEFORE: usize = 16;

/// What a report of an illegal or privileged instruction outside every
/// object adds (reports #106 and #108, a packer's generated code): the
/// instruction and its bytes, whether it is a copy of a trapped raw
/// system call, the memory it lies in (Windows' view and lx's
/// `/proc/self/maps` line, an ELF header at the allocation's start, the
/// `0f 05` byte pairs the loader never scanned there), the registers,
/// and the raw system calls trapped last.
#[cfg(target_arch = "x86_64")]
fn write_stray_code(
    e: &mut impl std::io::Write,
    pc: u64,
    ctx: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
) {
    use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};

    let before = pc
        .checked_sub(STRAY_BEFORE as u64)
        .and_then(|a| read_bytes(a, STRAY_BEFORE + 16));
    let (window, at) = match before {
        Some(w) => (Some(w), STRAY_BEFORE),
        None => (read_bytes(pc, 16), 0),
    };
    if let Some(w) = &window {
        let insn = &w[at..];
        let mut d = iced_x86::Decoder::with_ip(64, insn, pc, iced_x86::DecoderOptions::NONE);
        let decoded = d.decode();
        let _ = writeln!(
            e,
            "[andruna-linker]   instruction {:?}, bytes {}",
            decoded.code(),
            hex_spaced(insn)
        );
        if at > 0 {
            let _ = writeln!(
                e,
                "[andruna-linker]   bytes before it {}",
                hex_spaced(&w[..at])
            );
        }
        if let Some(site) = crate::rawsys::copied_site(w, at, read_bytes) {
            let _ = writeln!(
                e,
                "[andruna-linker]   the same bytes surround the trapped raw system call at \
                 {site:#x} {}: code the app copied after the loader trapped it (ADR 0213)",
                describe(site).unwrap_or_default()
            );
        }
    } else {
        let _ = writeln!(e, "[andruna-linker]   the instruction is not readable");
    }

    let mut mbi = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: queries the address; writes only `mbi`.
    let n = unsafe {
        VirtualQuery(
            Some(pc as *const core::ffi::c_void),
            &mut mbi,
            core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if n != 0 {
        let base = mbi.AllocationBase as u64;
        let _ = writeln!(
            e,
            "[andruna-linker]   code memory: allocation {base:#x} (pc at +{:#x}), region {:#x}+{:#x} \
             protect {:#x} type {:#x}",
            pc - base,
            mbi.BaseAddress as u64,
            mbi.RegionSize,
            mbi.Protect.0,
            mbi.Type.0
        );
        if read_bytes(base, 4).as_deref() == Some(&b"\x7fELF"[..]) {
            let _ = writeln!(
                e,
                "[andruna-linker]   an ELF header starts the allocation: an object the app \
                 loaded itself, not through the loader"
            );
        }
        let (pairs, scanned) = syscall_pairs(base);
        let _ = writeln!(
            e,
            "[andruna-linker]   {pairs} byte pairs 0f 05 (syscall, if they are code) in the \
             {scanned} readable bytes of the allocation, none scanned by the loader"
        );
    }
    if let Some(line) = maps_line(pc) {
        let _ = writeln!(e, "[andruna-linker]   maps: {line}");
    }

    let _ = writeln!(
        e,
        "[andruna-linker]   rax {:016x} rbx {:016x} rcx {:016x} rdx {:016x}",
        ctx.Rax, ctx.Rbx, ctx.Rcx, ctx.Rdx
    );
    let _ = writeln!(
        e,
        "[andruna-linker]   rsi {:016x} rdi {:016x} rbp {:016x} rsp {:016x}",
        ctx.Rsi, ctx.Rdi, ctx.Rbp, ctx.Rsp
    );
    let _ = writeln!(
        e,
        "[andruna-linker]   r8  {:016x} r9  {:016x} r10 {:016x} r11 {:016x}",
        ctx.R8, ctx.R9, ctx.R10, ctx.R11
    );
    let _ = writeln!(
        e,
        "[andruna-linker]   r12 {:016x} r13 {:016x} r14 {:016x} r15 {:016x}",
        ctx.R12, ctx.R13, ctx.R14, ctx.R15
    );

    let recent = crate::rawsys::recent();
    if !recent.is_empty() {
        let _ = writeln!(
            e,
            "[andruna-linker]   raw system calls trapped last (oldest first):"
        );
        for [site, nr, a0, a1, a2, tid] in recent {
            let _ = writeln!(
                e,
                "[andruna-linker]     {nr}({a0:#x}, {a1:#x}, {a2:#x}) at {site:#x} {} on thread {tid}",
                describe(site).unwrap_or_default()
            );
        }
    }
}

/// Lowercase hexadecimal bytes separated by spaces.
#[cfg(target_arch = "x86_64")]
fn hex_spaced(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The `0f 05` byte pairs in the committed, readable regions of the
/// allocation at `base` (at most 64 MiB of it), and the bytes looked at.
#[cfg(target_arch = "x86_64")]
fn syscall_pairs(base: u64) -> (usize, u64) {
    use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    const LIMIT: u64 = 64 << 20;
    let (mut pairs, mut scanned) = (0, 0u64);
    let mut a = base;
    while a - base < LIMIT {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries the address; writes only `mbi`.
        let n = unsafe {
            VirtualQuery(
                Some(a as *const core::ffi::c_void),
                &mut mbi,
                core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 || mbi.AllocationBase as u64 != base || mbi.RegionSize == 0 {
            break;
        }
        let size = (mbi.RegionSize as u64).min(LIMIT - (a - base));
        if let Some(b) = read_bytes(a, size as usize) {
            pairs += b
                .windows(2)
                .filter(|w| w[0] == 0x0f && w[1] == 0x05)
                .count();
            scanned += size;
        }
        a = mbi.BaseAddress as u64 + mbi.RegionSize as u64;
    }
    (pairs, scanned)
}

/// lx's `/proc/self/maps` line of the mapping that holds `addr`.
#[cfg(target_arch = "x86_64")]
fn maps_line(addr: u64) -> Option<String> {
    let maps = andruna_lx::mem::maps();
    let text = String::from_utf8_lossy(&maps);
    text.lines()
        .find(|l| {
            let range = l.split_whitespace().next().unwrap_or("");
            let Some((s, t)) = range.split_once('-') else {
                return false;
            };
            match (u64::from_str_radix(s, 16), u64::from_str_radix(t, 16)) {
                (Ok(s), Ok(t)) => (s..t).contains(&addr),
                _ => false,
            }
        })
        .map(str::to_string)
}

/// The report of a fault in host code: where (image and offset), the
/// address accessed, the thread, and the frames above it.
fn host_fault_report(
    rec: &windows::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD,
    ctx: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
) {
    let regs = stack::Regs::of(ctx);
    let pc = regs.pc;
    let code = rec.ExceptionCode.0 as u32;
    let mut e = std::io::stderr().lock();
    let _ = writeln!(
        e,
        "[andruna-linker] host fault {code:#x} at {pc:#x} on thread {}",
        andruna_lx::process::gettid()
    );
    if code == 0xC000_0005 && rec.NumberParameters >= 2 {
        let _ = writeln!(
            e,
            "[andruna-linker]   {} address {:#x}",
            match rec.ExceptionInformation[0] {
                1 => "write to",
                8 => "execute at",
                _ => "read from",
            },
            rec.ExceptionInformation[1]
        );
    }
    write_frames(&mut e, &stack::walk(regs));
    write_memory(&mut e);
    write_fault_context(&mut e, rec, ctx);
}

/// What tells a wrong argument from a wrong address space (issue 132: a
/// `memmove` that ran into unmapped memory, twice, with nothing to say
/// whose length it was): the translated code that called the function that
/// faulted, the memory around the address, the code and the registers.
fn write_fault_context(
    e: &mut impl std::io::Write,
    rec: &windows::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD,
    ctx: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
) {
    for l in andruna_xlate::host_call_lines() {
        let _ = writeln!(e, "[andruna-linker]   arm64: {l}");
    }
    if rec.ExceptionCode.0 as u32 == 0xC000_0005 && rec.NumberParameters >= 2 {
        for l in andruna_lx::mem::around(rec.ExceptionInformation[1]) {
            let _ = writeln!(e, "[andruna-linker]   {l}");
        }
    }
    write_code_and_registers(
        e,
        stack::Regs::of(ctx).pc,
        &andruna_lx::signal::registers_of(ctx),
    );
}

/// Whether `addr` is near a sign-extended NTSTATUS error of the system's
/// own facility, such as 0xffffffffc0000005. A `syscall` instruction in an
/// app's own library enters the Windows kernel, which answers that for most
/// Linux calls; it is no Linux error (-4095 to -1), so the caller takes it
/// for a result, for `mmap` an address (docs/plan/quality-debt.md, "System
/// call instructions in app libraries").
fn is_windows_status(addr: u64) -> bool {
    addr >> 16 == 0xffff_ffff_c000
}

fn write_frames(e: &mut impl std::io::Write, frames: &[u64]) {
    for (i, pc) in frames.iter().enumerate() {
        let _ = writeln!(e, "[andruna-linker]   #{i} {pc:#x} {}", describe_frame(*pc));
    }
}

fn write_memory(e: &mut impl std::io::Write) {
    let _ = writeln!(
        e,
        "[andruna-linker]   memory: {}",
        andruna_lx::mem::memory_state()
    );
}

/// The index of the first guest frame: what is before it is the host's
/// handling of the system call the stack was taken in. 0 without one.
fn guest_start(frames: &[u64]) -> usize {
    frames
        .iter()
        .position(|pc| crate::syscall::is_entry(pc.wrapping_sub(1)))
        .map_or(0, |i| i + 1)
        .min(frames.len())
}

/// The calling thread's id and name.
fn thread() -> String {
    let tid = andruna_lx::process::gettid();
    let w = andruna_lx::process::windows_tid(tid as u32);
    let name = andruna_lx::fs::proc::thread_name(w);
    format!("{tid} ({})", String::from_utf8_lossy(&name))
}

/// The report of a signal that ends the process without a fault: an abort
/// (a failed check, fdsan, an uncaught C++ exception), with the stack that
/// raised it. Signals that are an ordinary end (`SIGKILL` to itself) get
/// none.
fn abort_report(sig: i32) {
    if !andruna_lx::signal::default_dumps_core(sig)
        || std::env::var_os("ANDRUNA_NO_CRASH_REPORT").is_some()
    {
        return;
    }
    let frames = stack::walk(stack::Regs::here());
    let mut e = std::io::stderr().lock();
    let _ = writeln!(
        e,
        "[andruna-linker] guest abort (signal {sig}) on thread {}",
        thread()
    );
    // The fault a handler of the app's took before it raised the signal
    // again: where first (the summary of a crash keeps its first lines),
    // the code and registers after the frames.
    let fault = andruna_lx::signal::last_fault().filter(|f| f.sig == sig && recent(f));
    if let Some(f) = &fault {
        write_fault_where(&mut e, f);
    }
    write_frames(&mut e, &frames[guest_start(&frames)..]);
    write_memory(&mut e);
    if let Some(f) = &fault {
        write_fault_detail(&mut e, f);
    }
    let fd = FDSAN_FD.load(std::sync::atomic::Ordering::Relaxed);
    if fd >= 0 {
        write_fd_history(&mut e, fd);
    }
}

/// How recent a fault the app's handler took must be to be shown with the
/// end of the process on the same thread.
const FAULT_NOTE_SECS: u64 = 30;

fn recent(f: &andruna_lx::signal::FaultNote) -> bool {
    f.at.elapsed() < std::time::Duration::from_secs(FAULT_NOTE_SECS)
}

/// The fault whose handler faulted in its turn: the cause of the end. A
/// signal multiplexer that calls the handler before it, which is null, left
/// a report with nothing but the call to address 0. The stack below the
/// handler is still what it was.
fn write_first_fault(e: &mut impl std::io::Write, f: &andruna_lx::signal::FaultNote) {
    write_fault_where(e, f);
    write_frames(e, &stack::walk(stack::Regs::of_fault(f)));
    write_fault_detail(e, f);
}

/// The fault an abort followed (issue 105: a handler took a SIGSEGV and
/// raised it again, and the report showed only the raise): where and the
/// address. [`write_fault_detail`] adds the code at the instruction and
/// the registers, so that the operation that faulted can be read from a
/// report alone.
fn write_fault_where(e: &mut impl std::io::Write, f: &andruna_lx::signal::FaultNote) {
    use andruna_lx::linux::signal::{SIGBUS, SIGSEGV};
    let what = match (f.sig, f.write) {
        (SIGSEGV | SIGBUS, true) => "write to",
        (SIGSEGV | SIGBUS, false) => "read from",
        _ => "at",
    };
    let _ = writeln!(
        e,
        "[andruna-linker]   after a fault the app's handler took {:.3} s before: signal {} \
         code {} at {:#x} {}, {what} address {:#x}",
        f.at.elapsed().as_secs_f64(),
        f.sig,
        f.code,
        f.pc,
        describe_frame(f.pc),
        f.addr
    );
}

/// The code at the faulting instruction and the registers of the fault
/// [`write_fault_where`] named.
fn write_fault_detail(e: &mut impl std::io::Write, f: &andruna_lx::signal::FaultNote) {
    write_code_and_registers(e, f.pc, &f.regs);
}

fn write_code_and_registers(e: &mut impl std::io::Write, pc: u64, regs: &[u64]) {
    if let Some(b) = andruna_lx::signal::code_at(pc) {
        let hex: Vec<String> = b.iter().map(|x| format!("{x:02x}")).collect();
        let _ = writeln!(e, "[andruna-linker]   fault code: {}", hex.join(" "));
    }
    for (names, values) in andruna_lx::signal::FAULT_REGISTERS
        .chunks(4)
        .zip(regs.chunks(4))
    {
        let line: Vec<String> = names
            .iter()
            .zip(values)
            .map(|(n, v)| format!("{n} {v:016x}"))
            .collect();
        let _ = writeln!(e, "[andruna-linker]   fault {}", line.join(" "));
    }
}

/// Tells who closed a standard descriptor of an app (issue 81: the app's
/// next socket got number 0, and fdsan ended it without naming the closer).
fn standard_closed(r: &andruna_lx::fd_history::Record) {
    static TOLD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if TOLD.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 4 {
        return;
    }
    let mut e = std::io::stderr().lock();
    let _ = writeln!(
        e,
        "[andruna-linker] standard descriptor {} ({}) was closed by thread {}",
        r.fd, r.kind, r.tid
    );
    for pc in &r.stack {
        let _ = writeln!(e, "[andruna-linker]   at {}", describe_frame(*pc));
    }
}

/// What the process did with descriptor `fd` lately. Its lines are no
/// `#n` frames: they are not the stack of the crash.
fn write_fd_history(e: &mut impl std::io::Write, fd: i32) {
    let all = andruna_lx::fd_history::of(fd);
    if all.is_empty() {
        let _ = writeln!(e, "[andruna-linker]   descriptor {fd}: no history");
    }
    for r in all.iter().rev().take(8).rev() {
        let _ = writeln!(
            e,
            "[andruna-linker]   descriptor {fd}: {} {:.3} s before by thread {} ({})",
            r.op.word(),
            r.age().as_secs_f64(),
            r.tid,
            r.kind
        );
        for pc in &r.stack {
            let _ = writeln!(e, "[andruna-linker]     at {pc:#x} {}", describe_frame(*pc));
        }
    }
}

/// The descriptor of the last fdsan error (-1: none).
static FDSAN_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Takes a message of the guest's log: an fdsan error names the descriptor
/// whose history the abort report that follows should have.
pub(crate) fn note_log(message: &str) {
    if let Some(fd) = fdsan_descriptor(message) {
        FDSAN_FD.store(fd, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The descriptor an fdsan message is about: `fdsan: attempted to close
/// file descriptor 5, expected ...`, `fdsan: failed to exchange ownership
/// of file descriptor: fd 0 is owned by ...`.
fn fdsan_descriptor(message: &str) -> Option<i32> {
    let m = message.strip_prefix("fdsan: ")?;
    let (_, m) = m.split_once("file descriptor")?;
    let m = m.trim_start_matches(": fd").trim_start();
    let end = m.find(|c: char| !c.is_ascii_digit()).unwrap_or(m.len());
    m[..end].parse().ok()
}

/// Reports a failed allocation of the host's: the size asked for, the
/// memory state and the stack. The caller still fails as it would. At most
/// three times, since a caller may try again; not while it is already
/// reporting one, since a report allocates too.
pub fn no_memory(size: usize) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    static COUNT: AtomicU32 = AtomicU32::new(0);
    if COUNT.load(Ordering::Relaxed) >= 3 || BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    COUNT.fetch_add(1, Ordering::Relaxed);
    let mut e = std::io::stderr().lock();
    let _ = writeln!(
        e,
        "[andruna-linker] out of memory: {size} bytes asked for on thread {}",
        andruna_lx::process::gettid()
    );
    write_memory(&mut e);
    write_frames(&mut e, &stack::walk(stack::Regs::here()));
    drop(e);
    BUSY.store(false, Ordering::SeqCst);
}

/// The C runtime's `abort()` in host code (an uncaught C++ exception of
/// the translator, a failed assertion of a library). It ends the process
/// with a fast fail, which no handler in the process sees and which says
/// nothing about where; its SIGABRT handler runs before that.
mod host_abort {
    const SIGABRT: i32 = 22;

    unsafe extern "C" {
        fn signal(sig: i32, handler: unsafe extern "C" fn(i32)) -> usize;
    }

    pub fn install() {
        // SAFETY: the C runtime's `signal` with a handler that stays.
        unsafe { signal(SIGABRT, on_abort) };
    }

    unsafe extern "C" fn on_abort(_: i32) {
        let _ = std::panic::catch_unwind(super::host_abort_report);
        // As Linux would end it, not with the fast fail's status.
        andruna_lx::signal::end_process(andruna_lx::linux::signal::SIGABRT)
    }
}

fn host_abort_report() {
    if std::env::var_os("ANDRUNA_NO_CRASH_REPORT").is_some() {
        return;
    }
    let frames = stack::walk(stack::Regs::here());
    let mut e = std::io::stderr().lock();
    let _ = writeln!(
        e,
        "[andruna-linker] host abort (signal 6) on thread {}",
        thread()
    );
    write_frames(&mut e, &frames);
    write_memory(&mut e);
}

/// The last-chance filter: a fault no handler took (neither a guest signal
/// handler, which lx runs first, nor a structured exception handler of the
/// host code). Without it Windows Error Reporting holds the process for
/// seconds and it ends with the raw exception code, with nothing said about
/// where. A guest fault whose signal has its default action never gets
/// here (lx ends the process with the crash report first); what does is a
/// fault in host code, such as lx reading a structure through a bad guest
/// pointer. It is reported ([`host_fault_report`], also without
/// `ANDRUNA_TRACE`) and the process ends as Linux would end it: by the
/// signal of the fault.
unsafe extern "system" fn last_chance(info: *const EXCEPTION_POINTERS) -> i32 {
    if info.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: the system passes valid records for the filter's duration.
    let (rec, ctx) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    match fault_signal(rec.ExceptionCode.0 as u32) {
        Some(sig) => end_by_host_fault(sig, rec, ctx),
        None => EXCEPTION_CONTINUE_SEARCH,
    }
}

/// The signal Linux sends for the fault Windows reports with `code`.
fn fault_signal(code: u32) -> Option<i32> {
    use andruna_lx::linux::signal::{SIGFPE, SIGILL, SIGSEGV};
    match code {
        0xC000_0005 | 0xC000_00FD => Some(SIGSEGV),
        0xC000_001D | 0xC000_0096 => Some(SIGILL),
        0xC000_0094 => Some(SIGFPE),
        _ => None,
    }
}

/// Reports a fault in host code that nothing handles and ends the process
/// by its signal.
fn end_by_host_fault(
    sig: i32,
    rec: &windows::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD,
    ctx: &windows::Win32::System::Diagnostics::Debug::CONTEXT,
) -> ! {
    if std::env::var_os("ANDRUNA_NO_CRASH_REPORT").is_none() {
        host_fault_report(rec, ctx);
    }
    andruna_lx::signal::terminate(sig)
}

/// Code built for Linux keeps the instruction cache coherent itself
/// (compiler-rt's `__clear_cache`, which the JIT calls: `mrs Xt, ctr_el0`,
/// then `dc cvau` and `ic ivau` per line). Linux allows these at EL0;
/// Windows traps `mrs ctr_el0` as an illegal instruction (S1 round 4).
/// They are emulated: `CTR_EL0` reads as 64-byte data and instruction
/// lines with IDC and DIC clear (so callers do both maintenance steps), and
/// the maintenance operations, should they trap too, become
/// `FlushInstructionCache` of their line. Any other instruction is left to
/// the signal path (`SIGILL`).
#[cfg(target_arch = "aarch64")]
fn emulate_cache_op(ctx: &mut windows::Win32::System::Diagnostics::Debug::CONTEXT) -> bool {
    use windows::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the faulting instruction was fetched for execution, so its
    // word is mapped and readable.
    let insn = unsafe { (ctx.Pc as *const u32).read_volatile() };
    let rt = (insn & 31) as usize;
    // SAFETY: the X array view of the ARM64 context's register union.
    let x = unsafe { &mut ctx.Anonymous.X };
    match insn & !31 {
        // mrs Xt, ctr_el0. DminLine = IminLine = 4 (16 words), CWG = ERG
        // = 4, L1Ip = PIPT.
        0xD53B_0020 => {
            if rt != 31 {
                x[rt] = 0x8444_c004;
            }
        }
        // dc cvau, Xt / ic ivau, Xt
        0xD50B_7B20 | 0xD50B_7520 => {
            let a = if rt == 31 { 0 } else { x[rt] & !63 };
            // SAFETY: flushes a range of this process's address space.
            let _ = unsafe { FlushInstructionCache(GetCurrentProcess(), Some(a as *const _), 64) };
        }
        _ => return false,
    }
    ctx.Pc += 4;
    true
}

/// Function symbols of `.symtab` (not loaded at run time; read from the
/// file), sorted by address, for crash reports.
pub fn read_symtab(path: &Path) -> Symbols {
    use crate::elf::*;
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut fh) = std::fs::File::open(path) else {
        return Symbols::default();
    };
    let mut read_at = |off: u64, len: usize| -> Option<Vec<u8>> {
        if len > 256 << 20 {
            return None;
        }
        let mut v = vec![0u8; len];
        fh.seek(SeekFrom::Start(off)).ok()?;
        fh.read_exact(&mut v).ok()?;
        Some(v)
    };
    let Some(head) = read_at(0, 64) else {
        return Symbols::default();
    };
    let Some(eh) = read_at_t::<Ehdr>(&head, 0) else {
        return Symbols::default();
    };
    if eh.e_shoff == 0 || eh.e_shentsize as usize != 64 {
        return Symbols::default();
    }
    let Some(sh) = read_at(eh.e_shoff, eh.e_shnum as usize * 64) else {
        return Symbols::default();
    };
    let shdr = |i: usize| read_at_t::<Shdr>(&sh, (i * 64) as u64);
    let mut out = Symbols::default();
    for i in 0..eh.e_shnum as usize {
        let Some(s) = shdr(i) else { break };
        if s.sh_type != SHT_SYMTAB {
            continue;
        }
        let Some(strs) = shdr(s.sh_link as usize) else {
            continue;
        };
        let (Some(syms), Some(names)) = (
            read_at(s.sh_offset, s.sh_size as usize),
            read_at(strs.sh_offset, strs.sh_size as usize),
        ) else {
            continue;
        };
        for k in 0..syms.len() / 24 {
            let Some(sym) = read_at_t::<Sym>(&syms, (k * 24) as u64) else {
                break;
            };
            if sym.kind() != STT_FUNC || sym.st_value == 0 {
                continue;
            }
            let so = sym.st_name as usize;
            if so >= names.len() {
                continue;
            }
            let end = names[so..].iter().position(|&b| b == 0).unwrap_or(0);
            out.push(
                sym.st_value,
                sym.st_size,
                &String::from_utf8_lossy(&names[so..so + end]),
            );
        }
    }
    out.finish();
    out
}

fn read_at_t<T: Copy>(b: &[u8], off: u64) -> Option<T> {
    crate::elf::read_at(b, off)
}

/// Host frames of a crash report: the PE image an address lies in, with
/// its CodeView id (the key of its debug information in the symbol
/// archive) and the offset in it.
mod host_image {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };

    /// `host <file name>+<offset> pdb-id=<id> path=<file>` for an address
    /// in a mapped PE image (`pdb-id=none` when it has no CodeView record).
    pub fn describe(addr: u64) -> Option<String> {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries the address space only.
        let n = unsafe { VirtualQuery(Some(addr as *const _), &mut mbi, size_of_val(&mbi)) };
        if n == 0 || mbi.State != MEM_COMMIT || mbi.Type != MEM_IMAGE {
            return None;
        }
        let base = mbi.AllocationBase as u64;
        let read = |off: u64, len: usize| -> Option<Vec<u8>> {
            let mut v = vec![0u8; len];
            // SAFETY: `base` is the start of a committed image mapping (the
            // allocation the address lies in). `codeview_id` reads its
            // headers, then only offsets inside SizeOfImage: the debug
            // directory and the CodeView record, in read-only data, which
            // stay mapped while code of the image is on the stack.
            unsafe {
                core::ptr::copy_nonoverlapping((base + off) as *const u8, v.as_mut_ptr(), len);
            }
            Some(v)
        };
        let (size, id) = codeview_id(read)?;
        if addr >= base + size {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        // SAFETY: `base` is a loaded module's handle; the buffer is ours.
        // GetModuleFileNameW takes the loader lock: a fault while another
        // thread holds it would block this report, which only runs when
        // the process is being ended anyway.
        let len = unsafe { GetModuleFileNameW(Some(HMODULE(base as *mut _)), &mut buf) } as usize;
        let path = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        let name = path.rsplit(['\\', '/']).next().unwrap_or("?").to_string();
        Some(format!(
            "host {name}+{:#x} pdb-id={} path={path}",
            addr - base,
            id.as_deref().unwrap_or("none")
        ))
    }

    /// SizeOfImage and the CodeView id (the `GUID` in hex as the Windows
    /// symbol store writes it, then the age) of a PE32+ image whose bytes
    /// at an offset (an RVA) `read` returns.
    pub fn codeview_id(
        read: impl Fn(u64, usize) -> Option<Vec<u8>>,
    ) -> Option<(u64, Option<String>)> {
        let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_at = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let dos = read(0, 64)?;
        if &dos[..2] != b"MZ" {
            return None;
        }
        // The PE and optional headers lie in the first page.
        let pe = u32_at(&dos, 0x3c) as u64;
        if pe > 4096 - 24 - 240 {
            return None;
        }
        let h = read(pe, 24 + 240)?;
        if &h[..4] != b"PE\0\0" || u16_at(&h, 24) != 0x20b {
            return None;
        }
        let opt = 24;
        let size = u32_at(&h, opt + 56) as u64;
        if u32_at(&h, opt + 108) <= 6 {
            return Some((size, None));
        }
        // Data directory 6: the debug directory.
        let (dir, dir_size) = (
            u32_at(&h, opt + 112 + 48) as u64,
            u32_at(&h, opt + 112 + 52) as u64,
        );
        let inside = |off: u64, len: u64| off.checked_add(len).is_some_and(|e| e <= size);
        if dir == 0 || !inside(dir, dir_size) || dir_size > 28 * 64 {
            return Some((size, None));
        }
        let entries = read(dir, dir_size as usize)?;
        for e in entries.chunks_exact(28) {
            let (ty, len, rva) = (u32_at(e, 12), u32_at(e, 16) as u64, u32_at(e, 20) as u64);
            if ty != 2 || len < 24 || rva == 0 || !inside(rva, 24) {
                continue;
            }
            let cv = read(rva, 24)?;
            if &cv[..4] != b"RSDS" {
                continue;
            }
            let guid: [u8; 16] = cv[4..20].try_into().ok()?;
            return Some((size, Some(format_id(guid, u32_at(&cv, 20)))));
        }
        Some((size, None))
    }

    /// A `GUID` and age as the Windows symbol store names them:
    /// `{441CAB18-74B5-EDE9-4C4C-44205044422E}` with age 1 is
    /// `441CAB1874B5EDE94C4C44205044422E1`.
    pub fn format_id(g: [u8; 16], age: u32) -> String {
        let mut s = format!(
            "{:08X}{:04X}{:04X}",
            u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
            u16::from_le_bytes([g[4], g[5]]),
            u16::from_le_bytes([g[6], g[7]])
        );
        for b in &g[8..] {
            s.push_str(&format!("{b:02X}"));
        }
        s.push_str(&format!("{age:X}"));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lookup of the sorted `(start, size, name)` list the compact
    /// table replaced, for comparison.
    fn old_lookup(v: &[(u64, u64, String)], off: u64) -> Option<String> {
        let i = v.partition_point(|s| s.0 <= off);
        i.checked_sub(1)
            .and_then(|i| v.get(i))
            .filter(|s| off < s.0 + s.1.max(1))
            .map(|s| format!(" ({}+{:#x})", s.2, off - s.0))
    }

    #[test]
    fn compact_symbols_answer_as_the_sorted_list_did() {
        let raw: Vec<(u64, u64, &str)> = vec![
            (0x2000, 0x40, "b"),
            (0x1000, 0x100, "a"),
            (0x2000, 0x40, "a_alias"),
            (0x2000, 0x10, "short"),
            (0x3000, 0, "sized_zero"),
            (0x1080, 0x20, "inner"),
            (0x5000, 0x10, "z\u{e9}"),
        ];
        let mut c = Symbols::default();
        for (a, b, n) in &raw {
            c.push(*a, *b, n);
        }
        c.finish();
        let mut old: Vec<(u64, u64, String)> = raw
            .iter()
            .map(|(a, b, n)| (*a, *b, n.to_string()))
            .collect();
        old.sort();
        assert_eq!(c.len(), old.len());
        for (i, o) in old.iter().enumerate() {
            assert_eq!(c.get(i), Some((o.0, o.1, o.2.as_str())));
        }
        for off in (0..0x6000u64).step_by(4).chain([0x3000, 0x3001, 0x2040]) {
            let new = c
                .containing(off)
                .map(|(start, name)| format!(" ({}+{:#x})", name, off - start));
            assert_eq!(new, old_lookup(&old, off), "at {off:#x}");
        }
    }

    #[test]
    fn windows_statuses_are_told_from_addresses() {
        assert!(is_windows_status(0xffff_ffff_c000_0005));
        assert!(is_windows_status(0xffff_ffff_c000_1005));
        assert!(!is_windows_status(0xc000_0005));
        assert!(!is_windows_status(0xffff_ffff_ffff_fff4));
        assert!(!is_windows_status(0));
    }

    #[test]
    fn fdsan_messages_name_their_descriptor() {
        for (m, fd) in [
            (
                "fdsan: failed to exchange ownership of file descriptor: fd 0 is owned by \
                 SocketImpl 0x3f99569, was expected to be unowned",
                Some(0),
            ),
            (
                "fdsan: attempted to close file descriptor 57, expected to be unowned, \
                 actually owned by unique_fd 0x7ffe",
                Some(57),
            ),
            ("fdsan: something else", None),
            ("file descriptor 3", None),
        ] {
            assert_eq!(fdsan_descriptor(m), fd, "{m}");
        }
    }

    #[test]
    fn finds_the_gnu_build_id_note() {
        let mut notes = Vec::new();
        // An unrelated note first (name "Android", type 1).
        notes.extend_from_slice(&8u32.to_le_bytes());
        notes.extend_from_slice(&4u32.to_le_bytes());
        notes.extend_from_slice(&1u32.to_le_bytes());
        notes.extend_from_slice(b"Android\0");
        notes.extend_from_slice(&26u32.to_le_bytes());
        notes.extend_from_slice(&4u32.to_le_bytes());
        notes.extend_from_slice(&20u32.to_le_bytes());
        notes.extend_from_slice(&3u32.to_le_bytes());
        notes.extend_from_slice(b"GNU\0");
        let id: Vec<u8> = (1..=20).collect();
        notes.extend_from_slice(&id);
        assert_eq!(gnu_build_id(&notes), Some(&id[..]));
        assert_eq!(hex(&id[..3]), "010203");
        // Truncated: no id rather than a wrong one.
        assert_eq!(gnu_build_id(&notes[..notes.len() - 1]), None);
        assert_eq!(gnu_build_id(&[]), None);
    }

    #[test]
    fn codeview_id_of_a_pe_image() {
        let mut img = vec![0u8; 0x400];
        img[..2].copy_from_slice(b"MZ");
        img[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        img[0x80..0x84].copy_from_slice(b"PE\0\0");
        let opt = 0x80 + 24;
        img[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        img[opt + 56..opt + 60].copy_from_slice(&0x400u32.to_le_bytes());
        img[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        img[opt + 160..opt + 164].copy_from_slice(&0x300u32.to_le_bytes());
        img[opt + 164..opt + 168].copy_from_slice(&28u32.to_le_bytes());
        img[0x300 + 12..0x300 + 16].copy_from_slice(&2u32.to_le_bytes());
        img[0x300 + 16..0x300 + 20].copy_from_slice(&25u32.to_le_bytes());
        img[0x300 + 20..0x300 + 24].copy_from_slice(&0x340u32.to_le_bytes());
        img[0x340..0x344].copy_from_slice(b"RSDS");
        let guid = [
            0x18, 0xAB, 0x1C, 0x44, 0xB5, 0x74, 0xE9, 0xED, 0x4C, 0x4C, 0x44, 0x20, 0x50, 0x44,
            0x42, 0x2E,
        ];
        img[0x344..0x354].copy_from_slice(&guid);
        img[0x354..0x358].copy_from_slice(&1u32.to_le_bytes());
        let read = |off: u64, len: usize| {
            img.get(off as usize..off as usize + len)
                .map(<[u8]>::to_vec)
        };
        assert_eq!(
            host_image::codeview_id(read),
            Some((0x400, Some("441CAB1874B5EDE94C4C44205044422E1".to_string())))
        );
    }

    #[test]
    fn frames_in_host_images() {
        let addr = frames_in_host_images as fn() as usize as u64;
        let d = host_image::describe(addr).unwrap();
        assert!(d.starts_with("host "), "{d}");
        assert!(d.contains(" pdb-id="), "{d}");
        assert!(d.contains(" path="), "{d}");
        assert_eq!(describe_frame(8), "(host)");
    }

    /// The fault an abort followed: where, the address, the code at the
    /// instruction and every register, on lines the crash report keeps
    /// (indented under the abort's).
    #[test]
    fn fault_note_shows_the_operation() {
        let pc = fault_note_shows_the_operation as usize as u64;
        let mut regs = [0u64; 16];
        regs[0] = 1;
        regs[5] = 0xdead;
        let f = andruna_lx::signal::FaultNote {
            sig: andruna_lx::linux::signal::SIGSEGV,
            code: 1,
            addr: 0,
            write: false,
            pc,
            regs,
            at: std::time::Instant::now(),
            handled: false,
        };
        let mut out = Vec::new();
        write_fault_where(&mut out, &f);
        write_fault_detail(&mut out, &f);
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines[0].starts_with("[andruna-linker]   after a fault the app's handler took "),
            "{text}"
        );
        assert!(
            lines[0].contains(&format!("signal 11 code 1 at {pc:#x} ")),
            "{text}"
        );
        assert!(lines[0].ends_with("read from address 0x0"), "{text}");
        // The code of this function is readable: 16 bytes.
        let code = lines[1]
            .strip_prefix("[andruna-linker]   fault code: ")
            .expect(&text);
        assert_eq!(code.split(' ').count(), 16, "{text}");
        // 16 registers, four a line, after the code.
        assert_eq!(lines.len(), 2 + 4, "{text}");
        let r = andruna_lx::signal::FAULT_REGISTERS;
        assert!(
            lines[2].contains(&format!("fault {} 0000000000000001", r[0])),
            "{text}"
        );
        assert!(
            lines[3].contains(&format!("{} 000000000000dead", r[5])),
            "{text}"
        );
    }
}
