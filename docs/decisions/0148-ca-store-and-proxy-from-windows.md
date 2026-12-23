# 0148 - Apps trust and use what Windows trusts and uses: CA stores and proxy

**Status:** proposed, 2026-12-03

## Context
Two Windows settings decide whether an app's HTTPS works on many PCs:

- **Trusted roots.** ADR 0127 wrote the user's logical `ROOT` store as
  Android's system CA store. Windows fills `ROOT` lazily: its automatic
  root update installs a public root only when a Windows program first
  needs it, so a fresh PC has a few dozen of the several hundred roots of
  Microsoft's program (50 in `AuthRoot` on the development PC), and an
  app's request to a site under another root failed. Roots a user or an
  administrator added (a filtering HTTPS proxy's root, an organization's)
  were in the system store, but apps that trust user CAs only for some
  domains (`<certificates src="user"/>` in their network security
  configuration, and Chrome-based apps) look in Android's user-added
  store, which was empty. Windows' own restrictions (a root trusted only
  for code signing) and its `Disallowed` stores were ignored.
- **Proxy.** ADR 0095 passed no proxy: apps on a PC that reaches the web
  through a proxy failed. A proxy on the PC itself (`127.0.0.1:port`, as
  local filtering and debugging proxies are) is out of an app's reach,
  since loopback stays within the package (ADR 0101).

Android's own CA bundle (`system/ca-certificates`) was considered as the
source of public roots. Its project metadata marks it "by exception only"
with special licensing conditions (a certificate's policy text), so it
cannot be shipped under the license rule of AGENTS.md.

## Decision
### CA stores
- sysd reads each store separately: the user's own `Root`, the machine's
  `Root`, the group policy and enterprise `Root` stores, the machine's
  `AuthRoot`; the user's and the machine's `Disallowed`; and Microsoft's
  two lists as Windows caches them
  (`HKLM\SOFTWARE\Microsoft\SystemCertificates\AuthRoot\AutoUpdate`:
  `EncodedCtl`, the root program; `DisallowedCertEncodedCtl`).
- **Missing public roots** are fetched the way Windows' automatic root
  update fetches them: for each program entry whose key usage allows
  server authentication and that no store holds, sysd downloads
  `<RootDirUrl>/<SHA-1>.crt` (Windows Update's root directory, the URL the
  registry names), keeps it only when its SHA-1 matches the signed list,
  and caches it in `system\cacerts-public`. It runs in the background
  after the first store is written, stops at the first failure (offline),
  and does not run when an administrator turned automatic root update
  off (`DisableRootAutoUpdate`). Windows' stores are not changed.
- **System store** (`/system/etc/security/cacerts`): every root whose
  Windows key usage (certificate extension and the properties Windows
  set, or the program list's for fetched roots) allows server
  authentication, minus every disallowed one (stores and list).
- **User-added store** (`/data/misc/user/0/cacerts-added`, where
  `TrustedCertificateStore` and `UserCertificateSource` look): the system
  store's roots that are in the user's own `Root` store, or in a machine,
  group policy or enterprise `Root` store and not in Microsoft's root
  program. "Added by the user or an administrator" is thus "trusted by
  Windows, not by Microsoft's program". Without the program list (a PC
  that never fetched it) every root outside `AuthRoot` counts as added.
- Files keep Android's format (subject hash names, DER), named in SHA-1
  order so a rewrite changes only what changed.
- **Refresh.** sysd watches the registry keys of the certificate stores
  (user, machine, policies, enterprise) and rewrites both stores half a
  second after a change, without a restart. Running apps see the new set
  at their next lookup (Conscrypt reads the directory on a cache miss);
  `KeyChain.ACTION_TRUST_STORE_CHANGED` is not sent.

### Proxy
- sysd reads the user's configuration
  (`WinHttpGetIEProxyConfigForCurrentUser`) and gives the system server
  `proxy <host|-> <port> <exclusions|-> <pac-url|->`:
  - a static proxy: the single proxy, else the `https=` entry, else the
    `http=` one (Android has one proxy for both); `socks=` and `ftp=`
    entries are not passed (Android's global proxy is an HTTP proxy);
  - the bypass list as Android exclusions; entries Android cannot
    express (`<local>`, with a scheme or a port) are left out;
  - automatic detection or a PAC address: a PAC `ProxyInfo` (the
    configured address, or `http://wpad/wpad.dat` for detection alone).
- `ConnectivityService.getProxyForNetwork` and `getGlobalProxy` answer
  from it, so `ActivityThread` sets `http.proxyHost`, `https.proxyHost`,
  `http.nonProxyHosts` and the default `ProxySelector` as on a device.
- PAC: Android's `PacProxySelector` asks `com.android.net.IProxyService`,
  which the system server registers; it forwards to sysd
  (`proxy-resolve`), which lets Windows evaluate the script
  (`WinHttpGetProxyForUrl`; Windows fetches it) and answers in Android's
  format. When that fails the static proxy applies, as in Windows.
- Changes (watched in `Internet Settings` and its policy keys) go to the
  system server, which calls every app's `updateHttpProxy` and sends
  `PROXY_CHANGE_ACTION` with `EXTRA_PROXY_INFO`.

### Loopback exemption for a local proxy
- The **only** loopback endpoints an app may reach outside its package are
  the endpoints of the configured proxy that are on loopback (a loopback
  address, or `localhost` for both of its addresses) and loopback
  proxies a PAC answer from Windows named (at most 16, cleared when the
  configuration changes). With no local proxy the list is empty and
  nothing changes from ADR 0101.
- The list goes to each app host (`Attach.local_proxies`, updated with
  `LocalProxies`; host protocol version 4). When guest code connects a TCP
  socket to a listed endpoint, lx asks sysd (`Connect`); sysd checks the
  endpoint against its own current list, connects outside the container,
  and duplicates the socket into the app (`WSADuplicateSocketW`); lx puts
  it behind the guest's descriptor. The container keeps its loopback
  isolation: no `LoopbackExempt`, nothing reaches the app's own listening
  sockets, and every other loopback port stays unreachable.

## Consequences
- Apps trust what Windows trusts for TLS, a filtering proxy's root
  included, also where they trust only user CAs, and stop trusting what
  Windows distrusts. A Windows trust decision reaches apps within a
  second.
- Threat analysis of the exemption:
  - What opens: an app can open TCP connections to one service on this
    PC, the proxy Windows already sends the user's traffic through. Apps
    on Android reach the device's proxy too; the proxy sees what it would
    see from any browser on the PC.
  - Who decides: the user's (or the policy's) Windows proxy settings,
    read by sysd. Code inside the container cannot add an endpoint: sysd
    checks every request against its own list, and the guest gets only a
    connected socket, not a way to name others. A PAC script could name a
    loopback proxy; Windows runs the script the user configured, so it
    is the same trust as the static setting.
  - What stays closed: every other loopback port (development servers,
    other programs' administration interfaces), all inbound loopback
    connections to apps, and other packages' servers.
  - Residual risk: a local proxy that exposes other functions on its
    proxy port (an administration page) is reachable by every app with
    `INTERNET`, as it is by every program on the PC. The exemption ends
    when the proxy setting is removed.
- Fetching public roots makes sysd contact Windows Update's root
  directory once per missing root, over plain HTTP like Windows does
  (the downloads are checked against the signed list). Certificates
  with a partial distrust date in the program list stay trusted (Windows
  distrusts only certificates issued after the date; Android has no
  such rule).
- Not covered: per-app proxies, SOCKS, proxy authentication prompts
  (the guest's HTTP stack answers 407 as on Android), `KeyChain`
  installation of CAs from inside Android, the trust store change
  broadcast.
- Tests: `cacerts` unit tests (union, minus, user-added rules, file
  names), a guest HTTPS test against a server whose root is in a
  test-only user store, then in a disallowed one
  (`crates/andruna-sysd/tests/ca_store_app.rs`; a test-only store is used
  because adding to Windows' `Root` store shows a confirmation dialog);
  `proxy` unit tests (static, per-scheme, bypass, PAC, loopback
  endpoints); `appcontainer_network.rs` for the exemption (the proxy's
  port reachable, another loopback port not).
- Amends ADR 0095 (the proxy is passed), ADR 0101 (one exemption) and
  ADR 0127 (the CA store's sources).

## Amendment of 2026-12-23

An app can have a proxy of its own instead of Windows'
([ADR 0250](0250-an-app-s-own-proxy-and-adapter.md)). sysd connects to a
proxy on this PC only for apps that have the internet permission.
