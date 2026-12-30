# andruna-ipc

The named-pipe protocol between clients (`andruna-launch`, later the
manager) and `andruna-sysd`. Architecture: [02-architecture.md, IPC](../../docs/spec/02-architecture.md#ipc).

## Endpoint

| Object | Name |
| --- | --- |
| Pipe | `\\.\pipe\Andruna.sysd.<user SID>.<session id>.<instance>` |
| Single-instance mutex | `Local\Andruna.sysd.<user SID>.<instance>` |

The instance is `default` in the product. Tests and development builds use
other instance names (and `--root` data directories) so they never touch a
running product sysd.

Security:

- The pipe's DACL is protected and grants access to the current user only
  (`O:<user>D:P(A;;GA;;;<user>)`). `PipeSecurity::allow_app_container` is
  the documented hook for AppContainer package SIDs; it also lowers the
  mandatory label so low-integrity container processes can connect. It is
  not used yet.
- The server creates its first instance with `FILE_FLAG_FIRST_PIPE_INSTANCE`
  and rejects remote clients.
- The client opens the pipe with `SECURITY_IDENTIFICATION` (the server
  cannot impersonate it) and checks that the server process runs as the same
  user before sending anything.

## Frames

```
u32 LE  payload length, 8 ..= 1 MiB
u16 LE  protocol version (1)
u16 LE  kind
u32 LE  request id (echoed in the response)
...     body
```

Integers are little-endian, booleans one byte (0 or 1), strings a `u16`
byte length and UTF-8. Trailing bytes are an error. A request in another
version gets `Error(UnsupportedVersion)` in version 1, then the connection
closes; a malformed frame gets `Error(Malformed)` and the connection
closes; an unknown kind gets `Error(UnknownRequest)` and the connection
stays open.

| Request | Kind | Body | Response |
| --- | --- | --- | --- |
| Ping | 0x0001 | - | Pong (0x8001): `u16` protocol version |
| Status | 0x0002 | - | Status (0x8002): `u32` pid, `u64` uptime ms, `u32` connections, `u32` hosts, `u64` idle timeout ms, `str` version |
| StartPackage | 0x0003 | `str` package | Started (0x8003): `u32` host pid, `bool` already running |
| FocusWindow | 0x0004 | `str` package | Focused (0x8004) |
| ListPackages | 0x0005 | - | Packages (0x8005): `u32` count, `str` each, sorted |
| InspectPackage | 0x0006 | `strs` APK paths, `str` locale | PackageDetails (0x8006), below |
| InstallPackage | 0x0007 | `strs` APK paths | Installed (0x8007), below |
| UninstallPackage | 0x0008 | `str` package, `bool` keep data | Uninstalled (0x8008); a running app is stopped first |
| ListPackageInfo | 0x0009 | `str` locale | PackageInfos (0x8009): `u32` count, PackageInfo each, sorted by package |
| StartActivity | 0x000A | `str` package, `str` activity | Started (0x8003), as StartPackage |
| ClearPackageData | 0x000B | `str` package, `bool` cache only | DataCleared (0x800B): `u64` bytes deleted. Cache only: the contents of `cache` and `code_cache` (credential and device protected) and the external cache; the app may run. Otherwise the app is stopped and its data directory emptied, its keystore keys and URI grants deleted, and the system server drops its notifications, alarms, jobs, shortcuts, pending intents and receivers (as on uninstall) |
| ClickNotification | 0x00A0 | `str` package, `i32` notification id, `str` tag | Started (0x8003), as StartPackage; pid 0 when the package is yet to start (ADR 0187) |
| PressNotificationAction | 0x00A1 | `str` package, `i32` notification id, `str` tag, `u8` action index, `u32` action key (both from its event), `str` typed text (at most 32 KiB, empty for none) | Started (0x8003), as ClickNotification (ADR 0207) |
| OpenShortcut | 0x00A2 | `str` package, `str` shortcut id (at most 300 bytes) | Started (0x8003), as ClickNotification (ADR 0251) |
| WaitEvents | 0x0010 | `u64` epoch, `u64` after, `u32` timeout ms | Events (0x8010): `u64` epoch, `u64` next, `bool` missed, `u32` count, events |
| GetMissingFunctions | 0x0011 | `str` package | MissingFunctions (0x8011): `u64` updated ms, `u32` count, (`str` name, `u64` calls) each, most-called first |
| ReportMissingFunctions | 0x0012 | `u32` count, (`str` name, `u64` calls) each | Reported (0x8012) |
| WaitDialog | 0x0020 | `str` locale, `u32` timeout ms | Dialogs (0x8020): `u32` count, `u64` cancelled ids, `bool` has dialog, dialog |
| DialogShown | 0x0021 | `u64` id | DialogShownNoted (0x8021) |
| FinishDialog | 0x0022 | `u64` id, `u16` choice | DialogFinished (0x8022) |
| RequestDialog | 0x0023 | `str` package, dialog body, `u32` timeout ms | DialogResult (0x8023): `u16` choice, `u64` request to shown, us (0: not reported); for a file picker PickResult (0x8024): `u64` request to shown, us, `u32` count, (`str` uri, `str` display name, `str` MIME type, `u64` size) each |
| FinishPicker | 0x0024 | `u64` id, `strs` paths | DialogFinished (0x8022) |
| InjectTouch | 0x0030 | `str` package, `u8` action (0 down, 1 move, 2 up), `i32` x, `i32` y (the app's window pixels); test instances only | Injected (0x8030) |
| DumpViews | 0x0031 | `str` package; test instances only | Views (0x8031): `bytes` the view hierarchy (ViewDebug DUMP, UTF-8) |
| BeginInstall | 0x0060 | `strs` APK paths | InstallBegun (0x8060): `u64` install handle. The install of InstallPackage, run in the background |
| BeginInstallDeletingData | 0x0063 | `strs` APK paths, `u64` version code of the kept data | InstallBegun (0x8060). BeginInstall for an app whose kept data is of a newer version (PackageDetails), which the user agreed to delete (ADR 0292) |
| WaitInstall | 0x0061 | `u64` install, `u32` after (sequence number, 0 for none), `u32` timeout ms | InstallProgress (0x8061): `u32` seq, `u8` stage (0 waiting, 1 copying, 2 verifying, 3 native libraries, 4 compiling, 5 registering, 6 finished), `u64` done, `u64` total (0: no fraction), `bool` cancellable; when it has ended, Installed (0x8007) or the error InstallPackage gives (23 Cancelled after a cancel) |
| CancelInstall | 0x0062 | `u64` install | InstallCancelNoted (0x8062): `bool` cancelling (false: it registers the package or has ended) |
| GetInstallerSource | 0x0070 | `str` package | InstallerSource (0x8070): `u8` choice (0 the curated list decides, 1 on, 2 off), `bool` the curated list names the package with its signing certificate, `u64` version code, `str` signing certificate SHA-256 digests, comma-separated (ADR 0174) |
| SetInstallerSource | 0x0071 | `str` package, `u8` choice | InstallerSource (0x8070), after the choice is kept and given to a running system server |
| GetAppLinks | 0x0090 | `str` package | AppLinks (0x8090): `u8` choice (0 the user was not asked, 1 on, 2 off), `u32` count, (`str` URI scheme, `u8` state: 0 not registered, 1 registered, 2 another program's) each (ADR 0199) |
| SetAppLinks | 0x0091 | `str` package, `u8` choice (1 or 2) | AppLinks (0x8090), after the choice is kept and the schemes are registered or removed; not from app processes |
| OpenLink | 0x0092 | `str` package (empty: any), `str` URI | LinkOpened (0x8092): `str` package that got it; or empty, `u32` count, (`str` package, `str` label) each for the user to choose from. The URI is never logged; not from app processes |
| GetPermissions | 0x00B0 | `str` package | Permissions (0x80B0): `u32` count, (`str` permission group or special access, `u8` state) each (ADR 0203, src/proto/permissions.rs) |
| SetPermission | 0x00B1 | `str` package, `str` name, `bool` allowed | Permissions (0x80B0), after the change; not from app processes |
| ListRunningApps | 0x00C0 | | RunningApps (0x80C0): `u32` count, (`str` package, `u8` state: 1 has a window, 2 works without one, 3 kept without a use) each (ADR 0187); not from app processes |
| StopApp | 0x00C1 | `str` package | RunningApps (0x80C0), after its process ended; not from app processes |
| ListPasswords | 0x00D0 | `str` locale | Passwords (0x80D0): `bool` enabled, `u8` Windows Hello availability, `u32` count, (owner, `bytes` user name, `u64` changed, ms since the Unix epoch) each, `u32` count, owner each ("never for this app"). An owner is `u64` id, `str` package, `str` label, `str` icon PNG, `u8` app (0 installed, 1 not installed, 2 signed by someone else). None of 0x00D0..=0x00D6 from app processes (ADR 0208, src/proto/passwords.rs) |
| SetPasswordsEnabled | 0x00D1 | `bool` enabled | Changed (0x80D1) |
| RevealPassword | 0x00D2 | `u64` id, `u64` window of the caller | Revealed (0x80D2): `bytes` password, after Windows Hello over that window; or NotVerified (0x80D3): `u8` its outcome |
| CopyPassword | 0x00D3 | `u64` id, `u64` window of the caller | Changed (sysd put it on the clipboard for a minute), or NotVerified |
| EditPassword | 0x00D4 | `u64` id, `bytes` user name, `u8` flag, `bytes` password (flag 1) | Changed |
| DeletePasswords | 0x00D5 | `u32` count, `u64` id each | Changed |
| AllowSavingPasswords | 0x00D6 | `u64` id of a "never" entry | Changed |
| CheckBackup | 0x0100 | `str` package | Possible (0x8100), or an error when the app does not let its data be saved. None of 0x0100..=0x0104 from app processes (ADR 0263, src/proto/backup.rs) |
| SaveAppData | 0x0101 | `str` package, `str` path, `bytes` password | Begun (0x8101): `u64` job |
| RestoreAppData | 0x0102 | `str` package, `str` path, `bytes` password | Begun (0x8101) |
| WaitBackup | 0x0103 | `u64` job, `u32` after, `u32` timeout ms | Progress (0x8102): `u32` seq, `u8` stage (0 preparing, 1 copying, 2 finishing), `u64` done, `u64` total, `bool` cancellable; or once Saved (0x8103): `u64` files, `u64` bytes, `u64` file size, `u64` left out; or Restored (0x8104): `u64` files, `u64` bytes, `u8` keys (0 none, 1 on this PC, 2 missing, 3 unknown), `u32` missing keys; or the job's error |
| CancelBackup | 0x0104 | `u64` job | CancelNoted (0x8105): `bool` cancelling |
| (any) | | | Error (0x80FF): `u16` code, `str` message |

`strs` is a `u32` count followed by that many strings. A locale is a tag
such as `he-IL` or `en`; empty means sysd's UI language.

- PackageDetails: `str` package, `u64` version code, `str` version name,
  `str` label, `u32` min SDK, `u32` target SDK, `str` signer SHA-256 (hex),
  `u8` signature scheme (1, 2, 3, 31), `strs` permissions, `strs` native
  ABIs, `str` selected ABI, `u64` installed version code (0 if none), `str`
  icon PNG path, `strs` URI schemes of links that can open the app (ADR 0199),
  `u64` version code and `str` version name of kept data that is of a newer
  version (0 and empty if none, ADR 0292).
- Installed: `str` package, `u64` version code, `str` version name, `bool`
  updated, `u8` compile status (0 compiled, 1 no code, 2 compiler
  unavailable, 3 compile failed; the package is installed in all cases),
  `str` compile message, `u32` shortcuts created.
- PackageInfo: `str` package, `str` label, `u64` version code, `str`
  version name, `str` icon `.ico` path, `str` icon PNG path, `strs`
  launcher activities, `u64` install time (ms since the Unix epoch), `u64`
  size in bytes, `str` AppUserModelID.

Error codes: 1 UnsupportedVersion, 2 Malformed, 3 UnknownRequest,
4 InvalidPackageName, 5 NotInstalled, 6 NotRunning, 7 NoWindow,
8 HostStartFailed, 9 Busy, 10 Internal, 11 InvalidPackage,
12 InvalidSignature, 13 SignerMismatch, 14 IncompatibleAbi, 15 SdkTooNew,
16 Downgrade, 17 InvalidSplits, 18 InstallFailed, 19 EncryptedBundle,
20 MixedPackages, 21 MixedSigners, 22 MissingBase, 23 Cancelled,
24 UnknownInstall, 25 MissingSplits, 26 DuplicatePermission,
27 PermissionDowngrade, 28 KeptDataNewer, 32 NotPermitted, 33 SystemPackage,
34 BackupNotAllowed, 35 WrongPassword, 36 BackupDamaged, 37 NotABackup,
38 BackupOfOtherApp, 39 BackupOfOtherSigner, 40 BackupOfNewerVersion,
41 BackupNewerFormat, 42 NoSpace, 43 BackupFile, 44 AppDataInUse,
45 AppDataUnusable, 46 AppDataNotSettled,
48 NoDialogHost, 49 UnknownDialog, 50 InvalidChoice, 51 DialogTimedOut.
Clients treat unknown codes as failures.

The package manager messages (0x0006 to 0x000B) have their golden payloads
in `tests/golden/v1-pkg.txt`. Install and inspect run synchronously on the
connection's thread and can take seconds (dex2oat); clients use a generous
timeout.

BeginInstall runs the same install on a thread of its own and answers at
once; WaitInstall is a long poll for its next progress report (the stage,
and `done` of `total` in the stage's unit, bytes; `total` 0 where the stage
cannot tell: one APK's signature check, dex2oat, the registration). Only
the process that began an install may follow or cancel it; others get
UnknownInstall, as does a handle whose result was already given. A cancel
stops the install at its next check (between file chunks, or by ending
dex2oat) and rolls it back as a failed install: nothing of it stays. From
the registering stage on, a cancel is refused. A running install keeps
sysd from exiting on idle. An older sysd answers BeginInstall with
UnknownRequest; clients then use InstallPackage.

### Number ranges

New kinds are added without a version change: an older server answers
them with `UnknownRequest`, which clients show as "not available yet".
To keep parallel work from colliding:

| Range | Owner |
| --- | --- |
| 0x0001..=0x000F | sysd basics and the package manager (install, uninstall, package details) |
| 0x0010..=0x001F | events, crash reports, diagnostics (manager and launcher) |
| 0x0020..=0x002F | system dialogs shown by the manager |
| 0x0030..=0x003F | test automation of a test instance |
| 0x0040..=0x004F | location settings |
| 0x0050..=0x005F | the launcher's starting window |
| 0x0060..=0x006F | installs with progress and cancel |
| 0x00A0..=0x00AF | what the user clicked in the shell (notifications, jump lists) |

Responses use the same number with the high bit set. Error codes 11..=31
belong to the package manager, 32..=47 to the 0x0010 range, 48..=63 to
the 0x0020 range. StartActivity
(0x000A) is defined with the package manager messages; sysd implements it
with the launcher.

### Events (0x0010)

A long poll. The client sends the `epoch` and `next` of its last answer
(first call: epoch 0, after `u64::MAX`, which returns the current position
at once). sysd answers as soon as an event newer than `after` exists, or
with none after the timeout (at most 30 s). sysd keeps the last 256 events;
`missed` says some were dropped, or that the epoch (a new sysd instance)
changed. A connection that sends WaitEvents stops keeping sysd alive, so a
background notifier does not hold sysd running.

Each event: `u64` seq, `u64` time (ms since the Unix epoch), `u16` type,
`u32` body length, body. Unknown types are skipped.

| Type | Event | Body |
| --- | --- | --- |
| 1 | NotificationPosted | `str` package, `i32` id, `str` tag, `str` channel, `str` title, `str` text, `u8` importance, `str` activity, `bytes` logo, `str` sub text, `bytes` picture, `u16` progress (thousandths; 0xFFFE busy, 0xFFFF none), `u8` alert once, `u8` number of actions (at most 5), for each: `u8` index, `u32` key, `str` title, `bool` takes text, `str` label of the text |
| 2 | NotificationRemoved | `str` package, `i32` id, `str` tag |
| 3 | AppCrashed | `str` package, `u32` pid, `u32` exit code, `str` reason |
| 4 | MicrophoneInUse | `str` package, `u8` active (1: the app's first capture started, 0: its last one stopped) |
| 5 | MicrophoneBlocked | `str` package (its own code opened the microphone past sysd, which ended it) |

sysd publishes AppCrashed when a host process ends on its own with a
non-zero exit code. Nothing posts notifications yet: the notification
service arrives with the framework, and publishes through
`andruna_sysd::events::Events::publish`.

### Missing functions (0x0011, 0x0012)

Names are `<area>:<entry point>`, for example `lx:epoll_pwait2` or
`service:package.getInstalledModules`. Only a host process sysd started
may report (sysd takes the package from the caller's process id, never from
the message; anyone else gets NotPermitted). sysd adds reports to
`diagnostics\<package>.missing`.

`tests/golden/v1-events.txt` (checked by `tests/golden_events.rs`) holds
the golden payloads of this range.

### System dialogs (0x0020)

sysd queues dialogs (a runtime permission request, a crash) and the
manager shows them ([ADR 0070](../../docs/decisions/0070-system-dialogs-hosted-by-the-manager.md)).
The manager long-polls WaitDialog on a passive connection (as WaitEvents;
DialogShown and FinishDialog make a connection passive too). The answer
lists the dialogs this process holds that were cancelled (close them
without a choice) and hands it the next dialog, which only this process
may then report shown or finish. App host processes get NotPermitted. A
dialog:

```
u64 id
str package
str label       (in the WaitDialog locale; the package name when none)
str icon PNG    (empty when none)
u16 type, u32 body length, body
```

| Type | Dialog | Body | Choices |
| --- | --- | --- | --- |
| 1 | Permission | `str` group, `strs` permissions, `bool` one-time offered | 0 dismissed, 1 allow (or "while using the app"), 2 only this time (one-time only), 3 don't allow |
| 2 | Crash | `u32` pid, `u32` exit code, `str` reason; when set, `u8` closed itself, `str` details for a report, `u8` not started (each with those before it) | 0 dismissed, 1 close, 2 open again, 3 report a problem |
| 3 | File picker | `u8` mode (1 open, 2 create, 3 folder), `strs` MIME types, `strs` patterns (empty: all files), `bool` multiple, `str` suggested name, `str` initial folder | 0 dismissed (FinishDialog), 1 picked (only through FinishPicker with the paths: one, or more when multiple) |
| 4 | Camera source ([ADR 0175](../../docs/decisions/0175-an-image-chosen-in-place-of-a-camera.md)) | `str` the camera's name | 0 dismissed (Cancel), 1 use the camera, 2 choose an image (sysd then queues a file picker) |
| 5 | Chooser ([ADR 0187](../../docs/decisions/0187-one-activity-service-and-process-model.md)) | `str` the app's title, `bool` "Always" offered, `u32` count of targets, each `str` package (empty: Windows' handler), activity, label, the activity's own label, icon PNG | 0 dismissed, n the target n (from 1), plus 0x8000 for "Always" |
| 6 | Sign-in offer ([ADR 0208](../../docs/decisions/0208-saved-passwords.md)) | `i32` left, `i32` top, `u32` width, `u32` height (physical screen pixels), `bool` right to left, `strs` user names | 0 closed, n the user name n (from 1) |
| 7 | Save a password (ADR 0208) | `str` user name, `bool` a saved one is updated | 0 not now, 1 save, 2 never for this app |
| 8 | Install an app another app asks for ([ADR 0211](../../docs/decisions/0211-apps-that-install-apps.md); the header's package is the app that asks) | `str` package, `str` label, `str` icon PNG path, `str` version name, `u64` version code, `str` installed version name, `u64` installed version code (both empty or 0: not installed), `strs` permissions, `strs` permissions the installed version does not request | 0 dismissed (Cancel), 1 install |
| 9 | Uninstall an app another app asks for (ADR 0211) | `str` package, `str` label, `str` icon PNG path | 0 dismissed (Cancel), 1 uninstall |
| 14 | Frame an image ([ADR 0252](../../docs/decisions/0252-framing-an-image-for-an-app.md)) | `str` JPEG path, `u32` width, `u32` height of the frame (0 by 0: the image's own shape) | 0 dismissed, 1 framed (only through FinishPicker with one text: quarters clockwise, left, top, width, height in 1/65536 of the turned image) |

Unknown types are skipped and answered 0. RequestDialog is a test
trigger: sysd accepts it only with `--test-dialogs` (else NotPermitted)
and answers when the dialog is finished, with NoDialogHost when no
manager took it within 15 s, or DialogTimedOut when it was shown but not
answered before the request's timeout (the holder then gets it as
cancelled). `tests/golden/v1-dialogs.txt` (checked by
`tests/golden_dialogs.rs`) holds the golden payloads of this range.

A file picker's paths go to sysd's documents service, which grants them
to the app ([ADR 0074](../../docs/decisions/0074-document-grants-by-handle.md));
the requester of a test picker gets the granted documents (PickResult).

Launcher and manager speak this pipe protocol; app processes use Binder
([ADR 0069](../../docs/decisions/0069-manager-talks-to-sysd-over-the-pipe.md)).

## Broker channel

`broker.rs` is the channel between sysd and the system server for the
services sysd brokers: the clipboard ([ADR 0073](../../docs/decisions/0073-clipboard-brokered-by-sysd.md))
and documents (ADR 0074). It runs on a sequenced-packet pipe
(`andruna-seqpacket`); a message may span parts of at most 60 KiB:

```
u16 version (1), u16 kind, u32 seq, u8 more, body
```

Strings and byte strings have `u32` lengths here (clipboard text may be
long). Every call carries the calling app (`u32` uid, `str` package);
the reply has the call's `seq`, notices have `seq` 0.

| Call | Kind | Reply |
| --- | --- | --- |
| ClipSet | 0x0301 | Done (0x0381) |
| ClipGet | 0x0302 | Clip (0x0382), none when empty or the caller is not focused |
| ClipDescription | 0x0303 | Clip without items |
| ClipHas | 0x0304 | Has (0x0384): `bool` clip, `bool` text |
| ClipClear | 0x0305 | Done |
| ClipWatch | 0x0306 | Done; then ClipChanged notices (0x03C0) |
| ClipOpen | 0x0307 | Handle (0x0385): `u64` handle in the system server, `u64` size |
| DocPick | 0x0310 | Docs (0x0386) |
| DocOpen | 0x0311 | Handle |
| DocQuery | 0x0312 | Docs (one) |
| DocChildren | 0x0313 | Docs |
| DocCreate | 0x0314 | Docs (one) |
| DocDelete | 0x0315 | Done |
| DocPersist | 0x0316 | Done |
| DocPersisted | 0x0317 | Grants (0x0387) |
| Keystore | 0x0320: `bytes` request (`andruna_keystore::wire`, ADR 0091) | Keystore (0x0388): `bytes` response |
| Choose | 0x0331: `str` title, `str` what "Always" is about (empty: not offered), `u32` count of targets, each `str` package, activity, label | Chosen (0x0395): `u32` the target from 1, 0 when dismissed |
| InstallWrite | 0x0332: `u32` session, `str` file name (letters, digits, `.`, `-`, `_`) | Handle, open for writing; sysd created or emptied the file in the caller's session (ADR 0211) |
| InstallCommit | 0x0333: `u32` session, `bool` from an install intent | InstallResult (0x0397): `u32` Android's legacy code (`INSTALL_SUCCEEDED`, `INSTALL_FAILED_*`), `str` package, `str` message; after the user's answer |
| InstallAbandon | 0x0334: `u32` session | Done |
| Uninstall | 0x0335: `str` package | InstallResult with `DELETE_*` codes, after the user's answer |
| ShareWrite | 0x033B: `u32` share, `str` display name, `str` MIME type | Handle, open for writing; a file sysd created in its own data (ADR 0229) |
| Share | 0x033C: `u32` share, `str` title, `str` text | ShareResult (0x0398): `bool` shared (false: the sheet was closed), `str` the target's name or empty; after the user's choice in Windows' share sheet |
| ShareAbandon | 0x033D: `u32` share | Done; the files written to the share are deleted |
| (any) | | Error (0x03FF): `u16` code (1 denied, 2 not found, 3 invalid, 4 no dialog host, 5 I/O, 6 unsupported), `str` message |

Notices sysd sends on its own: ClipChanged (0x03C0), Bluetooth (0x03C1,
`bytes` event, ADR 0135), LocationChanged (0x03C2, `str` package, empty
for every app: the user chose or cleared a location by hand, ADR 0153).


## Host channel

`host.rs` is a separate protocol on a separate channel: sysd and one app
host process (`andruna-app --host`), over two inherited anonymous pipes
whose handle values are in `ANDRUNA_HOST_CHANNEL` (ADRs 0036, 0037). Frames
have the layout above with their own version (`HOST_PROTOCOL_VERSION`, 2)
and an id of 0.

| Message | Kind | Direction | Body |
| --- | --- | --- | --- |
| Attach | 0x0101 | sysd to host | package, data dir, ART root, entry (`u8` 1: class path list, class, args; 2: `bool` + activity; 3: program, args), mode, runtime options, `bool` + boot image (`u64` base, `u64` size, `u16` count, extents: path, `u64` offset, addr, len), `bool` + window channel handles (`str`, ADR 0056) |
| Stop | 0x0102 | sysd to host | - |
| Hello | 0x0181 | host to sysd | `u32` pid, version |
| Running | 0x0182 | host to sysd | - |
| Refused | 0x0183 | host to sysd | message |
| MissingFunctions | 0x0184 | host to sysd | `u16` count, (name, `u64` calls) |
| Exit | 0x0185 | host to sysd | `u32` status, `u8` crash kind (0 none, 1 uncaught exception, 2 native fault, 3 abort, 4 other) and summary when not 0 |

Lists are a `u16` count and their items.

## Window channel

`window.rs` is the protocol between sysd and an app process that owns its
task window (`window_owner = "app"`, ADR 0172). Frames have the layout
above with their own version (`WINDOW_PROTOCOL_VERSION`, 2) and an id of
0. Optional values are a `u8` tag (0 absent, 1 present) followed by the
value only when present, and `f32` is its IEEE bits, so each message has
one encoding. Golden payloads: `tests/golden/window-v4.txt`. Both ends
are built from the same tree, so the version changes only when an
existing kind's encoding changes; a new kind keeps it, and a side that
does not know a kind refuses the message and ends the channel.

| Message | Kind | Direction | Body |
| --- | --- | --- | --- |
| Spec | 0x0201 | sysd to app | title, activity, caption color, splash colors, client size, size preset, placement, no activate, AUMID, `u32` + icon bytes (at most 512 KiB), starting window, bottom bar, chrome text, settings |
| SetTitle | 0x0202 | sysd to app | `str` |
| SetCaptionColor | 0x0203 | sysd to app | optional `u32` 0xRRGGBB |
| Settings | 0x0204 | sysd to app | `bool` app title bar |
| LocationUsed | 0x0205 | sysd to app | `u8` 1 position (`u32` hold ms), 2 status, 3 stopped |
| Focus | 0x0206 | sysd to app | - |
| Drive | 0x0207 | sysd to app | `u32` id, step |
| InputIdle | 0x0208 | sysd to app | `u32` id |
| CaptureMinimized | 0x0209 | sysd to app | `u32` id |
| Close | 0x020A | sysd to app | - |
| ImeCommitted | 0x020B | sysd to app | `u32` id |
| Activity | 0x020C | sysd to app | activity, as in Spec: the window's activity changed |
| InputChannel | 0x020D | sysd to app | `u32` id: create the task window's main InputChannel |
| FocusInputChannel | 0x0227 | sysd to app | optional `u32` id of the InputChannel request whose channel has the focus and gets the keys (absent: keys wait; so before the first one) |
| EditorReady | 0x0228 | sysd to app | -: an editor of the app's uid started its input connection; text typed after the focus moved waits for it |
| TouchMode | 0x0229 | sysd to app | `bool` on: whether windows are in touch mode now, for every InputChannel of the window |
| ChildInput | 0x020E | sysd to app | `u32` id: create an InputChannel for a further window (ADR 0108) |
| BindChildInput | 0x020F | sysd to app | `u64` child, `u64` surface (0: none), rectangle, `u32` flags (0x1 touch-modal, 0x2 focusable, 0x4 watch-outside) |
| RemoveChildInput | 0x0210 | sysd to app | `u64` child |
| UnplaceChildInput | 0x0211 | sysd to app | `u64` child |
| AddSurface | 0x0212 | sysd to app | `u32` id, `i32` z (above 0), rectangle, `bool` translucent: add a further window's surface (ADR 0108) |
| LayoutSurface | 0x0213 | sysd to app | `u64` surface, rectangle |
| DimSurface | 0x0214 | sysd to app | `u64` surface, `u16` per mille (at most 1000; 0: no dim) |
| RemoveSurface | 0x0215 | sysd to app | `u64` surface |
| Created | 0x0281 | app to sysd | `u64` HWND |
| Configuration | 0x0282 | app to sysd | Android configuration, content rectangle, scale, letterboxed, `u32` changes, display |
| Placement | 0x0283 | app to sysd | `i32` left, top, width and height in DIP |
| CloseRequested | 0x0284 | app to sysd | - |
| LocationIndicator | 0x0285 | app to sysd | - |
| FirstFrame | 0x0286 | app to sysd | `i64` uptime ns |
| Shown | 0x0287 | app to sysd | - |
| ImeEvent | 0x0288 | app to sysd | `u8` 1 composing (text, cursor, target), 2 commit (text), 3 finish |
| ImeCommit | 0x0289 | app to sysd | `u32` id, text |
| KeyboardLayout | 0x028A | app to sysd | `u64` HKL |
| Destroyed | 0x028B | app to sysd | - |
| Driven | 0x028C | app to sysd | `u32` id, optional error text |
| Idle | 0x028D | app to sysd | `u32` id, `bool` |
| Captured | 0x028E | app to sysd | `u32` id, optional (`u64` section handle in the app, `u32` width, height) |
| InputChannel | 0x028F | app to sysd | `u32` id, optional `u64` handle in the app: its end of a new seqpacket pair, given up; sysd takes it with `DuplicateHandle` and `DUPLICATE_CLOSE_SOURCE` and checks it is a seqpacket |
| ChildInput | 0x0290 | app to sysd | `u32` id, optional (`u64` child id, not 0, `u64` handle in the app as for InputChannel) |
| SurfaceAdded | 0x0291 | app to sysd | `u32` id, optional `u64` surface id in the app's compositor (not 0, not 1, the main surface, below 2^32) |

The app is not trusted: sysd decodes with `FromApp::decode_untrusted`,
which checks ranges, lengths, enumerations and handle forms, and passes
each message through a `Session`, which refuses messages out of order
(anything before `Created`, replies to requests sysd did not make, a
surface id the window already has; a window has at most `MAX_SURFACES`
further surfaces and waiting surface requests). sysd checks the surface
requests it sends with `ToApp::check_surface` (z above 0, a frame of at
least one pixel in range, a dim of at most 1000, never the main surface)
and the app checks them again before it applies them. A refusal ends the
channel. `tests/window_validation.rs` also runs a
mutation fuzz test of both decoders.

## Driver channel

The background driver's pipe (ADR 0164), a development tool:
`\.\pipe\Andruna.drive.<user SID>.<session>.<instance>`. sysd creates it
only with `--drive` or `ANDRUNA_DRIVE=1`. Its DACL allows the user alone,
after deny ACEs for all AppContainers; sysd also refuses a client that
runs as another user or in an AppContainer.

Frames are a `u32` little-endian length and the payload (at most 256 MiB).
A request is the command and its arguments in UTF-8, separated by NUL
bytes. A reply is a status byte (0 ok, 1 error), a `u32` text length, the
text (UTF-8) and binary data to the end: for `screenshot`, `u32` width,
`u32` height and the BGRA rows, top first. The commands are listed in
`andruna_sysd::drive` and by `cargo xtask drive`.
