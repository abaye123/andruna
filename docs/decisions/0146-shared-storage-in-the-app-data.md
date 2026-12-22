# 0146 - Shared storage in each app's own data

**Status:** proposed, 2026-12-03; where the files are is replaced by ADR 0236

## Context
On Android, the primary shared storage volume ("Internal shared storage",
`/sdcard`) is always mounted, and it always has the standard directories
(`Download`, `Pictures`, `DCIM`, `Documents` and the others of
`Environment.STANDARD_DIRECTORIES`). File managers, downloaders and
editors list it, write to `Download`, and treat a volume that is not
`mounted` as an error ("storage is no longer available").

Until now Andruna's system server reported the primary volume at
`/sdcard` in state `removed` (D-19, the mapping of shared storage to the
user's Windows folders, is not built). An app process sees `/` in its own
data directory, so `getExternalFilesDir` already worked: the app made
`/sdcard/Android/data/<package>` itself, in its own data. Teyin, a file
manager, found no `/sdcard` and no `Download` folder and showed an empty
storage screen.

Teyin also showed that `appops.checkOperationForDevice`, the call behind
`AppOpsManager.checkOpNoThrow`, took the unsupported path. Its empty reply
reads as 0, `MODE_ALLOWED`: every app was told it held every operation,
all files access (`MANAGE_EXTERNAL_STORAGE`) included.

## Decision
- **The primary volume is `mounted`**, described as Android describes it
  ("Internal shared storage"), at `/sdcard`. Each app's `/sdcard` is a
  directory of its own data: andruna-app makes it with the standard
  directories when the app's process starts (`framework::prepare`).
  Files the app writes there are real and persist with the app's data.
- **The app ops checks are served** (`checkOperationForDevice`,
  `checkOperationRaw`, `checkOperationRawForDevice`, `checkAudioOperation`,
  `noteOperationForDevice`) with the operation's default mode, as
  `checkOperation` already was.
- **All files access follows its permission** (`MODE_DEFAULT` instead of
  Android's default `MODE_ERRORED`). `MANAGE_EXTERNAL_STORAGE` is granted
  at install to an app that requests it, as every permission outside the
  runtime ones is (ADR 0134); an app that does not request it has no all
  files access. Android asks the user on a settings page that Andruna does
  not have. Since an app's shared storage holds only its own files, the
  access gives the app nothing it could not already read and write.

## Consequences
- Apps see shared storage as on a device: file managers list `Download`
  and the other folders; apps that save to `Download` or `Pictures`
  succeed.
- What an app saves there is visible only to that app: not to other apps,
  not to Windows, and not to the media store (ADR 0128). It is removed
  with the app's data at uninstall, unlike on Android. D-19 (the user's
  folders) remains the proper fix; until then the user cannot open a
  download an app saved. Recorded in docs/plan/quality-debt.md.
- All files access granted without the user's answer is recorded as
  quality debt: the proper fix is the special app access page (sysd's
  dialog), with Android's `MODE_ERRORED` until the user allows it. It
  must come with D-19, when the access would reach the user's files.
- Tests: `crates/andruna-sysd/tests/system_services.rs` (the volume is
  mounted, `Download` exists and takes a file, an app without
  `MANAGE_EXTERNAL_STORAGE` is not a storage manager); andruna-app's
  `framework` unit test (the standard directories); the sweep's use stage
  for Teyin (open `Download`).

## Amendment, 2026-12-03
The maintainer decided that all files access needs the user's answer
before the alpha. This replaces the third point of the decision ("All
files access follows its permission") and the consequence about it.

- **As Android.** `MANAGE_EXTERNAL_STORAGE` is `signature|appop`: an app
  that requests it does not hold it (andruna-pkg no longer grants it at
  install; `checkPermission` answers denied). The app op's default is
  `MODE_DEFAULT`, which `Environment.isExternalStorageManager` resolves
  through that permission: false until the user allows the access.
- **The user's answer.** An app opens Settings'
  `ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION` (with `package:` and its
  own package) or `ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION`. The system
  server pauses the app's activity, as the settings page covering it
  would, and asks sysd (`PERM_REQUEST` with the permission). When the app
  requests the permission and the access is not allowed yet, sysd shows
  its permission dialog through the manager (the path runtime permissions
  and location use, ADR 0134), in the user's language: it names the app
  and says the access covers the shared folders Andruna keeps for it.
  "Allow" stores the app op in the package record (`allowed_ops`) and the
  op is `MODE_ALLOWED`; "Deny" or no answer leaves it, and the app may ask
  again (there is no "don't ask again" on a settings page). sysd announces
  the allowed ops with the package (a fifth word of the `package` control
  line), so a new process sees them; a change invalidates the apps'
  cache of app op modes, as Android's AppOpsService does (without it,
  the app kept reading its first answer). The activity is then resumed with
  `RESULT_CANCELED` and no data, as the settings page sets no result.
  While the dialog is open, the app opening the page again (its activity
  relaunched for a window change and asked again) waits for the same
  answer instead of a second dialog.
- **Not done.** Another package's settings page is not opened
  (`START_INTENT_NOT_RESOLVED`, counted); the settings intents do not
  resolve through `PackageManager` (as the other system screens Andruna
  answers itself); the access cannot be taken back from the manager yet
  (no per-app permissions page with toggles). Recorded as quality debt.
- **Tests.** `crates/andruna-sysd/tests/system_services.rs`: the app
  requests the permission and is not a storage manager, opens the
  settings intent, the test allows the dialog as the manager would, the
  result and the resumed activity see the access, the package record
  keeps it, and a new process of the app sees `MODE_ALLOWED`. Unit tests
  in andruna-pkg and sysd (`permissions`), and the manager's
  `PermissionPromptTests`.

## Amendment, 2026-12-11
`getExternalCacheDir` and `getExternalCacheDirs` gave every app null: the
framework never makes these directories in the app's process, it always asks
`StorageManager.mkdirs`, which refused. sysd, which already opens media files
there, now makes an app's own directories (`Android/{data,media,obb,
sandbox}/<package>/...`) in that app's `sdcard`, for the package that calls
and no other, and refuses a path that a link leads out of it. Tests:
`documents::shared` and `AppStoragePathsTest` (which paths), and
`system_services.rs` (an app writes in each directory, also after it deleted
its cache directory).
