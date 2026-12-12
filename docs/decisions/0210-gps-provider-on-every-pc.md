# 0210 - The gps provider on every PC

**Status:** accepted, 2026-12-13, by the maintainer's choice of this option
(one of three: keep Android's answer, this one, or a warning at install).
Amends [ADR 0136](0136-location-from-windows-and-chosen-by-hand.md).
Amended 2026-12-13, by the maintainer's answer: a chosen place reaches
`gps` on a PC with a GNSS device too.

## Context
ADR 0136 offers the `gps` provider only when Windows reports a GNSS device,
as a device without GPS does. Most PCs have none, so
`requestLocationUpdates("gps", ...)` throws `IllegalArgumentException`
there. Apps written for phones assume `gps` exists. A tracking app (a
background geolocation plugin) asks `gps` in a `CompletableFuture` stage
that catches only `SecurityException`, and calls `startForeground` after
it. The exception is swallowed, `startForeground` is never called and the
app ends 30 s later with `ForegroundServiceDidNotStartInTimeException`.
Its manifest requires `android.hardware.location.gps`, so on Android it
would not install on such a device; Andruna installs it anyway (ADR 0138).
microG also asks `gps` only for its updates (ADR 0209).

## Decision
- **Every PC offers `gps`.** It is in `getAllProviders`, `getProviders`
  and `hasProvider`, and listeners, pending intents, `getCurrentLocation`
  and `getLastKnownLocation` accept it.
- **What it serves without a GNSS device:** what `network` serves, that
  is, Windows' position with the accuracy Windows reports, or a location
  the user chose for the app or for all apps (with its accuracy, marked as
  mock). No precision is made up: a Wi-Fi fix of 60 m reaches the app as
  60 m.
- **Its properties say what it is.** `getProviderProperties("gps")`
  without a GNSS device: `ACCURACY_COARSE`, `POWER_USAGE_LOW`, needs a
  network, no satellites, no altitude, speed or bearing support (Windows'
  Wi-Fi and IP positions have none). `getProviders(criteria)` and
  `getBestProvider` match on them as Android does, so a fine-accuracy
  criterion does not pick this `gps`.
- **No fake satellites.** `registerGnssStatusCallback` and the NMEA
  listener are taken and never called, as on Android without a GNSS
  engine; `getGnssCapabilities` stays empty and the hardware year 0. Windows'
  location API gives no satellite data, so this holds on a PC with a GNSS
  device too.
- **`android.hardware.location.gps` stays undeclared without a GNSS
  device.** The feature tells that the hardware exists. Apps read it to
  offer satellite views or to explain a missing receiver, and an app that
  needs real satellites should know it has none. Apps that do not check it
  now work, and those that check it fall back to `network`, which serves
  the same positions. This can be revisited; it is one line in
  `crates/andruna-sysd/src/features.rs`.
- **Everything else applies to `gps` as to the other providers:** the
  location permission, approximate location (coarsened to about 2 km), a
  chosen place, the location indicator, Windows' location switch (the
  providers' enabled state), ADR 0209's fused path and the WebView's page
  geolocation.
- **A PC with a GNSS device:** `gps` serves its satellite fixes only
  (never a Wi-Fi or IP position), with the properties of a satellite
  provider, and the feature is declared. **A chosen place (amended
  2026-12-13)** reaches it as it reaches the other providers: the place
  chosen for the app, else the one for all apps, with its accuracy,
  marked as mock and coarsened for approximate location. The user chose
  where the apps are; a satellite fix that says otherwise would undo that
  choice for the apps that ask `gps`.

## Consequences
- Apps that ask `gps` get positions on every PC. The tracking app above
  gets into the foreground with a position instead of timing out.
- microG's updates (which come from `gps`) get Windows' position on a PC
  without GNSS, and its settings check should no longer find high
  accuracy unavailable (read from its code, not measured).
- An app may read `gps` as satellite-precise without checking the
  accuracy of each fix. It gets the true accuracy, and so the same
  disappointment as on a phone indoors. This is the price of not throwing.
- A chosen place now reaches every provider on every PC, so microG's
  `gps` requests get it too (the place for all apps).
- Verified on the production path by
  `crates/andruna-sysd/tests/location_app.rs`, which adds a location
  foreground service that asks `gps` before `startForeground`; the GNSS
  branch, which CI machines lack, by the unit test
  `a_chosen_location_reaches_gps_with_gnss` in
  `crates/andruna-sysd/src/location.rs` (a stand-in GNSS device).
