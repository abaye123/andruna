//! A zip reader for APKs.
//!
//! Only what an APK may contain is accepted, with the checks Android's
//! own zip code and signature verifier apply:
//!
//! - exactly one end of central directory record, whose comment reaches the
//!   end of the file; no zip64 ([`Archive::parse_bundle`] reads zip64 for
//!   bundle files, which are not APKs and may pass 4 GiB);
//! - the central directory ends where the end record starts, so nothing can
//!   hide between them (the APK Signing Block lies before the central
//!   directory and is found by its position);
//! - stored (0) or deflated (8) entries only, no encryption;
//! - each local header matches its central directory entry, local records
//!   do not overlap and lie before the central directory;
//! - entry names are unique UTF-8 without NUL ([`is_safe_name`] is checked
//!   by whoever extracts an entry to a file);
//! - sizes and CRC-32 are checked when an entry is read.
//!
//! The archive borrows its bytes; [`crate::sys::MappedFile`] maps an APK
//! file read-only for it.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::error::{Code, Result, err};

const EOCD_SIG: u32 = 0x0605_4b50;
const CD_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_LOCATOR_LEN: usize = 20;
/// The fixed part of the zip64 end of central directory record.
const ZIP64_EOCD_LEN: usize = 56;
/// The header id of the zip64 extended information extra field.
const ZIP64_EXTRA_ID: u16 = 1;
const EOCD_LEN: usize = 22;
const CD_LEN: usize = 46;
const LOCAL_LEN: usize = 30;

/// Compression methods an APK may use.
pub const STORED: u16 = 0;
pub const DEFLATED: u16 = 8;

/// One entry of the central directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub method: u16,
    pub flags: u16,
    pub crc32: u32,
    pub compressed_size: u64,
    pub size: u64,
    /// Offset of the local file header.
    pub local_offset: u64,
    /// Offset of the entry's data (after the local header, name and extra).
    pub data_offset: u64,
}

impl Entry {
    /// Offset just past the entry's (compressed) data.
    pub fn data_end(&self) -> u64 {
        self.data_offset + self.compressed_size
    }

    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// A parsed archive over borrowed bytes.
#[derive(Debug)]
pub struct Archive<'a> {
    data: &'a [u8],
    entries: Vec<Entry>,
    by_name: HashMap<String, usize>,
    cd_offset: u64,
    eocd_offset: u64,
    zip64: bool,
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(d: &[u8], o: usize) -> Option<u64> {
    let b: [u8; 8] = d.get(o..o.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(b))
}

/// The data of the zip64 extended information field of an extra field;
/// `None` when the extra field has none or is damaged before it.
fn zip64_extra(mut extra: &[u8]) -> Option<&[u8]> {
    while extra.len() >= 4 {
        let id = u16_at(extra, 0)?;
        let len = u16_at(extra, 2)? as usize;
        let body = extra.get(4..4 + len)?;
        if id == ZIP64_EXTRA_ID {
            return Some(body);
        }
        extra = &extra[4 + len..];
    }
    None
}

/// What an end of central directory record says: the number of entries,
/// the size and offset of the central directory, and where it must end.
struct End {
    entries: u64,
    cd_size: u64,
    cd_offset: u64,
    cd_end: usize,
}

/// Reads the zip64 end of central directory record its locator (at
/// `locator`, right before the end record) points to. Each `classic`
/// value of the end record, with its "see the zip64 record" value, must be
/// that value or agree with the zip64 record, so the two records cannot
/// describe different archives.
fn zip64_end(data: &[u8], locator: usize, classic: [(u64, u64); 3]) -> Result<End> {
    let disk = u32_at(data, locator + 4).unwrap_or(1);
    let offset = u64_at(data, locator + 8).unwrap_or(u64::MAX);
    let disks = u32_at(data, locator + 16).unwrap_or(2);
    if disk != 0 || disks > 1 {
        return bad("multi-disk archives are not supported");
    }
    let at = match (usize::try_from(offset), locator.checked_sub(ZIP64_EOCD_LEN)) {
        (Ok(at), Some(last)) if at <= last => at,
        _ => return bad("zip64 end record is outside the file"),
    };
    if u32_at(data, at) != Some(ZIP64_EOCD_SIG) {
        return bad("zip64 end record is missing");
    }
    // The record's size field counts what follows it (12 bytes in).
    let size = u64_at(data, at + 4).unwrap_or(u64::MAX);
    if size.checked_add(at as u64 + 12) != Some(locator as u64) {
        return bad("zip64 end record does not end at its locator");
    }
    let rec_disk = u32_at(data, at + 16).unwrap_or(1);
    let cd_disk = u32_at(data, at + 20).unwrap_or(1);
    let n_disk = u64_at(data, at + 24).unwrap_or(0);
    let entries = u64_at(data, at + 32).unwrap_or(0);
    let cd_size = u64_at(data, at + 40).unwrap_or(0);
    let cd_offset = u64_at(data, at + 48).unwrap_or(0);
    if rec_disk != 0 || cd_disk != 0 || n_disk != entries {
        return bad("multi-disk archives are not supported");
    }
    for ((value, placeholder), real) in classic.into_iter().zip([entries, cd_size, cd_offset]) {
        if value != placeholder && value != real {
            return bad("the end record and the zip64 end record disagree");
        }
    }
    Ok(End {
        entries,
        cd_size,
        cd_offset,
        cd_end: at,
    })
}

fn bad<T>(m: impl Into<String>) -> Result<T> {

    err(Code::InvalidArchive, m)
}

/// The words of the error for an encrypted entry ([`is_encryption_error`]).
const ENCRYPTED: &str = "is encrypted";

/// True when `e` is [`Archive::parse`] refusing an encrypted entry (a
/// bundle tells the user so instead of calling the file damaged).
pub fn is_encryption_error(e: &crate::Error) -> bool {
    e.code == Code::InvalidArchive && e.message.ends_with(ENCRYPTED)
}

/// Checks that an entry name is a safe relative path.
pub fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.contains(':')
        && name.split('/').all(|s| s != ".." && s != ".")
}

/// Finds the end of central directory record: the last signature whose
/// comment length reaches exactly the end of the file.
fn find_eocd(data: &[u8]) -> Result<usize> {
    if data.len() < EOCD_LEN {
        return bad("file is too small to be a zip archive");
    }
    let lowest = data.len().saturating_sub(EOCD_LEN + u16::MAX as usize);
    let mut pos = data.len() - EOCD_LEN;
    loop {
        if u32_at(data, pos) == Some(EOCD_SIG) {
            let comment = u16_at(data, pos + 20).unwrap_or(0) as usize;
            if pos + EOCD_LEN + comment == data.len() {
                return Ok(pos);
            }
        }
        if pos == lowest {
            return bad("no end of central directory record (not a zip archive)");
        }
        pos -= 1;
    }
}

impl<'a> Archive<'a> {
    /// Parses the central directory and all local headers of an APK.
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        Self::parse_with(data, false)
    }

    /// [`Self::parse`] for a bundle file (`.apks`, `.xapk`, `.apkm`,
    /// `.zip`), which is not read by Android and may be of 4 GiB or more:
    /// zip64 records are read, with the same checks. [`Self::is_zip64`]
    /// tells whether the archive had any.
    pub fn parse_bundle(data: &'a [u8]) -> Result<Self> {
        Self::parse_with(data, true)
    }

    fn parse_with(data: &'a [u8], zip64: bool) -> Result<Self> {
        let eocd = find_eocd(data)?;
        let locator = eocd
            .checked_sub(ZIP64_LOCATOR_LEN)
            .filter(|&at| u32_at(data, at) == Some(ZIP64_LOCATOR_SIG));
        if locator.is_some() && !zip64 {
            return bad("zip64 archives are not supported");
        }
        let disk = u16_at(data, eocd + 4).unwrap_or(1);
        let cd_disk = u16_at(data, eocd + 6).unwrap_or(1);
        let n_disk = u16_at(data, eocd + 8).unwrap_or(0);
        let n_total = u16_at(data, eocd + 10).unwrap_or(0);
        let cd_size = u32_at(data, eocd + 12).unwrap_or(0) as u64;
        let cd_offset = u32_at(data, eocd + 16).unwrap_or(0) as u64;
        let end = match locator {
            Some(locator) => {
                if (disk != 0 && disk != u16::MAX) || (cd_disk != 0 && cd_disk != u16::MAX) {
                    return bad("multi-disk archives are not supported");
                }
                zip64_end(
                    data,
                    locator,
                    [
                        (n_total as u64, u16::MAX as u64),
                        (cd_size, u32::MAX as u64),
                        (cd_offset, u32::MAX as u64),
                    ],
                )?
            }
            None => {
                if disk != 0 || cd_disk != 0 || n_disk != n_total {
                    return bad("multi-disk archives are not supported");
                }
                if n_total == u16::MAX
                    || cd_size == u32::MAX as u64
                    || cd_offset == u32::MAX as u64
                {
                    return bad(if zip64 {
                        "the end record needs a zip64 end record, which is missing"
                    } else {
                        "zip64 archives are not supported"
                    });
                }
                End {
                    entries: n_total as u64,
                    cd_size,
                    cd_offset,
                    cd_end: eocd,
                }
            }
        };
        let n_total = end.entries;
        let cd_size = end.cd_size;
        let cd_offset = end.cd_offset;
        let cd_end = end.cd_end;
        let mut is_zip64 = locator.is_some();
        if cd_offset.checked_add(cd_size) != Some(cd_end as u64) {
            return bad(format!(
                "central directory ({cd_offset} + {cd_size}) does not end at the end record ({cd_end})"
            ));
        }
        // Every entry takes at least its fixed part (a count from the file
        // must not size an allocation before this).
        if n_total > cd_size / CD_LEN as u64 {
            return bad("central directory is too small for its entries");
        }
        let mut entries = Vec::with_capacity(n_total as usize);
        let mut by_name = HashMap::with_capacity(n_total as usize);
        let mut p = cd_offset as usize;
        for i in 0..n_total {
            if u32_at(data, p) != Some(CD_SIG) || p + CD_LEN > cd_end {
                return bad(format!("central directory entry {i} is damaged"));
            }
            let flags = u16_at(data, p + 8).unwrap_or(0);
            let method = u16_at(data, p + 10).unwrap_or(0);
            let crc32 = u32_at(data, p + 16).unwrap_or(0);
            let mut csize = u32_at(data, p + 20).unwrap_or(0) as u64;
            let mut size = u32_at(data, p + 24).unwrap_or(0) as u64;
            let name_len = u16_at(data, p + 28).unwrap_or(0) as usize;
            let extra_len = u16_at(data, p + 30).unwrap_or(0) as usize;
            let comment_len = u16_at(data, p + 32).unwrap_or(0) as usize;
            let mut local = u32_at(data, p + 42).unwrap_or(0) as u64;
            let next = p + CD_LEN + name_len + extra_len + comment_len;
            if next > cd_end {
                return bad(format!(
                    "central directory entry {i} runs past the directory"
                ));
            }
            let raw_name = &data[p + CD_LEN..p + CD_LEN + name_len];
            let name = match std::str::from_utf8(raw_name) {
                Ok(n) => n.to_string(),
                Err(_) => return bad(format!("entry {i} has a name that is not UTF-8")),
            };
            if name.is_empty() || name.contains('\0') {
                return bad(format!("entry {i} has an empty name or a name with NUL"));
            }
            if flags & 1 != 0 {
                return bad(format!("entry `{name}` {ENCRYPTED}"));
            }
            if method != STORED && method != DEFLATED {
                return bad(format!("entry `{name}` uses compression method {method}"));
            }
            if csize == u32::MAX as u64 || size == u32::MAX as u64 || local == u32::MAX as u64 {
                if !zip64 {
                    return bad("zip64 archives are not supported");
                }
                // The zip64 field holds, in this order, only the values
                // whose 32-bit field is all ones.
                let extra = &data[p + CD_LEN + name_len..p + CD_LEN + name_len + extra_len];
                let mut wide = zip64_extra(extra).unwrap_or(&[]);
                for v in [&mut size, &mut csize, &mut local] {
                    if *v == u32::MAX as u64 {
                        let Some(real) = u64_at(wide, 0) else {
                            return bad(format!("entry `{name}` lacks its zip64 sizes"));
                        };
                        *v = real;
                        wide = &wide[8..];
                    }
                }
                is_zip64 = true;
            }
            if method == STORED && csize != size {
                return bad(format!("stored entry `{name}` has different sizes"));
            }
            // Local header.
            let lp = local as usize;
            if local >= cd_offset || u32_at(data, lp) != Some(LOCAL_SIG) {
                return bad(format!("local header of `{name}` is missing"));
            }
            let l_name_len = u16_at(data, lp + 26).unwrap_or(0) as usize;
            let l_extra_len = u16_at(data, lp + 28).unwrap_or(0) as usize;
            let l_method = u16_at(data, lp + 8).unwrap_or(0);
            if data.get(lp + LOCAL_LEN..lp + LOCAL_LEN + l_name_len) != Some(raw_name) {
                return bad(format!("local header of `{name}` names another file"));
            }
            if l_method != method {
                return bad(format!(
                    "local header of `{name}` has another compression method"
                ));
            }
            let data_offset = local + (LOCAL_LEN + l_name_len + l_extra_len) as u64;
            if data_offset.checked_add(csize).is_none_or(|end| end > cd_offset) {
                return bad(format!("data of `{name}` runs into the central directory"));
            }
            if by_name.insert(name.clone(), entries.len()).is_some() {
                return bad(format!("entry `{name}` appears twice"));
            }
            entries.push(Entry {
                name,
                method,
                flags,
                crc32,
                compressed_size: csize,
                size,
                local_offset: local,
                data_offset,
            });
            p = next;
        }
        if p != cd_end {
            return bad("central directory has trailing bytes");
        }
        // Local records must not overlap (overlapping entries are a zip
        // bomb and a way to show different content to different readers).
        let mut spans: Vec<(u64, u64)> = entries
            .iter()
            .map(|e| (e.local_offset, e.data_end()))
            .collect();
        spans.sort_unstable();
        for w in spans.windows(2) {
            if w[1].0 < w[0].1 {
                return bad("entries overlap");
            }
        }
        Ok(Self {
            data,
            entries,
            by_name,
            cd_offset,
            eocd_offset: eocd as u64,
            zip64: is_zip64,
        })
    }

    /// The whole file.
    pub fn bytes(&self) -> &'a [u8] {
        self.data
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.by_name.get(name).map(|&i| &self.entries[i])
    }

    /// Whether the archive has zip64 records ([`Self::parse_bundle`]
    /// only; an APK must not).
    pub fn is_zip64(&self) -> bool {
        self.zip64
    }

    /// Offset of the central directory.
    pub fn cd_offset(&self) -> u64 {
        self.cd_offset
    }

    /// Offset of the end of central directory record.
    pub fn eocd_offset(&self) -> u64 {
        self.eocd_offset
    }

    /// End of the last local record (where an APK Signing Block may start).
    pub fn entries_end(&self) -> u64 {
        self.entries.iter().map(Entry::data_end).max().unwrap_or(0)
    }

    /// The entry's data as stored (compressed or not).
    pub fn raw(&self, e: &Entry) -> &'a [u8] {
        &self.data[e.data_offset as usize..e.data_end() as usize]
    }

    /// The entry's uncompressed contents, size and CRC-32 checked. `limit`
    /// bounds the uncompressed size accepted.
    pub fn read_limited(&self, e: &Entry, limit: u64) -> Result<Cow<'a, [u8]>> {
        if e.size > limit {
            return bad(format!("entry `{}` is larger than {limit} bytes", e.name));
        }
        let raw = self.raw(e);
        let out: Cow<'a, [u8]> = match e.method {
            STORED => Cow::Borrowed(raw),
            _ => {
                let v = miniz_oxide::inflate::decompress_to_vec_with_limit(raw, e.size as usize)
                    .map_err(|_| {
                        crate::Error::new(
                            Code::InvalidArchive,
                            format!("entry `{}` does not inflate to its size", e.name),
                        )
                    })?;
                Cow::Owned(v)
            }
        };
        if out.len() as u64 != e.size {
            return bad(format!("entry `{}` has the wrong size", e.name));
        }
        if crc32fast::hash(&out) != e.crc32 {
            return bad(format!("entry `{}` fails its CRC-32 check", e.name));
        }
        Ok(out)
    }

    /// [`Self::read_limited`] with a 1 GiB bound.
    pub fn read(&self, e: &Entry) -> Result<Cow<'a, [u8]>> {
        self.read_limited(e, 1 << 30)
    }

    /// Writes the entry's uncompressed contents to `out` in pieces (an
    /// entry of a bundle may be larger than the memory to spare), checking
    /// size and CRC-32; returns the size.
    pub fn extract_to(&self, e: &Entry, out: &mut dyn std::io::Write) -> Result<u64> {
        use miniz_oxide::inflate::stream::{InflateState, inflate};
        use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};
        let io = |x: std::io::Error| crate::Error::new(Code::Io, format!("`{}`: {x}", e.name));
        let raw = self.raw(e);
        let mut crc = crc32fast::Hasher::new();
        let mut written = 0u64;
        if e.method == STORED {
            for chunk in raw.chunks(1 << 20) {
                crc.update(chunk);
                out.write_all(chunk).map_err(io)?;
            }
            written = raw.len() as u64;
        } else {
            let mut state = InflateState::new_boxed(DataFormat::Raw);
            let mut buf = vec![0u8; 1 << 20];
            let mut input = raw;
            loop {
                let r = inflate(&mut state, input, &mut buf, MZFlush::None);
                input = &input[r.bytes_consumed..];
                let chunk = &buf[..r.bytes_written];
                written += chunk.len() as u64;
                if written > e.size {
                    return bad(format!("entry `{}` inflates past its size", e.name));
                }
                crc.update(chunk);
                out.write_all(chunk).map_err(io)?;
                match r.status {
                    Ok(MZStatus::StreamEnd) => break,
                    Ok(_) if r.bytes_consumed == 0 && r.bytes_written == 0 => {
                        return bad(format!("entry `{}` ends early", e.name));
                    }
                    Ok(_) => {}
                    Err(MZError::Buf) if input.is_empty() && r.bytes_written == 0 => {
                        return bad(format!("entry `{}` ends early", e.name));
                    }
                    Err(MZError::Buf) => {}
                    Err(_) => return bad(format!("entry `{}` does not inflate", e.name)),
                }
            }
        }
        if written != e.size {
            return bad(format!("entry `{}` has the wrong size", e.name));
        }
        if crc.finalize() != e.crc32 {
            return bad(format!("entry `{}` fails its CRC-32 check", e.name));
        }
        Ok(written)
    }

    /// Reads an entry by name; `Ok(None)` when it does not exist.
    pub fn read_name(&self, name: &str) -> Result<Option<Cow<'a, [u8]>>> {
        match self.find(name) {
            Some(e) => self.read(e).map(Some),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::zipw::{ZipEntry, ZipWriter};

    fn sample() -> Vec<u8> {
        let mut w = ZipWriter::new();
        w.add(ZipEntry::stored("AndroidManifest.xml", b"manifest".to_vec()).align(4));
        w.add(ZipEntry::deflated("classes.dex", vec![7u8; 5000]));
        w.add(ZipEntry::stored("lib/x86_64/libx.so", vec![1u8; 100]).align(4096));
        w.finish()
    }

    #[test]
    fn reads_stored_and_deflated() {
        let data = sample();
        let a = Archive::parse(&data).unwrap();
        assert_eq!(a.entries().len(), 3);
        assert_eq!(
            &*a.read_name("AndroidManifest.xml").unwrap().unwrap(),
            b"manifest"
        );
        assert_eq!(
            &*a.read_name("classes.dex").unwrap().unwrap(),
            &[7u8; 5000][..]
        );
        let so = a.find("lib/x86_64/libx.so").unwrap();
        assert_eq!(so.data_offset % 4096, 0);
        assert_eq!(a.find("AndroidManifest.xml").unwrap().data_offset % 4, 0);
        assert!(a.read_name("missing").unwrap().is_none());
    }

    #[test]
    fn extracts_in_pieces() {
        // Larger than the 1 MiB piece, not repetitive enough to fit one.
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut w = ZipWriter::new();
        w.add(ZipEntry::deflated("big.obb", big.clone()));
        w.add(ZipEntry::stored("stored.bin", big[..1000].to_vec()));
        let data = w.finish();
        let a = Archive::parse(&data).unwrap();
        let mut out = Vec::new();
        a.extract_to(a.find("big.obb").unwrap(), &mut out).unwrap();
        assert!(out == big);
        out.clear();
        a.extract_to(a.find("stored.bin").unwrap(), &mut out)
            .unwrap();
        assert_eq!(out, &big[..1000]);
        // A flipped byte in the compressed data fails the check.
        let e = a.find("big.obb").unwrap().clone();
        let mut bad = data.clone();
        bad[e.data_offset as usize + 1000] ^= 0x55;
        let a = Archive::parse(&bad).unwrap();
        assert!(a.extract_to(&e, &mut Vec::new()).is_err());
    }

    #[test]
    fn rejects_damage() {
        let data = sample();
        // Truncations never panic and never parse.
        for cut in [0, 10, data.len() - 1, data.len() - 22] {
            assert!(Archive::parse(&data[..cut]).is_err(), "cut {cut}");
        }
        // A flipped byte inside deflated data fails inflate or CRC.
        let a = Archive::parse(&data).unwrap();
        let dex = a.find("classes.dex").unwrap().clone();
        let mut bad = data.clone();
        bad[dex.data_offset as usize + 3] ^= 0x55;
        let b = Archive::parse(&bad).unwrap();
        assert!(b.read(&dex).is_err());
        // Bytes appended after the end record.
        let mut tail = data.clone();
        tail.push(0);
        assert!(Archive::parse(&tail).is_err());
    }

    #[test]
    fn rejects_unsafe_and_duplicate_names() {
        for name in ["../x", "a/../b", "/abs", "a\\b", "c:x", "a/./b", ""] {
            assert!(!is_safe_name(name), "{name}");
        }
        assert!(is_safe_name("lib/x86_64/libx.so"));
        let mut w = ZipWriter::new();
        w.add(ZipEntry::stored("a\0b", b"x".to_vec()));
        assert!(Archive::parse(&w.finish()).is_err());
        let mut w = ZipWriter::new();
        w.add(ZipEntry::stored("a", b"1".to_vec()));
        w.add(ZipEntry::stored("a", b"2".to_vec()));
        assert!(Archive::parse(&w.finish()).is_err());
    }

    fn sample_zip64() -> Vec<u8> {
        let mut w = ZipWriter::new();
        w.add(ZipEntry::stored("base.apk", b"PK\x03\x04 not really".to_vec()));
        w.add(ZipEntry::deflated("main.obb", vec![9u8; 70_000]));
        w.finish_zip64()
    }

    #[test]
    fn zip64_is_read_for_bundles_only() {
        let data = sample_zip64();
        // An APK keeps Android's rule.
        let e = Archive::parse(&data).unwrap_err();
        assert!(e.message.contains("zip64"), "{e:?}");
        let a = Archive::parse_bundle(&data).unwrap();
        assert!(a.is_zip64());
        assert_eq!(a.entries().len(), 2);
        let obb = a.find("main.obb").unwrap();
        assert_eq!(obb.size, 70_000);
        let mut out = Vec::new();
        a.extract_to(obb, &mut out).unwrap();
        assert!(out == vec![9u8; 70_000]);
        assert_eq!(
            &*a.read_name("base.apk").unwrap().unwrap(),
            b"PK\x03\x04 not really"
        );
        // An archive without zip64 records reads the same either way.
        let plain = sample();
        let a = Archive::parse_bundle(&plain).unwrap();
        assert!(!a.is_zip64());
        assert_eq!(a.entries(), Archive::parse(&plain).unwrap().entries());
    }

    #[test]
    fn zip64_damage_is_refused() {
        let data = sample_zip64();
        let eocd = data.len() - EOCD_LEN;
        let locator = eocd - ZIP64_LOCATOR_LEN;
        let record = locator - ZIP64_EOCD_LEN;
        assert_eq!(u32_at(&data, record), Some(ZIP64_EOCD_SIG));
        // The locator points elsewhere.
        let mut d = data.clone();
        d[locator + 8] ^= 1;
        assert!(Archive::parse_bundle(&d).is_err());
        // The zip64 record claims more entries than the directory holds.
        let mut d = data.clone();
        d[record + 24] = 3;
        d[record + 32] = 3;
        assert!(Archive::parse_bundle(&d).is_err());
        // A count no directory of this size can hold.
        let mut d = data.clone();
        d[record + 30] = 0xff;
        d[record + 38] = 0xff;
        assert!(Archive::parse_bundle(&d).is_err());
        // The end record names a directory offset the zip64 record does not.
        let mut d = data.clone();
        d[eocd + 16..eocd + 20].copy_from_slice(&7u32.to_le_bytes());
        assert!(Archive::parse_bundle(&d).is_err());
        // The end record points at a zip64 record that is not there.
        let mut d = data[..record].to_vec();
        d.extend_from_slice(&data[eocd..]);
        assert!(Archive::parse_bundle(&d).is_err());
        // An entry without its zip64 sizes: the field's id is changed.
        let a = Archive::parse_bundle(&data).unwrap();
        let cd = a.cd_offset() as usize;
        let extra = cd + CD_LEN + "base.apk".len();
        assert_eq!(u16_at(&data, extra), Some(ZIP64_EXTRA_ID));
        let mut d = data.clone();
        d[extra] = 0x77;
        assert!(Archive::parse_bundle(&d).is_err());
        // A size past the file.
        let mut d = data.clone();
        d[extra + 4 + 8 + 7] = 0x7f;
        assert!(Archive::parse_bundle(&d).is_err());
    }

    #[test]
    fn arbitrary_zip64_bytes_never_panic() {
        let base = sample_zip64();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..3000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let mut d = base.clone();
            let n = (x % 6) as usize + 1;
            for k in 0..n {
                // Mostly in the directory and the end records, where the
                // 64-bit values are.
                let tail = d.len().min(400);
                let back = ((x >> (k * 8)) as usize).wrapping_mul(2654435761) % tail;
                let pos = d.len() - 1 - back;
                d[pos] ^= (x >> 32) as u8 | 1;
            }
            if let Ok(a) = Archive::parse_bundle(&d) {
                for e in a.entries().to_vec() {
                    let _ = a.read(&e);
                }
            }
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        let base = sample();

        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..3000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let mut d = base.clone();
            let n = (x % 6) as usize + 1;
            for k in 0..n {
                let pos = ((x >> (k * 8)) as usize).wrapping_mul(2654435761) % d.len();
                d[pos] ^= (x >> 32) as u8 | 1;
            }
            if let Ok(a) = Archive::parse(&d) {
                for e in a.entries().to_vec() {
                    let _ = a.read(&e);
                }
            }
        }
    }
}
