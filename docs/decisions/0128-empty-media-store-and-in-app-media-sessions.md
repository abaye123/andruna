# 0128 - An empty media store, and media sessions within the app

**Status:** proposed, 2026-12-02

## Context
Music and video apps use two platform pieces from their first screen:
- **The media store.** They query `MediaStore.Audio`, `Images` and
  `Video` for the device's media. On Android the classes are a module of
  their own (framework-mediaprovider), and the `media` authority is
  MediaProvider's. Andruna's framework build had the module's API only for
  compiling (`jar = "stub"`), so Metro ended with
  `NoClassDefFoundError: MediaStore$Audio$Media`.
- **Media sessions.** Their playback service creates a MediaSession
  (directly, through MediaSessionCompat or through Media3). The session's
  controller drives the player, and lock screens, notifications and
  Bluetooth read it. Andruna had no `media_session` service, so creating a
  session threw a NullPointerException.

Andruna has no shared storage for apps yet: the primary volume is
"removed" (StorageManagerService, D-19). Spec 04-security.md says the media
store is to be served by sysd. Nothing on Windows reads Android sessions
yet.

## Decision
- **The media store's classes** are compiled into framework.jar when
  referenced, as framework-media's are (`aosp/framework/sources.toml`).
  `Intent` names MediaStore, so MediaStore and all its nested classes are
  in. No MediaProvider runs.
- **The `media` authority is the system server's, and empty**
  (`MediaStoreProvider`), as Android's MediaProvider answers on a device
  with no media:
  - a query returns no rows, with the columns asked for (or `_id`);
  - `MediaStore.getVersion` and `getGeneration` answer a fixed version and
    0;
  - insert returns null (no volume to put it on); update and delete change
    nothing; files are never opened.

  When shared storage comes, this provider is where the user's media
  becomes visible, through sysd.
- **`media_session` serves sessions within their app**
  (`MediaSessionService`):
  - `createSession` gives the app a session and its controller.
  - What the session sets (metadata, playback state, queue, extras,
    events, volume) reaches the controllers registered on it.
  - The controller's transport calls, commands and media buttons reach the
    session's callback.
  - Only the session's app may use its controller.
  - `getSessions` and the active-session listeners answer the caller's own
    sessions only.
  - Media keys and Windows' media controls do not reach sessions yet.

## Consequences
- Music and video apps start, and their players run. A library is empty
  until shared storage exists.
- A session's metadata does not show anywhere outside the app; Windows'
  media transport controls are recorded as quality debt.
- Tests: `crates/andruna-sysd/tests/platform_services.rs` (from an app:
  an empty audio query with the asked columns, the version, a session whose
  controller reaches its callback and sees its metadata); the sweep's
  interact stage for Metro and Transistor (Media3).

## Amendment, 2026-12-03: an app's own items
Open Camera, saving a picture as camera apps do on Android 10 and later,
inserted a pending item into `content://media/external_primary/images/media`
and showed "failed to save" when the store returned null. Since ADR 0146
each app has a mounted primary volume in its own data, so the store now
keeps what an app adds there.

- **Insert** into `images`, `video`, `audio`, `downloads` or `file` (of
  `external` or `external_primary`) gives a row and creates its file, as
  MediaProvider does: `RELATIVE_PATH` must start with a top folder the
  collection allows (`DCIM` or `Pictures` for images, and so on;
  `IllegalArgumentException` otherwise, as on Android) and defaults to the
  collection's folder; the display name is cleaned as MediaProvider cleans
  it, gets the extension of its MIME type, and is numbered (`IMG (1).jpg`)
  when the name is taken. A legacy `_data` path in the app's shared
  storage names the file instead.
- **The file** is in the app's `/sdcard`. The system server, which cannot
  open the app's data, asks sysd on the broker channel (`MEDIA_OPEN` with
  the path relative to it and the mode; `MEDIA_DELETE`); sysd checks the
  path, makes the folders for a write and checks that Windows resolved
  every step inside the app's storage, then passes the handle.
  `openFile`, `openAssetFile` and `openTypedAssetFile` (the item itself,
  no thumbnails) give it to the app.
- **`IS_PENDING`** hides the item from queries unless they ask
  (`QUERY_ARG_MATCH_PENDING`); clearing it publishes the item and reads its
  size. `IS_TRASHED` likewise.
- **Query** answers the caller's own items: `_id`, `_display_name`,
  `mime_type`, `relative_path`, `_data` (`/sdcard/...`), `_size`, dates,
  bucket, owner and the other columns the app set, with `AND`ed simple
  selections (`=`, `<`, `LIKE`, `IN`, `IS NULL`), sort order, limit and
  offset. **Update** sets the pending, trashed and favorite flags and other
  columns; **delete** removes the row and the file. Changes notify
  observers. **`scan_file`** (MediaScannerConnection) adds or updates the
  item of a file the app wrote itself.
- An app sees only its own items: no other app's files are in its storage
  (ADR 0146). Rows live while the system server runs.

Consequences: camera, recorder and editor apps save to DCIM, Pictures,
Movies and Music and find their items again. Not done, as quality debt:
rows are not kept across a restart of the system server (the files stay);
renaming or moving an item through `update`; the `.pending-` file name of
a pending item; thumbnails; selections beyond the simple forms (a query
with one returns no rows, an update or delete changes nothing, counted as
missing). Tests: `crates/andruna-sysd/tests/camera_app.rs` (the captured
JPEG saved as a pending item in DCIM/Camera, hidden, written, published,
read back through the store, through its path and on the host, a second
item numbered, a delete removing its file), sysd's unit tests of the path
checks (`documents::shared`), and the broker channel's golden file.

## Amendment, 2026-12-11: items are kept across restarts
The addresses of items are what apps store in their own databases. They
died with the system server, though the files stayed.

- The items are in `media-index.txt` in the system server's data
  (`MediaIndex`), written by the services' writer (ADR 0204).
- An id is never given again, so a kept address never means another item:
  each run begins 1000 ids after the last one on disk, for the ids given
  before a kill whose items were not written yet.
- An item whose file the app deleted itself goes when its address is
  queried, or with the first query after a restart. A list does not look at
  every file: each look is a call to sysd.
- Removing an app or clearing its data forgets its items, whose files go
  with the same data.
- `GENERATION_ADDED` and `GENERATION_MODIFIED` are the item's own.

Tests: `MediaIndexTest` (the file), `special_access.rs` (an app's item, one
whose file it deleted and the next id, over a new system server).
