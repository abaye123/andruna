# 0228 - Arrow keys as a touch joystick, per app

**Status:** accepted, 2026-12-18, by the maintainer.

## Context
Many games take only touch input: their stick is a region of the screen
where a finger goes down and drags. On a PC without a touch screen such a
game cannot be steered, and the arrow keys it gets as key events do
nothing. Remapping in the app is not possible; the mapping has to be
Andruna's, and it must look to the app like a real finger.

## Decision
- **Per app, off by default.** The manager's app page has "Arrow keys as
  a touch joystick", with "W, A, S and D too" and the stick's size. They
  are lines of `window-settings.txt` (written by the manager):
  `joystick.<package>=arrows|arrows_wasd` and
  `joystick_radius.<package>=<percent>` (2 to 50, of the app window's
  shorter side; default 12). sysd reads them when it opens a window and
  applies a change to open windows, as it does the title bar setting.
- **The stick's center** is chosen in the window: the window menu (Alt+Space
  or a right click on the title bar) has "Set stick position" while the
  joystick is on; the next click or touch in the app's window sets the
  center (a crosshair cursor shows meanwhile, Escape cancels) and does not
  reach the app. The center is kept as fractions of the app window's width
  and height, so it stays on the game's stick when the window is resized.
  sysd saves it in `joystick\<package>.txt` (`x=`, `y=`); "Reset stick
  position" in the manager deletes it. Default: 20% from the left, 75%
  from the top.
- **The mapping** (`andruna-compositor`, `input::joystick`): a stick key
  going down puts a finger down at the center and moves it by the radius
  in the direction of the held keys (two keys: a diagonal of the same
  length; opposite keys cancel out, the finger stays at the center); when
  the last stick key goes up the finger lifts (`ACTION_UP`). Stick keys
  are the arrow keys, and W, A, S, D when chosen. They are not key events
  for the app while the joystick is on. A key pressed with Ctrl, Alt or
  Windows held is not the stick's (Alt+Left stays Back); a key's up goes
  where its down went. Losing the keyboard focus lifts the finger.
- **One touch screen.** The finger is a contact of the window's touch
  screen with its own Windows-side id (`STICK_POINTER_ID`); its Android
  pointer id is the lowest free one, as for any contact. While the
  joystick is on, the mouse's left button is a finger of the same touch
  screen too (no hover events while it is held), so a click while
  steering is `ACTION_POINTER_DOWN` of the same gesture, as a second
  finger on a phone would be; real touch contacts join the same way. The
  right and middle buttons, the back and forward buttons and the wheel
  stay the mouse's.
- The same path serves Windows' input and the background driver
  (ADR 0164), and both window owners (ADR 0172): for an app-owned window
  sysd sends the settings with `ToApp::Joystick` and the app reports a
  chosen center with `FromApp::JoystickAnchor`, which sysd checks (finite,
  0 to 1) before saving.

## Consequences
- Touch-only games can be steered from the keyboard and clicked with the
  mouse at once, with no change to the app.
- While the joystick is on, a game that reads mouse events (tool type
  mouse, hover) sees fingers instead; this is the point of the setting,
  and it is off by default.
- The finger jumps from the center to the circle in one move. A game
  that needs a slower drag to recognize its stick would need intermediate
  moves; none was seen so far.
- The stick's center is chosen by pointing; there is no on-screen overlay
  showing where it is.
