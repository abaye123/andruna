# 0273 - The mode, the microphone and the device of a call

**Status:** accepted, 2026-12-25. Amends ADR 0115.

## Context
Calling apps set three things on `AudioManager`: the audio mode, the
microphone's mute and the device the call plays to. Andruna answered
the questions about them with fixed values (normal mode, not muted, no
device) and left the setters unimplemented.

The mute was the worst of them. An app that muted the microphone went on
sending what the microphone heard, while its screen said it was muted. An
app that waits for the mode or for a headset's call link to change waited
for nothing.

## Decision
One state across apps, kept by the system server (`CallAudio`), as on a
phone. Changes need `MODIFY_AUDIO_SETTINGS`; without it they do nothing, as
on Android.

- **The mute is real.** The system server tells sysd
  (`@andruna microphone muted|open`), which captures for every app (ADR
  0134). While it is muted, sysd replaces every captured frame with silence
  before it leaves for the app, whichever interface the app records with.
  It applies to all apps, also to captures that already run, until an app
  turns the microphone on again. Windows' own microphone and other programs
  are not touched. `ACTION_MICROPHONE_MUTE_CHANGED` goes out.
- **The mute ends with the app that set it**, as the mode does. This differs
  from a phone, where it stays until some app turns the microphone on. A phone
  offers ways to notice that; Andruna shows no sign of a mute yet (quality
  debt), so a user whose calling app crashed would have a silent microphone
  in every other app and nothing to find the reason by. When two apps muted
  it, it stays until both ended; of an app with several processes, until the
  last of them ended (ADR 0262). It ends with the system server too.
- **The mode** is that of the process that set one last. A process that ends
  or sets the normal mode gives it back to the one before. Apps can set
  ringing and communication; the modes of a phone call, of its redirection
  and of an assistant are the system's, and a request for them is ignored.
  Mode listeners are told.
- **The device** of a call is Windows' default output, like everything an
  app plays (ADR 0114): the user chooses it in Windows. So
  `getAvailableCommunicationDevices` has that one device,
  `setCommunicationDevice` accepts it and refuses any other, and
  `isSpeakerphoneOn` is true when an app asked for the speaker and Windows
  plays to the PC's speakers. The device's listeners are told when Windows
  changes its default. An output of a type Android does not offer for calls
  (Bluetooth headphones' music profile, S/PDIF) gives none.
- **A headset's call link** (`startBluetoothSco`) is opened by Windows
  itself, when a program records from the headset. An app's request ends as
  on a phone whose headset takes no calls: connecting, then disconnected.

## Consequences
- While an app that muted the microphone runs, also in the background, the
  other apps record silence, as on a phone, and only that app's own screen
  says why.
- An app that offers a choice between speaker and headset offers what
  Windows plays to now. Its other choices are refused, not ignored.
- Android gives the mode of an app that neither plays nor records for a call
  back after 6 s. Andruna keeps it until the app ends or sets the normal
  mode (quality debt).
- Verified in `crates/andruna-sysd/tests/system_services.rs` through the
  public API, and with a microphone in `audio_capture.rs` (every sample of
  a muted recording is 0, and there is sound again after it; another app
  records sound after the one that muted the microphone ended) and
  `capture_honest.rs` (muted while a capture runs).
