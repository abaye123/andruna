# 0054 - Interim input and input method services

**Status:** accepted, 2026-11-29
maintainer delegated the decision and reviews it)

## Context
The framework's `InputManager` asks the system `input` service for the
input devices (`getInputDeviceIds`, `getInputDevice`, with each device's
`KeyCharacterMap`), and `InputMethodManager` tells the `input_method`
service which editor has focus (`startInputOrWindowGainedFocus`, with the
editor's `IRemoteInputConnection`); the input method then edits through
that connection. The components spec puts Windows-facing services in Rust
behind the Rust AIDL backend, inside sysd. Neither a Rust Binder service
library nor sysd's system server exists yet, while libbinder and libinput
run as guest ELF. The compositor already produces the devices, the key
character map overlay of the Windows layout (Hebrew included) and the IME
composition and commit events.

## Decision
- **One guest process, `andruna_inputd`,** started by sysd as the
  `system` uid, registers `input` and `input_method` with servicemanager.
  It is C++ on libbinder and libinput, so parcels the framework reads with
  libinput (the `KeyCharacterMap` inside `InputDevice`) are written by the
  same code.
- **Hand-written `onTransact` for the methods the app side needs,** with
  transaction codes generated at build time from the framework's `.aidl`
  files (declaration order, explicit codes honored), and the parcels the
  generated Java proxies read and write:
  - `input`: `getVelocityTrackerStrategy`, `getInputDevice`,
    `getInputDeviceIds`, `getKeyCharacterMap`,
    `registerInputDevicesChangedListener` (InputManagerGlobal calls it
    before its first device query and throws if it fails), and
    `setPointerIcon` (answers false: the icon is not shown yet, so the
    hover path of every view does not throw);
  - `input_method`: `addClient`, `startInputOrWindowGainedFocus` (the
    input connection is taken from the binder objects at the end of the
    call, so the `EditorInfo` before it does not need to be parsed yet).
    The client gets `setActive(true)` when its window takes the focus and
    `onStartInputResult` with `InputBindResult.NO_IME`
    (`ERROR_NO_IME`), what Android's service answers when no Android
    input method is installed: the text comes from the Windows input
    method, so no input method session is bound.
  Every other method replied `EX_UNSUPPORTED_OPERATION` until the
  amendment of 2026-12-23 below.
- **Inputs from the compositor:** device descriptions as a text file
  (`andruna_compositor::input::devices::to_config`), the layout overlay
  as a `.kcm` file, and an IME channel: a sequenced-packet pipe (ADR 0053)
  carrying the compositor's IME events in its window-channel wire format.
- **IME text** becomes one-way `IRemoteInputConnection` calls on the
  focused editor: composition as `setComposingText(text, 1)` (0 when the
  caret is before the text), commit as `commitText(text, 1)`, end as
  `finishComposingText()`. The header's session id is 0, which is right
  for this design: `RemoteInputConnectionImpl` starts at 0 and advances
  only in `invalidateInput` on a bound input method session; without
  one the framework falls back to `restartInput`, a new connection that
  starts at 0 again.
- **sysd owns the process and the IME channel** (`andruna_sysd::input`):
  it starts andruna_inputd right after servicemanager when the binary is
  in the system root, writes the device text for the primary display and
  the overlay of the current layout, and forwards the task windows' IME
  events. A keyboard layout change from the compositor replaces the
  overlay file and sends a reload message (kind 0x40 on the same
  channel); andruna_inputd reloads the map, gives the devices with a key
  character map a new generation and calls the registered listeners'
  `onInputDevicesChanged`, as Android does.

## Consequences
- Apps get real device information and the user's keyboard layout
  through the framework's normal path, and Hebrew text from Windows input
  methods reaches the editor, without waiting for the system server.
- The service is replaced, method by method, when sysd's Rust services
  land; the device text and the IME channel stay as the compositor's
  interface.
- Open until the framework runs in app processes: caret positions inside
  a composition need `setSelection` with the editor's absolute offsets;
  `startInputOrWindowGainedFocus` should read the `EditorInfo` (input
  type, IME options) for the TSF input scope; pointer icons need a
  compositor cursor API.

## Amendment, 2026-12-23: no exception for a method that is not implemented
An `EX_UNSUPPORTED_OPERATION` reply is an exception in the app that made
the call. Android's service throws none for these calls, so no app expects
it, and many ask on their main thread: libraries that look for a navigation
bar (`KeyCharacterMap.deviceHasKey(KEYCODE_BACK)`), games that look for a
controller (`InputDevice.hasKeys`, `getVibratorManager`, `getLightsManager`)
and apps that list the keyboards (`getEnabledInputMethodList`). They ended.

- **A method that is not implemented is answered as the system server
  answers one** (ADR 0052): no reply, so the proxy gives null, 0, false or
  an empty list. The first call of each method is logged with its name. For
  the calls above this is also the right answer: the devices have no
  vibrators, lights, sensors or battery, and no Android input method is
  installed.
- **`hasKeys`** is implemented, as its proxy cannot read an empty reply. The
  keys of a device are the key codes the compositor sends for it, a `keys`
  line in the device text. The keyboard has Back, as Android's generic key
  layout does for the key browsers use, and there is no navigation bar to
  leave room for.
- **`getKeyCodeForKeyLocation`** gives the same key code: the compositor's
  key codes are positions in every layout.
- The system server's own `input` (ADR 0154) implements `hasKeys` too: no
  device, no key.

Verified in `crates/andruna-sysd/tests/input_services.rs` (the parcels) and
`window_keys.rs` (an app that asks through the public API).
