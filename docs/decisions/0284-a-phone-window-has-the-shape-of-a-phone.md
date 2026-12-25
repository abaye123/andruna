# 0284 - A phone window has the shape of a phone, bars included

**Status:** accepted, 2026-12-24 (maintainer decision of 2026-12-24;
amends ADR 0109's portrait phone preset).

## Context
ADR 0109 gives an app in a portrait phone window 412 x 915 dp, the 20:9 of
a phone's whole screen. On a phone the status bar and the navigation bar are
inside that screen. In Andruna the caption and the bottom bar come on top of
it (ADR 0145, ADR 0163), 32 dp each, so the window was 412 x 979: about
21.4:9, taller and slimmer than any common phone. The maintainer saw it as
too narrow.

## Decision
- The portrait phone preset is 412 x 829 dp of content. With both bars the
  window is 412 x 893, the 19.5:9 of a current phone's screen.
- The width stays: 412 dp is what apps' phone layouts are drawn for, and a
  wider window would be a screen most phones do not have.
- The landscape phone (915 x 412) and the tablets do not change. In
  landscape the bars would leave less than 360 dp of height.
- A saved placement with exactly the size new windows had before (a window
  that was only moved) gets the new size at its place, as in ADR 0264. Any
  other saved size is the user's and stays.
- An activity's attributes that arrive after the window opened resize it
  with the room for the bottom bar, as when it opened; that room was lost.

## Consequences
- An app sees about what it has on a phone between the system's bars. Lists
  show about 9% less without scrolling; the user can make the window taller
  and it is remembered.
- The preset fits more screens unscaled: 893 dp instead of 979.
