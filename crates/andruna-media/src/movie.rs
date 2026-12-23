//! The file of a MediaRecorder with a video source (ADR 0259): encoded
//! pictures from guest code, and the sound's frames from the recorder's
//! thread, in one MPEG-4 or 3GPP file that plays while it is written
//! ([`Muxer::recording`]).
//!
//! The file begins with the first picture's format, so sound that comes
//! before it waits. Both tracks' times count from the start of the
//! recording without its pauses: the sound's from the frames there were,
//! the pictures' as guest code gives them.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::codec::{FLAG_CODEC_CONFIG, FLAG_KEY_FRAME};
use crate::errno;
use crate::mformat::{self as mf, Format};
use crate::mux::{Muxer, OUTPUT_3GPP, OUTPUT_MPEG_4};
use crate::recfile::aac_config;
use crate::recorder::{
    Codec, Container, INFO_MAX_DURATION_REACHED, INFO_MAX_FILESIZE_REACHED, Params, Shared,
};

/// A fragment's length: what a recording loses at most when its process is
/// killed, with the guest's 0.2 seconds between writes.
const FRAGMENT_US: i64 = 1_000_000;
/// Sound that waits for the first picture (minutes of it).
const MAX_WAITING: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct VideoConfig {
    /// Degrees a player turns the picture clockwise.
    pub rotation: i32,
    /// Degrees * 10000.
    pub location: Option<(i32, i32)>,
}

struct Sound {
    codec: Codec,
    params: Params,
    /// Frames so far, for their times.
    frames: u64,
    waiting: Vec<Vec<u8>>,
    waiting_bytes: usize,
}

struct State {
    mux: Muxer,
    started: bool,
    sound: Option<Sound>,
    pictures: u64,
    /// Where the last fragment ended.
    flushed_us: i64,
    /// A limit was reached: nothing more comes into the file.
    full: bool,
    error: i32,
}

/// The video track's index; the sound is after it.
const PICTURES: usize = 0;
const SOUND: usize = 1;

pub struct Movie {
    m: Mutex<State>,
    sh: Arc<Shared>,
    max_us: i64,
    max_bytes: i64,
}

impl Movie {
    /// `EOPNOTSUPP` for a file that holds no video, `EINVAL` for a wrong
    /// rotation or place. No limit below 1.
    pub(crate) fn new(
        container: Container,
        v: VideoConfig,
        sound: Option<(Codec, Params)>,
        (max_ms, max_bytes): (i64, i64),
        sh: Arc<Shared>,
    ) -> Result<Movie, i32> {
        let mut mux = Muxer::recording(match container {
            Container::Mpeg4 => OUTPUT_MPEG_4,
            Container::ThreeGpp => OUTPUT_3GPP,
            _ => return Err(errno::EOPNOTSUPP),
        })?;
        mux.set_rotation(v.rotation)?;
        if let Some((lat, lon)) = v.location {
            mux.set_location(lat, lon)?;
        }
        Ok(Movie {
            m: Mutex::new(State {
                mux,
                started: false,
                sound: sound.map(|(codec, params)| Sound {
                    codec,
                    params,
                    frames: 0,
                    waiting: Vec::new(),
                    waiting_bytes: 0,
                }),
                pictures: 0,
                flushed_us: 0,
                full: false,
                error: 0,
            }),
            sh,
            max_us: max_ms.saturating_mul(1000),
            max_bytes,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The encoder's output format; the file begins.
    pub fn video_format(&self, f: Format) -> Result<(), i32> {
        let mut s = self.lock();
        if s.started {
            // The format does not change while an encoder runs.
            return Err(errno::EINVAL);
        }
        if !f.str(mf::MIME).is_some_and(|m| m.starts_with("video/")) {
            return Err(errno::EINVAL);
        }
        s.mux.add_track(f)?;
        if let Some(a) = &s.sound {
            let f = a.format();
            s.mux.add_track(f)?;
        }
        s.mux.start()?;
        s.started = true;
        let waiting = s
            .sound
            .as_mut()
            .map(|a| std::mem::take(&mut a.waiting))
            .unwrap_or_default();
        if let Some(a) = &mut s.sound {
            a.frames -= waiting.len() as u64;
        }
        for frame in waiting {
            self.sound_frame(&mut s, frame);
        }
        self.sh.write(s.mux.take());
        Ok(())
    }

    /// An encoded picture, in order (the encoder makes no B frames).
    pub fn video(&self, data: &[u8], time_us: i64, flags: i32) -> Result<(), i32> {
        let mut s = self.lock();
        if !s.started {
            return Err(errno::EINVAL);
        }
        if s.full || flags & FLAG_CODEC_CONFIG != 0 {
            return Ok(());
        }
        // A player can begin only at a key frame.
        if s.pictures == 0 && flags & FLAG_KEY_FRAME == 0 {
            return Ok(());
        }
        s.mux.write(PICTURES, data, time_us, flags)?;
        s.pictures += 1;
        self.grown(&mut s, time_us);
        Ok(())
    }

    /// Frames of the sound's encoder. An error is `finish`'s.
    pub fn sound(&self, frames: Vec<Vec<u8>>) {
        let mut s = self.lock();
        for f in frames {
            if s.full {
                return;
            }
            self.sound_frame(&mut s, f);
        }
    }

    fn sound_frame(&self, s: &mut State, frame: Vec<u8>) {
        let started = s.started;
        let Some(a) = &mut s.sound else {
            return;
        };
        let time_us = a.time_us();
        a.frames += 1;
        if !started {
            a.waiting_bytes += frame.len();
            if a.waiting_bytes <= MAX_WAITING {
                a.waiting.push(frame);
            } else if s.error == 0 {
                s.error = errno::ENOMEM;
                s.full = true;
                self.sh.event(errno::ENOMEM);
            }
            return;
        }
        match s.mux.write(SOUND, &frame, time_us, FLAG_KEY_FRAME) {
            Ok(()) => self.grown(s, time_us),
            Err(e) if s.error == 0 => {
                s.error = e;
                self.sh.event(e);
            }
            Err(_) => {}
        }
    }

    /// After a sample at `time_us`: a fragment each second, and the limits.
    fn grown(&self, s: &mut State, time_us: i64) {
        if time_us >= s.flushed_us + FRAGMENT_US {
            s.flushed_us = time_us;
            s.mux.flush();
        }
        let info = if self.max_us > 0 && time_us >= self.max_us {
            INFO_MAX_DURATION_REACHED
        } else if self.max_bytes > 0 && s.mux.size_if_ended() >= self.max_bytes as u64 {
            INFO_MAX_FILESIZE_REACHED
        } else {
            0
        };
        if info != 0 && !s.full {
            s.full = true;
            s.mux.flush();
            self.sh.event(info);
        }
        self.sh.write(s.mux.take());
    }

    /// Puts what there is into the file, for a pause of unknown length.
    pub fn flush(&self) {
        let mut s = self.lock();
        s.mux.flush();
        self.sh.write(s.mux.take());
    }

    /// Ends the file; its length. `ENODATA` without a picture, as Android's
    /// `stop` fails then.
    pub fn finish(&self) -> Result<u64, i32> {
        let mut s = self.lock();
        if s.pictures == 0 {
            return Err(errno::ENODATA);
        }
        let ended = s.mux.stop();
        self.sh.write(s.mux.take());
        ended?;
        match s.error {
            0 => Ok(s.mux.len()),
            e => Err(e),
        }
    }
}

impl Sound {
    /// Samples in a frame.
    fn frame(&self) -> u64 {
        match self.codec {
            Codec::Aac => 1024,
            Codec::AmrNb => 160,
        }
    }

    fn time_us(&self) -> i64 {
        (self.frames * self.frame() * 1_000_000 / u64::from(self.params.rate.max(1))) as i64
    }

    fn format(&self) -> Format {
        let p = self.params;
        let mut f = Format::new();
        f.set_str(
            mf::MIME,
            match self.codec {
                Codec::Aac => "audio/mp4a-latm",
                Codec::AmrNb => "audio/3gpp",
            },
        );
        f.set_int(mf::SAMPLE_RATE, p.rate as i32);
        f.set_int(mf::CHANNEL_COUNT, p.channels as i32);
        f.set_int(mf::BIT_RATE, p.bit_rate as i32);
        if self.codec == Codec::Aac {
            f.set_bytes("csd-0", aac_config(p).to_vec());
        }
        f
    }
}
