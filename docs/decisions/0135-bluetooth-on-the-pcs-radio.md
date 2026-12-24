# 0135 - Bluetooth on the PC's radio, brokered by sysd

**Status:** proposed, 2026-12-02

## Context
ADR 0131 answered as a device without Bluetooth: the classes link, no
`bluetooth_manager` runs. The maintainer brought real Bluetooth into phase
6: the adapter, LE scanning, the LE GATT client and the bonded devices,
on the PC's radio, with Android's permissions.

## Decision
- **sysd owns the radio.** `andruna-bluetooth` uses Windows' Bluetooth
  APIs (WinRT `Windows.Devices.Bluetooth`): the default adapter and its
  radio, paired devices, `BluetoothLEAdvertisementWatcher` (active scan),
  `BluetoothLEDevice` with a `GattSession` for GATT. App processes never
  open the radio.
- **The system server's services** implement Android's binder interfaces
  and enforce Android's permissions; they ask sysd over the broker channel
  (`Call::Bluetooth`, `Reply::Bluetooth`, `Notice::Bluetooth`, carrying
  andruna-bluetooth's wire format, as the keystore's):
  - `bluetooth_manager` (IBluetoothManager), registered only when the PC
    has a radio. State on or off as Windows' radio, followed live
    (`ACTION_STATE_CHANGED`). The name is the PC's (what other devices
    see); the address is `02:00:00:00:00:00`, as Android gives apps.
  - The adapter (IBluetooth): Windows' paired devices as the bonded ones
    (names, LE or classic, class of device, connected).
  - The LE scanner (IBluetoothScan): one Windows scan while any app scans;
    each advertisement becomes a `ScanResult` with its AD structures (a
    scan response merged with its advertisement), filtered by the app's
    `ScanFilter`s, at once or in batches (`reportDelay`), all or first
    matches.
  - The GATT client (IBluetoothGatt): connect (133 after 30 s without a
    link), discovery, reads and writes of characteristics and descriptors,
    notifications and indications (an app's CCCD write becomes Windows'
    `WriteClientCharacteristicConfigurationDescriptor`), the MTU Windows
    negotiated. Attributes are named by their handles.
- **Features.** `android.hardware.bluetooth` and
  `android.hardware.bluetooth_le` are declared only when the PC's radio
  supports classic and LE (sysd's `bluetooth` control line).
- **Permissions** (ADR 0134): `BLUETOOTH_SCAN`, `BLUETOOTH_CONNECT` and
  `BLUETOOTH_ADVERTISE` (group NEARBY_DEVICES) and `ACCESS_FINE_LOCATION`,
  `ACCESS_COARSE_LOCATION` (group LOCATION, "only this time" offered) are
  runtime permissions. An app targeting API 31 or later needs
  `BLUETOOTH_SCAN` to scan and `BLUETOOTH_CONNECT` to connect, list bonded
  devices or read the name, else `SecurityException`; an older app needs
  `BLUETOOTH_ADMIN` / `BLUETOOTH` (install-time) and gets scan results only
  with location (fine from API 29).
- **Apps do not switch the PC's radio.** `enable()` and `disable()` return
  false, as Android's do for apps targeting API 33 and later; Windows'
  settings turn Bluetooth on.
- **Not yet** (quality debt): classic discovery and RFCOMM / L2CAP
  sockets, pairing from an app, LE advertising and the GATT server role,
  scans for a PendingIntent, MATCH_LOST, profiles (A2DP, headset: Windows
  uses those devices itself), remote RSSI and PHY choices.
- **Build.** `IBluetoothSocketManager.aidl` names `AttributionSource`
  without importing it, which Soong's preprocessed framework.aidl declares;
  the framework build declares it the same way (`aidl_preprocessed`), so
  `IBluetooth` is generated and BluetoothAdapter keeps its adapter code.

## Consequences
- Apps that scan for and talk to BLE devices (fitness, sensors, smart
  home, beacons) work on the PC's radio after the user allows nearby
  devices; Windows' own Bluetooth privacy setting applies to sysd.
- Measured on the development PC (Intel radio, LE and classic, central and
  peripheral roles): 9 paired devices listed; an 8 s scan sees the
  advertisers nearby (3 in 6 s with `andruna-bt scan`). See
  `tests/bluetooth_app.rs` for what the production path verified.
- Location joined the runtime permissions with this change: apps
  targeting API 23 or later now ask for it.

## Amendment, 2026-12-23: audio profiles and the GATT server's answer

Apps for headphones and speakers ask Android's A2DP and headset profiles
which device is connected (`getProfileProxy`, `getProfileConnectionState`)
and go on when they are told. Nothing answered: the listener was never
called and every profile read as disconnected, with the headphones playing.

- (Which profile is connected is told by Windows' audio endpoints since
  ADR 0268.)
- **A2DP and headset** have a service each (`BluetoothAudioProfiles`): the
  paired devices with the profile, and which are connected. Windows tells
  that a device is connected, not with which profile, so a connected device
  counts for each audio profile its class of device stands for, by the
  framework's own rule (`BluetoothClass.doesClassMatch`). Connecting,
  choosing and controlling a device stay Windows': those calls are not
  implemented. A profile without a service gets no reply, as on Android.
- `getProfileConnectionState` asks apps targeting API 34 or later for
  `BLUETOOTH_CONNECT`, as Android does since then.
- **The GATT server's calls** fail at once (`GATT_FAILURE`).
  `openGattServer` waits for the answer on the app's thread, 10 seconds
  without one. Android's client hands the server out with any status, so an
  app learns of the failure from `onServiceAdded`.
