# 0200 - Notification images, kept notification state and toasts with a view

**Status:** proposed, 2026-12-11

## Context
ADR 0096 sent a notification's icon only when it was a PNG or a bitmap, so
most apps, whose small icon is a resource, showed the Andruna logo. Channels
were lost with the system server. A toast with a view of its own, and every
toast of an app that targets Android 10 or older, was refused. Progress, big
pictures and the sub text did not reach Windows.

## Decision

### Images
- A resource icon is only named on the control channel
  (`small=res:<package>:<id>`). sysd draws it from the app's APKs with the
  resource reader and vector renderer that draw the Start menu icons
  (`andruna-pkg`), so the system server loads no app resources. Bitmaps, encoded images and content addresses are decoded in
  the system server, made no larger than Windows shows them, and sent.
- A content address is read only from the notifying app's own provider or one
  exported to it, within 3 s. Another address gives
  no image.
- sysd composes one 96 px logo: a one-colored small icon is a white glyph on
  a disc of the notification's color (dark on a light color), an icon with
  colors is shown as it is, and beside a large icon the small one is a badge.
  When nothing can be drawn the logo is the app's own icon.
- Drawing is on one thread of sysd, in the order of the posts, so a removal
  never overtakes its notification. The system server reads images and writes
  the lines on one thread of its own for the same reason.
- The line has named words after the fixed ones; a bad value is left out and
  the notification still shows. The event gains the sub text, the picture, the
  progress and "alert once" after the icon; readers take them when the body
  has them. A poll's answer stays under the frame limit (768 KiB of events),
  and the event ring keeps at most 8 MiB of images.
- The lines of notifications and toasts are not written to sysd's log: the log
  goes into problem reports, and they hold private text.

### What Windows shows
- The big text, or an inbox's lines, is the text: Windows shows the first
  lines and the rest when expanded. The big picture is the inline image. The
  sub text is beside the app's name.
- Progress is a Windows progress bar. A step changes the bar in place, without
  a new notification. An update with "alert once", or on a channel without
  sound, does not pop up again. A child or summary that leaves the alert to
  its group is shown without sound.

### Kept state
- `system/notifications.bin` of the system server keeps, per package, the
  channels and groups (Android's own XML of them, so locked and user-changed
  fields survive), the delegate, and tag, id and channel of the notifications
  Windows may still show; not their contents. It is written 200 ms after a
  change, and at once when a package is reset, on a thread of its own: a
  synced write can take seconds on a busy disk.
- After a restart an app has its channels and can cancel an earlier
  notification. As after a restart of a device, earlier ones are not in its
  active list, and ongoing ones are removed: what they told of has ended.
- Channels follow Android's rules: a deleted channel comes back with its
  settings, and an app can lower an importance the user did not set, never
  raise it.
- Clearing data and uninstalling remove it all. When no system server runs,
  sysd notes the reset in `system\pending-resets.txt` and tells the next one
  before it starts an app. This covers alarms, jobs and shortcuts too.

### Toasts
- The queue is the system server's, as on Android: one toast at a time, five
  per package, early cancel. A text toast is the bubble of ADR 0096; the new
  line `toast-cancel <package>` ends it early.
- A toast with a view is a window the app adds (`TYPE_TOAST`) to its task
  window, with its own gravity and margins. A window that takes neither
  touches nor keys gets no input, so clicks reach the app below it.

### Other methods
- `setNotificationDelegate`, `getNotificationDelegate` and
  `canNotifyAsPackage` work: the delegate posts and cancels for the package.
- Features Andruna does not have answer as on a device where they are off:
  no listener or assistant access, no full-screen intents, no promoted
  notifications, no bubbles. Changing do-not-disturb throws Android's
  SecurityException for an app without policy access.

## Consequences
- Action buttons and inline reply are not shown: a press has no way back to
  the app yet (quality-debt.md).
- An icon whose drawable type the renderer does not know falls back to the
  app's icon.
- Tests: the line format is the golden file shared by the Java and Rust tests,
  the event's the one shared by the Rust and C# tests. The store, the toast
  queue, the composition of logos and the manager's updates have unit tests.
  `crates/andruna-sysd/tests/notification.rs` posts each kind from an app and
  starts the system server again; `toast_app.rs` finds a toast's view in the
  app's window.
