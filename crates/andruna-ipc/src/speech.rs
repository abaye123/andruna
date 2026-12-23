//! The text to speech requests of the broker channel, and the frames of
//! synthesized speech (ADR 0239).
//!
//! Windows has the voices; sysd reads their list and lets them speak. The
//! system server's `texttospeech` service forwards an app's request as a
//! [`crate::broker::Call::Speech`] whose `request` is a [`Request`] encoded
//! here; sysd answers with a [`crate::broker::Reply::Speech`] carrying a
//! [`Response`].
//!
//! ```text
//! u8 op
//! ... fields of the op
//! ```
//!
//! Integers are little-endian; strings a `u32` byte length and UTF-8; lists
//! a `u32` count and the items.
//!
//! | op | request | fields |
//! | --- | --- | --- |
//! | 1 | Voices | |
//! | 2 | Speak | str voice id, str text, u32 rate percent, u32 pitch percent |
//!
//! Responses: `0x81` Voices (str id of Windows' default voice, list of
//! voices: str id, str name, str BCP 47 language), `0x82` Speaking (u64
//! handle), `0x83` NoVoice, `0x84` Busy, `0x85` Unavailable.
//!
//! The handle is one end of a sequenced-packet pipe (`andruna-seqpacket`)
//! that sysd duplicated into the system server, which passes it to the app
//! that speaks. Each message on it is a [`Frame`]: a Format, the Ranges,
//! the Audio, then End; or Error at any time. Closing the pipe stops the
//! synthesis.
//!
//! What is spoken is the app's: `Debug` shows only its length.

use std::fmt;

use crate::account::Secret;
use crate::broker::DecodeError;

/// The most UTF-16 units in one request
/// (`TextToSpeech.getMaxSpeechInputLength`).
pub const MAX_TEXT: usize = 4000;

/// The most sound bytes in one [`Frame::Audio`].
pub const MAX_AUDIO: usize = 8192;

mod op {
    pub const VOICES: u8 = 1;
    pub const SPEAK: u8 = 2;

    pub const VOICE_LIST: u8 = 0x81;
    pub const SPEAKING: u8 = 0x82;
    pub const NO_VOICE: u8 = 0x83;
    pub const BUSY: u8 = 0x84;
    pub const UNAVAILABLE: u8 = 0x85;

    pub const FORMAT: u8 = 1;
    pub const RANGE: u8 = 2;
    pub const AUDIO: u8 = 3;
    pub const END: u8 = 4;
    pub const ERROR: u8 = 5;
}

/// A voice installed in Windows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Voice {
    /// Windows' id of it, given back in [`Request::Speak`].
    pub id: String,
    /// The name Windows shows ("Microsoft David").
    pub name: String,
    /// Its BCP 47 language ("en-US").
    pub language: String,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Request {
    /// The installed voices.
    Voices,
    /// Speaks `text` with the voice of that id. The rate and the pitch are
    /// Android's: 100 is normal.
    Speak {
        voice: String,
        text: String,
        rate: u32,
        pitch: u32,
    },
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Voices => f.write_str("Voices"),
            Self::Speak {
                voice,
                text,
                rate,
                pitch,
            } => f
                .debug_struct("Speak")
                .field("voice", voice)
                .field("text", &format_args!("<{} bytes>", text.len()))
                .field("rate", rate)
                .field("pitch", pitch)
                .finish(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    /// The installed voices, and the id of the one Windows uses when none
    /// is chosen (empty when there is none).
    Voices { default: String, voices: Vec<Voice> },
    /// The speech arrives on this pipe end, as [`Frame`]s.
    Speaking { handle: u64 },
    /// No installed voice has that id.
    NoVoice,
    /// The app has as many requests running as it may.
    Busy,
    /// Windows failed.
    Unavailable,
}

/// One message of a speech pipe.
#[derive(Clone, PartialEq, Eq)]
pub enum Frame {
    /// The sound is 16-bit little-endian PCM with this rate and channels.
    Format { rate: u32, channels: u8 },
    /// From this sound frame on, the text from `start` to `end`
    /// (exclusive), in UTF-16 units, is spoken.
    Range { frame: u32, start: u32, end: u32 },
    /// Sound, at most [`MAX_AUDIO`] bytes.
    Audio(Vec<u8>),
    /// The speech is complete.
    End,
    /// Windows failed.
    Error,
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format { rate, channels } => write!(f, "Format({rate} Hz, {channels})"),
            Self::Range { frame, start, end } => write!(f, "Range({frame}: {start}..{end})"),
            Self::Audio(b) => write!(f, "Audio(<{} bytes>)", b.len()),
            Self::End => f.write_str("End"),
            Self::Error => f.write_str("Error"),
        }
    }
}

fn put_str(w: &mut Vec<u8>, s: &str) {
    w.extend((s.len() as u32).to_le_bytes());
    w.extend(s.as_bytes());
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        let lo = u64::from(self.u32()?);
        Ok(lo | u64::from(self.u32()?) << 32)
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }
    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

impl Request {
    pub fn encode(&self) -> Secret {
        let mut w = Vec::new();
        match self {
            Self::Voices => w.push(op::VOICES),
            Self::Speak {
                voice,
                text,
                rate,
                pitch,
            } => {
                w.push(op::SPEAK);
                put_str(&mut w, voice);
                put_str(&mut w, text);
                w.extend(rate.to_le_bytes());
                w.extend(pitch.to_le_bytes());
            }
        }
        Secret::new(w)
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            op::VOICES => Self::Voices,
            op::SPEAK => Self::Speak {
                voice: r.str()?,
                text: r.str()?,
                rate: r.u32()?,
                pitch: r.u32()?,
            },
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(v)
    }
}

impl Response {
    pub fn encode(&self) -> Secret {
        let mut w = Vec::new();
        match self {
            Self::Voices { default, voices } => {
                w.push(op::VOICE_LIST);
                put_str(&mut w, default);
                w.extend((voices.len() as u32).to_le_bytes());
                for v in voices {
                    put_str(&mut w, &v.id);
                    put_str(&mut w, &v.name);
                    put_str(&mut w, &v.language);
                }
            }
            Self::Speaking { handle } => {
                w.push(op::SPEAKING);
                w.extend(handle.to_le_bytes());
            }
            Self::NoVoice => w.push(op::NO_VOICE),
            Self::Busy => w.push(op::BUSY),
            Self::Unavailable => w.push(op::UNAVAILABLE),
        }
        Secret::new(w)
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            op::VOICE_LIST => {
                let default = r.str()?;
                let n = r.u32()? as usize;
                // Each voice is three strings, 12 bytes at least.
                if n > r.0.len() / 12 {
                    return Err(DecodeError::Truncated);
                }
                let voices = (0..n)
                    .map(|_| {
                        Ok(Voice {
                            id: r.str()?,
                            name: r.str()?,
                            language: r.str()?,
                        })
                    })
                    .collect::<Result<_, DecodeError>>()?;
                Self::Voices { default, voices }
            }
            op::SPEAKING => Self::Speaking { handle: r.u64()? },
            op::NO_VOICE => Self::NoVoice,
            op::BUSY => Self::Busy,
            op::UNAVAILABLE => Self::Unavailable,
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(v)
    }
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Vec::new();
        match self {
            Self::Format { rate, channels } => {
                w.push(op::FORMAT);
                w.extend(rate.to_le_bytes());
                w.push(*channels);
            }
            Self::Range { frame, start, end } => {
                w.push(op::RANGE);
                for v in [frame, start, end] {
                    w.extend(v.to_le_bytes());
                }
            }
            Self::Audio(b) => {
                w.push(op::AUDIO);
                w.extend(b);
            }
            Self::End => w.push(op::END),
            Self::Error => w.push(op::ERROR),
        }
        w
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            op::FORMAT => Self::Format {
                rate: r.u32()?,
                channels: r.u8()?,
            },
            op::RANGE => Self::Range {
                frame: r.u32()?,
                start: r.u32()?,
                end: r.u32()?,
            },
            op::AUDIO => Self::Audio(r.take(r.0.len())?.to_vec()),
            op::END => Self::End,
            op::ERROR => Self::Error,
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_text_never_shows_in_debug() {
        let r = Request::Speak {
            voice: "v".into(),
            text: "made-up words".into(),
            rate: 100,
            pitch: 100,
        };
        for shown in [format!("{r:?}"), format!("{:?}", r.encode())] {
            assert!(!shown.contains("made-up"), "{shown}");
        }
    }

    #[test]
    fn bad_bytes_are_refused() {
        let r = Response::Voices {
            default: String::new(),
            voices: vec![Voice::default()],
        }
        .encode();
        let b = r.expose();
        assert!(Response::decode(b).is_ok());
        for n in 0..b.len() {
            assert!(Response::decode(&b[..n]).is_err(), "{n} bytes");
        }
        let mut huge = b.to_vec();
        huge[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Response::decode(&huge), Err(DecodeError::Truncated));
        assert_eq!(Request::decode(&[1, 0]), Err(DecodeError::TrailingBytes));
        assert!(Request::decode(&[9]).is_err());
        assert!(Frame::decode(&[]).is_err());
        assert!(Frame::decode(&[2, 0, 0]).is_err());
    }
}
