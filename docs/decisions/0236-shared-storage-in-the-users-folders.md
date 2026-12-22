# 0236 - Shared storage in the user's folders

**Status:** accepted, 2026-12-23 (the maintainer chose the user's Windows
folders before the beta, and that an app reaches other apps' files only when
allowed)

## Context
An app's `/sdcard` was a directory of its own data (ADR 0146). The user could
not find what an app saved, and uninstalling the app deleted it, unlike on
Android. D-19 maps shared storage to the user's folders.

An AppContainer opens only what an access list grants it. Granting an app the
user's Downloads itself would give it every file there, and change the access
of files that Andruna did not make.

## Decision
- **A folder per app in the user's folders**, `<folder>\Andruna\<app name>`:

  | Shared storage | Windows folder |
  |---|---|
  | `Download` | Downloads |
  | `Pictures` | Pictures |
  | `Movies` | Videos |
  | `Music` | Music |
  | `Documents` | Documents |
  | `DCIM` | Pictures, `<app name> - Camera` |
  | `Recordings` | Music, `<app name> - Recordings` |

  The other directories and `Android/` stay in the app's data.
- **Only that folder is opened to the app**, to its AppContainer, with the
  user, administrators and the system. The user's folders and `Andruna` in
  them keep their access. An app sees no other app's files; that needs a
  permission and comes with an index over all apps' files.
- **Paths do not change.** The folders are mounted at `/sdcard/<directory>`
  and `/storage/emulated/0/<directory>`. Mount points on shared storage are
  found without case, as names there have none on Android. sysd resolves the
  same paths for the media store and the downloads.
- **A folder belongs to one app.** Its name is kept with the package and its
  signers. A name that is taken, by another app or by a folder of the user,
  gets a number. The same developer's app gets its folder again after a new
  install, with access for the new container; another developer's app of that
  package name gets another folder. A folder found under another name than its
  own (a short name such as `WHATSA~1`) is not used.
- **Files stay** when the app is uninstalled or its data cleared, as on
  Android. Folders are made when the app starts, and those still empty go
  when it ends. While the app runs they cannot be deleted or renamed: the app
  could not make them again.
- **What earlier versions kept moves** at the app's next start, or before
  sysd first uses its files, by renaming: a file is always in one of the two
  places. One whose name is taken gets a number.
- **Files the user puts in the folder** are opened to the app at its next
  start (Windows lets a moved file keep its access), up to 4000 entries. No file is
  replaced: moves and downloads take a free name.
- **When a folder cannot be used**, that directory stays in the app's data and
  the log says why: a link or a file in its place, a volume without access
  lists, damaged names, or old files that cannot be moved there (another
  volume).
- Only the installed product uses the user's folders. A development or test
  root has them in `<root>\user-folders`.

- After Andruna itself was removed with its data, no record says whose a
  folder is: a new install gives the app a new one, and the old one stays.

## Alternatives
- The user's folders themselves: every app would read all of the user's files,
  and Windows would show Andruna's access on each.
- One `Andruna` folder for all apps: an app without any permission would read
  what the others saved, which Android has not allowed since version 10.
- Copying files out when the app ends: two copies, and none while it runs.
- Folders made only at the first write: the app writes by itself, and may not
  make a folder there.

## Consequences
- The low integrity label and the app's entry stay on a file that the user
  moves elsewhere on the volume, as Windows does with any moved file. The app
  has no path to it.
- A move between a mapped directory and the app's data fails with `EXDEV` when
  Windows has the folder on another volume; Android has one volume there
  (docs/plan/quality-debt.md).
- Tests: `user_folders` (names, isolation, a new install, another developer,
  the move, links), `system_services.rs` (an app writes, moves and lists files
  through every name) and the camera tests (media store).
