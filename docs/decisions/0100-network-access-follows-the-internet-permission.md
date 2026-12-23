# 0100 - Network access follows the INTERNET permission

**Status:** accepted by the maintainer, 2026-12-01 (proposed 2026-12-01);
the local network is superseded by
[ADR 0247](0247-the-home-network-is-asked-for.md)

## Context
Each package runs in its own AppContainer (ADR 0007, 0036), whose
capabilities decide what Windows lets it reach. Until now `INTERNET` gave
`internetClient` and Android's `ACCESS_LOCAL_NETWORK` gave
`privateNetworkClientServer`. The AppContainer networking check
(`crates/andruna-sysd/tests/appcontainer_network.rs`: the test executable
started again in a package's container, probing through lx's system call
dispatch; reference laptop, Windows 11 Pro 10.0.26300, a network with the
Public profile) found:

- **Without `internetClient`** Windows lets the app create internet
  sockets; a TCP connection to the internet fails at once with
  `WSAEACCES`, but a UDP datagram is dropped silently, so a DNS query or
  any UDP receive waited for its whole timeout (8 s in the probe).
  Through lx's resolver (ADR 0065) a public name failed with
  `EAI_NONAME`. On Android an app without `INTERNET` is not in the `inet`
  group: creating an internet socket fails with `EACCES`, and so does
  connecting to netd's resolver socket (`/dev/socket/dnsproxyd`, owned
  by `inet`); bionic then falls back to its own resolver, which finds
  `localhost` in the hosts file and nothing else, and Java reports
  `UnknownHostException`.
- **With `internetClient`**: name resolution through the resolver path
  bionic uses, TCP, UDP (a DNS query to `1.1.1.1`) and a TLS handshake
  work.
- **The local network.** Windows treats addresses in the subnets of a
  network marked Private (or Domain) as the private network, reachable
  only with `privateNetworkClientServer`; on a Public network those
  addresses count as the internet. Android's local network permission
  is behind the aconfig flag
  `android.permission.flags.access_local_network_permission_enabled`,
  which is disabled in Andruna's build (as for every flag), so on Android
  `INTERNET` alone reaches the local network, and `ACCESS_LOCAL_NETWORK`
  alone gives no network at all. With `internetClient` only, an app on a
  home network could not reach a printer, a media receiver or a home
  server that the same app reaches on a phone.

## Decision
- `INTERNET` gives both `internetClient` and `privateNetworkClientServer`
  (`appcontainer::capabilities_for`). `ACCESS_LOCAL_NETWORK` adds nothing
  while the flag is disabled. If Andruna enables the flag later,
  `privateNetworkClientServer` must follow the runtime grant of
  `ACCESS_LOCAL_NETWORK` instead, and a change of grant restarts the
  app's processes (a token's capabilities are fixed).
- lx enforces Android's `inet` group from the token: in an AppContainer
  without `internetClient`, `socket(AF_INET | AF_INET6, ...)` fails with
  `EACCES` and so does a connection to `/dev/socket/dnsproxyd`
  (`andruna_lx::inet::network_allowed`, read once; outside a container
  nothing is restricted). Unix domain sockets are not affected.
- The system server's package (`android`) holds `INTERNET`, as
  system_server is in the `inet` group on a device.

## Consequences
- An app without `INTERNET` gets Android's errors at once, never a wait
  for a timeout. An app with it reaches the internet and the local
  network, inbound included on private networks, as on a phone with the
  flag disabled.
- What counts as the local network is Windows' choice, from the network
  profile the user picked. On a Public network the devices around the PC
  count as the internet: an app still connects to them, but inbound
  connections from them would need `internetClientServer`, which no
  package gets, so an app's server is not reachable from other devices
  on a Public network.
- Not verified: a network with the Private profile (the reference laptop
  was on a phone's hotspot, Public), and inbound connections from
  another device on the local network.
