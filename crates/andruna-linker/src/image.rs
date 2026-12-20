//! Mapping an object's `PT_LOAD` segments into the address space.
//!
//! As bionic's linker does, the whole span of the segments is reserved
//! first (`PROT_NONE`), then each segment is mapped inside it: its file
//! part as a private file mapping (`MAP_PRIVATE | MAP_FIXED`) through
//! andruna-lx when the object was opened through lx, and the `.bss` beyond
//! the last file page as anonymous memory. Objects read another way are
//! copied into anonymous memory.
//!
//! lx makes a file mapping a view of the file, whose unwritten pages are
//! the file's pages and shared by every process that loads the object,
//! when the mapping's address and file offset agree modulo 64 KiB (the
//! Windows allocation granularity) and the 64 KiB block before it is free;
//! otherwise it copies (`andruna_lx::mem` file mappings). So that the
//! object's code and read-only data are views (ADR 0171):
//!
//! - The image is placed so that the read-only segments with the most
//!   file bytes are aligned: with libraries linked for 64 KiB pages
//!   (`-z max-page-size=65536`) every segment is, with 4 KiB pages one
//!   class of segments (usually the code).
//! - An aligned segment whose 64 KiB block starts after the previous
//!   segment is mapped after unmapping the gap before it
//!   ([`andruna_lx::mem::mmap_fixed_after_gap`]); the gap becomes the
//!   view's hidden pages. Otherwise its part up to the next 64 KiB
//!   boundary is copied and the rest is a view.
//! - Read-only and executable segments are mapped with their own
//!   protection from the start (lx sections of private file mappings have
//!   execute access), never through a writable copy; writable segments
//!   are mapped read-write and are copy-on-write, so relocations and
//!   `RELRO` write private pages only.
//!
//! After relocation [`Image::protect`] applies each segment's flags (the
//! union for a page two segments share) and makes `PT_GNU_RELRO`
//! read-only.

use andruna_lx::linux::mman::{
    MAP_ANONYMOUS, MAP_FIXED, MAP_PRIVATE, PAGE_SIZE, PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE,
};

use crate::elf::{Headers, PF_R, PF_W, PF_X, PT_GNU_RELRO};
use crate::error::{Error, Result};

pub const PAGE: u64 = PAGE_SIZE as u64;

/// The Windows allocation granularity: a file view starts on a multiple of
/// it, in the address space and in the file.
pub const VIEW_ALIGN: u64 = 64 * 1024;

/// Reserved after each image for its translated Windows unwind tables,
/// which must lie within 4 GiB above the image base (`crate::unwind`).
pub const UNWIND_SPACE: u64 = 1 << 20;

pub fn page_down(v: u64) -> u64 {
    v & !(PAGE - 1)
}

pub fn page_up(v: u64) -> u64 {
    v.div_ceil(PAGE) * PAGE
}

/// The bytes of a segment in the file: either already in memory or read
/// on demand.
pub trait SegmentSource {
    /// Copies `len` bytes at file offset `off` to `dst`.
    ///
    /// # Safety
    ///
    /// `dst` is writable for `len` bytes.
    unsafe fn copy_to(&mut self, off: u64, len: u64, dst: *mut u8) -> Result<()>;

    /// An lx descriptor for a file-backed mapping, if the file was opened
    /// through lx.
    fn lx_fd(&self) -> Option<i32> {
        None
    }

    /// Where offset 0 of the object is in the file of [`Self::lx_fd`]
    /// (an archive entry's data offset, page aligned).
    fn file_offset(&self) -> u64 {
        0
    }

    /// The identity (device, inode) of the file, if it has one: the same
    /// file opened under two names is one object, as in bionic.
    fn ident(&self) -> Option<(u64, u64)> {
        None
    }
}

/// A mapped object image.
#[derive(Debug)]
pub struct Image {
    /// Start of the reservation (page aligned).
    pub base: u64,
    /// Bytes of the reservation used by the segments.
    pub size: u64,
    /// Bytes reserved after `size` (unwind tables).
    pub extra: u64,
    /// Runtime address = `bias + p_vaddr`.
    pub bias: u64,
    /// Segments mapped from the file by lx (otherwise copied).
    pub file_mapped: bool,
    /// Mapped into a region the caller of `android_dlopen_ext` reserved:
    /// unmapping gives the pages back to that reservation (`PROT_NONE`)
    /// instead of freeing them, as bionic does.
    pub mapped_by_caller: bool,
}

/// The class `c` (a multiple of the page size below 64 KiB) such that
/// placing the object at `bias = c (mod 64 KiB)` lets the most file bytes
/// of read-only segments be views: their address then agrees with their
/// file offset modulo 64 KiB. `file_offset`: where the object starts in
/// its file.
fn view_class(h: &Headers, file_offset: u64) -> u64 {
    let mut classes: Vec<(u64, u64)> = Vec::new();
    for p in h
        .loads()
        .filter(|p| p.p_filesz > 0 && p.p_flags & PF_W == 0)
    {
        let c = (file_offset + page_down(p.p_offset)).wrapping_sub(page_down(p.p_vaddr))
            & (VIEW_ALIGN - 1);
        match classes.iter_mut().find(|(k, _)| *k == c) {
            Some((_, n)) => *n += p.p_filesz,
            None => classes.push((c, p.p_filesz)),
        }
    }
    // The first of the largest (segments are in address order).
    let mut best: Option<(u64, u64)> = None;
    for (c, n) in classes {
        if best.is_none_or(|(_, m)| n > m) {
            best = Some((c, n));
        }
    }
    best.map_or(0, |(c, _)| c)
}

fn prot_of(flags: u32) -> u32 {
    let mut p = PROT_NONE;
    if flags & PF_R != 0 {
        p |= PROT_READ;
    }
    if flags & PF_W != 0 {
        p |= PROT_WRITE;
    }
    if flags & PF_X != 0 {
        p |= PROT_EXEC;
    }
    p
}

impl Image {
    /// Maps every `PT_LOAD` segment at `base` of a region the caller
    /// reserved (`ANDROID_DLEXT_RESERVED_ADDRESS`). The object's first page
    /// is exactly at `base`, as callers expect, whatever that means for the
    /// 64 KiB alignment of its views ([`view_class`]). Nothing outside
    /// `[base, base + span)` is touched.
    pub fn map_at(h: &Headers, src: &mut dyn SegmentSource, what: &str, base: u64) -> Result<Self> {
        if base == 0 || !base.is_multiple_of(PAGE) {
            return Err(Error::new(format!(
                "\"{what}\": the reserved address {base:#x} is not a page"
            )));
        }
        let mut img = Image {
            base,
            size: h.span(),
            extra: 0,
            bias: base.wrapping_sub(h.min_vaddr),
            file_mapped: false,
            mapped_by_caller: true,
        };
        if let Err(e) = img
            .map_segments(h, src, what)
            .and_then(|()| img.protect_segments(h))
        {
            img.unmap();
            return Err(e);
        }
        Ok(img)
    }

    /// Reserves the span and maps every `PT_LOAD` segment read-write.
    pub fn map(h: &Headers, src: &mut dyn SegmentSource, what: &str) -> Result<Self> {
        let span = h.span();
        // The base must keep every segment's alignment; reserve enough to
        // align it (p_align can exceed the page size, for example 16 KiB
        // segments of arm64 objects).
        let align = h.loads().map(|p| p.p_align).max().unwrap_or(PAGE).max(PAGE);
        // The base also puts the chosen class of segments on 64 KiB
        // boundaries of the file ([`view_class`]): base = r (mod g).
        let g = align.max(VIEW_ALIGN);
        let r = match src.lx_fd() {
            Some(_) => (view_class(h, src.file_offset()) + h.min_vaddr) & (VIEW_ALIGN - 1),
            None => 0,
        };
        let r = if r.is_multiple_of(align) { r } else { 0 };
        let total = span + UNWIND_SPACE + g;
        let raw = andruna_lx::mem::mmap(
            0,
            total as usize,
            PROT_NONE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
        .map_err(|e| {
            Error::new(format!(
                "\"{what}\": cannot reserve {span:#x} bytes: errno {}",
                e.0
            ))
        })? as u64;
        let base = raw + (r + g - raw % g) % g;
        if base > raw {
            let _ = andruna_lx::mem::munmap(raw as usize, (base - raw) as usize);
        }
        let end = base + span + UNWIND_SPACE;
        let raw_end = raw + total;
        if raw_end > end {
            let _ = andruna_lx::mem::munmap(end as usize, (raw_end - end) as usize);
        }
        let mut img = Image {
            base,
            size: span,
            extra: UNWIND_SPACE,
            bias: base.wrapping_sub(h.min_vaddr),
            file_mapped: false,
            mapped_by_caller: false,
        };
        if let Err(e) = img
            .map_segments(h, src, what)
            .and_then(|()| img.protect_segments(h))
        {
            img.unmap();
            return Err(e);
        }
        Ok(img)
    }

    fn map_segments(&mut self, h: &Headers, src: &mut dyn SegmentSource, what: &str) -> Result<()> {
        let fail = |e: andruna_lx::errno::Errno| {
            Error::new(format!("\"{what}\": cannot map a segment: errno {}", e.0))
        };
        let anon = |start: u64, end: u64| {
            andruna_lx::mem::mmap(
                start as usize,
                (end - start) as usize,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED,
                -1,
                0,
            )
            .map(|_| ())
            .map_err(fail)
        };
        let mut mapped_to = self.base;
        for p in h.loads() {
            let start = page_down(self.bias + p.p_vaddr).max(mapped_to);
            let end = page_up(self.bias + p.p_vaddr + p.p_memsz);
            let Some(fd) = src.lx_fd().filter(|_| p.p_filesz > 0) else {
                if end > start {
                    anon(start, end)?;
                    mapped_to = end;
                }
                if p.p_filesz > 0 {
                    // SAFETY: the segment's destination is mapped read-write
                    // (this segment's pages, and a first page shared with
                    // the previous segment, which is read-write until
                    // `protect_segments`) and spans `p_memsz >= p_filesz`
                    // bytes.
                    unsafe {
                        src.copy_to(p.p_offset, p.p_filesz, (self.bias + p.p_vaddr) as *mut u8)?
                    };
                }
                continue;
            };
            // The file part, as bionic maps it: from the page of the
            // segment's start (which can be the previous segment's last
            // page) to the end of its last file page.
            let fstart = page_down(self.bias + p.p_vaddr);
            let fend = page_up(self.bias + p.p_vaddr + p.p_filesz);
            let off = src.file_offset() + page_down(p.p_offset);
            let writable = p.p_flags & PF_W != 0;
            let prot = if writable {
                PROT_READ | PROT_WRITE
            } else {
                prot_of(p.p_flags)
            };
            self.map_file_part(fd, fstart, fend, off, prot, mapped_to)
                .map_err(fail)?;
            self.file_mapped = true;
            let tail = self.bias + p.p_vaddr + p.p_filesz;
            if writable && fend > tail {
                // SAFETY: the rest of the last file page belongs to this
                // segment (.bss) and is mapped read-write (copy-on-write).
                unsafe { core::ptr::write_bytes(tail as *mut u8, 0, (fend - tail) as usize) };
            }
            mapped_to = mapped_to.max(fend);
            if end > mapped_to {
                anon(mapped_to, end)?;
                mapped_to = end;
            }
        }
        Ok(())
    }

    /// Maps `[fstart, fend)` from file offset `off` of `fd`, private and
    /// fixed, so that as much as possible of it is a view of the file (see
    /// the module documentation). `mapped_to`: the end of what earlier
    /// segments mapped.
    fn map_file_part(
        &self,
        fd: i32,
        fstart: u64,
        fend: u64,
        off: u64,
        prot: u32,
        mapped_to: u64,
    ) -> andruna_lx::errno::SysResult<()> {
        let flags = MAP_PRIVATE | MAP_FIXED;
        let map = |s: u64, e: u64| {
            andruna_lx::mem::mmap(
                s as usize,
                (e - s) as usize,
                prot,
                flags,
                fd,
                (off + (s - fstart)) as i64,
            )
            .map(|_| ())
        };
        let aligned = fstart.wrapping_sub(off).is_multiple_of(VIEW_ALIGN);
        let block = fstart & !(VIEW_ALIGN - 1);
        if !aligned || block == fstart {
            return map(fstart, fend);
        }
        if block >= self.base && block >= mapped_to {
            // The block's pages before the segment are part of the
            // reservation only: they become the view's hidden pages.
            return andruna_lx::mem::mmap_fixed_after_gap(
                block as usize,
                fstart as usize,
                (fend - fstart) as usize,
                prot,
                flags,
                fd,
                off as i64,
            )
            .map(|_| ());
        }
        // The block is shared with the previous segment: a copy up to the
        // next 64 KiB boundary, a view from there.
        let next = (block + VIEW_ALIGN).min(fend);
        map(fstart, next)?;
        if fend > next {
            map(next, fend)?;
        }
        Ok(())
    }

    /// Applies `PT_GNU_RELRO` after relocation (the segments already have
    /// their own protections, see [`Self::map`]).
    pub fn protect(&self, h: &Headers) -> Result<()> {
        for p in h.phdrs.iter().filter(|p| p.p_type == PT_GNU_RELRO) {
            let s = page_down(self.bias + p.p_vaddr);
            let e = page_down(self.bias + p.p_vaddr + p.p_memsz);
            if e > s {
                andruna_lx::mem::mprotect(s as usize, (e - s) as usize, PROT_READ)
                    .map_err(|e| Error::new(format!("RELRO mprotect failed: errno {}", e.0)))?;
            }
        }
        Ok(())
    }

    /// Shares the relocated `PT_GNU_RELRO` pages through `fd`, after
    /// [`Self::protect`], with bionic's file format: the pages of each
    /// RELRO segment one after the other from `*offset`, which moves past
    /// them.
    ///
    /// `write` (`ANDROID_DLEXT_WRITE_RELRO`): the pages are appended to the
    /// file and then mapped from it. Otherwise (`ANDROID_DLEXT_USE_RELRO`)
    /// the pages that equal the file's are replaced by private mappings of
    /// the file; pages that differ (another load address, other
    /// dependencies) and a file that is too short leave the object's own.
    pub fn share_relro(&self, h: &Headers, fd: i32, offset: &mut u64, write: bool) -> Result<()> {
        let what = if write {
            "failed serializing GNU RELRO section"
        } else {
            "failed mapping GNU RELRO section"
        };
        let fail = |e: andruna_lx::errno::Errno| Error::new(format!("{what}: errno {}", e.0));
        let map = |start: u64, end: u64, off: u64| {
            andruna_lx::mem::mmap(
                start as usize,
                (end - start) as usize,
                PROT_READ,
                MAP_PRIVATE | MAP_FIXED,
                fd,
                off as i64,
            )
            .map(|_| ())
            .map_err(fail)
        };
        for p in h.phdrs.iter().filter(|p| p.p_type == PT_GNU_RELRO) {
            let start = page_down(self.bias + p.p_vaddr);
            let size = page_up(self.bias + p.p_vaddr + p.p_memsz) - start;
            // Only pages that are RELRO as a whole are read-only (see
            // `protect`); the file holds the last one too, as bionic's.
            let end = page_down(self.bias + p.p_vaddr + p.p_memsz).max(start);
            if write {
                // SAFETY: the RELRO pages are mapped and readable; the guest
                // does not write to them while its `dlopen` runs.
                let pages =
                    unsafe { core::slice::from_raw_parts(start as *const u8, size as usize) };
                crate::guestfs::write_all(fd, pages).map_err(fail)?;
                if end > start {
                    map(start, end, *offset)?;
                }
            } else {
                let have = andruna_lx::fs::fstat(fd).map_err(fail)?.size.max(0) as u64;
                if have.saturating_sub(*offset) < size {
                    return Ok(());
                }
                let mut page = vec![0u8; PAGE as usize];
                let mut run: Option<u64> = None;
                let mut at = start;
                while at <= end {
                    let same = at < end && {
                        crate::guestfs::read_exact_at(fd, &mut page, *offset + (at - start))
                            .map_err(fail)?;
                        // SAFETY: a mapped, readable RELRO page.
                        page == unsafe {
                            core::slice::from_raw_parts(at as *const u8, PAGE as usize)
                        }
                    };
                    match (same, run) {
                        (true, None) => run = Some(at),
                        (false, Some(s)) => {
                            map(s, at, *offset + (s - start))?;
                            run = None;
                        }
                        _ => {}
                    }
                    at += PAGE;
                }
            }
            *offset += size;
        }
        Ok(())
    }

    /// Gives each segment its own protection (the union for a page two
    /// segments share), as bionic maps them: code is executable before
    /// relocation, because IFUNC resolvers run during relocation; nothing
    /// writes to non-writable segments (text relocations are rejected).
    fn protect_segments(&self, h: &Headers) -> Result<()> {
        // Union of the protections of every segment touching a page.
        let mut pages: Vec<(u64, u64, u32)> = Vec::new();
        for p in h.loads() {
            let start = page_down(self.bias + p.p_vaddr);
            let end = page_up(self.bias + p.p_vaddr + p.p_memsz);
            let prot = prot_of(p.p_flags);
            let prev = pages.last().copied();
            if let Some(last) = prev
                && last.1 > start
            {
                // The first page is shared with the previous segment.
                let shared_end = last.1.min(end);
                let n = pages.len();
                pages[n - 1].1 = start;
                pages.push((start, shared_end, last.2 | prot));
                if end > shared_end {
                    pages.push((shared_end, end, prot));
                }
                continue;
            }
            pages.push((start, end, prot));
        }
        for (s, e, prot) in pages.into_iter().filter(|r| r.1 > r.0) {
            andruna_lx::mem::mprotect(s as usize, (e - s) as usize, prot)
                .map_err(|e| Error::new(format!("mprotect failed: errno {}", e.0)))?;
        }
        flush_code(self.base, self.size);
        Ok(())
    }

    /// Makes the image writable again (for `dlclose` bookkeeping and tests).
    pub fn unmap(&mut self) {
        if self.size != 0 {
            if self.mapped_by_caller {
                let _ = andruna_lx::mem::mmap(
                    self.base as usize,
                    self.size as usize,
                    PROT_NONE,
                    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED,
                    -1,
                    0,
                );
            } else {
                let _ =
                    andruna_lx::mem::munmap(self.base as usize, (self.size + self.extra) as usize);
            }
            self.size = 0;
        }
    }

    /// The protection [`Self::protect`] gave the page at `page`: the union
    /// of the segments touching it (`RELRO` pages hold no code).
    pub fn page_prot(&self, h: &Headers, page: u64) -> u32 {
        h.loads()
            .filter(|p| {
                page_down(self.bias + p.p_vaddr) <= page
                    && page < page_up(self.bias + p.p_vaddr + p.p_memsz)
            })
            .fold(PROT_NONE, |a, p| a | prot_of(p.p_flags))
    }

    pub fn contains(&self, addr: u64) -> bool {
        addr >= self.base && addr < self.base + self.size
    }
}

#[cfg(target_arch = "aarch64")]
pub fn flush_code(base: u64, size: u64) {
    use windows::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: flushes the instruction cache for a range of this process.
    let _ = unsafe {
        FlushInstructionCache(
            GetCurrentProcess(),
            Some(base as *const core::ffi::c_void),
            size as usize,
        )
    };
}

#[cfg(not(target_arch = "aarch64"))]
pub fn flush_code(_base: u64, _size: u64) {
    // x86_64 keeps instruction and data caches coherent.
}

/// A file read with `std::fs` (objects named by a Windows path).
pub struct HostFile {
    pub file: std::fs::File,
}

impl SegmentSource for HostFile {
    unsafe fn copy_to(&mut self, off: u64, len: u64, dst: *mut u8) -> Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        self.file
            .seek(SeekFrom::Start(off))
            .map_err(|e| Error::new(format!("read failed: {e}")))?;
        // Windows reads fail on lazily committed guest memory (ADR 0143).
        andruna_lx::mem::lazy::populate(dst as usize, len as usize);
        // SAFETY: the caller guarantees `dst` is writable for `len` bytes.
        let buf = unsafe { core::slice::from_raw_parts_mut(dst, len as usize) };
        self.file
            .read_exact(buf)
            .map_err(|e| Error::new(format!("read failed: {e}")))
    }
}

/// An object in memory (tests, and objects read through lx).
pub struct Bytes<'a>(pub &'a [u8]);

impl SegmentSource for Bytes<'_> {
    unsafe fn copy_to(&mut self, off: u64, len: u64, dst: *mut u8) -> Result<()> {
        let s = usize::try_from(off).ok();
        let e = s.and_then(|s| s.checked_add(len as usize));
        let (Some(s), Some(e)) = (s, e) else {
            return Err(Error::new("segment outside the file"));
        };
        let src = self
            .0
            .get(s..e)
            .ok_or_else(|| Error::new("segment outside the file"))?;
        // SAFETY: the caller guarantees `dst` is writable for `len` bytes,
        // and the source is a separate buffer.
        unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::tests::{image, load};
    use crate::elf::*;

    fn win_protect(a: u64) -> u32 {
        use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries the address space only.
        unsafe { VirtualQuery(Some(a as *const _), &mut m, core::mem::size_of_val(&m)) };
        m.Protect.0
    }

    #[test]
    fn maps_copies_and_protects() {
        let ph = [
            load(0, 0, 0x200, 0x200, PF_R | PF_X),
            load(0x1200, 0x200, 0x10, 0x3000, PF_R | PF_W),
            Phdr {
                p_type: PT_DYNAMIC,
                p_vaddr: 0x1200,
                p_memsz: 16,
                ..Phdr::default()
            },
        ];
        let mut file = image(EM_NATIVE, &ph);
        file.resize(0x210, 0);
        file[0x200..0x210].copy_from_slice(b"0123456789abcdef");
        let eh = parse_ehdr(&file, EM_NATIVE, "t").unwrap();
        let h = parse_phdrs(&file, &eh, PAGE, "t").unwrap();
        let mut img = Image::map(&h, &mut Bytes(&file), "t").unwrap();
        assert_eq!(img.size, 0x5000);
        // SAFETY: the image is mapped and readable.
        unsafe {
            assert_eq!(*(img.bias as *const [u8; 4]), *b"\x7fELF");
            let d = (img.bias + 0x1200) as *const u8;
            assert_eq!(core::slice::from_raw_parts(d, 16), b"0123456789abcdef");
            // .bss is zero.
            assert_eq!(*((img.bias + 0x4000) as *const u64), 0);
        }
        img.protect(&h).unwrap();
        assert_eq!(win_protect(img.base), 0x20, "PAGE_EXECUTE_READ");
        assert_eq!(win_protect(img.base + 0x2000), 0x04, "PAGE_READWRITE");
        img.unmap();
    }

    #[test]
    fn segment_outside_the_file_fails() {
        let ph = [
            load(0, 0, 0x2000, 0x2000, PF_R),
            Phdr {
                p_type: PT_DYNAMIC,
                p_vaddr: 0x100,
                p_memsz: 16,
                ..Phdr::default()
            },
        ];
        let file = image(EM_NATIVE, &ph);
        let eh = parse_ehdr(&file, EM_NATIVE, "t").unwrap();
        let h = parse_phdrs(&file, &eh, PAGE, "t").unwrap();
        assert!(Image::map(&h, &mut Bytes(&file), "t").is_err());
    }

    // Objects opened through lx: segments are file mappings (views where
    // the layout allows).

    const MEM_MAPPED: u32 = 0x40000;
    const MEM_PRIVATE: u32 = 0x20000;
    /// The Linux directory the tests' objects are in.
    const DIR: &str = "/linker-image-test";
    /// Set in the child process of [`a_library_in_two_processes`]: the
    /// Windows directory to mount at [`DIR`].
    const CHILD: &str = "ANDRUNA_LINKER_IMAGE_TEST_DIR";

    /// (Windows type, Windows protection) of the page at `a`.
    fn region(a: u64) -> (u32, u32) {
        use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries the address space only.
        unsafe { VirtualQuery(Some(a as *const _), &mut m, core::mem::size_of_val(&m)) };
        (m.Type.0, m.Protect.0)
    }

    /// Whether the page at `a` is in the working set and shareable (the
    /// file's page, not a private copy).
    fn shareable(a: u64) -> bool {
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
                core::mem::size_of::<PSAPI_WORKING_SET_EX_INFORMATION>() as u32,
            )
        }
        .unwrap();
        // SAFETY: the Flags view of the attribute union: bit 0 is `Valid`,
        // bit 15 `Shared`.
        let flags = unsafe { info.VirtualAttributes.Flags };
        flags & 1 != 0 && flags & (1 << 15) != 0
    }

    fn at(a: u64) -> u8 {
        // SAFETY: tests read pages of images they mapped readable.
        unsafe { (a as *const u8).read_volatile() }
    }

    /// Mounts the tests' Windows directory (this process's, or the
    /// parent's in a child) at [`DIR`] and returns it.
    fn lx_dir() -> std::path::PathBuf {
        static DIR_ONCE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        DIR_ONCE
            .get_or_init(|| {
                let d = match std::env::var_os(CHILD) {
                    Some(d) => std::path::PathBuf::from(d),
                    None => {
                        let d = std::env::temp_dir()
                            .join(format!("andruna-linker-image-{}", std::process::id()));
                        let _ = std::fs::remove_dir_all(&d);
                        std::fs::create_dir_all(&d).unwrap();
                        d
                    }
                };
                andruna_lx::fs::mount::mount(DIR, &d).unwrap();
                d
            })
            .clone()
    }

    /// An object whose file page `k` (after the headers) is filled with
    /// `0x10 + k`, written to [`DIR`]`/name`; returns its Linux path.
    fn object(name: &str, ph: &[Phdr], len: usize) -> String {
        let mut file = image(EM_NATIVE, ph);
        let head = file.len();
        file.resize(len, 0);
        for (i, b) in file.iter_mut().enumerate().skip(head) {
            *b = 0x10 + (i / PAGE as usize) as u8;
        }
        let dir = lx_dir();
        if std::env::var_os(CHILD).is_none() {
            std::fs::write(dir.join(name), &file).unwrap();
        }
        format!("{DIR}/{name}")
    }

    fn map_lx(path: &str) -> (Image, Headers) {
        let mut f = crate::guestfs::GuestFile::open(path).unwrap();
        let mut head = vec![0u8; 4096];
        // SAFETY: `head` is writable for its length.
        unsafe { f.copy_to(0, 4096, head.as_mut_ptr()).unwrap() };
        let eh = parse_ehdr(&head, EM_NATIVE, "t").unwrap();
        let h = parse_phdrs(&head, &eh, PAGE, "t").unwrap();
        let img = Image::map(&h, &mut f, "t").unwrap();
        (img, h)
    }

    /// `fault_kind`, which answers `None` while another thread holds lx's
    /// mapping table: the tests run in parallel, so it is asked again.
    fn kind_at(addr: usize) -> andruna_lx::mem::FaultKind {
        for _ in 0..5000 {
            if let Some(k) = andruna_lx::mem::fault_kind(addr) {
                return k;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("no lx mapping at {addr:#x}, or its table stays busy");
    }

    /// Linked for 64 KiB pages: every segment's address agrees with its
    /// file offset modulo 64 KiB.
    fn object_64k(name: &str) -> String {
        let mut dynamic = Phdr {
            p_type: PT_DYNAMIC,
            p_vaddr: 0x28000,
            p_memsz: 16,
            ..Phdr::default()
        };
        dynamic.p_offset = 0x8000;
        let ph = [
            load(0, 0, 0x3000, 0x3000, PF_R),
            load(0x13000, 0x3000, 0x5000, 0x5000, PF_R | PF_X),
            load(0x28000, 0x8000, 0x800, 0x3000, PF_R | PF_W),
            dynamic,
        ];
        object(name, &ph, 0x8800)
    }

    #[test]
    fn segments_of_a_64k_object_are_views() {
        let path = object_64k("o64-views");
        let (mut img, h) = map_lx(&path);
        let b = img.bias;
        assert!(img.file_mapped);
        assert_eq!(b % VIEW_ALIGN, 0);
        // Read-only and code pages are views of the file with their own
        // protection; the contents are the file's.
        for k in 1..3u64 {
            assert_eq!(region(b + k * PAGE), (MEM_MAPPED, 0x02), "PAGE_READONLY");
            assert_eq!(at(b + k * PAGE), 0x10 + k as u8);
        }
        for k in 3..8u64 {
            let a = b + 0x10000 + k * PAGE;
            assert_eq!(region(a), (MEM_MAPPED, 0x20), "PAGE_EXECUTE_READ");
            assert_eq!(at(a), 0x10 + k as u8);
            assert!(shareable(a));
        }
        // The gap before the code is unmapped (the view's hidden pages);
        // the rest of the reservation is PROT_NONE.
        use andruna_lx::mem::FaultKind;
        assert_eq!(kind_at((b + 0x10000) as usize), FaultKind::Unmapped);
        assert_eq!(kind_at((b + 0x12000) as usize), FaultKind::Unmapped);
        assert_eq!(kind_at((b + 0x3000) as usize), FaultKind::Mapped);
        // Data: the file part, zero after p_filesz, then .bss.
        assert_eq!(at(b + 0x28000), 0x18);
        assert_eq!(at(b + 0x28000 + 0x7ff), 0x18);
        assert_eq!(at(b + 0x28800), 0);
        assert_eq!(at(b + 0x2a000), 0);
        // maps names the file and its offsets.
        let maps = String::from_utf8(andruna_lx::mem::maps()).unwrap();
        for want in [
            format!("{:08x}-{:08x} r--p 00000000", b, b + 0x3000),
            format!("{:08x}-{:08x} r-xp 00003000", b + 0x13000, b + 0x18000),
            format!("{:08x}-{:08x} rw-p 00008000", b + 0x28000, b + 0x29000),
        ] {
            assert!(
                maps.lines()
                    .any(|l| l.starts_with(&want) && l.ends_with(&path)),
                "{want} in\n{maps}"
            );
        }
        img.protect(&h).unwrap();
        // Code made writable and written: the write is private.
        let a = b + 0x14000;
        andruna_lx::mem::mprotect(a as usize, PAGE_SIZE, PROT_READ | PROT_WRITE | PROT_EXEC)
            .unwrap();
        // SAFETY: the page was just made writable.
        unsafe { (a as *mut u8).write_volatile(0xcc) };
        assert_eq!(at(a), 0xcc);
        assert!(!shareable(a));
        let (mut img2, _) = map_lx(&path);
        let a2 = img2.bias + 0x14000;
        assert_eq!(at(a2), 0x14, "another load of the object does not see it");
        assert!(shareable(a2));
        let mut f = crate::guestfs::GuestFile::open(&path).unwrap();
        let mut byte = [0u8];
        // SAFETY: `byte` is writable for one byte.
        unsafe { f.copy_to(0x4000, 1, byte.as_mut_ptr()).unwrap() };
        assert_eq!(byte[0], 0x14, "nor does the file");
        img2.unmap();
        img.unmap();
    }

    #[test]
    fn code_of_a_4k_object_is_a_view_past_its_first_64k_block() {
        // lld's layout for 4 KiB pages: each segment one page further in
        // memory than in the file, so only one class of segments can be
        // aligned: the code, which has the most bytes.
        let mut dynamic = Phdr {
            p_type: PT_DYNAMIC,
            p_vaddr: 0x24000,
            p_memsz: 16,
            ..Phdr::default()
        };
        dynamic.p_offset = 0x22000;
        let ph = [
            load(0, 0, 0x2000, 0x2000, PF_R),
            load(0x3000, 0x2000, 0x20000, 0x20000, PF_R | PF_X),
            load(0x24000, 0x22000, 0x1000, 0x2000, PF_R | PF_W),
            dynamic,
        ];
        let path = object("o4k", &ph, 0x23000);
        let (mut img, h) = map_lx(&path);
        let b = img.bias;
        // Code at address = file offset (mod 64 KiB).
        assert_eq!((b + 0x3000) % VIEW_ALIGN, 0x2000);
        // The read-only segment and the head of the code are copies, with
        // the segment's protection; the rest of the code is a view.
        assert_eq!(region(b + PAGE), (MEM_PRIVATE, 0x02));
        let block = (b + 0x3000).next_multiple_of(VIEW_ALIGN);
        assert_eq!(region(block - PAGE), (MEM_PRIVATE, 0x20));
        assert_eq!(region(block), (MEM_MAPPED, 0x20));
        assert_eq!(region(b + 0x22000), (MEM_MAPPED, 0x20));
        for k in 2..0x22u64 {
            assert_eq!(at(b + 0x1000 + k * PAGE), 0x10 + k as u8, "page {k}");
        }
        assert_eq!(at(b + 0x24000), 0x32);
        assert_eq!(at(b + 0x25000), 0);
        // One maps line for the code, copy and view together.
        let maps = String::from_utf8(andruna_lx::mem::maps()).unwrap();
        let want = format!("{:08x}-{:08x} r-xp 00002000", b + 0x3000, b + 0x23000);
        assert!(
            maps.lines()
                .any(|l| l.starts_with(&want) && l.ends_with(&path)),
            "{want} in\n{maps}"
        );
        img.protect(&h).unwrap();
        img.unmap();
    }

    #[test]
    fn a_windows_path_under_a_mount_is_opened_through_lx() {
        let path = object_64k("o64-path");
        let win = lx_dir().join("o64-path");
        assert_eq!(
            crate::guestfs::guest_path_of(&win).as_deref(),
            Some(path.as_str())
        );
        assert_eq!(
            crate::guestfs::guest_path_of(std::path::Path::new(r"C:\no-mount-here\x.so")),
            None
        );
    }

    #[test]
    fn an_object_outside_every_mount_is_mapped_from_its_windows_handle() {
        let dir = std::env::temp_dir().join(format!("andruna-linker-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = lx_dir().join(object_64k("o64-host").rsplit('/').next().unwrap());
        let win = dir.join("o64-host");
        std::fs::copy(&src, &win).unwrap();
        assert_eq!(crate::guestfs::guest_path_of(&win), None);
        let mut f = crate::guestfs::GuestFile::from_host(&win).unwrap();
        let mut head = vec![0u8; 4096];
        // SAFETY: `head` is writable for its length.
        unsafe { f.copy_to(0, 4096, head.as_mut_ptr()).unwrap() };
        let eh = parse_ehdr(&head, EM_NATIVE, "t").unwrap();
        let h = parse_phdrs(&head, &eh, PAGE, "t").unwrap();
        let mut img = Image::map(&h, &mut f, "t").unwrap();
        let a = img.bias + 0x14000;
        assert_eq!(region(a), (MEM_MAPPED, 0x20), "a view, PAGE_EXECUTE_READ");
        assert_eq!(at(a), 0x14);
        drop(f);
        img.unmap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two processes load the same object: its code pages are the same
    /// shareable pages, and a write in one (after `mprotect`) is seen
    /// neither by the other nor in the file.
    #[test]
    fn a_library_in_two_processes() {
        let path = object_64k("o64-two");
        let (mut img, _) = map_lx(&path);
        let a = img.bias + 0x15000;
        assert_eq!(at(a), 0x15);
        assert!(shareable(a));
        andruna_lx::mem::mprotect(a as usize, PAGE_SIZE, PROT_READ | PROT_WRITE | PROT_EXEC)
            .unwrap();
        if std::env::var_os(CHILD).is_some() {
            // The parent wrote this page of its image before starting us.
            // SAFETY: the page was just made writable.
            unsafe { (a as *mut u8).write_volatile(0x77) };
            assert_eq!(at(a + PAGE), 0x16);
            assert!(shareable(a + PAGE), "the next page is still the file's");
            img.unmap();
            return;
        }
        // SAFETY: the page was just made writable.
        unsafe { (a as *mut u8).write_volatile(0xee) };
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "image::tests::a_library_in_two_processes",
                "--exact",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, lx_dir())
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        // The child asserted that it sees 0x15 where we wrote 0xee.
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        assert_eq!(at(a), 0xee, "the child's write is not seen");
        assert_eq!(at(a + PAGE), 0x16);
        assert!(shareable(a + PAGE));
        img.unmap();
    }
}
