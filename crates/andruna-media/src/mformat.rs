//! Android's `MediaFormat` as the host and guest code exchange it: an
//! ordered list of keys with integer, long, float, string or byte buffer
//! values (MediaFormat's own types), serialized as a flat byte string that
//! `aosp/guest/media/andruna_codec.h` describes:
//!
//! ```text
//! entry  := type:u8 key_len:u16le key value_len:u32le value
//! type   := 1 int32 | 2 int64 | 3 float32 | 4 string (UTF-8) | 5 bytes
//! ```
//!
//! Numbers are little-endian. Unknown types are skipped when parsed.

/// A value of a MediaFormat entry.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i32),
    Long(i64),
    Float(f32),
    Str(String),
    Bytes(Vec<u8>),
}

/// A MediaFormat: keys in insertion order, each once.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Format(pub Vec<(String, Value)>);

pub const T_INT: u8 = 1;
pub const T_LONG: u8 = 2;
pub const T_FLOAT: u8 = 3;
pub const T_STRING: u8 = 4;
pub const T_BYTES: u8 = 5;

// Android's keys (MediaFormat.KEY_*), as far as the host uses them.
pub const MIME: &str = "mime";
pub const WIDTH: &str = "width";
pub const HEIGHT: &str = "height";
pub const STRIDE: &str = "stride";
pub const SLICE_HEIGHT: &str = "slice-height";
pub const COLOR_FORMAT: &str = "color-format";
pub const FRAME_RATE: &str = "frame-rate";
pub const SAMPLE_RATE: &str = "sample-rate";
pub const CHANNEL_COUNT: &str = "channel-count";
pub const PCM_ENCODING: &str = "pcm-encoding";
pub const DURATION: &str = "durationUs";
pub const MAX_INPUT_SIZE: &str = "max-input-size";
pub const IS_ADTS: &str = "is-adts";
pub const AAC_PROFILE: &str = "aac-profile";
pub const BIT_RATE: &str = "bitrate";
pub const BITRATE_MODE: &str = "bitrate-mode";
pub const I_FRAME_INTERVAL: &str = "i-frame-interval";
pub const PROFILE: &str = "profile";
pub const LEVEL: &str = "level";
pub const COLOR_TRANSFER: &str = "color-transfer";
/// MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME and _VIDEO_BITRATE.
pub const REQUEST_SYNC: &str = "request-sync";
pub const VIDEO_BITRATE: &str = "video-bitrate";
pub const LANGUAGE: &str = "language";
pub const CROP_LEFT: &str = "crop-left";
pub const CROP_TOP: &str = "crop-top";
pub const CROP_RIGHT: &str = "crop-right";
pub const CROP_BOTTOM: &str = "crop-bottom";
pub const ROTATION: &str = "rotation-degrees";
pub const COLOR_STANDARD: &str = "color-standard";
pub const COLOR_RANGE: &str = "color-range";

/// MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420SemiPlanar (NV12).
pub const COLOR_FORMAT_NV12: i32 = 21;
/// AudioFormat.ENCODING_PCM_16BIT.
pub const ENCODING_PCM_16: i32 = 2;
/// MediaFormat.COLOR_STANDARD_BT709 / BT601_NTSC.
pub const COLOR_STANDARD_BT709: i32 = 1;
pub const COLOR_STANDARD_BT601_NTSC: i32 = 4;
pub const COLOR_STANDARD_BT2020: i32 = 6;
/// MediaFormat.COLOR_RANGE_FULL / LIMITED.
pub const COLOR_RANGE_FULL: i32 = 1;
pub const COLOR_RANGE_LIMITED: i32 = 2;

impl Format {
    pub fn new() -> Format {
        Format(Vec::new())
    }

    /// Sets `key` (replacing an earlier value).
    pub fn set(&mut self, key: &str, v: Value) {
        if let Some(e) = self.0.iter_mut().find(|(k, _)| k == key) {
            e.1 = v;
        } else {
            self.0.push((key.to_string(), v));
        }
    }

    pub fn set_int(&mut self, key: &str, v: i32) {
        self.set(key, Value::Int(v));
    }

    pub fn set_long(&mut self, key: &str, v: i64) {
        self.set(key, Value::Long(v));
    }

    pub fn set_str(&mut self, key: &str, v: &str) {
        self.set(key, Value::Str(v.to_string()));
    }

    pub fn set_bytes(&mut self, key: &str, v: Vec<u8>) {
        self.set(key, Value::Bytes(v));
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// An integer value (an int, a long that fits, or a float rounded),
    /// as MediaFormat's getters accept.
    pub fn int(&self, key: &str) -> Option<i32> {
        match self.get(key)? {
            Value::Int(v) => Some(*v),
            Value::Long(v) => i32::try_from(*v).ok(),
            Value::Float(v) => Some(v.round() as i32),
            Value::Str(s) => s.trim().parse().ok(),
            Value::Bytes(_) => None,
        }
    }

    pub fn long(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            Value::Int(v) => Some(i64::from(*v)),
            Value::Long(v) => Some(*v),
            Value::Float(v) => Some(v.round() as i64),
            Value::Str(s) => s.trim().parse().ok(),
            Value::Bytes(_) => None,
        }
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn bytes(&self, key: &str) -> Option<&[u8]> {
        match self.get(key)? {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// The flat form guest code reads.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (k, v) in &self.0 {
            let (t, body): (u8, Vec<u8>) = match v {
                Value::Int(x) => (T_INT, x.to_le_bytes().to_vec()),
                Value::Long(x) => (T_LONG, x.to_le_bytes().to_vec()),
                Value::Float(x) => (T_FLOAT, x.to_le_bytes().to_vec()),
                Value::Str(s) => (T_STRING, s.as_bytes().to_vec()),
                Value::Bytes(b) => (T_BYTES, b.clone()),
            };
            let key = &k.as_bytes()[..k.len().min(u16::MAX as usize)];
            out.push(t);
            out.extend_from_slice(&(key.len() as u16).to_le_bytes());
            out.extend_from_slice(key);
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&body);
        }
        out
    }

    /// Parses the flat form; `None` when it is truncated.
    pub fn decode(mut b: &[u8]) -> Option<Format> {
        let mut f = Format::new();
        while !b.is_empty() {
            let t = b[0];
            let kl = u16::from_le_bytes([*b.get(1)?, *b.get(2)?]) as usize;
            b = &b[3..];
            let key = std::str::from_utf8(b.get(..kl)?).ok()?.to_string();
            b = &b[kl..];
            let vl = u32::from_le_bytes(b.get(..4)?.try_into().ok()?) as usize;
            b = &b[4..];
            let body = b.get(..vl)?;
            b = &b[vl..];
            let v = match t {
                T_INT => Value::Int(i32::from_le_bytes(body.try_into().ok()?)),
                T_LONG => Value::Long(i64::from_le_bytes(body.try_into().ok()?)),
                T_FLOAT => Value::Float(f32::from_le_bytes(body.try_into().ok()?)),
                T_STRING => Value::Str(String::from_utf8_lossy(body).into_owned()),
                T_BYTES => Value::Bytes(body.to_vec()),
                _ => continue,
            };
            f.set(&key, v);
        }
        Some(f)
    }
}

/// Copies `src` into the guest's buffer of `cap` bytes when it fits;
/// returns the length either way (the guest retries with a larger buffer).
///
/// # Safety
/// `dst` is null or has `cap` writable bytes.
pub unsafe fn copy_out(src: &[u8], dst: *mut u8, cap: u32) -> i32 {
    if !dst.is_null() && src.len() <= cap as usize {
        // SAFETY: the caller passes `cap` writable bytes at `dst` (this
        // function's contract); the length is checked above.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
    }
    src.len().min(i32::MAX as usize) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut f = Format::new();
        f.set_str(MIME, "video/avc");
        f.set_int(WIDTH, 640);
        f.set_long(DURATION, 1_000_000);
        f.set(FRAME_RATE, Value::Float(29.97));
        f.set_bytes("csd-0", vec![0, 0, 0, 1, 0x67]);
        f.set_int(WIDTH, 320);
        let g = Format::decode(&f.encode()).unwrap();
        assert_eq!(f, g);
        assert_eq!(g.int(WIDTH), Some(320));
        assert_eq!(g.int(FRAME_RATE), Some(30));
        assert_eq!(g.long(DURATION), Some(1_000_000));
        assert_eq!(g.bytes("csd-0").unwrap().len(), 5);
        assert!(Format::decode(&f.encode()[..7]).is_none());
    }
}
