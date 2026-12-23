# 0114 - Audio on WASAPI in the app process

**Status:** proposed, 2026-12-02

## Context
Until now the device had no audio output (ADR 0106). Phase 6 brings
Android's audio APIs to Windows: `AudioTrack` (Java and native), AAudio,
OpenSL ES, SoundPool, `ToneGenerator`, and the device queries of
`AudioManager`, with an output latency under 20 ms (05-performance.md).

On Android these are clients of audioserver (AudioFlinger and the audio
policy), reached through libaudioclient. Building audioserver would mean a
mixer, a policy engine and an audio HAL above Windows' own engine, which
already mixes, resamples, routes per endpoint and gives each app a volume.

Each app runs in its own AppContainer. Whether WASAPI works there had to
be measured: `crates/andruna-sysd/tests/audio_appcontainer.rs` plays a tone
from a contained process with only the runtime capability, and a loopback
capture outside the container hears it at the right frequency. Shared mode
output needs no capability and no broker.

## Decision
- **One WASAPI stream per Android stream, in the app process.** The crate
  `andruna-media` opens shared-mode streams on the default endpoint
  (`IAudioClient3`; the engine's smallest period when the client asks for
  low latency, Windows' own sample rate conversion otherwise), converts
  Android's PCM encodings and channel layouts to the engine's float
  format, and keeps a ring buffer between the guest's writer and an
  event-driven render thread in MMCSS's "Pro Audio" class. Guest threads
  never call COM.
- **A small host interface.** Guest code reaches the streams through the
  host functions of `aosp/guest/media/andruna_audio.h` (open, start,
  pause, stop, flush, write, read, wait, status, volume, buffer size,
  devices, master and session volume, decode), declared weak so the
  libraries load without the host. andruna-app registers them with
  andruna-linker's host table.
- **Android's APIs on top, as guest code:**
  `aosp/guest/jni/audio_wasapi.cpp` (AudioTrack, AudioSystem's output
  facts and device ports, AudioPortEventHandler, ToneGenerator; registered
  over audio_none.cpp's natives when the host has audio),
  `aosp/guest/media/aaudio.cpp` (the NDK's `libaaudio.so`),
  `aosp/guest/media/opensles.cpp` (the NDK's `libOpenSLES.so`: engine,
  output mix, buffer queue and file players), `aosp/guest/jni/soundpool.cpp`
  (`libsoundpool.so`, a mixer of its own on one low-latency stream) and
  `aosp/guest/jni/media_player.cpp` (`libmedia_jni.so`'s MediaPlayer, for
  audio files). The NDK libraries are built by the framework stage and
  installed in the ART root's `lib64`.
- **Low latency by demand.** On a low-latency stream the render thread
  keeps one period in the endpoint buffer and, when it needs data, wakes
  the writer and gives it a moment to deliver; a callback client (AAudio's
  data callback, SoundPool's mixer) computes each period just before the
  endpoint takes it. AAudio's buffer size beyond one period is extra
  queue.
- **Endpoints.** Streams follow the default output when it changes
  (`IMMNotificationClient`); an AAudio stream reports
  `AAUDIO_ERROR_DISCONNECTED` instead, as on Android. With no endpoint at
  all an output consumes its frames in real time so writers never hang
  (amended 2026-12-23: also one that is opened then).
  Device ids are a hash of the Windows endpoint id, the same in every
  process; kinds come from the endpoint's form factor and bus.
- **Decoding.** SoundPool's sounds, MediaPlayer's and OpenSL ES file
  players' audio files are decoded whole on the host with Media Foundation.
  The component spec routes MediaPlayer through MediaCodec; until
  MediaCodec exists this is the audio-only path, recorded in the quality
  debt. Measured (`crates/andruna-media/tests/decode.rs`, and an MP3 asset
  on a SoundPool in the test app): WAV, MP3, AAC (ADTS and MP4) and FLAC
  decode. Ogg Vorbis and Ogg Opus do not, although the test machine has
  Windows' Web Media Extensions installed: their byte stream handlers are
  registered for packaged apps only, and Andruna's processes have no
  package identity (no `.ogg`/`audio/ogg` handler in the system's Media
  Foundation registry). A recognized format without a decoder fails
  honestly: SoundPool's load status `-EOPNOTSUPP`, MediaPlayer's prepare
  IOException (`MEDIA_ERROR_UNSUPPORTED` for prepareAsync), OpenSL ES
  `SL_RESULT_CONTENT_UNSUPPORTED`. Ogg Vorbis and Opus are decoded in the
  process instead ([ADR 0126](0126-ogg-vorbis-and-opus-decoders.md)).
- **The volume mixer.** All streams of a process share Windows' default
  session; sysd passes the app's label and icon, so the mixer shows one
  entry per app under its name.
- **Not covered here:** video and streaming in MediaPlayer, effects,
  offload, direct and encoded formats, playback rate changes on
  AudioTrack. They are listed in `docs/plan/quality-debt.md`.
- **Capture.** The container does not stop capture (see "Capture and the
  container" below), and LPAC does not either ("LPAC, measured"). Capture
  is brokered by sysd after the RECORD_AUDIO check
  ([ADR 0134](0134-runtime-permissions-and-brokered-capture.md)):
  AudioRecord, AAudio input and OpenSL ES recorders; loopback is never
  given to guest code.

## Measurements
x64 laptop, Cirrus Logic speakers through Intel Smart Sound, 48 kHz,
engine period 10 ms (the driver's smallest is also 10 ms):

| Path | Write to presented (stream clock) | Write to loopback capture |
| --- | --- | --- |
| Low latency, buffer 1 period (AAudio default) | 19.8 ms | 46 to 48 ms |
| Low latency, buffer 2 periods | 29.7 ms | 53 ms |
| Normal stream | 29.7 ms | 61 ms |

`andruna-audio latency` measures both: the stream's own clock
(`IAudioClock`), and the time a click takes to appear in a loopback
capture of the endpoint. The loopback figure includes the capture path's
own delay on this machine (about 27 ms more than the clock, constant);
neither includes the speaker's hardware latency. In the test app, AAudio's
timestamps give 23 ms, a streaming AudioTrack with a 4x minimum buffer
119 ms.

## Capture and the container (amendment, 2026-12-02)

Measured by `crates/andruna-sysd/tests/audio_appcontainer.rs`, with a
package's AppContainer token holding only the runtime capability (no
`microphone`, no `internetClient`), through the same WASAPI calls
andruna-media makes (`IMMDeviceEnumerator`, shared-mode
`IAudioClient::Initialize`):

- **Loopback capture works and carries real sound.** While the test
  process plays a 770 Hz tone, the contained process captures the default
  output by loopback and hears 770 Hz at the tone's level. A contained
  app can record what every other program plays.
- **The default microphone opens.** The capture stream initializes,
  starts and delivers every frame asked for. On the test machine the
  microphone (Intel Smart Sound array, endpoint not muted, level 0.67)
  delivers digital silence to every process, inside the container and
  out, and no virtual or "stereo mix" input exists, so whether speech
  would reach the container could not be shown directly. Windows did not
  record either capture in the microphone consent store (where it lists
  desktop apps that used the microphone), which the loopback result makes
  unlikely to mean a block.
- The likely reason (not verified from Windows' sources): the audio
  service checks the microphone capability and per-app consent for
  processes with a package identity. An AppContainer made by
  CreateAppContainerProfile has none, so it is treated as a desktop app,
  governed only by "Let desktop apps access your microphone", which the
  user grants to all desktop programs at once.

So the container is not the boundary for audio capture. In-process checks
(the guest's AudioRecord, the host functions) only stop well-behaved code:
an app's native code can call Windows in its own process. Options for the
maintainer:

1. **Capture in sysd, brokered.** sysd (outside the container) opens the
   capture stream after checking the package's RECORD_AUDIO grant and
   Windows' consent, and passes the samples over a pipe; the app process
   never captures itself. 04-security.md already says "Brokered by sysd".
   Cost: a copy per period and a pipe hop (about one period more latency
   for input); a sysd stream per recording app. It does not stop a
   malicious app from opening WASAPI itself (the bypass above stays
   open); it only makes the honest path go through the check.
2. **A package identity per app** (a sparse package registered per
   install), so the audio service enforces the `microphone` capability and
   Windows' per-app consent shows the app's name. This closes the bypass
   for the microphone (and makes the consent per app), but changes how
   apps are installed and launched (a signed sparse package per app) and
   needs to be measured: whether loopback capture is then refused too is
   not known.
3. **A less privileged AppContainer (LPAC)**, which loses the access every
   AppContainer has by default; to be measured whether output still works
   and capture fails. Untested here.
4. **Container capability only** (`microphone` in the token when
   RECORD_AUDIO is granted): changes nothing today, since the token is not
   checked without a package identity.

Until the decision guest code got no capture (`-EACCES` from the host
functions). The bypass is listed in the quality debt.

## Consequences
- Apps play sound; AudioTrack (streaming and static), AAudio, ToneGenerator,
  SoundPool, OpenSL ES and MediaPlayer are checked on the production path
  by `crates/andruna-sysd/tests/audio_app.rs` (tone frequencies and
  lengths in a loopback capture).
- The 20 ms target is met by the stream clock on low-latency streams with
  a 10 ms engine period; drivers with smaller periods give less.
- Audio sessions are per process: Windows' volume mixer is the per-app
  control. Android's stream volumes are ADR 0115's.

## Maintainer decision, 2026-12-02

Capture: try option 3 first (a less privileged AppContainer), measured for
output still working and capture, loopback included, refused. If it does
not hold, add option 1 (capture brokered by sysd after the RECORD_AUDIO
check) as an interim step.

## LPAC, measured (2026-12-02)

`crates/andruna-sysd/tests/audio_appcontainer.rs` launches
`andruna-audio.exe` in a package's container with
`PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY` set to
`PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT` (the launch option
`less_privileged`, `ANDRUNA_LPAC=1`):

- **Output needs four capabilities.** Without them the default endpoint
  is not found (`GetDefaultAudioEndpoint`: `0x80070490`): the MMDevices
  registry key admits `ALL APPLICATION PACKAGES` and `lpacMedia`, not the
  package. With `lpacMedia`, `lpacCom` and `registryRead` (each needed)
  the stream opens and plays (660.01 Hz in a loopback capture); the
  app's session volume and endpoint notifications also need
  `lpacServicesManagement` (`E_ACCESSDENIED` without it). `launch` adds
  the four to a less privileged container (`LPAC_CAPABILITIES`), and
  `a_less_privileged_container_plays` checks output and session volume.
- **Capture is not refused.** Without the `microphone` capability the
  LPAC process captures another process's 770 Hz tone by loopback and
  opens the default microphone (14400 frames in 300 ms), with or without
  `lpacServicesManagement`; with `microphone` the same
  (`lpac_capture_measurement`, run with `--ignored`). The audio service
  does not check the token of a process without a package identity.

- **Nothing else broke.** With `ANDRUNA_LPAC=1` (and only the four
  capabilities above) the framework apps of `window`, `window_activity`
  (D3D through ANGLE), `webview_activity` (WebView2), `keystore_app`,
  `java_network` and `audio_app` pass: the runtime files sysd grants to
  `andrunaRuntime`, the package's own directories, fonts, system DLLs,
  COM and D3D needed nothing more.

So option 3 does not hold for capture, and option 1 is in place (ADR
0134). LPAC stays a launch option, off by default
(`DEFAULT_LESS_PRIVILEGED`); turning it on as general hardening (less of
the system is reachable from an app) is a separate decision.

## Package identity, measured (2026-12-23)

`andruna-audio.exe` was registered as a package of its own (a loose manifest,
developer mode on, `TrustLevel="appContainer"`,
`RuntimeBehavior="packagedClassicApp"`, no `microphone` capability) and run
through its execution alias, on Windows 11 build 26300:

- **The microphone is refused.** `IAudioClient` for the default input fails
  with `E_ACCESSDENIED` (`0x80070005`). The same program without an identity
  recorded 19200 frames in 400 ms a moment before. So the audio service checks
  the capability of a process with a package identity, as assumed above.
- **Not measured:** loopback capture, output, and the microphone with the
  capability and the user's consent. The PC was locked and its sound device
  asleep: output did not advance without an identity either.
- **What it needs in the product.** Windows registers a package only when it
  trusts its signature, or in developer mode. Andruna's certificate is
  self-signed, and packages for apps would have to be signed on the user's PC
  or ahead of time as a pool. That is a decision about the certificate and
  the installer's rights, which the maintainer makes.
- **Decided 2026-12-23:** not now. sysd ends an app that opens the microphone
  itself (ADR 0254).

## An output on a PC without one (2026-12-23)

An output that was opened while the PC had no endpoint failed: an
AudioTrack could not be made, a video with sound did not play in a player
built on it, and `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE`, which apps
take for a number, was null. A desktop PC with nothing plugged in, a
virtual machine and a remote session are such PCs. Now the stream opens at
the rate asked for (48 kHz when it asks for the endpoint's), plays into
nothing in real time as one whose endpoint went away does, and is heard once
an endpoint appears (an AAudio stream is disconnected then and the app opens
another). `AudioManager.getDevices` stays empty. The microphone has no such
stand-in: without one, recording fails.

## Speed and pitch (2026-12-23)

An AudioTrack refused every playback rate and every `PlaybackParams` but
its own, so an app's speed button (podcasts, audio books, lessons, video)
failed or did nothing. An output stream now plays at a speed and a pitch
(`andruna_audio_set_rate`, `crates/andruna-media/src/tempo.rs`):

- **Android's meaning.** `setPlaybackRate` plays the sound faster and
  higher, `PlaybackParams` moves the speed and the pitch apart from each
  other, and both together multiply. The limits are Android's (a change of
  length of 0.01 to 20 times; the pitch within what a track's own rate may
  do); beyond them `setPlaybackParams` throws IllegalArgumentException and
  nothing changes.
- **Positions stay in the app's frames.** The head position and the
  timestamp count what the app wrote, so an app's clock runs at the speed
  by itself. The stream keeps which device frame each came from, and a
  change of speed takes effect behind what the device already holds.
- **In the process, in time.** Pieces of 20 ms are laid over each other
  where they continue each other best (time stretching without a change of
  pitch), then a windowed sinc plays the result at another rate. Windows'
  own rate control (`IAudioClockAdjustment`) moves both together and only
  near the normal rate, so it does not fit. At the normal speed the
  sound passes as it was written, and nothing is computed.
- **Without an output** the time passes at the speed too.

The fallback mode of `PlaybackParams` is kept and has no effect: what
cannot be played is refused. AAudio has no such call. OpenSL ES' rate
interface is still absent (quality debt).
