# ui

Andruna.Manager, the management app, in C# with WinUI 3
([ADR 0005](../docs/decisions/0005-winui3-management-app.md)): unpackaged,
self-contained, Windows App SDK pinned in the project file.

| Path | Contents |
| --- | --- |
| `src/Andruna.Manager.Core/` | No WinUI: the sysd client (`Sysd/`), events and notifications (`Events/`), paths, launcher, Start menu shortcuts and command line (`Platform/`), settings, view models, language choice. Unit tested |
| `src/Andruna.Manager/` | The WinUI app: entry point, window, pages, install dialog, notifications and crash dialog (`Notifications/`), resource lookup, strings |
| `src/Andruna.Manager/Strings/<language>/Resources.resw` | All user-facing text, `en-US` and `he-IL` |
| `tests/Andruna.Manager.Tests/` | xUnit tests; the fake sysd and all demo data live only here |
| `tools/make-icon.ps1` | Regenerates `Assets/Andruna.ico` |

## Build, test, run

```powershell
dotnet build ui/src/Andruna.Manager -r win-x64      # or -r win-arm64
dotnet test  ui/tests/Andruna.Manager.Tests
ui/src/Andruna.Manager/bin/x64/Debug/net10.0-windows10.0.26100.0/win-x64/Andruna.Manager.exe
```

`installer/build.ps1` publishes the Release build for the installer.

## Command line and instances

The manager runs once per user and session. A second start (Start menu,
a package file, a notification click, andruna-launch) passes its command
line to the running instance and exits.

| Arguments | Opens |
| --- | --- |
| (none), `--page library` | The library |
| `--page settings`, `--page notices`, `--page diagnostics` | That page |
| `--page components` | Extra components (ADR 0286) |
| `--page updates` | Settings, at its updates |
| `--app <package>` | The page of one installed app |
| `--diagnostics <package>` | Diagnostics with that app selected |
| `--page report`, `--report <package>` | The report page, for that app |
| `--page reports` | The report center (ADR 0266) |
| `--capture <id>`, `protected` or `none`, with `--report` | sysd's picture of the app's window, or why there is none (ADR 0261) |
| `--install <file>`, or a package file alone | The install dialog (the `.apk` file association) |
| `--background` | No window: only the notification bridge and the system dialogs |
| `--may-update` | Exits with 10 while the manager's window or an app is open, else 0 (the installer of a waiting update) |
| `--unregister` | Removes the Windows notification registration and exits (the uninstaller) |

Without a window the manager keeps running while sysd runs, and exits when
sysd is gone and no system dialog is open
([ADR 0033](../docs/decisions/0033-manager-notification-bridge.md)).
andruna-launch starts it with `--background` after it started an app.

## Updates

`src/Andruna.Manager.Core/Updates/` ([ADR 0193](../docs/decisions/0193-automatic-updates.md)):
`UpdateService` is the whole state machine and keeps its state in
`%LOCALAPPDATA%\Andruna\updates`; `UpdateHttp` is the network,
`InstallerVerifier` decides what may run, `InstalledWork` what is open. In
the WinUI app `Notifications/UpdatePresenter` runs it for the life of the
process and `UpdateWindow` asks its questions. A build that was not
installed does not update itself. To try it, a Debug build reads
`ANDRUNA_UPDATE_RELEASES` (a release list on the loopback address, as
GitHub's API writes it) and `ANDRUNA_UPDATE_SIGNER`
(`<SHA-1 thumbprint>:<SHA-256>` of the certificate); the installer files
must be under `/download/` of the same server. The tests do this with a
server and signed stand-in installers of their own (`UpdateTestTools.cs`).

## Pages

- **Library** (M-1): the installed apps with icon, label in the manager's
  language, version and size (ListPackageInfo), sorted by label, with a
  search box. A sysd without ListPackageInfo gives package names only, and
  the page says so. When sysd is not installed, not running or answers
  wrongly, the page says which and shows no apps. "Install APK" and drag
  and drop open the install dialog. Each app has a menu (its button with
  three dots, a right click, a long press or the menu key): Open, Report
  a problem, and Uninstall, which opens the app's page with its question.
- **Install dialog** (P-10, P-12): sysd reads and verifies the file
  (InspectPackage); the dialog shows icon, label, version (new or update
  from which version), the signing certificate's SHA-256 and the requested
  permissions (sensitive ones first, with plain descriptions; only the
  list scrolls, the header and the buttons stay in place), then installs
  (BeginInstall, then WaitInstall until it ends) and offers "Open". While
  it installs, the dialog names each step (waiting for another install,
  copying, checking the signature, native libraries, preparing the app,
  finishing) with the fraction sysd reports, and a bar without a fraction
  where sysd reports none (one APK's signature check, dex2oat, the
  registration); no fraction is made up. Cancel (or Escape) stops the
  install in sysd, which removes what it wrote, and the dialog closes; once
  sysd registers the package Cancel is gone. The dialog is the same for a
  file opened from File Explorer, the Install APK button and drag and drop.
  A sysd without BeginInstall installs with InstallPackage: no steps, no
  Cancel. Refusals (bad
  signature, other signer, processor, Android version, downgrade) are
  explained. Google's own services (their package name, not signed by
  microG) get a warning that they cannot work as an app, with a button to
  the Google page; they can still be installed (`GoogleServicesHint`). The
  manager parses nothing itself (04-security.md).
- **Google** (M-4, docs/spec/07-google-services.md): the tier sysd reports
  (none, or microG after sign-in) with what it gives; Sign in
  (BeginGoogleSignIn: sysd opens Google's page), Cancel sign-in, Sign out
  (after a confirmation), the account's address and "Open microG
  settings" (andruna-launch with microG's package). The page follows sysd
  with GetGoogleAccount, then WaitGoogleAccount on a connection of its
  own, so the end of a sign-in on Google's page reaches it. Google's own
  services are shown as "later, experimental" and cannot be turned on;
  what no tier offers (Play Integrity and SafetyNet, Play Protect
  certification, Play Billing, Widevine) is fixed text. A sysd without
  the requests answers UnknownRequest and the page says so.
- **App page** (M-2): header with icon, label, package, version; Open
  (andruna-launch), Pin to Start (creates the app's Start menu shortcut and
  says how to pin it; Windows allows only the user to pin), permissions
  (InspectPackage on the installed APKs in `app\<package>\`), app size,
  data size (`data\<package>\` on disk), install date, Diagnostics, and
  Uninstall with "keep the app's data", and the window size (ADR 0109):
  "Use default" or a preset, and "Reset saved size", written to
  `system\window-settings.txt` and `system\window-sizes\<package>.txt`,
  which sysd reads when it opens the app's window. Clear cache and Clear
  data (after a confirmation) send ClearPackageData: sysd empties the
  app's cache directories, or stops the app and empties its whole data
  directory, deletes its keystore keys and URI grants; the page shows what
  was freed and measures the data again. An older sysd makes both say
  "not available yet". "Back up data..." and "Restore data..." (ADR 0263,
  `Pages/BackupDialog.cs`, `ViewModels/BackupViewModel.cs`): the app's
  permission first, then the file, the password (typed twice for a new
  backup), the progress with Cancel, and what became of the app's keys.
  GPU preference says "not available yet". The
  permissions list leaves out what the app declares for itself (its own
  package's permissions and AndroidX's
  `DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION`), as Android's installer does.
- **Diagnostics** (M-3): service state; the app crashes sysd remembers
  (explained in plain language); the missing functions each app called,
  most-called first (03-components.md, "missing function counters"); the
  last 200 lines of `sysd.log` and `host.log`; "Open logs folder".
  A button leads to the report page.
- **Report a problem** (M-3): the one flow for reports, through the report
  worker ([ADR 0161](../docs/decisions/0161-reports-sent-from-the-app.md),
  [ADR 0261](../docs/decisions/0261-one-report-flow-with-screenshots.md);
  `ReportEndpoint` in `Core/Diagnostics/ReportSender.cs`; Debug builds read
  `ANDRUNA_REPORT_ENDPOINT` and `ANDRUNA_REPORT_KEY`). It opens from the
  side navigation, an app's page and context menu, the crash dialog, and
  the title bar and menu of an app's window, then with sysd's picture of
  that window (`Core/Diagnostics/ReportCapture.cs`). One page
  (`Pages/ReportPage`): problem or suggestion, the app, the description
  (optional for a crash, else at least 10 characters), up to 4 pictures
  (`ReportPictures.cs`; `Pages/PictureEditor.cs` blacks out parts), the
  app's log and the system's log (`ReportLogs.cs`), "See exactly what is
  sent" with every field after redaction, the public-issue warning, Send.
  Sending is an HTTPS POST of the report to `services/report-worker` (30 s
  timeout), then one of its pictures, then the app's installation files in
  parts when the user ticked them and the service takes them
  ([ADR 0266](../docs/decisions/0266-report-center-and-installation-files.md);
  `Core/Reports/ReportSendFlow.cs`, one for the whole program: it names each
  step, waits for a lost connection and goes on without the window). The result shows the issue number
  and link, and offers to save pictures that did not get through; a failure
  (network, timeout, 429, a refused key or report, 5xx, or a non-JSON
  answer such as a filter's block page) is explained. "Save report to file"
  saves a .zip with the description, the pictures, a summary (versions,
  crashes, counters) and the logs, no app data, under `diagnostics\reports`
  and shows it in Explorer (Debug builds with `ANDRUNA_MANAGER_NO_SHELL=1`
  do not open Explorer). The user name, machine name, profile paths, e-mail
  addresses, account SIDs, IPv4 and IPv6 addresses (not loopback), MAC
  addresses and `ssid=` values are replaced in the texts, never in
  pictures. An exception anywhere in the flow is shown on the page; it
  never reaches the dispatcher. For screenshots, Debug builds read
  `ANDRUNA_MANAGER_DEBUG_REPORT_TEXT` (a description),
  `ANDRUNA_MANAGER_DEBUG_REPORT_SHOW` (`preview`, `end`, `hide`, `files`,
  `sending` or `sent-without-pictures`; in the report center `mine`, `issue`
  or `reply`), and `ANDRUNA_MANAGER_DEBUG_WIDTH` (at least
  640) and `ANDRUNA_MANAGER_DEBUG_HEIGHT` for the window's size.
  With `ANDRUNA_MANAGER_ROOT` and no `ANDRUNA_REPORT_ENDPOINT` a Debug build
  has no report worker, so tests never reach the real one.
- **Check with an AI agent**
  ([ADR 0280](../docs/decisions/0280-an-app-problem-given-to-the-users-own-agent.md)),
  in the crash dialog and on the report page: `Pages/AgentFolderDialog.cs`
  shows and makes a folder under `diagnostics\agent` from the redacted
  payload of the report (`Core/Diagnostics/AgentFolder.cs`) and the
  instructions in `docs/agents`, which ship in `agents\` beside the manager.
  Nothing is sent and no agent is started. For screenshots:
  `ANDRUNA_MANAGER_DEBUG_REPORT_SHOW` `agent`, `agent-preview`,
  `agent-ready` or `agent-failed`.
- **Extra components** (ADR 0286): packages of apps from a signed list,
  `src/Andruna.Manager.Core/Components/`. `ComponentSource.Product` has the
  list's address, empty for now: the page then contacts nothing.
  `ComponentService` downloads (with `UpdateHttp`), checks and unpacks
  (`ComponentUnpacker`), and installs each app through the install dialog; its
  state is in `%LOCALAPPDATA%\Andruna\components`. A Debug build reads the
  list from `ANDRUNA_COMPONENTS_CATALOGUE` (on the loopback address), signed
  by `ANDRUNA_UPDATE_SIGNER`. Packages are made with
  `installer/components/build_components.py`.
- **Report center** (ADR 0266): the public issues, read through the worker
  (`Core/Reports/ReportService.cs`), the user's own and the followed ones
  (`FollowStore.cs`, `diagnostics\my-reports.json`), and replies.
  `SafeMarkdown.cs` turns what people wrote into plain text with a few
  attributes, `Pages/MarkdownView.cs` shows it. Of strangers on GitHub only
  the number of comments is shown, and links work only in a developer's text. `FollowWatcher.cs` looks for
  news every 2 hours or so; the menu gets a badge and the window a banner
  (`Notifications/ReportPresenter.cs`).
- **Settings** (M-5, M-6): language (Windows, Hebrew, English), theme
  (Windows, light, dark), app windows (the default window size, phone
  portrait unless changed, and "Remember last size per app", ADR 0109;
  "Title bar in the app's color", on unless changed, which open windows
  follow at once, ADR 0166), About with version, architecture, service state and
  third-party notices. While the page is shown the service state is asked
  every second without starting sysd, so a stopped, restarted or failing
  sysd shows at once; the probing stops when the page is left. A language
  change asks for a restart, after which the whole window, including the frame, is laid out right to left for Hebrew.
- **Third-party notices** (M-6): opened from About; shows
  `THIRD_PARTY_NOTICES.txt` from the app folder in a read-only monospace
  text box that stays left to right in Hebrew. A missing or unreadable file
  is shown as an error, not as an empty text.
- **Notifications** (D-14): Android notifications from sysd become Windows
  app notifications, source "Andruna", the app's label as attribution, at
  most 20 per app and minute (120 for updates that do not pop up); a click
  opens the app through andruna-launch. A cancelled notification is removed.
  The logo, the picture and the progress bar are sysd's
  ([ADR 0200](../docs/decisions/0200-notification-icons-state-and-toasts.md));
  the images are files in `%LOCALAPPDATA%\Andruna\notification-icons`,
  deleted four days after their last use.
- **Crash dialog** (P-23): when an app process ends abnormally, a small
  window says which app stopped and why (the runtime's reason, or the exit
  code explained), with "Open again", "Send report" (the report
  page for that crash) and "Close". It comes from sysd's dialog queue (below); only a
  sysd without the queue makes the manager show it for the AppCrashed event.
- **System dialogs** (P-22, P-23,
  [ADR 0070](../docs/decisions/0070-system-dialogs-hosted-by-the-manager.md)):
  `Dialogs/DialogPump` long-polls WaitDialog on a connection of its own and
  reports the first frame and the user's choice on a second one (both
  passive, so a background manager does not keep sysd running).
  `Notifications/DialogPresenter` opens a window per dialog, centered over
  the window in the foreground (the app). The runtime permission dialog
  shows the app's icon and label and one question per permission group:
  "While using the app", "Only this time", "Don't allow" for camera,
  microphone and location, else "Allow", "Don't allow". Escape or the close
  button answer "dismissed"; no button is the default. A background manager
  builds one permission window at start without showing it, so the first
  dialog does not pay for loading its code.

Package and version strings inside Hebrew text are isolated as left to
right (U+2066 ... U+2069) so they read correctly.

## Text direction

Every text element takes its paragraph direction from the UI language, not
from its first letter: the implicit TextBlock, TextBox and RichTextBlock
styles and the named text styles in `App.xaml` set
`TextReadingOrder="UseFlowDirection"`, dialogs and windows get
`App.FlowDirection`, and paragraphs built in code use `Ui.Paragraph`. So a
Hebrew sentence that starts with "Andruna" stays right to left. In the
Hebrew strings every Latin word is isolated as left to right (U+2066 ...
U+2069), every placeholder in both languages as its own direction (U+2068
... U+2069), and a string whose first strong character would be Latin
starts with U+200F, for the places that do not set the direction (window
titles, notifications). Values that are left to right by nature (package
names, paths, logs, the report preview) set `FlowDirection="LeftToRight"`
where they stand alone; an app's label keeps its own direction
(`DetectFromContent`). `RightToLeftTests` checks all of this.

Page headers use `HeaderPanel` (`Core/Layout/HeaderLayout.cs`): the title
and its commands share a line when they fit; otherwise the title keeps its
line at its natural width and the commands wrap below it, mirrored in
Hebrew. A title never breaks inside a word.

## Strings

Every user-facing string is in both `.resw` files under the same key. XAML
uses `{l:Str Key=Name}`, code uses `Loc.Get` / `Loc.Format`, view models get
an `IStrings`. The tests check that both languages have the same keys and
placeholders and that every key used in code exists.

## Settings file

`%LOCALAPPDATA%\Andruna\system\manager.json`, for example
`{ "language": "hebrew", "theme": "dark" }`. A missing or broken file gives
the defaults.

## sysd protocol (client side)

The manager speaks the binary pipe protocol of
[andruna-ipc](../crates/andruna-ipc/README.md), version 1, which is
authoritative; `Sysd/SysdWire.cs` is its C# codec and `Sysd/SysdClient.cs`
the client.

- Pipe `\\.\pipe\Andruna.sysd.<user SID>.<session id>.default`
  (`SysdEndpoint`; the session id comes from `ProcessIdToSessionId`).
- Opened with identification-level impersonation; before anything is sent,
  the pipe owner and the server process token must show the same user.
  Otherwise the manager reports that it does not trust the service.
- One connection, kept open while the window is (it keeps sysd from exiting
  on idle); calls are serialized on it with increasing request ids. If sysd
  closed it, the next call reconnects once. A check every 10 s reopens a
  lost connection. Install, inspect and uninstall may take 10 minutes.
- The event stream (WaitEvents, 0x0010) uses a connection of its own: a
  long poll of up to 25 s that sysd answers as soon as an event arrives.
  Such a connection does not keep sysd running.
- Requests an older sysd does not know are answered `UnknownRequest`; the
  pages then say "not available yet" for that feature.
- System dialogs (WaitDialog, DialogShown, FinishDialog, 0x0020 range)
  use two connections of their own; see "System dialogs" above.
- Error responses keep their code; each code has a localized message
  (`ServiceMessages.ForError`). Unknown codes are failures.

The codec is tested against the golden payloads the Rust encoder writes:
`crates/andruna-ipc/tests/golden/v1.txt` (basics), `v1-pkg.txt` (package
manager), `v1-events.txt` (events and diagnostics) and `v1-dialogs.txt`
(system dialogs). The test-only pipe
server in `tests/` speaks the same protocol.

If sysd does not answer and `andruna-sysd.exe` is next to the manager, the
manager starts it (at most once every 10 s) and retries the connection for
up to 3 s; in the background it never starts sysd. The manager stays on this pipe
and does not use Binder
([ADR 0069](../docs/decisions/0069-manager-talks-to-sysd-over-the-pipe.md)).
sysd starts a background manager itself when it queues a dialog and none
polls.

## Screenshots

Debug builds only, for machines whose screen cannot be captured (a locked
session):

- `ANDRUNA_MANAGER_SNAPSHOT=<file.png>` renders the main window, with an
  open dialog drawn over it, 5 s after start, then exits.
  `ANDRUNA_MANAGER_SNAPSHOT_CRASH=<file.png>` and
  `ANDRUNA_MANAGER_SNAPSHOT_DIALOG=<file.png>` do the same for a crash
  dialog and a permission dialog. Mica and the caption buttons are drawn by the system and are not
  in the image.
- `ANDRUNA_MANAGER_SNAPSHOT_DIR=<folder>`: while the window is open, each
  `<name>.request` file put in the folder is rendered to `<name>.png`
  (with an open dialog) and deleted. End-to-end checks drive the manager
  through UI Automation (invoke, select, scroll patterns: no input is
  injected) and take their screenshots this way.
- `ANDRUNA_MANAGER_INSTANCE`, `ANDRUNA_MANAGER_ROOT` and
  `ANDRUNA_MANAGER_SETTINGS` point the manager at a development sysd
  instance (`andruna-sysd --instance <name> --root <dir>`), data tree and
  settings file, so the user's Andruna is not touched. What the manager
  starts follows them: sysd when it does not answer, andruna-launch (Open)
  and the Start menu shortcuts get `--instance` and `--root`, shortcuts go
  to `<root>\start-menu`, and the single-instance key and running mutex
  include the instance, so a development manager neither hands its command
  line to the user's manager nor is mistaken for it. A Release build
  made with `-p:AndrunaDevOverrides=true` reads them too (measurements of
  an optimized build; never shipped).
- `ANDRUNA_SCREENSHOTS=<folder> dotnet test ui/tests/Andruna.Manager.Tests
  --filter Screenshots` renders every page in Hebrew and English, light and
  dark, against the tests' fake sysd with demo apps (the only place the
  demo data exists). Without the variable that test does nothing.

None of this is compiled into Release builds.
