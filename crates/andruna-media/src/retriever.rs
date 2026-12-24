//! MediaMetadataRetriever (ADR 0277): what a file says of itself, by the
//! number of the key (`METADATA_KEY_*`), and pictures of its video. The
//! rules are those of Android's own retriever.

use std::time::{Duration, Instant};

use crate::codec::{Codec, FLAG_END_OF_STREAM, Out};
use crate::errno;
use crate::extractor::{Demux, SAMPLE_FLAG_SYNC, Sample};
use crate::filemeta::{Found, Tag};
use crate::mformat::{self as mf, Format, Value};
use crate::yuv::{self, Nv12};

/// MediaMetadataRetriever's `OPTION_*`.
pub const PREVIOUS_SYNC: u32 = 0;
pub const NEXT_SYNC: u32 = 1;
pub const CLOSEST_SYNC: u32 = 2;
pub const CLOSEST: u32 = 3;

/// The key of the embedded picture in [`metadata`]; the others are numbers.
pub const PICTURE: &str = "picture";

/// How long a decoder may give nothing.
const PATIENCE: Duration = Duration::from_secs(30);

/// The MIME type of a file by its first bytes, as Android's extractors name
/// their containers; `None`: the type of its first track.
fn container(head: &[u8], video: bool) -> Option<&'static str> {
    let at = |i: usize, s: &[u8]| head.get(i..i + s.len()) == Some(s);
    Some(if at(4, b"ftyp") {
        if video { "video/mp4" } else { "audio/mp4" }
    } else if at(0, &[0x1A, 0x45, 0xDF, 0xA3]) {
        // The document type stands in the first element.
        if head.windows(4).any(|w| w == b"webm") {
            "video/webm"
        } else if video {
            "video/x-matroska"
        } else {
            "audio/x-matroska"
        }
    } else if at(0, b"OggS") {
        "audio/ogg"
    } else if at(0, b"RIFF") && at(8, b"WAVE") {
        "audio/x-wav"
    } else if at(0, b"RIFF") && at(8, b"AVI ") {
        "video/avi"
    } else if at(0, &[0x47]) && at(188, &[0x47]) {
        "video/mp2ts"
    } else {
        return None;
    })
}

/// The answers of `extractMetadata` as texts, and the picture as bytes.
/// `head`: the first bytes of the file; `len`: its length.
pub fn metadata(
    head: &[u8],
    len: u64,
    tracks: &[Format],
    duration: Option<i64>,
    found: &Found,
) -> Format {
    let mut out = Format::new();
    let mut put = |key: u32, v: &str| {
        if !v.is_empty() {
            out.set_str(&key.to_string(), v);
        }
    };
    for (key, tag) in [
        (0, Tag::Track),
        (1, Tag::Album),
        (2, Tag::Artist),
        (3, Tag::Author),
        (4, Tag::Composer),
        (5, Tag::Date),
        (6, Tag::Genre),
        (7, Tag::Title),
        (8, Tag::Year),
        (11, Tag::Writer),
        (13, Tag::AlbumArtist),
        (14, Tag::Disc),
        (15, Tag::Compilation),
        (23, Tag::Location),
    ] {
        put(key, found.tags.get(tag));
    }
    let of = |kind: &str| {
        tracks
            .iter()
            .find(|t| t.str(mf::MIME).is_some_and(|m| m.starts_with(kind)))
    };
    let audio = of("audio/");
    let video = of("video/").filter(|v| v.int(mf::WIDTH).is_some() && v.int(mf::HEIGHT).is_some());
    let number = |v: Option<i32>| v.map(|v| v.to_string()).unwrap_or_default();

    let first = tracks.first().and_then(|t| t.str(mf::MIME));
    let mime = container(head, video.is_some()).or(match first {
        Some("audio/mp4a-latm") => Some("audio/aac-adts"),
        t => t,
    });
    put(12, mime.unwrap_or_default());
    put(10, &tracks.len().to_string());
    // Of the longest track.
    let us = tracks
        .iter()
        .filter_map(|t| t.long(mf::DURATION))
        .max()
        .or(duration)
        .unwrap_or(0)
        .max(0);
    put(9, &(us.saturating_add(500) / 1000).to_string());
    if let Some(a) = audio {
        put(16, "yes");
        put(38, &number(a.int(mf::SAMPLE_RATE)));
        if found.bits > 0 {
            put(39, &found.bits.to_string());
        }
    }
    if let Some(v) = video {
        put(17, "yes");
        put(18, &number(v.int(mf::WIDTH)));
        put(19, &number(v.int(mf::HEIGHT)));
        put(24, &v.int(mf::ROTATION).unwrap_or(0).to_string());
        put(40, v.str(mf::MIME).unwrap_or_default());
        if found.video_frames > 0 {
            put(32, &found.video_frames.to_string());
        }
        let colors = [mf::COLOR_STANDARD, mf::COLOR_TRANSFER, mf::COLOR_RANGE];
        if let [Some(standard), Some(transfer), Some(range)] = colors.map(|k| v.int(k)) {
            put(35, &standard.to_string());
            put(36, &transfer.to_string());
            put(37, &range.to_string());
        }
    }
    let rate = match audio.and_then(|a| a.int(mf::BIT_RATE)) {
        Some(r) if tracks.len() == 1 => Some(i128::from(r)),
        _ if us > 0 => Some(i128::from(len) * 8_000_000 / i128::from(us)),
        _ => None,
    };
    put(20, &rate.map(|r| r.to_string()).unwrap_or_default());
    if !found.picture.is_empty() {
        out.set(PICTURE, Value::Bytes(found.picture.clone()));
    }
    out
}

/// A picture of a video, upright: rows of R, G, B, A.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub time_us: i64,
    pub rgba: Vec<u8>,
}

/// Which picture is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    /// Near a time (negative: any), by an `OPTION_*`.
    At(i64, u32),
    /// The nth, from 0.
    Nth(usize),
}

/// Decodes one picture of the first video track. The selection and the
/// place of `d` are other ones afterwards.
pub(crate) fn picture(d: &mut dyn Demux, which: Which) -> Result<Picture, i32> {
    let formats = d.formats();
    let track = formats
        .iter()
        .position(|f| f.str(mf::MIME).is_some_and(|m| m.starts_with("video/")))
        .ok_or(errno::ENODATA)?;
    for t in 0..formats.len() {
        d.select(t, t == track)?;
    }
    let format = &formats[track];
    let raw = match which {
        Which::Nth(n) => {
            d.seek(0)?;
            let mut times = Vec::new();
            while let Some(s) = d.next()? {
                times.push(s.time_us);
            }
            // In the order they are shown.
            times.sort_unstable();
            let t = *times.get(n).ok_or(errno::EINVAL)?;
            d.seek(t)?;
            closest(d, format, t)?
        }
        Which::At(t, CLOSEST) if t >= 0 => {
            d.seek(t)?;
            closest(d, format, t)?
        }
        Which::At(t, option) => {
            let s = sync_sample(d, t.max(0), option)?;
            let at = s.time_us;
            match alone(format, s)? {
                Some(raw) => raw,
                // The decoder wants to see more before it gives the picture.
                None => {
                    d.seek(at)?;
                    closest(d, format, at)?
                }
            }
        }
    };
    upright(&raw, format.int(mf::ROTATION).unwrap_or(0))
}

fn next_sync(d: &mut dyn Demux) -> Result<Option<Sample>, i32> {
    while let Some(s) = d.next()? {
        if s.flags & SAMPLE_FLAG_SYNC != 0 {
            return Ok(Some(s));
        }
    }
    Ok(None)
}

/// The sync sample before, after or nearest to `t`.
fn sync_sample(d: &mut dyn Demux, t: i64, option: u32) -> Result<Sample, i32> {
    d.seek(t)?;
    let before = next_sync(d)?.ok_or(errno::ENODATA)?;
    if before.time_us >= t || option == PREVIOUS_SYNC {
        return Ok(before);
    }
    let after = loop {
        match next_sync(d)? {
            Some(s) if s.time_us < t => {}
            s => break s,
        }
    };
    match after {
        Some(a) if option == NEXT_SYNC || a.time_us - t < t - before.time_us => Ok(a),
        None if option == NEXT_SYNC => Err(errno::ENODATA),
        _ => Ok(before),
    }
}

/// A decoded picture as the decoder gives it.
struct Raw {
    nv12: Vec<u8>,
    time_us: i64,
    layout: Format,
}

/// A decoder and what it gave last.
struct Decoder {
    codec: Codec,
    layout: Format,
    since: Instant,
    ended: bool,
}

impl Decoder {
    fn new(format: &Format) -> Result<Decoder, i32> {
        let codec = Codec::create(format.str(mf::MIME).unwrap_or(""), false, false)?;
        let layout = codec.configure(format.clone())?;
        Ok(Decoder {
            codec,
            layout,
            since: Instant::now(),
            ended: false,
        })
    }

    /// The next picture; `None`: none within `wait`, or no more
    /// ([`Decoder::ended`]).
    fn next(&mut self, wait: Duration) -> Result<Option<Raw>, i32> {
        loop {
            match self.codec.dequeue(wait)? {
                Some(Out::FormatChanged(f)) => self.layout = f,
                Some(Out::Frame { flags, .. }) if flags & FLAG_END_OF_STREAM != 0 => {
                    self.ended = true;
                    return Ok(None);
                }
                Some(Out::Frame { data, time_us, .. }) => {
                    self.since = Instant::now();
                    return Ok(Some(Raw {
                        nv12: data,
                        time_us,
                        layout: self.layout.clone(),
                    }));
                }
                None if self.since.elapsed() > PATIENCE => return Err(errno::ETIMEDOUT),
                None => return Ok(None),
            }
        }
    }
}

/// The picture of one sample, when the decoder gives it without others.
fn alone(format: &Format, s: Sample) -> Result<Option<Raw>, i32> {
    let mut c = Decoder::new(format)?;
    c.codec.queue(s.data, s.time_us, 0)?;
    c.codec.queue(Vec::new(), s.time_us, FLAG_END_OF_STREAM)?;
    while !c.ended {
        match c.next(Duration::from_millis(100)) {
            Ok(None) => {}
            Ok(raw) => return Ok(raw),
            Err(errno::ETIMEDOUT) => return Err(errno::ETIMEDOUT),
            // Read with the samples after it.
            Err(_) => break,
        }
    }
    Ok(None)
}

/// Decodes from the place of `d` until the picture nearest to `t`.
fn closest(d: &mut dyn Demux, format: &Format, t: i64) -> Result<Raw, i32> {
    /// Inputs waiting for the decoder.
    const AHEAD: usize = 4;
    let mut c = Decoder::new(format)?;
    let mut before: Option<Raw> = None;
    let mut fed = false;
    let failed = loop {
        if !fed && c.codec.pending() < AHEAD {
            let queued = match d.next()? {
                Some(s) => c.codec.queue(s.data, s.time_us, 0),
                None => {
                    fed = true;
                    c.codec.queue(Vec::new(), 0, FLAG_END_OF_STREAM)
                }
            };
            // The pictures before the damaged place come first.
            fed |= queued.is_err();
        }
        let wait = if fed || c.codec.pending() >= AHEAD {
            Duration::from_millis(50)
        } else {
            Duration::ZERO
        };
        match c.next(wait) {
            Ok(Some(raw)) if raw.time_us < t => before = Some(raw),
            Ok(Some(raw)) => {
                return Ok(match before {
                    Some(b) if t - b.time_us <= raw.time_us - t => b,
                    _ => raw,
                });
            }
            Ok(None) if c.ended => break errno::ENODATA,
            Ok(None) => {}
            Err(e) => break e,
        }
    };
    before.ok_or(failed)
}

/// The visible part of a decoder's picture in RGBA, turned by `degrees`
/// clockwise.
fn upright(raw: &Raw, degrees: i32) -> Result<Picture, i32> {
    let of = |key: &str| {
        raw.layout
            .int(key)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v <= 1 << 16)
    };
    let (Some(width), Some(height)) = (of(mf::WIDTH), of(mf::HEIGHT)) else {
        return Err(errno::EIO);
    };
    let (x, y) = (
        of(mf::CROP_LEFT).unwrap_or(0),
        of(mf::CROP_TOP).unwrap_or(0),
    );
    let right = of(mf::CROP_RIGHT).map_or(width, |r| r + 1).min(width);
    let bottom = of(mf::CROP_BOTTOM).map_or(height, |b| b + 1).min(height);
    let (Some(w), Some(h)) = (right.checked_sub(x), bottom.checked_sub(y)) else {
        return Err(errno::EIO);
    };
    let layout = Nv12 {
        width,
        height,
        stride: of(mf::STRIDE).unwrap_or(width),
        slice_height: of(mf::SLICE_HEIGHT).unwrap_or(height),
        // BT.2020's matrix is nearer to BT.709 than to BT.601.
        bt709: matches!(
            raw.layout.int(mf::COLOR_STANDARD),
            Some(mf::COLOR_STANDARD_BT709 | mf::COLOR_STANDARD_BT2020)
        ),
        full_range: raw.layout.int(mf::COLOR_RANGE) == Some(mf::COLOR_RANGE_FULL),
    };
    // Checked before the memory of the picture is taken: then it is at most
    // four times what the decoder gave.
    if layout.stride < width
        || layout.slice_height < height
        || raw.nv12.len() < layout.stride as usize * height as usize
    {
        return Err(errno::EIO);
    }
    let mut rgba = vec![0; w as usize * h as usize * 4];
    if rgba.is_empty() || !yuv::nv12_to_rgba(&raw.nv12, &layout, (x, y, w, h), &mut rgba, w) {
        return Err(errno::EIO);
    }
    let (width, height, rgba) = turned(rgba, w, h, degrees);
    Ok(Picture {
        width,
        height,
        time_us: raw.time_us,
        rgba,
    })
}

/// Turns rows of 4-byte pixels clockwise by 0, 90, 180 or 270 degrees.
fn turned(px: Vec<u8>, w: u32, h: u32, degrees: i32) -> (u32, u32, Vec<u8>) {
    let (wide, high) = (w as usize, h as usize);
    // Where the pixel (x, y) of the result was.
    let from: &dyn Fn(usize, usize) -> usize = match degrees.rem_euclid(360) {
        90 => &|x, y| (high - 1 - x) * wide + y,
        180 => &|x, y| (high - 1 - y) * wide + wide - 1 - x,
        270 => &|x, y| x * wide + wide - 1 - y,
        _ => return (w, h, px),
    };
    let (w, h) = if degrees % 180 == 0 { (w, h) } else { (h, w) };
    let mut out = Vec::with_capacity(px.len());
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = from(x, y) * 4;
            out.extend_from_slice(&px[i..i + 4]);
        }
    }
    (w, h, out)
}

#[cfg(test)]
#[path = "retriever_tests.rs"]
mod tests;
