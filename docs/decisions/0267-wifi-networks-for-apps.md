# 0267 - Apps read, list and join Wi-Fi networks

**Status:** proposed, 2026-12-24; amends ADR 0124 (redacted names, no scans,
unknown state)

## Context
Apps that set up a lamp, a plug or a vacuum robot read the name of the
current network, list the networks in range and join the device's own
access point for a minute. Until now names were redacted, scans failed and
no network could be joined. A PC, unlike a phone, may have work that
depends on its Wi-Fi connection, so taking it away is the risk here.

## Decision
- **sysd owns the adapter** (new crate `andruna-wifi`) through Windows'
  WLAN API, behind the trait `Radio`; synthetic adapters exist only in
  tests. The system server asks over the broker channel. App processes
  never open the API. The radio stays the user's: no app switches it.
- **The PC goes back.** This is the main invariant: when an app lets go,
  loses its last process, or the system server or sysd ends in any way, the
  PC returns to the network it was on, and no profile of ours is left.
  - The app's network is joined with a *temporary* profile, which Windows
    does not store, named `Andruna temporary network` and a random number. The user's
    profiles are never read for keys, changed or exported; ours is the only
    kind that can be deleted.
  - Before the first change a journal (`system/wifi`) says which adapter
    and which stored profile to go back to. It holds the *name* of the
    user's profile and the app's network (to recognize it), no password,
    and is removed when the PC is back. A way back that fails is tried
    again until it works.
  - A second process (`andruna-sysd --settle-wifi`) waits for sysd's end
    and settles the journal; a sysd that starts settles what is left, and
    so does the uninstaller's stop. The network is not joined when that
    process cannot start or the way back is not known
    (`NoWayBack`: a connection that has no stored profile).
  - When the user chooses another network meanwhile, that choice stands.
- **The user decides each time.** A dialog names the app and the networks,
  and says that the PC leaves its network meanwhile. There is no "always",
  and Android's silent second connection to the same device is not done:
  on a phone it costs mobile data at most, here it takes the PC offline.
  Only an app the user sees, or its foreground service, can ask.
- **One app at a time.** The adapter is held by one join; a second app is
  asked about in turn and its join ends the first (which hears `onLost`),
  as on Android. The way back stays the user's network from before.
- **WifiNetworkSpecifier.** `requestNetwork` without the internet
  capability, with `CHANGE_NETWORK_STATE`: a name, a pattern, an access
  point, a band; open, OWE, WPA2 and WPA3 personal. The network exists for
  that app only (`network-app` line), without the internet capability, and
  sockets reach it by `bindProcessToNetwork`, `bindSocket` and
  `getSocketFactory` (ADR 0250's binding). A request that asks for the
  internet too is never satisfied, as on Android.
- **Names follow Android's location rule.** SSID, access point and signal
  need fine location from target API 29, fine or coarse before, and the
  app in use (ADR 0248). Else `<unknown ssid>` and `02:00:00:00:00:00`, an
  empty list, and `startScan` false. `getNetworkCapabilities` is always
  redacted; a callback has the name only with `FLAG_INCLUDE_LOCATION_INFO`.
  `NEARBY_WIFI_DEVICES` does not stand in for location in these calls on
  Android, so it does not here. Four scans in two minutes for each app.
- **Windows' own consent.** Windows 11 gives names and scans only with its
  location setting for desktop apps, and asks once. Windows is asked only
  for an app that may know them. A refusal reads as redacted, no results
  or `onUnavailable`, and a notification for a refused join opens the
  setting. It is never worked around.
- **Older ways.** Apps that target API 28 or lower add, join and leave
  networks of their own (`addNetwork`, `enableNetwork(id, true)`,
  `disconnect`); these are kept in memory, passwords too, and are shared
  with every app while joined, as on Android. They see the PC's network as
  number 0, by name only, and no other of the user's. From API 29 on the
  calls fail as Android's do. Suggestions are kept in memory and joined, with
  the dialog, only while the PC is on no Wi-Fi network and the app runs; a
  refused one is not asked about again until the app, in use, adds one.
- **State.** Enabled or disabled as the radio is, disabled without an
  adapter; when Windows' Wi-Fi service does not answer, enabled with a
  connected adapter and unknown with another; `WIFI_STATE_CHANGED`, `NETWORK_STATE_CHANGED` and
  `SCAN_RESULTS_AVAILABLE` are sent.
- **Data from the air is untrusted.** Names and information elements are
  parsed with bounds; the dialog shows control and direction characters as
  unknown ones. No name, address or password is logged.

## Consequences
- Setup apps for smart devices can work on a PC with Wi-Fi.
- With one adapter and no cable the PC has no internet during the setup.
- Windows itself notes every network a PC was on (its Network List, and the
  WLAN event log). A joined network's name stays there; Andruna does not
  edit Windows' records.
- Whether a device's network works from an app's container when Windows
  classifies it as public is to be seen on a real device
  ([test sheet](../plan/wifi-bluetooth-device-tests.md)).
- Not done: enterprise networks, Passpoint, WEP, Wi-Fi Direct, listeners of
  the connection's failures (quality-debt.md).
- Tests: `andruna-wifi` (parsers against damaged input, the way back after
  a crash at any call on a synthetic adapter), `wifi_watcher.rs` (the second
  process), `wifi_app.rs` (two apps, end to end, on a synthetic adapter),
  host tests of the Java side, the manager's dialog tests. Joining, leaving
  and going back were not run on a real adapter.
