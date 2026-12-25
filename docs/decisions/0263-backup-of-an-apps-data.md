# 0263 - An encrypted backup of one app's data, and its restore

**Status:** accepted, 2026-12-25. Decided by the maintainer: on the app's page the user
saves one app's data to a file and restores it, also on another PC; the file
is always encrypted with a typed password, and there is no recovery of it.

## Context
An app's data holds sign-in tokens, and the app can write anything in its
data directory, links included. A restore replaces data the user has now.
Android backs up an app's data by the app's own rules and leaves its
Keystore keys on the device.

## Decision
- **What is saved.** The app's credential and device protected storage, its
  own shared storage and its WebView profile. Left out as on Android:
  cache, code cache, `no_backup`, native libraries, OBB files (they stay
  through a restore). Links, sockets and pipes are counted and left out.
  Not in the file: the APK, files in the user's Windows folders,
  permissions and settings in Andruna, `AccountManager` accounts and saved
  passwords, which sysd keeps outside of the app's data.
- **The app's rules** are Android's for a cloud backup: `allowBackup`,
  `fullBackupContent`, the `cloud-backup` section of `dataExtractionRules`
  (`clientSideEncryption` holds), read from the installed APK for a backup
  and again for a restore. Rules that cannot be read refuse both. A
  `BackupAgent` of the app's own is not run; its files are saved.
- **A restore** needs the same package, the same signer or one it rotated
  from, and an installed version no older than the saved one, except with
  `restoreAnyVersion`. As on Android it replaces the data and leaves
  notification channels, jobs and the keystore as they are.
- **Nothing runs meanwhile.** The job claims the package: starts, updates,
  "Clear data" and uninstall answer Busy, and every process in the app's
  container is ended. sysd's own work in the app's data keeps out too: a
  running download or Google sign-in refuses the job, a new download and
  the removal of an old one's file wait for its end. A wrong password or
  file does not end the app.
- **All or nothing.** The whole file is decrypted, checked and written to
  `data\.restore-<package>` before anything present is touched. A journal
  and two renames swap the directories. A cut-off swap is settled when sysd
  starts; if that failed, before the app starts and before an install,
  update, uninstall or download uses the data. Until then all of these are
  refused, with an error of its own that does not say the data was kept. A backup goes to a temporary file that Windows deletes with
  the process, and is renamed when it is flushed.
- **The file** (`.andbackup`, version 1): Argon2id (64 MiB, 3 passes, 4
  lanes; read up to 512 MiB, 10, 16) with a fresh salt; AES-256-GCM of
  Windows in chunks, nonce = counter and last-chunk mark (STREAM), header as
  associated data. The key is new for each file. Names are untrusted: no
  `..`, drive, stream, device or trailing dot or space, no two equal
  without case, bounds on count and depth. Content is not compressed, so a
  small file cannot grow into a large one.
- **New dependency:** `argon2` with `blake2` (MIT or Apache-2.0).
- **Passwords** have 10 characters or more, are normalized to NFC, travel
  over the user's own pipe only and are zeroed after use, except the text
  that the password box of the manager holds.

## What an app sees on another PC
Keystore keys never leave a PC, so `getKey` gives null and `containsAlias`
false, as after a restore to a new phone. An app that handles this asks for
a sign-in; one that does not may fail until its data is cleared. WebView's
cookies are encrypted by Windows for the user of the PC and are lost there
too; other web storage moves. The file has a digest of each key's identity,
so the end of a restore says whether keys are missing. On the same PC all
stay valid.

## Questions for the maintainer
1. **Apps that opt out** (`allowBackup="false"`, common with banks) are
   refused, with the reason. Android 12 moves the data of such an app
   between phones over a cable all the same. Should a restore on the user's
   own PCs count as that? Proposed: no, since a file can go anywhere.
2. Should a backup be offered before "Clear data" and uninstall?

## Consequences
A restore needs free space for a second copy of the data. An app with a
large cache is saved without it. A lost password is a lost backup.
