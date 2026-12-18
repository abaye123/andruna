# 0220 - DownloadManager downloads through sysd

**Status:** accepted, 2026-12-18, by the maintainer.

## Context
ADR 0139 made `getSystemService(DownloadManager.class)` answer, with a
`downloads` provider that fails every request at once (`STATUS_FAILED`,
`ERROR_UNKNOWN`). Apps that fetch their content with DownloadManager get
nothing; store apps that download an APK and install it from
`content://downloads/...` cannot install (user report #96). Android's
DownloadProvider is an app of its own with a database, a job service and
an HTTP stack; the downloads go on when the requesting app ends.

## Decision
- **Two halves, over the broker channel.** The system server's
  `DownloadsProvider` (java/services) is the provider apps talk to: it
  keeps the rows (a state file, `downloads.txt` in the system data
  directory), checks the requests, answers `query`, `delete`, `getType`
  and `openFile`, gates on the PC's network and sends the broadcasts.
  sysd (crates/andruna-sysd `downloads`) fetches: one thread per download,
  at most 4 at a time, with WinHTTP (no new dependency), the PC's proxy,
  `Accept-Encoding: identity`, redirects 301/302/303/307/308 followed by
  hand up to 5 as Android does. It writes the file, shows the progress
  and completion notifications (strings in sysd's resources), and reports
  each change as a `DOWNLOAD_EVENT` notice. New broker kinds:
  `DOWNLOAD_START`, `DOWNLOAD_CANCEL`, `DOWNLOAD_OPEN`, `DOWNLOAD_DELETE`.
- **As Android's provider:** `INTERNET` required; `VISIBILITY_HIDDEN`
  needs `DOWNLOAD_WITHOUT_NOTIFICATION`; `http`/`https` only; the default
  `User-Agent` is `AndroidDownloadManager/<release>`. Statuses are
  `Downloads.Impl`'s (an HTTP status for an HTTP error, 492 for a file
  error, 495 for a broken transfer, 497 for too many redirects, 198 for
  no space), so DownloadManager computes `COLUMN_REASON` and
  `COLUMN_LOCAL_URI` itself. `ACTION_DOWNLOAD_COMPLETE` goes to the app
  for completed statuses (not for 198, as Android).
- **Destinations.** A `file://` hint is a path in the app's shared storage
  (`/sdcard`, ADR 0146): its own `Android/data|media|obb/<package>`
  directories, a standard public directory, or anywhere outside
  `Android/` for an app that targets below Android 10 and holds
  `WRITE_EXTERNAL_STORAGE`. sysd checks again that the path stays in the
  app's storage and outside other apps' directories. The default (the
  provider's cache) is `system\downloads\<package>` in sysd's data, never
  the app's; it is read only through `content://downloads/all_downloads/<id>`.
  An existing name gets `-1`, `-2` as Android does.
- **Access.** A row is its app's. The file opens for its app, for an app
  it granted the address to (`FLAG_GRANT_READ_URI_PERMISSION`), and for
  the package installer through `openFor` (so `ACTION_INSTALL_PACKAGE` of
  a download installs, ADR 0211). Opening is read-only; sysd opens the
  file as the owning app and hands the descriptor over.
- **Notification clicks** on a finished download open it (`ACTION_VIEW`
  as the app); on another, `ACTION_NOTIFICATION_CLICKED` goes to the app.
- **Restarts.** sysd stops every transfer when the system server's
  channel closes. At its next start the provider deletes the partial
  files of downloads that had not ended and starts them again from the
  beginning. A removed package or cleared data drops its downloads.

## Consequences
- Apps download and install what they download; the download outlives
  the app's process.
- Shortcuts recorded in docs/plan/quality-debt.md ("DownloadManager,
  first stage"): no retries or back-off, no `Range` resume, running
  downloads are not paused on a network change, no network security
  config check, no Downloads UI or media scanning.
- Tests: unit tests in sysd against a local HTTP server (redirects,
  headers, names, failures, cancel), the Java row store and selection
  parser, the codec golden file, and the guest test
  crates/andruna-sysd/tests/download_app.rs (`tests/download-app`), which
  downloads from the test's own server and installs the APK.
