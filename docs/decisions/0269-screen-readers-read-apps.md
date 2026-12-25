# 0269 - Windows' screen readers read and operate apps

**Status:** accepted, 2026-12-25

## Context
An app's window told Windows' assistive technology only about its title bar.
Narrator and NVDA ask a window for a UI Automation provider; Android apps
describe their views as a tree of `AccessibilityNodeInfo`, which
`ViewRootImpl` serves to the system through
`IAccessibilityInteractionConnection`, for Views, for toolkits that draw
their own (`AccessibilityNodeProvider`, Compose among them) and for custom
views alike. [ADR 0139](0139-system-services-apps-ask-for-by-name.md) had
the accessibility service answer that nothing is on.

## Decision
**The provider lives in the process that owns the window**, the app's
([ADR 0172](0172-app-owned-window.md)). It answers from a copy of the tree
it keeps, in Rust, without calling into the runtime. What the copy lacks it
asks the system server for, over the window channel and the broker; the
system server asks the app's `ViewRootImpl` as Android's accessibility
manager does, so apps need no special cases. Everything is keyed by window
and process.

```
UI Automation -> provider (app process) -> sysd -> system server
              -> ViewRootImpl's connection -> back the same way
```

**Off unless used.** Accessibility is on for a process while a screen
reader runs (Windows' screen reader flag, or Narrator's own) or while a
client reads or listens to its window; 30 seconds after the last one it is
off again. Off, `AccessibilityManager` says so, apps send no events and
nothing is asked. While on, `isEnabled` is true and one service, "Windows",
is listed, since toolkits look for one; touch exploration is on only with a
screen reader. A handler for focus alone, which many programs set for the
whole desktop, does not switch it on, nor does asking for the focused element:
until a client reads the window the answer is the window.
The window is there before the app's runtime. That somebody listens is said
once, so the system server keeps it for a process that did not attach yet,
at most 64 of them, until it attaches or ends.

**What an app learns** is that assistive technology is in use, as on
Android, never which.

**Nobody waits for ever.** Requests run on UI Automation's threads (the
provider is free threaded), never on the window's thread. One waits at most
2 seconds, however many questions the call needs. After a wait that ended in nothing the window answers at once
from what it knows, or with an error, and one request a second looks whether
the app is back; so an app that hangs costs one wait. Updates of the tree
take half of the queue to an app's window at most, so an app that does not
read loses these and not its window's messages. The system server
keeps at most 32 open requests of a process and drops them after 5 seconds.
Requests leave the app's process on a thread of their own, at most 330 a
second: the window's channel has one budget for everything.

**Cache.** A node is taken for true for 1 second, or until an event says it
changed. The app's events are gathered for 80 ms, 24 different ones at most,
then the whole window counts as changed. An event makes the provider ask
again and raise what differs from what clients
were told: name, value, toggle state, selection, range,
structure, live regions. Announcements and toasts become notifications.
Focus events are raised only for the window in front.

**Apps are not trusted.** A tree is whatever the app says it is. A node is
below the first one that lists it, so nothing is below itself or there
twice; at most 100 levels, 10,000 nodes, 1,000 children of one, 24 KiB of a
text, 64 windows, 64 events on their way. Every message is checked against
these where it arrives. Answers are taken only from the
app that was asked (its uid), and an app's tree goes only to the process
that shows that app's window. Nodes are asked for with those below them;
when the answer does not come within 600 ms, or is too large for one Binder
transaction, the node is asked for alone, from then on for that window.

**What is not told.** The text of a password is dropped in the system server
and again in the provider, whatever kind of view says it is one. Views an app marks as sensitive, and what is announced or
reported from them, are told only while a screen
reader runs, not to any program that reads windows. Secure windows are read,
as on Android: `FLAG_SECURE` is about pictures.

**Several task windows of a process** (ADR 0270) are a tree each: requests
and updates name the window, a window's client gets only what is in it, and
whoever listened to it is gone when it closes. Accessibility itself is on or
off for the process, as its `AccessibilityManager` is. What the app says
without a view is told once, at the window in front.

**Windows of a task** are children of the Windows window, the top one last;
below a modal dialog nothing is listed, as on Android. Layouts are in the raw view only. Positions
are physical pixels, right to left as laid out.

**Actions**: click, focus, select, expand and collapse, set text, select
text, scroll, set a range's value. Choosing a radio button or a tab is a
click: a View's own select action only draws it as selected. A click that
opens something that takes long is reported after 2 seconds as not answered.

**Web pages** in a WebView are read by WebView2's own provider, whose window
is a child of the app's. The WebView's node stays empty.

**A Binder transaction larger than 1 MiB** now fails with
`BR_FAILED_REPLY`, as in the kernel's driver, and the caller of a reply too
large is told. It had failed the write itself, which ended the app.

## Consequences
- `crates/andruna-sysd/tests/screen_reader.rs` asks real windows as a client
  does. No test starts a screen reader: what Narrator and NVDA say needs a
  listener.
- Any program of the user that may read windows can read an app's, as it can
  every Windows program's. That is how UI Automation works.
- Windows that sysd owns (`window_owner=sysd`) are not read.
- The rest is in the quality debt list, "Screen readers".

## Alternatives
- **The provider in Java, in the app's runtime:** every question would wait
  for the runtime and often for the main thread, and COM calls would run on
  its threads.
- **sysd as the provider:** UI Automation wants the process of the window,
  and app data would be parsed in the process that guards all apps.
- **Pushing the whole tree on every change:** costs an app its scrolling
  speed, and most of it is never read.
