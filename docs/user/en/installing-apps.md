# Installing an Android app

[עברית](../he/installing-apps.md) | [User guide](README.md)

> Most apps without Google services open; see
> [What works and what does not yet](status.md).

## Files Andruna installs

- `.apk`: a single Android app package.
- `.apks`, `.xapk`, `.apkm` and `.zip`: bundles of a base package with split
  packages. Andruna picks the splits that fit your processor, your language
  and your screen. Encrypted `.apkm` files are not supported.

Install apps only from sources you trust, for example the developer's own
site or an open-source app catalog. **Where to get apps** in the library names
a few places.

## Three ways to start an install

- **Install APK.** Open Andruna, go to **Library** and choose
  **Install APK**, then pick the file.
- **Drag and drop.** Drag the file from File Explorer onto Andruna's
  library.
- **From File Explorer.** Double-click the file. If another program already
  opens `.apk` files on your PC, right-click the file, choose "Open with"
  and then "Install with Andruna". (On Windows 11 the full menu may be under
  "Show more options".)

## The install dialog

Before anything is installed, Andruna reads and checks the file and shows:

- the app's icon, name and version (for an update: the version you have
  now and the new one),
- the developer certificate's fingerprint (SHA-256) and the signature
  scheme,
- the permissions the app asks for, the sensitive ones first, each with a
  short explanation.

Choose **Install** (or **Update**). Installing can take a minute: Andruna
compiles the app for your PC so that it starts faster. The dialog shows
each step and how far it is; while Andruna prepares the app for your PC
the bar moves without a percentage, because that step cannot tell how far
it is. **Cancel** stops the install and removes what it had written; near
the end, when Andruna registers the app, it can no longer be cancelled.
When it is done the app is in Start, under All apps, and in Andruna's
library. Tick **Put a shortcut on the desktop** before you install if you want
one there too.

## Google's own services

Google Play services and Google Services Framework are part of the system
on a phone, with permissions that no installed app gets, so as an app they
can't work in Andruna. When you open such a file, the install dialog says so
and offers **Open the Google page**, where microG, which stands in for them,
is turned on and off. You can still install the file, but while Google's own
Play services are installed microG can't run. If microG is already installed,
the file can't be installed in its place.

## When Andruna refuses an app

The dialog explains why. The reasons are:

- the signature is missing or broken, or the file was changed after the
  developer signed it;
- an update is signed by a different developer than the installed app;
- the app's native code is only for processors this PC cannot run (for
  example only 32-bit ARM);
- the app needs a newer Android version than Andruna provides (Andruna
  provides Android 17, API level 37);
- the file is an older version than the one installed.

If you removed an app and kept its data, and the file is an older version
than that data, Andruna says so before it installs: an older version may
crash on newer data. You can delete the kept data and install, or cancel and
get a newer version. Deleted data does not come back.

## Removing an app

- In Andruna: choose **Uninstall** in the app's menu in the library (the
  button with three dots, or a right click) or on the app's page. Tick
  "Keep the app's data" if you may install it again.
- In Windows: Settings, Apps, Installed apps, find the app, Uninstall.
  Andruna asks whether to keep its data.

The app's files, its Start menu entry and its Installed apps entry are
removed. If the app is running, Andruna closes it first.

<!-- Formats and splits: docs/plan/phase2/pkg.md "Per-user store, splits,
bundles" (config splits for ABI, language, density; .apks, .xapk, .apkm, .zip
unencrypted). Install APK and drag and drop: ui/README.md "Library";
strings InstallApkButton. File association: installer/README.md (ProgID
Andruna.Package, "Install with Andruna", default only when the extension had
none), installer/lang/en-US.nsh InstallVerb. Install dialog: ui/README.md
"Install dialog"; strings InstallSigner, InstallInstalling,
InstallDoneInstalled. Google's own services: docs/spec/07-google-services.md
"Tier 1"; strings GoogleOwn*. Compile at install: pkg.md "dex2oat at install".
Refusals: ui/README.md "Install dialog" (bad signature, other signer,
processor, Android version, downgrade); crates/andruna-pkg/src/error.rs;
crates/andruna-pkg/src/apk.rs (ABI policy). API level 37:
docs/plan/phase2/framework-build.md (ro.build.version.sdk = 37,
android-17.0.0_r1). Removing: ui/README.md "App page"; pkg.md "Uninstall",
crates/andruna-sysd/src/pkg.rs `uninstall_with` (a running app is stopped) and "Uninstall entry". -->
