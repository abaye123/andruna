# 0127 - Compatibility changes by target SDK, name lookups and trusted roots for apps

**Status:** proposed, 2026-12-02

## Context
Android changes behavior per app with compatibility changes. Each change in
the framework and libcore is a `static final long` field annotated
`@ChangeId`. It is enabled for an app from a target SDK on
(`@EnabledSince`, `@EnabledAfter`), never (`@Disabled`) or always. The
system computes the changes an app does not get and sends them in
`bindApplication`; the app process enables every change not in that list
(`AppCompatCallbacks`).

The system server sent an empty list, so every app got every change of
every Android version. The app sweep found the effect in Currency (target
SDK 35):
- Its theme opts out of edge-to-edge (`windowOptOutEdgeToEdgeEnforcement`).
- `DISABLE_OPT_OUT_EDGE_TO_EDGE`, which Android enables only from SDK 36,
  made the window ignore that opt-out.
- The content was laid out under the action bar, so a tap on the amount
  field hit the action bar's "Add".

The sweep also found that no app could look a name up or make an HTTPS
request:
- **Name lookups.** bionic reaches netd's DNS proxy, which lx answers at
  `/dev/socket/dnsproxyd` (ADR 0100), only through `libnetd_client.so`.
  Without that library, bionic used its own resolver, which has no name
  servers, and every lookup timed out.
- **Trusted roots.** Conscrypt found no system CA store, so every
  certificate chain failed ("Trust anchor for certification path not
  found").

FOSDEM could not download its schedule, and Currency could not update its
rates.

## Decision
- **Compatibility changes.** The services build
  (`java/services/tools/gen_compat.py`) reads every `@ChangeId` field and
  its annotations from the framework's and libcore's class files, as
  Android's build writes its compat config.
  - The system server sends each app the changes disabled for its target
    SDK, sorted (`org.andruna.server.Compat`).
  - Per-app overrides (the `platform_compat` service, developer options)
    are not supported.
- **Name lookups.** The framework stage builds a `libnetd_client.so`
  (`aosp/guest/netd_client_proxy.cpp`).
  - Like netd's client, it opens the connection to the DNS proxy and keeps
    the network id, and it leaves the socket calls to libc.
  - `ANDROID_DNS_MODE=local` still selects bionic's own resolver, as on
    Android.
- **Trusted roots.** Apps trust what Windows trusts.
  - Before the first app starts, sysd writes the user's `ROOT` store
    (which includes the machine's roots) as Android's system CA store in
    `system\cacerts`: one DER file per certificate, named by OpenSSL's old
    subject hash (`crates/andruna-sysd/src/cacerts.rs`).
  - sysd mounts that store into every app at
    `/system/etc/security/cacerts`. Roots the user or the organization
    added are included.
  - User-added CA certificates inside Android (KeyChain) are not supported.

## Consequences
- Apps get the behavior of the Android version they target. A change
  added to the framework is picked up at the next services build.
- Every guest process whose libc finds the library sends its lookups to
  lx's proxy, which uses Windows' resolver.
- A root added to Windows while sysd runs reaches apps after sysd
  restarts.
- Tests:
  - `CompatTest` (host), on a class compiled with the annotations;
  - `cacerts` unit tests (the hash and the store's names);
  - `crates/andruna-sysd/tests/java_network.rs`: a lookup and an HTTPS
    request from an app;
  - the sweep's use stage for Currency.

Amended by ADR 0148 (2026-12-03): the CA store is built from each of
Windows' root stores, Microsoft's root program (missing public roots
fetched as Windows does) and the disallowed stores, kept current while
sysd runs, and the roots a user or an administrator added also form
Android's user-added store.

### Amendment, 2027-01-01: the target SDK of the process
On Android the zygote's `RuntimeInit.applicationInit` also gives the runtime
the app's target SDK and its disabled changes. Andruna starts an app's
process without a zygote, and nothing did: ART, libcore and bionic ran every
app as one that targets a version after this one. What they keep for older
apps was off: writing `static final` fields with reflection (up to API 36),
running programs the app wrote itself (up to API 28, ADR 0225), and more.

- `ActivityThread.handleBindApplication` sets both before any of the app's
  code runs (`patches/frameworks/base/0017-target-sdk-at-bind.patch`).
- Test: `crates/andruna-sysd/tests/target_sdk.rs`, the same app for API 28
  and for API 37.
