# 0163 - The app's window starts below the title bar

**Status:** accepted, 2026-12-04 (maintainer decision); "Title bar
color" amended by [ADR 0166](0166-title-bar-in-the-app-color.md)

Amends [ADR 0031](0031-freeform-window-configuration.md) (bounds and
caption) and [ADR 0086](0086-task-windows-in-the-window-service.md) (the
`window` line and the insets the window service reports).

## Context
ADR 0031 made the Android window the whole client area of the task window
and reported the opaque 32 DIP title bar over its top as a `captionBar`
inset. Apps that keep their content clear of the system bars with
`systemBarsPadding` or `safeDrawingPadding` include the caption bar and
look right. Many edge-to-edge apps (target SDK 35 and later) pad their top
bar with `statusBarsPadding` only; on Andruna the status bar inset is zero,
so their top bar is drawn under the title bar and cut. A forum user's app
(target SDK 35, edge to edge) shows exactly this. On Windows, a program's
client area starts below its title bar; Android apps should get the same.

## Decision
- **Bounds.** The Android window is the client area of the task window
  below the title bar and above the bottom bar (ADR 0145): its
  `WindowConfiguration` bounds, app bounds and the surface the app draws
  into. `screenWidthDp`, `screenHeightDp`, `smallestScreenWidthDp`,
  orientation and screen layout are computed from that area, for every
  target SDK (there is no decor inset left to subtract for older apps).
- **No insets.** The window service reports no inset sources for a task
  window: no `captionBar`, no `statusBars`, no `navigationBars` (the touch
  keyboard over the window is one: ADR 0271). Edge to
  edge and inset layouts look the same, and no padding choice can put an
  app's content under the title bar.
- **Bottom bar.** Unchanged: it was already outside the app's window and
  is not an inset (ADR 0145). Both bars are now handled the same way.
- **Title bar.** Drawn by the compositor in its own area above the app's
  surface, with the same look: Mica, Windows' caption buttons and Snap
  Layouts, the back button, the title, right-to-left mirroring. App pixels
  placed above the window's top (a popup moved up, an oversized surface)
  are clipped, so nothing of the app shows in the title bar.
- **Title bar color.** The title bar does not take the app's color from
  the app's pixels (it never did: it was opaque). The compositor keeps its
  existing explicit caption color (`WindowSpec::caption_color`), which no
  production path sets today; the default is the Windows style (Mica,
  light or dark with the Windows theme). Taking a tint from the app's
  theme (`colorPrimary`, `statusBarColor`) would need the window service
  to forward the color of the resumed activity on every change; it is not
  done here and can be added under its own decision.
- **Sizes.** Window size presets (ADR 0109) and minimum sizes (ADR 0110)
  were already the app's size plus the title bar; they now give the app
  exactly that size (a phone preset is a 412x915 dp app window for every
  target SDK, it was 412x947 dp for edge-to-edge apps). Maximized,
  snapped and letterboxed layouts place the app's area below the title
  bar.
- **Protocol.** sysd's `window` line to the system server drops the
  caption field; the control protocol version becomes 2.

## Consequences
- An edge-to-edge app that pads with `statusBarsPadding`, or not at all,
  shows its top bar whole below the title bar.
- An edge-to-edge app's window is 32 dp shorter than before; it no longer
  draws behind a bar it cannot see through. Apps that relied on a
  `captionBar` inset now get zero and lay out from the top of their window,
  which is where the title bar ends.
- Android's transparent caption bar
  (`APPEARANCE_TRANSPARENT_CAPTION_BAR_BACKGROUND`) is not offered: the
  app's surface does not extend under the title bar.
- Changing any of these values changes what applications see and needs a
  new ADR.
