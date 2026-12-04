# 0149 - Bundle installs: APK sets, XAPK, APKM and several files

**Status:** proposed, 2026-12-03

## Context
andruna-pkg extracted every APK from a bundle file. An APK set (`.apks`)
holds several variants (standalone APKs for old devices, split APKs from
API 21, more split variants for newer levels) and the APKs of every
device; extracting all gave several base APKs and the install failed.
Only one density split (480) was kept, though a window moves between
monitors of different density (ADR 0031, 0088). XAPK expansion files
(OBB) were dropped, an encrypted APKM failed as a damaged file, and
refusals of files that do not make one app all read "the files don't
form one complete app".

## Decision
- **Format by content.** A zip with `AndroidManifest.xml` is an APK; with
  `toc.pb` an APK set; with a `manifest.json` naming `split_apks` or
  `package_name` an XAPK; any other zip (an unencrypted APKM, a zip of
  splits) holds loose APKs. Each input of one install may be any of
  these; all their APKs are one install session, checked as Android's
  installer checks a session: one package, one base, the base's signer
  and version code on every split, split names unique.
- **APK sets.** `toc.pb` (the `BuildApksResult` protocol buffer) is read
  with a small hand-written reader in the crate (`proto`), no new
  dependency. The variant and its APKs are chosen for the PC's device
  spec the way the bundle tooling's device-spec extraction chooses: in
  each targeting dimension a value matches when it is the device's best
  choice among the value and its alternatives (the highest minimum SDK
  the device reaches, the most preferred ABI, Android's density rule, a
  fallback when no alternative fits); of the variants that fit, the one
  with the highest number. Installed: the master split of the base and of
  every install-time module whose conditions fit (minimum SDK, required
  features, no country or device group conditions), the modules they
  depend on, the config splits that fit, and the install-time asset
  packs. A module whose ABI splits are all for ABIs the PC cannot run
  refuses the install (`IncompatibleAbi`).
- **Device spec.** ABIs `x86_64` then `arm64-v8a` on x64 (`arm64-v8a` on
  ARM64); SDK 37; density from the primary monitor's effective DPI
  (`dpi * 160 / 96`, measured at each install); the features sysd
  declares (ADR 0138) and WebView; texture formats S3TC, DXT1, ETC2,
  ETC1 in that order; no SDK runtime; device tier 0.
- **Density and language splits: all of them.** Every density and
  language split of the chosen variant (and of a loose set) is
  installed, not only the matching ones. Android picks among the
  installed splits' resources at run time, so a window that moves to a
  monitor of another density, a user who changes the Windows language and
  an app with its own language setting get the right resources without a
  reinstall; there is no store to fetch a missing split later. The cost
  is disk space (density and language splits are small next to code and
  native libraries). ABI and texture splits stay one per module: they
  cannot change at run time.
- **XAPK expansion files** go to the app's
  `data\<package>\storage\emulated\0\Android\obb\<package>\` (the guest's
  `/storage/emulated/0/Android/obb/<package>/`), before the install hook
  secures the data directory. A file of the same name is replaced, other
  files stay; a failed install puts the previous files back. An OBB for
  another package is refused (`MixedPackages`).
- **Encrypted bundles** (encrypted zip entries, `.apk` entries that are
  not zip files, an `.apkm` that is not a zip) are refused with
  `EncryptedBundle`.
- **New error codes** with their own message in the manager (English and
  Hebrew): 19 `EncryptedBundle`, 20 `MixedPackages`, 21 `MixedSigners`,
  22 `MissingBase` (pipe protocol and `andruna_pkg::Code`).
- **Several files.** The manager's picker and drag and drop pass every
  package file (and `.zip`) given together as one install.

## Consequences
- `.apks` files made for any devices install with the APKs this PC needs;
  apps whose modules or splits need a camera, a country or an ABI the PC
  lacks get the same choice a device with this spec gets.
- Bundle entries are extracted in pieces (an OBB is not held in memory).
  A bundle file may be zip64 (amended 2026-12-04), so one of 4 GiB or
  more, as games with big OBB files are packed, installs: the zip reader
  reads the zip64 end record, its locator and the zip64 field of an entry
  for bundle files, with the same checks as before (one directory that
  ends at its end record, both end records agreeing, no overlaps). An APK,
  alone or inside a bundle, keeps Android's rule and is refused when it
  is zip64.
- Tests build APK sets with `toc.pb` written at test time (variants,
  ABI, density and language splits, feature, on-demand, conditional and
  asset modules), XAPKs with OBB files, APKM and zip files, and the
  refusals.
