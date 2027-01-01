# 0293 - An open screen keeps its size

**Status:** accepted, 2027-01-01: the maintainer approved the rule; details
proposed. Amends [ADR 0110](0110-every-window-resizable.md) (apps that lock
an orientation) and [ADR 0031](0031-freeform-window-configuration.md).

## Context
An activity that does not take a size change itself is created again when
its window crosses one of its size buckets, as on Android. Many apps lock
their screens to portrait; on a phone such a screen never changes its size,
so nobody saw that it cannot be created a second time. In report 234 a
banking app's screen opened at 360x576 dp, got 342x608 dp a second later
(the letterbox of a wide window on a 1080p monitor) and threw in `onCreate`.
Dragging an edge, Snap and a monitor of another scale do the same.

Android has a mode in which an activity keeps the configuration it was
launched with and is scaled (size compatibility). By default it is for apps
that are not resizeable; we have it for those (ADR 0031).

## Decision
- **An activity that locks its orientation keeps the size and density it
  opened with until it is closed.** Whatever the user does to the window,
  its configuration does not change; its picture is scaled uniformly, up or
  down, to the largest that fits, centered.
- **A screen opened later takes the size the window gives it then**
  (ADR 0110's rules). One that comes back to the front has its own again.
- **"Fit to window"** shows in the title bar while the window would give the
  activity a size that differs by more than 8 dp, or another density. It
  takes the window's size; the activity gets a real configuration change,
  which creates it again unless it takes the change itself or the change
  stays within its size buckets. The tooltip
  says so.
- **Not for** an activity that says it takes sizes: it handles
  `screenLayout`, `screenSize` and `smallestScreenSize`, or has
  `android.supports_size_changes`. Nor for one that locks no orientation:
  a phone creates it again at every turn. Both follow the window as before.
- **Another orientation** asked for at run time takes a new size.
- **Who does what.** The system server names each opening with a number and
  says it with the activity's window attributes (`<hold>`); the window takes
  the size in the same step as the attributes, so no resize comes between.
  An activity covered by one that shapes the window hears of no size, also
  not through the window service, which gives its windows its own.

## Consequences
- An open screen may have margins and a slightly softer picture after a
  resize, and shows no more content until it is opened again or fitted.
- A change of language, dark mode or font size still creates activities
  again, as on a phone.
- The window protocol is version 5.
