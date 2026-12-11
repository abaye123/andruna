# 0209 - Fused location answered by Andruna, per app

**Status:** proposed, 2026-12-11. Nothing of this is built.

## Context
Many apps ask Google Play services for the location, so microG
([ADR 0178](0178-microg-fetched-pinned-and-installed.md)) answers them. A
place the user chose for one app
([ADR 0136](0136-location-from-windows-and-chosen-by-hand.md)) does not
reach it then: sysd sees microG asking, not the app.

### Verified
In the code of the pinned microG (0.3.18.252432): the bytecode of the APK we
install, or the published source of the same tag. None of it was measured in
a running app, except where stated.

- **microG merges its clients into one request**: the finest granularity, the
  highest priority and the shortest interval of all of them.
- **That request carries no client.** The clients' `WorkSource`s are merged
  too, but go only to microG's own network location service. The request to
  Android has an interval and a quality.
- Updates come from the `gps` provider only. `network` is used only without
  microG's own network location, which this build has and which is off online
  by default ([ADR 0182](0182-microg-on-by-default.md)). Without a GNSS
  device there is no `gps`, so no updates from Windows' position. The last
  location is read from Android when microG starts, or after its own
  permission screen.
- microG wants `ACCESS_BACKGROUND_LOCATION` for itself before a last location
  or updates, and opens its permission screen without it. Andruna never
  grants that permission.
- The settings check describes microG, not the app: it looks at microG's own
  permissions, says that network location is usable whatever Windows'
  setting is, and answers `SETTINGS_CHANGE_UNAVAILABLE` to a fine,
  high-accuracy request when the PC has no GNSS device.
- Geofencing is not implemented: the call is logged and its callback never
  called. Activity recognition, transitions and sleep are not implemented
  either, but answer success.
- microG checks the calling uid against the package name in the request, so
  another process cannot pass an app's calls on.
- Guest test `microg_app.rs`: an app got a place chosen for all apps through
  a freshly started microG, and did not get one chosen for it alone.

### Assumed
- Google's client library inside apps binds and calls as microG's client code
  does. The guest test uses microG's client, not Google's.
- It does not mind that the service's binder is a local object. Stage 1
  checks both first.

## Decision (proposed)

### Where the request is taken over
In the app's own process, in Andruna's `framework.jar`. The app binds
`com.google.android.gms.location.internal.GoogleLocationManagerService.START`
in `com.google.android.gms`, and microG is bound as today. Before the app's
`ServiceConnection` gets the binder, the framework wraps it, only for this
action and only when the package is the genuine microG of
[ADR 0179](0179-microg-signature-for-microg-only.md). The wrapper looks at
the connect call (`IGmsServiceBroker`) and wraps the
`IGoogleLocationManagerService` that comes back. Location calls go to
Android's `LocationManager` as the app itself; every other transaction goes
to microG unchanged, from the app, so microG's caller check holds.

The system server and sysd then treat the request as any direct one:
permission, approximate location, chosen place and indicator need no new
rule and no new trust.

### Which calls

| Calls of `IGoogleLocationManagerService` | Answered by |
|---|---|
| `getLastLocation*` | Andruna, the `fused` provider; no position is null, as documented |
| `getCurrentLocation*` and its cancel token | Andruna, with the request's age and duration limits |
| `requestLocationUpdates*`, `updateLocationRequest`, `registerLocationUpdates` forms with a listener or a callback, and their removal | Andruna |
| The same with a `PendingIntent` | Andruna from stage 3, microG until then |
| `getLocationAvailability*`, `flushLocations` | Andruna |
| `requestLocationSettingsDialog` | Andruna from stage 2: the app's permissions and Windows' setting; a missing GNSS device is reported as absent, and is no reason to refuse when Windows has a position. With `needBle`, microG |
| `addGeofences*`, `removeGeofences*` | microG: the app gets no answer (question 2) |
| Activity, transition and sleep updates | microG: the app is told success and gets no events (question 2) |
| `setMockMode*`, `setMockLocation*` | microG: told success, no effect |
| Device orientation, accuracy switch, anything unknown | microG, unchanged |

Andruna never reports success for a request it did not register. An error
from `LocationManager` becomes the documented status code, a missing
permission a `SecurityException`.

### Finding it, and identity
Apps find nothing new. The package, its certificate, its version and the
component that is bound are microG's, and microG is really bound. No app code
is changed, so an app's check of itself is not affected, and no integrity
verdict is made or altered. An app that inspects the class of the binder can
see that it is local; we do not hide that.

### Alternatives
- **A service of ours in the system server or a package of its own, bound in
  place of microG.** It cannot pass the remaining calls on (the caller
  check), so it would have to replace the whole interface. Rejected.
- **A patched microG.** Loses microG's signature, and with it ADR 0179, and
  every update becomes our build. Rejected.
- **Our client classes in place of the app's.** Changes the app's code and
  fails its integrity checks; the classes are renamed in most apps. Rejected.
- **Ask microG to pass its clients on to Android.** Worth proposing there, but
  one merged request has several clients and one answer. Not enough alone.
- **Leave it, with the picker's notice.** No cost, and no correct place per
  app.

### License
The interface (names, transaction numbers, parcel layouts) is written from
microG's published source, `play-services-location` and
`play-services-basement` of the pinned tag, Apache-2.0 (the files we read
carry that SPDX header), and recorded in `THIRD_PARTY_NOTICES`. Each file's
header is checked when it is used. Behavior comes from Google's public API
reference. Google's client library is not decompiled or copied; it is used
only as a black box in a test.

## Stages
Sizes are estimates of agent work, including tests and a farm run.

1. **Last and current location, listener and callback updates** (5-7 days;
   the first day checks the two assumptions, and a failure stops the work).
2. **The settings check** (2-3 days).
3. **Updates by `PendingIntent`** (3-4 days): the system server has to deliver
   them after the process ended, with the extras the client library reads.
4. **Clean-up** (1 day): the picker's notice and the uses sysd remembered
   apply only to what still goes through microG; policy, docs and quality
   debt are updated.

**Tests:** host tests of every parcel read and written, against microG's own
classes; `microg_app.rs` with two apps at once, each with its own place, one
with approximate location, one without permission; the indicator on each;
removal and process end; an app built with Google's client library; the app
sweep.

**Risks:** a client library version with other transactions or parcel
versions (unknown ones go to microG, so such an app is no worse off than
today); a request split between both sides, when it is added here and removed
there (the wrapper keeps its own list); an update of microG that changes the
interface (the host test fails with the new pin); microG's own map layer may
get the location another way (not examined).

## Questions for the maintainer
1. **Build it, for every app?** Recommended: yes, on for all apps without a
   setting, stage 1 first.
2. **Geofencing and activity recognition: leave microG's answers, or answer
   that they are unavailable?** Recommended: answer with the documented error
   (`GEOFENCE_NOT_AVAILABLE`, or a failed status), in stage 2. This goes
   beyond location, but today apps wait forever or are told a success that is
   not true.
3. **Updates by `PendingIntent` when the app is not in use?** Recommended: the
   same rule as for an app that asks Andruna itself, with no background
   location grant.

## Consequences
- Each app gets its own place, accuracy and indicator, and Windows' position
  on a PC without GNSS, where microG gives no updates from it today.
- microG's permission screen no longer appears for these requests.
- Andruna maintains part of an interface that Google can change.
