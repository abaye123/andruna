# 0254 - An app that opens the microphone itself is closed

**Status:** accepted by the maintainer, 2026-12-23.

## Context
Apps record through sysd, after the `RECORD_AUDIO` check (ADR 0134). The
native code of an app can still call Windows' audio service in its own
process, and Windows does not refuse it (ADR 0114). A Windows package
identity per app would make Windows refuse it, but needs a certificate that
Windows trusts, or an installer with administrator rights. The maintainer
does not want either now: such an app is blocked, with a message and a line
in the log, and when real users meet it the use case decides what comes next.

## Decision
- sysd watches the audio sessions of every active sound input
  (`IAudioSessionManager2`, `andruna_media::capture_guard`). Windows tells it
  of a new stream and its process when the stream is opened.
- When the process is an app's, sysd ends it at once. No app has a reason to
  do this: every Android recording interface goes through sysd, also when the
  user granted the permission. Other programs are not touched.
- The log gets `microphone_blocked` with the package; the app's exit record
  says `microphone-blocked`; the manager gets the event `MicrophoneBlocked`
  (type 5) and shows a notification that says why the app was closed and
  asks for a report.

## Consequences
- It is a reaction, not a wall: the app can hold the stream for the moment
  until sysd ends it. Two processes were reported less than 60 ms after
  they were started, their own start included.
- Loopback (recording what the PC plays) is not seen: its session is one of
  the output, like that of an app that plays.
- A program that an app's code would start is not an app's process for sysd
  and is not ended.
- A web page's recording is WebView2's own process, with the page's
  permission question (ADR 0117), and goes on working.
- Without the management app the message is not shown; the log has it.
- Tested with a real second process that opens the default input without
  starting it, and with an app's process reported to sysd by hand. No app
  that does this is known.
