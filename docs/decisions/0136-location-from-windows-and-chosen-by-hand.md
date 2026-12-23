# 0136 - Location from Windows, and a location chosen by hand

**Status:** proposed, 2026-12-02; the `gps` provider amended by
[ADR 0210](0210-gps-provider-on-every-pc.md) (every PC offers it)

## Context
ADR 0125 registered `location` with the answer of a device whose location
is off and that has no providers, until Windows' location service was
connected. ADR 0134 added runtime permissions and sysd's permission
dialog, and brokered the microphone through sysd, and said that location
plugs into the same table, dialog and check.

A PC often has no position source of its own: no GNSS receiver, and
Windows' Wi-Fi positioning depends on the network. On the development
machine, Windows answers only from the internet address (accuracy 50 km,
`PositionSource.IPAddress`, 4.3 s for the first answer). The maintainer
asked that when Windows has no position, the permission dialog says so and
lets the user choose a location: a city from an offline list, or a point on
a map that is downloaded only when the user opens it.

## Decision
**Positions from Windows, asked for by sysd.** sysd calls
`Windows.Devices.Geolocation.Geolocator` for the apps, as it captures the
microphone for them; app processes and the system server, in their
AppContainers, never call Windows' location. The system server's
`location` service forwards each request with the calling app over the
broker channel (`Call::Location`); sysd checks the permission and answers.

- Providers: `passive`, `network` and `fused`; `gps` only when Windows
  reports a GNSS device (`GUID_DEVINTERFACE_GNSS`), serving satellite fixes
  only. They are enabled when Windows lets desktop apps use location
  (`Geolocator.RequestAccessAsync`), or when the app has a manual location.
- `getLastKnownLocation` is the last position sysd received for any app;
  sysd never asks Windows for a position to answer it.
- `requestLocationUpdates` (listeners and pending intents),
  `getCurrentLocation`, `removeUpdates`, provider enabled changes, minimum
  distance, maximum updates and duration work as on Android; each update
  is a request to Windows at the request's interval (at least one second),
  which Windows answers from its own cache within that age.
- `android.hardware.location` and `android.hardware.location.network` are
  declared; `android.hardware.location.gps` is not.

**Permissions as on Android.** `ACCESS_FINE_LOCATION` and
`ACCESS_COARSE_LOCATION` join ADR 0134's runtime permissions (group
`LOCATION`, "Only this time" offered). An app with approximate location
only gets positions coarsened as Android's location fudger does: a random
offset (standard deviation 500 m, drifting 3% an hour), then the nearest
point of a 2 km grid, accuracy at least 2 km, no altitude, speed or
bearing. Precise location is asked for again after approximate location
was granted (Android's upgrade). `ACCESS_BACKGROUND_LOCATION` was never
granted to an app that asks at runtime; since
[ADR 0248](0248-permissions-for-an-app-in-use.md) it is a question of its
own.

**A location chosen by hand.** When Windows has no position, only a rough
one (worse than 5 km), or location is off, the location dialog says so
("No location sensor was found on this PC; you can choose your location
manually") and offers "Choose location...":

- an offline search of 7,342 cities in English and Hebrew (Natural Earth's
  populated places, public domain), each with the radius of its urban area
  as its accuracy;
- a detailed map only when the user opens it: Leaflet (BSD-2-Clause) in a
  WebView2 inside the manager, with OpenStreetMap's tiles from
  `tile.openstreetmap.org` (attribution on the map, Andruna's user agent,
  tiles only as the user looks at the map); a click picks a point, with ten
  screen pixels at the current zoom as its accuracy.

The user chooses it for the app or for all apps; the manager's app page
shows both and changes or removes them. sysd keeps them
(`system\locations.tsv`) and serves the chosen location instead of
Windows' position, with its accuracy, marked as a mock location
(`Location.isMock()`), since it was not measured. Every provider serves
it, `gps` included (ADR 0210, amended 2026-12-13).

## Consequences
- Apps get a real position when Windows has one, and an honest one when
  the user chose it: marked as mock, with the accuracy of the choice. Apps
  that refuse mock locations (some games, fraud checks) refuse it, as they
  would on Android.
- The dialog waits for Windows' answer when it has no recent one (up to
  4 s); a status check by an app that will ask starts it earlier.
- The map's tiles are fetched from OpenStreetMap only while the user looks
  at the map; the user's internet address and the area viewed reach
  OpenStreetMap then. The city search never uses the network.
- Not done: the "Precise" switch of Android 12's dialog, location
  indicators and the `PROVIDERS_CHANGED` broadcast, geofences, GNSS status
  and measurements and the geocoder (`isGeocodeAvailable` is false).
  Recorded in docs/plan/quality-debt.md. "While using the app" is enforced
  since [ADR 0248](0248-permissions-for-an-app-in-use.md).
- Verified on the production path by `crates/andruna-sysd/tests/location_app.rs`.
