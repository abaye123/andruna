# 0239 - Text to speech with the voices installed in Windows

**Status:** accepted, 2026-12-23 (the maintainer approved Windows' installed
voices)

## Context
`TextToSpeech` found no engine: every app that reads aloud (navigation,
language courses, dictionaries, readers) got `ERROR` from its first call.
On a phone an engine is an app of the maker's; it has voices for some
languages and says honestly which. Windows has voices too, those of its
speech settings, and `Windows.Media.SpeechSynthesis` lets a desktop program
use them and writes the sound to a stream.

Android's client (`TextToSpeech`) connects through the system service
`texttospeech`, looks for engines with the package manager and talks to the
one it finds over `ITextToSpeechService`; the engine plays the sound itself,
with the app's audio attributes.

## Decision

### Which voices
Those installed in Windows, and nothing else: no voice is downloaded or
shipped. Hebrew speaks only when the user installed a Hebrew voice.

- A language is available when a voice speaks it. Another region of it is
  `LANG_AVAILABLE`, as on Android. Mandarin and Cantonese are different
  languages here, whatever the app's locale calls them.
- Without a voice the answer is `LANG_MISSING_DATA` for the languages Windows
  offers a voice for (Microsoft's list of supported voices), else
  `LANG_NOT_SUPPORTED`. A voice of another language is never used: such an
  utterance ends with `ERROR_NOT_INSTALLED_YET`.
- Of several voices of a language an app gets, unless it chose one, that of
  the country it asked for, else of the user's; of these Windows' default
  voice, else the first.
- Voices are named as in Windows, need no network, and have the quality and
  the latency Android calls normal.

### The engine
- The package manager has a system package, `org.andruna.speech` ("Windows
  voices"), with a text to speech service. It is there also when Windows has no
  voice, like a phone's engine without data, and it is the default engine.
- The engine's code is Android's `TextToSpeechService`, in the process of the
  app that speaks (patches/frameworks/base/0013, class
  `AndrunaSpeechService`), as with the fused location (ADR 0209). So queue
  modes, `stop`, silence, earcons, files, events, volume, pan and audio
  attributes are Android's; the sound belongs to the app in Windows' volume
  mixer; and an app that speaks for an hour holds up nobody else's speech. The
  objects of one app share the engine, as they would on a phone. The binder
  the app gets copies what a binder to another process would, and calls the
  app's listeners on one thread of the engine's own. The default language is
  the system's, as in an engine's own process, not the app's. Only a session
  with `org.andruna.speech` gets this class, by the name the app asked for.
- `synthesizeToFile` reports no `onRangeStart`: Android's
  `FileSynthesisCallback` hands the numbers on in the wrong order (the sound
  frame as the start of the word), so the event would name wrong words.
- Without a sound output an utterance ends with `ERROR_OUTPUT`, and what
  follows is not held up by it (Android's playback queue would wait for ever).
- An object shut down before it is connected ends its session when the
  connection comes and never gets `onInit`; on a phone it would be connected
  and stay so.
- The class asks `texttospeech` in the system server for the voices and for
  an utterance. The system server asks sysd (broker call `Speech`,
  `andruna_ipc::speech`), whose answer is one end of a pipe; the system
  server passes it on to the app without reading it. A thread of sysd lets
  Windows synthesize into memory, never to a device, and sends the format,
  the word boundaries (`onRangeStart`) and the sound. Closing the pipe stops
  it, also while Windows still synthesizes.
- Limits: 4000 characters (`getMaxSpeechInputLength`), four utterances of an
  app at a time (a fifth waits for one of them to end), 30 seconds for
  Windows. Rates are held to what Windows takes,
  0.5 to 6 times the normal one, and pitches to 0 to 2.
- An engine installed as an Android app works too: it is listed, and an app
  that asks for it is connected to its service.

### Voice data and settings
- `ACTION_CHECK_TTS_DATA` is answered without a screen: `PASS` when there is
  a voice, else `FAIL`, with the languages that have one and those Windows
  offers one for.
- `ACTION_INSTALL_TTS_DATA` and the settings app's `TTS_SETTINGS` open
  Windows' speech settings, where voices are added.

### Privacy
What an app says is the app's. It goes from the app through the system
server to sysd and Windows on this PC, is not kept, and is never logged, also
not in a debug form (`Secret`).

## Consequences
- Apps that read aloud work, in the languages of the user's voices; a user
  without a voice for their language is sent to Windows' settings by the app,
  as on a phone.
- Synthesis ran in sysd, so a voice that crashed took sysd with it; since
  [ADR 0287](0287-voices-in-processes-of-their-own.md) it does not.
- The first sound of an utterance waits for the whole of it. On the
  maintainer's PC (Windows 11, four voices, a debug build) sysd took 115 to 270
  ms for three words and Windows about 0.7 s for 3990 characters.
- Shortcuts are in [quality-debt.md](../plan/quality-debt.md).
