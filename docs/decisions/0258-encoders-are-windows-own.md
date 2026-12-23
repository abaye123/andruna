# 0258 - MediaCodec's encoders are Windows' own, MediaMuxer is Andruna's

**Status:** accepted, 2026-12-23 (the maintainer chose video and sound
encoding with Windows' encoders on 2026-12-22)

## Context
MediaCodecList listed no encoders (ADR 0150), so apps that shorten a video,
send a recorded message or make a clip failed with "no codec". Windows has
an H.264 and an AAC encoder as synchronous Media Foundation transforms on
every PC with its media features.

## Decision
- **`c2.andruna.avc.encoder` and `c2.andruna.aac.encoder`** run Windows'
  transforms behind the queues the decoders have
  (`crates/andruna-media/src/encoder.rs`). They are listed only when the
  transform can be made on this PC.
- **The stream is what Android's encoders give:** the output format with
  `csd-0` and `csd-1`, one buffer flagged `CODEC_CONFIG` with the same
  bytes, then the frames, in the order they went in (no B frames). The
  parameter sets Windows repeats before each key frame are removed.
- **What Windows does not take is refused, not converted.** `configure`
  fails for an odd size, more than 4096x2304, AAC at another rate than
  44.1 or 48 kHz, or more than two channels, and the capabilities say so.
  An AAC stream at another rate than the app asked for would play at the
  wrong speed in a file whose header the app writes itself. The one value
  that is rounded is the AAC bit rate, which the output format reports.
- Raw video goes in as NV12 or I420 byte buffers or through
  `getInputImage`; `getOutputImage` works for decoders as well.
  `setParameters` takes a key frame request and a new bit rate.
- The NDK's `AMediaCodec` has the same encoders.
- **`MediaMuxer` is written in `crates/andruna-media/src/mux.rs`**, not
  Windows' sink writer: that takes no decoding order, drops the times of
  the app's samples to its own and owns the file. The host returns writes
  at offsets, and guest code does them on the app's own descriptor. MP4 and
  3GPP files with AVC, HEVC, AAC and AMR tracks, B frames, edit lists,
  rotation and location. `libmediandk`'s `AMediaMuxer` is the same.
- **A file is a movie only after `stop`.** Until then it has no `moov`, as
  on Android. (Recordings of `MediaRecorder` are fragmented, ADR 0235.)
- WebM, HEIF and Ogg output, and `AMediaMuxer_append`, are refused.

## Consequences
- An input surface (`createInputSurface`), which camera and OpenGL
  recorders use, still fails, and `COLOR_FormatSurface` is not among an
  encoder's colour formats. It is the next step.
- Encoding is on the processor. HEVC, VP8, VP9, AV1, Opus, AMR and FLAC
  have no encoder here. Both are in docs/plan/quality-debt.md.
- Tests encode pictures and a tone and decode them again
  (`crates/andruna-media/tests/encoder.rs`), and an app does the same in a
  guest (`tests/media-codec-app`). Files of the muxer are read back by the
  extractor, sample by sample, there and in `tests/native-app`.
