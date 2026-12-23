//! The file a [`crate::recorder`] writes, built while it records (ADR
//! 0235). Media Foundation encodes into an elementary stream (ADTS AAC or
//! raw AMR-NB, both only ever appended to); this module turns it into
//! writes at offsets of the app's file, so that:
//!
//! - host memory holds about a second of the recording, whatever its length;
//! - the file is playable up to its last second when the process ends
//!   without `stop`.
//!
//! ADTS and raw AMR files are the elementary stream itself. An MPEG-4 or
//! 3GPP file is fragmented while it grows: `ftyp`, a 16-byte `free` box, a
//! `moov` without samples and a `moof` + `mdat` pair per second. At the end
//! a `moov` with every sample is appended, and then the `free` box becomes
//! the header of one `mdat` that covers all between it and that `moov`: an
//! ordinary MPEG-4 file. Until that last write the file is a complete
//! fragmented one.
//!
//! No I/O and no Windows calls here.

use crate::errno;
use crate::recorder::{Codec, Container, Params};

/// Bytes for the app's file, at an offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileWrite {
    pub offset: u64,
    pub data: Vec<u8>,
}

/// Room of the first `moov` in the size estimate, and of the last one
/// besides its table of sample sizes and chunk offsets.
const MOOV_BYTES: u64 = 700;

/// The first bytes of a raw AMR-NB file.
pub const AMR_MAGIC: &[u8] = b"#!AMR\n";

/// Bytes of an AMR-NB frame with its header, by frame type.
const AMR_FRAME: [usize; 16] = [13, 14, 16, 18, 20, 21, 27, 32, 6, 0, 0, 0, 0, 0, 0, 1];

struct Fragment {
    /// Where its samples start in the file.
    data_offset: u64,
    samples: u32,
}

/// Builds one file from the elementary stream.
pub struct FileBuilder {
    container: Container,
    codec: Codec,
    params: Params,
    /// The file's length so far.
    len: u64,
    split: Splitter,
    /// The frames of the fragment being filled.
    fragment: Vec<u8>,
    in_fragment: u32,
    /// Where the `free` box is that becomes the `mdat` header.
    free_at: u64,
    /// The size of every frame.
    sizes: Vec<u32>,
    fragments: Vec<Fragment>,
    out: Vec<FileWrite>,
}

impl FileBuilder {
    pub fn new(container: Container, codec: Codec, params: Params) -> FileBuilder {
        FileBuilder {
            container,
            codec,
            params,
            len: 0,
            split: Splitter::new(codec),
            fragment: vec![],
            in_fragment: 0,
            free_at: 0,
            sizes: vec![],
            fragments: vec![],
            out: vec![],
        }
    }

    fn plain(&self) -> bool {
        matches!(self.container, Container::Adts | Container::Amr)
    }

    fn samples_per_frame(&self) -> u32 {
        match self.codec {
            Codec::Aac => 1024,
            Codec::AmrNb => 160,
        }
    }

    /// Adds bytes of the elementary stream. `EIO` when it is not one.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), i32> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.plain() {
            self.append(bytes.to_vec());
            return Ok(());
        }
        for f in self.split.push(bytes)? {
            self.fragment.extend_from_slice(&f);
            self.sizes.push(f.len() as u32);
            self.in_fragment += 1;
            if u64::from(self.in_fragment) * u64::from(self.samples_per_frame())
                >= u64::from(self.params.rate)
            {
                self.flush();
            }
        }
        Ok(())
    }

    /// Ends the fragment being filled: all whole frames so far go to the
    /// file.
    pub fn flush(&mut self) {
        if self.in_fragment == 0 {
            return;
        }
        if self.len == 0 {
            let mut head = self.ftyp();
            self.free_at = head.len() as u64;
            head.extend(boxed(b"free", &[0; 8]));
            head.extend(self.moov(false));
            self.append(head);
        }
        let n = self.in_fragment;
        let first = self.sizes.len() - n as usize;
        let data = std::mem::take(&mut self.fragment);
        let mut b = self.moof(first, 0);
        let moof_len = b.len() as u32;
        // The samples start after this box and the header of `mdat`.
        b = self.moof(first, moof_len + 8);
        self.fragments.push(Fragment {
            data_offset: self.len + u64::from(moof_len) + 8,
            samples: n,
        });
        b.extend(boxed(b"mdat", &data));
        self.in_fragment = 0;
        self.append(b);
    }

    /// Ends the file.
    pub fn finish(&mut self) {
        if self.plain() {
            return;
        }
        self.flush();
        if self.len == 0 {
            return;
        }
        let end = self.len;
        let moov = self.moov(true);
        self.append(moov);
        // Last, so that the file is a whole one before and after it.
        let size = end - self.free_at;
        let mut h = Vec::with_capacity(16);
        match u32::try_from(size) {
            Ok(s) => {
                h.extend(s.to_be_bytes());
                h.extend(b"mdat");
            }
            Err(_) => {
                h.extend(1u32.to_be_bytes());
                h.extend(b"mdat");
                h.extend(size.to_be_bytes());
            }
        }
        self.out.push(FileWrite {
            offset: self.free_at,
            data: h,
        });
    }

    /// The writes since the last call, to be done in this order.
    pub fn take(&mut self) -> Vec<FileWrite> {
        std::mem::take(&mut self.out)
    }

    /// The length of the file when it ended now.
    pub fn size_if_ended(&self) -> u64 {
        if self.plain() {
            return self.len;
        }
        let start = if self.len == 0 { MOOV_BYTES } else { 0 };
        self.len
            + start
            + self.fragment.len() as u64
            + 4 * u64::from(self.in_fragment)
            + MOOV_BYTES
            + 4 * self.sizes.len() as u64
            + 20 * (self.fragments.len() as u64 + 1)
    }

    /// What an MPEG-4 file grows by when the encoder has given everything
    /// of the `frames` it got so far, from the average size of its frames: a
    /// busy PC's encoder can be far behind the sound.
    pub fn bytes_to_come(&self, frames: u64) -> u64 {
        let have = self.sizes.len() as u64;
        if have == 0 {
            return 0;
        }
        let all: u64 = self.sizes.iter().map(|s| u64::from(*s)).sum();
        let due = frames.div_ceil(u64::from(self.samples_per_frame()));
        // Each has its size in the fragment and in the index.
        due.saturating_sub(have) * (all / have + 8)
    }

    /// The file's length so far.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn append(&mut self, data: Vec<u8>) {
        let offset = self.len;
        self.len += data.len() as u64;
        self.out.push(FileWrite { offset, data });
    }

    fn ftyp(&self) -> Vec<u8> {
        let mut b = vec![];
        b.extend(match self.container {
            Container::ThreeGpp => b"3gp4",
            _ => b"mp42",
        });
        b.extend(0u32.to_be_bytes());
        b.extend(b"isom");
        b.extend(match self.container {
            Container::ThreeGpp => b"3gp4",
            _ => b"mp42",
        });
        // Fragments whose offsets count from their `moof`.
        b.extend(b"iso5");
        boxed(b"ftyp", &b)
    }

    fn moof(&self, first: usize, data_offset: u32) -> Vec<u8> {
        let mfhd = full(b"mfhd", 0, 0, &be(&[self.fragments.len() as u32 + 1]));
        // default-base-is-moof
        let tfhd = full(b"tfhd", 0, 0x02_0000, &be(&[1]));
        let time = first as u64 * u64::from(self.samples_per_frame());
        let tfdt = full(b"tfdt", 1, 0, &time.to_be_bytes());
        // data-offset and sample-size present
        let mut run = be(&[(self.sizes.len() - first) as u32, data_offset]);
        run.extend(be(&self.sizes[first..]));
        let trun = full(b"trun", 0, 0x201, &run);
        let traf = boxed(b"traf", &[tfhd, tfdt, trun].concat());
        boxed(b"moof", &[mfhd, traf].concat())
    }

    /// The `moov` with every sample, or (not `whole`) without any, for the
    /// fragments that follow it.
    fn moov(&self, whole: bool) -> Vec<u8> {
        const MATRIX: [u32; 9] = [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000];
        let rate = self.params.rate;
        let duration = if whole {
            self.sizes.len() as u64 * u64::from(self.samples_per_frame())
        } else {
            0
        };
        // Creation and modification time (not set), then `mid`, then the
        // duration, in the box's 32-bit or 64-bit form.
        let timed = |kind: &[u8; 4], flags: u32, mid: &[u32], rest: &[u8]| {
            let mut b = vec![];
            let version = match u32::try_from(duration) {
                Ok(d) => {
                    b.extend(be(&[0, 0]));
                    b.extend(be(mid));
                    b.extend(d.to_be_bytes());
                    0
                }
                Err(_) => {
                    b.extend([0; 16]);
                    b.extend(be(mid));
                    b.extend(duration.to_be_bytes());
                    1
                }
            };
            b.extend(rest);
            full(kind, version, flags, &b)
        };
        let mut rest = be(&[0x1_0000, 0x0100_0000, 0, 0]);
        rest.extend(be(&MATRIX));
        rest.extend([0; 24]);
        rest.extend(2u32.to_be_bytes());
        let mvhd = timed(b"mvhd", 0, &[rate], &rest);

        let mut rest = be(&[0, 0, 0, 0x0100_0000]);
        rest.extend(be(&MATRIX));
        rest.extend([0; 8]);
        // Enabled, in the movie, in the preview.
        let tkhd = timed(b"tkhd", 7, &[1, 0], &rest);

        // Language "und".
        let mdhd = timed(b"mdhd", 0, &[rate], &be(&[0x55c4_0000]));
        let mut h = be(&[0]);
        h.extend(b"soun");
        h.extend([0; 12]);
        h.extend(b"SoundHandler\0");
        let hdlr = full(b"hdlr", 0, 0, &h);
        let smhd = full(b"smhd", 0, 0, &[0; 4]);
        let mut d = be(&[1]);
        d.extend(full(b"url ", 0, 1, &[]));
        let dinf = boxed(b"dinf", &full(b"dref", 0, 0, &d));
        let minf = boxed(b"minf", &[smhd, dinf, self.stbl(whole)].concat());
        let mdia = boxed(b"mdia", &[mdhd, hdlr, minf].concat());
        let trak = boxed(b"trak", &[tkhd, mdia].concat());
        let mut b = [mvhd, trak].concat();
        if !whole {
            let trex = full(
                b"trex",
                0,
                0,
                &be(&[1, 1, self.samples_per_frame(), 0, 0x0200_0000]),
            );
            b.extend(boxed(b"mvex", &trex));
        }
        boxed(b"moov", &b)
    }

    fn stbl(&self, whole: bool) -> Vec<u8> {
        let mut d = be(&[1]);
        d.extend(self.sample_entry());
        let stsd = full(b"stsd", 0, 0, &d);
        if !whole {
            return boxed(
                b"stbl",
                &[
                    stsd,
                    full(b"stts", 0, 0, &be(&[0])),
                    full(b"stsc", 0, 0, &be(&[0])),
                    full(b"stsz", 0, 0, &be(&[0, 0])),
                    full(b"stco", 0, 0, &be(&[0])),
                ]
                .concat(),
            );
        }
        let n = self.sizes.len() as u32;
        let stts = full(b"stts", 0, 0, &be(&[1, n, self.samples_per_frame()]));
        // One chunk per fragment; an entry where the count changes.
        let mut entries = vec![];
        let mut last = 0;
        for (i, f) in self.fragments.iter().enumerate() {
            if f.samples != last {
                entries.extend([i as u32 + 1, f.samples, 1]);
                last = f.samples;
            }
        }
        let mut c = be(&[(entries.len() / 3) as u32]);
        c.extend(be(&entries));
        let stsc = full(b"stsc", 0, 0, &c);
        let mut s = be(&[0, n]);
        s.extend(be(&self.sizes));
        let stsz = full(b"stsz", 0, 0, &s);
        let mut o = be(&[self.fragments.len() as u32]);
        let small = self
            .fragments
            .last()
            .is_none_or(|f| u32::try_from(f.data_offset).is_ok());
        for f in &self.fragments {
            if small {
                o.extend((f.data_offset as u32).to_be_bytes());
            } else {
                o.extend(f.data_offset.to_be_bytes());
            }
        }
        let offsets = full(if small { b"stco" } else { b"co64" }, 0, 0, &o);
        boxed(b"stbl", &[stsd, stts, stsc, stsz, offsets].concat())
    }

    fn sample_entry(&self) -> Vec<u8> {
        let p = self.params;
        let mut b = vec![0; 6];
        b.extend(1u16.to_be_bytes());
        b.extend([0; 8]);
        b.extend((p.channels as u16).to_be_bytes());
        b.extend(16u16.to_be_bytes());
        b.extend([0; 4]);
        b.extend((p.rate << 16).to_be_bytes());
        match self.codec {
            Codec::Aac => {
                let mut decoder = vec![0x40, 0x15, 0, 0, 0];
                decoder.extend(be(&[p.bit_rate, p.bit_rate]));
                decoder.extend(descriptor(5, &aac_config(p)));
                let mut es = vec![0, 0, 0];
                es.extend(descriptor(4, &decoder));
                es.extend(descriptor(6, &[2]));
                b.extend(full(b"esds", 0, 0, &descriptor(3, &es)));
                boxed(b"mp4a", &b)
            }
            Codec::AmrNb => {
                // Any of the frame types, one frame per sample.
                let mut d = b"andr".to_vec();
                d.extend([0, 0x81, 0xff, 0, 1]);
                b.extend(boxed(b"damr", &d));
                boxed(b"samr", &b)
            }
        }
    }
}

/// The frames of an elementary stream (ADTS AAC, raw AMR-NB), as an MPEG-4
/// file has them.
pub struct Splitter {
    codec: Codec,
    /// Bytes not yet a whole frame.
    partial: Vec<u8>,
    amr_magic_seen: bool,
}

impl Splitter {
    pub fn new(codec: Codec) -> Splitter {
        Splitter {
            codec,
            partial: vec![],
            amr_magic_seen: false,
        }
    }

    /// The frames that are whole with these bytes. `EIO` when they are no
    /// such stream.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, i32> {
        self.partial.extend_from_slice(bytes);
        let all = std::mem::take(&mut self.partial);
        let mut at = 0;
        if self.codec == Codec::AmrNb && !self.amr_magic_seen {
            if all.len() < AMR_MAGIC.len() {
                self.partial = all;
                return Ok(vec![]);
            }
            if !all.starts_with(AMR_MAGIC) {
                return Err(errno::EIO);
            }
            self.amr_magic_seen = true;
            at = AMR_MAGIC.len();
        }
        let mut frames = vec![];
        while let Some((header, whole)) = next_frame(self.codec, &all[at..])? {
            frames.push(all[at + header..at + whole].to_vec());
            at += whole;
        }
        self.partial = all[at..].to_vec();
        Ok(frames)
    }
}

/// AudioSpecificConfig: AAC-LC, the rate's index, channels.
pub fn aac_config(p: Params) -> [u8; 2] {
    let index: u16 = if p.rate == 44_100 { 4 } else { 3 };
    ((2u16 << 11) | (index << 7) | ((p.channels as u16) << 3)).to_be_bytes()
}

/// The next frame at the start of `b`: the bytes left out of an MPEG-4
/// file and the frame's whole length. None when it is not all there.
fn next_frame(codec: Codec, b: &[u8]) -> Result<Option<(usize, usize)>, i32> {
    let (header, whole) = match codec {
        Codec::Aac => {
            if b.len() < 7 {
                return Ok(None);
            }
            // The sync word, layer 0, one block of AAC per frame.
            if b[0] != 0xff || b[1] & 0xf6 != 0xf0 || b[6] & 3 != 0 {
                return Err(errno::EIO);
            }
            let header = if b[1] & 1 == 1 { 7 } else { 9 };
            let whole =
                usize::from(b[3] & 3) << 11 | usize::from(b[4]) << 3 | usize::from(b[5] >> 5);
            (header, whole)
        }
        Codec::AmrNb => {
            let Some(&toc) = b.first() else {
                return Ok(None);
            };
            (0, AMR_FRAME[usize::from(toc >> 3 & 15)])
        }
    };
    if whole <= header {
        return Err(errno::EIO);
    }
    Ok((b.len() >= whole).then_some((header, whole)))
}

pub(crate) fn be(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

pub(crate) fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(body.len() + 8);
    b.extend((body.len() as u32 + 8).to_be_bytes());
    b.extend(kind);
    b.extend(body);
    b
}

pub(crate) fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = be(&[u32::from(version) << 24 | flags]);
    b.extend(body);
    boxed(kind, &b)
}

/// An MPEG-4 descriptor (all here are shorter than 128 bytes).
pub(crate) fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut b = vec![tag, body.len() as u8];
    b.extend(body);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    const AAC: Params = Params {
        rate: 48_000,
        channels: 2,
        bit_rate: 96_000,
    };
    const AMR: Params = Params {
        rate: 8_000,
        channels: 1,
        bit_rate: 12_200,
    };

    /// An ADTS frame of `n` bytes, all `v`.
    fn adts(n: usize, v: u8) -> Vec<u8> {
        let whole = n + 7;
        let mut b = vec![
            0xff,
            0xf1,
            0x4c,
            0x80 | (whole >> 11) as u8,
            (whole >> 3) as u8,
            ((whole & 7) << 5) as u8 | 0x1f,
            0xfc,
        ];
        b.extend(vec![v; n]);
        b
    }

    /// The size of a file whose encoder is behind is the size it has once
    /// the encoder is done.
    #[test]
    fn a_file_counts_the_sound_not_encoded_yet() {
        let mut f = FileBuilder::new(Container::Mpeg4, Codec::Aac, AAC);
        assert_eq!(f.bytes_to_come(48_000), 0, "no frame to judge by");
        for _ in 0..10 {
            f.push(&adts(200, 1)).unwrap();
        }
        assert_eq!(f.bytes_to_come(10 * 1024), 0);
        assert_eq!(f.bytes_to_come(9 * 1024), 0);
        let expected = f.size_if_ended() + f.bytes_to_come(30 * 1024);
        for _ in 0..20 {
            f.push(&adts(200, 1)).unwrap();
        }
        assert_eq!(f.bytes_to_come(30 * 1024), 0);
        assert_eq!(f.size_if_ended(), expected);
    }

    fn apply(file: &mut Vec<u8>, writes: Vec<FileWrite>) {
        for w in writes {
            let at = w.offset as usize;
            assert!(at <= file.len(), "no hole");
            let end = at + w.data.len();
            if file.len() < end {
                file.resize(end, 0);
            }
            file[at..end].copy_from_slice(&w.data);
        }
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
    }

    /// The boxes of `b`: kind, where the body starts, where it ends.
    fn boxes(b: &[u8]) -> Vec<(String, usize, usize)> {
        let mut v = vec![];
        let mut at = 0;
        while at < b.len() {
            let size = u32_at(b, at) as usize;
            assert!(size >= 8 && at + size <= b.len(), "a box at {at} of {size}");
            let kind = String::from_utf8(b[at + 4..at + 8].to_vec()).unwrap();
            v.push((kind, at + 8, at + size));
            at += size;
        }
        v
    }

    fn kinds(b: &[u8]) -> Vec<String> {
        boxes(b).into_iter().map(|x| x.0).collect()
    }

    fn body<'a>(b: &'a [u8], path: &[&str]) -> &'a [u8] {
        path.iter().fold(b, |b, k| {
            let (_, s, e) = boxes(b).into_iter().find(|x| x.0 == *k).expect(k);
            &b[s..e]
        })
    }

    /// The samples the table of a finished file names.
    fn samples(file: &[u8]) -> Vec<Vec<u8>> {
        let stbl = body(file, &["moov", "trak", "mdia", "minf", "stbl"]);
        let (stsc, stsz, stco) = (
            body(stbl, &["stsc"]),
            body(stbl, &["stsz"]),
            body(stbl, &["stco"]),
        );
        let mut sizes = (0..u32_at(stsz, 8) as usize).map(|i| u32_at(stsz, 12 + 4 * i) as usize);
        let mut v = vec![];
        for chunk in 0..u32_at(stco, 4) as usize {
            let count = (0..u32_at(stsc, 4) as usize)
                .rfind(|i| u32_at(stsc, 8 + 12 * i) as usize <= chunk + 1)
                .map(|i| u32_at(stsc, 12 + 12 * i))
                .unwrap();
            let mut at = u32_at(stco, 8 + 4 * chunk) as usize;
            for _ in 0..count {
                let n = sizes.next().unwrap();
                v.push(file[at..at + n].to_vec());
                at += n;
            }
        }
        assert_eq!(sizes.next(), None, "every sample is in a chunk");
        v
    }

    /// The samples the fragments of a file not ended name.
    fn fragment_samples(file: &[u8]) -> Vec<Vec<u8>> {
        let mut v = vec![];
        for (kind, s, e) in boxes(file) {
            if kind != "moof" {
                continue;
            }
            let trun = body(&file[s..e], &["traf", "trun"]);
            let mut at = s - 8 + u32_at(trun, 8) as usize;
            for i in 0..u32_at(trun, 4) as usize {
                let n = u32_at(trun, 12 + 4 * i) as usize;
                v.push(file[at..at + n].to_vec());
                at += n;
            }
        }
        v
    }

    /// `n` frames of different sizes, given in pieces that cut frames.
    fn aac_file(n: usize) -> (FileBuilder, Vec<Vec<u8>>, Vec<u8>) {
        let mut f = FileBuilder::new(Container::Mpeg4, Codec::Aac, AAC);
        let frames: Vec<Vec<u8>> = (0..n).map(|i| vec![i as u8; 10 + i % 300]).collect();
        let stream: Vec<u8> = frames.iter().flat_map(|x| adts(x.len(), x[0])).collect();
        let mut file = vec![];
        for piece in stream.chunks(101) {
            f.push(piece).unwrap();
            apply(&mut file, f.take());
        }
        (f, frames, file)
    }

    #[test]
    fn a_finished_file_is_an_ordinary_one_with_every_sample() {
        // None, one, less than a second, several seconds and a part.
        for n in [0, 1, 20, 47, 48, 200] {
            let (mut f, frames, mut file) = aac_file(n);
            let estimate = f.size_if_ended();
            f.finish();
            apply(&mut file, f.take());
            assert_eq!(f.len(), file.len() as u64);
            if n == 0 {
                assert!(file.is_empty());
                continue;
            }
            assert_eq!(kinds(&file), ["ftyp", "mdat", "moov"], "{n} frames");
            assert_eq!(samples(&file), frames, "{n} frames");
            let mdhd = body(&file, &["moov", "trak", "mdia", "mdhd"]);
            assert_eq!(u32_at(mdhd, 12), 48_000);
            assert_eq!(u32_at(mdhd, 16), n as u32 * 1024);
            assert!(estimate >= file.len() as u64, "{estimate} {}", file.len());
            assert!(estimate < file.len() as u64 + 1500);
        }
    }

    #[test]
    fn a_file_not_ended_has_all_but_the_last_second() {
        let (f, frames, file) = aac_file(200);
        // 47 frames are the first second and a little.
        assert_eq!(fragment_samples(&file), frames[..188]);
        assert_eq!(
            kinds(&file)[..5],
            ["ftyp", "free", "moov", "moof", "mdat"].map(String::from)
        );
        assert!(kinds(body(&file, &["moov"])).contains(&"mvex".to_string()));
        assert_eq!(f.len(), file.len() as u64);
        // Also with the last moov written, but not the header.
        let (mut f, frames, mut file) = aac_file(200);
        f.finish();
        let mut w = f.take();
        w.pop();
        apply(&mut file, w);
        assert_eq!(fragment_samples(&file), frames);
    }

    #[test]
    fn a_flush_in_the_middle_loses_nothing() {
        let mut f = FileBuilder::new(Container::Mpeg4, Codec::Aac, AAC);
        let mut file = vec![];
        for i in 0..10u8 {
            f.push(&adts(50, i)).unwrap();
            if i % 4 == 0 {
                f.flush();
                f.flush();
            }
        }
        f.finish();
        apply(&mut file, f.take());
        let want: Vec<Vec<u8>> = (0..10u8).map(|i| vec![i; 50]).collect();
        assert_eq!(samples(&file), want);
    }

    #[test]
    fn amr_keeps_its_frame_headers_and_loses_the_magic() {
        let mut f = FileBuilder::new(Container::ThreeGpp, Codec::AmrNb, AMR);
        let speech: Vec<u8> = [vec![0x3c], vec![7; 31]].concat();
        let silence: Vec<u8> = [vec![0x44], vec![9; 5]].concat();
        let stream = [AMR_MAGIC, &speech, &silence, &speech].concat();
        for b in stream.chunks(5) {
            f.push(b).unwrap();
        }
        f.finish();
        let mut file = vec![];
        apply(&mut file, f.take());
        assert_eq!(&file[8..12], b"3gp4");
        assert_eq!(samples(&file), [speech.clone(), silence, speech]);
    }

    #[test]
    fn plain_streams_are_only_appended_to() {
        for (c, codec, p) in [
            (Container::Adts, Codec::Aac, AAC),
            (Container::Amr, Codec::AmrNb, AMR),
        ] {
            let mut f = FileBuilder::new(c, codec, p);
            f.push(b"abc").unwrap();
            f.push(b"de").unwrap();
            f.finish();
            let w = f.take();
            assert_eq!(w.iter().map(|w| w.offset).collect::<Vec<_>>(), [0, 3]);
            assert_eq!(f.size_if_ended(), 5);
        }
    }

    #[test]
    fn what_is_no_elementary_stream_is_refused() {
        let mut f = FileBuilder::new(Container::Mpeg4, Codec::Aac, AAC);
        assert_eq!(f.push(b"not an ADTS stream"), Err(errno::EIO));
        let mut f = FileBuilder::new(Container::ThreeGpp, Codec::AmrNb, AMR);
        assert_eq!(f.push(b"#!NOT AMR"), Err(errno::EIO));
    }
}
