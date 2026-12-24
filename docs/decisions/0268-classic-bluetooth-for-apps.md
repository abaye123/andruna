# 0268 - Apps find, pair and talk with classic Bluetooth devices

**Status:** proposed, 2026-12-24; amends ADR 0135 (classic discovery,
sockets, pairing, services, the audio profiles' state)

## Context
Scales, printers, car adapters, scanners and boards with a serial module
talk over RFCOMM, not Bluetooth LE. Until now an app could not find or pair
such a device or open a socket to it, and a connected device was taken to be
connected with every audio profile its class stands for.

## Decision
- **sysd owns the radio**, as in ADR 0135: `andruna-bluetooth` behind the
  trait `Classic`; synthetic radios exist only in tests. App processes
  never open it.
  - Discovery: Windows' device watcher for devices that are not paired,
    13 seconds, one at a time for all apps.
  - Pairing: `createBond` makes Windows ask the user in its own dialog,
    about one device at a time. So does a secure socket to a device that is
    not paired. Andruna answers no pairing by itself and removes none.
  - Sockets: Winsock's RFCOMM (`AF_BTH`), by service UUID or channel. A
    listening socket has a service record that ends with it, or with sysd's
    process. A secure socket asks Windows for authentication and encryption.
- **A socket's bytes do not pass through the system server.** sysd makes a
  pipe and gives the system server one end, only to pass on; the app's
  process has it as a stream socket (`andruna_lx::hostsock`,
  `Kind::Stream`), on which Android's own `BluetoothSocket` runs unchanged.
  - A listening socket hands out each connection as a descriptor. sysd keeps
    the connection's pipe end in the Binder broker under a random number of
    128 bits; the app's process fetches it by that number, once, and only a
    process of the uid it is kept for can. It is given up after 30 seconds,
    or with the listening socket.
  - Closing either side, or the end of the app, sysd or the device, ends the
    rest. What the app wrote before still goes out, unless the device takes
    nothing for 10 seconds.
  - At most 16 sockets for an app and 64 in all.
- **Permissions as Android's**, by target SDK: `BLUETOOTH_CONNECT` for
  sockets, pairing, names and services, `BLUETOOTH_SCAN` for discovery;
  before API 31 `BLUETOOTH` and `BLUETOOTH_ADMIN`, and location for what a
  discovery finds. The broadcasts go only to apps that may ask for the same.
- **What a device sends is untrusted.** Service records are parsed in Rust
  with every length checked and at most 64 records and 128 services.
- **Audio profiles stay Windows'.** Which a device has is read from its
  services and from Windows' audio endpoints, and which are connected from
  the state of these endpoints. A device connected for data only is no longer
  shown as connected headphones.

## Consequences
- Serial apps work with Android's own classes. No L2CAP sockets: Windows
  offers apps none; they fail with an `IOException`.
- An app cannot tell why a pairing failed: Windows does not say.
- Hands-free endpoints name no address, nor do those of a sound chip that
  talks to the radio itself; they are matched by the container that Windows
  gives the paired device, and are for calls when they have a microphone. Whether Windows shows them as active only during a
  call on some headsets is to be seen on real devices.
- Not done: see "Bluetooth gaps" in quality-debt.md.
- Tests: `andruna-bluetooth` (service records against damaged input, sockets,
  limits, both ends closing), `andruna-lx` and `andruna-binder` (streams and
  kept handles), the golden messages in Rust and Java, and
  `bluetooth_classic.rs` (two apps, end to end, on a synthetic radio).
  Discovery, pairing and sockets were not run on a real radio
  ([test sheet](../plan/wifi-bluetooth-device-tests.md)); reading paired
  devices, their services and audio endpoints was.
