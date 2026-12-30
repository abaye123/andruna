# 0287 - Windows' voices speak in processes of their own

**Status:** accepted, 2026-12-30 (proposed 2026-12-25); amends ADR 0239 (where the synthesis runs)

## Context
A voice installed in Windows is code that Windows loads into the program that
uses it. ADR 0239 let sysd use it, so a voice that crashed ended sysd and,
with its jobs, every running app. A voice that never returned kept a thread
of sysd for good. Any app can choose the voice and the text.

## Decision
- **sysd never loads a voice.** The list of voices and the synthesis run in
  helper processes: this program again (`andruna-sysd --speech`), as the
  Wi-Fi watcher of ADR 0267 is. They have the user's token, no window, none
  of the handles sysd makes for apps, and a kill-on-close job of their own
  with at most 1 GiB of memory, so they end with sysd however it ends.
- **One request at a time in each**, over a sequenced-packet pipe whose end
  sysd duplicates into the process. The app's side does not change: sysd
  still makes the app's pipe and sends the frames.
- **At most six speak at once**, of all apps (four of one app, as before);
  the next waits for a free one. The list of voices may have a seventh, so it
  never waits for speech; speech does not take that place either when its
  process is idle. sysd receives an utterance as fast as the process
  gives it, whatever the app does, so an app that does not read keeps no
  process.
- **A process is kept for 60 seconds** without work: starting one costs more
  than a short utterance. The list of voices, which an app asks for first,
  starts it, so the first utterance usually finds it running.
- **A crash is an error of one utterance.** The app gets the error a failed
  synthesis gives (`ERROR_SYNTHESIS`), nothing is tried again, and the next
  utterance has another process. So has one after any failure. For a list
  that crashes the answer is that Windows' voices are unavailable.
- **Time limits:** 10 seconds for the list, 35 for an utterance (Windows
  itself gets 30, as before), one second to stop an utterance nobody hears any
  more. Then the process is ended.
- **What is spoken stays private.** The log has the process id, the step and
  the exit code. A crash makes no Windows error report and no dump, which
  would contain the text.

## Consequences
- No voice can end sysd or an app, or hold sysd up.
- Measured on the maintainer's PC (debug build, 60 utterances of three words
  and 10 of 3984 characters, alternating; median of the time to the first
  sound): 135 ms in sysd and 152 ms in a running helper; 511 ms and 542 ms for
  the long text. An utterance that has to start its process first takes about
  340 ms. A helper without work has a working set of about 33 MB.
- A voice still has the user's rights, as in any program that speaks; an
  AppContainer for it is in the [quality debt](../plan/quality-debt.md).
- Verified by `crates/andruna-sysd/tests/speech_helper.rs`: made-up voices
  that crash (a real access violation), hang, fail and work, several at once,
  through the product's process handling; and the PC's voices, into memory, in
  the product's program.
