# 0289 - All of an app's connections through its proxy

**Status:** accepted, 2026-12-30; the capability ("a full proxy", HTTP or
SOCKS5) was approved by the maintainer on 2026-12-30. Extends
[ADR 0250](0250-an-app-s-own-proxy-and-adapter.md)

## Context

An app with a proxy of its own (ADR 0250) is told of it as on Android, and
what it connects by itself passes the proxy by. Only HTTP proxies could be
given. A user asked for a proxy that takes everything.

App code reaches the network through lx's sockets and resolver and through
WebView's browser. What native code asks of Windows directly is out of reach
without a filter that needs an administrator.

## Decision

- **SOCKS5 is a second kind of proxy** (RFC 1928, a user and password by
  RFC 1929), at the same `127.83.0.1:3128`: for the app it is an HTTP proxy
  still, and sysd translates. The proxy gets names, never Windows' resolver.
  A choice saved without a kind is an HTTP proxy; a manager that does not
  send the kind and the switch leaves both as they were.
- **A switch, "all connections through the proxy"**, off by default, is part
  of the app's own proxy. It holds for a process's whole life: when it
  changes, the app is closed, so no connection, page or program from before
  goes on the old way. The browser of its pages ends at once, without the
  time it has otherwise to save.
- **TCP**: lx has sysd open the connection (`CONNECT`, or SOCKS5's) and puts
  it behind the app's descriptor. The app is connected once the proxy says
  so; until then the connection is in progress, and a refusal is the errno
  of a refused or unreachable host. `getpeername` gives the address the app
  asked for.
- **Names** get an address made up in the app's process from
  198.18.0.0/15, which no host on the internet has. A connection to it goes
  to the proxy by the name. A name keeps its address over restarts, short of
  a collision; an unknown one is `ENETUNREACH`. There are no IPv6 addresses
  for names; questions for other records are answered `REFUSED`. A lookup
  thus always succeeds: a name that does not exist fails at the connection.
- **What a proxy cannot carry is refused** with `ENETUNREACH`: UDP (QUIC
  falls back to TCP), also to name servers. Connections and datagrams from
  outside are dropped. Raw sockets are `EPERM` as before. The first of each
  kind is written to the app's log, without an address.
- **This PC and the home network stay direct**: the app's own loopback as
  ever, the home network by ADR 0247's permission, except ports 53 and 853,
  as a router's name server is a way out. An address that is not known to be
  at home goes to the proxy. Android's HTTP classes give home addresses to
  the proxy, as on Android, which gets them with that permission only.
- **Where the proxy may be asked to lead.** With the switch off too, and with
  either kind, sysd reads every request for the proxy: it refuses this PC
  (its addresses, `localhost`, its own name), 198.18.0.0/15, and without the
  home network permission home addresses and `.local` names. Else a proxy on
  this PC would be a way around ADR 0247. So a connection to an HTTP proxy
  carries one plain request, and only `http://` addresses and `CONNECT` are
  passed on. No use is known that this breaks: a proxy for debugging is asked
  for the server, not for itself. What ends is an app's own login by NTLM for
  plain requests, which needs a kept connection. A public name that leads to a private
  address is resolved by the proxy, which alone can refuse it.
- **WebView** gets the proxy, no name resolution but this PC's, no QUIC, and
  WebRTC over proxied connections only.
- **Programs the app starts** cannot ask sysd: their connections beyond the
  home network are `ENETUNREACH`.
- **Fail closed.** With a choice that cannot be read, everything is refused.
  sysd's rules of ADR 0250 hold: the internet permission, never this PC, the
  home network with permission only, 256 connections per app, a limit to
  every wait and answer.

## What still passes by

It is no boundary against the app and gives no anonymity; the page says so.

- Native code that calls Windows directly.
- What others do for the app: microG's push connection, a link opened in
  Windows' browser, sysd's own reads of a site's `assetlinks.json`, Windows'
  service discovery on the home network, downloads already running when the
  switch is turned on.
- The lookup of the proxy's own name, by Windows.

## Consequences

- Many calls and some games do not work with the switch on.
- Many HTTP proxies allow `CONNECT` to port 443 only. With the switch on, what
  an app connects to other ports, plain HTTP over its own sockets included,
  then fails. SOCKS5 proxies usually have no such rule.
- `getsockname` gives a loopback address; an app that reads an answer to a
  lookup as the host's real address gets one that means nothing elsewhere.
- Rejected: SOCKS5 UDP ASSOCIATE (few proxies have it; HTTP has none), and
  lookups over the proxy (HTTP proxies give no answer to pass on).
