# 0206 - Who waits for the disk in sysd

**Status:** proposed, 2026-12-11

## Context
The first replacing `rename` of a process can wait 20 s (ADR 0204). The system
server's services no longer wait for it. sysd still had stores that wrote a
file under the lock its readers take, or on a thread that others wait for:

- `system\packages.json`: one lock was held for a whole install, its compile
  and its write included, so every app start, list and permission question
  waited for the install of any other app.
- `documents\grants.tsv`, `system\locations.tsv`: under the lock that apps'
  opens of documents and questions for a location take.
- `system\accounts.dat`: under the lock that every read of a token takes.
- The keyboard layout's `layout.kcm`: for a window that an app owns on the
  thread that reads this window's messages, for windows of sysd's compositor
  on the one thread that handles the events of all of them. The text of an
  input method, moves, closes and the start of input passed there behind it.

## Decision
### Writer threads for what nobody has to wait for
`file_writer.rs` has two threads for sysd, as the system server has
(ADR 0204). Of each file only the newest content waits, so an older one never
replaces it. A store's content is synced and kept beside the file as
`<name>.next.<n>`, which is the state from then on; the second thread replaces
the file with it. `layout.kcm`, which andruna_inputd reads, has no state beside
it: only the second thread writes it. A failed write
is tried again after 50 ms and then at doubling times up to a minute, and
logged (`file_not_written`) from the fourth failure. A thread ends when
nothing waits for it. It writes:

| File | What a kill between the change and its write loses |
| --- | --- |
| `grants.tsv` | the last document or folder an app persisted or released; the grants of an app uninstalled or cleared at that moment come back, for a package of the same name |
| `locations.tsv` | the last manual location chosen or removed |
| `layout.kcm` | nothing: it is written again at each start |

The time is milliseconds, also where renames wait. Android writes persisted URI grants late, too.

- At its orderly end, after the apps and the windows, sysd waits 5 s at most for
  what is left and logs each file it gave up (`file_lost`).
- The choice of a manual location is answered before it is on the disk; a disk
  that refuses it is in the log, no longer in the answer. The choice counts
  from the call on.
- andruna_inputd is told to read the layout again by the writer, once the file
  has it. Of several changes during a wait only the last one is loaded.

### What stays synchronous, without its readers
- **Packages.** An install, update, uninstall or permission answer returns
  when the file has it and fails, undone, when it cannot be written. Readers
  take a pointer to the packages as the file has them, under a lock that is
  never held for the disk. Changes are made one after another, each from the
  one before: an older state cannot replace a newer one.
- Installs, uninstalls and recompiles exclude each other with a lock of their
  own, for the files of the packages. A permission answer does not take it, so
  it waits for no install; an update keeps the answers given while it ran.
- **A start waits for its own app only.** While an app is installed, updated
  or uninstalled its files and its record do not belong together; its start
  waits until that ended, as before, and the starts of other apps go on.
- **Accounts.** A change is made on a copy, written, and then taken into
  memory. When the write fails the accounts are as they were. Whoever reads
  sees what the file has.

## Consequences
- During an uninstall or an update the lists show the app as it was until the
  database is written.
- Where the windows were (ADR 0109) keeps the writer thread it has, for now
  ([quality debt](../plan/quality-debt.md)).
- New stores of sysd use the writer, or state why their caller has to wait.
- `links.rs`, `installer_source.rs` and `pending_resets.rs` are not changed:
  they still write on the threads of their requests.
- The tests hold the real file with an oplock (`testkit::disk::HeldFile`), so
  the code under test waits in its own `rename`; nothing in the shipped code
  knows of it.
