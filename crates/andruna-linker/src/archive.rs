//! Objects stored in a zip archive, named `<archive>!/<entry>` as bionic
//! names them: an APK whose native libraries are not extracted
//! (`android:extractNativeLibs="false"`) is on the class loader's library
//! path as `base.apk!/lib/<abi>`, and its libraries are mapped from the
//! archive.
//!
//! As bionic requires, the entry must be stored (not compressed) and its
//! data must start on a page boundary, so that segments map straight from
//! the archive file.

use crate::error::{Error, Result};
use crate::image::{PAGE, SegmentSource};

/// The separator between an archive path and an entry name.
pub const SEPARATOR: &str = "!/";

/// Splits `archive!/entry`; `None` for a plain path.
pub fn split(path: &str) -> Option<(&str, &str)> {
    let i = path.find(SEPARATOR)?;
    let (zip, entry) = (&path[..i], &path[i + SEPARATOR.len()..]);
    (!zip.is_empty() && !entry.is_empty()).then_some((zip, entry))
}

/// Where an entry's bytes are in the archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub offset: u64,
    pub len: u64,
}

const EOCD_SIG: u32 = 0x0605_4b50;
const CDH_SIG: u32 = 0x0201_4b50;
const LFH_SIG: u32 = 0x0403_4b50;
const STORED: u16 = 0;

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn read(src: &mut dyn SegmentSource, off: u64, len: usize) -> Result<Vec<u8>> {
    let mut v = vec![0u8; len];
    // SAFETY: `v` is writable for `len` bytes.
    unsafe { src.copy_to(off, len as u64, v.as_mut_ptr())? };
    Ok(v)
}

/// Finds `name` in the archive of `size` bytes read through `src`:
/// `Ok(None)` when the archive has no such entry, an error when the
/// archive is malformed or the entry cannot be mapped.
pub fn find(
    src: &mut dyn SegmentSource,
    size: u64,
    name: &str,
    what: &str,
) -> Result<Option<Entry>> {
    let bad = |why: &str| Error::new(format!("\"{what}\": {why}"));
    // The end of central directory record is in the last 64 KiB + 22 bytes.
    let tail_len = size.min(0xffff + 22);
    if tail_len < 22 {
        return Err(bad("not a zip archive"));
    }
    let tail = read(src, size - tail_len, tail_len as usize)?;
    let eocd = (0..=tail.len() - 22)
        .rev()
        .find(|&i| u32_at(&tail, i) == Some(EOCD_SIG))
        .ok_or_else(|| bad("not a zip archive (no end of central directory)"))?;
    let cd_size = u64::from(u32_at(&tail, eocd + 12).unwrap_or(0));
    let cd_off = u64::from(u32_at(&tail, eocd + 16).unwrap_or(0));
    if cd_off == 0xffff_ffff || cd_size == 0xffff_ffff {
        return Err(bad("zip64 archives are not supported"));
    }
    if cd_off.checked_add(cd_size).is_none_or(|e| e > size) || cd_size > 64 << 20 {
        return Err(bad("the central directory is outside the archive"));
    }
    let cd = read(src, cd_off, cd_size as usize)?;
    let mut i = 0usize;
    while i + 46 <= cd.len() {
        if u32_at(&cd, i) != Some(CDH_SIG) {
            return Err(bad("malformed central directory"));
        }
        let method = u16_at(&cd, i + 10).unwrap_or(0xffff);
        let csize = u64::from(u32_at(&cd, i + 20).unwrap_or(0));
        let usize_ = u64::from(u32_at(&cd, i + 24).unwrap_or(0));
        let nlen = usize::from(u16_at(&cd, i + 28).unwrap_or(0));
        let elen = usize::from(u16_at(&cd, i + 30).unwrap_or(0));
        let clen = usize::from(u16_at(&cd, i + 32).unwrap_or(0));
        let lho = u64::from(u32_at(&cd, i + 42).unwrap_or(0));
        let n = cd
            .get(i + 46..i + 46 + nlen)
            .ok_or_else(|| bad("malformed central directory"))?;
        if n == name.as_bytes() {
            if method != STORED || csize != usize_ {
                return Err(bad(&format!("\"{name}\" is compressed in the archive")));
            }
            let lfh = read(src, lho, 30)?;
            if u32_at(&lfh, 0) != Some(LFH_SIG) {
                return Err(bad("malformed local file header"));
            }
            let off = lho
                + 30
                + u64::from(u16_at(&lfh, 26).unwrap_or(0))
                + u64::from(u16_at(&lfh, 28).unwrap_or(0));
            if off.checked_add(csize).is_none_or(|e| e > size) {
                return Err(bad(&format!("\"{name}\" is outside the archive")));
            }
            if off % PAGE != 0 {
                return Err(bad(&format!(
                    "\"{name}\" is not page aligned in the archive (offset {off:#x})"
                )));
            }
            return Ok(Some(Entry {
                offset: off,
                len: csize,
            }));
        }
        i += 46 + nlen + elen + clen;
    }
    Ok(None)
}

/// A source restricted to one archive entry.
pub struct EntrySource<'a> {
    pub inner: Box<dyn SegmentSource + 'a>,
    pub entry: Entry,
}

impl SegmentSource for EntrySource<'_> {
    unsafe fn copy_to(&mut self, off: u64, len: u64, dst: *mut u8) -> Result<()> {
        if off.checked_add(len).is_none_or(|e| e > self.entry.len) {
            return Err(Error::new("segment outside the archive entry"));
        }
        // SAFETY: forwarded caller contract.
        unsafe { self.inner.copy_to(self.entry.offset + off, len, dst) }
    }

    fn lx_fd(&self) -> Option<i32> {
        self.inner.lx_fd()
    }

    fn file_offset(&self) -> u64 {
        self.inner.file_offset() + self.entry.offset
    }

    fn ident(&self) -> Option<(u64, u64)> {
        self.inner.ident()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Bytes;

    /// A stored zip with one entry whose data starts at `align`.
    fn zip(name: &str, data: &[u8], align: usize, deflated: bool) -> Vec<u8> {
        let mut z = Vec::new();
        let pad = {
            let base = 30 + name.len();
            (align - base % align) % align
        };
        let method: u16 = if deflated { 8 } else { 0 };
        z.extend_from_slice(&LFH_SIG.to_le_bytes());
        z.extend_from_slice(&[20, 0, 0, 0]);
        z.extend_from_slice(&method.to_le_bytes());
        z.extend_from_slice(&[0; 8]); // time, date, crc
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&(pad as u16).to_le_bytes());
        z.extend_from_slice(name.as_bytes());
        z.extend(std::iter::repeat_n(0u8, pad));
        z.extend_from_slice(data);
        let cd = z.len();
        z.extend_from_slice(&CDH_SIG.to_le_bytes());
        z.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
        z.extend_from_slice(&method.to_le_bytes());
        z.extend_from_slice(&[0; 8]);
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&[0; 12]); // extra, comment, disk, attrs
        z.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        z.extend_from_slice(name.as_bytes());
        let cd_len = z.len() - cd;
        z.extend_from_slice(&EOCD_SIG.to_le_bytes());
        z.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend_from_slice(&(cd_len as u32).to_le_bytes());
        z.extend_from_slice(&(cd as u32).to_le_bytes());
        z.extend_from_slice(&[0, 0]);
        z
    }

    #[test]
    fn splits_archive_paths() {
        assert_eq!(
            split("/data/app/p/base.apk!/lib/x86_64/libx.so"),
            Some(("/data/app/p/base.apk", "lib/x86_64/libx.so"))
        );
        assert_eq!(split("/system/lib64/libc.so"), None);
        assert_eq!(split("!/x"), None);
        assert_eq!(split("a.apk!/"), None);
    }

    #[test]
    fn finds_page_aligned_stored_entries() {
        let z = zip("lib/x86_64/libx.so", b"\x7fELF-data", 4096, false);
        let e = find(&mut Bytes(&z), z.len() as u64, "lib/x86_64/libx.so", "t")
            .unwrap()
            .unwrap();
        assert_eq!(e.offset, 4096);
        assert_eq!(e.len, 9);
        let mut s = EntrySource {
            inner: Box::new(Bytes(&z)),
            entry: e,
        };
        assert_eq!(s.file_offset(), 4096);
        let mut b = [0u8; 4];
        // SAFETY: `b` is writable for 4 bytes.
        unsafe { s.copy_to(0, 4, b.as_mut_ptr()).unwrap() };
        assert_eq!(&b, b"\x7fELF");
        // SAFETY: as above.
        assert!(unsafe { s.copy_to(8, 4, b.as_mut_ptr()) }.is_err());
        let missing = find(&mut Bytes(&z), z.len() as u64, "lib/x86_64/liby.so", "t!/y");
        assert_eq!(missing, Ok(None));
    }

    #[test]
    fn rejects_unaligned_and_compressed_entries() {
        let z = zip("lib/libx.so", b"data", 4, false);
        let e = find(&mut Bytes(&z), z.len() as u64, "lib/libx.so", "t").unwrap_err();
        assert!(e.message().contains("not page aligned"), "{e}");
        let z = zip("lib/libx.so", b"data", 4096, true);
        let e = find(&mut Bytes(&z), z.len() as u64, "lib/libx.so", "t").unwrap_err();
        assert!(e.message().contains("compressed"), "{e}");
        assert!(find(&mut Bytes(b"not a zip at all, really"), 24, "x", "t").is_err());
    }
}
