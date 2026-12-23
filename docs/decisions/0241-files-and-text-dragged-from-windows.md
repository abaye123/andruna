# 0241 - Files and text dragged from Windows onto an app

**Status:** Accepted by the maintainer, 2026-12-22 (scope); details proposed.

## Context

Users drag files from the Explorer, and text from a browser or Word, onto
the window of a program. On Android an app gets such things as a drag of
another app: `DragEvent`s for its views, and at the drop a `ClipData` whose
addresses it may read after `Activity.requestDragAndDropPermissions`. The
maintainer's condition: the app gets only the dragged files, for reading,
and nothing before the drop but their types.

An app's window belongs to its own process, in an AppContainer, or to sysd
(ADR 0172). The app must not get a file by claiming that it was dropped.

Measured on Windows 11 (`cargo run -p andruna-sysd --example drag_probe`; a
desktop of its own, unelevated):

| Drag source | Drop target | Result |
| --- | --- | --- |
| medium integrity | medium | `DragEnter` and `Drop`; the source's token is readable with `CoImpersonateClient` |
| AppContainer | medium | the target is not called |
| medium | AppContainer | the target is not called |

`DoDragDrop` sends no `EVENT_SYSTEM_DRAGDROPSTART`. It captures the mouse
with a window of class `CLIPBRDWNDCLASS`, and the capture's start and end are
window events. OLE looks for the target again with every mouse message, also
one whose window appeared after the drag began. Elevated sources were not
measured.

## Decision

- **sysd receives the drop, for both owners of the window.** A drop target
  in the app's process would not even be called. When a drag begins, sysd
  puts a nearly transparent window of its own (the cover) directly above
  each app window's content and registers its drop target on that. The cover
  follows the window and goes when the drag ends. There is none at other
  times.
- **sysd believes Windows, not the app.** The paths come from the data
  object of the program that drags. sysd reads that program's token and takes
  nothing from an AppContainer, from below medium integrity or from an
  unknown caller: such a program could name a file it may not read itself.
  A window that moves or grows during the drag gets no drags at its new
  place, and a layered or cloaked one, or one with a window region (it may
  show nothing there), gets none. One that comes into view during the drag
  gets them after half a second.
- **The covers do not keep the mouse.** A program sysd does not trust gets
  none, by the token of its process: it could drag without end. They go when
  the user lets go, before the program is asked for the files; when it takes
  longer than 3 seconds to say what it drags; and when it hangs. OLE
  refused a second drag while a drop was still being fetched (measured);
  should one begin all the same, it waits, so a drop cannot reach the app of
  the next drag.
- **What an app hears.** The system server follows `DragState`: `STARTED`
  for all shown windows of the app the drag came over, with the MIME types
  only; positions for the window that touch input would go to; `DROP`;
  `ENDED` with the app's answer, or false after 5 seconds. The flags are
  `GLOBAL | GLOBAL_URI_READ`. Apps for Android 6 and older hear nothing.
  An app the drag does not touch hears nothing either, which is less than
  Android tells.
- **Access.** sysd grants each dropped file, read-only, to the system
  (package `android`) as a document of ADR 0074. The app has no access until
  it takes the drop's permissions; they end with the activity, with
  `release()`, or with the process, and cannot be persisted. While it has
  them the app can pass a file on, to itself or to another app, with
  `grantUriPermission` or an intent, as Android lets any holder of a grant
  (`checkGrantUriPermissionUnlocked`). Such a grant is read-only too, but
  does not end with the drop's.
- **One drag at a time per app**, as on Android: while an app has a drop to
  answer (at most 5 seconds), a new drag over it waits for the answer.
- **What is taken**: up to 500 files, or else text and HTML up to 100,000
  characters. **A drag with a folder in it is not taken**: a dropped address
  gives no access to what is in a folder, and leaving it out silently would
  hide it. Windows shows the "not allowed" pointer.
- **The pointer** shows copy while a view takes the drop. Never a move, after
  which the source would delete its files.
- **Web pages keep their drops.** A child window with a drop target of its
  own (WebView2) is left out of the cover, and a drag that began in one gets
  no cover over that app.

## Consequences

- An app that owns its window could draw it so that the user does not
  recognize it. What the user then drops there is still only what they
  dropped, on a window that was already there.
- Not done, recorded in quality debt: drags out of an app and between apps,
  an app's own `startDragAndDrop`, folders, and content without a file.
