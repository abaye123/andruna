//! MediaCodecList: the decoders and encoders this PC has.
//!
//! Each Android type is listed when its decoder can be made in this
//! process: a synchronous Media Foundation decoder (`MFTEnumEx`, Windows'
//! own and those of installed codec extensions; the first one found must
//! also activate), or one of the decoders in the process (Opus, Vorbis, raw
//! PCM, ADR 0126; VP8, VP9, AV1, ADR 0257). Nothing is listed that would fail to decode. Hardware
//! (asynchronous) transforms are not used yet (quality debt: MediaCodec on
//! Media Foundation).

use std::sync::OnceLock;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::GUID;

use crate::mtype::{self, Kind};
use crate::vdec::Video;

/// Who decodes a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// A Media Foundation transform.
    Mft,
    Opus,
    Vorbis,
    Raw,
    Video(Video),
}

/// One entry of the list.
#[derive(Clone, Debug)]
pub struct CodecInfo {
    pub name: String,
    pub mime: &'static str,
    pub video: bool,
    pub encoder: bool,
    pub engine: Engine,
    /// (profile, level) pairs, MediaCodecInfo.CodecProfileLevel's values.
    pub profiles: Vec<(i32, i32)>,
    /// MediaCodecInfo's capability details (`size-range`, ...).
    pub caps: Vec<(&'static str, String)>,
}

/// MediaCodecInfo's attribute flag of encoders.
pub const FLAG_ENCODER: i32 = 1;
/// MediaCodecInfo's attribute flag of software-only codecs.
pub const FLAG_SOFTWARE_ONLY: i32 = 4;

fn short(mime: &str) -> &'static str {
    match mime {
        "video/avc" => "avc",
        "video/hevc" => "hevc",
        "video/x-vnd.on2.vp9" => "vp9",
        "video/x-vnd.on2.vp8" => "vp8",
        "video/av01" => "av1",
        "video/mp4v-es" => "mpeg4",
        "video/3gpp" => "h263",
        "video/mpeg2" => "mpeg2",
        "audio/mp4a-latm" => "aac",
        "audio/mpeg" => "mp3",
        "audio/flac" => "flac",
        "audio/opus" => "opus",
        "audio/vorbis" => "vorbis",
        "audio/raw" => "raw",
        "audio/3gpp" => "amrnb",
        "audio/amr-wb" => "amrwb",
        "audio/ac3" => "ac3",
        "audio/eac3" => "eac3",
        _ => "unknown",
    }
}

fn profiles(mime: &str) -> Vec<(i32, i32)> {
    match mime {
        // AVCLevel52; Baseline, Main, High, Constrained Baseline and High.
        "video/avc" => [0x01, 0x02, 0x08, 0x10000, 0x80000]
            .iter()
            .map(|&p| (p, 0x10000))
            .collect(),
        "video/hevc" => vec![(0x01, 0x10000), (0x02, 0x10000)],
        "video/x-vnd.on2.vp9" => vec![(0x01, 0x200), (0x04, 0x200)],
        "video/x-vnd.on2.vp8" => vec![(0x01, 0x01)],
        "video/av01" => vec![(0x1, 0x2000), (0x2, 0x2000)],
        "video/mp4v-es" => vec![(0x01, 0x80), (0x8000, 0x80)],
        "video/3gpp" => vec![(0x01, 0x80)],
        "video/mpeg2" => vec![(0x01, 0x03)],
        "audio/mp4a-latm" => [2, 5, 29].iter().map(|&p| (p, 0)).collect(),
        _ => Vec::new(),
    }
}

fn caps(k: &Kind) -> Vec<(&'static str, String)> {
    let s = |v: &str| v.to_string();
    if k.video {
        // The Microsoft H.264 decoder takes up to 4096x2304; the others
        // (codec extensions) up to 8K; the MPEG-2/4 part 2 and H.263
        // decoders 1920x1088.
        let max = match k.mime {
            "video/avc" => "4096x2304",
            "video/mp4v-es" | "video/3gpp" | "video/mpeg2" => "1920x1088",
            _ => "8192x4352",
        };
        vec![
            ("size-range", format!("2x2-{max}")),
            ("alignment", s("2x2")),
            ("block-size", s("16x16")),
            ("block-count-range", s("1-139264")),
            ("blocks-per-second-range", s("1-8355840")),
            ("frame-rate-range", s("1-240")),
            ("bitrate-range", s("1-200000000")),
        ]
    } else {
        let (rates, ch, br) = match k.mime {
            "audio/mp4a-latm" => ("7350-96000", "8", "8000-960000"),
            "audio/mpeg" => ("8000-48000", "2", "8000-320000"),
            "audio/flac" => ("1-655350", "8", "1-21000000"),
            "audio/opus" => ("48000", "2", "6000-510000"),
            "audio/vorbis" => ("8000-96000", "8", "32000-500000"),
            "audio/3gpp" => ("8000", "1", "4750-12200"),
            "audio/amr-wb" => ("16000", "1", "6600-23850"),
            "audio/ac3" | "audio/eac3" => ("32000-48000", "6", "32000-6144000"),
            _ => ("1-384000", "8", "1-10000000"),
        };
        vec![
            ("sample-rate-ranges", s(rates)),
            ("max-channel-count", s(ch)),
            ("bitrate-range", s(br)),
        ]
    }
}

/// The types there are encoders for, with their capabilities.
const ENCODERS: &[&str] = &["video/avc", "audio/mp4a-latm"];

fn encoder_caps(k: &Kind) -> Vec<(&'static str, String)> {
    let s = |v: &str| v.to_string();
    if k.video {
        vec![
            ("size-range", s("32x32-4096x2304")),
            ("alignment", s("2x2")),
            ("block-size", s("16x16")),
            ("block-count-range", s("4-36864")),
            ("blocks-per-second-range", s("1-2073600")),
            ("frame-rate-range", s("1-240")),
            ("bitrate-range", s("1-100000000")),
            ("feature-bitrate-modes", s("VBR,CBR")),
        ]
    } else {
        vec![
            ("sample-rate-ranges", s("44100,48000")),
            ("max-channel-count", s("2")),
            ("bitrate-range", s("96000-192000")),
        ]
    }
}

fn encoder_profiles(k: &Kind) -> Vec<(i32, i32)> {
    if k.video {
        // Baseline, Main, High and Constrained Baseline, to AVCLevel51.
        [0x01, 0x02, 0x08, 0x10000]
            .iter()
            .map(|&p| (p, 0x8000))
            .collect()
    } else {
        vec![(2, 0)]
    }
}

/// The synchronous Media Foundation decoders of a type, best first.
pub fn transforms(k: &Kind) -> Vec<IMFActivate> {
    let category = if k.video {
        MFT_CATEGORY_VIDEO_DECODER
    } else {
        MFT_CATEGORY_AUDIO_DECODER
    };
    enumerate(k, category, false)
}

/// The synchronous Media Foundation encoders of a type, best first.
pub fn encoders(k: &Kind) -> Vec<IMFActivate> {
    let category = if k.video {
        MFT_CATEGORY_VIDEO_ENCODER
    } else {
        MFT_CATEGORY_AUDIO_ENCODER
    };
    enumerate(k, category, true)
}

fn enumerate(k: &Kind, category: GUID, encoder: bool) -> Vec<IMFActivate> {
    let coded = MFT_REGISTER_TYPE_INFO {
        guidMajorType: if k.video {
            MFMediaType_Video
        } else {
            MFMediaType_Audio
        },
        guidSubtype: k.subtype,
    };
    let flags = MFT_ENUM_FLAG(
        MFT_ENUM_FLAG_SYNCMFT.0
            | MFT_ENUM_FLAG_LOCALMFT.0
            | MFT_ENUM_FLAG_SORTANDFILTER.0
            | MFT_ENUM_FLAG_UNTRUSTED_STOREMFT.0,
    );
    let mut out = Vec::new();
    let (input, output) = if encoder {
        (None, Some(&raw const coded))
    } else {
        (Some(&raw const coded), None)
    };
    // SAFETY: MFTEnumEx gives a CoTaskMemAlloc'd array of `n` activation
    // objects; each is taken (and released by Rust) and the array freed.
    unsafe {
        let mut arr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        if MFTEnumEx(category, flags, input, output, &mut arr, &mut n).is_ok() && !arr.is_null() {
            for i in 0..n as usize {
                if let Some(a) = (*arr.add(i)).take() {
                    out.push(a);
                }
            }
            CoTaskMemFree(Some(arr as *const _));
        }
    }
    out
}

/// Whether one of the transforms can be made in this process.
fn can_make(transforms: &[IMFActivate]) -> bool {
    transforms.iter().any(|a| {
        // SAFETY: activates the transform and shuts the activation down.
        unsafe {
            let ok = a.ActivateObject::<IMFTransform>().is_ok();
            let _ = a.ShutdownObject();
            ok
        }
    })
}

fn probe() -> Vec<CodecInfo> {
    let mut out = Vec::new();
    for k in mtype::KINDS {
        let engine = match k.mime {
            "audio/opus" => Engine::Opus,
            "audio/vorbis" => Engine::Vorbis,
            "audio/raw" => Engine::Raw,
            "video/x-vnd.on2.vp8" => Engine::Video(Video::Vp8),
            "video/x-vnd.on2.vp9" => Engine::Video(Video::Vp9),
            "video/av01" => Engine::Video(Video::Av1),
            _ => {
                if !can_make(&transforms(k)) {
                    crate::log(false, format_args!("codecs: no decoder for {}", k.mime));
                    continue;
                }
                Engine::Mft
            }
        };
        out.push(CodecInfo {
            name: format!("c2.andruna.{}.decoder", short(k.mime)),
            mime: k.mime,
            video: k.video,
            encoder: false,
            engine,
            profiles: profiles(k.mime),
            caps: caps(k),
        });
    }
    for k in ENCODERS.iter().filter_map(|m| mtype::by_mime(m)) {
        if !can_make(&encoders(k)) {
            crate::log(false, format_args!("codecs: no encoder for {}", k.mime));
            continue;
        }
        out.push(CodecInfo {
            name: format!("c2.andruna.{}.encoder", short(k.mime)),
            mime: k.mime,
            video: k.video,
            encoder: true,
            engine: Engine::Mft,
            profiles: encoder_profiles(k),
            caps: encoder_caps(k),
        });
    }
    out
}

/// The list (probed once per process, on a thread of its own).
pub fn list() -> &'static [CodecInfo] {
    static LIST: OnceLock<Vec<CodecInfo>> = OnceLock::new();
    LIST.get_or_init(|| {
        std::thread::Builder::new()
            .name("andruna-codec-list".into())
            .spawn(|| {
                let mf = crate::worker::MfThread::init();
                if mf.ok() { probe() } else { Vec::new() }
            })
            .ok()
            .and_then(|t| t.join().ok())
            .unwrap_or_default()
    })
}

/// The codec a name or type picks: `by_name` looks the name up, otherwise
/// the first decoder (or encoder) of the type. `None`: no such codec (NAME_NOT_FOUND).
pub fn find(what: &str, by_name: bool, encoder: bool) -> Option<&'static CodecInfo> {
    let l = list();
    if by_name {
        l.iter().find(|c| c.name == what)
    } else {
        l.iter()
            .find(|c| c.encoder == encoder && c.mime.eq_ignore_ascii_case(what))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_has_the_decoders_of_windows() {
        let l = list();
        for c in l {
            println!("{} {} {:?}", c.name, c.mime, c.engine);
        }
        // Windows 10 and 11 have AAC, MP3 and H.264 decoders; the in-process
        // ones are always there.
        for m in [
            "audio/mp4a-latm",
            "audio/mpeg",
            "video/avc",
            "audio/opus",
            "audio/vorbis",
            "audio/raw",
        ] {
            assert!(find(m, false, false).is_some(), "{m}");
        }
        assert!(find("c2.andruna.avc.decoder", true, false).is_some());
        assert!(find("video/x-nothing", false, false).is_none());
        for m in ENCODERS {
            assert!(find(m, false, true).is_some_and(|c| c.encoder), "{m}");
            assert!(find(m, false, false).is_some_and(|c| !c.encoder), "{m}");
        }
        assert!(find("video/hevc", false, true).is_none());
    }
}
