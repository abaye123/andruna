//! File mappings: section views of the file where Windows allows them,
//! copies where it does not.
//!
//! # Views
//!
//! A file mapping is a view of a section of the file
//! ([`crate::sys::section`]) when its address and its file offset are equal
//! modulo 64 KiB, which Windows requires of views: the view then starts on
//! the 64 KiB block below the mapping, and the pages of that block before
//! the mapping are *hidden* view pages (inaccessible, unmapped for Linux).
//! lx chooses such an address for every mapping without `MAP_FIXED`, so
//! only fixed mappings at other addresses, or whose 64 KiB block before
//! them is in use, fall back to copies. Semantics are Linux's:
//!
//! - `MAP_SHARED`: the pages are the file's, coherent with `read`, `write`
//!   and every other mapping of the file in any process; `msync` starts or
//!   (`MS_SYNC`) completes writing them.
//! - `MAP_PRIVATE`: copy-on-write. Pages not written yet show later changes
//!   to the file, as on Linux; written pages are the process's own.
//!   `madvise(MADV_DONTNEED)` gives a written page the file's contents
//!   again.
//! - The last page is zero past the end of the file; pages wholly past it
//!   raise `SIGBUS`.
//!
//! # Copies
//!
//! Otherwise the mapping is private memory filled from the file when it is
//! made (`pread`). For `MAP_PRIVATE` this differs from Linux only in that
//! later changes to the file are never seen (Linux leaves that
//! unspecified). For `MAP_SHARED` the copy is written back to the file on
//! `msync`, `munmap` and process exit ([`sync_all`]), and changes made to
//! the file in other ways are not seen: this is the one place where a
//! shared mapping is not coherent with the file.
//!
//! A private view is made from a section with execute access whenever the
//! file can be opened for execute (`PAGE_EXECUTE_WRITECOPY`), whatever the
//! mapping's protection: unwritten pages of a private mapping are the
//! file's pages, shared with every other process that maps the file, and
//! stay so when the mapping is made executable. ELF objects
//! (andruna-linker) and compiled app code rely on this.
//!
//! A view becomes copies (its Linux mappings keep their contents) when a
//! fixed mapping needs one of its hidden pages, when a view whose section
//! has no execute access (a shared mapping, or a file that cannot be
//! opened for execute) is made executable, and when the file is truncated
//! below it (Windows refuses to truncate a mapped file; the pages past the
//! new end of the file then stay readable instead of raising `SIGBUS`).

use std::sync::Arc;

use windows::Win32::System::Memory::{
    PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
};

use super::*;
use crate::fs::file::RegularFile;
use crate::linux::fcntl::O_RDWR;
use crate::sys::section;
use crate::util::UserBuf;

/// Maps `len` bytes of `file` from `off` (see the module documentation),
/// after unmapping `[gap, addr)` when `gap` is given
/// ([`super::mmap_fixed_after_gap`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn map(
    file: Arc<OpenFile>,
    gap: Option<usize>,
    addr: usize,
    len: usize,
    prot: u32,
    flags: u32,
    off: u64,
    shared: bool,
) -> SysResult<usize> {
    if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC | PROT_SEM) != 0 {
        return Err(Errno::EINVAL);
    }
    let len_p = match page_round_up(len) {
        Some(0) | None => return Err(Errno::EINVAL),
        Some(l) if l > USER_END => return Err(Errno::ENOMEM),
        Some(l) => l,
    };
    let size = mapped_size(&file)?;
    let data = if off < size {
        (size - off).min(len_p as u64) as usize
    } else {
        0
    };
    let rf = Backing::of(&file);
    let ident = rf
        .as_ref()
        .and_then(|r| r.identity().ok())
        .unwrap_or((0, 0));
    let no_write = shared && file.access() != O_RDWR;
    // A private view of a file is made from a section with execute access
    // whenever the file can be opened for execute, so that it can be made
    // executable later without becoming a copy (ART maps compiled code,
    // then makes it executable; an ELF page two segments share takes both
    // protections). Made before the address-space lock is taken.
    let exec_sec = match &rf {
        Some(b @ Backing::File(_)) if !shared && data > 0 => b.section(false, false, true).ok(),
        _ => None,
    };
    let mut s = lock(&SPACE);
    if let Some(g) = gap.filter(|g| *g < addr) {
        s.munmap(g, addr - g)?;
    }
    let id = s.next_file;
    s.next_file = s.next_file.wrapping_add(1).max(1);
    s.files.insert(
        id,
        FileMap {
            file: file.clone(),
            addr0: 0,
            off0: off,
            shared,
            ident,
        },
    );
    let m = Request {
        id,
        addr,
        len: len_p,
        data,
        prot,
        flags,
        off,
        shared,
        no_write,
        exec_sec: exec_sec.as_ref(),
    };
    let r = match rf.filter(|_| data > 0) {
        Some(rf) => match s.map_view(&rf, &m) {
            Some(r) => r,
            None => match s.map_split(&file, &rf, &m) {
                Some(r) => r,
                None => s.map_copy(&file, &m),
            },
        },
        None => s.map_copy(&file, &m),
    };
    match r {
        Ok(start) => {
            let fm = s.files.get_mut(&id).expect("file registered");
            fm.addr0 = start;
            Ok(start)
        }
        Err(e) => {
            s.forget_files(vec![id]);
            Err(e)
        }
    }
}

/// The bytes a mapping of `file` can show: the file's size, or a shared
/// memory object's (an ashmem descriptor's `stat` reports a device).
fn mapped_size(file: &OpenFile) -> SysResult<u64> {
    if let Some(s) = file.downcast::<crate::shm::Shm>() {
        return Ok(s.size());
    }
    Ok(u64::try_from(file.stat()?.size).unwrap_or(0))
}

/// What a view can be made of: a file, or a shared memory object
/// ([`crate::shm`]).
enum Backing<'a> {
    File(&'a RegularFile),
    Shm(&'a crate::shm::Shm),
}

impl<'a> Backing<'a> {
    fn of(file: &'a OpenFile) -> Option<Self> {
        if let Some(r) = file.downcast::<RegularFile>() {
            Some(Self::File(r))
        } else {
            file.downcast::<crate::shm::Shm>().map(Self::Shm)
        }
    }

    fn identity(&self) -> SysResult<(u64, u64)> {
        match self {
            Self::File(r) => r.identity(),
            Self::Shm(s) => Ok(s.identity()),
        }
    }

    /// A section for a view. A shared memory object has one section, whose
    /// maximum protection allows every view.
    fn section(
        &self,
        shared: bool,
        writable: bool,
        exec: bool,
    ) -> SysResult<crate::sys::OwnedHandle> {
        match self {
            Self::File(r) => r.section(shared, writable, exec),
            Self::Shm(s) => s.section(),
        }
    }

    fn write_back(&self, buf: UserBuf, off: u64) -> SysResult<usize> {
        match self {
            Self::File(r) => r.write_back(buf, off),
            Self::Shm(s) => s.write_back(buf, off),
        }
    }
}

/// Adjacent Linux mappings of a view: start, end and their spans.
type Group = (usize, usize, Vec<(usize, Span)>);

/// One file mapping request (page-rounded length, `data` bytes of file).
struct Request<'a> {
    id: u32,
    addr: usize,
    len: usize,
    data: usize,
    prot: u32,
    flags: u32,
    off: u64,
    shared: bool,
    no_write: bool,
    /// A private mapping's section with execute access, if the file could
    /// be opened for execute.
    exec_sec: Option<&'a crate::sys::OwnedHandle>,
}

impl AddressSpace {
    /// Maps `m` as a view of `rf`'s file. `None` when Windows cannot (the
    /// caller makes a copy), `Some(Err)` for errors Linux reports.
    fn map_view(&mut self, rf: &Backing, m: &Request) -> Option<SysResult<usize>> {
        let delta = (m.off % GRANULARITY as u64) as usize;
        let voff = m.off - delta as u64;
        let data_p = page_round_up(m.data)?;
        let view_len = delta + m.data;
        let view_p = delta + data_p;
        let fixed = m.flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
        let (v, a) = if fixed {
            let end = match check_fixed(m.addr, m.len) {
                Ok(e) => e,
                Err(e) => return Some(Err(e)),
            };
            if m.addr % GRANULARITY != delta || m.addr - delta < MIN_ADDR {
                return None;
            }
            let noreplace = m.flags & MAP_FIXED_NOREPLACE != 0;
            if let Err(e) = self.prepare_fixed(m.addr, end, noreplace) {
                return Some(Err(e));
            }
            let v = m.addr - delta;
            // The whole view range must be free placeholders of one
            // reservation.
            let r = self.reservations.range(..=v).next_back()?;
            if *r.1 < v + view_p {
                return None;
            }
            let ok = self
                .pieces(v, v + view_p)
                .iter()
                .all(|p| matches!(p, Piece::Own { kind, .. } if kind.is_placeholder()));
            if !ok {
                return None;
            }
            (v, m.addr)
        } else if let Some(v) = self.hinted_view(m.addr, delta, m.len) {
            // A hint is used when the range is free, as on Linux (ART
            // probes for free low addresses and retries until a mapping
            // lands at its hint).
            (v, v + delta)
        } else {
            let need = delta + m.len;
            let v = match self.find_free(need, GRANULARITY) {
                Some(v) => v,
                None => match self.new_reservation(None, need.next_multiple_of(GRANULARITY)) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                },
            };
            (v, v + delta)
        };
        let writable = m.shared && !m.no_write;
        let owned;
        let (sec, exec) = match m.exec_sec {
            Some(sec) => (sec, true),
            None => {
                let exec = m.prot & PROT_EXEC != 0;
                let Ok(sec) = rf.section(m.shared, writable, exec) else {
                    if !fixed {
                        self.collect_reservations(v, v + delta + m.len);
                    }
                    return None;
                };
                owned = sec;
                (&owned, exec)
            }
        };
        let max = match (m.shared, writable, exec) {
            (false, _, false) => PAGE_WRITECOPY,
            (false, _, true) => PAGE_EXECUTE_WRITECOPY,
            (true, false, false) => PAGE_READONLY,
            (true, false, true) => PAGE_EXECUTE_READ,
            (true, true, false) => PAGE_READWRITE,
            (true, true, true) => PAGE_EXECUTE_READWRITE,
        };
        let r = (|| -> SysResult<()> {
            self.split_at(v)?;
            self.split_at(v + view_p)?;
            if self.spans.range(v..v + view_p).count() > 1 {
                section::coalesce(v, view_p)?;
                self.replace_with_placeholder(v, v + view_p);
            }
            section::map(sec, v, voff, view_len, max)
        })();
        if r.is_err() {
            if !fixed {
                self.collect_reservations(v, v + delta + m.len);
            }
            return None;
        }
        let mk = |hidden: bool, prot: u32| Kind::View {
            view: v,
            prot,
            file: m.id,
            hidden,
            dirty: !m.shared && prot & PROT_WRITE != 0,
            no_write: m.no_write,
            no_exec: !exec,
        };
        self.spans.remove(&v);
        if delta > 0 {
            let _ = os::protect(v, delta, PAGE_NOACCESS);
            self.spans.insert(
                v,
                Span {
                    end: a,
                    kind: mk(true, PROT_NONE),
                },
            );
        }
        self.spans.insert(
            a,
            Span {
                end: a + data_p,
                kind: mk(false, m.prot),
            },
        );
        self.views.insert(v, v + view_p);
        let want = view_protection(m.prot, m.shared);
        if want != max
            && let Err(e) = os::protect(a, data_p, want)
        {
            return Some(Err(e));
        }
        if m.len > data_p
            && let Err(e) =
                self.map_placeholders(a + data_p, a + m.len, m.prot, Src::PastEof(m.id), false)
        {
            return Some(Err(e));
        }
        Some(Ok(a))
    }

    /// A fixed private mapping whose address agrees with its file offset
    /// modulo 64 KiB, but whose first 64 KiB block is in use (for example
    /// by the previous segment of an ELF or oat file): the part up to the
    /// next 64 KiB boundary is a copy, the rest a view. `None` when the
    /// mapping does not qualify or the view cannot be made (nothing
    /// changed).
    fn map_split(
        &mut self,
        file: &OpenFile,
        rf: &Backing,
        m: &Request,
    ) -> Option<SysResult<usize>> {
        let fixed = m.flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
        if m.shared || !fixed || m.addr % GRANULARITY != (m.off % GRANULARITY as u64) as usize {
            return None;
        }
        let head = m.addr.next_multiple_of(GRANULARITY) - m.addr;
        if head == 0 || head >= m.len || head >= m.data {
            return None;
        }
        let tail = Request {
            id: m.id,
            addr: m.addr + head,
            len: m.len - head,
            data: m.data - head,
            prot: m.prot,
            flags: m.flags,
            off: m.off + head as u64,
            shared: false,
            no_write: m.no_write,
            exec_sec: m.exec_sec,
        };
        match self.map_view(rf, &tail)? {
            Ok(_) => {}
            Err(e) => return Some(Err(e)),
        }
        let first = Request {
            id: m.id,
            addr: m.addr,
            len: head,
            data: head,
            prot: m.prot,
            flags: m.flags,
            off: m.off,
            shared: false,
            no_write: m.no_write,
            exec_sec: m.exec_sec,
        };
        Some(self.map_copy(file, &first).inspect_err(|_| {
            let _ = self.unmap_range(tail.addr, tail.addr + tail.len);
        }))
    }

    /// Maps `m` as private memory filled from the file.
    fn map_copy(&mut self, file: &OpenFile, m: &Request) -> SysResult<usize> {
        let fixed = m.flags & (MAP_FIXED | MAP_FIXED_NOREPLACE);
        let rw = PROT_READ | PROT_WRITE;
        let start = self.map_private(m.addr, m.len, rw, fixed, Src::Copy(m.id), false)?;
        let data_p = page_round_up(m.data).unwrap_or(m.len);
        let mut done = 0usize;
        while done < m.data {
            // SAFETY: the new mapping is writable and nothing else refers
            // to it yet.
            let buf = unsafe { UserBuf::new((start + done) as *mut u8, m.data - done) };
            match file.pread(buf, (m.off + done as u64) as i64) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(e) => {
                    let _ = self.unmap_range(start, start + m.len);
                    self.collect_reservations(start, start + m.len);
                    return Err(e);
                }
            }
        }
        if m.len > data_p {
            let (s, e) = (start + data_p, start + m.len);
            self.split_at(s)?;
            os::decommit(s, e - s)?;
            self.update(s, e, |k| {
                if let Kind::Mapped { committed, src, .. } = k {
                    *committed = false;
                    *src = Src::PastEof(m.id);
                }
            });
        }
        if m.prot != rw {
            self.mprotect(start, m.len, m.prot)?;
        }
        if m.no_write {
            self.set_no_write(start, start + m.len);
        }
        Ok(start)
    }

    /// Writes the pages `[start, end)` of a shared file copy back to the
    /// file (the part inside the file; a mapping never extends a file).
    pub(super) fn write_back(&self, start: usize, end: usize, id: u32) {
        let Some(fm) = self.files.get(&id) else {
            return;
        };
        if !fm.shared || fm.file.access() != O_RDWR {
            return;
        }
        let Some(rf) = Backing::of(&fm.file) else {
            return;
        };
        let size = mapped_size(&fm.file).unwrap_or(0);
        let off = fm.offset(start);
        if off >= size {
            return;
        }
        let n = ((size - off) as usize).min(end - start);
        // SAFETY: the pages are an lx mapping; Windows reads them and
        // fails (nothing written) if they are not readable.
        let buf = unsafe { UserBuf::new(start as *mut u8, n) };
        let _ = rf.write_back(buf, off);
    }

    /// Fills `[start, end)` (writable) from the mapping's file; zero past
    /// the end of the file.
    fn refill(&self, start: usize, end: usize, id: u32) -> SysResult<()> {
        let fm = self.files.get(&id).ok_or(Errno::EINVAL)?;
        let mut done = 0usize;
        while done < end - start {
            // SAFETY: the caller made the range writable; it is an lx
            // mapping that nothing else refers to through Rust references.
            let buf = unsafe { UserBuf::new((start + done) as *mut u8, end - start - done) };
            match fm
                .file
                .pread(buf, (fm.offset(start) + done as u64) as i64)?
            {
                0 => break,
                n => done += n,
            }
        }
        // SAFETY: as above.
        unsafe { core::ptr::write_bytes((start + done) as *mut u8, 0, end - start - done) };
        Ok(())
    }

    /// `MADV_DONTNEED` on file pages: a private page gets the file's
    /// contents again; shared pages are the file's already (a shared copy
    /// is written back).
    pub(super) fn discard_file_pages(
        &mut self,
        start: usize,
        end: usize,
        kind: Kind,
    ) -> SysResult<()> {
        match kind {
            Kind::Mapped {
                src: Src::Copy(f),
                prot,
                ..
            } => {
                if self.files.get(&f).is_some_and(|fm| fm.shared) {
                    self.write_back(start, end, f);
                    return Ok(());
                }
                os::protect(start, end - start, PAGE_READWRITE)?;
                let r = self.refill(start, end, f);
                os::protect(start, end - start, page_protection(prot))?;
                r
            }
            Kind::View {
                file,
                prot,
                dirty: true,
                ..
            } if !self.files.get(&file).is_some_and(|fm| fm.shared) => {
                os::protect(start, end - start, PAGE_WRITECOPY)?;
                let r = self.refill(start, end, file);
                os::protect(start, end - start, view_protection(prot, false))?;
                r
            }
            _ => Ok(()),
        }
    }

    /// The view start for a mapping hinted at `addr` (`delta` bytes into
    /// its first 64 KiB block, `len` bytes): when the hint has the view's
    /// alignment and the range is free, its placeholders are prepared and
    /// the view start returned; `None` otherwise (nothing changed).
    fn hinted_view(&mut self, addr: usize, delta: usize, len: usize) -> Option<usize> {
        let hint = addr & !(PAGE_SIZE - 1);
        if hint == 0 || hint % GRANULARITY != delta {
            return None;
        }
        let v = hint.checked_sub(delta)?;
        let end = hint.checked_add(len)?;
        if v < MIN_ADDR || end > USER_END {
            return None;
        }
        self.prepare_fixed(v, end, true).ok()?;
        let one_reservation = self
            .reservations
            .range(..=v)
            .next_back()
            .is_some_and(|(_, e)| *e >= end);
        let free = self
            .pieces(v, end)
            .iter()
            .all(|p| matches!(p, Piece::Own { kind, .. } if kind.is_placeholder()));
        if !(one_reservation && free) {
            self.collect_reservations(v, end);
            return None;
        }
        Some(v)
    }

    /// Makes room for a fixed mapping of `[start, end)` over hidden pages
    /// of the shared view at `view` without copies: the view is unmapped
    /// and its Linux mappings are mapped again as smaller views of the
    /// same section, at the same addresses and offsets, outside the fixed
    /// range. The pages are the section's, so nothing is lost and every
    /// mapping stays coherent (ART's JIT code cache remaps the end of a
    /// shared memfd mapping this way). `false` (nothing changed) when the
    /// view is private or its mappings cannot be views on their own; the
    /// caller then makes copies.
    pub(super) fn split_shared_view(
        &mut self,
        view: usize,
        start: usize,
        end: usize,
    ) -> SysResult<bool> {
        let Some(&vend) = self.views.get(&view) else {
            return Ok(true);
        };
        let spans: Vec<(usize, Span)> = self
            .spans
            .range(view..vend)
            .map(|(k, s)| (*k, *s))
            .collect();
        let Some(file) = spans.iter().find_map(|(_, s)| s.kind.file()) else {
            return Ok(false);
        };
        let Some(fm) = self.files.get(&file) else {
            return Ok(false);
        };
        if !fm.shared {
            return Ok(false);
        }
        let (addr0, off0) = (fm.addr0, fm.off0);
        let Some(backing) = Backing::of(&fm.file) else {
            return Ok(false);
        };
        // Groups of adjacent Linux mappings, each to become one view
        // starting on the 64 KiB block below it.
        let mut groups: Vec<Group> = Vec::new();
        for (s, sp) in spans {
            let Kind::View { hidden, .. } = sp.kind else {
                return Ok(false);
            };
            if hidden {
                continue;
            }
            match groups.last_mut() {
                Some((_, ge, v)) if *ge == s => {
                    *ge = sp.end;
                    v.push((s, sp));
                }
                _ => groups.push((s, sp.end, vec![(s, sp)])),
            }
        }
        let mut prev_end = view;
        let mut plan = Vec::new();
        for (gs, ge, v) in groups {
            let vs = gs & !(GRANULARITY - 1);
            // Inside the old view, clear of the fixed range and of the
            // previous group.
            if vs < view.max(prev_end) || !(ge <= start || vs >= end) {
                return Ok(false);
            }
            let Some(off) = (off0 as i128 + vs as i128 - addr0 as i128).try_into().ok() else {
                return Ok(false);
            };
            prev_end = ge;
            plan.push((vs, gs, ge, off, v));
        }
        let (no_write, no_exec) = match self.spans.get(&plan.first().map_or(view, |p| p.1)) {
            Some(Span {
                kind: Kind::View {
                    no_write, no_exec, ..
                },
                ..
            }) => (*no_write, *no_exec),
            _ => (false, false),
        };
        let writable = !no_write;
        let exec = !no_exec;
        let sec = backing.section(true, writable, exec)?;
        let max = match (writable, exec) {
            (false, false) => PAGE_READONLY,
            (false, true) => PAGE_EXECUTE_READ,
            (true, false) => PAGE_READWRITE,
            (true, true) => PAGE_EXECUTE_READWRITE,
        };
        section::unmap(view)?;
        self.replace_with_placeholder(view, vend);
        self.views.remove(&view);
        for (vs, gs, ge, off, v) in plan {
            self.split_at(vs)?;
            self.split_at(ge)?;
            if self.spans.range(vs..ge).count() > 1 {
                section::coalesce(vs, ge - vs)?;
                self.replace_with_placeholder(vs, ge);
            }
            section::map(&sec, vs, off, ge - vs, max)?;
            self.spans.remove(&vs);
            if gs > vs {
                let _ = os::protect(vs, gs - vs, PAGE_NOACCESS);
                self.spans.insert(
                    vs,
                    Span {
                        end: gs,
                        kind: Kind::View {
                            view: vs,
                            prot: PROT_NONE,
                            file,
                            hidden: true,
                            dirty: false,
                            no_write,
                            no_exec,
                        },
                    },
                );
            }
            for (s, sp) in v {
                if let Kind::View { prot, .. } = sp.kind {
                    os::protect(s, sp.end - s, view_protection(prot, true))?;
                }
                let kind = match sp.kind {
                    Kind::View {
                        prot,
                        dirty,
                        no_write,
                        no_exec,
                        ..
                    } => Kind::View {
                        view: vs,
                        prot,
                        file,
                        hidden: false,
                        dirty,
                        no_write,
                        no_exec,
                    },
                    k => k,
                };
                self.spans.insert(s, Span { end: sp.end, kind });
            }
            self.views.insert(vs, ge);
        }
        Ok(true)
    }

    /// Turns the view at `view` into copies: each Linux mapping in it
    /// becomes private memory with the same contents, the hidden pages
    /// become placeholders.
    pub(super) fn materialize(&mut self, view: usize) -> SysResult<()> {
        let Some(&vend) = self.views.get(&view) else {
            return Ok(());
        };
        let spans: Vec<(usize, Span)> = self
            .spans
            .range(view..vend)
            .map(|(k, s)| (*k, *s))
            .collect();
        let mut saved = Vec::new();
        for (s, sp) in spans {
            let Kind::View {
                prot,
                file,
                hidden: false,
                no_write,
                ..
            } = sp.kind
            else {
                continue;
            };
            if prot & PROT_READ == 0 {
                os::protect(s, sp.end - s, PAGE_READONLY)?;
            }
            // SAFETY: a readable view range lx owns.
            let data = unsafe { core::slice::from_raw_parts(s as *const u8, sp.end - s) }.to_vec();
            saved.push((s, sp.end, prot, file, no_write, data));
        }
        section::unmap(view)?;
        self.replace_with_placeholder(view, vend);
        self.views.remove(&view);
        for (s, e, prot, file, no_write, data) in saved {
            self.split_at(s)?;
            self.split_at(e)?;
            os::replace_placeholder(s, e - s, Some(PAGE_READWRITE))?;
            // SAFETY: a fresh writable allocation of `e - s` bytes.
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), s as *mut u8, e - s) };
            if prot != PROT_READ | PROT_WRITE {
                os::protect(s, e - s, page_protection(prot))?;
            }
            self.spans.insert(
                s,
                Span {
                    end: e,
                    kind: Kind::Mapped {
                        alloc: s,
                        prot,
                        committed: true,
                        no_write,
                        src: Src::Copy(file),
                        lazy: false,
                    },
                },
            );
        }
        Ok(())
    }
}

/// `MS_*` flags of `msync`.
pub const MS_ASYNC: i32 = 1;
pub const MS_INVALIDATE: i32 = 2;
pub const MS_SYNC: i32 = 4;

/// `msync`: shared views start writing their dirty pages
/// (`FlushViewOfFile`), and with `MS_SYNC` the file is flushed to disk;
/// shared copies are written back. Private and anonymous memory has
/// nothing to write. `ENOMEM` if part of the range is not mapped.
pub fn msync(addr: usize, len: usize, flags: i32) -> SysResult<()> {
    if flags & !(MS_ASYNC | MS_INVALIDATE | MS_SYNC) != 0
        || flags & (MS_ASYNC | MS_SYNC) == MS_ASYNC | MS_SYNC
    {
        return Err(Errno::EINVAL);
    }
    let (start, end) = check_range(addr, len)?;
    let s = lock(&SPACE);
    let mut sync = Vec::new();
    for p in s.require_mapped(start, end)? {
        let Piece::Own { start, end, kind } = p else {
            continue;
        };
        let Some(f) = kind.file() else {
            continue;
        };
        let Some(fm) = s.files.get(&f) else {
            continue;
        };
        if !fm.shared {
            continue;
        }
        match kind {
            Kind::View { .. } => section::flush(start, end - start)?,
            Kind::Mapped {
                src: Src::Copy(_), ..
            } => s.write_back(start, end, f),
            _ => {}
        }
        if flags & MS_SYNC != 0 {
            sync.push(fm.file.clone());
        }
    }
    drop(s);
    for f in sync {
        f.sync()?;
    }
    Ok(())
}

/// Writes every shared file copy back to its file (process exit).
pub fn sync_all() {
    let s = lock(&SPACE);
    for (&start, span) in &s.spans {
        if let Kind::Mapped {
            src: Src::Copy(f), ..
        } = span.kind
        {
            s.write_back(start, span.end, f);
        }
    }
}

/// Turns every view of the file `ident` into copies (before a truncation
/// Windows refuses while the file is mapped).
pub fn release_views_of(ident: (u64, u64)) {
    let mut s = lock(&SPACE);
    let views: Vec<usize> = s
        .views
        .iter()
        .filter(|(v, e)| {
            s.spans.range(**v..**e).any(|(_, sp)| {
                sp.kind
                    .file()
                    .and_then(|f| s.files.get(&f))
                    .is_some_and(|fm| fm.ident == ident)
            })
        })
        .map(|(v, _)| *v)
        .collect();
    for v in views {
        let _ = s.materialize(v);
    }
}

/// `mremap` growing or moving a file mapping: the file is mapped again
/// with `new` bytes from the old mapping's offset, a private mapping's
/// changes are copied, and the old range is unmapped.
pub(super) fn remap(
    fm: FileMap,
    shared: bool,
    addr: usize,
    old: usize,
    new: usize,
    prot: u32,
) -> SysResult<usize> {
    let flags = if shared { MAP_SHARED } else { MAP_PRIVATE };
    if !shared && prot & PROT_READ == 0 {
        // Unreadable pages cannot be copied without changing them.
        return Err(Errno::EFAULT);
    }
    let tmp = if shared {
        prot
    } else {
        prot | PROT_READ | PROT_WRITE
    };
    let to = map(fm.file.clone(), None, 0, new, tmp, flags, fm.off0, shared)?;
    if !shared {
        // The old pages inside the file (those past it are not readable).
        let size = mapped_size(&fm.file)?;
        let n = page_round_up(size.saturating_sub(fm.off0).min(old as u64) as usize).unwrap_or(0);
        // SAFETY: both ranges are lx mappings: the old one readable for
        // `n <= old` bytes, the new one writable and longer.
        unsafe { core::ptr::copy_nonoverlapping(addr as *const u8, to as *mut u8, n) };
        if tmp != prot {
            mprotect(to, new, prot)?;
        }
    }
    munmap(addr, old)?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{self, tests::test_dir};
    use crate::linux::fcntl::{AT_FDCWD, O_CREAT, O_RDONLY};

    const RW: u32 = PROT_READ | PROT_WRITE;

    /// A file of `pages` pages plus `extra` bytes, page `i` filled with
    /// `i + 1`; returns its path and a read-write descriptor.
    fn file(name: &str, pages: usize, extra: usize) -> (String, i32) {
        let p = format!("{}/f", test_dir(name));
        let fd = fs::openat(AT_FDCWD, p.as_bytes(), O_CREAT | O_RDWR, 0o644).unwrap();
        let data: Vec<u8> = (0..pages * PAGE_SIZE + extra)
            .map(|i| (i / PAGE_SIZE) as u8 + 1)
            .collect();
        assert_eq!(fs::pwrite(fd, UserBuf::from_ref(&data), 0), Ok(data.len()));
        (p, fd)
    }

    fn at(a: usize) -> u8 {
        // SAFETY: tests read pages they mapped readable.
        unsafe { (a as *const u8).read_volatile() }
    }

    fn put(a: usize, v: u8) {
        // SAFETY: tests write pages they mapped writable.
        unsafe { (a as *mut u8).write_volatile(v) }
    }

    fn pread1(fd: i32, off: usize) -> u8 {
        let mut b = [0u8; 1];
        fs::pread(fd, UserBuf::from_mut(&mut b), off as i64).unwrap();
        b[0]
    }

    fn pwrite1(fd: i32, off: usize, v: u8) {
        fs::pwrite(fd, UserBuf::from_ref(&[v]), off as i64).unwrap();
    }

    /// [`fault_kind`], waiting while another test holds the table.
    fn fault_at(a: usize) -> Option<FaultKind> {
        for _ in 0..1000 {
            if let Some(k) = fault_kind(a) {
                return Some(k);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        None
    }

    fn is_view(a: usize) -> bool {
        os::query(a).is_some_and(|r| r.kind.0 == 0x40000 /* MEM_MAPPED */)
    }

    /// Whether the page at `a` is in the working set and shareable (a
    /// page of the file, not a private copy).
    fn shareable(a: usize) -> bool {
        use windows::Win32::System::ProcessStatus::{
            PSAPI_WORKING_SET_EX_INFORMATION, QueryWorkingSetEx,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let mut info = PSAPI_WORKING_SET_EX_INFORMATION {
            VirtualAddress: a as *mut core::ffi::c_void,
            ..Default::default()
        };
        // SAFETY: one entry of the size passed; the call only queries the
        // address space.
        unsafe {
            QueryWorkingSetEx(
                GetCurrentProcess(),
                (&raw mut info).cast(),
                size_of::<PSAPI_WORKING_SET_EX_INFORMATION>() as u32,
            )
        }
        .unwrap();
        // SAFETY: the Flags view of the attribute union: bit 0 is `Valid`,
        // bit 15 `Shared`.
        let flags = unsafe { info.VirtualAttributes.Flags };
        flags & 1 != 0 && flags & (1 << 15) != 0
    }

    #[test]
    fn shared_view_is_coherent_with_the_file() {
        let (_, fd) = file("view-shared", 20, 0);
        let len = 20 * PAGE_SIZE;
        let a = mmap(0, len, RW, MAP_SHARED, fd, 0).unwrap();
        assert!(is_view(a), "a view, not a copy");
        assert_eq!(at(a + 5 * PAGE_SIZE), 6);
        // write() is seen by the mapping, stores by read().
        pwrite1(fd, 3 * PAGE_SIZE, 0x77);
        assert_eq!(at(a + 3 * PAGE_SIZE), 0x77);
        put(a + 4 * PAGE_SIZE, 0x55);
        assert_eq!(pread1(fd, 4 * PAGE_SIZE), 0x55);
        // A second mapping of the file sees the first one's stores.
        let b = mmap(
            0,
            PAGE_SIZE,
            PROT_READ,
            MAP_SHARED,
            fd,
            4 * PAGE_SIZE as i64,
        )
        .unwrap();
        assert_eq!(at(b), 0x55);
        msync(a, len, MS_SYNC).unwrap();
        assert_eq!(msync(a, len, MS_SYNC | MS_ASYNC), Err(Errno::EINVAL));
        munmap(b, PAGE_SIZE).unwrap();
        munmap(a, len).unwrap();
        // A test on another thread can map the freed range at once, and
        // msync then rightly succeeds: try again with a new mapping.
        let refused = (0..20).any(|_| {
            let a = mmap(0, len, RW, MAP_SHARED, fd, 0).unwrap();
            munmap(a, len).unwrap();
            msync(a, len, MS_ASYNC) == Err(Errno::ENOMEM)
        });
        assert!(refused, "msync of an unmapped range succeeds");
        fs::close(fd).unwrap();
    }

    #[test]
    fn read_only_shared_view_cannot_be_made_writable() {
        let (p, fd) = file("view-ro", 2, 0);
        let ro = fs::openat(AT_FDCWD, p.as_bytes(), O_RDONLY, 0).unwrap();
        let a = mmap(0, 2 * PAGE_SIZE, PROT_READ, MAP_SHARED, ro, 0).unwrap();
        assert!(is_view(a));
        pwrite1(fd, 10, 9);
        assert_eq!(at(a + 10), 9, "no snapshot: later writes are seen");
        assert_eq!(mprotect(a, PAGE_SIZE, RW), Err(Errno::EACCES));
        munmap(a, 2 * PAGE_SIZE).unwrap();
        fs::close(ro).unwrap();
        fs::close(fd).unwrap();
    }

    #[test]
    fn private_view_is_copy_on_write() {
        let (_, fd) = file("view-private", 4, 100);
        let len = 6 * PAGE_SIZE;
        // An offset that is not a multiple of 64 KiB: a view with hidden
        // pages before it.
        let off = PAGE_SIZE;
        let a = mmap(0, len, RW, MAP_PRIVATE, fd, off as i64).unwrap();
        assert!(is_view(a));
        assert_eq!(a % GRANULARITY, off % GRANULARITY);
        assert_eq!(fault_at(a - PAGE_SIZE), Some(FaultKind::Unmapped));
        assert_eq!(at(a), 2);
        // Unwritten pages follow the file; written ones are private.
        pwrite1(fd, 2 * PAGE_SIZE, 0x31);
        assert_eq!(at(a + PAGE_SIZE), 0x31);
        put(a, 0xee);
        assert_eq!(pread1(fd, PAGE_SIZE), 2);
        // The last page is zero past the end; the pages after it raise
        // SIGBUS.
        assert_eq!(at(a + 3 * PAGE_SIZE + 99), 5);
        assert_eq!(at(a + 3 * PAGE_SIZE + 100), 0);
        assert_eq!(fault_at(a + 4 * PAGE_SIZE), Some(FaultKind::PastEof));
        assert_eq!(fault_at(a + 5 * PAGE_SIZE), Some(FaultKind::PastEof));
        // MADV_DONTNEED brings back the file's contents; MADV_FREE is for
        // anonymous memory only.
        madvise(a, PAGE_SIZE, MADV_DONTNEED).unwrap();
        assert_eq!(at(a), 2);
        assert_eq!(madvise(a, PAGE_SIZE, MADV_FREE), Err(Errno::EINVAL));
        // maps shows the file offset.
        let maps = String::from_utf8(maps()).unwrap();
        // One line for the whole mapping, past the end of the file included.
        let line = format!("{a:08x}-{:08x} rw-p {off:08x}", a + len);
        assert!(maps.lines().any(|l| l.starts_with(&line)), "{maps}");
        munmap(a, len).unwrap();
        fs::close(fd).unwrap();
    }

    #[test]
    fn fixed_mappings_use_views_when_aligned() {
        let (_, fd) = file("view-fixed", 32, 0);
        // A reservation, as ELF loaders and ART make, then segments mapped
        // into it.
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let r = mmap(0, 64 * PAGE_SIZE, PROT_NONE, anon, -1, 0).unwrap();
        assert_eq!(r % GRANULARITY, 0, "64 KiB mappings start on a block");
        let fixed = MAP_PRIVATE | MAP_FIXED;
        let a = mmap(r, 16 * PAGE_SIZE, PROT_READ, fixed, fd, 0).unwrap();
        assert_eq!(a, r);
        assert!(is_view(a));
        // An offset that does not match the address modulo 64 KiB: a copy.
        let c = mmap(r + 20 * PAGE_SIZE, PAGE_SIZE, PROT_READ, fixed, fd, 0).unwrap();
        assert!(!is_view(c));
        assert_eq!(at(c), 1);
        // MAP_FIXED over part of the view: the rest stays readable.
        let d = mmap(r + 4 * PAGE_SIZE, PAGE_SIZE, RW, anon | MAP_FIXED, -1, 0).unwrap();
        assert_eq!(at(d), 0);
        assert_eq!(at(r + 5 * PAGE_SIZE), 6);
        assert_eq!(at(r), 1);
        munmap(r, 64 * PAGE_SIZE).unwrap();
        fs::close(fd).unwrap();
    }

    #[test]
    fn partial_unmap_hides_pages_until_the_view_goes() {
        let (_, fd) = file("view-partial", 16, 0);
        let len = 16 * PAGE_SIZE;
        let a = mmap(0, len, RW, MAP_PRIVATE, fd, 0).unwrap();
        put(a + 8 * PAGE_SIZE, 0x42);
        munmap(a + 2 * PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
        assert_eq!(fault_at(a + 2 * PAGE_SIZE), Some(FaultKind::Unmapped));
        assert_eq!(
            mprotect(a + 2 * PAGE_SIZE, PAGE_SIZE, RW),
            Err(Errno::ENOMEM)
        );
        assert_eq!(at(a + 8 * PAGE_SIZE), 0x42);
        // A fixed mapping on the hidden pages turns the view into copies
        // that keep their contents.
        let f = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
        assert_eq!(
            mmap(a + 2 * PAGE_SIZE, PAGE_SIZE, RW, f, -1, 0),
            Ok(a + 2 * PAGE_SIZE)
        );
        assert!(!is_view(a + 8 * PAGE_SIZE));
        assert_eq!(at(a + 8 * PAGE_SIZE), 0x42);
        assert_eq!(at(a + 9 * PAGE_SIZE), 10);
        assert_eq!(at(a), 1);
        munmap(a, len).unwrap();
        fs::close(fd).unwrap();
    }

    #[test]
    fn executable_and_truncated_views() {
        let (_, fd) = file("view-exec", 16, 0);
        let len = 16 * PAGE_SIZE;
        let a = mmap(0, len, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, 0).unwrap();
        assert!(is_view(a));
        munmap(a, len).unwrap();
        // A private view mapped without execute can be made executable and
        // stays a view (its section has execute access).
        let b = mmap(0, len, PROT_READ, MAP_PRIVATE, fd, 0).unwrap();
        mprotect(b, PAGE_SIZE, PROT_READ | PROT_EXEC).unwrap();
        assert!(is_view(b), "still a view");
        assert_eq!(os::query(b).map(|r| r.protect), Some(PAGE_EXECUTE_READ));
        assert_eq!(at(b + PAGE_SIZE), 2);
        munmap(b, len).unwrap();
        // Truncating below a shared view works (the view becomes copies).
        let c = mmap(0, len, RW, MAP_SHARED, fd, 0).unwrap();
        assert!(is_view(c));
        put(c, 0x99);
        fs::ftruncate(fd, (2 * PAGE_SIZE) as i64).unwrap();
        assert_eq!(at(c), 0x99);
        assert_eq!(pread1(fd, 0), 0x99);
        munmap(c, len).unwrap();
        fs::close(fd).unwrap();
    }

    #[test]
    fn shared_copy_is_written_back_and_mremap_moves_file_mappings() {
        let (_, fd) = file("view-copy", 32, 0);
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let r = mmap(0, 64 * PAGE_SIZE, PROT_NONE, anon, -1, 0).unwrap();
        // Writable shared at an address that cannot be a view: a copy,
        // written back on msync and munmap.
        let s = r + PAGE_SIZE;
        let c = mmap(s, 2 * PAGE_SIZE, RW, MAP_SHARED | MAP_FIXED, fd, 0).unwrap();
        assert!(!is_view(c));
        put(c, 0xab);
        msync(c, PAGE_SIZE, MS_SYNC).unwrap();
        assert_eq!(pread1(fd, 0), 0xab);
        put(c + PAGE_SIZE, 0xcd);
        munmap(c, 2 * PAGE_SIZE).unwrap();
        assert_eq!(pread1(fd, PAGE_SIZE), 0xcd);
        munmap(r, 64 * PAGE_SIZE).unwrap();
        // mremap of a private file mapping keeps its changes and maps more
        // of the file.
        let m = mmap(0, 2 * PAGE_SIZE, RW, MAP_PRIVATE, fd, 0).unwrap();
        put(m, 0x11);
        let n = mremap(m, 2 * PAGE_SIZE, 8 * PAGE_SIZE, MREMAP_MAYMOVE).unwrap();
        assert_eq!(at(n), 0x11);
        assert_eq!(at(n + 5 * PAGE_SIZE), 6);
        assert_eq!(pread1(fd, 0), 0xab);
        munmap(n, 8 * PAGE_SIZE).unwrap();
        fs::close(fd).unwrap();
    }

    /// The child half of [`private_writes_stay_in_their_process`].
    const TWO_PROCESSES: &str = "ANDRUNA_LX_TEST_PRIVATE_VIEW_ROOT";

    /// Two processes map the same file privately: the unwritten pages are
    /// the same (shareable) pages in both, and what either writes, after
    /// `mprotect` to writable, reaches neither the file nor the other.
    #[test]
    fn private_writes_stay_in_their_process() {
        let len = 4 * PAGE_SIZE;
        if let Some(root) = std::env::var_os(TWO_PROCESSES) {
            crate::fs::mount::mount("/", std::path::Path::new(&root)).unwrap();
            let fd = fs::openat(AT_FDCWD, b"/view-two/f", O_RDONLY, 0).unwrap();
            let a = mmap(0, len, PROT_READ | PROT_EXEC, MAP_PRIVATE, fd, 0).unwrap();
            assert!(is_view(a));
            // The parent wrote page 0 of its mapping: not seen here.
            assert_eq!(at(a), 1);
            assert_eq!(at(a + PAGE_SIZE), 2);
            assert!(shareable(a + PAGE_SIZE));
            mprotect(a, len, PROT_READ | PROT_WRITE | PROT_EXEC).unwrap();
            put(a + 2 * PAGE_SIZE, 0x77);
            assert_eq!(at(a + 2 * PAGE_SIZE), 0x77);
            assert!(!shareable(a + 2 * PAGE_SIZE), "a written page is private");
            assert!(shareable(a + PAGE_SIZE));
            // maps shows one executable private mapping of the file.
            let maps = String::from_utf8(maps()).unwrap();
            let line = format!("{a:08x}-{:08x} rwxp 00000000", a + len);
            assert!(
                maps.lines()
                    .any(|l| l.starts_with(&line) && l.ends_with("/view-two/f")),
                "{maps}"
            );
            return;
        }
        let (_, fd) = file("view-two", 4, 0);
        let a = mmap(0, len, PROT_READ, MAP_PRIVATE, fd, 0).unwrap();
        assert!(is_view(a));
        assert_eq!(at(a + PAGE_SIZE), 2);
        assert_eq!(at(a + 2 * PAGE_SIZE), 3);
        mprotect(a, PAGE_SIZE, RW).unwrap();
        put(a, 0xee);
        assert_eq!(pread1(fd, 0), 1, "a private write does not reach the file");
        let root = std::env::temp_dir().join(format!("andruna-lx-test-{}", std::process::id()));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "mem::file::tests::private_writes_stay_in_their_process",
                "--exact",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(TWO_PROCESSES, &root)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        assert_eq!(at(a), 0xee);
        assert_eq!(at(a + 2 * PAGE_SIZE), 3, "the child's write is not seen");
        assert_eq!(pread1(fd, 2 * PAGE_SIZE), 3);
        assert!(shareable(a + PAGE_SIZE));
        munmap(a, len).unwrap();
        fs::close(fd).unwrap();
    }

    /// Two segments of one file in one reservation, as ART maps an oat
    /// file: the second starts inside the 64 KiB block the first one's
    /// view uses. Its head is a copy, the rest a view; one maps line.
    #[test]
    fn a_fixed_mapping_in_a_used_block_is_a_view_past_the_block() {
        let (_, fd) = file("view-split", 32, 0);
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let r = mmap(0, 64 * PAGE_SIZE, PROT_NONE, anon, -1, 0).unwrap();
        let fixed = MAP_PRIVATE | MAP_FIXED;
        let a = mmap(r, 7 * PAGE_SIZE, PROT_READ, fixed, fd, 0).unwrap();
        assert!(is_view(a));
        let b = r + 7 * PAGE_SIZE;
        let off = 7 * PAGE_SIZE as i64;
        let x = PROT_READ | PROT_EXEC;
        assert_eq!(mmap(b, 20 * PAGE_SIZE, x, fixed, fd, off), Ok(b));
        assert!(!is_view(b), "the head is a copy");
        let v = r + 16 * PAGE_SIZE;
        assert!(is_view(v), "the rest is a view");
        assert_eq!(os::query(v).map(|q| q.protect), Some(PAGE_EXECUTE_READ));
        for k in 7..27 {
            assert_eq!(at(r + k * PAGE_SIZE), k as u8 + 1, "page {k}");
        }
        assert!(shareable(v + PAGE_SIZE));
        let maps = String::from_utf8(maps()).unwrap();
        let line = format!("{b:08x}-{:08x} r-xp {off:08x}", b + 20 * PAGE_SIZE);
        assert!(maps.lines().any(|l| l.starts_with(&line)), "{maps}");
        // Written after mprotect: private to this mapping.
        mprotect(v, PAGE_SIZE, RW).unwrap();
        put(v, 0x5a);
        assert_eq!(pread1(fd, 16 * PAGE_SIZE), 17);
        munmap(r, 64 * PAGE_SIZE).unwrap();
        fs::close(fd).unwrap();
    }

    #[test]
    fn a_fixed_mapping_after_a_gap_is_a_view_with_hidden_pages() {
        let (_, fd) = file("view-gap", 32, 0);
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let r = mmap(0, 64 * PAGE_SIZE, PROT_NONE, anon, -1, 0).unwrap();
        let fixed = MAP_PRIVATE | MAP_FIXED;
        // Offset 3 pages at 16 + 3 pages: the 64 KiB block before it is
        // part of the reservation, so a plain fixed mapping is a copy.
        let a = r + 19 * PAGE_SIZE;
        let off = 3 * PAGE_SIZE as i64;
        let c = mmap(a, 4 * PAGE_SIZE, PROT_READ, fixed, fd, off).unwrap();
        assert!(!is_view(c));
        munmap(c, 4 * PAGE_SIZE).unwrap();
        let gap = r + 16 * PAGE_SIZE;
        let v = mmap_fixed_after_gap(gap, a, 4 * PAGE_SIZE, PROT_READ, fixed, fd, off).unwrap();
        assert_eq!(v, a);
        assert!(is_view(a));
        assert_eq!(at(a), 4);
        // The gap is unmapped; the reservation before it is not.
        assert_eq!(fault_at(gap), Some(FaultKind::Unmapped));
        assert_eq!(fault_at(gap - PAGE_SIZE), Some(FaultKind::Mapped));
        let maps = String::from_utf8(maps()).unwrap();
        assert!(
            !maps.lines().any(|l| l.starts_with(&format!("{gap:08x}-"))),
            "{maps}"
        );
        assert_eq!(
            mmap_fixed_after_gap(a + PAGE_SIZE, a, PAGE_SIZE, PROT_READ, fixed, fd, 0),
            Err(Errno::EINVAL)
        );
        munmap(r, 64 * PAGE_SIZE).unwrap();
        fs::close(fd).unwrap();
    }
}
