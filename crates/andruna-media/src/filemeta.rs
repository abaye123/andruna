//! What a media file says about itself, for the media index (ADR 0256) and
//! MediaMetadataRetriever (ADR 0277): size of the picture, orientation,
//! duration, when it was taken, its tags and the picture in it.
//!
//! The files come from apps, downloads and the user: untrusted input. So
//! this reads through [`Source`], which never reads outside the file and
//! gives up after a fixed number of reads and bytes; every number of a file
//! is checked before it is used, and every loop goes forward. A file that
//! makes no sense has no information; that is not an error.

use std::io::{Read, Seek, SeekFrom};

/// The most bytes and reads one file may cost.
const MAX_BYTES: usize = 4 << 20;
const MAX_READS: usize = 4096;
/// The largest embedded picture given.
const MAX_PICTURE: usize = 32 << 20;
/// The longest text of a tag kept, in characters.
const MAX_TEXT: usize = 256;
/// The largest width or height believed.
const MAX_SIDE: u32 = 1 << 20;
/// The longest duration believed: 1000 hours.
const MAX_DURATION_MS: u64 = 3_600_000_000;

/// A date and time as a file writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taken {
    /// As if it were UTC, ms since the Unix epoch.
    pub written_ms: i64,
    /// Minutes east of UTC, where the file says it.
    pub offset: Option<i32>,
}

/// The texts files have, as Android's extractors name them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Composer,
    /// As written: a name, or numbers of the ID3v1 list.
    Genre,
    Author,
    Writer,
    Year,
    /// When the file was made.
    Date,
    /// `3` or `3/12`.
    Track,
    Disc,
    Compilation,
    /// ISO 6709.
    Location,
}

/// The tags of a file; the first of each kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tags(Vec<(Tag, String)>);

impl Tags {
    /// The text of a tag, or nothing.
    pub fn get(&self, tag: Tag) -> &str {
        self.0
            .iter()
            .find(|(t, _)| *t == tag)
            .map_or("", |(_, s)| s)
    }

    fn put(&mut self, tag: Tag, s: &str) {
        let s = text(s);
        if !s.is_empty() && self.get(tag).is_empty() {
            self.0.push((tag, s));
        }
    }
}

/// What [`read`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub width: u32,
    pub height: u32,
    /// Degrees clockwise: 0, 90, 180 or 270.
    pub orientation: u16,
    pub duration_ms: u64,
    pub taken: Option<Taken>,
    pub tags: Tags,
    /// Frames of the video, where a table of the file counts them.
    pub video_frames: u32,
    /// Bits of a sample, of sound that is not compressed or without loss.
    pub bits: u16,
    /// The embedded picture's file ([`read_with_picture`]), or nothing.
    pub picture: Vec<u8>,
}

struct Source<'a, T> {
    f: &'a mut T,
    len: u64,
    bytes: usize,
    reads: usize,
    /// The largest embedded picture read: none for the index.
    picture: usize,
}

impl<T: Read + Seek> Source<'_, T> {
    /// `n` bytes at `at`; `None` when they are not all there or the file
    /// has cost enough.
    fn get(&mut self, at: u64, n: usize) -> Option<Vec<u8>> {
        if at.checked_add(n as u64)? > self.len {
            return None;
        }
        self.bytes = self.bytes.checked_sub(n)?;
        self.reads = self.reads.checked_sub(1)?;
        self.f.seek(SeekFrom::Start(at)).ok()?;
        let mut b = vec![0; n];
        self.f.read_exact(&mut b).ok()?;
        Some(b)
    }

    /// Up to `n` bytes at `at`.
    fn some(&mut self, at: u64, n: usize) -> Option<Vec<u8>> {
        let left = usize::try_from(self.len.checked_sub(at)?).unwrap_or(usize::MAX);
        self.get(at, n.min(left))
    }
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}
fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn le24(b: &[u8], at: usize) -> Option<u32> {
    let b = b.get(at..at + 3)?;
    Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
}

/// Reads the information of `f`, by its content.
pub fn read(f: &mut (impl Read + Seek)) -> Found {
    read_up_to(f, 0)
}

/// [`read`], and the picture in the file (a cover).
pub fn read_with_picture(f: &mut (impl Read + Seek)) -> Found {
    read_up_to(f, MAX_PICTURE)
}

fn read_up_to(f: &mut (impl Read + Seek), picture: usize) -> Found {
    let mut out = Found::default();
    let Ok(len) = f.seek(SeekFrom::End(0)) else {
        return out;
    };
    let mut s = Source {
        f,
        len,
        bytes: MAX_BYTES + picture,
        reads: MAX_READS,
        picture,
    };
    let Some(head) = s.some(0, 32) else {
        return out;
    };
    // What was found before the file stopped making sense is kept.
    let _ = match &head[..] {
        [0xFF, 0xD8, 0xFF, ..] => jpeg(&mut s, &mut out),
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => png(&mut s, &mut out),
        [b'G', b'I', b'F', b'8', ..] => gif(&head, &mut out),
        [b'B', b'M', ..] => bmp(&head, &mut out),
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
        ] => webp(&mut s, &mut out),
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
            b'A',
            b'V',
            b'E',
            ..,
        ] => wav(&mut s, &mut out),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => mp4(&mut s, &mut out),
        [b'f', b'L', b'a', b'C', ..] => flac(&mut s, 0, &mut out),
        [b'O', b'g', b'g', b'S', ..] => ogg(&mut s, &mut out),
        [b'I', b'D', b'3', ..] => id3(&mut s, &mut out),
        [0xFF, b, ..] if b & 0xE0 == 0xE0 => {
            let _ = id3v1(&mut s, &mut out);
            mp3(&mut s, 0, &mut out)
        }
        _ => None,
    };
    let i = &mut out;
    if i.width == 0 || i.height == 0 || i.width > MAX_SIDE || i.height > MAX_SIDE {
        (i.width, i.height) = (0, 0);
    }
    if i.duration_ms > MAX_DURATION_MS {
        i.duration_ms = 0;
    }
    out
}

fn text(s: &str) -> String {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect()
}

fn ms(units: u64, per_second: u64) -> Option<u64> {
    u64::try_from(
        u128::from(units) * 1000 / u128::from(std::num::NonZeroU64::new(per_second)?.get()),
    )
    .ok()
}

fn jpeg<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let mut at = 2u64;
    loop {
        let h = s.get(at, 4)?;
        if h[0] != 0xFF {
            return None;
        }
        match h[1] {
            // Fill bytes; markers without a length.
            0xFF => {
                at += 1;
                continue;
            }
            0x01 | 0xD0..=0xD8 => {
                at += 2;
                continue;
            }
            // The picture's data, or its end, before its size.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let n = usize::from(be16(&h, 2)?).checked_sub(2)?;
        match h[1] {
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                let b = s.get(at + 4, 5)?;
                out.height = be16(&b, 1)?.into();
                out.width = be16(&b, 3)?.into();
                return Some(());
            }
            0xE1 if out.taken.is_none() && out.orientation == 0 => {
                let b = s.get(at + 4, n)?;
                if let Some(tiff) = b.strip_prefix(b"Exif\0\0") {
                    exif(tiff, out);
                }
            }
            _ => {}
        }
        at += 4 + n as u64;
    }
}

fn exif(t: &[u8], out: &mut Found) -> Option<()> {
    let big = match t.get(..2)? {
        b"MM" => true,
        b"II" => false,
        _ => return None,
    };
    let u16_at = |at| if big { be16(t, at) } else { le16(t, at) };
    let u32_at = |at| if big { be32(t, at) } else { le32(t, at) };
    // The entries of a directory: tag, count, where the value is.
    let entries = |at: usize| -> Option<Vec<(u16, usize, usize)>> {
        let n = usize::from(u16_at(at)?).min(512);
        (0..n)
            .map(|i| {
                let e = at.checked_add(2)?.checked_add(i * 12)?;
                Some((u16_at(e)?, u32_at(e.checked_add(4)?)? as usize, e + 8))
            })
            .collect()
    };
    let ascii = |count: usize, value: usize| -> Option<&str> {
        let at = if count <= 4 {
            value
        } else {
            u32_at(value)? as usize
        };
        std::str::from_utf8(t.get(at..at.checked_add(count.min(64))?)?)
            .ok()
            .map(|s| s.trim_end_matches('\0'))
    };
    let mut sub = None;
    for (tag, _, value) in entries(u32_at(4)? as usize)? {
        match tag {
            0x0112 => {
                out.orientation = match u16_at(value)? {
                    3 | 4 => 180,
                    5 | 6 => 90,
                    7 | 8 => 270,
                    _ => 0,
                }
            }
            0x8769 => sub = Some(u32_at(value)? as usize),
            _ => {}
        }
    }
    let (mut date, mut zone) = (None, None);
    for (tag, count, value) in entries(sub?)? {
        match tag {
            0x9003 => date = ascii(count, value),
            0x9011 => zone = ascii(count, value),
            _ => {}
        }
    }
    out.taken = Some(Taken {
        written_ms: exif_date(date?)?,
        offset: zone.and_then(exif_zone),
    });
    Some(())
}

fn number(s: &str) -> Option<i64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

/// `2026:12:22 18:04:05`.
fn exif_date(s: &str) -> Option<i64> {
    let part = |a: usize, b: usize| number(s.get(a..b)?);
    let (y, mo, d) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let (h, mi, sec) = (part(11, 13)?, part(14, 16)?, part(17, 19)?);
    let month = usize::try_from(mo).ok()?.checked_sub(1)?;
    if y < 1900 || !(1..=month_days(y, month)?).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    // Days since 1970-01-01, by whole years and months.
    let before = |y: i64| (y - 1) * 365 + (y - 1) / 4 - (y - 1) / 100 + (y - 1) / 400;
    let months: i64 = (0..month).filter_map(|m| month_days(y, m)).sum();
    let day = before(y) - before(1970) + months + d - 1;
    Some((((day * 24 + h) * 60 + mi) * 60 + sec) * 1000)
}

/// `+02:00`, in minutes.
fn exif_zone(s: &str) -> Option<i32> {
    let sign = match s.get(..1)? {
        "+" => 1,
        "-" => -1,
        _ => return None,
    };
    let (h, m) = (number(s.get(1..3)?)?, number(s.get(4..6)?)?);
    (h <= 14 && m < 60).then_some(sign * (h * 60 + m) as i32)
}

fn png<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let mut at = 8u64;
    loop {
        let h = s.get(at, 8)?;
        let n = be32(&h, 0)?;
        match &h[4..8] {
            b"IHDR" => {
                let b = s.get(at + 8, 8)?;
                out.width = be32(&b, 0)?;
                out.height = be32(&b, 4)?;
            }
            b"eXIf" => {
                let b = s.get(at + 8, n as usize)?;
                exif(&b, out);
            }
            b"IDAT" | b"IEND" => return Some(()),
            _ => {}
        }
        at += 12 + u64::from(n);
    }
}

fn gif(h: &[u8], out: &mut Found) -> Option<()> {
    out.width = le16(h, 6)?.into();
    out.height = le16(h, 8)?.into();
    Some(())
}

fn bmp(h: &[u8], out: &mut Found) -> Option<()> {
    if le32(h, 14)? == 12 {
        out.width = le16(h, 18)?.into();
        out.height = le16(h, 20)?.into();
    } else {
        out.width = u32::try_from(le32(h, 18)? as i32).ok()?;
        // Negative: the rows go from the top.
        out.height = (le32(h, 22)? as i32).unsigned_abs();
    }
    Some(())
}

/// The chunks of a RIFF file: id, where the data is, its length.
fn riff<T: Read + Seek>(
    s: &mut Source<T>,
    mut each: impl FnMut(&mut Source<T>, &[u8], u64, u32) -> Option<bool>,
) -> Option<()> {
    let mut at = 12u64;
    loop {
        let h = s.get(at, 8)?;
        let n = le32(&h, 4)?;
        if each(s, &h[..4], at + 8, n)? {
            return Some(());
        }
        at += 8 + u64::from(n) + u64::from(n & 1);
    }
}

fn webp<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    riff(s, |s, id, at, n| {
        match id {
            b"VP8X" => {
                let b = s.get(at, 10)?;
                out.width = le24(&b, 4)? + 1;
                out.height = le24(&b, 7)? + 1;
            }
            b"VP8 " if out.width == 0 => {
                let b = s.get(at, 10)?;
                if b[3..6] != [0x9D, 0x01, 0x2A] {
                    return None;
                }
                out.width = u32::from(le16(&b, 6)? & 0x3FFF);
                out.height = u32::from(le16(&b, 8)? & 0x3FFF);
            }
            b"VP8L" if out.width == 0 => {
                let b = s.get(at, 5)?;
                let v = le32(&b, 1)?;
                out.width = (v & 0x3FFF) + 1;
                out.height = (v >> 14 & 0x3FFF) + 1;
            }
            b"EXIF" => {
                let b = s.get(at, n as usize)?;
                exif(b.strip_prefix(b"Exif\0\0").unwrap_or(&b), out);
            }
            _ => {}
        }
        Some(false)
    })
}

fn wav<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let mut rate = 0;
    riff(s, |s, id, at, n| {
        match id {
            b"fmt " => {
                // Bytes a second; bits of a sample.
                let b = s.get(at, 16)?;
                rate = le32(&b, 8)?;
                out.bits = le16(&b, 14)?;
            }
            b"data" => {
                // A recording that was cut off says more than there is.
                let n = u64::from(n).min(s.len - at);
                out.duration_ms = ms(n, rate.into())?;
                return Some(true);
            }
            _ => {}
        }
        Some(false)
    })
}

/// How deep and how many boxes of an MP4 are looked at.
const MAX_BOXES: usize = 2048;

/// One box: type, where its content starts, where it ends.
fn mp4_box<T: Read + Seek>(s: &mut Source<T>, at: u64, end: u64) -> Option<([u8; 4], u64, u64)> {
    let h = s.get(at, 8)?;
    let kind = h[4..8].try_into().ok()?;
    let (from, size) = match be32(&h, 0)? {
        0 => (8, end - at),
        1 => (16, be64(&s.get(at + 8, 8)?, 0)?),
        n => (8, n.into()),
    };
    let to = at.checked_add(size)?;
    (size >= from && to <= end).then_some((kind, at + from, to))
}

#[derive(Default)]
struct Mp4 {
    boxes: usize,
    /// The largest picture of the tracks, or of a HEIC's items.
    size: (u32, u32),
    rotation: u16,
    /// The track is one of video.
    video: bool,
}

fn mp4<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let mut m = Mp4::default();
    let end = s.len;
    let r = m.boxes(s, 0, end, &mut Vec::new(), out);
    (out.width, out.height) = m.size;
    if m.rotation != 0 {
        out.orientation = m.rotation;
    }
    r
}

impl Mp4 {
    fn boxes<T: Read + Seek>(
        &mut self,
        s: &mut Source<T>,
        mut at: u64,
        end: u64,
        path: &mut Vec<[u8; 4]>,
        out: &mut Found,
    ) -> Option<()> {
        while at < end {
            self.boxes += 1;
            if self.boxes > MAX_BOXES {
                return None;
            }
            let (kind, from, to) = mp4_box(s, at, end)?;
            // The boxes with boxes in them; `meta` has a version first,
            // but not in all files.
            let inside = match (path.last(), &kind) {
                (None, b"moov") => Some(from),
                (None | Some(b"udta"), b"meta") => {
                    let plain = s.get(from, 8).is_some_and(|b| &b[4..] == b"hdlr");
                    Some(if plain { from } else { from + 4 })
                }
                (Some(b"moov"), b"trak" | b"udta")
                | (Some(b"trak"), b"mdia")
                | (Some(b"mdia"), b"minf")
                | (Some(b"minf"), b"stbl")
                | (Some(b"meta"), b"iprp" | b"ilst")
                | (Some(b"iprp"), b"ipco") => Some(from),
                (Some(b"ilst"), _) => {
                    self.tag(s, kind, from, to, out);
                    None
                }
                (Some(b"udta"), b"\xA9xyz") => {
                    self.place(s, from, to, out);
                    None
                }
                (Some(b"mdia"), b"hdlr") => {
                    self.video = s.get(from, 12).is_some_and(|b| &b[8..] == b"vide");
                    None
                }
                (Some(b"stbl"), b"stsz" | b"stz2") => {
                    if self.video && out.video_frames == 0 {
                        out.video_frames = s
                            .get(from, 12)
                            .and_then(|b| be32(&b, 8))
                            .unwrap_or_default();
                    }
                    None
                }
                (Some(_), b"mvhd") => {
                    self.movie(s, from, out);
                    None
                }
                (Some(_), b"tkhd") => {
                    self.track(s, from);
                    None
                }
                (Some(_), b"ispe") => {
                    if let Some(b) = s.get(from, 12) {
                        self.picture(be32(&b, 4)?, be32(&b, 8)?);
                    }
                    None
                }
                (Some(_), b"irot") => {
                    // Quarter turns counterclockwise.
                    let quarters = s.get(from, 1)?[0] & 3;
                    self.rotation = (4 - u16::from(quarters)) % 4 * 90;
                    None
                }
                _ => None,
            };
            if let Some(from) = inside.filter(|f| *f <= to) {
                path.push(kind);
                let r = self.boxes(s, from, to, path, out);
                path.pop();
                // A track that makes no sense does not hide the tags after it.
                if path.len() < 2 {
                    r?;
                }
            }
            at = to;
        }
        Some(())
    }

    fn picture(&mut self, w: u32, h: u32) -> bool {
        let larger = u64::from(w) * u64::from(h) > u64::from(self.size.0) * u64::from(self.size.1);
        if larger {
            self.size = (w, h);
        }
        larger
    }

    fn movie<T: Read + Seek>(&self, s: &mut Source<T>, at: u64, out: &mut Found) -> Option<()> {
        let b = s.get(at, 32)?;
        let (created, scale, length) = if b[0] == 1 {
            (be64(&b, 4)?, be32(&b, 20)?, be64(&b, 24)?)
        } else {
            (be32(&b, 4)?.into(), be32(&b, 12)?, be32(&b, 16)?.into())
        };
        // All ones: not known.
        if length != u64::from(u32::MAX) && length != u64::MAX {
            out.duration_ms = ms(length, scale.into())?;
        }
        // Seconds since 1904, in UTC. Many files have 0 there, which Android
        // gives as a date too.
        if let Some(d) = written_date(created) {
            out.tags.put(Tag::Date, &d);
        }
        let taken = i64::try_from(created).ok()?.checked_sub(2_082_844_800)?;
        if (1..=253_402_300_799).contains(&taken) {
            out.taken = Some(Taken {
                written_ms: taken * 1000,
                offset: Some(0),
            });
        }
        Some(())
    }

    fn track<T: Read + Seek>(&mut self, s: &mut Source<T>, at: u64) -> Option<()> {
        let long = s.get(at, 1)?[0] == 1;
        let b = s.get(at + if long { 52 } else { 40 }, 44)?;
        // 16.16 fixed point.
        let (w, h) = (be32(&b, 36)? >> 16, be32(&b, 40)? >> 16);
        if self.picture(w, h) {
            const ONE: u32 = 0x1_0000;
            const MINUS: u32 = 0xFFFF_0000;
            self.rotation = match (be32(&b, 0)?, be32(&b, 4)?) {
                (0, ONE) => 90,
                (MINUS, 0) => 180,
                (0, MINUS) => 270,
                _ => 0,
            };
        }
        Some(())
    }

    fn tag<T: Read + Seek>(
        &self,
        s: &mut Source<T>,
        kind: [u8; 4],
        from: u64,
        to: u64,
        out: &mut Found,
    ) -> Option<()> {
        let (data, from, to) = mp4_box(s, from, to)?;
        // The value follows its type and its language.
        let n = usize::try_from(to.checked_sub(from.checked_add(8)?)?).ok()?;
        if &data != b"data" {
            return None;
        }
        let tag = match &kind {
            b"covr" => {
                if out.picture.is_empty() && n <= s.picture {
                    out.picture = s.get(from + 8, n)?;
                }
                return Some(());
            }
            b"\xA9nam" => Tag::Title,
            b"\xA9ART" => Tag::Artist,
            b"\xA9alb" => Tag::Album,
            b"aART" => Tag::AlbumArtist,
            b"\xA9wrt" => Tag::Composer,
            b"\xA9day" => Tag::Year,
            b"gnre" | b"\xA9gen" => Tag::Genre,
            b"cpil" => Tag::Compilation,
            b"trkn" => Tag::Track,
            b"disk" => Tag::Disc,
            _ => return None,
        };
        let b = s.get(from + 8, n.min(MAX_TEXT * 4))?;
        let value = match tag {
            // The list of ID3v1, from 1.
            Tag::Genre if &kind == b"gnre" => be16(&b, 0)?.checked_sub(1)?.to_string(),
            Tag::Compilation => b.first()?.to_string(),
            Tag::Track | Tag::Disc => format!("{}/{}", be16(&b, 2)?, be16(&b, 4)?),
            _ => String::from_utf8_lossy(&b).into_owned(),
        };
        out.tags.put(tag, &value);
        Some(())
    }

    /// Where it was taken: a length, a language and ISO 6709.
    fn place<T: Read + Seek>(
        &self,
        s: &mut Source<T>,
        from: u64,
        to: u64,
        out: &mut Found,
    ) -> Option<()> {
        let n = u64::from(be16(&s.get(from, 4)?, 0)?);
        if n < 4 || from + 4 + n > to {
            return None;
        }
        let b = s.get(from + 4, (n as usize).min(MAX_TEXT))?;
        let mut place = text(std::str::from_utf8(&b).ok()?);
        if !place.ends_with('/') {
            place.push('/');
        }
        out.tags.put(Tag::Location, &place);
        Some(())
    }
}

/// `20261222T160405.000Z`, of seconds since 1904.
fn written_date(since_1904: u64) -> Option<String> {
    let days = i64::try_from(since_1904 / 86_400).ok()?;
    let s = since_1904 % 86_400;
    // Four digits are what a date has.
    let mut left = (days < 8096 * 366).then_some(days)?;
    let mut year = 1904;
    let days = |y: i64| 337 + month_days(y, 1).unwrap_or(28);
    while left >= days(year) {
        left -= days(year);
        year += 1;
    }
    let mut month = 0;
    while left >= month_days(year, month)? {
        left -= month_days(year, month)?;
        month += 1;
    }
    Some(format!(
        "{year:04}{:02}{:02}T{:02}{:02}{:02}.000Z",
        month + 1,
        left + 1,
        s / 3600,
        s / 60 % 60,
        s % 60
    ))
}

/// The days of a month (0: January).
fn month_days(year: i64, month: usize) -> Option<i64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let feb = if leap { 29 } else { 28 };
    [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
        .get(month)
        .copied()
}

/// `at`: where `fLaC` is.
fn flac<T: Read + Seek>(s: &mut Source<T>, at: u64, out: &mut Found) -> Option<()> {
    let mut at = at + 4;
    loop {
        let h = be32(&s.get(at, 4)?, 0)?;
        let n = h & 0xFF_FFFF;
        match h >> 24 & 0x7F {
            0 => {
                // Rate in 20 bits, channels in 3, bits of a sample in 5,
                // samples in 36.
                let v = be64(&s.get(at + 4, 18)?, 10)?;
                out.bits = (v >> 36 & 31) as u16 + 1;
                out.duration_ms = ms(v & 0xF_FFFF_FFFF, v >> 44)?;
            }
            4 => {
                let b = s.get(at + 4, n as usize)?;
                comments(&b, s.picture, out);
            }
            6 if out.picture.is_empty() && s.picture != 0 && n as usize <= s.picture => {
                let b = s.get(at + 4, n as usize)?;
                flac_picture(&b, out);
            }
            _ => {}
        }
        if h >> 31 == 1 {
            return Some(());
        }
        at += 4 + u64::from(n);
    }
}

/// A picture in FLAC's form: kind, type and description with their lengths,
/// four numbers of it, its file.
fn flac_picture(b: &[u8], out: &mut Found) -> Option<()> {
    let mime = 8usize.checked_add(be32(b, 4)? as usize)?;
    let at = mime
        .checked_add(4)?
        .checked_add(be32(b, mime)? as usize)?
        .checked_add(16)?;
    let n = be32(b, at)? as usize;
    out.picture = b.get(at + 4..(at + 4).checked_add(n)?)?.to_vec();
    Some(())
}

/// Vorbis comments: `NAME=value`.
fn comments(b: &[u8], picture: usize, out: &mut Found) -> Option<()> {
    let mut at = 4usize.checked_add(le32(b, 0)? as usize)?;
    let count = le32(b, at)?;
    at += 4;
    for _ in 0..count.min(1024) {
        let n = le32(b, at)? as usize;
        at += 4;
        let c = b.get(at..at.checked_add(n)?)?;
        at += n;
        let Some(eq) = c.iter().position(|b| *b == b'=') else {
            continue;
        };
        let value = &c[eq + 1..];
        let tag = match c[..eq].to_ascii_uppercase().as_slice() {
            b"TITLE" => Tag::Title,
            b"ARTIST" => Tag::Artist,
            b"ALBUM" => Tag::Album,
            b"ALBUMARTIST" | b"ALBUM ARTIST" => Tag::AlbumArtist,
            b"COMPOSER" => Tag::Composer,
            b"GENRE" => Tag::Genre,
            b"AUTHOR" => Tag::Author,
            b"LYRICIST" => Tag::Writer,
            b"YEAR" => Tag::Year,
            b"DATE" => Tag::Date,
            b"TRACKNUMBER" => Tag::Track,
            b"DISCNUMBER" => Tag::Disc,
            b"COMPILATION" => Tag::Compilation,
            b"METADATA_BLOCK_PICTURE" if picture != 0 && out.picture.is_empty() => {
                if let Some(b) = base64(value) {
                    flac_picture(&b, out);
                }
                continue;
            }
            _ => continue,
        };
        // Not all of a long text, which `text` cuts anyway.
        let value = &value[..value.len().min(MAX_TEXT * 4)];
        out.tags.put(tag, &String::from_utf8_lossy(value));
    }
    Some(())
}

fn base64(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    let (mut bits, mut n) = (0u32, 0);
    for c in b.iter().take_while(|c| **c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

fn ogg<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let b = s.some(0, 512)?;
    let first = 27 + usize::from(*b.get(26)?);
    let packet = b.get(first..)?;
    let (rate, skip) = if packet.starts_with(b"\x01vorbis") {
        (le32(packet, 12)?, 0)
    } else if packet.starts_with(b"OpusHead") {
        (48_000, u64::from(le16(packet, 10)?))
    } else {
        return None;
    };
    // The comments are the second packet; a picture is one of them.
    let most = (64 << 10) + s.picture / 3 * 4;
    if let Some(b) = ogg_comments(s, most) {
        let picture = s.picture;
        for head in [&b"\x03vorbis"[..], b"OpusTags"] {
            if let Some(b) = b.strip_prefix(head) {
                comments(b, picture, out);
            }
        }
    }
    // The last page says how many samples there are.
    let from = s.len.saturating_sub(64 << 10);
    let tail = s.some(from, 64 << 10)?;
    let last = tail.windows(4).rposition(|w| w == b"OggS")?;
    let samples = u64::from_le_bytes(tail.get(last + 6..last + 14)?.try_into().ok()?);
    if samples != u64::MAX {
        out.duration_ms = ms(samples.saturating_sub(skip), rate.into())?;
    }
    Some(())
}

/// The second packet of an Ogg file, up to `most` bytes of it.
fn ogg_comments<T: Read + Seek>(s: &mut Source<T>, most: usize) -> Option<Vec<u8>> {
    let (mut at, mut packet, mut out) = (0u64, 0, Vec::new());
    loop {
        let h = s.get(at, 27)?;
        if &h[..4] != b"OggS" {
            return None;
        }
        let lacing = s.get(at + 27, h[26].into())?;
        at += 27 + lacing.len() as u64;
        // A packet ends with a segment that is not full.
        for l in lacing.chunk_by(|a, _| *a == 255) {
            let n: usize = l.iter().map(|l| usize::from(*l)).sum();
            if packet == 1 {
                out.extend(s.some(at, n.min(most - out.len()))?);
            }
            at += n as u64;
            if l.last().is_some_and(|l| *l < 255) {
                packet += 1;
            }
            if packet == 2 || out.len() == most {
                return Some(out);
            }
        }
    }
}

/// A size of ID3v2: 7 bits a byte.
fn syncsafe(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)?
        .iter()
        .try_fold(0, |n, b| (b & 0x80 == 0).then(|| n << 7 | u32::from(*b)))
}

/// The frames that hold texts, by their names in ID3v2.3 and in ID3v2.2.
const ID3_TEXTS: [(&[u8; 4], &[u8; 3], Tag); 11] = [
    (b"TIT2", b"TT2", Tag::Title),
    (b"TPE1", b"TP1", Tag::Artist),
    (b"TALB", b"TAL", Tag::Album),
    (b"TPE2", b"TP2", Tag::AlbumArtist),
    (b"TCOM", b"TCM", Tag::Composer),
    (b"TCON", b"TCO", Tag::Genre),
    (b"TEXT", b"TXT", Tag::Author),
    (b"TYER", b"TYE", Tag::Year),
    (b"TRCK", b"TRK", Tag::Track),
    (b"TPOS", b"TPA", Tag::Disc),
    (b"TCMP", b"TCP", Tag::Compilation),
];

fn id3<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let h = s.get(0, 10)?;
    let (version, flags, size) = (h[3], h[5], syncsafe(&h, 6)?);
    let end = 10 + u64::from(size) + if flags & 0x10 != 0 { 10 } else { 0 };
    let tag_end = 10 + u64::from(size);
    if flags & 0x80 != 0 && version < 4 {
        // Unsynchronised: the tag as it was before that.
        if size as usize <= MAX_BYTES / 4 + s.picture
            && let Some(b) = s.get(0, tag_end as usize)
        {
            let b = synchronised(&b);
            let mut plain = Source {
                len: b.len() as u64,
                f: &mut std::io::Cursor::new(b),
                bytes: s.bytes,
                reads: s.reads,
                picture: s.picture,
            };
            let end = plain.len;
            let _ = id3_frames(&mut plain, version, flags, end, out);
        }
    } else if (2..=4).contains(&version) {
        let _ = id3_frames(s, version, flags, tag_end, out);
    }
    if s.get(end, 4).is_some_and(|b| b == b"fLaC") {
        return flac(s, end, out);
    }
    mp3(s, end, out)
}

/// ID3v2's unsynchronisation undone: a 0 after 0xFF goes.
fn synchronised(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut last = 0;
    for &c in b {
        if last != 0xFF || c != 0 {
            out.push(c);
        }
        last = c;
    }
    out
}

fn id3_frames<T: Read + Seek>(
    s: &mut Source<T>,
    version: u8,
    flags: u8,
    end: u64,
    out: &mut Found,
) -> Option<()> {
    let size = |b: &[u8], at| {
        if version == 4 {
            syncsafe(b, at)
        } else {
            be32(b, at)
        }
    };
    let mut at = 10u64;
    if version > 2 && flags & 0x40 != 0 {
        let n = size(&s.get(at, 4)?, 0)?;
        at += u64::from(n) + if version == 4 { 0 } else { 4 };
    }
    let head = if version == 2 { 6 } else { 10 };
    while at + head as u64 <= end {
        let h = s.get(at, head)?;
        if h[0] == 0 {
            return Some(());
        }
        at += head as u64;
        let (name, n, how) = if version == 2 {
            (&h[..3], be32(&h, 2)? & 0xFF_FFFF, 0)
        } else {
            (&h[..4], size(&h, 4)?, h[9])
        };
        let next = at + u64::from(n);
        if next > end {
            return None;
        }
        let tag = ID3_TEXTS
            .iter()
            .find(|(long, short, _)| name == &long[..] || name == &short[..])
            .map(|t| t.2);
        let picture = matches!(name, b"APIC" | b"PIC") && out.picture.is_empty();
        let most = match tag {
            Some(_) => MAX_TEXT * 4 + 3,
            None if picture => s.picture,
            None => 0,
        };
        // In ID3v2.4 a frame may be unsynchronised by itself, and have its
        // length first; other frames that are not plain are compressed or
        // encrypted.
        let plain = if version == 4 {
            how & !3 == 0
        } else {
            how == 0
        };
        if n > 1 && plain && most != 0 && (tag.is_some() || n as usize <= most) {
            let mut b = s.get(at, (n as usize).min(most))?;
            if how & 1 != 0 {
                b.drain(..b.len().min(4));
            }
            if how & 2 != 0 {
                b = synchronised(&b);
            }
            if let (Some(tag), [encoding, value @ ..]) = (tag, &b[..]) {
                out.tags.put(tag, &id3_text(*encoding, value)?);
            } else if tag.is_none() {
                id3_picture(&b, version, out);
            }
        }
        at = next;
    }
    Some(())
}

/// The encoding, the type of the file, what it shows, a description, the
/// file.
fn id3_picture(b: &[u8], version: u8, out: &mut Found) -> Option<()> {
    let (wide, rest) = (matches!(b.first()?, 1 | 2), &b[1..]);
    let mime = if version == 2 {
        3
    } else {
        rest.iter().position(|c| *c == 0)? + 1
    };
    let rest = rest.get(mime + 1..)?;
    let at = if wide {
        rest.chunks_exact(2).position(|c| c == [0, 0])? * 2 + 2
    } else {
        rest.iter().position(|c| *c == 0)? + 1
    };
    out.picture = rest.get(at..)?.to_vec();
    Some(())
}

/// The older tag, in the last 128 bytes: texts of 30 bytes, the year, and in
/// the comment's last two the track.
fn id3v1<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let b = s.get(s.len.checked_sub(128)?, 128)?;
    let b = b.strip_prefix(b"TAG")?;
    let mut put = |tag, from: usize, n: usize| {
        let t = b[from..from + n].split(|c| *c == 0).next();
        out.tags.put(tag, &id3_text(0, t.unwrap_or_default())?);
        Some(())
    };
    put(Tag::Title, 0, 30)?;
    put(Tag::Artist, 30, 30)?;
    put(Tag::Album, 60, 30)?;
    put(Tag::Year, 90, 4)?;
    if b[122] == 0 && b[123] != 0 {
        out.tags.put(Tag::Track, &b[123].to_string());
    }
    if b[124] != 0xFF {
        out.tags.put(Tag::Genre, &b[124].to_string());
    }
    Some(())
}

fn id3_text(encoding: u8, b: &[u8]) -> Option<String> {
    let wide = |b: &[u8], big: bool| {
        let units: Vec<u16> = b
            .chunks_exact(2)
            .map(|c| {
                if big {
                    u16::from_be_bytes([c[0], c[1]])
                } else {
                    u16::from_le_bytes([c[0], c[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    let s = match encoding {
        0 => b.iter().map(|b| char::from(*b)).collect(),
        1 => match b {
            [0xFE, 0xFF, rest @ ..] => wide(rest, true),
            [0xFF, 0xFE, rest @ ..] => wide(rest, false),
            _ => wide(b, false),
        },
        2 => wide(b, true),
        3 => String::from_utf8_lossy(b).into_owned(),
        _ => return None,
    };
    // The first of several values.
    Some(text(s.split('\0').next().unwrap_or_default()))
}

/// The duration of MPEG audio whose first frame is at `at` or soon after.
fn mp3<T: Read + Seek>(s: &mut Source<T>, at: u64, out: &mut Found) -> Option<()> {
    let b = s.some(at, 16 << 10)?;
    let (skip, f) = (0..b.len().saturating_sub(4)).find_map(|i| Some((i, frame(&b[i..])?)))?;
    let first = &b[skip..];
    // A header in the first frame counts the frames of a file whose rate
    // changes.
    let side = match (f.mpeg1, f.mono) {
        (true, false) => 36,
        (true, true) | (false, false) => 21,
        (false, true) => 13,
    };
    let counted = match first.get(side..side + 4) {
        Some(b"Xing" | b"Info") if be32(first, side + 4)? & 1 == 1 => be32(first, side + 8),
        _ if first.get(36..40) == Some(b"VBRI") => be32(first, 50),
        _ => None,
    };
    out.duration_ms = match counted {
        Some(frames) => ms(u64::from(frames) * u64::from(f.samples), f.rate.into())?,
        None => ms((s.len - at - skip as u64) * 8, u64::from(f.kilobits) * 1000)?,
    };
    Some(())
}

struct Frame {
    mpeg1: bool,
    mono: bool,
    samples: u32,
    rate: u32,
    kilobits: u32,
}

fn frame(b: &[u8]) -> Option<Frame> {
    let h = be32(b, 0)?;
    if h >> 21 != 0x7FF {
        return None;
    }
    let mpeg1 = match h >> 19 & 3 {
        3 => true,
        0 | 2 => false,
        _ => return None,
    };
    let layer = 4 - (h >> 17 & 3);
    let kilobits = match (mpeg1, layer) {
        (true, 1) => [
            32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        (true, 2) => [
            32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        (true, 3) => [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        (false, 1) => [
            32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        (false, 2 | 3) => [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        _ => return None,
    };
    let kilobits = *kilobits.get(((h >> 12 & 15) as usize).checked_sub(1)?)?;
    let rate = *[44_100u32, 48_000, 32_000].get((h >> 10 & 3) as usize)?;
    Some(Frame {
        mpeg1,
        mono: h >> 6 & 3 == 3,
        samples: match (mpeg1, layer) {
            (_, 1) => 384,
            (false, 3) => 576,
            _ => 1152,
        },
        rate: match h >> 19 & 3 {
            3 => rate,
            2 => rate / 2,
            _ => rate / 4,
        },
        kilobits,
    })
}

#[cfg(test)]
#[path = "filemeta_tests.rs"]
mod tests;
