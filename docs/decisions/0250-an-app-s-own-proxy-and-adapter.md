# 0250 - An app's own proxy and network adapter

**Status:** proposed 2026-12-23; the capabilities (a proxy per app with an
optional login, a network adapter per app) were approved by the maintainer
on 2026-12-22

## Context

Every app had the proxy of Windows (ADR 0148) and the adapter Windows
chooses (ADR 0188). On Android a VPN app or a managed profile gives an app
another way out; Windows has no setting per program for either.

- Android has one HTTP proxy per network, without a login: an app that meets
  a proxy with one answers its 407 by itself, or fails.
- An app process reaches this PC's loopback only through sysd (ADR 0148).
- Windows points a socket at an adapter with `IP_UNICAST_IF`. It is an
  option the process sets; no capability of a container ties it to one.

## Decision

- **The choice** is on the app's page: the proxy (as in Windows, none, own:
  address, port, user, password) and the adapter (automatic, or one that is
  connected, with a switch to use another network while it is gone; off
  unless the user turns it on). sysd keeps it per package in
  `system\network\<package>.json`; it survives updates and ends with the
  app. The password is encrypted for the Windows user (DPAPI, bound to the
  package), is never logged, and is not sent back to the page. App processes
  are refused the messages.
- **One address stands for the way out.** An app with a choice finds its
  proxy at `127.83.0.1:3128`, where nobody listens. Its connections there
  are made by sysd, which gives the process one end of a socket. Behind it
  is what the user chose at that moment: the user's proxy, to which sysd
  adds the login, or sysd itself as an HTTP proxy that connects through the
  chosen adapter. The app never has the proxy's address or login.
- **The app is told as Android tells it**: `getDefaultProxy`,
  `LinkProperties.getHttpProxy`, `http.proxyHost` and its companions,
  `PROXY_CHANGE_ACTION`; a change reaches the running app and no other.
- **WebView** is given a proxy when its browser starts, so a change applies
  at the app's next start. With an adapter chosen its pages go through sysd
  too, as the browser cannot be pointed at one. **Downloads** sysd makes for
  the app take the same way.
- **Adapters are networks.** Besides Windows' default network the system
  server knows the PC's other connected adapters that lead out. An app hears
  of one only when it asks with `requestNetwork`, as Android brings up a
  cellular network beside Wi-Fi. `Network.bindSocket`, its socket factory and
  `bindProcessToNetwork` point the socket or the process at that adapter;
  another network while a VPN is the default fails with `EPERM`.
- **An app tied to an adapter** has that network only: it is the active one,
  and callbacks, requests and jobs see no other. While the adapter is gone
  the app has no network and its connections fail with `ENETUNREACH`,
  unless the user allowed another meanwhile. The page says which it is.
- **Fail closed.** A choice that cannot be read refuses connections through
  the proxy until the user chooses again. A proxy that does not answer is a
  failed connection, never a direct one.
- **sysd is no way around other rules**: it connects only for a process that
  has the internet, to the local network only with ADR 0247's permission
  (checked at the address reached), and never to this PC. Where Windows'
  proxy makes the connection, the host the request names is checked before
  the proxy is asked, as for an app's own proxy (2026-12-30).

## What this does not do

Neither choice is a boundary against the app, and the page says so.

| Traffic | Own proxy | Adapter |
| --- | --- | --- |
| Android's HTTP classes, common HTTP libraries, WebView pages, downloads | Uses it | Uses it |
| Sockets an app opens itself (games, calls, some libraries), UDP | Passes it by, as on Android | Uses it |
| Name lookups | Windows' resolver, when the app looks up itself | Windows' resolver |
| Programs an app starts; WebRTC in a web page | Passes it by | Windows' adapter |
| Native code calling Windows directly | Passes it by | Windows' adapter |
| Connections open at the moment of the change | Stay | Stay |

## Consequences

- HTTP proxies only; SOCKS5, and a switch that takes the app's own
  connections through the proxy too, came with
  [ADR 0289](0289-all-of-an-app-s-connections-through-its-proxy.md). A script
  per app is not offered; Android's proxy setting has the script alone.
- Legacy broadcasts (`CONNECTIVITY_ACTION`) go to every app for the PC's
  default network, also to an app tied to another one.
- Connections sysd makes for apps (ADR 0148) now need the internet
  permission too; before, an app without it could reach the PC's local proxy.
- Not verified: a second real adapter, a VPN, and a real proxy with a login;
  tests use a proxy of their own on the loopback and played networks.
