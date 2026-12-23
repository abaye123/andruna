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

## Amendment (2026-12-23)
What the first stage left out, as Android 17 does it. The decisions and
the maintainer's answers above stay: each install, also one of several
apps, is one question to the user.

- **Partial sessions** (`MODE_INHERIT_EXISTING`, `removeSplit`): the new
  version is the staged APKs and, for every split they do not replace or
  remove, the file of the installed version, checked again by its
  signature. All have one package name, version code and signer. The app
  must be installed. `setDontKillApp` is accepted and reported by
  `getInstallFlags`, but the app is stopped: its files cannot be replaced
  while it runs.
- **Multi-package sessions**: the children are checked first, the user is
  asked once, in a window that names every app (dialog type 16), and all
  are installed or none. andruna-pkg writes a journal before it moves the
  first file; the one write of the package database is the commit point.
  When sysd ends before it, the next start puts every earlier version
  back; when it ends after it, the next start finishes. This also covers an
  install of one app, whose files could be lost between the move and the
  database write before.
- **Sessions are kept** by the system server
  (`/data/system/install-sessions.bin`: ids, owner, parameters, parent and
  children, names) and their files by sysd, across a restart of either. At
  its first use after a start the system server tells sysd which sessions
  it has; sysd deletes the files of all others, and the system server
  drops a session whose files are gone. A session is abandoned three days
  after its creation, checked at a start, as on Android. Each record has a
  checksum: a damaged one is logged and dropped with the sessions it was
  one install with, the others stay.
- **`transfer`** follows Android's checks. The target must hold
  `INSTALL_PACKAGES`, which no package has here, so it always ends with
  Android's exception for that.
- **`file://`** of an app below API 24 is opened and copied by sysd with
  the file access of that app (its own directories and the shared storage
  it may read), never sysd's or the system server's.
- **Limits while writing**: a length the app gives is checked before the
  file is opened, and what the system server or sysd copies stops at the
  limit. An app writes through its own descriptor without a check until
  the next `openWrite` or the commit.
- `openWrite` from an offset gives a descriptor that only appends there.
  Bytes of a known length in the middle of a file are refused with an
  IOException. With an unknown length what follows the offset is cut off,
  for an app that goes on with a file it wrote only in part; Android keeps
  it until it is written over.
- `abandon` of a committed session sends its receiver
  `STATUS_FAILURE_ABORTED`, as on Android. While the user is asked it
  waits for the answer, whose result is the one sent.
- When the kept sessions cannot be read at the moment, sessions fail
  (IllegalStateException) until they can; nothing is deleted meanwhile.

Invariants, each with a test:
1. An app acts only on its own sessions.
2. A commit gives its receiver one result; a second commit, or a second
   confirmation, of the same session does nothing.
3. A failed or interrupted commit leaves the installed packages as they
   were, all of them.
4. Nothing that is not signed by the installed signer replaces it.
5. Staged files go at abandon, after the commit and at expiry.

## Consequences
- Store apps install and update apps; each install needs the user's
  "Install". `canRequestPackageInstalls` stops being always false.
- New broker calls (install write, commit, abandon, uninstall, failed
  install) and three dialog types; staged files are deleted at abandon, after the commit and
  when no kept session has them.
- Staged (APEX) sessions are refused, as on a device without them.
- Tests on the production path: tests/install-requests-app installs a
  second app by intent and by session, updates it and is refused a
  downgrade, installs from the media store's Downloads and is told of a
  download it cannot install; then a partial and a multi-package session,
  `file://` addresses, and a session that goes on after a restart
  (`crates/andruna-sysd/tests/app_installs.rs`).
