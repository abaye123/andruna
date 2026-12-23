# 0257 - VP8, VP9 and AV1 decoded in the process

**Status:** accepted by the maintainer, 2026-12-22 (bundled VP8, VP9 and
AV1; HEVC through Windows only).

## Context
MediaCodec lists the decoders Media Foundation has (ADR 0150). Those for
VP8, VP9 and AV1 are extensions of Windows' store: a PC without them, or
with the store blocked, plays no WebM, and apps that expect VP9, which every
Android device must decode, fail. HEVC has patent licences of its own.

## Decision
- andruna-media always decodes the three itself (`src/vdec.rs`), so they
  behave the same on every PC. H.264 and HEVC stay with Media Foundation;
  HEVC is listed only when Windows has it.
- Three decoders in Rust, permissively licensed (THIRD_PARTY_NOTICES):
  - `vp8-decoder` 0.1.3 (MIT or Apache-2.0, and BSD-3-Clause);
  - `vp9dec` 0.2.0 (MIT), 8 to 12 bits, a frame size limit;
  - `rav1d` (BSD-2-Clause), dav1d ported to Rust, at a pinned revision of its
    main branch. Its last release, 1.1.0, hung in our test of damaged
    streams, and its interface ends the process when the decoder panics.
    The revision has the interface in Rust. The next release replaces it.
- AV1 runs on the codec's own thread only. With threads of rav1d's own, a
  damaged stream ended the process; on ours a panic is caught and the codec
  reports an error.
- Release builds assemble rav1d's code for the processor (feature
  `video-asm`): `cargo xtask build --release` fetches NASM 3.02 for x64,
  checked by its SHA-256, into `.cache`; arm64 uses llvm-mingw's clang. NASM
  is a build tool and is not shipped. Other builds need neither.
- Pictures leave as 8-bit NV12, as from the other decoders: more bits are
  cut to 8, and other chroma layouts are reduced to 4:2:0. Sizes over
  8192x4352 are refused.

## Consequences
- 30 pictures of each of eight streams (odd sizes and 10 bits among them)
  are byte for byte those of FFmpeg, and 320 damaged streams end in
  pictures or an error (`crates/andruna-media/tests/video.rs`).
- Without the assembly AV1 is slow: 8 pictures a second of a noisy
  1920x1080 stream on one thread of the development PC, against 112 for VP9.
  CI prints the speed with it.
- The PC's video hardware is not used for the three, also where Windows
  could: more processor time and battery on large pictures.
- HDR streams are shown without tone mapping, so their colours are pale.
- `cargo deny` allows rav1d's repository as a source.
