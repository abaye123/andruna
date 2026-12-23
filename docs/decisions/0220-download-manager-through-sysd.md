# 0220 - DownloadManager downloads through sysd

**Status:** accepted, 2026-12-18, by the maintainer; amended 2026-12-23
(retry and resume).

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

## Amendment, 2026-12-23: retry and resume

Approved by the maintainer for the beta. Replaces "Restarts" above and the
first shortcuts. The rules are those of Android's DownloadThread and
DownloadInfo (android-17.0.0_r1).

- **One attempt at a time.** `DOWNLOAD_START` is one attempt and carries
  what earlier ones left (file, bytes, size, ETag, failures). sysd decides
  how it ends (`downloads/resume.rs`), the system server keeps that in the
  row and starts the next one (`DownloadRetry.java`), so the count, the
  delay and the bytes survive a restart of either.
- **Retry.** A broken transfer (495), 500, 503 and a file error (492) are
  followed by another attempt after 30, 60, 120 and 240 s, each up to half
  longer at random, or after a 503's `Retry-After` (30 s to 24 h; 30 s when
  it is missing or a date). The fifth failure in a row without data ends
  the download with its error; data starts the count again. While it waits
  the app sees `STATUS_PAUSED` with `PAUSED_WAITING_TO_RETRY`,
  `PAUSED_WAITING_FOR_NETWORK` (no network) or `PAUSED_QUEUED_FOR_WIFI`
  (it needs an unmetered one). Other errors, 502 and 504 included, are
  final, as Android's are. An app now hears of a dead server after some
  minutes, not at once.
- **Resume.** `Range` with `If-Match`. A lost connection with data but no
  ETag, and a 200, 412 or 416 to a resume, end with `ERROR_CANNOT_RESUME`.
  A file has the size the first response announced, or the download fails;
  a response without a length, chunks or `Connection: close` is refused.
- **Stricter than Android**, so that two versions are never joined: a 206
  must have a `Content-Range` that starts at our byte, with the same total
  and, when it names one, the same ETag; a weak ETag counts as none.
- **Restart.** sysd syncs the file before it tells its progress, and the
  provider keeps that every 2 s. The next system server goes on from
  there; a file that is longer is cut to it. Without an ETag the download
  starts again from the beginning in the same file (Android asks for the
  rest unchecked). An attempt waits for the one it replaces to let go of
  the file.
- **One owner per file.** sysd knows which files attempts write and never
  opens or deletes one for another download; a download whose file name was
  taken over starts again under a numbered name.
- **One broadcast.** The end and that `ACTION_DOWNLOAD_COMPLETE` is due
  are on disk before it is sent; one that was due is sent at the next
  start.
- **Network changes.** A running download that may not use the network
  that came (metered, roaming) is paused with its file (`DOWNLOAD_CANCEL`
  with a status) and goes on when an allowed one comes. When there is no
  network the transfer is left to fail by itself. A notification says that
  a download waits for an unmetered network.
- **Moved for good.** After a 301 or 308 later attempts, and the row's
  address, use the new one.
- **Tests.** Unit tests in sysd with a server that cuts connections,
  changes the ETag, ignores `If-Match` or `Range` and answers 503;
  `DownloadRetryTest` for delays, networks and what a restart reads; the
  guest test crates/andruna-sysd/tests/download_resume.rs, which ends the
  system server in between.
