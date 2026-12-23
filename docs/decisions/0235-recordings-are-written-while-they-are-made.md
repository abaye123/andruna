# 0235 - Recordings are written while they are made

**Status:** proposed, 2026-12-23

## Context
MediaRecorder (ADR 0176) built the whole file in host memory and wrote it
to the app's descriptor at `stop`. A crash, or an app that ended without
`stop`, lost the recording; an hour at 128 kbit/s held 58 MB. On Android
the media server writes the file as it records, and ends it when the app
dies. An MPEG-4 file that is only written in order is no help here: its
index comes last, and without it nothing plays the file.

## Decision
- Media Foundation encodes into an elementary stream (ADTS AAC, raw
  AMR-NB). `andruna_media::recfile`, plain Rust without I/O, builds the
  app's file from it as writes at offsets; the guest takes them five times
  a second and does them on the app's descriptor.
- **While it grows an MPEG-4 or 3GPP file is a fragmented one**, a
  fragment per second and one at each pause. It is playable up to its last
  fragment at any time.
- **`stop` makes it an ordinary file:** a `moov` with every sample is
  appended, then one write turns a reserved 16-byte `free` box into the
  header of an `mdat` that covers the fragments. Apps that upload or parse
  the file see `ftyp`, `mdat`, `moov`. The file is complete before and
  after that write.
- ADTS and raw AMR files are the stream itself, only appended to, so they
  can also go to a pipe, as on Android.
- `reset` and `release` end the file of a recording not stopped.
- A write that fails (a full disk) is `MEDIA_RECORDER_ERROR_UNKNOWN` while
  recording, and `stop` throws.

## Consequences
- A process that is killed loses about the last 1.2 seconds. Windows keeps
  what was written; a power cut can lose more.
- Memory holds about a second of sound, and four bytes per frame for the
  index (0.7 MB an hour).
- The fragments' own headers stay in a finished file as unused bytes in
  `mdat`: about 0.3 KB for each second.
- `setMaxFileSize` counts the index too, so a file ends nearer its limit.
- Andruna writes the container itself in place of Windows' MPEG-4 sink.
  Unit tests read every sample back through the tables of finished and
  unfinished files, and decode both with Media Foundation.
