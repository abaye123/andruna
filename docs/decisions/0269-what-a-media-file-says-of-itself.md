# 0269 - What a media file says of itself, and its pictures

**Status:** accepted, 2026-12-24

## Context
`MediaMetadataRetriever` had no native half: its constructor failed with
UnsatisfiedLinkError. Players read titles and covers with it, galleries and
messengers the thumbnail, size and rotation of a video, and `ThumbnailUtils`
is built on it. The media index (ADR 0256) already reads titles, sizes and
times of files in Rust, with fixed limits for untrusted input.

## Decision
- **One reader of file metadata.** The index' reader moves from sysd to
  `crates/andruna-media/src/filemeta.rs` and also reads the other texts
  Android's extractors know (album artist, composer, disc, compilation, date,
  place), the number of pictures and the embedded cover. The index and the
  retriever cannot tell an app two different titles.
- **The extractor of ADR 0150 gives the rest:** tracks, types, duration,
  size, rotation, rates and colours, and the app's data source is read as
  `MediaExtractor` reads it, so a `MediaDataSource`, a descriptor and an
  http(s) address work the same (`crates/andruna-media/src/retriever.rs`,
  `aosp/guest/jni/media_retriever.cpp`).
- **Keys Android does not answer stay null.** So do those the file has
  nothing for; no value is made up. Texts are as the file has them: an ID3
  genre can be `(17)`.
- **A picture is decoded by the decoder MediaCodec has,** then turned by the
  file's rotation. The sync options decode one sample; `OPTION_CLOSEST` and
  the pictures by index decode from the sync sample before. A decoder is made
  for each picture and closed after it: an app that keeps a retriever open
  holds no decoder.
- **Exceptions and nulls are those of Android's JNI code.** Unreadable data is
  a RuntimeException with status 0x80000000, no picture is null.
- Still images (HEIF, AVIF) have no reader, so `METADATA_KEY_HAS_IMAGE` is
  null and `getImageAtIndex` fails as it does for a file without images.

## Consequences
- `ThumbnailUtils` makes thumbnails of videos and of songs with a cover.
- Pictures by index read all of the file's sample times each time, and many
  pictures in a row are decoded from the same sync sample again and again
  (docs/plan/quality-debt.md).
- Tests: `filemeta_tests.rs`, `retriever_tests.rs`, `tests/retriever.rs`
  (every picture of VP8, VP9 and AV1 files against a decode of the whole
  file) and an app in a guest (`tests/media-metadata-app`).
