# 0271 - Windows' touch keyboard for an app's text fields

**Status:** accepted, 2026-12-25.

## Context

On a tablet, a tap on a text field of an app opened no keyboard, and the app
could not make room for one. Android's requests (`showSoftInput`,
`hideSoftInputFromWindow`, `WindowInsetsController.show` and `hide`, the
window's `softInputMode`) all end in the framework as
`IWindowSession.updateRequestedVisibleTypes` with `ime()`; what the app learns
is an inset source of that type. Text already comes through TSF (ADR 0053).

Windows has documented interfaces for desktop windows. `InputPane`
(`IInputPaneInterop::GetForWindow`) shows and hides the keyboard for a
top-level window and says when it came and went. `TryShow` is a request: it is
refused when the window is not in the foreground, and the keyboard comes only
while no hardware keyboard is there. `IFrameworkInputPane::Location` gives its
place in screen coordinates. A window that also calls `AdviseWithHWND` cannot
listen to its `InputPane` (measured: "already registered"), so only the
location is asked of it.

## Decision

- **The process that owns the window asks Windows**, on the window's thread:
  the app's process, or sysd for the windows it owns (ADR 0172). The window
  channel carries `Keyboard` both ways. An app says only how much of its own
  window is covered; sysd checks the range and names the process.
- **It opens after a finger or a pen.** The compositor asks Windows only when
  the last press in that window was one; after a click, or before any press,
  the request is refused. The rest is `TryShow`'s. "Never" under Windows'
  "Show the touch keyboard" is respected by reading
  `TabletTip\1.7\TouchKeyboardTapInvoke`. That value is not documented and
  Windows has no interface for the choice; it is only read, and anything but 0
  leaves the decision to Windows. No input is simulated and no private
  interface is used.
- **The insets.** Window and keyboard are both in physical screen pixels, so
  monitors and their scales need no conversion; the covered height is divided
  by the scale of the app's content and rounded up. Only a keyboard across the
  window's visible width and down to its end counts, a split one that is
  docked included. A floating one, or one on another monitor, is visible with
  no insets, as on Android. While it shows, its place is read again every
  300 ms, for Windows does not say that it was moved.
- **The system server** gives every window of the process's task window the
  `ime()` source. adjustResize, adjustPan and adjustNothing are the
  framework's own. `isVisible(ime())` is what Windows says, not what was asked.
- **An app reports only changes of its request.** After a refusal, or when the
  user closed the keyboard, the window is told to let go of its request, so
  that the next tap asks again. When the user opened it, the window in focus
  gets the request, so that it can close it. Requests are numbered; an answer
  to an earlier one does not undo a later one. Windows opens and closes the
  keyboard after the call returns, so a request made while it closes waits
  until it is gone.
- **softInputMode** is decided in `andruna_inputd`, which serves
  `input_method` (ADR 0054), by the rules of Android's input method service on
  a large screen.
- **Several windows and processes.** Each task window has its own keyboard
  state, by process (ADR 0262) and window (ADR 0270). A dialog without a field that takes the focus,
  and a window that hides, close it; one with `FLAG_ALT_FOCUSABLE_IM` (an
  `AlertDialog`) leaves it to the window below, as on Android.
- **Back** in the title bar or the bottom bar closes the keyboard first.

## Consequences

- With a hardware keyboard nothing changes: Windows shows no keyboard, and the
  app hears within 1.5 seconds that none came.
- The insets change at once, without an animation.
- A popup that cannot take the focus (a field's cursor handle) no longer takes
  the touches outside it, on every PC; before, the first tap after typing was
  lost. That is Android's `LayoutParams.isModal`.
- Quality debt has what is left out: no move of a window that is wholly
  covered, no animation the app controls, no input scopes, and no return of
  the keyboard with a window that comes back.
