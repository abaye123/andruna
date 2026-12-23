# 0134 - Runtime permissions, and audio capture brokered by sysd

**Status:** proposed, 2026-12-02

## Context
ADR 0114 measured that an AppContainer does not stop a process from
capturing audio: Windows' audio service checks the `microphone`
capability only for processes with a package identity. The maintainer
asked to try a less privileged AppContainer (LPAC) first, and capture
brokered by sysd after the `RECORD_AUDIO` check if LPAC does not hold.

LPAC does not hold (ADR 0114, "LPAC, measured"): output works with four
LPAC capabilities, but loopback capture of other programs and the
microphone still open without the `microphone` capability.

The `RECORD_AUDIO` check itself meant nothing yet: andruna-pkg recorded
every permission a manifest requests as granted, sysd announced that
list, and the system server granted by it. `requestPermissions` never
asked the user, though sysd's permission dialog (ADR 0070) existed.

## Decision
**Runtime permissions, as on Android.**
- andruna-pkg keeps the user's answers in the package record
  (`RuntimeState`): granted, granted only this time, and denials per
  permission. An update keeps them for permissions still requested.
- `andruna_pkg::permissions::RUNTIME` lists the runtime permissions
  Andruna asks for, with their group and whether "Only this time" is
  offered. It holds `RECORD_AUDIO` now; location joins by adding rows.
  Other requested permissions are granted at install, as before.
- An app targeting API 23 or later holds a runtime permission only after
  the user allows it. An app below API 23 holds it from install, as on
  Android.
- The system server answers `ACTION_REQUEST_PERMISSIONS` itself
  (`PermissionRequests`, as `Pickers` answers pickers) with a broker call
  (`PERM_REQUEST`). sysd answers it as Android's permission controller
  does:
  - not requested in the manifest: denied;
  - already held: granted, no question;
  - denied twice: denied, no question ("don't ask again", Android 11);
  - otherwise one dialog per permission group, shown by the manager.
    "Allow" is stored, "Only this time" lasts until the app's process
    ends, "Don't allow" counts a denial. Closing the dialog, or no
    manager, denies without counting.
- sysd stores the answer and announces the package's permissions to the
  system server; the system server also adds the grants at once, so
  `onRequestPermissionsResult` and `checkSelfPermission` agree.
- Revoking from the manager's app page comes later; the record already
  holds what it needs.

**Capture brokered by sysd.**
- Every app process gets two private channels to sysd (control and
  data, inherited handles as ADR 0036). Opening an input stream sends a
  request; sysd checks the permission (`Supervisor::may_use`), opens the
  default microphone itself and sends the frames back.
- An app targeting API 23 or later must hold `RECORD_AUDIO`. An app
  below API 23 holds it, but sysd asks the user once, at its first
  capture, with the same dialog, and keeps the answer: Windows shows a
  consent before a program uses the microphone, and a legacy app must
  not record without one either.
- Loopback capture (what other programs play) is never offered.
- Windows' own consent applies too: sysd is a desktop program, governed
  by "Let desktop apps access your microphone". (Windows did not list the
  capturing test processes in its microphone consent store, as in ADR
  0114's measurement; not verified for sysd as installed.)
- AudioRecord, AAudio input and OpenSL ES recorders use it. Without the
  permission an AudioRecord stays uninitialized, AAudio answers
  `AAUDIO_ERROR_UNAVAILABLE`, OpenSL ES answers `PERMISSION_DENIED`.

**LPAC** stays an option of the launch (`ANDRUNA_LPAC=1`), off by
default, with the capabilities audio output needs; it is not a capture
boundary.

## Consequences
- The honest path goes through the user's consent. An app's own native
  code can still open WASAPI in its process (ADR 0114's bypass); a
  package identity per app (ADR 0114, option 2) would close it, and is
  recorded as quality debt.
- Capture costs a copy and a pipe hop per period: the first 10 ms of
  frames arrive 20.9 ms after start through sysd, 20.0 ms in the process
  (best of 5, `tests/capture_channel.rs`).
- Apps that requested `RECORD_AUDIO` were treated as holding it; after
  this change apps targeting API 23 or later must ask, as on Android.
- Location (`ACCESS_FINE_LOCATION`, `ACCESS_COARSE_LOCATION`) plugs into
  the same table, dialog and check.
- `shouldShowRequestPermissionRationale` answers from sysd's record (the
  `package` control line names the permissions denied once).
- Verified on the production path by `tests/audio_capture.rs`: a
  targetSdk 36 app is refused by AudioRecord, AAudio and OpenSL ES, is
  denied, then allowed "only this time" and records 500 ms on each
  (22560 frames, 22560 frames, 48 buffer callbacks), and the grant ends
  with its process.

## Amendment of 2026-12-23: the other dangerous permissions
The rest of Android's dangerous permissions were still given at install, so
an app believed the user had agreed to something nobody asked. They are now
asked for in the same dialog, by Android's groups, with a switch on the
manager's page of the app: notifications, calendar, files (`STORAGE`, and
from API 33 photos and videos, and audio), phone, call log, SMS, body
sensors and physical activity; `GET_ACCOUNTS` joins the contacts, and
`NEARBY_WIFI_DEVICES`, `UWB_RANGING` and `RANGING` nearby devices.

- What Android decides by the app's target is decided so here
  (`andruna_pkg::permissions::rule`). An app targeting API 32 or lower has
  its notifications on until the user turns them off, also when its manifest
  does not mention `POST_NOTIFICATIONS`; before this change such an app
  showed none. (Android asks when it makes its first channel; here the
  switch is the user's way.) The storage permissions are refused without a
  question from API 33 on, and `BODY_SENSORS_BACKGROUND` always.
  Background location has a question of its own, and the camera, the
  microphone and the location are for an app in use
  ([ADR 0248](0248-permissions-for-an-app-in-use.md)).
- **Apps already installed.** Those that had notifications keep them, as
  Android 13 kept those of the apps on a phone. The other groups are asked
  for when the app requests them next. An app whose update begins to target
  API 33 keeps notifications that were on, and what the user allowed for
  files holds for photos and videos and for audio. One that goes back below
  API 33 does not turn on notifications nobody allowed.
- **An update that would stop asking is refused**: one that targets an API
  level below 23 in place of a version that asks (Android's
  `INSTALL_FAILED_PERMISSION_MODEL_DOWNGRADE`).
- A permission with a `maxSdkVersion` below this Android version is not
  requested, also of apps installed before this was looked at.
- microG, which Andruna ships, gets the new groups at install as a phone's
  own Play services do; location, contacts and devices are asked for as
  before.
- Turning notifications off does not end the app's process: nothing of them
  is open in it. Those shown go, and only the controls of what the app plays
  are still shown, as on Android.
- The permission, its app op and `requestedPermissionsFlags` give an app the
  same answer.
- A permission is not a capability: a PC has no telephony, SMS or body
  sensors, and the services say so after a permission is given too.
- Not asked for: the permissions of headsets. `ACCESS_LOCAL_NETWORK` is
  since [ADR 0247](0247-the-home-network-is-asked-for.md).
