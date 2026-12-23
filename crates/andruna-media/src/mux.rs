//! MediaMuxer: an MPEG-4 or 3GPP file from encoded samples (ADR 0258), as
//! writes at offsets that guest code does on the app's file descriptor.
//!
//! The file is `ftyp`, one `mdat` with the samples in the order they came,
//! and at `stop` a `moov`. The `mdat` header is written last, over a
//! 16-byte `free` box, so a file that was never stopped is no movie, as on
//! Android.
//!
//! Tracks: AVC and HEVC (Annex B in, length-prefixed in the file), AAC,
//! AMR-NB and AMR-WB. Others are refused when they are added.
//!
//! Samples come in decoding order with their presentation times only. The
//! decoding times are the presentation times in ascending order; where the
//! two differ (B frames) the file says by how much (`ctts`), and an edit
//! list keeps the presentation where the app put it.
//!
//! A file of [`Muxer::recording`] (ADR 0259) is one that plays while it is
//! written, as `recfile`'s (ADR 0235): after the `free` box comes a `moov`
//! without samples, then a fragment at each [`Muxer::flush`]. `stop` makes
//! the ordinary file of it.
//!
//! No I/O and no Windows calls here.

use crate::codec::{FLAG_CODEC_CONFIG, FLAG_END_OF_STREAM, FLAG_KEY_FRAME};
use crate::errno;
use crate::mformat::{self as mf, Format};
use crate::mtype;
use crate::recfile::{FileWrite, be, boxed, descriptor, full};

/// MediaMuxer.OutputFormat.
pub const OUTPUT_MPEG_4: u32 = 0;
pub const OUTPUT_3GPP: u32 = 2;

/// Units of a second in the movie header and the edit lists.
const MOVIE_SCALE: u64 = 10_000;
const VIDEO_SCALE: u32 = 90_000;
const MAX_TRACKS: usize = 64;
/// The largest codec specific data a file gets.
const MAX_CONFIG: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Avc,
    Hevc,
    Aac,
    AmrNb,
    AmrWb,
}

impl Kind {
    fn video(self) -> bool {
        matches!(self, Kind::Avc | Kind::Hevc)
    }
}

struct Sample {
    size: u32,
    time_us: i64,
    key: bool,
}

/// Samples of one track that follow each other in the file.
struct Chunk {
    offset: u64,
    samples: u32,
}

struct Track {
    kind: Kind,
    format: Format,
    /// `csd-0`, `csd-1`, `csd-2` one after the other.
    config: Vec<u8>,
    scale: u32,
    samples: Vec<Sample>,
    chunks: Vec<Chunk>,
    /// When the last sample ends, if the app said so.
    end_us: Option<i64>,
    /// In a recording: the bytes of the samples from `flushed` on, which
    /// are not in the file yet.
    pending: Vec<u8>,
    flushed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Adding,
    Started,
    Stopped,
}

/// One MediaMuxer.
pub struct Muxer {
    three_gpp: bool,
    state: State,
    tracks: Vec<Track>,
    rotation: i32,
    /// Degrees * 10000.
    location: Option<(i32, i32)>,
    len: u64,
    /// Where the `mdat` header goes.
    header: u64,
    last: Option<usize>,
    /// A recording's fragments so far.
    fragments: Option<u32>,
    out: Vec<FileWrite>,
}

impl Muxer {
    /// `EOPNOTSUPP` for a container that is not written here.
    pub fn new(output_format: u32) -> Result<Muxer, i32> {
        if !matches!(output_format, OUTPUT_MPEG_4 | OUTPUT_3GPP) {
            return Err(errno::EOPNOTSUPP);
        }
        Ok(Muxer {
            three_gpp: output_format == OUTPUT_3GPP,
            state: State::Adding,
            tracks: Vec::new(),
            rotation: 0,
            location: None,
            len: 0,
            header: 0,
            last: None,
            fragments: None,
            out: Vec::new(),
        })
    }

    /// A file that plays up to its last fragment at any time. Its tracks
    /// have all their decoders need before `start`, their samples' times
    /// count from the start of the recording, and video has no B frames.
    pub fn recording(output_format: u32) -> Result<Muxer, i32> {
        let mut m = Muxer::new(output_format)?;
        m.fragments = Some(0);
        Ok(m)
    }

    /// The new track's index.
    pub fn add_track(&mut self, f: Format) -> Result<usize, i32> {
        if self.state != State::Adding || self.tracks.len() >= MAX_TRACKS {
            return Err(errno::EINVAL);
        }
        let kind = match f.str(mf::MIME).ok_or(errno::EINVAL)? {
            "video/avc" => Kind::Avc,
            "video/hevc" => Kind::Hevc,
            "audio/mp4a-latm" => Kind::Aac,
            "audio/3gpp" => Kind::AmrNb,
            "audio/amr-wb" => Kind::AmrWb,
            _ => return Err(errno::EOPNOTSUPP),
        };
        let within = |k: &str, max: i32| {
            f.int(k)
                .filter(|v| (1..=max).contains(v))
                .ok_or(errno::EINVAL)
        };
        let scale = if kind.video() {
            within(mf::WIDTH, 0xffff)?;
            within(mf::HEIGHT, 0xffff)?;
            VIDEO_SCALE
        } else {
            within(mf::CHANNEL_COUNT, 255)?;
            within(mf::SAMPLE_RATE, 384_000)? as u32
        };
        let config: Vec<u8> = ["csd-0", "csd-1", "csd-2"]
            .iter()
            .filter_map(|k| f.bytes(k))
            .flatten()
            .copied()
            .collect();
        if config.len() > MAX_CONFIG {
            return Err(errno::EINVAL);
        }
        self.tracks.push(Track {
            kind,
            format: f,
            config,
            scale,
            samples: Vec::new(),
            chunks: Vec::new(),
            end_us: None,
            pending: Vec::new(),
            flushed: 0,
        });
        Ok(self.tracks.len() - 1)
    }

    /// How far a player turns the video clockwise: 0, 90, 180 or 270.
    pub fn set_rotation(&mut self, degrees: i32) -> Result<(), i32> {
        if self.state != State::Adding || !matches!(degrees, 0 | 90 | 180 | 270) {
            return Err(errno::EINVAL);
        }
        self.rotation = degrees;
        Ok(())
    }

    /// Where it was recorded, in degrees * 10000.
    pub fn set_location(&mut self, latitude: i32, longitude: i32) -> Result<(), i32> {
        if self.state != State::Adding
            || latitude.unsigned_abs() > 900_000
            || longitude.unsigned_abs() > 1_800_000
        {
            return Err(errno::EINVAL);
        }
        self.location = Some((latitude, longitude));
        Ok(())
    }

    pub fn start(&mut self) -> Result<(), i32> {
        if self.state != State::Adding || self.tracks.is_empty() {
            return Err(errno::EINVAL);
        }
        let live = self.fragments.is_some();
        if live && self.tracks.iter().any(|t| t.sample_entry().is_none()) {
            return Err(errno::EINVAL);
        }
        let brand: &[u8; 4] = if self.three_gpp { b"3gp4" } else { b"mp42" };
        let mut ftyp = [&brand[..], &[0; 4], b"isom", brand].concat();
        if live {
            // Fragments whose offsets count from their `moof`.
            ftyp.extend(b"iso5");
        }
        self.append(boxed(b"ftyp", &ftyp));
        self.header = self.len;
        self.append(boxed(b"free", &[0; 8]));
        if live {
            let (moov, _) = self.moov(true);
            self.append(moov);
        }
        self.state = State::Started;
        Ok(())
    }

    /// One sample in decoding order; flags are MediaCodec.BUFFER_FLAG_*.
    pub fn write(
        &mut self,
        track: usize,
        data: &[u8],
        time_us: i64,
        flags: i32,
    ) -> Result<(), i32> {
        if self.state != State::Started {
            return Err(errno::EINVAL);
        }
        let t = self.tracks.get_mut(track).ok_or(errno::EINVAL)?;
        if flags & FLAG_CODEC_CONFIG != 0 {
            // Known from the format, or given here instead.
            if t.config.is_empty() && data.len() <= MAX_CONFIG {
                t.config = data.to_vec();
            }
            return Ok(());
        }
        if data.is_empty() {
            if flags & FLAG_END_OF_STREAM != 0 {
                t.end_us = Some(time_us);
            }
            return Ok(());
        }
        let bytes = match t.kind {
            Kind::Avc | Kind::Hevc => length_prefixed(data, &t.config),
            Kind::Aac if t.format.int(mf::IS_ADTS) == Some(1) => {
                let h = mtype::adts_header_len(data).unwrap_or(0);
                if t.config.is_empty()
                    && let Some((c, ..)) = mtype::adts_config(data)
                {
                    t.config = c;
                }
                data[h.min(data.len())..].to_vec()
            }
            _ => data.to_vec(),
        };
        t.samples.push(Sample {
            size: u32::try_from(bytes.len()).map_err(|_| errno::EINVAL)?,
            time_us,
            key: flags & FLAG_KEY_FRAME != 0,
        });
        if self.fragments.is_some() {
            t.pending.extend(bytes);
            return Ok(());
        }
        match t.chunks.last_mut() {
            Some(c) if self.last == Some(track) => c.samples += 1,
            _ => t.chunks.push(Chunk {
                offset: self.len,
                samples: 1,
            }),
        }
        self.last = Some(track);
        self.append(bytes);
        Ok(())
    }

    /// Puts the samples a recording has so far into its file, as a
    /// fragment.
    pub fn flush(&mut self) {
        let Some(n) = self.fragments else {
            return;
        };
        if self.state != State::Started || self.tracks.iter().all(|t| t.pending.is_empty()) {
            return;
        }
        // Its length does not depend on the offsets in it.
        let head = self.moof(n + 1, 0).len() as u32 + 8;
        let mut b = self.moof(n + 1, head);
        let mut data = Vec::new();
        for t in &mut self.tracks {
            if t.pending.is_empty() {
                continue;
            }
            t.chunks.push(Chunk {
                offset: self.len + u64::from(head) + data.len() as u64,
                samples: (t.samples.len() - t.flushed) as u32,
            });
            t.flushed = t.samples.len();
            data.append(&mut t.pending);
        }
        b.extend(boxed(b"mdat", &data));
        self.fragments = Some(n + 1);
        self.append(b);
    }

    fn moof(&self, number: u32, mut data_offset: u32) -> Vec<u8> {
        let mut b = full(b"mfhd", 0, 0, &be(&[number]));
        for (id, t) in (1u32..).zip(&self.tracks) {
            if !t.pending.is_empty() {
                b.extend(t.traf(id, data_offset));
                data_offset += t.pending.len() as u32;
            }
        }
        boxed(b"moof", &b)
    }

    /// The file's length so far.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// About how long the file is when it ends now, its index included.
    pub fn size_if_ended(&self) -> u64 {
        let tracks: u64 = self
            .tracks
            .iter()
            .map(|t| {
                // Size, time and key frame of a picture, size of a sound.
                let each = if t.kind.video() { 16 } else { 4 };
                1000 + t.pending.len() as u64
                    + each * t.samples.len() as u64
                    + 20 * (t.chunks.len() as u64 + 1)
            })
            .sum();
        self.len + tracks
    }

    /// Ends the file. A track without samples, or without the data its
    /// decoder needs, is an error and is left out; the others are kept.
    pub fn stop(&mut self) -> Result<(), i32> {
        if self.state != State::Started {
            return Err(errno::EINVAL);
        }
        self.flush();
        self.state = State::Stopped;
        let mut header = 1u32.to_be_bytes().to_vec();
        header.extend(b"mdat");
        header.extend((self.len - self.header).to_be_bytes());
        let (moov, ids) = self.moov(false);
        self.append(moov);
        // The last write: from here on the file is a movie.
        self.out.push(FileWrite {
            offset: self.header,
            data: header,
        });
        if ids as usize == self.tracks.len() {
            Ok(())
        } else {
            Err(errno::EIO)
        }
    }

    /// The `moov` with every sample, and how many tracks it has; `empty`:
    /// of a recording that begins, for the fragments that follow it.
    fn moov(&self, empty: bool) -> (Vec<u8>, u32) {
        let start = self
            .tracks
            .iter()
            .flat_map(|t| t.samples.iter().map(|s| s.time_us))
            .min()
            .or(empty.then_some(0));
        let mut traks = Vec::new();
        let mut movie = 0;
        let mut ids = 0;
        for t in &self.tracks {
            if let (Some(start), Some(entry)) = (start, t.sample_entry())
                && (empty || !t.samples.is_empty())
            {
                ids += 1;
                let (trak, duration) = t.trak(ids, start, self.rotation, &entry);
                movie = movie.max(duration);
                traks.extend(trak);
            }
        }
        let mut rest = be(&[0x1_0000, 0x0100_0000, 0, 0]);
        rest.extend(be(&matrix(0, 0, 0)));
        rest.extend([0; 24]);
        rest.extend(be(&[ids + 1]));
        let mut b = timed(b"mvhd", 0, &[MOVIE_SCALE as u32], movie, &rest);
        b.extend(traks);
        if empty {
            let trex = |id| full(b"trex", 0, 0, &be(&[id, 1, 0, 0, 0]));
            b.extend(boxed(
                b"mvex",
                &(1..=ids).flat_map(trex).collect::<Vec<u8>>(),
            ));
        }
        if let Some((lat, lon)) = self.location {
            // ISO 6709, language "und".
            let of = |v: i32, w: usize| {
                let (s, a) = (if v < 0 { '-' } else { '+' }, v.unsigned_abs());
                format!("{s}{:0w$}.{:04}", a / 10_000, a % 10_000)
            };
            let s = format!("{}{}/", of(lat, 2), of(lon, 3));
            let mut x = (s.len() as u16).to_be_bytes().to_vec();
            x.extend([0x15, 0xc7]);
            x.extend(s.as_bytes());
            b.extend(boxed(b"udta", &boxed(b"\xa9xyz", &x)));
        }
        (boxed(b"moov", &b), ids)
    }

    /// The writes since the last call, to be done in order.
    pub fn take(&mut self) -> Vec<FileWrite> {
        std::mem::take(&mut self.out)
    }

    fn append(&mut self, data: Vec<u8>) {
        let offset = self.len;
        self.len += data.len() as u64;
        match self.out.last_mut() {
            Some(w) if w.offset + w.data.len() as u64 == offset => w.data.extend(data),
            _ => self.out.push(FileWrite { offset, data }),
        }
    }
}

/// An Annex B access unit with lengths in place of start codes; data
/// without a start code is one unit. Parameter sets the file's header has
/// already (`config`) are left out: Windows' reader, which the extractor
/// uses, puts them before key frames.
fn length_prefixed(data: &[u8], config: &[u8]) -> Vec<u8> {
    let mut units = mtype::nal_units(data);
    if units.is_empty() {
        units.push(data);
    }
    let known = mtype::nal_units(config);
    if units.iter().any(|u| !known.contains(u)) {
        units.retain(|u| !known.contains(u));
    }
    let mut out = Vec::with_capacity(data.len() + 4 * units.len());
    for u in units.into_iter().filter(|u| !u.is_empty()) {
        out.extend((u.len() as u32).to_be_bytes());
        out.extend(u);
    }
    out
}

/// A track header's matrix for a clockwise turn of a `w` x `h` picture.
fn matrix(degrees: i32, w: u32, h: u32) -> [u32; 9] {
    const ONE: u32 = 0x1_0000;
    const MINUS: u32 = 0xffff_0000;
    let (a, b, c, d, x, y) = match degrees {
        90 => (0, ONE, MINUS, 0, h << 16, 0),
        180 => (MINUS, 0, 0, MINUS, w << 16, h << 16),
        270 => (0, MINUS, ONE, 0, 0, w << 16),
        _ => (ONE, 0, 0, ONE, 0, 0),
    };
    [a, b, 0, c, d, 0, x, y, 0x4000_0000]
}

/// A box with the creation and modification times (not set), then `mid`,
/// the duration and `rest`, in its 32-bit or 64-bit form.
fn timed(kind: &[u8; 4], flags: u32, mid: &[u32], duration: u64, rest: &[u8]) -> Vec<u8> {
    let (version, mut b) = match u32::try_from(duration) {
        Ok(d) => (0, [be(&[0, 0]), be(mid), be(&[d])].concat()),
        Err(_) => {
            let d = duration.to_be_bytes().to_vec();
            (1, [vec![0; 16], be(mid), d].concat())
        }
    };
    b.extend(rest);
    full(kind, version, flags, &b)
}

/// (count, value) of equal values that follow each other.
fn runs(values: impl IntoIterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for v in values {
        match out.last_mut() {
            Some((n, last)) if *last == v => *n += 1,
            _ => out.push((1, v)),
        }
    }
    out
}

/// A table of pairs with its count.
fn pairs(kind: &[u8; 4], v: &[(u32, u32)]) -> Vec<u8> {
    let mut b = be(&[v.len() as u32]);
    for (n, x) in v {
        b.extend(be(&[*n, *x]));
    }
    full(kind, 0, 0, &b)
}

/// The times of a track in its own units.
#[derive(Debug, PartialEq)]
struct Times {
    /// Each sample's length in decoding order.
    deltas: Vec<u32>,
    /// Presentation less decoding time, never negative.
    offsets: Vec<u32>,
    /// The presentation time of the earliest sample.
    first: u32,
}

impl Track {
    fn times(&self) -> Times {
        if self.samples.is_empty() {
            return Times {
                deltas: Vec::new(),
                offsets: Vec::new(),
                first: 0,
            };
        }
        let first = self.samples.iter().map(|s| s.time_us).min().unwrap_or(0);
        let scale = i128::from(self.scale);
        let ticks = |us: i64| (i128::from(us) - i128::from(first)) * scale;
        let round = |x: i128| ((x + 500_000).div_euclid(1_000_000)).max(0) as u64;
        let shown: Vec<u64> = self
            .samples
            .iter()
            .map(|s| round(ticks(s.time_us)))
            .collect();
        let mut decoded = shown.clone();
        decoded.sort_unstable();
        // Times in microseconds cannot say a sound frame's length exactly:
        // within 3 us of the last length it is that length.
        if let Some(step) = self.frame_length() {
            let near = 3 * u64::from(self.scale) / 1_000_000 + 1;
            for i in 1..decoded.len() {
                let want = decoded[i - 1] + step;
                if decoded[i].abs_diff(want) <= near {
                    decoded[i] = want;
                }
            }
        }
        let clamp = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
        let mut deltas: Vec<u32> = decoded
            .windows(2)
            .map(|w| clamp(w[1].saturating_sub(w[0])))
            .collect();
        let end = self.end_us.map(|e| round(ticks(e)));
        let last = *decoded.last().unwrap_or(&0);
        deltas.push(match end {
            Some(e) if e > last => clamp(e - last),
            // As long as the one before it.
            _ => deltas.last().copied().unwrap_or_else(|| {
                self.frame_length()
                    .map_or(self.scale / self.frame_rate(), |l| l as u32)
            }),
        });
        if self.kind.video() {
            let shift = decoded
                .iter()
                .zip(&shown)
                .map(|(d, s)| d.saturating_sub(*s))
                .max()
                .unwrap_or(0);
            let offsets = decoded
                .iter()
                .zip(&shown)
                .map(|(d, s)| clamp(s + shift - d))
                .collect();
            Times {
                deltas,
                offsets,
                first: clamp(shift),
            }
        } else {
            Times {
                offsets: vec![0; deltas.len()],
                deltas,
                first: 0,
            }
        }
    }

    /// The samples not in the file yet, in a fragment: each has its length,
    /// size and flags.
    fn traf(&self, id: u32, data_offset: u32) -> Vec<u8> {
        let new = &self.samples[self.flushed..];
        let at = |s: &Sample| {
            let t = i128::from(s.time_us.max(0)) * i128::from(self.scale);
            ((t + 500_000) / 1_000_000) as u64
        };
        let mut run = be(&[new.len() as u32, data_offset]);
        let mut long = self
            .frame_length()
            .map_or(self.scale / self.frame_rate(), |l| l as u32);
        for (i, s) in new.iter().enumerate() {
            if let Some(next) = new.get(i + 1) {
                long = at(next).saturating_sub(at(s)) as u32;
            }
            // Depends on no other sample, or is no sync sample and does.
            let flags = if s.key || !self.kind.video() {
                0x0200_0000
            } else {
                0x0101_0000
            };
            run.extend(be(&[long, s.size, flags]));
        }
        let time = new.first().map_or(0, at);
        boxed(
            b"traf",
            &[
                // default-base-is-moof
                full(b"tfhd", 0, 0x02_0000, &be(&[id])),
                full(b"tfdt", 1, 0, &time.to_be_bytes()),
                // The data's offset; length, size and flags of each.
                full(b"trun", 0, 0x701, &run),
            ]
            .concat(),
        )
    }

    fn frame_rate(&self) -> u32 {
        self.format
            .int(mf::FRAME_RATE)
            .map_or(30, |r| r.clamp(1, 1000) as u32)
    }

    /// Units in one frame of sound.
    fn frame_length(&self) -> Option<u64> {
        match self.kind {
            Kind::Aac => Some(1024),
            Kind::AmrNb | Kind::AmrWb => Some(u64::from(self.scale) / 50),
            _ => None,
        }
    }

    /// The track, and its end in the movie's units.
    fn trak(&self, id: u32, start_us: i64, rotation: i32, entry: &[u8]) -> (Vec<u8>, u64) {
        let video = self.kind.video();
        let times = self.times();
        let media: u64 = times.deltas.iter().map(|d| u64::from(*d)).sum();
        let first = self.samples.iter().map(|s| s.time_us).min().unwrap_or(0);
        let late = (i128::from(first) - i128::from(start_us)).max(0);
        let late = (late * i128::from(MOVIE_SCALE) / 1_000_000) as u64;
        let long = media * MOVIE_SCALE / u64::from(self.scale);

        let side = |k: &str| self.format.int(k).unwrap_or(0) as u32;
        let (w, h) = (side(mf::WIDTH), side(mf::HEIGHT));
        let mut rest = be(&[0, 0, 0, if video { 0 } else { 0x0100_0000 }]);
        rest.extend(be(&matrix(if video { rotation } else { 0 }, w, h)));
        rest.extend(if video {
            be(&[w << 16, h << 16])
        } else {
            be(&[0, 0])
        });
        // Enabled, in the movie, in the preview.
        let tkhd = timed(b"tkhd", 7, &[id, 0], late + long, &rest);
        let mut edits = Vec::new();
        if late > 0 {
            edits.push((late, -1i64));
        }
        if late > 0 || times.first > 0 {
            edits.push((long, i64::from(times.first)));
        }
        let edts = if edits.is_empty() {
            Vec::new()
        } else {
            let mut b = be(&[edits.len() as u32]);
            for (d, at) in &edits {
                b.extend(d.to_be_bytes());
                b.extend(at.to_be_bytes());
                b.extend(be(&[0x1_0000]));
            }
            boxed(b"edts", &full(b"elst", 1, 0, &b))
        };

        // Language "und".
        let mdhd = timed(b"mdhd", 0, &[self.scale], media, &be(&[0x55c4_0000]));
        let mut x = be(&[0]);
        x.extend(if video { b"vide" } else { b"soun" });
        x.extend([0; 12]);
        x.extend(if video {
            &b"VideoHandler\0"[..]
        } else {
            &b"SoundHandler\0"[..]
        });
        let hdlr = full(b"hdlr", 0, 0, &x);
        let head = if video {
            full(b"vmhd", 0, 1, &[0; 8])
        } else {
            full(b"smhd", 0, 0, &[0; 4])
        };
        let mut d = be(&[1]);
        d.extend(full(b"url ", 0, 1, &[]));
        let dinf = boxed(b"dinf", &full(b"dref", 0, 0, &d));
        let stbl = self.stbl(&times, entry);
        let minf = boxed(b"minf", &[head, dinf, stbl].concat());
        let mdia = boxed(b"mdia", &[mdhd, hdlr, minf].concat());
        (boxed(b"trak", &[tkhd, edts, mdia].concat()), late + long)
    }

    fn stbl(&self, times: &Times, entry: &[u8]) -> Vec<u8> {
        let mut b = full(b"stsd", 0, 0, &[&be(&[1])[..], entry].concat());
        b.extend(pairs(b"stts", &runs(times.deltas.iter().copied())));
        if times.offsets.iter().any(|o| *o != 0) {
            b.extend(pairs(b"ctts", &runs(times.offsets.iter().copied())));
        }
        if self.kind.video() && self.samples.iter().any(|s| !s.key) {
            let keys: Vec<u32> = (1..)
                .zip(&self.samples)
                .filter(|(_, s)| s.key)
                .map(|(i, _)| i)
                .collect();
            let mut k = be(&[keys.len() as u32]);
            k.extend(be(&keys));
            b.extend(full(b"stss", 0, 0, &k));
        }
        let mut sizes = be(&[0, self.samples.len() as u32]);
        sizes.extend(self.samples.iter().flat_map(|s| s.size.to_be_bytes()));
        b.extend(full(b"stsz", 0, 0, &sizes));
        // An entry where the chunks' sample count changes.
        let (mut entries, mut n, mut last) = (Vec::new(), 0, 0);
        for (i, c) in (1u32..).zip(&self.chunks) {
            if c.samples != last {
                entries.extend(be(&[i, c.samples, 1]));
                n += 1;
                last = c.samples;
            }
        }
        b.extend(full(b"stsc", 0, 0, &[be(&[n]), entries].concat()));
        let small = self.chunks.iter().all(|c| u32::try_from(c.offset).is_ok());
        let mut o = be(&[self.chunks.len() as u32]);
        for c in &self.chunks {
            if small {
                o.extend((c.offset as u32).to_be_bytes());
            } else {
                o.extend(c.offset.to_be_bytes());
            }
        }
        b.extend(full(if small { b"stco" } else { b"co64" }, 0, 0, &o));
        boxed(b"stbl", &b)
    }

    /// How a player decodes the track; `None` without the data it needs.
    fn sample_entry(&self) -> Option<Vec<u8>> {
        let int = |k: &str| self.format.int(k).unwrap_or(0);
        let mut b = vec![0; 6];
        b.extend(1u16.to_be_bytes());
        if self.kind.video() {
            let (name, config) = match self.kind {
                Kind::Avc => (b"avc1", boxed(b"avcC", &avcc(&self.config)?)),
                _ => (b"hvc1", boxed(b"hvcC", &hvcc(&self.config)?)),
            };
            b.extend([0; 16]);
            b.extend((int(mf::WIDTH) as u16).to_be_bytes());
            b.extend((int(mf::HEIGHT) as u16).to_be_bytes());
            // 72 dpi, one frame per sample, no compressor name, 24 bits.
            b.extend(be(&[0x48_0000, 0x48_0000, 0]));
            b.extend(1u16.to_be_bytes());
            b.extend([0; 32]);
            b.extend([0, 24, 0xff, 0xff]);
            b.extend(config);
            b.extend(self.colours());
            return Some(boxed(name, &b));
        }
        let rate = self.scale;
        b.extend([0; 8]);
        b.extend((int(mf::CHANNEL_COUNT) as u16).to_be_bytes());
        b.extend(16u16.to_be_bytes());
        b.extend([0; 4]);
        // 16.16; a higher rate is in the decoder's own data.
        b.extend((u32::from(u16::try_from(rate).unwrap_or(0)) << 16).to_be_bytes());
        Some(match self.kind {
            Kind::Aac => {
                if self.config.is_empty() || self.config.len() > 64 {
                    return None;
                }
                let bits = int(mf::BIT_RATE).max(0) as u32;
                let mut decoder = vec![0x40, 0x15, 0, 0, 0];
                decoder.extend(be(&[bits, bits]));
                decoder.extend(descriptor(5, &self.config));
                let mut es = vec![0, 0, 0];
                es.extend(descriptor(4, &decoder));
                es.extend(descriptor(6, &[2]));
                b.extend(full(b"esds", 0, 0, &descriptor(3, &es)));
                boxed(b"mp4a", &b)
            }
            kind => {
                // Any of the frame types, one frame per sample.
                let mut d = b"andr".to_vec();
                d.extend([0, 0x83, 0xff, 0, 1]);
                b.extend(boxed(b"damr", &d));
                boxed(
                    if kind == Kind::AmrNb {
                        b"samr"
                    } else {
                        b"sawb"
                    },
                    &b,
                )
            }
        })
    }

    /// The `colr` box of MediaFormat's colour keys.
    fn colours(&self) -> Vec<u8> {
        let Some(standard) = self.format.int(mf::COLOR_STANDARD) else {
            return Vec::new();
        };
        let (primaries, matrix): (u16, u16) = match standard {
            mf::COLOR_STANDARD_BT709 => (1, 1),
            2 => (5, 6), // BT.601, 625 lines
            mf::COLOR_STANDARD_BT601_NTSC => (6, 6),
            mf::COLOR_STANDARD_BT2020 => (9, 9),
            _ => return Vec::new(),
        };
        let transfer: u16 = match self.format.int(mf::COLOR_TRANSFER) {
            Some(1) => 8,  // linear
            Some(6) => 16, // ST 2084
            Some(7) => 18, // HLG
            _ => 1,
        };
        let full_range = self.format.int(mf::COLOR_RANGE) == Some(mf::COLOR_RANGE_FULL);
        let mut b = b"nclx".to_vec();
        for v in [primaries, transfer, matrix] {
            b.extend(v.to_be_bytes());
        }
        b.push(if full_range { 0x80 } else { 0 });
        boxed(b"colr", &b)
    }
}

/// `units` with a 16-bit length before each.
fn listed<'a>(units: impl Iterator<Item = &'a [u8]>) -> Option<Vec<u8>> {
    let mut b = Vec::new();
    for u in units {
        b.extend(u16::try_from(u.len()).ok()?.to_be_bytes());
        b.extend(u);
    }
    Some(b)
}

/// AVCDecoderConfigurationRecord of Annex B parameter sets.
fn avcc(config: &[u8]) -> Option<Vec<u8>> {
    let sets = mtype::parameter_sets(config, false);
    let of = |kind: u8| -> Vec<&[u8]> {
        sets.iter()
            .filter(|s| s.first().is_some_and(|b| b & 0x1f == kind))
            .map(|s| &s[..])
            .collect()
    };
    let (sps, pps) = (of(7), of(8));
    let profile = sps.first()?.get(1..4)?;
    if pps.is_empty() || sps.len() > 31 || pps.len() > 255 {
        return None;
    }
    let mut b = vec![1];
    b.extend(profile);
    b.extend([0xff, 0xe0 | sps.len() as u8]);
    b.extend(listed(sps.iter().copied())?);
    b.push(pps.len() as u8);
    b.extend(listed(pps.iter().copied())?);
    // The high profiles say their picture format: 4:2:0, 8 bits, the only
    // one Android's encoders and most files have.
    if matches!(profile[0], 100 | 110 | 122 | 144) {
        b.extend([0xfd, 0xf8, 0xf8, 0]);
    }
    Some(b)
}

/// Reads an SPS's bits, without its emulation prevention bytes.
struct Bits {
    b: Vec<u8>,
    at: usize,
}

impl Bits {
    fn new(nal: &[u8]) -> Bits {
        let mut b: Vec<u8> = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &x in nal {
            if zeros >= 2 && x == 3 {
                zeros = 0;
                continue;
            }
            zeros = if x == 0 { zeros + 1 } else { 0 };
            b.push(x);
        }
        Bits { b, at: 0 }
    }

    fn bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            let byte = *self.b.get(self.at / 8)?;
            v = v << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(v)
    }

    /// An Exp-Golomb number.
    fn ue(&mut self) -> Option<u32> {
        let mut n = 0;
        while self.bits(1)? == 0 {
            n += 1;
            if n > 31 {
                return None;
            }
        }
        Some((1u32 << n) - 1 + self.bits(n)?)
    }
}

/// HEVCDecoderConfigurationRecord of Annex B parameter sets.
fn hvcc(config: &[u8]) -> Option<Vec<u8>> {
    let sets = mtype::parameter_sets(config, true);
    let of = |kind: u8| -> Vec<&[u8]> {
        sets.iter()
            .filter(|s| s.first().is_some_and(|b| b >> 1 & 0x3f == kind))
            .map(|s| &s[..])
            .collect()
    };
    let (vps, sps, pps) = (of(32), of(33), of(34));
    if vps.is_empty() || sps.is_empty() || pps.is_empty() {
        return None;
    }
    let mut r = Bits::new(sps[0]);
    r.bits(16 + 4)?; // the unit's header, the VPS's id
    let layers = r.bits(3)?;
    let nested = r.bits(1)?;
    let general = r.b.get(3..15)?.to_vec();
    r.at += 12 * 8;
    // The sub-layers' own profiles and levels.
    let mut present = Vec::new();
    for _ in 0..layers {
        present.push((r.bits(1)?, r.bits(1)?));
    }
    if layers > 0 {
        r.bits(2 * (8 - layers as usize))?;
    }
    for (profile, level) in present {
        r.at += 88 * profile as usize + 8 * level as usize;
    }
    r.ue()?; // the SPS's id
    let chroma = r.ue()?;
    if chroma == 3 {
        r.bits(1)?;
    }
    r.ue()?; // width
    r.ue()?; // height
    if r.bits(1)? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let (luma, colour) = (r.ue()?, r.ue()?);
    if chroma > 3 || luma > 7 || colour > 7 {
        return None;
    }
    let mut b = vec![1];
    b.extend(general);
    b.extend([
        0xf0,
        0,
        0xfc,
        0xfc | chroma as u8,
        0xf8 | luma as u8,
        0xf8 | colour as u8,
        0,
        0,
        // Four-byte lengths.
        ((layers as u8 + 1) << 3) | (nested as u8) << 2 | 3,
        3,
    ]);
    for (kind, units) in [(32u8, vps), (33, sps), (34, pps)] {
        b.push(0x80 | kind);
        b.extend((units.len() as u16).to_be_bytes());
        b.extend(listed(units.into_iter())?);
    }
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &[u8] = &[0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1e, 9];
    const PPS: &[u8] = &[0, 0, 0, 1, 0x68, 7];

    fn avc() -> Format {
        let mut f = Format::new();
        f.set_str(mf::MIME, "video/avc");
        f.set_int(mf::WIDTH, 64);
        f.set_int(mf::HEIGHT, 48);
        f.set_bytes("csd-0", SPS.to_vec());
        f.set_bytes("csd-1", PPS.to_vec());
        f
    }

    fn track(kind: Kind, scale: u32, times: &[i64]) -> Track {
        Track {
            kind,
            format: Format::new(),
            config: Vec::new(),
            scale,
            samples: times
                .iter()
                .map(|&time_us| Sample {
                    size: 1,
                    time_us,
                    key: true,
                })
                .collect(),
            chunks: Vec::new(),
            end_us: None,
            pending: Vec::new(),
            flushed: 0,
        }
    }

    /// The file the writes make.
    fn file(m: &mut Muxer) -> Vec<u8> {
        let mut f = Vec::new();
        for w in m.take() {
            let end = w.offset as usize + w.data.len();
            if f.len() < end {
                f.resize(end, 0);
            }
            f[w.offset as usize..end].copy_from_slice(&w.data);
        }
        f
    }

    #[test]
    fn times_in_order_have_no_offsets() {
        let t = track(Kind::Avc, 90_000, &[5_000_000, 5_040_000, 5_100_000]).times();
        assert_eq!(t.deltas, [3600, 5400, 5400]);
        assert_eq!((t.offsets, t.first), (vec![0, 0, 0], 0));
        // One picture lasts a frame; the app's end mark is exact.
        let mut one = track(Kind::Avc, 90_000, &[7]);
        assert_eq!(one.times().deltas, [3000]);
        one.end_us = Some(1_000_007);
        assert_eq!(one.times().deltas, [90_000]);
    }

    #[test]
    fn b_frames_are_shown_at_their_times() {
        // I P B B P B B, 40 ms apart when shown.
        let shown = [0i64, 3, 1, 2, 6, 4, 5].map(|n| n * 40_000);
        let t = track(Kind::Avc, 90_000, &shown).times();
        assert_eq!(t.deltas, [3600; 7]);
        let mut decoded = 0;
        for (i, us) in shown.iter().enumerate() {
            let at = decoded + t.offsets[i] - t.first;
            assert_eq!(i64::from(at), us * 9 / 100, "sample {i}");
            decoded += t.deltas[i];
        }
    }

    #[test]
    fn sound_frames_have_their_exact_length() {
        // 10 minutes of AAC with times cut to microseconds.
        let times: Vec<i64> = (0..25_839).map(|n| n * 1024 * 1_000_000 / 44_100).collect();
        let t = track(Kind::Aac, 44_100, &times).times();
        assert!(t.deltas.iter().all(|d| *d == 1024));
        // A pause of a second stays one.
        let t = track(Kind::Aac, 48_000, &[0, 21_333, 1_021_333]).times();
        assert_eq!(t.deltas, [1024, 48_000, 48_000]);
    }

    #[test]
    fn a_file_has_its_samples_and_only_at_stop_is_a_movie() {
        let mut m = Muxer::new(OUTPUT_MPEG_4).unwrap();
        assert_eq!(m.start(), Err(errno::EINVAL), "no track");
        assert_eq!(m.add_track(avc()), Ok(0));
        assert_eq!(m.write(0, &[1], 0, 0), Err(errno::EINVAL), "not started");
        assert_eq!(m.set_rotation(45), Err(errno::EINVAL));
        m.set_rotation(90).unwrap();
        m.set_location(317_683, -352_137).unwrap();
        m.start().unwrap();
        assert_eq!(m.add_track(avc()), Err(errno::EINVAL));
        // Two units in one sample; the config buffer is no sample.
        m.write(0, &[SPS, PPS].concat(), 0, FLAG_CODEC_CONFIG)
            .unwrap();
        let sample = [SPS, PPS, &[0, 0, 0, 1, 0x65, 1, 0, 0, 1, 0x65, 2]].concat();
        m.write(0, &sample, 0, 1).unwrap();
        m.write(0, &[0, 0, 0, 1, 0x41, 3], 40_000, 0).unwrap();
        m.write(0, &[], 80_000, FLAG_END_OF_STREAM).unwrap();
        assert_eq!(m.write(1, &[1], 0, 0), Err(errno::EINVAL));
        m.stop().unwrap();
        assert_eq!(m.stop(), Err(errno::EINVAL));
        let f = file(&mut m);
        let mut at = 0;
        let mut names = Vec::new();
        while at < f.len() {
            let size = u32::from_be_bytes(f[at..at + 4].try_into().unwrap()) as u64;
            let long = u64::from_be_bytes(f[at + 8..at + 16].try_into().unwrap());
            names.push(f[at + 4..at + 8].to_vec());
            at += if size == 1 { long } else { size } as usize;
        }
        assert_eq!(at, f.len());
        assert_eq!(names, [b"ftyp", b"mdat", b"moov"]);
        let has = |b: &[u8]| f.windows(b.len()).any(|w| w == b);
        assert!(has(&[
            0, 0, 0, 2, 0x65, 1, 0, 0, 0, 2, 0x65, 2, 0, 0, 0, 2, 0x41, 3
        ]));
        assert!(has(b"+31.7683-035.2137/"));
        assert!(has(&[1, 0x42, 0xc0, 0x1e, 0xff, 0xe1, 0, 5]));
    }

    #[test]
    fn what_cannot_be_written_is_refused() {
        assert_eq!(Muxer::new(1).err(), Some(errno::EOPNOTSUPP), "WebM");
        let mut m = Muxer::new(OUTPUT_3GPP).unwrap();
        let mut f = avc();
        f.set_str(mf::MIME, "video/x-vnd.on2.vp9");
        assert_eq!(m.add_track(f), Err(errno::EOPNOTSUPP));
        let mut f = avc();
        f.set_int(mf::WIDTH, 0);
        assert_eq!(m.add_track(f), Err(errno::EINVAL));
        // A second track that never gets a sample: stop says so, and the
        // first is in the file.
        m.add_track(avc()).unwrap();
        m.add_track(avc()).unwrap();
        m.start().unwrap();
        m.write(0, &[0, 0, 0, 1, 0x65, 1], 0, 1).unwrap();
        assert_eq!(m.stop(), Err(errno::EIO));
        let f = file(&mut m);
        let traks = f.windows(4).filter(|w| w == b"trak").count();
        assert_eq!(traks, 1);
        // Nothing at all.
        let mut m = Muxer::new(OUTPUT_MPEG_4).unwrap();
        m.add_track(avc()).unwrap();
        m.start().unwrap();
        assert_eq!(m.stop(), Err(errno::EIO));
    }

    #[test]
    fn exp_golomb_and_emulation_bytes() {
        let mut b = Bits::new(&[0, 0, 3, 1, 0b1010_0011, 0]);
        assert_eq!(b.b, [0, 0, 1, 0b1010_0011, 0]);
        assert_eq!(b.bits(24), Some(1));
        assert_eq!([b.ue(), b.ue(), b.ue()], [Some(0), Some(1), Some(5)]);
        assert_eq!(b.bits(9), None);
    }
}
