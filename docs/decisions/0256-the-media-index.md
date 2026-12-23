# 0256 - The media store has an index of the files

**Status:** accepted by the maintainer, 2026-12-22 (the gallery over shared
storage). Proposed: the points marked (P).

## Context
The media store knew only what apps told it (ADR 0128): not a picture an app
wrote by its path, not what the user put into a folder, no width, duration or
date, and only simple selections.

## Decision
- **sysd indexes the files** of all apps' folders (ADR 0255): folder, path,
  kind, MIME type, size, time, and from the content width, height,
  orientation, duration, date taken, title, artist and album.
- **Built off the startup path**: a thread starts with the first question of
  the media store. Rows are there at once; what is in the files follows.
  Windows tells of changes, which are looked at after a short pause.
- **The system server asks only for changes**: a session and a sequence
  number, with what is gone, in pages of 1000. It keeps the rows (ids stay
  across restarts) and answers queries; before each query it asks for the
  changes and for the app's access.
- **Not seen is not gone.** A folder whose drive is away, or that Windows does
  not list, keeps its entries and its owner, also across a restart of sysd;
  the walk itself says what it could not see. sysd answers "no such file" only
  when the folder is there, and another error while it is away. An app's own
  item that the index does not have stays the app's until sysd, which is then
  asked for the file (100 with each question, on a thread of its own), finds
  none; at most 50,000 such items wait for that.
- **No question waits for the disk**: whose a folder is, is asked from what
  the last walk found. A walk that could not read all is repeated after
  30 s, then after twice that, up to 10 minutes.
- **Bounded** (P): 100,000 files, 50,000 of one app, 20,000 folders of one app,
  12 deep; when there are more, only the apps with the most have fewer. Hidden files and folders
  with `.nomedia` are files, not media. Files that are only in the cloud are
  listed and not opened, so nothing is downloaded.
- **A file's content is untrusted.** The parsers are ours, in safe Rust, read
  a bounded part of the file, and are run on mutated files by a test (more
  with `ANDRUNA_FUZZ_ITERATIONS`). A damaged file is listed without details.
- **What was read is kept** in `system/shared-media.json` by path, size and
  time. A damaged file means reading again, nothing else.
- **Selections** are parsed as SQLite's expressions (`AND`, `OR`, `NOT`,
  parentheses, `LIKE`, `GLOB`, `IN`, `BETWEEN`, functions, arithmetic) and
  evaluated on the rows; no SQL reaches a database. Sort order, limit, offset
  and grouping are followed, in SQL and as query arguments. Length, words and
  depth (64) are limited, so none can use up the stack of the system server.
  What a query cannot read matches nothing and is counted as missing.
- **`update` and `delete` choose their items as `query` does**, so pending
  and trashed ones only with `QUERY_ARG_MATCH_PENDING` and `_TRASHED`; an
  item's own address always means it. A selection that cannot be read, a
  name in it that is no column (also in double quotes, which SQLite takes
  for a text) and an argument that is not followed, such as a limit, throw
  `IllegalArgumentException`: other items than the app means would change.
- `update` with `DISPLAY_NAME` or `RELATIVE_PATH` renames or moves the file; a
  taken name gets a number. Observers of the collections are told of changes.

## Consequences
- `cargo test -p andruna-sysd shared_media` prints the time for 10,000 files.
- Without sysd's answer an app sees its own items only.
- Left (quality-debt.md): albums and artists as collections, thumbnails of
  videos, details of Matroska files, hiding the location in a picture.
