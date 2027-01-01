# 0110 - Every app window is freely resizable

**Status:** proposed, 2026-12-02 (maintainer decision of 2026-12-02;
amends ADR 0031; apps that lock an orientation keep their size while open
since [ADR 0293](0293-an-open-screen-keeps-its-size.md))

## Context
ADR 0031 removed the resize border of windows of non-resizable apps
(`resizeableActivity="false"`) and let apps that lock an orientation
resize their window into the other orientation with nothing to keep their
layout. Users expect every Windows window to take the size and aspect
ratio they give it with the normal frame (edges, corners, Snap), and the
size they choose is remembered (ADR 0109).

## Decision
- **Every window has the normal resize frame**, for every app. The
  minimum client size is Android's freeform minimum (220 dp), or the
  activity's declared minimum when larger, plus the caption.
- **Resizable apps** get a real configuration change at the new size and
  orientation, as before.
- **Non-resizable apps** keep their fixed content size in dp (ADR 0031's
  size compatibility): in a larger window the content is centered below
  the caption; in a smaller one it is scaled down uniformly, never
  stretched, and the configuration does not change.
- **Apps that lock an orientation** (`screenOrientation` portrait or
  landscape, still resizable): while the window has that orientation they
  get the whole window. In a window of the other orientation they are
  letterboxed: the largest rectangle of their orientation at 16:9 (within
  their aspect ratio limits), centered below the caption, at its real
  size (no scaling); their configuration is that rectangle's size and
  their own orientation, so they never see the orientation they refused.

## Consequences
- The user decides every window's size and shape; the app decides how its
  content fills it, as on Android's desktop windowing.
- A letterboxed app shows the window's backdrop around its content.
- Changing these rules changes what applications see and needs a new ADR.
