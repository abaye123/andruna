# 0211 - Apps that install apps

**Status:** accepted, 2026-12-13, by the maintainer. Builds on
[ADR 0070](0070-system-dialogs-hosted-by-the-manager.md),
[ADR 0172](0172-app-owned-window.md),
[ADR 0174](0174-installer-of-record-set-by-the-user.md) and
[ADR 0203](0203-permissions-the-user-allows-and-takes-back.md).

## Context
Stores (Aptoide, issue 70; Aurora Store; F-Droid) and apps that update
themselves install APKs. Today `PackageInstaller.createSession` throws,
`ACTION_INSTALL_PACKAGE` and `ACTION_VIEW` of an APK resolve to nothing, and
`canRequestPackageInstalls` is false: these apps browse but cannot install
(docs/plan/quality-debt.md). Only the manager installs, from a file the user
chose.

## Decision
1. **Two ways in, one path.** `ACTION_INSTALL_PACKAGE` and `ACTION_VIEW` of
   `application/vnd.android.package-archive` resolve to a system activity
   (`org.andruna.packageinstaller`, as Android's package installer). Only
   `content://` addresses are read, by the system server as the requesting
   app (its own provider, one exported to it, or a URI grant); `file://`
   ends as on Android for an app targeting API 24 or later. A
   `PackageInstaller` session is the other way: `createSession`,
   `openWrite` (a file sysd creates in its staging directory; the app
   writes through its descriptor, Android's `fw.revocable_fd` mode, which
   is set for every app), `commit`. Both end in the same sysd commit.
2. **The user confirms every install.** A session's `commit` answers
   `STATUS_PENDING_USER_ACTION` with an intent to the same system activity;
   when the app starts it, sysd asks. The confirmation window is the
   manager's (ADR 0070), in front of the app and given the foreground as
   sysd's other dialogs (ADR 0172): the requesting app's name and icon, the
   new app's name, icon, version (and the installed version for an
   update) and the permissions it requests, new ones marked. "Install" or
   "Cancel"; closing it is "Cancel".
3. **"Install unknown apps" is a special app access** (ADR 0203):
   `REQUEST_INSTALL_PACKAGES` with the app op
   `android:request_install_packages`. An app must request the permission
   (an app below API 26 need not, see Q2);
   the first install it asks for opens sysd's access dialog before the
   confirmation, and `ACTION_MANAGE_UNKNOWN_APP_SOURCES` opens the same
   dialog. The manager's page of the app has the switch.
   `canRequestPackageInstalls` is the op's answer.
4. **Verified like a manager install.** sysd copies nothing it did not
   stage itself, and andruna-pkg installs from the staged files exactly as
   from the manager: signature, splits (all APKs of one session, base and
   splits), ABI, SDK, the same signer for an update and no downgrade, with
   Android's `versionCode` rule. An update of a running app stops it
   first, as Android does.
5. **Honest results.** Every outcome is Android's: `STATUS_SUCCESS`, or a
   `STATUS_FAILURE_*` with the legacy `INSTALL_FAILED_*` code in
   `EXTRA_LEGACY_STATUS` and a message; "Cancel" is
   `STATUS_FAILURE_ABORTED`. An intent with `EXTRA_RETURN_RESULT` gets
   `RESULT_OK` or `RESULT_FIRST_USER` with `EXTRA_INSTALL_RESULT`; a
   cancel is `RESULT_CANCELED`. Nothing reports success that did not
   happen.
6. **Installer of record.** The requesting app becomes the installing and
   initiating package (`getInstallerPackageName`,
   `getInstallSourceInfo`); a manager install clears it. ADR 0174's
   setting, when on, still wins.
7. **Uninstall requests.** `ACTION_DELETE`, `ACTION_UNINSTALL_PACKAGE` and
   `PackageInstaller.uninstall` ask the user in the manager's window and
   then uninstall through sysd, reporting Android's delete status. A
   package of Andruna's system image is refused.

## Answers of the maintainer (2026-12-13)
- Q1. Every install is confirmed, also an update by the app that
  installed it. Silent updates by the installer of record are a later
  step.
- Q2. Apps below API 26 that do not request `REQUEST_INSTALL_PACKAGES`
  get the same "install unknown apps" grant dialog, as Android before 8
  asked through its global "unknown sources" setting. They are not
  refused.
- Q3. `org.andruna.packageinstaller` is visible to apps.
- Q4. At most 4 GiB and 64 files per session, 8 open sessions per app.
- Q5. "Installed, Open" comes later.
- Q6. `fw.revocable_fd=true` for every app, so a session's writes go to
  the file staged for it, a mode Android itself has.

## Amendment (2026-12-13, issue 96)
- An APK at an address of the system's own providers (the media store,
  the documents of the file picker, the download manager's provider) is
  read the same way: with the access the app has itself (its own items,
  or a grant), never the system server's. A download has no file yet
  (ADR 0139), so its address cannot be installed from.
- An APK that cannot be read ends as Android's installer ends a staging
  that failed: `RESULT_FIRST_USER` with `INSTALL_FAILED_INVALID_APK` in
  `EXTRA_INSTALL_RESULT`, also without `EXTRA_RETURN_RESULT`. An address
  the app may not read is not told to the user; a file that cannot be
  opened is.
- The user is told when an install by intent fails and the app did not
  ask for the result, as Android's "App not installed": a message in the
  manager's window (dialog type 10) with the app when it is known and the
  reason by the public `STATUS_FAILURE_*` status, closed with "OK".
  "Cancel" is not told.

## Consequences
- Store apps install and update apps; each install needs the user's
  "Install". `canRequestPackageInstalls` stops being always false.
- New broker calls (install write, commit, abandon, uninstall, failed
  install) and three dialog types; staged files are deleted at abandon, after the commit and
  when sysd starts.
- Not yet: `MODE_INHERIT_EXISTING`, session transfer, staged (APEX) and
  multi-package sessions, `file://` for apps below API 24 (each answers as
  Android does when it is unavailable; quality-debt.md).
- Tests on the production path: tests/install-requests-app installs a
  second app by intent and by session, updates it and is refused a
  downgrade, installs from the media store's Downloads and is told of a
  download it cannot install (`crates/andruna-sysd/tests/app_installs.rs`).
