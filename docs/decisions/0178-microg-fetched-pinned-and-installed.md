# 0178 - microG fetched, pinned and installed as system packages

**Status:** proposed, 2026-12-06; the default tier superseded by ADR 0182

## Context
Tier 1 of Google services (ADR 0004, docs/spec/07-google-services.md)
ships microG (Apache-2.0) with Andruna, unmodified and signed by microG's
own key, installed as a privileged system package. Until now nothing of
microG was in the build. Andruna does not commit third-party APKs, and the
installer must carry exactly the files microG published.

## Decision
- **The pin.** `microg.json` at the repository root names microG's
  release (version, release address), microG's signing certificate
  (SHA-256 of the DER certificate) and, for each package, the file name,
  version code, size and SHA-256 as the release publishes them. Pinned:
  release 0.3.19.252432 (security fixes; first 0.3.18.252432), GmsCore
  `com.google.android.gms` 252432038 and
  the Companion `com.android.vending` 85222538 (the Companion answers
  Play licence checks), the builds without the `-hw` suffix. microG's
  certificate is `C=DE, O=NOGAPPS Project`, SHA-256
  `9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165`.
- **The fetch.** `cargo xtask fetch-microg` downloads each file from the
  pinned release address only, once, into `.cache/microg/<version>/`,
  refuses a file whose size or SHA-256 differs, and copies the files to
  `out/microg`. `installer/build.ps1` checks them again against the pin
  and stages them as the install folder's `microg\` (`-NoMicrog` builds an
  installer without them). Nothing is downloaded on the user's PC: no
  network connection of Andruna's own (ADR 0161) is added.
- **The install.** At each start sysd installs, off the start path, each
  pinned package from `microg\` whose installed version is older or
  absent, through the package store (`Store::install_system`), after
  checking that the file's package name and version code are the pin's
  and that it is signed by microG's certificate alone. The store's own
  checks apply as to any install: a valid signature, an update signed by
  the installed key, no downgrade. A package the user installed with
  another key is not replaced. An Andruna update that brings a newer pin
  updates microG at its first start.
- **System packages.** The record says `system`: no Start menu shortcut,
  no "Installed apps" entry (those of an earlier install by the user are
  removed), not listed among the user's apps in the manager. An update
  keeps the flag. microG's permissions are granted as every app's are:
  what its manifest requests at install, its runtime permissions only
  when the user allows them. The privileged permissions it requests are
  install-time grants in Andruna, as for every package.
- **Tier 0 stays the default.** (Superseded by ADR 0182: microG is on by
  default; only the user's choice hides it.) While Google services are off
  (`system\google-tier.txt`, written by the sign-in, absent, unreadable
  or tier 0) the system packages
  are installed but hidden from the supervisor: they do not start and the
  system server does not learn them, so an app's `GoogleApiAvailability`
  finds no Google Play services, as on a device without them. The sign-in
  of part B sets `tier=1`.
- **Updating the pin.** A pull request changes `microg.json` only, from
  the release's published digests, after the maintainer's review of the
  release notes; THIRD_PARTY_NOTICES names the version.
- **Device serial.** Andruna's device has a serial of its own
  (`ro.serialno`, what `Build.getSerial()` returns to a privileged caller
  and what microG's check-in sends): 16 random characters `0-9A-Z`
  (BCryptGenRandom), generated once per Andruna installation and kept by
  sysd in `system\device-serial.txt`. It is never the PC's firmware
  serial or any other hardware serial, so it identifies nothing outside
  Andruna; clearing Andruna's data makes a new one. The check-in fields
  have no placeholders: `ro.bootloader` is `andruna-<version>`, the build
  time is the time sysd's executable was written, and the radio field is
  left out (a PC has no baseband).

## Consequences
- The installer grows by about 108 MB (GmsCore) and 4 MB (the Companion)
  per architecture folder.
- The first start after an install or update compiles GmsCore with dex2oat
  in the background.
- Builds need network access to GitHub's release downloads once per pin;
  a changed file fails the build instead of shipping.
- What turns tier 1 on, and the manager's way to open microG's settings,
  come with part B (account sign-in).
