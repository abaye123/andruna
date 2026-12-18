# tests/upgrade

Upgrade in place: an install of the previous release with apps, their data
and the user's decisions, then the current build over it, and a second
update over the result. A gate before each release
([release checklist](../../docs/release/preview-checklist.md), R17).

| File | Contents |
| --- | --- |
| `run.ps1` | The test (Windows PowerShell 5.1, as the user, no administrator rights) |
| `fixtures/apks/` | Copies of `tests/e2e/fixture/e2e.apk`, `tests/location-app/location.apk` (a runtime permission) and `tests/native-app/native-arm64-mapped.apk` (arm64 libraries kept in the APK) |

The in-process part is `crates/andruna-sysd/tests/upgrade.rs`: the data
root alpha.4's sysd left (`crates/andruna-sysd/tests/fixtures/upgrade-alpha4`,
captured with `-CaptureFixture`) read by the current andruna-pkg and
andruna-sysd. It runs with every `cargo test`, so CI catches a format
break without an installer.

## Modes

`-Mode Installer` (the release gate, and CI) runs the real installers: the
previous release (`-OldTag`, default `v0.1.0-alpha.4`, downloaded with
`gh release download` into `scratch\upgrade\<tag>`, or `-OldInstaller`)
silently into `-InstallDir` (default `out\upgrade\Programs\Andruna`), then
the current one (`-NewInstaller`, default the newest in `out\installer`)
over it while the previous sysd still runs, then again with `/UPDATE`.
The product keeps its data in `%LOCALAPPDATA%\Andruna`, which no
installer option moves, so this mode refuses to start in a profile that
has that folder, Andruna's "Installed apps" entry or a running Andruna. Run
it on a CI runner or in Windows Sandbox, never on a PC with a user's
Andruna. At the end it removes the apps, their keystore keys and
AppContainer profiles, Andruna and the data folder.

`-Mode DataRoot` runs on any PC: sysd of the previous program folder
(`-OldDir`, for example `out\release-alpha4\stage\x64`) and of the current
one (`-NewDir`, at least `andruna-sysd.exe`) each on a private data root
under `-OutDir` (`--root`, `--instance`). The user's Andruna is not read or
written. The app start after the update is checked only when `-NewDir` has
a runtime (`art\`).

```powershell
powershell -ExecutionPolicy Bypass -File tests\upgrade\run.ps1 -Mode Installer
powershell -ExecutionPolicy Bypass -File tests\upgrade\run.ps1 -Mode DataRoot -OldDir out\release-alpha4\stage\x64 -NewDir target\x86_64-pc-windows-gnullvm\release
```

## What it checks

Before the update, through the previous sysd: four packages installed (the
headless test APK among them), the location permission allowed, the
"installed from Google Play" choice turned off, and in two apps' data a
file, shared preferences, a read-only file and a socket file as andruna-lx
keeps one (an empty file whose Linux mode, `S_IFSOCK`, is in the
`ANDRUNA.MODE` extended attribute; lx keeps no FIFO on disk).

After each update: the installer's exit code 0 and, for `/UPDATE`,
`result.ini` with `status=ok`; no `.new` or `.old` folder and no read-only
file left in the program folder; every package listed; the permission
and the choice unchanged; the data files byte for byte, with their
read-only attribute and the socket's mode; an arm64 app's libraries
extracted on x64; the headless test APK reaching onResume. Then each
package is uninstalled through sysd, the read-only file included.

Results: `<OutDir>\results.json`, `results.md`, `sysd.log` and, in
installer mode, `installer.log`.
