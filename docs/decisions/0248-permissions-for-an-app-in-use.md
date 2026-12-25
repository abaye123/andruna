# 0248 - The camera, the microphone and the location are for an app in use

**Status:** proposed 2026-12-23; the behaviour (as Android's "While using
the app" and "Only this time") was approved by the maintainer on 2026-12-22

## Context

The dialog offered "While using the app" and "Only this time", but an app
that was allowed kept the camera, the microphone and the location for as long
as its process ran, also with no window (ADRs 0134, 0136). On Android these
permissions hold only while the app is in use. AOSP's rules at the pinned tag
(OomAdjuster, AppOpsUidStateTracker, ActiveServices):

- A process may use all three while one of its activities is in sight.
- Without one it may use what its foreground services' types say
  (`camera`, `microphone`, `location`), when such a service was started while
  the app was in use. An app targeting less than API 30 needs no type for the
  camera and the microphone.
- A binding with `BIND_INCLUDE_CAPABILITIES` passes this on; up to API 29
  every binding does.
- What a process gains holds at once; what it loses, after 5 seconds.
- An app that is not in use hears silence, cannot open a camera and loses the
  one it has open (`onDisconnected`), and gets no positions.
  `ACCESS_BACKGROUND_LOCATION` gives the location without use.

## Decision

- **The system server decides, sysd enforces.** The system server derives
  the state from its activities, services and bindings
  (`WhileInUse`, `ProcessStates`) and tells sysd in `while-in-use` lines.
  sysd captures and locates for apps, so nothing in the app's process can
  change the answer (`apps/in_use.rs`).
- **Until sysd is told, nothing is allowed**, and nothing after the system
  server ended. Opening a camera waits up to 2 seconds for the line, since an
  app may open it as its activity comes up.
- **What an app sees is Android's.** The microphone's stream goes on with
  silence. A camera does not open (`onError` with `ERROR_CAMERA_DISABLED`), and a running one is
  closed, so that its light goes out. A location request stays registered and
  delivers again as soon as the app is in use. `checkSelfPermission` stays
  granted; the app op is `MODE_FOREGROUND`, allowed or ignored by the state.
- **A recording that goes on** needs what Android asks for: a foreground
  service with the type `microphone`, started while the app is in use.
  A service such as this that is started in the background is refused from
  API 34 on (`SecurityException`) and gives nothing before. After a click on
  the app's notification a start counts as in use for 10 seconds.
- **The location all the time is a question of its own**, "Allow all the
  time", asked when the app requests `ACCESS_BACKGROUND_LOCATION` and only
  once it holds the location for good. It has its own switch on the app's
  page, off until the user turns it on; an app targeting less than API 29,
  which cannot ask, gets the switch too. Taking the location back takes this
  back. Android opens its settings for this question instead of a dialog.
- **Grants from before stay.** Such an app keeps the camera, the microphone
  and the location while it is in use, and loses them in the background: that
  was never what the dialog said.
- **microG** has the location all the time from its installation, as the
  system app it stands for; for whom it delivers is ADR 0209's question.

## Consequences

- An app that recorded in the background without a foreground service of the
  type hears silence now, as on a phone.
- A process without the framework (Andruna's tools and tests) has no
  activities and is not limited.
- What a foreground service may use is decided when it is started and stays
  until the service is destroyed, as Android keeps it: one that was started
  in use keeps the microphone for as long as it runs, however long ago the
  app was left. Its notification says that it runs.
- A position is given only if the app may still have it when Windows has
  found it, which can take a minute.
- "Only this time" ends with the app's process, not a minute after it was
  left as on Android.
- A page in a WebView: WebView2 captures by itself, so sysd tells the app's
  process and its WebView host has the browser end the captures (the tracks
  get `ended`). Nothing says when a granted device opened, so that is repeated
  while the app is away: every 3 seconds ten times, then every 30. A request
  is refused while the app is not in use, after the 2
  seconds a camera waits too. That a page hears no silence but has to ask
  again is in the quality debt.
- `AudioRecordingConfiguration.isClientSilenced` does not report the silence
  (quality debt).
- Verified on the production path by
  `crates/andruna-sysd/tests/while_in_use.rs`. The microphone's silence is
  tested on the frames sysd sends, not with a recording.
