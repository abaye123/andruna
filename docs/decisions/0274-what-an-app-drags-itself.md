# 0274 - What an app drags in its own windows

**Status:** accepted, 2026-12-25.

## Context

`View.startDragAndDrop` is how an app moves a card between columns, an icon
between pages or a file onto a folder of its own; Compose's
`dragAndDropSource` uses it too. (A `RecyclerView` that moves its rows with
`ItemTouchHelper` does not.) The window service did not implement
`IWindowSession.performDrag`, so the call returned false and nothing was
dragged. ADR 0241 left this out and quality debt
named the proper way: the drag's touches from the input path and its picture
as a surface, in the app's window first.

On Android the window manager takes the gesture away from the app's window
(the app gets `ACTION_CANCEL`), shows the app's picture (the drag shadow) at
the pointer and sends the windows `DragEvent`s. The app draws the picture into
a child of its window's surface and lets go of it as soon as `performDrag`
returned; the window manager keeps it until the drag ends.

An app's task window belongs to a compositor in its own process, or to
sysd's (ADR 0172). The gesture and the surfaces are there. Which of the app's
windows hears what is known in the system server, which has these rules
already for drags from Windows (`DragTargets`, ADR 0241).

## Decision

- **The compositor drags.** `Compositor::start_drag` takes the gesture that is
  down: the app's window gets `ACTION_CANCEL` and nothing more of that
  gesture. It puts the picture above everything the app shows and keeps it at
  the pointer. What the app still does with that surface (it hides, moves or
  removes it) has no effect; the drag owns it. It reports a move at most every
  8 ms, a pointer that leaves the app's window or comes back, and where it let
  go. `end_drag` removes the picture; what is left of the gesture is nobody's.
- **The system server decides.** `performDrag` asks sysd for the drag
  (`DRAG_START`) and turns the steps into `DragEvent`s with the rules of
  `DragState`: only the source window hears of the drag, or with
  `DRAG_FLAG_GLOBAL` or `DRAG_FLAG_GLOBAL_SAME_APPLICATION` all windows of the
  app (Android 7 and later). A window that did not hear of it is in the way of
  those below it. The drop goes with the app's own `ClipData`; the window's
  answer, or 5 seconds without one, ends the drag, and an app whose drag
  nobody took hears where that was. `cancelDragAndDrop` ends it at once.
- **sysd is between them.** The steps go over the messages that drags from
  Windows use. For a window the app owns, `StartDrag`, `DragStarted`, `Drag`
  and `EndDrag` are on the window channel. The app is not trusted there: sysd
  puts the drag's number and the package on every step, a step without a drag
  is a protocol violation, and a step says no more than where the app's own
  pointer is over its own window.
- **The number comes first.** The system server numbers its drags itself, from
  2^62 up (sysd numbers those from Windows), so that a step that arrives
  before the answer to `DRAG_START` finds its drag.
- **One drag at a time per app**, as on Android per device. A drag from
  Windows over an app that drags is refused until that has ended.

## Consequences

- What uses `startDragAndDrop` inside one app works: with a finger, a pen or
  the mouse, and with both owners of the window.
- A global drag stays in the app. To let go outside its window ends the drag
  without a drop. Dragging out to Windows' programs and to other apps needs
  an OLE drag source in sysd, with the files from the app's providers. It is in
  quality debt with what is smaller: no animation of the picture back to where
  it came from, no grabbing hand as the mouse pointer, and no drag by an
  accessibility action.
