# Installing and uninstalling Andruna

[עברית](../he/install.md) | [User guide](README.md)

## Install

1. Download `Andruna-0.1.0-alpha.3-setup-arm64-x64.exe` from the release page. The
   same file is for x64 and ARM64 PCs.
2. Optional but recommended: compare the file's SHA-256 with the one on
   the release page. In PowerShell:
   `Get-FileHash .\Andruna-0.1.0-alpha.3-setup-arm64-x64.exe`
3. Run the file. Windows may show "Windows protected your PC" or name an
   unknown publisher: Andruna is signed with the project's own
   certificate, which Windows does not recognize yet. If the SHA-256
   matched, choose "More info" and then "Run anyway".
4. The installer asks for no administrator rights. It installs into
   `%LOCALAPPDATA%\Programs\Andruna` and shows "Preparing the Android
   runtime...": Andruna prepares Android's runtime for your PC, which takes a
   few seconds. If this step fails, the install still completes and Andruna
   repeats the step the next time it starts.
5. On the last page, "Open Andruna" starts the Andruna app. You also find
   it in Start as "Andruna".

The installer also registers Android package files (`.apk`, `.apks`,
`.xapk`, `.apkm`) with Andruna; see
[Installing an Android app](installing-apps.md).

For administrators: `/S` installs silently.

## Update to a newer version

Run the newer installer. It closes Andruna and the apps running in it,
replaces the program files and keeps your installed apps and their data.
This version does not update itself.

## Uninstall

1. Open Windows Settings, Apps, Installed apps.
2. Find **Andruna**, open its menu (...) and choose Uninstall.
3. Andruna asks: "Also remove the Android apps you installed with Andruna,
   and their data?"
   - **No** (the default) keeps your apps and their data in
     `%LOCALAPPDATA%\Andruna`, for when you install Andruna again.
   - **Yes** removes them too, with the keys the apps kept in Android's
     keystore (in the TPM and in Windows' key storage).

The uninstaller closes Andruna's processes, and removes the program folder,
the Start menu entry, the file associations, the notification registration,
and the Start menu entries and Installed apps entries of the Android apps
(they cannot start without Andruna). A silent uninstall (`/S`) keeps the
apps and their data.

Known issue: if you kept your apps and install Andruna again, their Start
menu entries are not recreated. They are still listed in the Andruna app's
library.

<!-- Sources: installer/README.md "What the installer does" and "The runtime"
(--prepare-runtime, failure does not fail the install, sysd repeats it);
installer/lang/en-US.nsh (FinishRun, PreparingRuntime, RemoveDataQuestion);
installer/andruna.nsi (MB_DEFBUTTON2, /SD IDNO: default keeps data);
docs/plan/phase4/e2e.md steps 1, 7, 8 and "Not done / not verified"
(reinstall). Signing certificate: installer/README.md "Signing". The SHA-256
on the release page is an item of docs/release/preview-checklist.md. -->
