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
  not list, keeps its entries. An app's own item that the index does not have
  stays the app's until sysd finds no file for it.
- **Bounded** (P): 100,000 files, 50,000 of one app, 12 folders deep; when
  there are more, only the apps with the most have fewer. Hidden files and folders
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
  and grouping are followed, in SQL and as query arguments. What cannot be
  read matches nothing and is counted as missing.
- `update` with `DISPLAY_NAME` or `RELATIVE_PATH` renames or moves the file; a
  taken name gets a number. Observers of the collections are told of changes.

## Consequences
- `cargo test -p andruna-sysd shared_media` prints the time for 10,000 files.
- Without sysd's answer an app sees its own items only.
- Left (quality-debt.md): albums and artists as collections, thumbnails of
  videos, details of Matroska files, hiding the location in a picture.
