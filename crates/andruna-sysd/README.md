# andruna-sysd

The system server skeleton: one process per user and Windows session. See
[03-components.md](../../docs/spec/03-components.md#andruna-sysd-system-server)
and [02-architecture.md](../../docs/spec/02-architecture.md#processes).

What exists now:

- **Single instance** per user, session and instance name (named mutex in
  the session namespace). A second sysd exits with code 3.
- **Headless**: windows subsystem, one hidden top-level window that gets
  `WM_QUERYENDSESSION`/`WM_ENDSESSION` at logoff.
- **Logs** in `%LOCALAPPDATA%\Andruna\logs\sysd.log` (and `host.log`), one
  logfmt line per event, rotated at 1 MiB with four old files kept.
- **Idle shutdown**: exits 30 s (`--idle-timeout-ms`) after the last client
  disconnected and the last host process ended.
- **Locales** (`locales.rs`, ADR 0139): the guest's system locale list
  is Windows' preferred languages. Development and tests only: with a
  `--root` data root, `ANDRUNA_TEST_LOCALES` (comma-separated tags, for
  example `en-US`) fixes the list in place of Windows' (logged as
  `locales_fixed`); it reaches the guest through the same properties.
  The app sweep's scripted runs use it (`cargo xtask app-sweep
  --locale`). The product (no `--root`) ignores it.
- **Pipe server** with the protocol of [andruna-ipc](../andruna-ipc/README.md):
  ping, status, start package or activity, focus window, list packages,
  the event stream, missing-function counters.
- **Events** (`events.rs`): the last 256 events for `WaitEvents` long polls.
  An app that crashed (ended without status 0 and not stopped by sysd) is
  published as AppCrashed with the crash summary. Connections that wait
  for events do not keep sysd running.
- **Missing-function counters** (`diagnostics.rs`): reports from host
  processes sysd started (identified by process id) are added up in
  `diagnostics\<package>.missing`.
- **Package manager** ([andruna-pkg](../andruna-pkg/README.md)): inspect,
  install, uninstall and list requests (`src/pkg.rs`). The product writes
  Start menu shortcuts and "Installed apps" entries; with `--root` (tests,
  development) shortcuts go to `<root>\start-menu` and no registry entry is
  written. dex2oat runs through `andruna-app.exe` next to sysd when it and
  its ART root exist; otherwise installs report the compile step as
  unavailable.
- **App processes** (`supervisor.rs`, `apps/`, ADRs 0035, 0036, 0037,
  0038): one `andruna-app --host` per package, created suspended in the
  package's AppContainer and a kill-on-close job; sysd maps the boot image
  view into it, resumes it, sends the assignment over the host channel
  (`andruna_ipc::host`), logs its standard output and error, and builds
  an exit report (status, crash report from standard error). Start,
  focus, stop, one process for each process name of a package. See
  [app lifecycle](../../docs/plan/phase2/app-lifecycle.md).
- **What a package runs** comes from a `PackageStore`: the package
  database (`DatabaseStore`, APKs start through the framework entry, which
  the host refuses until the framework is in the runtime), with
  hand-installed main-class programs (`system\packages\<package>.txt`,
  `RecordStore`) for development and tests (`apps/store.rs`), which can
  also name a native guest program (`exec=`, ADR 0056).
- **Task windows** (`wm/`, ADR 0055): sysd's compositor thread
  (andruna-compositor) opens a window per started app with its label,
  icon, splash and AppUserModelID `Andruna.App.<package>`, passes the
  window channel in the launch handle list and in `Attach`, and hands the
  main surface to the app process. Closing the window stops the app; the
  app ending closes the window. Focus and a second start bring it
  forward. See [compositor in sysd](../../docs/plan/phase3/compositor-in-sysd.md).
- **Input services** (`input.rs`, ADR 0054): andruna_inputd (`input`
  and `input_method`) started after servicemanager when it is in the
  system root; the task windows' IME text and keyboard layout changes go
  to it. See [input into the framework](../../docs/plan/phase3/input-framework.md).
- **Clipboard** (`clipboard/`, ADR 0073): apps' clipboard is the Windows
  clipboard (text, HTML, images, URIs as text); only the focused app
  reads it; sensitive clips stay out of clipboard history.
- **Documents** (`documents/`, ADR 0074): file pickers through the dialog
  queue, grants by random token in `content://org.andruna.documents/`
  URIs, files opened by sysd and passed as handles, persisted grants.
- **Broker channel** (`broker.rs`): the system server's calls for the
  clipboard, documents and the keystore. See [clipboard and file pickers](../../docs/plan/phase4/clipboard-and-files.md).
- **Keystore** (`keystore.rs`, ADR 0091): the Android Keystore of
  [andruna-keystore](../andruna-keystore/README.md) in `system\keystore\`,
  keys in the TPM where possible; opened at start (product instance) or
  at the first call; a package's keys go at uninstall unless its data is
  kept. See [keystore](../../docs/plan/phase4/keystore.md).
- **App data at rest** (ADR 0092): app files are never encrypted.
  `diagnostics\data-protection.txt` (`protection.rs`) tells the manager
  whether the apps' keys are in the TPM.

**Runtime** (`src/runtime.rs`, [ADR 0043](../../docs/decisions/0043-runtime-in-the-installer-and-boot-image-at-install.md)):
`andruna-sysd --prepare-runtime` (run by the installer) grants the
`andrunaRuntime` capability on the install folder and writes the boot
image with `andruna-app --compile-boot` when `andruna-app.exe` and `art\`
are next to sysd. At every start sysd grants again and, when the boot
image is missing, writes it in a background thread.

The earlier placeholder host (`andruna-sysd --host <package>`, a window
saying it is a placeholder) is still in the executable but no longer
started. Not implemented: the warm host (ADR 0035), Binder, services.

**AppContainer** (`src/appcontainer/`, spike S7, ADRs 0035 and 0036): per-package
profiles (`install`/`uninstall` hooks for the package manager, salted
names), directory security for `data\<package>` and `app\<package>`, the
`andrunaRuntime` capability for the install directory, capabilities from
granted permissions, `launch` inside the container (handle list, job,
suspended start, the handle values in an environment variable) and
`process_sid`/`pid_sid` for peer identity. Process creation holds one
lock while inheritable handle duplicates exist (`spawn_lock`).

```
andruna-sysd [--instance <name>] [--root <dir>] [--idle-timeout-ms <n>] [--ready-event <handle>]
             [--app-exe <andruna-app.exe>] [--art-root <dir>]
andruna-sysd --host <package> [--activity <name>] [--root <dir>]
andruna-sysd --prepare-runtime [--root <dir>]
```

`--app-exe` and `--art-root` (or `ANDRUNA_APP_EXE` and `ANDRUNA_ART_ROOT`)
replace `andruna-app.exe` and `art\` next to sysd, for development.

`--root` replaces `%LOCALAPPDATA%\Andruna` and `--instance` the `default`
instance; both exist for tests and development. `--ready-event` is the
handle value of an inherited event that sysd signals once the pipe accepts
clients (the launcher's startup handshake).

Exit codes: 0 clean shutdown, 2 bad command line, 3 already running,
4 startup failed.
