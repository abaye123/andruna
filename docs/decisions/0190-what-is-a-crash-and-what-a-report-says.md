# 0190 - What is a crash, and what a report about one says

**Status:** Proposed, 2026-12-10.

## Context
sysd called every end of an app process that was not status 0, and that it
had not asked for, a crash: it logged `app_crashed`, told the manager and
opened the crash dialog. An app that ends itself with
`Process.killProcess(Process.myPid())` or `System.exit(3)`, an ordinary
exit on Android, was shown to its user as a crash. The exit record for
Android (ADR 0187) already told the two apart, by a second reading of the
same facts.

The opposite was wrong too. sysd looked for an uncaught exception in the
last 64 lines of standard error. An app whose own handler logs more than
that before it ends the process lost its exception, and was reported as
"ended by signal 9", with nothing to diagnose.

## Decision
- **One reading.** `exits::End::of` says what an end was: stopped by sysd,
  killed from outside, the app's own exit (a status or a signal), or a
  crash. The exit record, the log, the manager's event and the dialog all
  use it.
- **A crash is** an uncaught Java exception, whatever then ended the
  process within 15 s of it; a signal whose default action is "core"
  (faults, aborts); a Windows exception or a failure of the host. The first
  exception counts, since later ones are usually its effects.
- **The report is kept apart from the log.** sysd recognizes the uncaught
  exception and the linker's fault report as their lines arrive, keeps them
  in full (up to 1,000 lines), and writes them to its log even past the
  app's line limit.
- **An app's own exit is not a crash,** whatever the status or signal. It
  is logged as `app_exited`. Nothing is shown, as on Android, with one
  exception:
- **An app that closes at once is explained.** When an app with a window
  ends itself before its first frame, or less than 3 s after it, its user
  saw a window flash by. The manager's crash window then says that the app
  closed right after it opened and reported no error, and offers the same
  buttons, the report included. It does not say that the app crashed. The
  dialog message carries this as a trailing flag, written only when set, so
  older payloads are unchanged.
- **An app that did not open is explained** (2026-12-11). The task window
  opens with the splash before the app runs. When the system server then
  refuses the launch, ends, or does not see the process attach within 60 s
  (Android gives 10 s; time the PC sleeps does not count), sysd closes the
  window, ends the process, which has nothing to do, and the same window
  of the manager says that the app did not open, with the same buttons. The
  internal reason goes only into the report. The same is said when a start
  asked for by another app fails after the window opened; a start by the
  user is answered by who asked for it (`andruna-launch`). A process
  without a window ends without a word. The message carries one more
  trailing flag, written only when set.
- **A report can be diagnosed.** The dialog message carries, apart from
  the reason it shows, details for a report: the app's version, ABI, target
  SDK and splits; the whole exception with every cause (outer frames beyond
  40 left out); the abort lines; the loader's report with the native stack
  (module, offset, symbol, build id), the memory state, and after an fdsan
  error the last operations on that descriptor; allocations of the host
  that failed, with their size. The manager redacts them like everything
  else, shows them in the review, and puts them ahead of the log lines with
  room of their own (24,000 of the 50,000 characters), so the log cannot
  push them out. Without the log, what fits follows the crash text. The
  worker and its limits are unchanged.
- **The loader unwinds.** Guest frames by their `.eh_frame`, host frames by
  Windows' tables, the rest by frame pointers. Memory is read through the
  kernel, so that a damaged stack ends the walk and not the report.
- **`abort()` in host code** ends the process by signal 6 after a report,
  not with the fast fail status 0xC0000409.

## Consequences
- An app that ends itself after a while of use, because something it needs
  is missing, is no longer brought to the user's attention. The log has its
  `app_exited` line, and the user can still report a problem by hand.
- An app that closes itself within 3 s of its first frame on purpose (a
  launcher that only hands over to another app and then exits its process)
  gets the window although all is well. Most such apps finish their
  activity and keep their process, and are not affected.
- Reports hold no new kind of personal data: no file contents and no
  memory. Exception messages and paths, which the log had already, can
  contain some and pass the same redaction.
- Opening and closing a descriptor takes one more lock; for descriptors 0
  to 2 also a stack walk.
