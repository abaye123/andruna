# 0095 - The connectivity service reports Windows' network

**Status:** proposed, 2026-12-01

## Context
With framework-connectivity compiled into framework.jar
(ConnectivityManager, Network, ProxyInfo; startup-blockers.md), the
`connectivity` service is registered in apps' SystemServiceRegistry, and
`ActivityThread.handleBindApplication` calls
`ConnectivityManager.getDefaultProxy()` on every start. Apps ask it whether
they are online (`getActiveNetworkInfo`, `getActiveNetwork` and
`getNetworkCapabilities`, `isActiveNetworkMetered`) before they fetch
anything. Without the service these calls fail or answer "no network"
while the PC is online. Android apps share the PC's network: there is no
separate Android network stack (sockets go through Windows, ADR 0065).

## Decision
- sysd reads the network state Windows reports and sends it to the system
  server as a control line, `network <none|local|internet>
  <metered|unmetered> <roaming|home> <wifi|ethernet|other|->`:
  - the connectivity level, cost and roaming flag come from
    `GetNetworkConnectivityHint`;
  - the transport is the type of the interface Windows routes internet
    traffic through (`GetBestInterfaceEx` for a public address, which sends
    nothing, then `GetIfEntry2`).
- The system server's `connectivity` service (java/services,
  ConnectivityService) answers from that line:
  - When Windows has a network, there is one default network (id 100).
  - Its transport is Wi-Fi or Ethernet when the interface is one of those;
    otherwise none is claimed.
  - It has INTERNET, plus VALIDATED only when Windows reports internet
    access.
  - It has NOT_METERED and NOT_ROAMING only when Windows' cost and roaming
    flags say so.
  - The legacy NetworkInfo is CONNECTED for Wi-Fi and Ethernet.
  - There is no proxy: `getProxyForNetwork` returns null.
  - Without a network, `getActiveNetwork` and `getActiveNetworkInfo`
    return null, as on Android.
- `libframework-connectivity-jni.so` (NetworkUtils' natives, Andruna's own,
  no netd) knows the same single network: binding the process, its DNS or
  a socket to it or to none succeeds and changes nothing, since every
  socket uses Windows' default route; binding to another network fails
  with ENONET. Per-network DNS queries, eBPF socket filters, TCP repair
  windows and socket cookies fail as unsupported.
- The state is the one at the system server's start. Network callbacks
  (`requestNetwork`, `listenForNetwork`) and changes while apps run are
  Android's unsupported path for now.

## Consequences
- Apps see whether the PC is online and on what kind of link, and nothing
  that Windows did not report.
- An app that waits for a network callback gets none yet. Following
  Windows' changes (`NotifyNetworkConnectivityHintChange`) and delivering
  callbacks is the next step.
- Windows' proxy configuration is not passed on. Apps that need a proxy
  do not get one until it is.

Amended by ADR 0148 (2026-12-03): Windows' proxy settings are passed on
(`getProxyForNetwork`, `getGlobalProxy`, PAC through Windows) and their
changes reach running apps.

Amended by ADR 0188 (2026-12-10): the state follows Windows' changes, the
control line carries each network's addresses, routes and DNS servers, and
network ids are no longer always 100.
