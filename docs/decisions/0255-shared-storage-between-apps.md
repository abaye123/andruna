# 0255 - Shared storage between apps

**Status:** accepted by the maintainer, 2026-12-22 (an app reaches other
apps' files only when the user allowed it, as on Android). Proposed: the
points marked (P).

## Context
What apps save is in the user's Windows folders, a folder per app (ADR 0236),
and each app's container opens only its own. A gallery, a music player or a
file manager needs the files of the others. On Android `READ_MEDIA_*`,
`READ_EXTERNAL_STORAGE` or all files access opens them, through the media
store and through their paths.

## Decision
- **One tree for the others.** The folders of all apps appear below shared
  storage as `/sdcard/Andruna/<folder>/<directory>/...`, for example
  `/sdcard/Andruna/Camera app/DCIM/Camera/1.jpg`. An app's own files stay
  where they were (`/sdcard/DCIM/...`). `_data` of another app's item is its
  path in the tree; `RELATIVE_PATH` is the owner's. (P)
- **sysd decides, at each request**, from the user's stored answers. The
  system server asks sysd for each open, delete, rename and listing, and
  passes no decision of its own; the app's process gets handles only.

  | The app targets | Permission | It sees of other apps |
  |---|---|---|
  | any | all files access | everything, and may change it |
  | 33 and later | `READ_MEDIA_IMAGES`, `_VIDEO`, `_AUDIO` | that kind |
  | 29 to 32 | `READ_EXTERNAL_STORAGE` | images, video and audio |
  | up to 28 | `READ_EXTERNAL_STORAGE` | everything |
  | up to 28 | `WRITE_EXTERNAL_STORAGE` | also to change it |

  Without a permission the tree is not there: not listed, `ENOENT` for each
  path, no rows. An app that targets below 23 cannot ask; the user is asked
  the first time it looks for media. (P) Access to photos the user selected
  (`READ_MEDIA_VISUAL_USER_SELECTED`) gives nothing yet.
- **The file decides, not its path.** sysd opens the file, takes the name
  Windows says it has, and only then checks: it must be below the folder of
  one app, and its kind is that of its real name. Links, `..`, short names,
  device names and streams lead nowhere. Only the mapped directories are in
  the tree; `Android/`, an app's data and the user's other files are not.
- **Whose a folder is**: the installed app it was made for, if its signers
  are the same or rotated from them. The files of an app that is gone, and of
  folders the user made inside `Andruna`, are nobody's; apps with the
  permission see them.
- **Changing other apps' items.** Without write access, writing, renaming or
  deleting throws `RecoverableSecurityException`, whose action asks the user;
  `createWriteRequest`, `createDeleteRequest`, `createTrashRequest` and
  `createFavoriteRequest` ask for up to 2000 items. sysd shows the question
  (the app, how many files, the first names) and remembers a yes for the
  files themselves (volume and file id) until the app's process ends. The
  question is for the process that asked: a request of an app that does not
  run is refused.
- **Taking a permission back** ends the app's process, as ADR 0203 says, and
  with it the handles it has.
- **Files outside the `Andruna` folders are not visible** to any app through
  a permission: the user's own Pictures, Music, Videos, Documents and
  Downloads stay closed, and the file picker is the way to give one of them.
  Whether that should change is a question for the maintainer.

- **Where a picture was taken** (2026-12-25) is, as on Android, only for its
  owner, for `ACCESS_MEDIA_LOCATION` and for all files access. Every other
  app, also one the owner granted the item to, reads a picture or video
  without the GPS fields of its EXIF, XMP and MP4 metadata, by address and by
  path: a copy that sysd makes. That of a file of up to 32 MB is made within
  the open and gone with its last handle. A larger file is looked at and
  copied beside the calls, at most four at a time: the open is answered
  "again" (`EAGAIN`, `ErrorCode::Again`) until it is ready, and the system
  server or the app's process asks again, so it takes as long as the drive
  needs. The work fails when the drive gives nothing for 30 s and stops when
  nobody asks for 30 s; the copy stays for 5 s to 2 minutes, by what it
  cost, for the next open. A file whose metadata cannot be read, or is more
  than is looked at, does not open for such an app. What an app may read is
  decided when it opens the file, as Android's MediaProvider takes the ranges
  it leaves out at the open: a handle to a file that was empty or said no
  place then also reads what is written to it later. `MediaStore.setRequireOriginal` throws
  `UnsupportedOperationException` for it.

## Alternatives
- One `/sdcard/DCIM` with everybody's files merged, as Android has it: two
  apps' files of one name collide, and each access of an app to its own files
  would go through sysd instead of Windows.
- Access lists on the files for each app that has the permission: thousands
  of changes at each answer, and none could tell a picture from a text.

## Consequences
- An app that has a fixed path of another app in it (`/sdcard/WhatsApp`)
  does not find it; one that uses the media store or lists folders does.
- An open in the tree costs a round trip to sysd; the reads and writes after
  it are the app's own.
- `mkdir` and `rename` by path in the tree are refused (quality-debt.md).
- Tests: `shared_media::tests`, `permissions`, `fs::shared` (andruna-lx) and,
  through the real guest with two apps of different signers,
  `shared_media_app`.
