# 0176 - The microphone for apps: honest refusals and use shown

**Status:** proposed, 2026-12-06

## Context
Apps capture the default microphone through sysd after the
`RECORD_AUDIO` check (ADR 0134). Two cases still depended on how
Windows' audio engine happens to report them:

- Windows' microphone privacy setting ("Microphone access", or "Let
  desktop apps access your microphone", which governs sysd) turned off.
  The engine may fail the activation (`E_ACCESSDENIED`) or, depending on
  the Windows version, open the stream and deliver silent packets. An app
  would then record silence and believe it recorded audio, which the
  compatibility policy forbids.
- The user had no sign that an app records: Windows shows that sysd uses
  the microphone, not which app.

## Decision
- **Windows' setting is read before each open.** sysd reads the
  capability access manager's consent store for the microphone
  (`HKLM` and `HKCU` `...\ConsentStore\microphone`, value `Value`, and
  `HKCU` `...\microphone\NonPackaged` for desktop apps;
  `andruna_media::privacy`). `Deny` in any of them refuses the open with
  `EACCES`, the error a missing `RECORD_AUDIO` gives: an AudioRecord stays
  `STATE_UNINITIALIZED`, AAudio answers `AAUDIO_ERROR_UNAVAILABLE`, OpenSL
  ES `PERMISSION_DENIED`, as on an Android device whose microphone access
  is turned off. sysd logs `microphone_off_in_windows` with the switch
  that is off. A missing entry, `Allow` or `Prompt` lets the audio engine
  decide, and its `E_ACCESSDENIED` still maps to `EACCES`.
- **No microphone is `ENODEV`.** With no default capture endpoint the
  open fails (`ENODEV`; an AudioRecord stays uninitialized,
  `getMinBufferSize` answers `ERROR`); no stream of silence is made.
- **Use is shown.** sysd publishes the event `MicrophoneInUse` (type 4 of
  the event stream) with the package when the app's first capture starts
  and again when its last one stops or closes, or its process ends. The
  management app shows a silent Windows notification "<app> is using the
  microphone" while it is in use and removes it after. sysd logs
  `microphone_in_use` too.

- **MediaRecorder records audio** on the same brokered capture, encoded
  by Media Foundation's sink writer (`andruna_media::recorder`). Pairs:
  `MPEG_4` or `THREE_GPP` with `AAC` (AAC-LC), `AAC_ADTS` with `AAC`,
  `THREE_GPP`, `MPEG_4` or `DEFAULT` with `AMR_NB` or `DEFAULT`
  (AMR-NB, where Windows has its encoder), `AMR_NB` with `AMR_NB` (raw
  AMR). Other pairs fail in `prepare` with `IOException`, as on a device
  without the encoder. Windows' AAC encoder takes 44.1 or 48 kHz, one
  or two channels, 96 to 192 kbit/s: a requested rate of the 11.025 kHz
  family becomes 44.1 kHz, any other 48 kHz, and the bit rate the next
  one up (the defaults an app sees when it reads the file back).
  `prepare` without `RECORD_AUDIO` or with Windows' setting off throws
  `RuntimeException` (Android's "setAudioSource failed."), without a
  microphone `IOException`. How the file is written: ADR 0235.

## Consequences
- An app on a PC whose microphone is off in Windows gets the same answer
  as on a phone with microphone access off; turning the setting back on
  applies at the next open, without restarting the app.
- A manager that does not know event type 4 skips it (the event stream's
  rule); the notification then does not appear.
- Reading three registry values costs microseconds per open.
- The consent store's layout is Windows' own and not a documented API; if
  Windows moves it, the check reads "no entry" and the audio engine's own
  refusal applies (quality debt).
- Verified by `crates/andruna-sysd/tests/capture_honest.rs` on the
  capture channel: the setting off gives `EACCES` without opening, no
  device gives `ENODEV`, and with a device the use is reported from start
  to stop and close.
