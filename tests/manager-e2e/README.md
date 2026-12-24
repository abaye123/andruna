# manager-e2e

The manager (ui/) end to end against a private sysd: `run.ps1` stages an
install-like runtime in `out\manager-e2e\runtime` (the manager's Debug build
beside `andruna-sysd.exe` and `andruna-launch.exe`), starts the manager with
a development instance (`ANDRUNA_MANAGER_INSTANCE`, default `manager-e2e`)
and data root (`out\manager-e2e\root`), so the user's Andruna is never
touched, and drives it through UI Automation. Controls are invoked,
selected and scrolled through their automation patterns; no mouse or
keyboard input is injected, and nothing needs the foreground. Screenshots
come from the manager (`ANDRUNA_MANAGER_SNAPSHOT_DIR`, Debug builds only)
into `out\manager-e2e\shots`.

What it checks, with `tests/reset-app/reset.apk`:

1. The install dialog installs the app; the manager started the private
   sysd; the shortcut is in the private root, the user's Start menu is
   untouched.
2. The library shows the app (the tile and Install APK have accessible
   names); the tile opens the app page.
3. Clear cache deletes the cache only and Clear data empties the data
   directory (the script puts files there).
4. A window size preset is written to `system\window-settings.txt`.
5. With `-Launch`: Open starts the app.
6. Uninstall in the library's menu opens the app's page with the
   question; Cancel keeps the app.
7. Uninstall removes the app, its shortcut, its data and its window
   choice. With `-Launch` the app runs: sysd stops it first, and the
   system server reports what it dropped (`package_reset` with the
   app's notification, alarm, job and shortcut).

8. Reporting, in Hebrew (ADR 0161): sysd, started with `--test-dialogs`,
   queues a crash dialog for a manager running with `--background` (no
   main window); its "Send report" opens the main window with the report
   flow. The description is typed, the review's "Save report to file"
   saves the `.zip` under `diagnosticseports`, and Send posts the crash
   to a report worker the script plays on the loopback address
   (`ANDRUNA_REPORT_ENDPOINT`). Then "Report a problem" with the worker
   failing (HTTP 500): the manager stays up and "Save report to file" in
   the error saves the report. `ANDRUNA_MANAGER_NO_SHELL=1` keeps File
   Explorer closed. `-ReportOnly` runs only these steps.

A failed check ends the script with an error and the end of `sysd.log`.

## Running it

```powershell
cargo xtask build --release            # or cargo build --release -p andruna-sysd -p andruna-launch
dotnet build ui/src/Andruna.Manager -r win-x64
powershell -NoProfile -ExecutionPolicy Bypass -File tests/manager-e2e/run.ps1
```

Windows PowerShell (not `pwsh`) runs it: UI Automation is part of its
.NET. `-BinDir` names the Rust executables' folder (default
`target\x86_64-pc-windows-gnullvm\release`, else `target\release`).

`-Launch` also opens the app, which needs the guest: `cargo xtask
stage-dev` first, and `andruna-app.exe` and `andruna-elf.exe` in
`-BinDir` built from the same commit. The guest is copied into the
runtime (about 1 GB in `out\manager-e2e`).

CI (`ci.yml`, job "ui and installer") runs it without `-Launch` on the
Windows runner, against the executables the installer step built, and
keeps the screenshots as the `manager-e2e` artifact.
