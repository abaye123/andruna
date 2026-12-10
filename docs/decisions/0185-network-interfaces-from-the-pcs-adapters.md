# 0185 - Network interfaces from the PC's adapters

**Status:** accepted, 2026-12-10.

## Context
`getifaddrs`, and with it `java.net.NetworkInterface`, failed with
`EAFNOSUPPORT`: lx had no `AF_NETLINK` sockets and none of the `SIOCGIF*`
requests (issue #68). Apps and their libraries read the list to find the
PC's address on the local network, to choose an interface for multicast, or
for diagnostics, and many do not expect an error.

On Android the kernel would answer more than apps may see. For an app that
targets Android 11 or later, SELinux refuses `RTM_GETLINK` and `bind` on a
netlink route socket, and hardware addresses are not available. bionic
knows this: for an app it sends only `RTM_GETADDR` and completes names and
flags with `SIOCGIFNAME` and `SIOCGIFFLAGS`.

## Decision
- **The interfaces are the PC's connected adapters**
  (`GetAdaptersAddresses`, called in the app's own process, where the
  AppContainer allows it), with their real addresses, prefix lengths and
  MTU. The index is Windows' interface index, which IPv6 scope ids already
  use.
- **Names are Android's for the kind of adapter:** `lo`, `wlan<n>`,
  `eth<n>`, `rmnet<n>` (mobile broadband), `tun<n>` (VPNs and tunnels).
  Numbers start with the adapters that have a default gateway, so the
  Wi-Fi in use is `wlan0`. A name stays with its adapter while the process
  runs. Windows' own names are not shown.
- **Netlink is the part apps have:** `NETLINK_ROUTE` sockets that answer
  `RTM_GETADDR` dumps. `RTM_GETLINK` and `bind` fail with `EACCES` for
  every app, requests that change the network are answered with `EPERM`,
  other queries with `EOPNOTSUPP`, and other netlink families do not exist
  (`EPROTONOSUPPORT`).
- **Requests on internet sockets:** `SIOCGIFNAME`, `SIOCGIFINDEX`,
  `SIOCGIFFLAGS`, `SIOCGIFMTU`, `SIOCGIFADDR`, `SIOCGIFNETMASK`,
  `SIOCGIFBRDADDR` and `SIOCGIFCONF`. `SIOCGIFHWADDR` fails with `EACCES`.

## Consequences
- An app sees the addresses of every connected adapter of the PC, virtual
  ones (Hyper-V, VPN) included, as it would see every interface of a
  phone. It could already learn its local address from a connected socket.
- An app without `INTERNET` gets an empty list, as on Android: the names
  need an internet socket, which it may not create (ADR 0100).
- Two processes can number two adapters of one kind differently when the
  default gateway moved between their starts.
- An app that targets Android 10 or earlier gets the rules of Android 11.
- Routes (`RTM_GETROUTE`) and change events are not available; apps use
  `ConnectivityManager` for those.
