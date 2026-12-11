# 0133 - Media sessions on Windows' media transport controls

**Status:** proposed, 2026-12-02

## Context
Android shows the playing media session in its media notification and on
the lock screen, and sends the media keys of headsets and keyboards to
it. ADR 0128 kept every session inside its app: Windows' media overlay
(volume flyout, quick settings), the lock screen and the keyboard's media
keys did not know a playing Android app. Windows offers the same feature
to desktop programs: the System Media Transport Controls (SMTC) of a
window, through `ISystemMediaTransportControlsInterop::GetForWindow`.

## Decision
- **Which session.** For each package, the system server's media session
  service picks the session that last reported itself active with a
  playback state. Android's dispatcher also picks the session with the
  latest playback activity.
- **What sysd gets.** For that session, sysd receives:
  - the state, the position and the speed;
  - the duration and the actions;
  - the title, artist and album;
  - the artwork, as a PNG of at most 128 px (`media-session`,
    `media-art` and `media-session-end` lines).
- **What Windows shows.** sysd shows this on the SMTC of a window of its own
  that is never shown, one per package, with the package's AppUserModelID
  (amended 2026-12-11: it was the task window, which belongs to the app's
  process since ADR 0172, and Windows gives a process controls only for its
  own windows):
  - **Playback status.** Playing (also fast forwarding and rewinding),
    paused, stopped or changing.
  - **Buttons.** Enabled from the actions: play and pause (also from
    play-pause), stop, next, previous, fast forward and rewind.
  - **Display.** Music properties, the thumbnail, and a timeline when the
    duration is known.
- **What comes back.** Windows' buttons, including the media overlay and
  the keyboard's media keys, come back as Android media key codes. The
  service delivers each one to the session's callback as a key down and a
  key up in an `ACTION_MEDIA_BUTTON` intent from the system (uid 1000).
  The app's `MediaSession.Callback` then reacts as on Android:
  `onMediaButtonEvent`, then `onPlay`, `onPause` and the others.
- **When it ends.** A session that becomes inactive, loses its state or is
  destroyed leaves the controls. A dead app's sessions are destroyed when
  their callback dies.

## Consequences
- Playing apps appear in Windows' media overlay and lock screen with
  title, artist and artwork, and react to Windows' play, pause, next and
  previous buttons and to the keyboard's media keys.
- **Sessions per package.** Each package shows one session. Android shows
  one notification per session; apps with several active sessions show
  the latest.
- **Position.** It is sent when the state or metadata change, not as
  playback goes on. Windows advances it from the playing status.
- **Not handled yet.** Seeking from Windows' timeline, shuffle and repeat,
  and the queue.
- **Without a task window.** A session of a package that plays in the
  background is shown as any other.
