# 0247 - The home network is asked for

**Status:** proposed 2026-12-23; the behaviour (ask the first time and
remember, a switch on the app's page) was approved by the maintainer on
2026-12-22

## Context

Android 17 guards the devices around the phone with a runtime permission,
`ACCESS_LOCAL_NETWORK`. ADR 0100 left it out: `INTERNET` gave an app the
local network too. AOSP's rules at the pinned tag:

- An app targeting API 37 has to declare the permission and be given it. One
  that does not declare it is blocked and nobody is asked.
- To an app targeting less that requests `INTERNET` Android adds the
  permission (`split-permission`), granted; the user can take it back.
- Local are the private IPv4 ranges with 169.254/16 and 100.64/10, IPv6
  networks the device is on, multicast and broadcast. DNS servers are exempt
  at ports 53 and 853. Packets are dropped in both directions: a connection
  times out, a datagram fails with `EPERM`. `NsdManager` answers
  `FAILURE_PERMISSION_DENIED`.

Windows enforces a boundary of its own: a process whose token lacks
`privateNetworkClientServer` does not reach the networks the user marked
Private (or Domain). On a network marked Public the same devices count as the
internet, and `internetClient` reaches them. The capabilities of a process
are fixed when it starts.

## Decision

- **Android 17's rules by target** (`andruna_pkg::permissions::rule_for`).
  Apps installed before this keep the local network when they target less
  than 37. Andruna's own question and switch, apart from the nearby devices:
  allowing Bluetooth does not allow the home network.
- **The first use asks.** When an app that has to be allowed first connects
  or sends to a local address, sysd asks, once for all its threads and
  together with a `requestPermissions` of that moment. A refusal is
  remembered; only the app's own request may ask once more, as for every
  permission. A question closed without an answer is a refusal for that
  process.
- **The token follows the permission.** `capabilities_for` gives
  `privateNetworkClientServer` only for `INTERNET` with the local network
  held. Taking it back ends the app's processes.
- **Allowed while the app runs**, its token stays without the capability.
  sysd then makes its TCP connections and duplicates the sockets into it, as
  for the PC's proxy (ADR 0148), after checking the permission and that the
  target is local and not this PC. Datagrams and incoming connections work
  at once on a Public network, and on a Private one after the next start; the
  dialog says to start the app again when it finds nothing.
- **lx checks every address** before Windows sees it
  (`andruna_lx::inet::local`): IPv4, IPv6 and IPv4-mapped, connect, connected
  and unconnected datagrams, multicast; what local devices send is dropped,
  and their connections are closed, without a question. Private IPv4
  addresses count also when the PC is not on their network. Adapters that
  cannot be read make every IPv6 address local. A refused connection fails
  with `ETIMEDOUT` at once instead of after minutes.
- **What sysd does for an app follows the same answer**: `NsdManager`
  (`FAILURE_PERMISSION_DENIED`), and downloads, for each redirect. For an app
  that was not allowed sysd looks a download's name up once, checks the
  addresses and connects to one of them itself, so a name that changes its
  address reaches no device and no request is sent before the check. sysd
  makes at most 256 connections for a process at a time.
- **WebView**: without the permission, literal addresses of the local network
  (also as `::ffff:a.b.c.d`) and `*.local` do not resolve in the app's browser.
- **The proxy of the PC** stays reachable when its address is local, through
  sysd: without it an app that is refused would have no internet.

## What is enforced

| The network in Windows | A refused app's own code calling Windows directly | Everything through Android's API or bionic |
| --- | --- | --- |
| Private, Domain | Blocked by Windows | Blocked by lx and by Windows |
| Public | **Not blocked** | Blocked by lx |

The checks in lx run in the app's process. They stop every app that uses
Android, not one written to attack Andruna on a Public network. An enforced
refusal there needs a firewall rule for the container's SID, which needs an
administrator; it is in the quality debt.

## Consequences

- A name that a WebView page resolves to a local address is stopped by the
  browser's own check for requests that pages make, not for a page the app
  itself opens, on a Public network.
- A proxy named by a host name that is local is not found for a refused app;
  one given as an address is.
- Not verified: a Private network and a real device answering, since the
  reference PC's network is Public and tests reach no device.
