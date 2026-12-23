# 0212 - Network service discovery on Windows' mDNS responder

**Status:** accepted, 2026-12-13, by the maintainer.

## Context
`getSystemService(NsdManager.class)` returns null on Andruna: the
framework registers the manager, but no system service named
`servicediscovery` exists. Apps that cast to printers, find a TV, a
camera or a game host on the home network find nothing, or crash on the
null. Apps may also speak mDNS themselves on UDP 5353 through lx
(`IP_ADD_MEMBERSHIP` and `SO_REUSEADDR` are mapped to Winsock), but
Windows' DNS Client service already holds 5353 as the PC's responder, and
a program that binds a port on every interface may make Windows' firewall
ask the user. `WifiManager.MulticastLock` takes the unsupported path today.

Two ways to back NsdManager: Windows' DNS-SD API (`DnsServiceBrowse`,
`DnsServiceResolve`, `DnsServiceRegister`, in every Windows 11, ADR 0002)
or an mDNS stack of our own on a socket in sysd.

## Decision
- **Windows' API, in sysd** (crate `andruna-nsd`, broker kinds
  `NSD`/`NSD_REPLY`/`NSD_EVENT`). The PC keeps one responder: no second
  socket on 5353, no packets of ours on the network, no firewall rule and
  no firewall prompt (the DNS Client service sends and receives under
  its own rules). Measured: a browse sees the PC's own registrations; a
  name in use is renamed by Windows (`Name(1)`) and the app gets the final
  name, as on Android; goodbyes arrive as TTL 0.
- **The system service `servicediscovery`** (java/services NsdService)
  implements `INsdManager.connect` and the connector: `discoverServices`,
  `stopServiceDiscovery`, `resolveService`, `stopServiceResolution`,
  `registerService`, `unregisterService`, `registerServiceInfoCallback`
  (API 34). Types are reported as Android has them (`_x._tcp.` when found,
  `._x._tcp` when resolved), with the active network and the interface.
  At most 10 requests per connection (`FAILURE_MAX_LIMIT`).
- **Permissions as Android's.** `connect` needs `INTERNET`; looking for and
  announcing services needs the local network (ADR 0247). NSD needs neither `NEARBY_WIFI_DEVICES`
  nor location on Android, so not here either.
- **Registrations end with the app.** Its connection's death, the system
  server's exit or sysd's broker channel closing withdraws them. Windows
  keeps a registration after the registering process ends, so sysd writes
  them to `system/nsd-registrations.txt` and withdraws what a crash left
  at the next start.
- **MulticastLock** is accepted and tracked (needs
  `CHANGE_WIFI_MULTICAST_STATE`). A PC's adapters do not drop multicast to
  save power as a phone's Wi-Fi does, so the lock changes nothing.
- **Privacy:** an app sees what Android would show it: names, types,
  hosts, ports, addresses and TXT of services on the local network. The
  PC's own services (other programs' registrations) are on that network,
  so they are seen too, as a phone sees the PC's.
- **What Windows' API cannot do fails honestly** with
  `FAILURE_INTERNAL_ERROR`: advertising subtypes, a custom host name or
  addresses, public keys, binary attribute values. A resolve gives one
  IPv4 and one IPv6 address; an attribute `key=` reads back as `key`; a
  name with a dot gets no goodbye when withdrawn (seen lost only when its
  record expires). Recorded in quality-debt.md.

## Questions for the maintainer (recommendations)
1. Windows' API or our own mDNS stack? Recommended: Windows' API (above).
   Our own stack would lift the limits but needs a second responder on
   5353 and, on some PCs, a firewall prompt.
2. Raw mDNS from apps: leave lx as is (the app's socket shares 5353 with
   Windows; whether queries and answers reach it depends on the PC's
   firewall profile, and Windows may ask the user the first time). A CI
   probe (`mdns_port_beside_windows_responder`) reports what a runner
   sees. Recommended: no firewall changes; the prompt is the honest path.
3. Should the PC's own services (other programs' registrations) be
   visible to apps? Recommended: yes, as on a phone on the same network.

## Consequences
NsdManager is no longer null. Discovery of devices and of the PC itself,
resolution and advertising work for the common cases; the gaps above are
visible failures, not silent ones. A guest test (`nsd_app`) has two apps
register, discover, resolve and lose a service on Windows' responder,
with a service the test registers on Windows directly.
