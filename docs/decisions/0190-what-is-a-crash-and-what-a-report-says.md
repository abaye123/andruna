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

## Consequences
- An app that ends itself after a while of use, because something it needs
  is missing, is no longer brought to the user's attention. The log has its
  `app_exited` line, and the user can still report a problem by hand.
- An app that closes itself within 3 s of its first frame on purpose (a
  launcher that only hands over to another app and then exits its process)
  gets the window although all is well. Most such apps finish their
  activity and keep their process, and are not affected.
