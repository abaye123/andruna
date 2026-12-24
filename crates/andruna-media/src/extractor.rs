//! MediaExtractor on Media Foundation: a container's tracks and their
//! compressed samples, read from the app's source through a [`Pump`]
//! (nothing is read before it is needed, nothing is kept beyond a
//! read-ahead block).
//!
//! - Media Foundation's source reader (MP4, 3GP, MP3, ADTS, FLAC, WAV,
//!   and what else the PC's byte stream handlers take) in its native
//!   (compressed) types; formats as [`crate::mtype::native_format`] gives
//!   them.
//! - Ogg (Vorbis, Opus) in the process with the `ogg` crate, which Media
//!   Foundation cannot open in Andruna's processes (ADR 0126): Android's
//!   codec-specific data (Vorbis: identification and setup headers; Opus:
//!   the `OpusHead`, the codec delay and the seek preroll).
//!
//! Samples come in decode order, interleaved across the selected tracks by
//! time, as Android's extractor gives them. Seeking goes to the sync
//! sample at or before the time asked for.
//!
//! MediaMetadataRetriever uses an extractor of its own for what the file
//! says of itself and for pictures ([`crate::retriever`]).

use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{E_NOTIMPL, S_FALSE, S_OK};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STREAM_SEEK,
    STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, implement};

use crate::errno;
use crate::filemeta;
use crate::mformat::{self as mf, Format};
use crate::mtype;
use crate::pump::{Event, Pump, Reader, Source};
use crate::retriever::{self, Picture, Which};
use crate::worker::Worker;

/// MediaExtractor.SAMPLE_FLAG_SYNC.
pub const SAMPLE_FLAG_SYNC: i32 = 1;

/// A compressed sample.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub track: i32,
    pub time_us: i64,
    pub flags: i32,
    pub data: Vec<u8>,
}

/// What a container reader does.
pub(crate) trait Demux {
    fn formats(&self) -> Vec<Format>;
    fn duration_us(&self) -> Option<i64>;
    fn select(&mut self, track: usize, on: bool) -> Result<(), i32>;
    fn seek(&mut self, time_us: i64) -> Result<(), i32>;
    /// The next sample of the selected tracks; `None` at the end.
    fn next(&mut self) -> Result<Option<Sample>, i32>;
}

/// Extractor operations (`andruna_extractor_call`).
pub const OP_OPEN: u32 = 0;
pub const OP_SELECT: u32 = 1;
pub const OP_UNSELECT: u32 = 2;
pub const OP_SEEK: u32 = 3;
pub const OP_ADVANCE: u32 = 4;
pub const OP_PEEK: u32 = 5;
/// Reads what the file says of itself ([`Extractor::metadata`]).
pub const OP_METADATA: u32 = 6;
/// Plus an `OPTION_*`: decodes the picture at a time.
pub const OP_PICTURE: u32 = 8;
/// Decodes the nth picture.
pub const OP_NTH_PICTURE: u32 = 12;

/// What guest code reads without an operation.
#[derive(Default)]
struct View {
    formats: Vec<Vec<u8>>,
    file: Vec<u8>,
    metadata: Vec<u8>,
    picture: Picture,
    sample: Option<Sample>,
    at_end: bool,
}

struct WorkerState {
    src: Arc<Source>,
    demux: Option<Box<dyn Demux>>,
    current: Option<Sample>,
    fetched: bool,
    metadata: Option<Format>,
    picture: Option<Picture>,
}

/// One MediaExtractor.
pub struct Extractor {
    pump: Arc<Pump>,
    worker: Worker<WorkerState>,
    view: Arc<Mutex<View>>,
}

impl Extractor {
    /// An extractor of a source of `len` bytes; nothing is read yet.
    pub fn new(len: u64) -> Result<Extractor, i32> {
        if len == 0 {
            return Err(errno::EINVAL);
        }
        let pump = Pump::new();
        let src = Source::new(pump.clone(), len);
        let worker = Worker::spawn("andruna-extractor", move || WorkerState {
            src,
            demux: None,
            current: None,
            fetched: false,
            metadata: None,
            picture: None,
        })?;
        Ok(Extractor {
            pump,
            worker,
            view: Arc::new(Mutex::new(View::default())),
        })
    }

    /// Starts an operation; the caller then serves [`Extractor::wait`].
    pub fn start(&self, op: u32, a: i64, b: i64) -> Event {
        let pump = self.pump.clone();
        let view = self.view.clone();
        let posted = self.worker.post(move |s| {
            let r = run(s, op, a, b);
            {
                let mut v = view.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(d) = &s.demux
                    && op == OP_OPEN
                {
                    v.formats = d.formats().iter().map(Format::encode).collect();
                    let mut file = Format::new();
                    if let Some(us) = d.duration_us() {
                        file.set_long(mf::DURATION, us);
                    }
                    v.file = file.encode();
                }
                if let Some(m) = s.metadata.take() {
                    v.metadata = m.encode();
                }
                if op >= OP_PICTURE {
                    v.picture = s.picture.take().unwrap_or_default();
                }
                v.sample = if s.fetched { s.current.clone() } else { None };
                v.at_end = s.fetched && s.current.is_none();
            }
            pump.finish(r);
        });
        if !posted {
            return Event::Done(errno::EIO);
        }
        self.pump.wait()
    }

    /// Hands the bytes of the last read request over and waits for the
    /// next event.
    pub fn supply(&self, data: Result<Vec<u8>, i32>) -> Event {
        self.pump.supply(data);
        self.pump.wait()
    }

    pub fn track_count(&self) -> usize {
        self.view
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .formats
            .len()
    }

    pub fn format(&self, track: usize) -> Option<Vec<u8>> {
        self.view
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .formats
            .get(track)
            .cloned()
    }

    pub fn file_format(&self) -> Vec<u8> {
        self.view
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .file
            .clone()
    }

    /// What the file says of itself (after `OP_METADATA`): texts by the
    /// numbers of MediaMetadataRetriever's keys, and its picture.
    pub fn metadata(&self) -> Vec<u8> {
        self.view
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .metadata
            .clone()
    }

    /// The picture decoded last (after `OP_PICTURE`), empty when there was
    /// none or [`Extractor::drop_picture`] was called.
    pub fn with_picture<R>(&self, f: impl FnOnce(&Picture) -> R) -> R {
        f(&self.view.lock().unwrap_or_else(|e| e.into_inner()).picture)
    }

    /// Frees the picture: an app may keep its retriever, and one of 4K has
    /// 33 MB.
    pub fn drop_picture(&self) {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).picture = Picture::default();
    }

    /// The current sample (after `OP_PEEK`), `None` at the end or before.
    pub fn with_sample<R>(&self, f: impl FnOnce(Option<&Sample>) -> R) -> R {
        let v = self.view.lock().unwrap_or_else(|e| e.into_inner());
        f(v.sample.as_ref())
    }

    /// Runs an operation, serving reads from `data` (tests and tools).
    pub fn run_on(&self, data: &[u8], op: u32, a: i64, b: i64) -> i32 {
        let mut ev = self.start(op, a, b);
        loop {
            match ev {
                Event::Done(r) => return r,
                Event::Read { offset, len } => {
                    let o = (offset as usize).min(data.len());
                    let e = o.saturating_add(len as usize).min(data.len());
                    ev = self.supply(Ok(data[o..e].to_vec()));
                }
            }
        }
    }
}

impl Drop for Extractor {
    fn drop(&mut self) {
        self.pump.close();
    }
}

fn run(s: &mut WorkerState, op: u32, a: i64, _b: i64) -> i32 {
    let r = (|| -> Result<(), i32> {
        if op == OP_OPEN {
            if s.demux.is_some() {
                return Err(errno::EINVAL);
            }
            s.demux = Some(open(&s.src)?);
            s.fetched = false;
            return Ok(());
        }
        let d = s.demux.as_mut().ok_or(errno::EINVAL)?;
        match op {
            OP_SELECT | OP_UNSELECT => {
                let t = usize::try_from(a).map_err(|_| errno::EINVAL)?;
                d.select(t, op == OP_SELECT)?;
                s.fetched = false;
                s.current = None;
                // Read when asked (a selection of several tracks first).
                return Ok(());
            }
            OP_SEEK => {
                d.seek(a.max(0))?;
                s.fetched = false;
                s.current = None;
                return Ok(());
            }
            OP_ADVANCE => {
                if !s.fetched {
                    s.current = d.next()?;
                }
                s.current = d.next()?;
                s.fetched = true;
            }
            OP_PEEK => {}
            OP_METADATA => {
                let mut head = [0; 256];
                let n = s.src.read_at(0, &mut head)?;
                let found = filemeta::read_with_picture(&mut Reader::new(s.src.clone()));
                s.metadata = Some(retriever::metadata(
                    &head[..n],
                    s.src.len(),
                    &d.formats(),
                    d.duration_us(),
                    &found,
                ));
                return Ok(());
            }
            OP_PICTURE..=OP_NTH_PICTURE => {
                let which = if op == OP_NTH_PICTURE {
                    Which::Nth(usize::try_from(a).map_err(|_| errno::EINVAL)?)
                } else {
                    Which::At(a, op - OP_PICTURE)
                };
                s.fetched = false;
                s.current = None;
                s.picture = Some(retriever::picture(d.as_mut(), which)?);
                return Ok(());
            }
            _ => return Err(errno::EINVAL),
        }
        if !s.fetched {
            s.current = d.next()?;
            s.fetched = true;
        }
        Ok(())
    })();
    match r {
        Ok(()) => 0,
        Err(e) => e,
    }
}

fn open(src: &Arc<Source>) -> Result<Box<dyn Demux>, i32> {
    let mut head = [0u8; 16];
    let n = src.read_at(0, &mut head)?;
    if head[..n].starts_with(b"OggS") {
        return Ok(Box::new(OggDemux::open(src.clone())?));
    }
    Ok(Box::new(MfDemux::open(src.clone(), &head[..n])?))
}

/// The content type of a container from its first bytes, as a hint for
/// Media Foundation's source resolver.
pub fn sniff(b: &[u8]) -> Option<&'static str> {
    let at = |i: usize, s: &[u8]| b.len() >= i + s.len() && &b[i..i + s.len()] == s;
    if at(4, b"ftyp") {
        if at(8, b"3gp") {
            return Some("video/3gpp");
        }
        return Some("video/mp4");
    }
    if at(0, &[0x1a, 0x45, 0xdf, 0xa3]) {
        return Some("video/webm");
    }
    if at(0, b"RIFF") && at(8, b"AVI ") {
        return Some("video/avi");
    }
    if b.first() == Some(&0x47) && b.len() > 188 && b[188] == 0x47 {
        return Some("video/mp2t");
    }
    crate::decode::sniff(b)
}

// ---------------------------------------------------------------------
// Media Foundation

/// An `IStream` over a guest source, for `MFCreateMFByteStreamOnStream`.
#[implement(IStream)]
struct SourceStream {
    src: Arc<Source>,
    pos: Mutex<u64>,
}

impl ISequentialStream_Impl for SourceStream_Impl {
    fn Read(&self, pv: *mut core::ffi::c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        let mut pos = self.pos.lock().unwrap_or_else(|e| e.into_inner());
        if pv.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller gives `cb` writable bytes at `pv`.
        let buf = unsafe { std::slice::from_raw_parts_mut(pv as *mut u8, cb as usize) };
        let mut done = 0usize;
        while done < buf.len() {
            match self.src.read_at(*pos + done as u64, &mut buf[done..]) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(_) => return windows::Win32::Foundation::E_FAIL,
            }
        }
        *pos += done as u64;
        if !pcbread.is_null() {
            // SAFETY: a valid out pointer when not null.
            unsafe { *pcbread = done as u32 };
        }
        if done < cb as usize { S_FALSE } else { S_OK }
    }

    fn Write(&self, _pv: *const core::ffi::c_void, _cb: u32, _pcbwritten: *mut u32) -> HRESULT {
        windows::Win32::Foundation::STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for SourceStream_Impl {
    fn Seek(&self, d: i64, origin: STREAM_SEEK, newpos: *mut u64) -> windows::core::Result<()> {
        let mut pos = self.pos.lock().unwrap_or_else(|e| e.into_inner());
        let base: i128 = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *pos as i128,
            STREAM_SEEK_END => self.src.len() as i128,
            _ => return Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into()),
        };
        let p = base + d as i128;
        if p < 0 {
            return Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into());
        }
        *pos = p as u64;
        if !newpos.is_null() {
            // SAFETY: a valid out pointer when not null.
            unsafe { *newpos = *pos };
        }
        Ok(())
    }
    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn CopyTo(
        &self,
        _: windows::core::Ref<IStream>,
        _: u64,
        _: *mut u64,
        _: *mut u64,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }
    fn Revert(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::STG_E_INVALIDFUNCTION.into())
    }
    fn Stat(&self, st: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if st.is_null() {
            return Err(windows::Win32::Foundation::E_POINTER.into());
        }
        // SAFETY: a valid out pointer; the name is left null.
        unsafe {
            *st = STATSTG {
                r#type: 2, // STGTY_STREAM
                cbSize: self.src.len(),
                ..Default::default()
            };
        }
        Ok(())
    }
    fn Clone(&self) -> windows::core::Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

struct MfTrack {
    format: Format,
    /// Samples carry ADTS headers to strip.
    adts: bool,
}

struct MfDemux {
    src: Arc<Source>,
    reader: IMFSourceReader,
    tracks: Vec<MfTrack>,
    /// Source reader stream index per track.
    streams: Vec<u32>,
    selected: Vec<bool>,
    ended: Vec<bool>,
    duration: Option<i64>,
    /// The selection changed after reading began: read again from here.
    reposition: Option<i64>,
    /// The time of the last sample read.
    last_us: i64,
    /// Samples split from one read (ADTS runs).
    queued: std::collections::VecDeque<Sample>,
}

fn mf_err(e: windows::core::Error) -> i32 {
    crate::log(false, format_args!("extractor: {e}"));
    errno::EIO
}

impl MfDemux {
    fn open(src: Arc<Source>, head: &[u8]) -> Result<MfDemux, i32> {
        let hint = sniff(head);
        let stream: IStream = SourceStream {
            src: src.clone(),
            pos: Mutex::new(0),
        }
        .into();
        // SAFETY: Media Foundation calls on the worker's MTA thread with
        // valid arguments.
        unsafe {
            let bs = MFCreateMFByteStreamOnStream(&stream).map_err(mf_err)?;
            if let Some(m) = hint
                && let Ok(a) = bs.cast::<IMFAttributes>()
            {
                let _ = a.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(m));
            }
            let reader = MFCreateSourceReaderFromByteStream(&bs, None).map_err(|e| {
                crate::log(
                    false,
                    format_args!("extractor: no source for {hint:?}: {e}"),
                );
                // A container Windows has no reader for.
                if hint.is_some() {
                    errno::EOPNOTSUPP
                } else {
                    errno::EINVAL
                }
            })?;
            let mut tracks = Vec::new();
            let mut streams = Vec::new();
            let mut i = 0u32;
            while let Ok(mt) = reader.GetNativeMediaType(i, 0) {
                if let Some(format) = mtype::native_format(&mt) {
                    let adts = format.int(mf::IS_ADTS) == Some(1);
                    tracks.push(MfTrack { format, adts });
                    streams.push(i);
                }
                i += 1;
            }
            if tracks.is_empty() {
                return Err(errno::EINVAL);
            }
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|v| u64::try_from(&v).ok())
                .filter(|hns| *hns > 0)
                .map(|hns| (hns / 10) as i64);
            let n = tracks.len();
            let mut d = MfDemux {
                src,
                reader,
                tracks,
                streams,
                selected: vec![false; n],
                ended: vec![false; n],
                duration,
                reposition: None,
                last_us: 0,
                queued: Default::default(),
            };
            if let Some(us) = d.duration {
                for t in &mut d.tracks {
                    t.format.set_long(mf::DURATION, us);
                }
            }
            d.complete_from_first_sample()?;
            Ok(d)
        }
    }

    /// ADTS tracks: the AudioSpecificConfig from the first frame, as
    /// Android's AAC extractor gives it, then back to the start.
    /// What only the first sample tells, as Android's extractors give it:
    /// an ADTS track's AudioSpecificConfig; a FLAC track's STREAMINFO
    /// (csd-0) and duration. Then back to the start.
    fn complete_from_first_sample(&mut self) -> Result<(), i32> {
        for t in 0..self.tracks.len() {
            if self.tracks[t].format.str(mf::MIME) == Some("audio/flac")
                && self.tracks[t].format.bytes("csd-0").is_none()
            {
                // From the file's start: the source does not seek back
                // after its first run.
                let mut head = [0u8; 42];
                let n = self.src.read_at(0, &mut head)?;
                if let Some((streaminfo, rate, total)) = flac_streaminfo(&head[..n]) {
                    let f = &mut self.tracks[t].format;
                    let mut csd = b"fLaC".to_vec();
                    csd.extend_from_slice(&streaminfo);
                    f.set_bytes("csd-0", csd);
                    if total > 0 && rate > 0 {
                        f.set_long(
                            mf::DURATION,
                            (u128::from(total) * 1_000_000 / u128::from(rate)) as i64,
                        );
                    }
                }
                continue;
            }
            if !self.tracks[t].adts {
                continue;
            }
            self.select(t, true)?;
            let first = self.read_raw()?;
            self.seek(0)?;
            self.select(t, false)?;
            self.reposition = None;
            self.last_us = 0;
            let Some(s) = first else { continue };
            let f = &mut self.tracks[t].format;
            if let Some((asc, rate, ch)) = mtype::adts_config(&s.data) {
                f.set_bytes("csd-0", asc.clone());
                f.set_int(mf::SAMPLE_RATE, rate as i32);
                f.set_int(mf::CHANNEL_COUNT, ch as i32);
                if let Some((object, _, _)) = mtype::asc_info(&asc) {
                    f.set_int(mf::AAC_PROFILE, object as i32);
                }
                f.0.retain(|(k, _)| k != mf::IS_ADTS);
            }
        }
        if self.duration.is_none_or(|d| d <= 0) {
            self.duration = self
                .tracks
                .iter()
                .filter_map(|t| t.format.long(mf::DURATION))
                .filter(|d| *d > 0)
                .max();
        }
        Ok(())
    }

    fn read_raw(&mut self) -> Result<Option<Sample>, i32> {
        loop {
            if !self
                .selected
                .iter()
                .zip(&self.ended)
                .any(|(s, e)| *s && !*e)
            {
                return Ok(None);
            }
            let mut index = 0u32;
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            // SAFETY: a synchronous read with valid out pointers.
            unsafe {
                self.reader
                    .ReadSample(
                        MF_SOURCE_READER_ANY_STREAM.0 as u32,
                        0,
                        Some(&mut index),
                        Some(&mut flags),
                        Some(&mut ts),
                        Some(&mut sample),
                    )
                    .map_err(mf_err)?;
            }
            let Some(track) = self.streams.iter().position(|&s| s == index) else {
                continue;
            };
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                self.ended[track] = true;
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(errno::EIO);
            }
            let Some(s) = sample else { continue };
            // SAFETY: reads of a sample the reader gave; the buffer is read
            // between Lock and Unlock only.
            let (data, sync) = unsafe {
                let buf = s.ConvertToContiguousBuffer().map_err(mf_err)?;
                let mut p = std::ptr::null_mut();
                let mut len = 0u32;
                buf.Lock(&mut p, None, Some(&mut len)).map_err(mf_err)?;
                let v = std::slice::from_raw_parts(p, len as usize).to_vec();
                let _ = buf.Unlock();
                let sync = s
                    .GetUINT32(&MFSampleExtension_CleanPoint)
                    .ok()
                    .map(|v| v != 0);
                (v, sync)
            };
            let mime = self.tracks[track].format.str(mf::MIME).unwrap_or("");
            let sync = is_sync(mime, sync, &data);
            return Ok(Some(Sample {
                track: track as i32,
                time_us: ts / 10,
                flags: if sync { SAMPLE_FLAG_SYNC } else { 0 },
                data,
            }));
        }
    }
}

impl Demux for MfDemux {
    fn formats(&self) -> Vec<Format> {
        self.tracks.iter().map(|t| t.format.clone()).collect()
    }

    fn duration_us(&self) -> Option<i64> {
        self.duration
    }

    fn select(&mut self, track: usize, on: bool) -> Result<(), i32> {
        let s = *self.streams.get(track).ok_or(errno::EINVAL)?;
        // SAFETY: a plain call on the reader.
        unsafe { self.reader.SetStreamSelection(s, on).map_err(mf_err)? };
        self.selected[track] = on;
        self.ended[track] = false;
        // A stream selected while others are read starts where they are,
        // as Android's extractor reads it.
        self.reposition = Some(self.last_us);
        Ok(())
    }

    fn seek(&mut self, time_us: i64) -> Result<(), i32> {
        let go = |t: i64| {
            let v = PROPVARIANT::from(t.saturating_mul(10));
            // SAFETY: a seek in 100 ns units (GUID_NULL).
            unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &v) }.map_err(mf_err)
        };
        // Media Foundation refuses times after the end of some files;
        // Android goes to the last sync sample. Only then: the length a file
        // says can be less than what is in it.
        let time_us = match (go(time_us), self.duration) {
            (Err(_), Some(end)) if end > 0 && end < time_us => {
                go(end)?;
                end
            }
            (r, _) => r.map(|()| time_us)?,
        };
        self.ended.iter_mut().for_each(|e| *e = false);
        self.reposition = None;
        self.last_us = time_us;
        self.queued.clear();
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Sample>, i32> {
        if let Some(t) = self.reposition.take()
            && self.selected.iter().any(|s| *s)
        {
            self.seek(t)?;
        }
        if let Some(s) = self.queued.pop_front() {
            self.last_us = s.time_us;
            return Ok(Some(s));
        }
        let s = self.read_raw()?;
        let Some(s) = s else { return Ok(None) };
        if self.tracks[s.track as usize].format.str(mf::MIME) == Some("audio/mpeg") {
            // Runs of MPEG audio frames: one frame per sample.
            let mut at = 0usize;
            let mut t = s.time_us;
            while let Some((len, samples, rate)) = mpeg_audio_frame(&s.data[at..]) {
                if at + len > s.data.len() {
                    break;
                }
                self.queued.push_back(Sample {
                    track: s.track,
                    time_us: t,
                    flags: SAMPLE_FLAG_SYNC,
                    data: s.data[at..at + len].to_vec(),
                });
                t += i64::from(samples) * 1_000_000 / i64::from(rate);
                at += len;
            }
            if at > 0 && at < s.data.len() {
                // A partial frame at the end of the run: as it is.
                self.queued.push_back(Sample {
                    track: s.track,
                    time_us: t,
                    flags: SAMPLE_FLAG_SYNC,
                    data: s.data[at..].to_vec(),
                });
            }
            if let Some(s) = self.queued.pop_front() {
                self.last_us = s.time_us;
                return Ok(Some(s));
            }
        }
        if self.tracks[s.track as usize].adts {
            // Media Foundation's ADTS source gives runs of frames; Android's
            // extractor gives one raw frame per sample.
            let rate = self.tracks[s.track as usize]
                .format
                .int(mf::SAMPLE_RATE)
                .unwrap_or(44_100)
                .max(1);
            let mut at = 0usize;
            let mut k = 0i64;
            while let Some(h) = mtype::adts_header_len(&s.data[at..]) {
                let b = &s.data[at..];
                let len = ((usize::from(b[3]) & 3) << 11)
                    | (usize::from(b[4]) << 3)
                    | (usize::from(b[5]) >> 5);
                if len <= h || at + len > s.data.len() {
                    break;
                }
                self.queued.push_back(Sample {
                    track: s.track,
                    time_us: s.time_us + k * 1024 * 1_000_000 / i64::from(rate),
                    flags: SAMPLE_FLAG_SYNC,
                    data: b[h..len].to_vec(),
                });
                at += len;
                k += 1;
            }
            if let Some(s) = self.queued.pop_front() {
                self.last_us = s.time_us;
                return Ok(Some(s));
            }
        }
        self.last_us = s.time_us;
        Ok(Some(s))
    }
}

/// An MPEG audio frame header at the start of `b`: the frame's length,
/// its samples and its rate.
pub fn mpeg_audio_frame(b: &[u8]) -> Option<(usize, u32, u32)> {
    if b.len() < 4 || b[0] != 0xff || b[1] & 0xe0 != 0xe0 {
        return None;
    }
    let version = (b[1] >> 3) & 3; // 0: 2.5, 2: 2, 3: 1
    let layer = (b[1] >> 1) & 3; // 1: III, 2: II, 3: I
    let br_index = usize::from(b[2] >> 4);
    let sr_index = usize::from((b[2] >> 2) & 3);
    let padding = usize::from((b[2] >> 1) & 1);
    if version == 1 || layer == 0 || br_index == 0 || br_index == 15 || sr_index == 3 {
        return None;
    }
    const V1: [[u32; 15]; 3] = [
        [
            0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
    ];
    const V2: [[u32; 15]; 2] = [
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    let rate = [44_100u32, 48_000, 32_000][sr_index]
        >> match version {
            3 => 0,
            2 => 1,
            _ => 2,
        };
    let kbps = if version == 3 {
        V1[usize::from(3 - layer)][br_index]
    } else {
        V2[usize::from(layer != 3)][br_index]
    };
    let bps = kbps * 1000;
    let (len, samples) = match (layer, version) {
        (3, _) => (((12 * bps / rate) as usize + padding) * 4, 384),
        (2, _) => ((144 * bps / rate) as usize + padding, 1152),
        (_, 3) => ((144 * bps / rate) as usize + padding, 1152),
        _ => ((72 * bps / rate) as usize + padding, 576),
    };
    (len > 4).then_some((len, samples, rate))
}

/// A FLAC stream's STREAMINFO block (with its header), sample rate and
/// total samples, from the start of the file.
pub fn flac_streaminfo(b: &[u8]) -> Option<(Vec<u8>, u32, u64)> {
    let si = b.strip_prefix(b"fLaC")?;
    if si.len() < 38 || si[0] & 0x7f != 0 {
        return None;
    }
    let d = &si[4..];
    let rate = (u32::from(d[10]) << 12) | (u32::from(d[11]) << 4) | u32::from(d[12] >> 4);
    let total = (u64::from(d[13] & 0x0f) << 32)
        | u64::from(u32::from_be_bytes([d[14], d[15], d[16], d[17]]));
    // Marked as the last metadata block, as one block alone is.
    let mut v = si[..38].to_vec();
    v[0] |= 0x80;
    Some((v, rate, total))
}

// ---------------------------------------------------------------------
// Ogg

enum OggCodec {
    Vorbis {
        ident: Box<lewton::header::IdentHeader>,
        setup: Box<lewton::header::SetupHeader>,
    },
    Opus,
}

struct OggDemux {
    reader: ogg::PacketReader<Reader>,
    codec: OggCodec,
    format: Format,
    rate: u32,
    serial: u32,
    selected: bool,
    /// Samples before the next packet.
    pos: u64,
    duration: Option<i64>,
}

impl OggDemux {
    fn open(src: Arc<Source>) -> Result<OggDemux, i32> {
        let duration_gp = last_granule(&src);
        let mut reader = ogg::PacketReader::new(Reader::new(src));
        let bad = |_| errno::EINVAL;
        let first = reader
            .read_packet()
            .map_err(|_| errno::EINVAL)?
            .ok_or(errno::EINVAL)?;
        let serial = first.stream_serial();
        let mut f = Format::new();
        let (codec, rate, skip) = if first.data.starts_with(b"\x01vorbis") {
            let ident = lewton::header::read_header_ident(&first.data).map_err(bad)?;
            let mut setup_packet = None;
            for _ in 0..2 {
                let p = reader
                    .read_packet()
                    .map_err(|_| errno::EINVAL)?
                    .ok_or(errno::EINVAL)?;
                if p.data.first() == Some(&5) {
                    setup_packet = Some(p.data);
                }
            }
            let sp = setup_packet.ok_or(errno::EINVAL)?;
            let setup = lewton::header::read_header_setup(
                &sp,
                ident.audio_channels,
                (ident.blocksize_0, ident.blocksize_1),
            )
            .map_err(bad)?;
            f.set_str(mf::MIME, "audio/vorbis");
            f.set_int(mf::SAMPLE_RATE, ident.audio_sample_rate as i32);
            f.set_int(mf::CHANNEL_COUNT, i32::from(ident.audio_channels));
            f.set_bytes("csd-0", first.data.clone());
            f.set_bytes("csd-1", sp);
            let rate = ident.audio_sample_rate;
            (
                OggCodec::Vorbis {
                    ident: Box::new(ident),
                    setup: Box::new(setup),
                },
                rate,
                0u64,
            )
        } else if first.data.starts_with(b"OpusHead") {
            let h = &first.data;
            if h.len() < 19 {
                return Err(errno::EINVAL);
            }
            let pre_skip = u64::from(u16::from_le_bytes([h[10], h[11]]));
            f.set_str(mf::MIME, "audio/opus");
            f.set_int(mf::SAMPLE_RATE, 48_000);
            f.set_int(mf::CHANNEL_COUNT, i32::from(h[9]));
            f.set_bytes("csd-0", h.clone());
            // Codec delay and seek preroll, in nanoseconds.
            f.set_bytes(
                "csd-1",
                (pre_skip * 1_000_000_000 / 48_000).to_le_bytes().to_vec(),
            );
            f.set_bytes("csd-2", 80_000_000u64.to_le_bytes().to_vec());
            // The tags.
            let _ = reader.read_packet();
            (OggCodec::Opus, 48_000, pre_skip)
        } else {
            return Err(errno::EOPNOTSUPP);
        };
        let duration = duration_gp
            .filter(|_| rate > 0)
            .map(|g| (g.saturating_sub(skip) as i128 * 1_000_000 / i128::from(rate)) as i64);
        if let Some(us) = duration {
            f.set_long(mf::DURATION, us);
        }
        f.set_int(mf::MAX_INPUT_SIZE, 64 * 1024);
        Ok(OggDemux {
            reader,
            codec,
            format: f,
            rate,
            serial,
            selected: false,
            pos: 0,
            duration,
        })
    }

    fn is_header(&self, p: &[u8]) -> bool {
        match self.codec {
            OggCodec::Vorbis { .. } => p.first().is_some_and(|b| b & 1 == 1),
            OggCodec::Opus => p.starts_with(b"OpusHead") || p.starts_with(b"OpusTags"),
        }
    }
}

/// The granule position of the last page of an Ogg source.
fn last_granule(src: &Arc<Source>) -> Option<u64> {
    let len = src.len();
    let from = len.saturating_sub(64 * 1024);
    let mut tail = vec![0u8; (len - from) as usize];
    let n = src.read_at(from, &mut tail).ok()?;
    tail.truncate(n);
    let at = tail.windows(4).rposition(|w| w == b"OggS")?;
    let g = tail.get(at + 6..at + 14)?;
    let v = u64::from_le_bytes(g.try_into().ok()?);
    (v != u64::MAX).then_some(v)
}

impl Demux for OggDemux {
    fn formats(&self) -> Vec<Format> {
        vec![self.format.clone()]
    }

    fn duration_us(&self) -> Option<i64> {
        self.duration
    }

    fn select(&mut self, track: usize, on: bool) -> Result<(), i32> {
        if track != 0 {
            return Err(errno::EINVAL);
        }
        self.selected = on;
        Ok(())
    }

    fn seek(&mut self, time_us: i64) -> Result<(), i32> {
        let goal = (time_us.max(0) as u128 * u128::from(self.rate) / 1_000_000) as u64;
        if goal == 0 {
            self.reader
                .seek_bytes(std::io::SeekFrom::Start(0))
                .map_err(|_| errno::EIO)?;
            self.pos = 0;
            return Ok(());
        }
        match self.reader.seek_absgp(Some(self.serial), goal) {
            Ok(true) => {
                // The page found ends at or after the goal; its packets'
                // times start near it (quality-debt: Ogg seek times).
                self.pos = goal;
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(_) => Err(errno::EIO),
        }
    }

    fn next(&mut self) -> Result<Option<Sample>, i32> {
        if !self.selected {
            return Ok(None);
        }
        loop {
            let Some(p) = self.reader.read_packet().map_err(|_| errno::EIO)? else {
                return Ok(None);
            };
            if p.stream_serial() != self.serial || p.data.is_empty() || self.is_header(&p.data) {
                continue;
            }
            let n = match &self.codec {
                OggCodec::Vorbis { ident, setup } => {
                    lewton::audio::get_decoded_sample_count(ident, setup, &p.data).unwrap_or(0)
                        as u64
                }
                OggCodec::Opus => {
                    // SAFETY: the packet is valid for its length.
                    let n = unsafe {
                        unsafe_libopus::opus_packet_get_nb_samples(
                            p.data.as_ptr(),
                            p.data.len() as i32,
                            48_000,
                        )
                    };
                    n.max(0) as u64
                }
            };
            let time_us = (u128::from(self.pos) * 1_000_000 / u128::from(self.rate.max(1))) as i64;
            self.pos += n;
            return Ok(Some(Sample {
                track: 0,
                time_us,
                flags: SAMPLE_FLAG_SYNC,
                data: p.data,
            }));
        }
    }
}

/// Whether a sample can be started at. `marked` is what Windows' reader
/// said: its sources mark key frames and say nothing of the other video
/// frames, and the Matroska source marks every frame.
fn is_sync(mime: &str, marked: Option<bool>, data: &[u8]) -> bool {
    match (marked, mime) {
        (Some(false), _) => false,
        (Some(true), _) => crate::vdec::key_frame(mime, data).unwrap_or(true),
        (None, "video/avc") => mtype::nal_units(data)
            .iter()
            .any(|u| u.first().is_some_and(|b| b & 0x1f == 5)),
        (None, "video/hevc") => mtype::nal_units(data).iter().any(|u| {
            u.first()
                .is_some_and(|b| (16..=23).contains(&(b >> 1 & 0x3f)))
        }),
        (None, _) => {
            !mime.starts_with("video/") || crate::vdec::key_frame(mime, data).unwrap_or(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_key_frames_are_sync_samples() {
        let (idr, p) = ([0, 0, 0, 1, 0x65, 1], [0, 0, 0, 1, 0x41, 1]);
        assert!(is_sync("video/avc", Some(true), &idr));
        assert!(!is_sync("video/avc", None, &p));
        assert!(is_sync("video/avc", None, &idr));
        assert!(is_sync("video/hevc", None, &[0, 0, 1, 0x26, 1]));
        assert!(!is_sync("video/hevc", None, &[0, 0, 1, 0x02, 1]));
        assert!(!is_sync("video/mp4v-es", None, &p));
        // Matroska marks all: the VP8 frame's own bit decides.
        assert!(!is_sync("video/x-vnd.on2.vp8", Some(true), &[1]));
        assert!(is_sync("audio/mp4a-latm", None, &[1]));
        assert!(!is_sync("audio/mp4a-latm", Some(false), &[1]));
    }

    #[test]
    fn mpeg_audio_and_flac_headers() {
        // MPEG-1 layer III, 128 kbit/s, 44.1 kHz, no padding: 417 bytes.
        assert_eq!(
            mpeg_audio_frame(&[0xff, 0xfb, 0x90, 0x00]),
            Some((417, 1152, 44_100))
        );
        // MPEG-2 layer III, 64 kbit/s, 24 kHz, padded: 193 bytes, 576 samples.
        assert_eq!(
            mpeg_audio_frame(&[0xff, 0xf3, 0x86, 0x00]),
            Some((193, 576, 24_000))
        );
        assert_eq!(mpeg_audio_frame(&[0xff, 0xfb, 0xf0, 0x00]), None);
        assert_eq!(mpeg_audio_frame(b"ID3\x04"), None);
        // STREAMINFO: 48 kHz, 24000 samples.
        let mut f = b"fLaC\x00\x00\x00\x22".to_vec();
        let mut si = [0u8; 34];
        si[10] = (48_000u32 >> 12) as u8;
        si[11] = (48_000u32 >> 4) as u8;
        si[12] = ((48_000u32 & 0xf) << 4) as u8;
        si[14..18].copy_from_slice(&24_000u32.to_be_bytes());
        f.extend_from_slice(&si);
        let (block, rate, total) = flac_streaminfo(&f).unwrap();
        assert_eq!(
            (block.len(), block[0], rate, total),
            (38, 0x80, 48_000, 24_000)
        );
        assert_eq!(flac_streaminfo(b"OggS"), None);
    }

    #[test]
    fn sniffs_containers() {
        assert_eq!(sniff(b"\0\0\0\x18ftypisom"), Some("video/mp4"));
        assert_eq!(sniff(b"\0\0\0\x18ftyp3gp4"), Some("video/3gpp"));
        assert_eq!(sniff(&[0x1a, 0x45, 0xdf, 0xa3, 0]), Some("video/webm"));
        assert_eq!(sniff(b"ID3\x03"), Some("audio/mpeg"));
    }

    #[test]
    fn nothing_to_read_fails() {
        assert_eq!(Extractor::new(0).err(), Some(errno::EINVAL));
        let x = Extractor::new(20).unwrap();
        assert_ne!(x.run_on(b"not a media file....", OP_OPEN, 0, 0), 0);
    }
}
