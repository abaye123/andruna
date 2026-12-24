# 0198 - The NDK's media library and the other missing public libraries

**Status:** proposed, 2026-12-11

## Context
An app's native library that needs a public library Andruna does not ship
does not load, so the app does not start (ADR 0112). A browser built on
Chromium failed this way: its linker's `android_dlopen_ext` with a reserved
address was refused, and its library needs `libmediandk.so`. Missing were
libmediandk, libsync, libamidi, libcamera2ndk, libneuralnetworks, libOpenMAXAL,
libRS, libvulkan and parts of libandroid.

## Decision
- **libmediandk is AOSP's where AOSP's code stands alone.** AMediaFormat,
  AMediaCodecInfo, AMediaCodecStore and the codec capabilities are built
  from `frameworks/av` (pinned in `aosp/framework/sources.toml`) unmodified.
  AMediaCodec, AMediaExtractor and AMediaDataSource are Andruna's, on the
  host decoders and extractors the Java classes use (ADR 0150); AOSP's
  need a codec service and Codec2. AImageReader and AImage are Andruna's on
  libandroid_runtime's image queues (ADR 0156), so a decoder or the CPU
  draws into their window; EGL, which needs graphic buffers, cannot.
  Amended 2026-12-24 (ADR 0278): AImageReader is on libgui's queues, EGL can
  draw into it, and images have their hardware buffers.
- **What is not there fails with the NDK's own errors.** Encoders are not
  found (null); secure decoding, persistent input surfaces, graphic buffers
  of images (ADR 0278: supported) and muxer tracks are
  `AMEDIA_ERROR_UNSUPPORTED`; no DRM scheme is
  supported, and no AMediaDrm or AMediaCrypto is made.
- **Every public symbol exists.** The library is linked with AOSP's
  `libmediandk.map.txt`, and a name of the list without a definition fails the
  link. `crates/andruna-linker/tests/ndk_symbols.rs` checks the shipped file.
- **libsync is AOSP's.** **libamidi answers as a device without MIDI**:
  there is no MIDI service, so no MidiDevice exists to open, and every function
  refuses its argument. An app that asks for the feature gets the same answer
  from Java.
- **libandroid gains** ASharedMemory, AObb and AStorageManager (AOSP's), the
  networking functions (on NetworkUtils' natives, so that Java and native code
  see one network), and AThermal, APerformanceHint and ASystemHealth as on a
  device whose HALs are absent: status none, headroom unknown, no hint
  session.
- **`android_dlopen_ext` takes all of bionic's public flags**: a reserved
  address (and as a hint), writing and using shared RELRO pages, a library
  descriptor with an offset, force load and a namespace, with bionic's checks
  and messages. Windows maps files at 64 KiB steps, so a library that
  cannot be mapped at its place in the reservation is copied there.
  One deviation: libart's forced loads of oat files into its own reservation are
  refused, and ART maps them itself.
- **ClassLoaderFactory makes the namespace.** It calls the function libart.so
  exports (libnativeloader is part of it), so an app's class loader has its
  namespace, with its permitted paths and sharing, from the start, as on
  Android. Before, the first library made it, without both.
- **Not built:** libcamera2ndk, libneuralnetworks, libOpenMAXAL, libRS and
  libwebviewchromium_plat_support (each is a subsystem), and libvulkan
  (ADR 0121: apps fall back to GLES). They stay "library not found".
  Amended 2026-12-18: libRS is built since ADR 0222 (RenderScript on the
  CPU reference driver, without a script compiler).
  Amended 2026-12-24: libcamera2ndk is built, as follows.
- **libcamera2ndk lists no camera.** Andruna's cameras have hardware level
  LEGACY (ADR 0156), and `NdkCameraManager.h` says that the list may be
  shorter than CameraManager's because the NDK "does not support some legacy
  camera hardware". An app that has a camera path in Java or none at all
  then starts and takes it, where the missing library kept it from starting.
  So the manager works, its callbacks are never called, and what needs a
  camera (characteristics by id, devices, requests, sessions) refuses its
  argument. What an app makes without one works: outputs, targets and
  `ACameraMetadata_fromCameraMetadata`, on a copy of the Java object's
  buffer, with the stream lists filtered as AOSP's code does (no input
  streams, BLOB as `AIMAGE_FORMAT_JPEG`). The source is Andruna's
  (`aosp/guest/media/camera2ndk.cpp`), against AOSP's headers and symbol
  list; AOSP's needs the camera service.

## Consequences
- An app that links to libmediandk starts, and decodes with the PC's decoders.
- On x64, arm64 code calls `AMediaCodec_setAsyncNotifyCallback`, which takes a
  structure by value, through an override of the translator; the loader passes
  it the address when it loads libmediandk.
- The codec's state machine exists twice (Java's natives and the NDK's); see
  `docs/plan/quality-debt.md`.
- Tests: `tests/native-app` (formats, 30 frames into memory and into an
  AImageReader, audio in callback mode from a custom data source, codec
  information, the refusals, a library by descriptor and offset and into a
  reserved address), extracted, mapped from the APK, from an ABI split and as
  arm64 code; `crates/andruna-linker/tests/guest` for the flags on bionic;
  `tests/camera-ndk-app` for libcamera2ndk beside CameraManager.
