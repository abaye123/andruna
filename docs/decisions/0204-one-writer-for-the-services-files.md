# 0204 - One writer thread for the files of the system server's services

**Status:** proposed, 2026-12-11

## Context
Ten stores of the system server wrote their files where the state changed:
on the control thread (`installer-source`, `package-reset`), on Binder threads
under a service's lock, or on a thread of their own. A write waits for the
disk. Every line of sysd waits behind the control thread, so a launch, a
window change or a reset stood for seconds, and apps crashed for it.

What takes the time was measured on a developer PC with a third-party virus
scanner and an NVMe disk:

- The writer says which step of a slow write took how long. In 22 runs of
  `package_reset.rs` it was the `rename` of the system server's first write:
  1.2 to 20.05 s, 17 times more than 17 s, beside at most 28 ms for each of
  the other steps. Later renames took milliseconds (one later sync took
  1.1 s). Uninstalls, where sysd deletes directories, took up to 21 s.
- A program of 40 lines without anything of Andruna, built just before, has
  the same: its first rename took 20.05, 20.03, 9.1 and 16.1 s (the last one
  signed with our self-signed certificate), and again 12 to 20 s when the same
  file was started once more. The wait starts with the rename, not with the
  process: a first rename 30 s after the start took 20.04 s.
- What waits is a rename over a file that exists. Of one new program, run in
  one process per way at the same time, two processes that replaced a file
  waited together, 5.9 s each; the ones that renamed to a new name or used
  `ReplaceFileW` did not (22 ms at most). sysd has the same: in one process
  four placements of windows were saved to new files at once, and the first
  one that replaced its file took about 18 s.
- It comes and goes: minutes later 16 processes in a row, of these and of
  other new programs, replaced files and none waited more than 1.5 s.
- A long installed, widely known program (the Python interpreter) with the
  same Windows calls never waited so: 2.5 ms in the median and 1.6 s at most
  in 1900 renames, whatever the flags of `FILE_RENAME_INFO`.

So the wait is put in front of the first replacing rename of a process whose
program is not known, from outside the process; the round 20 s look like a
time limit.
The virus scanner is the likely cause, but it was not turned off to prove it.
It is not a retry of ours (there is none), not a handle we hold and not a
flag. `andruna-lx` stays as it is, and no thread that others wait for may
write a file. `ReplaceFileW` in place of the rename is not taken: it was only
tried in a small program, it is not one step as `rename(2)` is, and a way
around a check of the user's scanner is a decision of its own.

`package_reset.rs` failed for this: at the commit before, 6 of 10 runs failed
on the same PC, each time since the system server did not answer
`package-reset` in time.

## Decision
- `StateWriter` is one daemon thread. Each `StateFile` has at most one write
  waiting, and what it writes is asked for when its turn comes: the newest
  state wins and an older one cannot follow it. The same content is not
  written again.
- The content goes to `<name>.new`, is synced, and renamed to
  `<name>.next.<n>`, a name no file has, with the next number. That does not
  wait as above, and from then on the state is kept: readers take the highest
  number before the file itself.
- Then a second thread (`StateSettler`) replaces the file with it by
  `rename(2)`, the normal way, so a scanner sees the replacement as before.
  Nobody waits for this thread. A state that an ended system server left
  beside its file is read by the next one, which finishes the replacement.
- The numbers keep an old state from coming back. Lower ones are deleted
  before the highest one goes into the file's place. So a state left from
  before is never newer than the next write, and the rename of an old system
  server that still ends fails, because the state it moves is deleted.
- A `<name>.new` is read only where there is neither the file nor a kept
  state, as versions before this decision could leave it, and the stores
  refuse a cut one.
- A write that fails is tried four times within 150 ms, since a virus scanner
  can hold a file open for a moment. Then it is logged, once per file until
  one succeeds, and tried again at the file's next change, at the end, and
  otherwise after 1 s and then at doubling times up to a minute.
- The system server flushes before it exits, until every state is kept: when
  sysd closes the control
  channel and after an uncaught exception, 4 s at most. sysd waits 5 s for it
  (1 s before), also when no app ran.

### What waits for the disk
- The first `ANDROID_ID` an installation gives: the call returns once the key
  is on disk and fails when it cannot be. Apps keep the value, and another key
  gives another value. Values after it follow from the key. The caller waits
  on its own Binder thread, without the store's lock.
- `setComponentEnabledSetting` with `PackageManager.SYNCHRONOUS`, as the flag
  promises.
- Nothing else: the other calls promise nothing about the disk.

### Packages and the kept state at the start
- The jobs and shortcuts of a package are taken up only when it is still
  installed. The services did not wait for sysd's lines about the packages, so
  one that came late lost them. They now wait for a new line,
  `packages-known`, which follows the last package.
- Resets from before the start came before the services listened and were
  lost. They are now kept until every service is created, and answered then.

### Uninstall and clear data
- sysd notes every reset in `system\pending-resets.txt` before it tells the
  system server, and takes it off on `package-kept <package>`, which the
  system server sends once no file has the package's state and none has a
  failed write. What is left in the file is sent to the next system server,
  which applies it once its services are created, before it starts an app. So
  a system server that is killed between the two brings nothing back.
- A late write cannot either: it writes the state as it is then.

### What survives a kill between a change and its write
The change is lost and the file has the state before it, whole. For each file:

| File | What a kill loses |
| --- | --- |
| `android-ids.txt` | nothing that shows: the key was synced and the value is made again (another one only if the app was updated with another signing key before that) |
| `component-states.txt` | the last enabled states, unless set with `SYNCHRONOUS` |
| `installer-sources.txt` | nothing for "on" and "off", which sysd keeps and sends at each start; a choice taken back to the list |
| `app-locales.txt` | the last language set for an app |
| `jobs.bin` | the last persisted job scheduled; a job that ended runs again |
| `shortcuts.bin` | the last change of dynamic shortcuts |
| `notifications.bin` | the last channel change; a notification posted at that moment stays in Windows and the app cannot cancel it |
| `exits.bin` | the records of the last process ends |
| `receivers.txt` | nothing: packages are read again |
| `uri-grants.txt` | the last address an app took or released for good (Android writes it later, too) |
| `media-index.txt` | the last items added or changed in the media store (their files stay; their ids are not given again) |
| `system-settings.txt` | the last `Settings.System` value an app wrote |

`component-states.txt` is also read by sysd, which registers the schemes of
links by it (ADR 0199): `components-changed` is sent once the state is kept,
not when it changes, and sysd reads the highest number too
(`state_file.rs`).

A kill is the end of sysd's job object (sysd crashed or was ended by force)
or a crash in native code. The time is the writer's, milliseconds, also where
renames wait as above.

At first the state was kept only once the file was replaced. Where renames
wait, Andruna closed within 20 s of the first change lost what followed it:
`notification.rs` failed so on a developer PC.

## Consequences
- While some file cannot be written, resets stay pending and each start
  applies them again, also to a package that was installed again.
- New stores use `StateFile`; another file write in the services is a review
  finding.
- The control lines are read by `ControlLines`, which the host tests run with
  a writer that is held up (`SlowDiskTest`): the launch behind an
  `installer-source` line reaches its process.
- sysd tells of the end of a process (`host_exited`) before it writes what
  ends with it, and logs how long that took in sysd (`told_ms`).
- The index of manifest receivers still reads APKs under a lock that the
  control thread takes when a package changes.
- An older version of Andruna installed over this one does not know the kept
  states: it reads the file, which lacks the last change if the replacement
  never came.
- Tests: `StateWriterTest` (order, coalescing, failures, flush, locks, an end
  while the file cannot be replaced, what earlier runs left),
  `notification.rs` (the same with a real system server and a held file), the
  stores' own tests on files, `pending_resets.rs`, and `package_reset.rs`,
  which kills the system server and clears the data before the next one.
