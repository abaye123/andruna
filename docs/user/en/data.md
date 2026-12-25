# Where your data lives

[עברית](../he/data.md) | [User guide](README.md)

Everything Andruna stores is in your own user profile. Nothing is written
for other users of the PC.

| Folder | What is in it |
| --- | --- |
| `%LOCALAPPDATA%\Programs\Andruna` | The Andruna program and Android's runtime. Removed when you uninstall Andruna. |
| `%LOCALAPPDATA%\Andruna\app\<package>` | Each app's installed package files and its compiled code. |
| `%LOCALAPPDATA%\Andruna\data\<package>` | Each app's private data: its settings, sign-ins and files. Other apps cannot open it; you and programs running under your Windows account can. It is not encrypted ([Privacy](privacy.md#app-keys-and-app-data-on-your-disk)). |
| `%LOCALAPPDATA%\Andruna\system` | The list of installed apps (`packages.json`), the Andruna app's settings (`manager.json`), the apps' keys (`keystore`, encrypted) and your saved passwords (`passwords.dat`, encrypted). |
| `%LOCALAPPDATA%\Andruna\logs` | Logs of the service (`sysd.log`) and of the apps (`host.log`). Each file is rotated at 1 MB; four old files are kept. |
| `%LOCALAPPDATA%\Andruna\diagnostics` | Counts of missing functions per app (see Diagnostics), problem reports you saved (`reports`) and the folders you made for an AI agent (`agent`). |
| `%LOCALAPPDATA%\Andruna\documents` | The record of which of your files you gave to which app. |
| `%LOCALAPPDATA%\Andruna\cache` | Temporary files Andruna can recreate. |

Files an app saves to shared storage (downloads, pictures, photos, videos,
music, recordings and documents) are in your own Windows folders, in a folder
with the app's name: for example `Downloads\Andruna\<app name>`. Each app sees
only its own folders, unless you allow it more: a gallery or a file manager
asks for your permission to see the files of your other Android apps. Even
then it sees only what is in the `Andruna` folders, not your other files. A
file you put in an app's folder opens to that app the next time it starts.
These files stay when you uninstall the app or Andruna.

To open the folder, paste `%LOCALAPPDATA%\Andruna` into File Explorer's
address bar.

- **Backing up an app**: on its page in the Andruna app, "Back up data..."
  saves the app's files, settings and sign-ins to one file, encrypted with a
  password you choose. "Restore data..." puts them back, also on another PC
  where the app is installed. Nobody can recover the password. An app's
  security keys never leave the PC, so on another PC it may ask you to sign
  in again. Some apps, such as banks, do not allow a backup.
- **Uninstalling an app** removes its `app` folder, and its `data` folder
  unless you chose to keep the data. Its saved passwords stay unless you
  chose to delete them.
- **Uninstalling Andruna** asks whether to remove the apps and their data.
  If you answer Yes, the keys the apps kept in Android's keystore are
  removed from your PC too (from the TPM and from Windows' key storage).
  If you answer No, `%LOCALAPPDATA%\Andruna` and the apps' keys stay, and
  the apps find them when you install Andruna again. You can delete the
  folder yourself after uninstalling, but then the apps' keys stay in
  Windows' key storage, unused.

<!-- Sources: docs/spec/02-architecture.md "Data on disk";
installer/README.md (install folder; uninstall question);
crates/andruna-sysd/src/lib.rs (logs, app, diagnostics dirs);
crates/andruna-pkg/src/store.rs and db.rs (app, data, system\packages.json,
cache\dex2oat); crates/andruna-sysd/src/supervisor.rs (documents,
cache\clipboard, cache\boot-image); ui/README.md "Settings file"
(system\manager.json); crates/andruna-sysd/src/log.rs (MAX_FILE_BYTES 1 MiB,
KEEP_FILES 4); ui/src/Andruna.Manager.Core/ViewModels/DiagnosticsViewModel.cs
(sysd.log, host.log); crates/andruna-sysd/src/appcontainer/mod.rs (data
directory DACL); docs/decisions/0263-backup-of-an-apps-data.md. -->
