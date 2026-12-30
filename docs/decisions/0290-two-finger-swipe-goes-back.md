# 0290 - A two-finger touchpad swipe goes back, when turned on

**Status:** accepted, 2026-12-30. Builds on
[ADR 0217](0217-touchpad-gestures-through-directmanipulation.md).

## Context
A user asked for a two-finger swipe to the left in place of the back
button. Android phones go back with a swipe from either edge of the screen;
Windows browsers go back with two fingers moving right. On a touchpad the
same movement also scrolls an app sideways (picture rows, wide tables), and
Andruna cannot know whether the content under the pointer scrolls that way.

## Decision
- **A setting, off by default**: "Swipe with two fingers to go back" on the
  manager's settings page, with Off, Swipe left and Swipe right. It is the
  line `swipe_back=off|left|right` of `window-settings.txt`; sysd applies a
  change to open windows, as it does the title bar setting. The window
  protocol is version 4 (`Settings::swipe_back`).
- **The gesture** (`input::pointer::TouchpadGestures`): with the setting on,
  the first 8 dp of a two-finger gesture are held back. A gesture that then
  goes the chosen way, at least twice as far sideways as up or down, is the
  swipe: the app sees none of it, and after 80 dp Back is sent, once per
  gesture. Anything else is the scroll or pinch it was before, with the held
  part included, and stays one until it ends.
- **Back is the back button's**: it closes the touch keyboard first, else
  the app gets `KEYCODE_BACK` from the system.

With the setting off nothing changes: a scroll starts with the first pixel.

## Consequences
- While it is on, an app does not scroll sideways in the chosen direction by
  touchpad. The other direction, the horizontal wheel and dragging still do.
- A swipe that begins while an earlier scroll still coasts belongs to that
  scroll (Windows reports them as one gesture).
- Needs a precision touchpad with DirectManipulation, as ADR 0217. Touch
  screens are not covered: there two fingers belong to the app.
- Windows offers no way to inject touchpad contacts, so tests feed the
  gesture's updates; the feel (80 dp, the direction) needs a real touchpad.
