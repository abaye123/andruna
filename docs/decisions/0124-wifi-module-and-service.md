# 0124 - The Wi-Fi module's classes and a wifi service on Windows' adapter

**Status:** proposed, 2026-12-02; amended 2026-12-11 (a PC without a Wi-Fi
adapter) and by ADR 0267 (the state from the radio, names, scans, networks and
suggestions)

## Context
framework-wifi (android.net.wifi) is its own jar on Android's boot class
path. Andruna compiled it only as compile-only stubs, so an app that names
`WifiManager` ended with `ClassNotFoundException` (Sipdroid in the native
app sweep). Apps use WifiManager for the connection's state and address
and for Wi-Fi locks (VoIP, streaming).

## Decision
- **Classes.** The Wifi module's framework sources are compiled into
  framework.jar when referenced (aosp/framework/sources.toml), as
  framework-connectivity is. Of its initializer's registrations only
  `WIFI_SERVICE`'s is kept; scanner, P2P, Aware, RTT and the others are
  not registered (`getSystemService` answers null, a device without them).
  framework-tethering's referenced classes (TetheringManager and what it
  names) are compiled in the same way, with no service registered:
  IWifiManager names `TetheringManager.TetheringRequest`, and ART resolves
  every type of an interface method that the system server's wifi service
  (another class loader) implements.
- **wifi service** (andruna-services, WifiService), from sysd's `wifi`
  control line (the Wi-Fi adapter Windows reports: absent, disconnected or
  connected, and its IPv4 address; read when the system server starts):
  - `android.hardware.wifi` is declared when the PC has a Wi-Fi adapter
    and not without one (the framework's initializer gives a null
    WifiManager without the feature, as on a device without Wi-Fi);
  - state: enabled when connected; unknown when an adapter is present but
    not connected (the radio state is not read); disabled without one;
  - connection info: the IPv4 address; SSID and BSSID redacted and the
    signal invalid, as Android answers an app without location access (not
    read from Windows yet); DHCP info: the address only;
  - no scans and no configured networks; setWifiEnabled false (Windows owns
    the radio, as apps targeting Q and later get false on Android);
  - permissions as Android's: ACCESS_WIFI_STATE to read, WAKE_LOCK for
    Wi-Fi locks (SecurityException otherwise);
  - Wi-Fi locks accepted and tracked until released or the holder dies;
    the adapter's power stays Windows';
  - band and standard support, features and every other method: Android's
    unsupported path (Andruna does not read the adapter's capabilities).

## Consequences
- Apps that name Wi-Fi classes load; apps that read the Wi-Fi state see the
  PC's adapter. Not done: following changes after start, the SSID and
  signal with location permission, scans, capabilities.
- Tests: `crates/andruna-sysd/src/wifi.rs` unit test (the control line, a
  read of the PC's adapters); `tests/native-app` reads the Wi-Fi state and
  address (checked against sysd's reading in native_app.rs) and holds a
  Wi-Fi lock; the native app sweep (Sipdroid).

## Amendment, 2026-12-11: WifiManager on a PC without a Wi-Fi adapter

The decision gave such a PC a null WifiManager. That is what Android's own
initializer answers without `android.hardware.wifi`, but almost every
Android device has Wi-Fi, so apps do not check: in the app sweep on a
machine without an adapter two of 49 apps (WiFiAnalyzer and openHAB) ended
in `onCreate` with a NullPointerException. Desktop PCs without Wi-Fi are
common.

What happened: the wifi service was published in any case; only
WifiFrameworkInitializer's fetcher, in the app's process, answered null
when the feature was missing.

- **WifiManager always exists.** The framework build takes the feature
  check out of the `WIFI_SERVICE` fetcher (a `rewrite` in
  aosp/framework/sources.toml).
- **Without an adapter the service answers as Android does while Wi-Fi is
  switched off:** `WIFI_STATE_DISABLED`, no connection, no address, no
  scan results. `setWifiEnabled` and `startScan` are false.
- **The feature stays truthful:** `android.hardware.wifi` is declared only
  with an adapter. An app that asks first takes its path without Wi-Fi.
- **Nothing is reported as done** (with an adapter too): `addNetwork`
  answers -1, a local-only hotspot fails with `ERROR_GENERIC`, the hotspot
  is off, and the list of Passpoint configurations is empty. Suggestions
  answered `ERROR_INTERNAL` and an empty list; since ADR 0267 they are kept
  and listed, and success says no more than that, as on Android with Wi-Fi
  switched off. ADR 0267 also lets apps for API 28 or lower add networks. These calls took the
  unsupported path before, whose 0 means success for the first three and
  whose null ended the app for the lists.
- **An adapter that comes or goes is followed.** The Wi-Fi state is part of
  what sysd's network monitor reads (ADR 0188), so plugging in or removing
  an adapter changes what WifiManager answers even when no network changes.
  The feature keeps its value from the system server's start, as Android's
  features do not change while a device runs and app processes cache them.
- **The neighbours keep Android's answer,** since most phones lack at least
  one of them and apps ask first: Wi-Fi Aware, RTT and P2P managers are
  null and their features are not declared. Wi-Fi Direct is the least
  certain of these, as most phones have it; a manager without a P2P service
  behind it would need the service's whole Messenger protocol. Bluetooth
  without a radio already behaves this way on Android: BluetoothManager
  exists and its adapter is null (ADR 0131).

Tests: `crates/andruna-sysd/tests/live_connectivity.rs` plays a PC without
an adapter, then one that is plugged in, switched off, connected and
removed, from sysd's monitor to an app's WifiManager. The state's source and
the radio (ADR 0267) are played; a real USB adapter was not exercised.
