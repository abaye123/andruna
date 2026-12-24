# 0150 - MediaCodec, MediaExtractor and MediaPlayer on Media Foundation

**Status:** proposed, 2026-12-03

## Context
MediaPlayer decoded whole sound files on the host (ADR 0114): no video,
no streaming, no network sources, and no MediaCodec, MediaExtractor or
MediaCodecList for the apps (players, games with video, chat apps) that
decode themselves. Android's codecs live in the media server; Andruna has
none, and Windows has Media Foundation's source readers and decoder
transforms (H.264, HEVC, VP9 and AV1 where the PC has them, AAC, MP3,
FLAC, AC-3) plus the in-process Opus and Vorbis decoders of ADR 0126.

## Decision
- andruna-media gets an extractor and decoders behind weak host functions
  (`aosp/guest/media/andruna_codec.h`, `src/host_codec.rs`), used by
  libmedia_jni.so's MediaExtractor, MediaCodec, MediaCodecList and
  MediaPlayer natives (`aosp/guest/jni/media_*.cpp`). Formats cross the
  boundary as a flat key/type/value list (MediaFormat's keys and types).
- **Data stays the app's.** The extractor never opens a file itself: Media
  Foundation's reads become requests (`ANDRUNA_MEDIA_READ`) that the guest
  serves from the app's source on the calling thread (a file descriptor,
  a path, a MediaDataSource, or http(s) through the app's own java.net
  with its headers), so content URIs, assets and the app's network stack
  work as on Android and nothing is read ahead beyond 64 KiB.
- **Extractor output is Android's.** AVC's csd-0/csd-1 are the SPS and PPS
  with start codes, AAC's csd-0 the AudioSpecificConfig (ADTS headers
  removed, one frame per sample), MP3 one frame per sample, FLAC's csd-0
  the STREAMINFO, Vorbis and Opus csd as Android's Ogg extractor gives
  them (Ogg demuxed in the process, ADR 0126).
- **Decoders.** Media Foundation's synchronous decoder transforms, found
  with MFTEnumEx, and the in-process Opus, Vorbis and raw PCM decoders.
  Each runs on a worker thread of its own in the MTA; guest threads never
  call COM. Video comes out as NV12 (COLOR_FormatYUV420SemiPlanar, with
  stride, slice-height and crop), sound as 16-bit PCM. Names are
  `c2.andruna.<codec>.decoder`.
- **MediaCodecList is what the PC can do.** The list is probed once per
  process: a type is listed only when a transform for it is registered
  and can be activated in the process (Opus, Vorbis and raw PCM always).
  Profiles and size limits come from a table per type, not from the
  transform (quality debt). Encoders: ADR 0258.
- **Failure as Android's.** `createDecoderByType` for a type with no
  decoder throws IllegalArgumentException (NAME_NOT_FOUND), as the AOSP
  code at the pinned tag does (the documentation says IOException; the
  code throws IOException only when a listed codec cannot be made).
  Encoders, secure decoding, the block model and input surfaces fail as on
  a device without them.
- **Video to a Surface** is converted from NV12 to RGBA on the host and
  copied into the window's buffer through ANativeWindow_lock (the child
  surface path of ADR 0120); zero-copy is quality debt.
- **MediaPlayer** is a thread over the extractor and decoders: samples are
  read as the decoders need them, sound goes to a host output stream, and
  pictures are drawn when the sound's clock (or the wall clock without
  sound) reaches them; late pictures are dropped. This replaces ADR 0114's
  whole-file decode for MediaPlayer; SoundPool keeps decoding whole sounds,
  as Android's does.

## Consequences
- Apps decode and play audio and video with Android's APIs; a PC without
  a decoder (for example HEVC without its Windows extension) lists none
  and fails the way a device without it does.
- Host tests generate their clips with Windows' own encoders (H.264, AAC,
  through the sink writer) and tone files, so no third-party media is
  checked in.
- Quality debt (docs/plan/quality-debt.md): the copy to the Surface, no
  hardware or asynchronous transforms, no encoders or MediaRecorder, no
  Image API, no NDK AMediaCodec, approximate Ogg seek, the render time of
  releaseOutputBuffer ignored, MediaPlayer's empty track list, profile
  tables instead of asking the transforms.

**Amended 2026-12-23:** VP8, VP9 and AV1 no longer depend on Windows'
extensions (ADR 0257).

**Amended 2026-12-23:** MediaPlayer's calls answer in every state as
Android's do. `start`, `pause`, `stop` and `seekTo` before the player is
prepared throw nothing; the app hears of them through `MEDIA_ERROR`
(-38, 0). The player itself stays usable after such a call, where
Android's needs a `reset`. While a player prepares, its source is read
without the player's lock, so the other calls return at once, and a
`reset` or `release` does not wait for a slow source: what that prepare
has opened is closed when the source answers. `setNextMediaPlayer` starts
the other player at the end of the first.

**Amended 2026-12-23:** MediaPlayer takes `PlaybackParams`. The sound plays
at the speed and pitch in its output stream (ADR 0114), whose position the
pictures follow; pictures alone follow the wall clock at the speed. As on
Android a speed other than 0 starts a prepared player, 0 pauses it, the
speed reads as 0 while nothing plays, `start` resumes at the speed there
was, and `reset` returns to the normal one. Before a data source and after
`stop` the calls throw IllegalStateException.
