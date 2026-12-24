# andruna-media

Audio for guest code on WASAPI ([ADR 0114](../../docs/decisions/0114-audio-on-wasapi-in-the-app-process.md)):
the host side of Android's audio output in the app process.

## Pieces

- `src/stream.rs`: one Android stream on one WASAPI shared-mode stream
  (output, capture, loopback): a ring buffer between the guest's writer or
  reader and an event-driven render or capture thread (MMCSS "Pro
  Audio"); start, pause, stop (output: plays what is queued), flush,
  positions and `CLOCK_MONOTONIC` time stamps from `IAudioClock`,
  underruns; low-latency streams keep one engine period in the endpoint
  buffer and ask the writer for the next one when the endpoint needs it.
  Streams follow the default endpoint or report a disconnection.
- `src/wasapi.rs`: the WASAPI and MMDevice calls (every `unsafe` of the
  audio paths): clients, formats, endpoint properties and volume, the
  session's name and volume, endpoint notifications.
- `src/devices.rs`: endpoints in Android's terms (kind from form factor and
  bus, ids stable across processes), queried on one COM worker thread.
- `src/format.rs`: Android's PCM encodings to and from float, channel
  mapping and gain.
- `src/decode.rs`: whole sound files to 16-bit PCM with Media Foundation.
- `src/host.rs`: the host functions guest code calls, declared in
  `aosp/guest/media/andruna_audio.h`; andruna-app registers them with
  `andruna_media::register()`.
- `src/analysis.rs`: loopback capture and signal measures for tests.
- MediaExtractor, MediaCodec and MediaCodecList on Media Foundation
  ([ADR 0150](../../docs/decisions/0150-media-codec-on-media-foundation.md)):
  `src/extractor.rs` (source reader demuxing, Ogg in the process, reads
  served by the guest through `src/pump.rs`), `src/codec.rs` (decoders on
  worker threads, `src/worker.rs`), `src/codecs.rs` (the codec list),
  `src/mtype.rs` (media types and codec-specific data), `src/mformat.rs`
  (MediaFormat's flat form), `src/yuv.rs` (NV12 to RGBA for Surfaces),
  `src/host_codec.rs` (their host functions, declared in
  `aosp/guest/media/andruna_codec.h`) and `src/synth.rs` (test clips made
  with Windows' encoders).
- MediaMetadataRetriever
  ([ADR 0269](../../docs/decisions/0269-what-a-media-file-says-of-itself.md)):
  `src/filemeta.rs` (titles, covers, sizes and times of a file, also for
  sysd's media index) and `src/retriever.rs` (Android's keys, and pictures by
  time and by index).
- `src/bin/andruna-audio.rs`: the streams from the command line.

The guest side is in `aosp/guest`: `jni/audio_wasapi.cpp` (AudioTrack,
AudioSystem, ToneGenerator), `media/aaudio.cpp` (`libaaudio.so`),
`media/opensles.cpp` (`libOpenSLES.so`), `jni/soundpool.cpp`, and
libmedia_jni.so's `jni/media_player.cpp`, `jni/media_codec.cpp`,
`jni/media_extractor.cpp`, `jni/media_retriever.cpp` and
`jni/media_common.cpp`.

## Tools

```
andruna-audio devices                      # the endpoints
andruna-audio tone --hz 440 --check        # play, and check by loopback
andruna-audio latency [--queue 1|2] [--normal]
andruna-audio record --ms 10000            # what the default output plays
andruna-audio capture --ms 500             # the default microphone's level
andruna-audio clip out.mp4                 # an H.264 and AAC test clip
```

`ANDRUNA_AUDIO_TRACE` prints each stream's format, period and buffer.

## Tests

```
cargo test -p andruna-media                                  # unit tests, WAV decode
cargo test -p andruna-sysd --test audio_appcontainer         # output from an AppContainer
cargo test -p andruna-sysd --test audio_app                  # the test APK, checked by loopback
cargo test -p andruna-media --test codec                     # extractor and decoders
cargo test -p andruna-sysd --test media_codec_app            # MediaCodec in the test APK
cargo test -p andruna-media --test retriever                 # texts and pictures of files
cargo test -p andruna-sysd --test media_metadata_app         # MediaMetadataRetriever in the test APK
```

They need an active audio output and skip without one unless
`ANDRUNA_REQUIRE_AUDIO=1`. They play short quiet tones on the default
output.
