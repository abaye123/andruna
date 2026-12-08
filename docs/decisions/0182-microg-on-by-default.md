# 0182 - microG on by default, without an account

**Status:** accepted, 2026-12-09 (maintainer's decision). Supersedes the
"Tier 0 stays the default" part of ADR 0178, the tier 0 notes of ADR 0179
and ADR 0180, and the sign-out turning tier 1 off in ADR 0181.

## Context
microG (ADR 0178) was installed but hidden until the user signed in to a
Google account. In the 0.1.0-alpha.3 candidate this made sign-in
impossible: the sign-in looked for microG through the same filter that
hid it and answered "microG is not installed"; the listener meant to show
microG during a sign-in was never connected, and the authenticator's
certificate list was empty, so microG could not have added the account.
Apart from the bug, most apps that use Google services need microG
without an account too (push messages, fused location, a Google Play
services that exists).

## Decision
- **Default.** The tier is microG unless the user chose "No Google
  services". The choice is kept in `system\google-tier.txt` (format
  `andruna-google-tier 2`); no file, an unreadable one, or one of the
  earlier format (written by sign-in and sign-out, not by the user) is
  microG. A fresh install and an upgrade from 0.1.0-alpha.2 start with
  microG on.
- **The user's choice.** The management app's Google page offers "What
  runs now": microG (selected by default) or No Google services
  (`SetGoogleTier`, kind 0x0085). It takes effect at once: turned off, the
  packages are hidden from the supervisor, their processes stop and the
  running system server forgets them (`package-reset ... removed`, as at
  an uninstall; their data stays); turned on, the running system server
  learns them (`package` and `package-signers` lines, as at its start).
  No system server restart is needed: these are the lines it already
  applies at runtime. A signed-in account is kept while microG is off.
- **Sign-in and sign-out.** The sign-in finds microG by what is installed,
  not by what is shown. Signing in shows microG while the page is open;
  when the account is added, a "No Google services" choice becomes microG.
  A sign-in that ends without an account leaves the choice as it was.
  Signing out removes the account, its tokens and microG's check-in state,
  stops microG, and leaves the tier as it is. The authenticator is microG
  signed by the pin's `signer`.
- **What is sent to Google without an account** (sysd itself adds no
  connection; these are microG's, and only while microG is on):
  1. The device check-in to `https://android.clients.google.com/checkin`,
     when microG's process runs and its last check-in is old, and again
     periodically while it runs: the build description (this PC's
     manufacturer and model, Andruna's brand, product, device, build
     fingerprint, build time, `andruna-<version>` as bootloader, SDK level,
     microG's version), a device configuration (screen, Android features,
     libraries, graphics extensions, CPU ABIs), locale, time zone, a
     random logging id and Wi-Fi address microG makes, Andruna's own
     random device serial (ADR 0178), and after the first answer the
     Android ID and security token Google issued. Google sees the PC's
     internet address. Signing out deletes the check-in state; the next
     check-in gets a new Android ID.
  2. Push messages, only when an app registers for them: a registration
     at `https://android.clients.google.com/c2dm/register3` (the app's
     package name, its certificate's SHA-1, the app's sender id, the
     Android ID and token), then a connection to `mtalk.google.com:5228`
     kept open (with heartbeats) while at least one app is registered.
  3. Nothing else by microG's defaults: SafetyNet/DroidGuard, exposure
     notifications and online Wi-Fi/cell location are off in microG until
     the user turns them on in microG's own settings; online location
     services offered there are not Google's.
  Apps' own connections (for example Firebase libraries inside an app)
  are the app's, as before.

## Consequences
- The privacy page, the installer's terms, the user guide and the release
  notes say that microG contacts Google without an account, what it sends,
  and how to turn it off.
- Items 1 to 3 come from microG's published behaviour, its pinned files
  (the endpoints in its code) and `crates/andruna-sysd/src/checkin.rs`;
  they were not yet captured on the wire from a running Andruna. Doing so
  is a release check (docs/plan/quality-debt.md).
- Apps find Google Play services (microG) on every new install, which
  changes what `GoogleApiAvailability` reports to them by default.
