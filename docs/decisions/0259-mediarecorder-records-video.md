# 0259 - MediaRecorder records video

**Status:** accepted, 2026-12-23 (the maintainer chose video recording from
the camera on 2026-12-22)

## Context
MediaRecorder recorded sound only (ADR 0176), and `CamcorderProfile` had no
profile, so camera apps could not make a video. Encoders with an input
surface exist now (ADR 0258).

## Decision
- **The video track is an encoder with an input surface in the app**, as
  MediaCodec's: H.264, and HEVC when a PC has an encoder for it. The sources
  are `SURFACE` (`getSurface`, or a persistent surface), which Camera2,
  CameraX and OpenGL apps draw into, and `CAMERA`, the legacy camera given
  with `setCamera`, whose preview frames are cropped to the video's shape and
  scaled to its size.
- **Pictures and sound go into one file that plays while it is written**
  (`crates/andruna-media/src/movie.rs`): MediaMuxer's writer with a fragment
  per second, which `stop` turns into an ordinary MPEG-4 or 3GPP file, as ADR
  0235 decided for sound. Rotation, location, the time and size limits and
  pauses work; what is drawn while paused is left out.
- **Sound is captured as before**, by sysd after the `RECORD_AUDIO` check. A
  recorder without an audio source opens no microphone. The camera is the
  app's own open one: recording asks for and opens nothing more.
- **`CamcorderProfile` and `EncoderProfiles` list the usual sizes among the
  camera's own** (QVGA, CIF, VGA, 480P, 720P, 1080P, 2160P, low and high),
  H.264 and AAC in MPEG-4, with the camera's rate up to 30. No time lapse and
  no high speed profiles.
- **What is not offered fails in `prepare` with IOException:** another
  encoder, a size the encoder does not take, `setCaptureRate`, WebM, and
  `CAMERA` without `setCamera`. `stop` throws when no picture came.

## Consequences
- The times of the pictures are the clock's and those of the sound its
  samples': where the microphone's clock and the PC's differ, a long
  recording drifts apart (quality debt).
- The legacy camera's video has the detail of its preview size at most.
- Tests: `crates/andruna-media/tests/recorder_video.rs` (sound and pictures,
  a file cut before `stop`, the limits), `tests/media-codec-app` (a surface,
  a pause, refusals) and `tests/camera-app` (a camera) in a guest.
