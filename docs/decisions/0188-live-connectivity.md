# 0188 - Apps follow Windows' network as it changes

**Status:** proposed, 2026-12-10

## Context
ADR 0095 gave the system server one snapshot of Windows' network, read when
the framework started, and ADR 0129 kept network callbacks but never told
them of a change. An app that waits for a connection, pauses downloads on a
metered network or shows "offline" was wrong as soon as the PC's network
changed. Jobs with a network constraint used the same snapshot.

## Decision
- **sysd follows Windows** (`crates/andruna-sysd/src/network`), by
  notifications only: `NotifyNetworkConnectivityHintChange`,
  `NotifyIpInterfaceChange`, `NotifyRouteChange2` and
  `NotifyUnicastIpAddressChange`, and a registry notification for an
  adapter's DNS servers, which have none of their own. A notification says
  only that something changed: the state is read again 250 ms after the last
  one, at the latest 1 s after the first, and sent when it differs.
- **The state** is read from documented calls: the route to the internet
  (`GetBestInterfaceEx`), Windows' connectivity hint (level, cost, roaming),
  `GetAdaptersAddresses` (addresses, gateways, DNS, domain, MTU), and the
  adapter's type. What Windows does not know is not claimed: no VALIDATED
  without Windows' internet access, an unknown cost is metered, an adapter
  of another kind has no transport.
- **The networks apps have** are the one Windows routes internet traffic
  through and, when that is a VPN, the one that carries it. Android drops a
  network nothing needs, so a second idle adapter is not one of them. Each
  has an id from 100 up; a network that went and came back, or is on another
  adapter, gets a new one. When Windows moves to another network while the
  old one is still connected, apps hear of the new one before the old one is
  lost, as in an Android handover.
- **The control line** is `network <n>` and 11 fields for each network, the
  default one first (`network::line`, `NetworkState`). It replaces the line
  of ADR 0095 and the `andruna.net.default` property.
- **Callbacks** (`NetworkCallbacks`, Android-free and host-tested) get the
  events of Android's ConnectivityService in its order: lost networks first,
  then requests with another network, then each network's changes and
  listens, and last CONNECTIVITY_ACTION. Requests, listens and both default
  kinds are told apart; a request waits until a network satisfies it, or
  until its timeout (`onUnavailable`). A callback ends when it is released by
  its uid, or when its process dies; a uid has at most 100. As on Android the
  order holds within one callback: each has its own Messenger.
- **CONNECTIVITY_ACTION** is sent when the default network or a VPN connects
  or disconnects, not for changes of a network. It is sticky, and manifest
  receivers get it only in apps that target API 23 or lower.
- **Queries** (capabilities, link properties, the legacy NetworkInfo calls)
  answer the same state. Below a VPN the legacy calls answer the network that
  carries it, as on Android.
- **Binding** (`libframework-connectivity-jni.so`) asks the service: the
  default network and "none" succeed and change nothing, the service's other
  networks fail with EPERM, unknown ones with ENONET.

## Consequences
- An app hears of a change about a quarter of a second after Windows settles.
  A network that goes and comes back faster than that is seen as a change of
  the same network, or as none.
- VPN software whose adapter poses as an Ethernet card is Ethernet to apps,
  and a VPN that does not carry the internet route is not listed.
- A request for Wi-Fi is not satisfied while Windows uses a cable, even if
  Wi-Fi is connected: sockets cannot be sent through it.
- `onLosing`, callbacks by PendingIntent and per-network sockets and DNS are
  not provided.
- The Wi-Fi adapter's state (WifiService) is read with the network's and
  told when it differs, also when no network changed (ADR 0124).
- Tests: `crates/andruna-sysd/tests/live_connectivity.rs` runs the production
  path from sysd's monitor to an app's callbacks, broadcast receiver, queries
  and job. Its source of the state is a script, because a test must not change
  the PC's network; the Windows source has unit tests and a read of the PC as
  it is. A real cable, VPN or metered change was not exercised.

## Amendment of 2026-12-23

[ADR 0250](0250-an-app-s-own-proxy-and-adapter.md) replaces two points: a
request for a network that is not the default one is met by another connected
adapter, and binding to a network points the socket or the process at its
adapter instead of changing nothing or failing with `EPERM`.
