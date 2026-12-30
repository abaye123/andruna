//! Where a picture or a video says it was taken: the bytes an app without
//! `ACCESS_MEDIA_LOCATION` may not read (ADR 0255), as Android's
//! MediaProvider redacts them: the GPS tags of EXIF, the GPS properties of
//! XMP, and the location boxes of MP4 and QuickTime files.
//!
//! The files are untrusted, as for [`crate::filemeta`]: every number is
//! checked, every loop goes forward and the work is bounded. Here a file
//! that costs too much, or cannot be read, is an error and not a file
//! without a location; one that makes no sense where its location would be
//! has none that a reader finds.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};

/// The most bytes that one file may have looked at.
const MAX_BYTES: usize = 32 << 20;
/// The most reads of the drive for it: this many, and one for each so many
/// bytes of the file, as a long video in fragments has a box or more every
/// second.
const MAX_READS: u64 = 65_536;
const READ_PER: u64 = 64 << 10;
/// How much one read gets at least: boxes that follow each other cost one.
const WINDOW: usize = 4096;
/// The most directories of one EXIF block, and parts of a HEIF's items.
const MAX_DIRECTORIES: usize = 4096;
const MAX_EXTENTS: usize = 65_536;
/// The most places of one file that say it.
const MAX_CUTS: usize = 65_536;
/// How deep boxes are looked into.
const MAX_DEPTH: usize = 12;

/// The identifier of an XMP packet in a JPEG.
const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const XMP_MORE: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
/// The `uuid` box of an XMP packet.
const XMP_UUID: [u8; 16] = [
    0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3, 0xAF, 0xAC,
];

/// What an app reads in place of the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Zero,
    /// In XML, which stays well formed.
    Space,
    /// The type of a box that players skip (`free`).
    Free,
}

/// Bytes `at..at + len` of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub at: u64,
    pub len: u64,
    pub fill: Fill,
}

/// Why a part of a file is not looked at any further.
enum Stop {
    /// It makes no sense there.
    Sense,
    Failed(io::Error),
}

type Look<T> = Result<T, Stop>;

/// The bytes of `f` that say where it was made; none for a file that does
/// not, or of a kind that is no picture or video. They are in the file, one
/// after another, and none has a byte of another.
pub fn find(f: &mut (impl Read + Seek)) -> io::Result<Vec<Cut>> {
    let len = f.seek(SeekFrom::End(0))?;
    let mut s = Finder {
        f,
        len,
        bytes: MAX_BYTES,
        reads: MAX_READS + len / READ_PER,
        window: (0, Vec::new()),
        cuts: Vec::new(),
    };
    let mut head = s.some(0, 16).or_else(sense)?;
    head.resize(16, 0);
    let r = match &head[..] {
        [0xFF, 0xD8, ..] => s.jpeg(0),
        [0x89, b'P', b'N', b'G', ..] => s.png(),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => s.webp(),
        [b'F', b'U', b'J', b'I', b'F', b'I', b'L', b'M', ..] => s
            .get(84, 4)
            .and_then(|b| s.jpeg(u32::from_be_bytes([b[0], b[1], b[2], b[3]]).into())),
        // TIFF, and the raw pictures of cameras (DNG and others).
        [b'I', b'I', ..] | [b'M', b'M', ..] => s.tiff(0, len),
        // `ftyp`, or an old QuickTime file, which starts with another box.
        [
            _,
            _,
            _,
            _,
            b'a'..=b'z',
            b'a'..=b'z',
            b'a'..=b'z',
            b'a'..=b'z',
            ..,
        ] => s.boxes(0, len, 0),
        _ => Ok(()),
    };
    r.or_else(sense)?;
    s.merge();
    Ok(s.cuts)
}

/// What was found before the file stopped making sense counts.
fn sense<T: Default>(e: Stop) -> io::Result<T> {
    match e {
        Stop::Sense => Ok(T::default()),
        Stop::Failed(e) => Err(e),
    }
}

fn too_much() -> Stop {
    Stop::Failed(io::Error::other(
        "the file's location takes too much to find",
    ))
}

fn be(b: &[u8]) -> u64 {
    b.iter().fold(0, |v, b| v << 8 | u64::from(*b))
}

struct Finder<'a, T> {
    f: &'a mut T,
    len: u64,
    bytes: usize,
    reads: u64,
    /// What was read last, and where it is.
    window: (u64, Vec<u8>),
    cuts: Vec<Cut>,
}

impl<T: Read + Seek> Finder<'_, T> {
    fn get(&mut self, at: u64, n: usize) -> Look<Vec<u8>> {
        if at.checked_add(n as u64).is_none_or(|end| end > self.len) {
            return Err(Stop::Sense);
        }
        self.bytes = self.bytes.checked_sub(n).ok_or_else(too_much)?;
        if let Some(b) = self.seen(at, n) {
            return Ok(b);
        }
        self.reads = self.reads.checked_sub(1).ok_or_else(too_much)?;
        let left = usize::try_from(self.len - at).unwrap_or(usize::MAX);
        let mut b = vec![0; n.max(WINDOW.min(left))];
        self.f
            .seek(SeekFrom::Start(at))
            .and_then(|_| self.f.read_exact(&mut b))
            .map_err(Stop::Failed)?;
        self.window = (at, b);
        self.seen(at, n).ok_or(Stop::Sense)
    }

    /// `n` bytes at `at`, when the last read had them.
    fn seen(&self, at: u64, n: usize) -> Option<Vec<u8>> {
        let from = usize::try_from(at.checked_sub(self.window.0)?).ok()?;
        let b = self.window.1.get(from..from.checked_add(n)?)?;
        Some(b.to_vec())
    }

    fn some(&mut self, at: u64, n: usize) -> Look<Vec<u8>> {
        let left = self.len.checked_sub(at).ok_or(Stop::Sense)?;
        self.get(at, usize::try_from(left).map_or(n, |l| l.min(n)))
    }

    /// `at..end`, whatever its size.
    fn all(&mut self, at: u64, end: u64) -> Look<Vec<u8>> {
        let n = end.checked_sub(at).ok_or(Stop::Sense)?;
        self.get(at, usize::try_from(n).map_err(|_| Stop::Sense)?)
    }

    /// Part of the file that is looked at for itself: that it makes no sense
    /// does not hide what comes after it.
    fn part(r: Look<()>) -> Look<()> {
        match r {
            Err(Stop::Sense) => Ok(()),
            r => r,
        }
    }

    fn cut(&mut self, at: u64, len: u64, fill: Fill) -> Look<()> {
        let len = len.min(self.len.saturating_sub(at));
        if len > 0 {
            self.cuts.push(Cut { at, len, fill });
            if self.cuts.len() >= 2 * MAX_CUTS {
                self.merge();
                if self.cuts.len() > MAX_CUTS {
                    return Err(too_much());
                }
            }
        }
        Ok(())
    }

    /// Sorts the cuts and has each byte in one of them.
    fn merge(&mut self) {
        self.cuts.sort_by_key(|c| c.at);
        let mut out: Vec<Cut> = Vec::new();
        for mut c in self.cuts.drain(..) {
            if let Some(last) = out.last_mut() {
                let end = last.at + last.len;
                let over = end.saturating_sub(c.at);
                if over > 0 {
                    if over >= c.len {
                        continue;
                    }
                    if last.fill == c.fill && c.fill != Fill::Free {
                        last.len += c.len - over;
                        continue;
                    }
                    (c.at, c.len) = (end, c.len - over);
                    // No whole type is left of it.
                    if c.fill == Fill::Free {
                        c.fill = Fill::Zero;
                    }
                }
            }
            out.push(c);
        }
        self.cuts = out;
    }

    fn jpeg(&mut self, base: u64) -> Look<()> {
        let mut at = base + 2;
        loop {
            let h = self.get(at, 4)?;
            if h[0] != 0xFF {
                return Err(Stop::Sense);
            }
            match h[1] {
                0xFF => {
                    at += 1;
                    continue;
                }
                0x01 | 0xD0..=0xD8 => {
                    at += 2;
                    continue;
                }
                // The picture itself, or the end.
                0xD9 | 0xDA => return Ok(()),
                _ => {}
            }
            let n = be(&h[2..4]).checked_sub(2).ok_or(Stop::Sense)?;
            let (from, end) = (at + 4, at + 4 + n);
            if h[1] == 0xE1 {
                let b = self.some(from, (n as usize).min(XMP_MORE.len()))?;
                if b.starts_with(b"Exif\0\0") {
                    Self::part(self.tiff(from + 6, end))?;
                } else if b.starts_with(XMP) || b == XMP_MORE {
                    Self::part(self.xmp(from, end))?;
                }
            }
            at = end;
        }
    }

    fn png(&mut self) -> Look<()> {
        let mut at = 8;
        loop {
            let h = self.get(at, 8)?;
            let (from, end) = (at + 8, at + 8 + be(&h[..4]));
            match &h[4..] {
                b"IEND" => return Ok(()),
                b"eXIf" => Self::part(self.tiff(from, end))?,
                b"iTXt" | b"tEXt" => Self::part(self.xmp(from, end))?,
                _ => {}
            }
            // The checksum.
            at = end + 4;
        }
    }

    fn webp(&mut self) -> Look<()> {
        let mut at = 12;
        loop {
            let h = self.get(at, 8)?;
            let n = u64::from(u32::from_le_bytes([h[4], h[5], h[6], h[7]]));
            let (from, end) = (at + 8, at + 8 + n);
            match &h[..4] {
                b"EXIF" => {
                    let named = self.some(from, 6)? == b"Exif\0\0";
                    Self::part(self.tiff(from + if named { 6 } else { 0 }, end))?;
                }
                b"XMP " => Self::part(self.xmp(from, end))?,
                _ => {}
            }
            at = end + (n & 1);
        }
    }

    /// The TIFF block `base..end`, whose offsets count from its start.
    fn tiff(&mut self, base: u64, end: u64) -> Look<()> {
        let end = end.min(self.len);
        let h = self.get(base, 8)?;
        let big = match &h[..2] {
            b"MM" => true,
            b"II" => false,
            _ => return Err(Stop::Sense),
        };
        let num = |b: &[u8]| {
            if big {
                be(b)
            } else {
                b.iter().rev().fold(0, |v, b| v << 8 | u64::from(*b))
            }
        };
        // Those left to look at, and whether one has the GPS tags.
        let mut left = vec![(num(&h[4..]), false)];
        let mut seen = HashSet::new();
        while let Some((offset, gps)) = left.pop() {
            if offset == 0 || !seen.insert((offset, gps)) {
                continue;
            }
            if seen.len() > MAX_DIRECTORIES {
                return Err(too_much());
            }
            let at = base + offset;
            let n = match self.get(at, 2) {
                Ok(b) => num(&b) as usize,
                Err(Stop::Sense) => continue,
                Err(e) => return Err(e),
            };
            // A directory that is cut off has the entries that are there.
            let bytes = self.some(at + 2, n * 12 + 4)?;
            for (i, e) in bytes.chunks_exact(12).take(n).enumerate() {
                let value = at + 2 + i as u64 * 12 + 8;
                let size = match num(&e[2..4]) {
                    1 | 2 | 6 | 7 => 1,
                    3 | 8 => 2,
                    4 | 9 | 11 | 13 => 4,
                    5 | 10 | 12 => 8,
                    _ => 0,
                } * num(&e[4..8]);
                let points = num(&e[8..]);
                let tag = num(&e[..2]);
                if gps {
                    if size <= 4 {
                        self.cut(value, 4, Fill::Zero)?;
                    } else if base + points < end {
                        self.cut(base + points, size.min(end - base - points), Fill::Zero)?;
                    }
                } else if tag == 0x8825 {
                    left.push((points, true));
                } else if tag == 0x02BC && size > 4 {
                    Self::part(self.xmp(base + points, base + points + size))?;
                }
            }
            if !gps && let Some(next) = bytes.get(n * 12..n * 12 + 4) {
                left.push((num(next), false));
            }
        }
        Ok(())
    }

    /// The values of `exif:GPS...` in the packet `at..end`: attributes, or
    /// elements with a text.
    fn xmp(&mut self, at: u64, end: u64) -> Look<()> {
        // One that is cut off says what is there.
        let b = self.all(at, end.min(self.len))?;
        let mut i = 0;
        // The first `>` after the last place that was asked about: looked
        // for once, however many names come before it.
        let mut open = 0;
        while let Some(found) = b[i..].windows(4).position(|w| w == b":GPS") {
            let name = i + found + 1;
            let word = |c: &u8| !c.is_ascii_alphanumeric();
            let after = name + b[name..].iter().position(word).unwrap_or(b.len() - name);
            i = after;
            // The start of the qualified name: `<`, `/` or a space before it.
            let before = b[..name - 1]
                .iter()
                .rposition(|c| !c.is_ascii_alphanumeric() && !matches!(c, b'-' | b'_' | b'.'));
            let element = match before.map(|p| b[p]) {
                Some(b'<') => true,
                Some(b'/') => continue,
                _ => false,
            };
            let (from, to) = if element {
                if open < after {
                    let Some(next) = b[after..].iter().position(|c| *c == b'>') else {
                        return Ok(());
                    };
                    open = after + next;
                }
                if b[open - 1] == b'/' {
                    continue;
                }
                // Up to its own end, also with other elements in it.
                let from = open + 1;
                let close = [b"</", &b[before.map_or(0, |p| p + 1)..after]].concat();
                let to = b[from..].windows(close.len()).position(|w| w == close);
                (from, from + to.unwrap_or(b.len() - from))
            } else {
                let Some(open) = b[after..]
                    .iter()
                    .position(|c| !c.is_ascii_whitespace() && *c != b'=')
                    .map(|p| after + p)
                    .filter(|p| matches!(b[*p], b'"' | b'\''))
                else {
                    continue;
                };
                let close = b[open + 1..].iter().position(|c| *c == b[open]);
                (open + 1, open + 1 + close.unwrap_or(b.len() - open - 1))
            };
            self.cut(at + from as u64, (to - from) as u64, Fill::Space)?;
            i = to;
        }
        Ok(())
    }

    /// The boxes of an MP4, QuickTime or HEIF file in `at..end`.
    fn boxes(&mut self, mut at: u64, end: u64, depth: usize) -> Look<()> {
        while at < end {
            let h = self.get(at, 8)?;
            let (from, size) = match be(&h[..4]) {
                0 => (8, end - at),
                1 => (16, be(&self.get(at + 8, 8)?)),
                n => (8, n),
            };
            let to = at.checked_add(size).ok_or(Stop::Sense)?;
            if size < from {
                return Err(Stop::Sense);
            }
            // One larger than what it is in, or than what is left of the
            // file: a reader may take what is there.
            let to = to.min(self.len);
            let from = at + from;
            match &h[4..] {
                // What is deeper is not known to say nothing.
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"udta" | b"moof" | b"traf"
                | b"meta"
                    if depth >= MAX_DEPTH =>
                {
                    return Err(too_much());
                }
                b"loci" | b"\xA9xyz" | b"gps " | b"gps0" => {
                    self.cut(at + 4, 4, Fill::Free)?;
                    self.cut(from, to - from, Fill::Zero)?;
                }
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"udta" | b"moof" | b"traf" => {
                    Self::part(self.boxes(from, to, depth + 1))?;
                }
                b"meta" => {
                    // A version first, but not in all files.
                    let plain = to - from >= 8 && self.get(from, 8)?[4..] == *b"hdlr";
                    let from = if plain { from } else { from + 4 };
                    Self::part(self.items(from, to))?;
                    Self::part(self.keys(from, to))?;
                    Self::part(self.boxes(from, to, depth + 1))?;
                }
                b"uuid" if to - from > 16 && self.get(from, 16)? == XMP_UUID => {
                    Self::part(self.xmp(from + 16, to))?;
                }
                _ => {}
            }
            at = to;
        }
        Ok(())
    }

    /// The boxes in `at..end`: type and content.
    fn list(&mut self, mut at: u64, end: u64) -> Look<Vec<([u8; 4], u64, u64)>> {
        let mut out = Vec::new();
        while at < end {
            let Some(h) = self.get(at, 8).map(Some).or_else(|e| match e {
                Stop::Sense => Ok(None),
                e => Err(e),
            })?
            else {
                break;
            };
            let to = (at + be(&h[..4])).min(self.len);
            if to < at + 8 {
                break;
            }
            out.push(([h[4], h[5], h[6], h[7]], at + 8, to));
            at = to;
        }
        Ok(out)
    }

    /// The location keys of a QuickTime `meta`, such as
    /// `com.apple.quicktime.location.ISO6709`: `keys` has the names, and
    /// `ilst` a box for each value, whose type is the number of its name.
    /// The boxes stay, as players take them all for known.
    fn keys(&mut self, at: u64, end: u64) -> Look<()> {
        let all = self.list(at, end)?;
        let one = |kind: &[u8; 4]| all.iter().find(|(k, ..)| k == kind).copied();
        let (Some((_, names, names_end)), Some((_, values, values_end))) =
            (one(b"keys"), one(b"ilst"))
        else {
            return Ok(());
        };
        // After the version and the number of names.
        let mut places = HashSet::new();
        for (i, (_, from, to)) in self.list(names + 8, names_end)?.into_iter().enumerate() {
            let name = self.all(from, to)?.to_ascii_lowercase();
            if name.windows(8).any(|w| w == b"location") {
                places.insert(i as u64 + 1);
            }
        }
        for (number, from, to) in self.list(values, values_end)? {
            if !places.contains(&be(&number)) {
                continue;
            }
            let parts = self.list(from, to)?;
            if parts.is_empty() {
                self.cut(from, to - from, Fill::Zero)?;
            }
            for (kind, from, to) in parts {
                // Its type and language first.
                let from = if &kind == b"data" { from + 8 } else { from };
                self.cut(from, to.saturating_sub(from), Fill::Zero)?;
            }
        }
        Ok(())
    }

    /// The EXIF and XMP items of a HEIF file's `meta`.
    fn items(&mut self, at: u64, end: u64) -> Look<()> {
        let all = self.list(at, end)?;
        let one = |kind: &[u8; 4]| all.iter().find(|(k, ..)| k == kind).copied();
        let (Some((_, info, info_end)), Some((_, places, places_end))) =
            (one(b"iinf"), one(b"iloc"))
        else {
            return Ok(());
        };
        let idat = one(b"idat").map(|(_, from, _)| from);
        // Its version and the number of items.
        let first = info + if self.get(info, 1)?[0] == 0 { 6 } else { 8 };
        // By item: whether it is EXIF, and whether it is XMP.
        let mut wanted: HashMap<u64, [bool; 2]> = HashMap::new();
        for (kind, from, to) in self.list(first, info_end)? {
            let b = self.all(from, to.min(from + 64))?;
            let wide = match b.first() {
                Some(2) => 2,
                Some(3) => 4,
                _ => continue,
            };
            // Version and flags, the item, its protection, its type.
            let kind_at = 4 + wide + 2;
            if &kind != b"infe" || b.len() < kind_at + 4 {
                continue;
            }
            let item = be(&b[4..4 + wide]);
            match &b[kind_at..kind_at + 4] {
                b"Exif" => wanted.entry(item).or_default()[0] = true,
                b"mime" => wanted.entry(item).or_default()[1] = true,
                _ => {}
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let b = self.all(places, places_end)?;
        let mut p = 0;
        let mut take = |n: usize| -> Look<u64> {
            let v = b.get(p..p + n).ok_or(Stop::Sense)?;
            p += n;
            Ok(be(v))
        };
        let version = take(4)? >> 24;
        let sizes = take(2)? as usize;
        let nibble = |shift: usize| sizes >> shift & 15;
        let (offset, length, base, index) = (nibble(12), nibble(8), nibble(4), nibble(0));
        let wide = if version < 2 { 2 } else { 4 };
        let mut extents = 0;
        for _ in 0..take(wide)? {
            let item = take(wide)?;
            let method = if version > 0 { take(2)? & 15 } else { 0 };
            take(2)?;
            let start = take(base)?;
            for _ in 0..take(2)? {
                extents += 1;
                if extents > MAX_EXTENTS {
                    return Err(too_much());
                }
                if version > 0 {
                    take(index)?;
                }
                let (o, n) = (take(offset)?, take(length)?);
                let from = match (method, idat) {
                    (0, _) => Some(0),
                    (1, i) => i,
                    _ => None,
                }
                .and_then(|f| f.checked_add(start)?.checked_add(o));
                let (Some(from), Some(kinds)) = (from, wanted.get(&item)) else {
                    continue;
                };
                for xmp in [false, true] {
                    if !kinds[usize::from(xmp)] {
                        continue;
                    }
                    let to = if n == 0 {
                        self.len
                    } else {
                        from.saturating_add(n)
                    };
                    Self::part(if xmp {
                        self.xmp(from, to)
                    } else {
                        // Where the TIFF block starts after this number.
                        self.get(from, 4).and_then(|b| {
                            let skip = be(&b);
                            self.tiff(from + 4 + skip, to)
                        })
                    })?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "filelocation_tests.rs"]
mod tests;
