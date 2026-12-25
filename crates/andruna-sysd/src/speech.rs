//! Text to speech with the voices installed in Windows (ADR 0239).
//!
//! `Windows.Media.SpeechSynthesis` has the voices of Windows' speech
//! settings and speaks into a stream, never to a device: an app plays the
//! sound itself, as on a phone. The system server's `texttospeech` service
//! asks for the list and for one utterance at a time (`Call::Speech`). An
//! utterance is answered at once with one end of a pipe; a thread of its
//! own lets a voice synthesize and sends [`Frame`]s until the app closes the
//! pipe, so no request waits for another app's. The voices run in processes
//! of their own ([`helper`], ADR 0287).
//!
//! What is spoken belongs to the app: it is neither logged nor kept.

use std::collections::HashMap;
use std::os::windows::io::RawHandle;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use andruna_ipc::broker::{Caller, ErrorCode, Reply};
use andruna_ipc::speech::{Frame, MAX_AUDIO, MAX_TEXT, Request, Response, Voice};
use andruna_seqpacket::{Send as How, SeqPacket};

use crate::warn;

pub mod helper;

/// How many utterances of one app are synthesized at the same time. An
/// engine has one synthesis thread, which may still be closing the
/// utterance it stopped; an app may have a few processes.
const PER_APP: usize = 4;

/// Windows' limits of `SpeakingRate` and `AudioPitch`, in Android's percent.
const RATE: (u32, u32) = (50, 600);
const PITCH: (u32, u32) = (0, 200);

/// How long Windows may take for one utterance (the longest text takes
/// less than a second).
const LIMIT: Duration = Duration::from_secs(30);

/// Windows failed, with this error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed(pub i32);

/// An utterance to synthesize; the rate and the pitch are factors.
pub struct Utterance<'a> {
    pub voice: &'a str,
    pub text: &'a str,
    pub rate: f64,
    pub pitch: f64,
}

/// What has the voices: Windows in the product, a made-up one in tests.
pub trait Synthesizer: Send + Sync {
    /// The id of the default voice (empty: none) and the voices.
    fn voices(&self) -> Result<(String, Vec<Voice>), Failed>;
    /// Whether there is a voice with this id.
    fn has(&self, voice: &str) -> Result<bool, Failed> {
        Ok(self.voices()?.1.iter().any(|v| v.id == voice))
    }
    /// Synthesizes: gives `out` the format, the ranges and the sound, and
    /// stops when it returns false. While there is nothing to give yet it
    /// looks at `gone`, and ends when the app does not listen any more.
    fn speak(
        &self,
        u: &Utterance,
        gone: &dyn Fn() -> bool,
        out: &mut dyn FnMut(Frame) -> bool,
    ) -> Result<(), Failed>;
}

/// The running utterances of each package.
type Running = Arc<Mutex<HashMap<String, usize>>>;

/// One of a package's [`PER_APP`] places, given back when dropped.
struct Place {
    running: Running,
    package: String,
}

impl Place {
    fn take(running: &Running, package: &str) -> Option<Self> {
        let mut m = running.lock().unwrap_or_else(|e| e.into_inner());
        let n = m.entry(package.to_string()).or_default();
        if *n >= PER_APP {
            return None;
        }
        *n += 1;
        Some(Self {
            running: running.clone(),
            package: package.to_string(),
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut m = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.package) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.package);
            }
        }
    }
}

/// The text to speech state in sysd.
pub struct SpeechService {
    synthesizer: Mutex<Arc<dyn Synthesizer>>,
    running: Running,
}

impl SpeechService {
    /// Windows' voices, in processes of `sysd`, this program.
    pub fn windows(sysd: &Path) -> Self {
        Self::with_synthesizer(Arc::new(helper::Helpers::of(sysd)))
    }

    pub fn with_synthesizer(s: Arc<dyn Synthesizer>) -> Self {
        Self {
            synthesizer: Mutex::new(s),
            running: Running::default(),
        }
    }

    /// What has the voices from now on, in place of Windows (tests, which
    /// must not depend on the voices of the PC they run on).
    pub fn set_synthesizer(&self, s: Arc<dyn Synthesizer>) {
        *self.synthesizer.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// Answers a request; the app's end of a speech pipe is duplicated into
    /// `peer`.
    pub fn answer(&self, caller: &Caller, request: Request, peer: RawHandle) -> Reply {
        let synth = self
            .synthesizer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let unavailable = |Failed(code)| {
            warn!("speech_voices_failed", hresult = format!("{code:#010x}"));
            Response::Unavailable
        };
        let r = match request {
            Request::Voices => match synth.voices() {
                Ok((default, voices)) => Response::Voices { default, voices },
                Err(e) => unavailable(e),
            },
            Request::Speak { text, .. } if text.encode_utf16().count() > MAX_TEXT => {
                return Reply::error(ErrorCode::Invalid, "the text is too long");
            }
            Request::Speak {
                voice,
                text,
                rate,
                pitch,
            } => match synth.has(&voice) {
                Err(e) => unavailable(e),
                Ok(false) => Response::NoVoice,
                Ok(true) => match Place::take(&self.running, &caller.package) {
                    None => Response::Busy,
                    Some(place) => match start(synth, place, voice, text, rate, pitch, peer) {
                        Ok(handle) => Response::Speaking { handle },
                        Err(e) => {
                            return Reply::error(ErrorCode::Io, format!("no speech pipe: {e}"));
                        }
                    },
                },
            },
        };
        Reply::Speech(r.encode())
    }
}

/// Starts the thread of one utterance and gives `peer` its pipe.
fn start(
    synth: Arc<dyn Synthesizer>,
    place: Place,
    voice: String,
    text: String,
    rate: u32,
    pitch: u32,
    peer: RawHandle,
) -> std::io::Result<u64> {
    let (mine, theirs) = SeqPacket::pair()?;
    std::thread::Builder::new()
        .name("speech".into())
        .spawn(move || {
            run(
                &*synth,
                &Utterance {
                    voice: &voice,
                    text: &text,
                    rate: f64::from(rate.clamp(RATE.0, RATE.1)) / 100.0,
                    pitch: f64::from(pitch.clamp(PITCH.0, PITCH.1)) / 100.0,
                },
                &mine,
                &place.package,
            );
        })?;
    // Last: a handle given to the peer cannot be taken back. When it fails,
    // the pipe closes and the thread ends.
    Ok(theirs.duplicate_into(peer, false)? as u64)
}

/// Synthesizes one utterance into its pipe.
fn run(synth: &dyn Synthesizer, u: &Utterance, pipe: &SeqPacket, package: &str) {
    let mut open = true;
    // The app sends nothing: its end is open or closed.
    let gone = || pipe.has_message().is_err();
    let r = synth.speak(u, &gone, &mut |f| {
        open = open && pipe.send(&f.encode(), How::Block).is_ok();
        open
    });
    if gone() {
        // Stopped: whatever became of it is no failure.
        return;
    }
    let last = match r {
        Ok(()) => Frame::End,
        Err(Failed(code)) => {
            warn!(
                "speech_failed",
                package = package,
                hresult = format!("{code:#010x}")
            );
            Frame::Error
        }
    };
    if open {
        let _ = pipe.send(&last.encode(), How::Block);
    }
}

/// Where the sound is in a WAV file, from its first bytes.
#[derive(Debug, PartialEq, Eq)]
struct Wav {
    rate: u32,
    channels: u8,
    /// Offset and length of the sound.
    data: usize,
    len: usize,
}

/// Reads a WAV header; `None` for anything but 16-bit PCM in one or two
/// channels.
fn wav(b: &[u8]) -> Option<Wav> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?));
    let u32_at = |i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    if b.get(..4)? != b"RIFF" || b.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut at = 12usize;
    let mut format = None;
    loop {
        let id = b.get(at..at + 4)?;
        let len = u32_at(at + 4)? as usize;
        let body = at + 8;
        if id == b"fmt " {
            // PCM, or the extensible form of it.
            if !matches!(u16_at(body)?, 1 | 0xFFFE) || u16_at(body + 14)? != 16 {
                return None;
            }
            let channels = u16_at(body + 2)?;
            if !(1..=2).contains(&channels) {
                return None;
            }
            format = Some((u32_at(body + 4)?, channels as u8));
        } else if id == b"data" {
            let (rate, channels) = format?;
            return Some(Wav {
                rate,
                channels,
                data: body,
                len,
            });
        }
        // Chunks are padded to an even length.
        at = body.checked_add(len)?.checked_add(len & 1)?;
    }
}

/// The sound frame of a time in 100 ns units.
fn frame_at(ticks: i64, rate: u32) -> u32 {
    u32::try_from(i128::from(ticks.max(0)) * i128::from(rate) / 10_000_000).unwrap_or(u32::MAX)
}

/// `--speech`: this process is one of [`helper::Helpers`], with Windows'
/// voices. The exit code.
pub(crate) fn run_helper() -> i32 {
    crate::winrt::keep();
    helper::serve(&win::Windows)
}

/// Windows' speech synthesizer. Only a helper process uses it, and tests.
mod win {
    use windows::Foundation::TimeSpan;
    use windows::Media::Core::{SpeechCue, TimedMetadataKind};
    use windows::Media::SpeechSynthesis::{
        SpeechAppendedSilence, SpeechSynthesisStream, SpeechSynthesizer, VoiceInformation,
    };
    use windows::Storage::Streams::{DataReader, InputStreamOptions};
    use windows::core::{Error, HSTRING, Interface, Result};

    use super::*;
    use crate::winrt;

    pub struct Windows;

    /// How much of the stream is read at once.
    const CHUNK: u32 = 64 * 1024;

    impl From<Error> for Failed {
        fn from(e: Error) -> Self {
            Self(e.code().0)
        }
    }

    fn installed() -> Result<Vec<VoiceInformation>> {
        Ok(SpeechSynthesizer::AllVoices()?.into_iter().collect())
    }

    /// The words, by the sound frame they begin at. A missing one is not a
    /// failure: the speech is heard without it.
    fn ranges(stream: &SpeechSynthesisStream, rate: u32) -> Result<Vec<Frame>> {
        let mut out = Vec::new();
        for track in stream.TimedMetadataTracks()? {
            if track.TimedMetadataKind()? != TimedMetadataKind::Speech
                || track.Id()? != "SpeechWord"
            {
                continue;
            }
            for cue in track.Cues()? {
                let cue: SpeechCue = cue.cast()?;
                let TimeSpan { Duration: at } = cue.StartTime()?;
                let start = cue.StartPositionInInput()?.Value()?;
                // Windows gives the last unit; Android the one after it.
                let end = cue.EndPositionInInput()?.Value()?;
                if let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(end)) {
                    out.push(Frame::Range {
                        frame: frame_at(at, rate),
                        start,
                        end: end + 1,
                    });
                }
            }
        }
        Ok(out)
    }

    fn synthesize(u: &Utterance, gone: &dyn Fn() -> bool) -> Result<SpeechSynthesisStream> {
        let s = SpeechSynthesizer::new()?;
        for v in installed()? {
            if v.Id()?.to_string_lossy() == u.voice {
                s.SetVoice(&v)?;
            }
        }
        // The voice may have been removed since it was looked up; Windows'
        // default would speak another language.
        if s.Voice()?.Id()?.to_string_lossy() != u.voice {
            return Err(Error::from_hresult(
                ::windows::Win32::Foundation::ERROR_NOT_FOUND.to_hresult(),
            ));
        }
        let o = s.Options()?;
        o.SetSpeakingRate(u.rate)?;
        o.SetAudioPitch(u.pitch)?;
        o.SetIncludeWordBoundaryMetadata(true)?;
        // The next utterance follows as it does on a phone, not after
        // Windows' pause of a second.
        o.SetAppendedSilence(SpeechAppendedSilence::Min)?;
        winrt::join_unless(
            s.SynthesizeTextToStreamAsync(&HSTRING::from(u.text))?,
            LIMIT,
            gone,
        )
    }

    impl Synthesizer for Windows {
        fn voices(&self) -> std::result::Result<(String, Vec<Voice>), Failed> {
            winrt::apartment();
            let mut voices = Vec::new();
            for v in installed()? {
                voices.push(Voice {
                    id: v.Id()?.to_string_lossy(),
                    name: v.DisplayName()?.to_string_lossy(),
                    language: v.Language()?.to_string_lossy(),
                });
            }
            // It fails when there is no voice.
            let default = SpeechSynthesizer::DefaultVoice()
                .and_then(|v| v.Id())
                .map(|id| id.to_string_lossy())
                .unwrap_or_default();
            Ok((default, voices))
        }

        fn speak(
            &self,
            u: &Utterance,
            gone: &dyn Fn() -> bool,
            out: &mut dyn FnMut(Frame) -> bool,
        ) -> std::result::Result<(), Failed> {
            winrt::apartment();
            let stream = synthesize(u, gone)?;
            let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
            reader.SetInputStreamOptions(InputStreamOptions::Partial)?;
            let mut buf = Vec::new();
            let mut next = || -> Result<Vec<u8>> {
                let n = winrt::join_load(reader.LoadAsync(CHUNK)?, LIMIT)?;
                buf.resize(n as usize, 0);
                reader.ReadBytes(&mut buf)?;
                Ok(buf.clone())
            };
            let first = next()?;
            let Some(w) = wav(&first) else {
                return Err(Failed(
                    ::windows::Win32::Foundation::ERROR_UNSUPPORTED_TYPE
                        .to_hresult()
                        .0,
                ));
            };
            let format = Frame::Format {
                rate: w.rate,
                channels: w.channels,
            };
            if !out(format) {
                return Ok(());
            }
            match ranges(&stream, w.rate) {
                Ok(r) => {
                    for f in r {
                        if !out(f) {
                            return Ok(());
                        }
                    }
                }
                Err(e) => warn!(
                    "speech_ranges_failed",
                    hresult = format!("{:#010x}", e.code().0)
                ),
            }
            let mut left = w.len;
            let mut pending = first.get(w.data..).unwrap_or_default().to_vec();
            while left > 0 {
                if pending.len() < MAX_AUDIO.min(left) {
                    let more = next()?;
                    if !more.is_empty() {
                        pending.extend(more);
                        continue;
                    }
                    if pending.is_empty() {
                        break;
                    }
                }
                let n = MAX_AUDIO.min(left).min(pending.len());
                left -= n;
                if !out(Frame::Audio(pending.drain(..n).collect())) {
                    return Ok(());
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn caller(package: &str) -> Caller {
        Caller {
            uid: 10_001,
            package: package.into(),
            pid: 0,
        }
    }

    /// Speaks as much sound as the text has units; "fail" fails and "slow"
    /// has nothing until nobody listens.
    struct Fake(Vec<Voice>);

    impl Synthesizer for Fake {
        fn voices(&self) -> Result<(String, Vec<Voice>), Failed> {
            let first = self.0.first().map(|v| v.id.clone()).unwrap_or_default();
            Ok((first, self.0.clone()))
        }
        fn speak(
            &self,
            u: &Utterance,
            gone: &dyn Fn() -> bool,
            out: &mut dyn FnMut(Frame) -> bool,
        ) -> Result<(), Failed> {
            if u.text == "fail" {
                return Err(Failed(5));
            }
            let t = Instant::now();
            while u.text == "slow" && !gone() && t.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(5));
            }
            out(Frame::Format {
                rate: 16_000,
                channels: 1,
            });
            for _ in 0..u.text.len() {
                if !out(Frame::Audio(vec![0; MAX_AUDIO])) {
                    break;
                }
            }
            Ok(())
        }
    }

    fn voices(ids: &[&str]) -> Vec<Voice> {
        ids.iter()
            .map(|id| Voice {
                id: (*id).into(),
                name: format!("Voice {id}"),
                language: "en-US".into(),
            })
            .collect()
    }

    fn speak(voice: &str, text: &str) -> Request {
        Request::Speak {
            voice: voice.into(),
            text: text.into(),
            rate: 100,
            pitch: 100,
        }
    }

    fn ask(s: &SpeechService, package: &str, r: Request) -> Response {
        // SAFETY: GetCurrentProcess is a pseudo handle, always valid.
        let me = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
        match s.answer(&caller(package), r, me.0) {
            Reply::Speech(b) => Response::decode(b.expose()).unwrap(),
            other => panic!("{other:?}"),
        }
    }

    fn pipe(r: Response) -> SeqPacket {
        let Response::Speaking { handle } = r else {
            panic!("not speaking: {r:?}");
        };
        // SAFETY: duplicated into this process for this test alone.
        let h = unsafe { std::os::windows::io::FromRawHandle::from_raw_handle(handle as *mut _) };
        SeqPacket::from_handle(h).unwrap()
    }

    fn frames(p: &SeqPacket) -> Vec<Frame> {
        let mut out = Vec::new();
        loop {
            let f = Frame::decode(&p.recv(Some(Duration::from_secs(60))).unwrap()).unwrap();
            let last = matches!(f, Frame::End | Frame::Error);
            out.push(f);
            if last {
                return out;
            }
        }
    }

    #[test]
    fn none_one_and_several_voices() {
        for ids in [&[][..], &["a"], &["a", "b", "c"]] {
            let s = SpeechService::with_synthesizer(Arc::new(Fake(voices(ids))));
            assert_eq!(
                ask(&s, "p", Request::Voices),
                Response::Voices {
                    default: ids.first().copied().unwrap_or_default().into(),
                    voices: voices(ids),
                }
            );
            assert_eq!(ask(&s, "p", speak("other", "x")), Response::NoVoice);
            for id in ids {
                let f = frames(&pipe(ask(&s, "p", speak(id, "abc"))));
                assert_eq!(f.len(), 1 + 3 + 1);
                assert_eq!(f.last(), Some(&Frame::End));
            }
        }
    }

    #[test]
    fn failures_and_limits() {
        let s = SpeechService::with_synthesizer(Arc::new(Fake(voices(&["a"]))));
        assert_eq!(
            frames(&pipe(ask(&s, "p", speak("a", "fail")))),
            [Frame::Error]
        );
        // Units, not bytes: 4000 Hebrew letters are allowed.
        let long = "\u{5d0}".repeat(MAX_TEXT);
        drop(pipe(ask(&s, "q", speak("a", &long))));
        let r = s.answer(
            &caller("q"),
            speak("a", &format!("{long}a")),
            std::ptr::null_mut(),
        );
        assert!(
            matches!(
                r,
                Reply::Error {
                    code: ErrorCode::Invalid,
                    ..
                }
            ),
            "{r:?}"
        );
    }

    /// An app that does not read keeps only its own places, and closing a
    /// pipe gives the place back.
    #[test]
    fn one_app_does_not_hold_up_another() {
        let s = SpeechService::with_synthesizer(Arc::new(Fake(voices(&["a"]))));
        let long = "x".repeat(200);
        let held: Vec<_> = (0..PER_APP)
            .map(|_| pipe(ask(&s, "p", speak("a", &long))))
            .collect();
        assert_eq!(ask(&s, "p", speak("a", "x")), Response::Busy);
        assert_eq!(
            frames(&pipe(ask(&s, "other", speak("a", "x")))).last(),
            Some(&Frame::End)
        );
        drop(held);
        let t = Instant::now();
        while matches!(ask(&s, "p", speak("a", "x")), Response::Busy) {
            assert!(t.elapsed() < Duration::from_secs(20), "places not returned");
            std::thread::sleep(Duration::from_millis(20));
        }
        let t = Instant::now();
        while !s.running.lock().unwrap().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(20), "a place is kept");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_until_none_runs(s: &SpeechService, limit: Duration) {
        let t = Instant::now();
        while !s.running.lock().unwrap().is_empty() {
            assert!(t.elapsed() < limit, "a place is kept");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// An utterance stopped while it is still being synthesized gives its
    /// place back at once, not when the synthesis would have ended.
    #[test]
    fn a_stop_ends_a_synthesis_that_has_no_sound_yet() {
        let s = SpeechService::with_synthesizer(Arc::new(Fake(voices(&["a"]))));
        for _ in 0..3 {
            let held: Vec<_> = (0..PER_APP)
                .map(|_| pipe(ask(&s, "p", speak("a", "slow"))))
                .collect();
            assert_eq!(ask(&s, "p", speak("a", "x")), Response::Busy);
            drop(held);
            wait_until_none_runs(&s, Duration::from_secs(20));
        }
    }

    /// The same with Windows, into memory: a long text costs it far more
    /// than the time a stopped one keeps its place.
    #[test]
    fn a_stop_cancels_windows() {
        let s = SpeechService::with_synthesizer(Arc::new(win::Windows));
        let Response::Voices { voices, .. } = ask(&s, "p", Request::Voices) else {
            panic!("no list");
        };
        let Some(v) = voices.first() else {
            println!("no voice");
            return;
        };
        let long = "one two ".repeat(MAX_TEXT / 8);
        let t = Instant::now();
        let p = pipe(ask(&s, "p", speak(&v.id, &long)));
        p.recv(Some(Duration::from_secs(60))).unwrap();
        let whole = t.elapsed();
        drop(p);
        wait_until_none_runs(&s, Duration::from_secs(20));
        let t = Instant::now();
        drop(pipe(ask(&s, "p", speak(&v.id, &long))));
        wait_until_none_runs(&s, Duration::from_secs(20));
        println!("whole {whole:?}, stopped {:?}", t.elapsed());
    }

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = id.to_vec();
        b.extend((body.len() as u32).to_le_bytes());
        b.extend(body);
        if body.len() % 2 == 1 {
            b.push(0);
        }
        b
    }

    fn file(tag: u16, channels: u16, bits: u16, extra: &[u8]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend(tag.to_le_bytes());
        f.extend(channels.to_le_bytes());
        f.extend(16_000u32.to_le_bytes());
        f.extend([0; 6]);
        f.extend(bits.to_le_bytes());
        let mut b = b"RIFF\0\0\0\0WAVE".to_vec();
        b.extend(chunk(b"fmt ", &f));
        b.extend(extra);
        b.extend(chunk(b"data", &[1, 2, 3, 4]));
        b
    }

    #[test]
    fn wav_headers() {
        let b = file(1, 1, 16, &[]);
        assert_eq!(
            wav(&b),
            Some(Wav {
                rate: 16_000,
                channels: 1,
                data: 44,
                len: 4
            })
        );
        for n in 0..44 {
            assert_eq!(wav(&b[..n]), None, "{n} bytes");
        }
        // An odd chunk before the sound is padded.
        assert_eq!(
            wav(&file(0xFFFE, 2, 16, &chunk(b"LIST", b"abc")))
                .unwrap()
                .data,
            56
        );
        assert_eq!(wav(&file(3, 1, 32, &[])), None);
        assert_eq!(wav(&file(1, 1, 8, &[])), None);
        assert_eq!(wav(&file(1, 6, 16, &[])), None);
        assert_eq!(wav(b"not a wave file, whatever it is"), None);
    }

    #[test]
    fn frames_of_times() {
        assert_eq!(frame_at(0, 16_000), 0);
        assert_eq!(frame_at(-5, 16_000), 0);
        assert_eq!(frame_at(1_010_000, 16_000), 1616);
        assert_eq!(frame_at(i64::MAX, 48_000), u32::MAX);
    }

    /// Windows itself, into memory (nothing is heard): whatever voices this
    /// PC has, each speaks its request; a PC without voices has none.
    #[test]
    fn windows_voices_speak() {
        let s = SpeechService::with_synthesizer(Arc::new(win::Windows));
        let Response::Voices { default, voices } = ask(&s, "p", Request::Voices) else {
            panic!("no list");
        };
        println!("{} voices, default {default:?}", voices.len());
        assert_eq!(voices.is_empty(), default.is_empty());
        for v in &voices {
            println!("  {v:?}");
            assert!(!v.name.is_empty() && !v.language.is_empty(), "{v:?}");
            let t = Instant::now();
            let f = frames(&pipe(ask(&s, "p", speak(&v.id, "One two 3."))));
            let Frame::Format { rate, channels } = f[0] else {
                panic!("{:?}", f[0]);
            };
            assert_eq!(f.last(), Some(&Frame::End));
            let bytes: usize = f
                .iter()
                .map(|f| match f {
                    Frame::Audio(b) => {
                        assert!(b.len() <= MAX_AUDIO && b.len() % 2 == 0);
                        b.len()
                    }
                    _ => 0,
                })
                .sum();
            let words: Vec<_> = f
                .iter()
                .filter_map(|f| match f {
                    Frame::Range { frame, start, end } => Some((*frame, *start, *end)),
                    _ => None,
                })
                .collect();
            let total = (bytes / 2 / usize::from(channels)) as u32;
            println!(
                "    {rate} Hz, {total} frames, {words:?}, {} ms",
                t.elapsed().as_millis()
            );
            assert!(total > rate / 4, "too short");
            for w in &words {
                assert!(w.0 <= total && w.1 < w.2 && w.2 <= 10, "{w:?}");
            }
            // Nothing to say: a format and no sound, not a failure.
            let blank = frames(&pipe(ask(&s, "p", speak(&v.id, " "))));
            assert!(matches!(blank[0], Frame::Format { .. }));
            assert_eq!(blank.last(), Some(&Frame::End));
            // Faster is shorter.
            let fast = frames(&pipe(ask(
                &s,
                "p",
                Request::Speak {
                    voice: v.id.clone(),
                    text: "One two 3.".into(),
                    rate: 300,
                    pitch: 150,
                },
            )));
            let fast: usize = fast
                .iter()
                .map(|f| if let Frame::Audio(b) = f { b.len() } else { 0 })
                .sum();
            assert!(fast < bytes, "{fast} and {bytes}");
        }
    }
}
