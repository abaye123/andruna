//! What a media file says about itself (ADR 0256): size of the picture,
//! orientation, duration, when it was taken, title.
//!
//! The files come from apps, downloads and the user: untrusted input. So
//! this reads through [`Source`], which never reads outside the file and
//! gives up after a fixed number of reads and bytes; every number of a file
//! is checked before it is used, and every loop goes forward. A file that
//! makes no sense has no information; that is not an error.

use std::io::{Read, Seek, SeekFrom};

use andruna_ipc::media::MediaInfo;

/// The most bytes and reads one file may cost.
const MAX_BYTES: usize = 4 << 20;
const MAX_READS: usize = 4096;
/// The longest title, artist or album kept, in characters.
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

/// What [`read`] found; `info.taken_ms` is still 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub info: MediaInfo,
    pub taken: Option<Taken>,
}

struct Source<'a, T> {
    f: &'a mut T,
    len: u64,
    bytes: usize,
    reads: usize,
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
    let mut out = Found::default();
    let Ok(len) = f.seek(SeekFrom::End(0)) else {
        return out;
    };
    let mut s = Source {
        f,
        len,
        bytes: MAX_BYTES,
        reads: MAX_READS,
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
        [0xFF, b, ..] if b & 0xE0 == 0xE0 => mp3(&mut s, 0, &mut out),
        _ => None,
    };
    let i = &mut out.info;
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
                out.info.height = be16(&b, 1)?.into();
                out.info.width = be16(&b, 3)?.into();
                return Some(());
            }
            0xE1 if out.taken.is_none() && out.info.orientation == 0 => {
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
                out.info.orientation = match u16_at(value)? {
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
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if y < 1900 || !(1..=*days.get(month)?).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    // Days since 1970-01-01, by whole years and months.
    let before = |y: i64| (y - 1) * 365 + (y - 1) / 4 - (y - 1) / 100 + (y - 1) / 400;
    let day = before(y) - before(1970) + days[..month].iter().sum::<i64>() + d - 1;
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
                out.info.width = be32(&b, 0)?;
                out.info.height = be32(&b, 4)?;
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
    out.info.width = le16(h, 6)?.into();
    out.info.height = le16(h, 8)?.into();
    Some(())
}

fn bmp(h: &[u8], out: &mut Found) -> Option<()> {
    if le32(h, 14)? == 12 {
        out.info.width = le16(h, 18)?.into();
        out.info.height = le16(h, 20)?.into();
    } else {
        out.info.width = u32::try_from(le32(h, 18)? as i32).ok()?;
        // Negative: the rows go from the top.
        out.info.height = (le32(h, 22)? as i32).unsigned_abs();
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
                out.info.width = le24(&b, 4)? + 1;
                out.info.height = le24(&b, 7)? + 1;
            }
            b"VP8 " if out.info.width == 0 => {
                let b = s.get(at, 10)?;
                if b[3..6] != [0x9D, 0x01, 0x2A] {
                    return None;
                }
                out.info.width = u32::from(le16(&b, 6)? & 0x3FFF);
                out.info.height = u32::from(le16(&b, 8)? & 0x3FFF);
            }
            b"VP8L" if out.info.width == 0 => {
                let b = s.get(at, 5)?;
                let v = le32(&b, 1)?;
                out.info.width = (v & 0x3FFF) + 1;
                out.info.height = (v >> 14 & 0x3FFF) + 1;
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
            b"fmt " => rate = le32(&s.get(at, 12)?, 8)?,
            b"data" => {
                // A recording that was cut off says more than there is.
                let n = u64::from(n).min(s.len - at);
                out.info.duration_ms = ms(n, rate.into())?;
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
}

fn mp4<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let mut m = Mp4::default();
    let end = s.len;
    let r = m.boxes(s, 0, end, &mut Vec::new(), out);
    (out.info.width, out.info.height) = m.size;
    if m.rotation != 0 {
        out.info.orientation = m.rotation;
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
                | (Some(b"meta"), b"iprp" | b"ilst")
                | (Some(b"iprp"), b"ipco") => Some(from),
                (Some(b"ilst"), [0xA9, ..]) => {
                    self.tag(s, kind, from, to, out);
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
                r?;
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
            out.info.duration_ms = ms(length, scale.into())?;
        }
        // Seconds since 1904, in UTC. Many files have 0 there.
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
        let field = match &kind[1..] {
            b"nam" => &mut out.info.title,
            b"ART" => &mut out.info.artist,
            b"alb" => &mut out.info.album,
            _ => return None,
        };
        let (data, from, to) = mp4_box(s, from, to)?;
        let n = usize::try_from(to.checked_sub(from.checked_add(8)?)?).ok()?;
        if &data == b"data" {
            let b = s.get(from + 8, n.min(MAX_TEXT * 4))?;
            *field = text(&String::from_utf8_lossy(&b));
        }
        Some(())
    }
}

/// `at`: where `fLaC` is.
fn flac<T: Read + Seek>(s: &mut Source<T>, at: u64, out: &mut Found) -> Option<()> {
    let mut at = at + 4;
    loop {
        let h = be32(&s.get(at, 4)?, 0)?;
        let n = h & 0xFF_FFFF;
        match h >> 24 & 0x7F {
            0 => {
                // Rate in 20 bits, 8 bits of others, samples in 36.
                let v = be64(&s.get(at + 4, 18)?, 10)?;
                out.info.duration_ms = ms(v & 0xF_FFFF_FFFF, v >> 44)?;
            }
            4 => {
                let b = s.get(at + 4, n as usize)?;
                comments(&b, out);
            }
            _ => {}
        }
        if h >> 31 == 1 {
            return Some(());
        }
        at += 4 + u64::from(n);
    }
}

/// Vorbis comments: `NAME=value`.
fn comments(b: &[u8], out: &mut Found) -> Option<()> {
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
        let field = match c[..eq].to_ascii_uppercase().as_slice() {
            b"TITLE" => &mut out.info.title,
            b"ARTIST" => &mut out.info.artist,
            b"ALBUM" => &mut out.info.album,
            _ => continue,
        };
        if field.is_empty() {
            *field = text(&String::from_utf8_lossy(&c[eq + 1..]));
        }
    }
    Some(())
}

fn ogg<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let b = s.some(0, 64 << 10)?;
    let first = 27 + usize::from(*b.get(26)?);
    let packet = b.get(first..)?;
    let (rate, skip) = if packet.starts_with(b"\x01vorbis") {
        (le32(packet, 12)?, 0)
    } else if packet.starts_with(b"OpusHead") {
        (48_000, u64::from(le16(packet, 10)?))
    } else {
        return None;
    };
    // The comments, when they are in one page.
    let find = |what: &[u8]| Some(b.windows(what.len()).position(|w| w == what)? + what.len());
    if let Some(at) = find(b"\x03vorbis").or_else(|| find(b"OpusTags")) {
        comments(&b[at..], out);
    }
    // The last page says how many samples there are.
    let from = s.len.saturating_sub(64 << 10);
    let tail = s.some(from, 64 << 10)?;
    let last = tail.windows(4).rposition(|w| w == b"OggS")?;
    let samples = u64::from_le_bytes(tail.get(last + 6..last + 14)?.try_into().ok()?);
    if samples != u64::MAX {
        out.info.duration_ms = ms(samples.saturating_sub(skip), rate.into())?;
    }
    Some(())
}

/// A size of ID3v2: 7 bits a byte.
fn syncsafe(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)?
        .iter()
        .try_fold(0, |n, b| (b & 0x80 == 0).then(|| n << 7 | u32::from(*b)))
}

fn id3<T: Read + Seek>(s: &mut Source<T>, out: &mut Found) -> Option<()> {
    let h = s.get(0, 10)?;
    let (version, flags, size) = (h[3], h[5], syncsafe(&h, 6)?);
    let end = 10 + u64::from(size) + if flags & 0x10 != 0 { 10 } else { 0 };
    // Unsynchronised tags are rare, and 2.2 is older still: no text then.
    if (version == 3 || version == 4) && flags & 0x80 == 0 {
        let _ = id3_frames(s, version, flags, 10 + u64::from(size), out);
    }
    if s.get(end, 4).is_some_and(|b| b == b"fLaC") {
        return flac(s, end, out);
    }
    mp3(s, end, out)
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
    if flags & 0x40 != 0 {
        let n = size(&s.get(at, 4)?, 0)?;
        at += u64::from(n) + if version == 4 { 0 } else { 4 };
    }
    while at + 10 <= end {
        let h = s.get(at, 10)?;
        if h[0] == 0 {
            return Some(());
        }
        let n = size(&h, 4)?;
        at += 10;
        let field = match &h[..4] {
            b"TIT2" => &mut out.info.title,
            b"TPE1" => &mut out.info.artist,
            b"TALB" => &mut out.info.album,
            _ => {
                at += u64::from(n);
                continue;
            }
        };
        if at + u64::from(n) > end {
            return None;
        }
        // Compressed, encrypted or otherwise not plain.
        if h[9] == 0 && n > 1 {
            let b = s.get(at, (n as usize).min(MAX_TEXT * 4 + 3))?;
            *field = id3_text(b[0], &b[1..])?;
        }
        at += u64::from(n);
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
    out.info.duration_ms = match counted {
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
#[path = "meta_tests.rs"]
pub(super) mod tests;
