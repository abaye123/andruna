# 0154 - The system server answers `input` when andruna_inputd does not run

**Status:** proposed, 2026-12-03

## Context
`InputManagerGlobal.getInstance()` looks up the `input` service and is
null when it is missing. `VelocityTracker.obtain()` then throws a
`NullPointerException` on `getVelocityTrackerStrategy()`, and every
scrolling view and switch obtains one, so an app crashes while its first
layout is inflated (DirGo did, at `SwitchCompat`, in a test run without
andruna_inputd). Android always has
`input`. andruna_inputd provides it (ADR 0054) when sysd starts it beside
servicemanager, and it answers the strategy with an empty string (the
default). Without andruna_inputd (a system root without it, a start that
failed, or a test harness that does not start it) nothing registered
`input`.

## Decision
- The system server has its own `input`, registered only when
  andruna_inputd has not registered one, the same rule as `input_method`.
  sysd starts andruna_inputd and waits for its services before the system
  server, so the order is fixed.
- It answers as Android's service does with no input devices known:
  `getVelocityTrackerStrategy` null (the property is unset, so the default
  strategy), `getInputDeviceIds` none, `getInputDevice` null, and
  `registerInputDevicesChangedListener` accepted, `hasKeys` none (added
  2026-12-23: its proxy cannot read an empty reply). Other methods take
  Android's unsupported path and are counted.

## Consequences
- `VelocityTracker.obtain()` works with or without andruna_inputd.
- Without andruna_inputd an app sees no input devices: `InputDevice`
  queries find nothing. With andruna_inputd nothing changes.
- tests/services-app obtains a `VelocityTracker` and computes a velocity;
  `system_services` runs it with andruna_inputd and without it.
