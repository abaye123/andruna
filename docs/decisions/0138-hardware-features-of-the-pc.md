# 0138 - Hardware features follow the PC

**Status:** proposed, 2026-12-02

## Context
`PackageManager.hasSystemFeature` declared WebView, location, Wi-Fi and
Bluetooth. The compatibility scan (`cargo xtask compat-scan`) found apps
asking for touch screens, the microphone, GPS and `type.pc`; an app that
finds no touch screen and no faketouch may hide touch gestures or refuse to
run. The policy's rule 3: features describe what the PC and Andruna
really provide.

## Decision
sysd measures the PC when the system server starts and sends a `features`
control line; the system server declares those features with the others.
They are read once per process, as on Android.
- **Touch.** With a touch screen (`SM_MAXIMUMTOUCHES` > 0):
  `android.hardware.touchscreen`, `faketouch`, and the multitouch levels
  by the touch points (2: `multitouch` and `multitouch.distinct`, 5:
  `jazzhand`). Without one: `android.hardware.faketouch`, as Android on
  PCs declares it (the mouse taps and drags).
- **Microphone** when Windows has a default input endpoint (capture is
  brokered by sysd, ADR 0134).
- **GPS** (`android.hardware.location.gps`) only with a GNSS device, the
  same test the location service uses to serve satellite fixes from
  `gps` (ADR 0136; the provider itself exists on every PC, ADR 0210).
- **`android.hardware.type.pc`**: always.
- **Not declared** though the PC may have the hardware: a camera (there
  is no camera service yet), a gamepad (controllers do not reach apps
  yet), a compass. Each is declared when Andruna backs it.
- Apps whose manifest requires a feature the PC lacks install anyway, as
  a sideloaded APK does on Android.

## Consequences
- Apps see the PC's real touch, microphone and GPS hardware, and know they
  run on a PC.
- Hardware connected after the system server starts (a touch monitor, a
  GNSS receiver) is declared at its next start.
