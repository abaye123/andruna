# 0285 - Speech recognition by installed apps

**Status:** accepted, 2026-12-25.

## Context
Apps have speech recognised with `SpeechRecognizer`, which the system
connects to the recognition service of an installed app (on most phones
Google's), or with the screen of such an app (`ACTION_RECOGNIZE_SPEECH`).
Andruna had no `speech_recognition` service. An app was told that there is no
recogniser (`ERROR_CLIENT`), also when the user had installed one. The
maintainer wants installed ones to work. Andruna brings none of its own and
downloads none.

## Invariants
1. A recogniser is told by the system who asks; what the app says of itself
   is not passed on.
2. The microphone needs `RECORD_AUDIO` of the app that asks and of the
   recogniser, now, also when the app says it brings its own audio: a
   recogniser that does not know that extra would open the microphone.
   sysd's own check of who records stays as it is.
3. The recogniser has the microphone for an app only while that app is in
   use and its session is open. An app that is not in use any more gets an
   error in place of what was said.
4. What a recogniser says goes to the listener it was given for, until a
   result or an error. No other app can speak for it.
5. A session ends with the app's `destroy()` or its process. An app has at
   most 10.

## Decision
- **The `speech_recognition` service** makes a session per
  `SpeechRecognizer`, as Android's: it binds the named service, passes the
  calls on and gives the errors of Android: `ERROR_CLIENT` when there is no
  such recogniser for this app, `ERROR_TOO_MANY_REQUESTS` above 10 sessions,
  `ERROR_INSUFFICIENT_PERMISSIONS`, and `ERROR_SERVER_DISCONNECTED` when the
  recogniser's process ends. The next request binds it again.
- **One session per `SpeechRecognizer`.** Android's client asks for a session
  with each call until it has one; those calls share it.
- **Which service.** One with the action `android.speech.RecognitionService`,
  exported and without a permission the app does not hold, or the app's own.
  Android has no permission that such a service must demand.
- **The default** (`Settings.Secure.VOICE_RECOGNITION_SERVICE`) is the
  recogniser that was installed first, unless its metadata says
  `selectableAsDefault="false"`. Android takes one of them as well when the
  user chose none, and keeps it when others are installed. There is no page
  to choose another yet (docs/plan/quality-debt.md).
- **While in use** (ADR 0248). The service is bound for the app that asks,
  with `BIND_INCLUDE_CAPABILITIES`: the recogniser may use the microphone
  while that app may.
- **Use is shown** as for every app (ADR 0176), with the name of the app that
  records, which is the recogniser.
- There is no on-device recogniser: `isOnDeviceRecognitionAvailable` is false
  and `createOnDeviceSpeechRecognizer` throws, as on such a device.

## Consequences
- Without a recogniser an app gets the answers of a device without one:
  `isRecognitionAvailable` is false, listeners get `ERROR_CLIENT`,
  `ACTION_RECOGNIZE_SPEECH` finds no activity. An app that sets its listener
  after `startListening` misses that error on Android too.
- With an installed recogniser voice input works in the languages that one
  has. Whether a certain app of that kind runs on Andruna has to be tried.
