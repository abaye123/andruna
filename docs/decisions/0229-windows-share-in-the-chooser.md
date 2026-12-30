# 0229 - Windows' share sheet in the chooser

**Status:** accepted, 2026-12-18, by the maintainer.

## Context
An app shares with `ACTION_SEND` or `ACTION_SEND_MULTIPLE`, usually through
`Intent.createChooser`. The chooser (ADR 0187, stage 4) offers the Android
apps installed in Andruna. Few users have an Android mail or chat app
there, so most shares find no target or only the sharing app itself, while
the PC's own apps stand in Windows' share sheet. Product item D-15 asks for
it.

## Decision
- **A target, not a replacement.** Windows' share sheet is a system
  activity, `org.andruna.windowshandlers/.WindowsShare`, beside Windows'
  URI handler (ADR 0160). The chooser offers it last, as "Share with
  Windows..." (a string of sysd, in the manager's language). When nothing
  else takes the share, it opens without a question, as a single target
  does. A plain `startActivity` of a share that exactly one app takes still
  goes to that app. `queryIntentActivities` lists the activity, so an app
  with a share sheet of its own can offer it. An app may exclude it with
  `EXTRA_EXCLUDE_COMPONENTS`.
- **What is shared.** `EXTRA_TEXT`, `EXTRA_SUBJECT` (else `EXTRA_TITLE`) as
  the title, and the `content:` addresses of `EXTRA_STREAM`, at most 100.
  Windows needs a title: without one it is the text's first line, the first
  file's name or the app's label. A share with another kind of address
  (`file:`) is not offered to Windows at all, so no part of it is dropped
  in silence.
- **Access as on Android.** The files leave Andruna, so the app must be
  able to give them away: it can read the address itself (its own provider,
  a permission or a grant), and the provider allows grants or is open to
  everyone. Otherwise `startActivity` throws `SecurityException`, or after
  a chooser the share ends and is logged. The check runs again after the
  user's choice.
- **Copies, not handles.** The system server reads each address with the
  app's access, as for an install intent (ADR 0211; the code is shared,
  `ContentReads`), and writes it to a file that sysd creates under
  `system\share\<package>\<share>` with the provider's display name and an
  extension from its type. The broker calls are `SHARE_WRITE`, `SHARE` and
  `SHARE_ABANDON`. sysd never opens a path that the app names.
- **The sheet.** sysd shows it with `DataTransferManager` through
  `IDataTransferManagerInterop`. Windows refuses a window of another
  process (`E_ACCESSDENIED`), and the app's window is the app's own (ADR
  0172), so sysd opens it for an invisible window of its own placed over
  the app's. The sharing activity is paused meanwhile.
- **Honest results.** `EXTRA_CHOSEN_COMPONENT` and the chooser result are
  sent only when the user chose a target in the sheet. Closing it sends
  nothing. The activity result is `RESULT_CANCELED` in both cases, as for
  an app the chooser starts in a task of its own. The target's name is not
  told to the app.
- **Clean-up.** The files of a share that was closed or failed are deleted
  at once. After a choice they stay, because a target may read them late
  (a mail being written): 24 hours, checked at the next share, or until
  sysd starts again.
- **Bounded copies** (2026-12-25). The files of one share have at most 2 GB
  and those of all shares 4 GB, and 1 GB stays free on the drive. How large
  a file is is known when it is written, so the oldest shares go once a new
  one is there and all together are more, or before it when the drive has no
  room at all. The newest stays. Files that a target has open are not
  deleted: they count against new shares, and go at the first share after
  they are closed. So while shares are written, or their files are in use,
  there can be up to twice the 4 GB. A share that has more than it may is
  not shared in part: it is abandoned, and a text over the app's window says
  why. The app hears of no choice. A provider that gives nothing of a file
  for 60 s ends the share.

## Consequences
- Shares reach Windows' mail, chat and nearby sharing without an Android
  app for them.
- A chooser with one Android app now asks, as Windows is offered too.
- New features of the `windows` crate (`ApplicationModel_DataTransfer`,
  `Storage`) and a direct use of `windows-collections`, which was in the
  tree already.
- Android apps as targets of Windows' share sheet, the other half of D-15,
  are not part of this.
- Shortcuts are in docs/plan/quality-debt.md ("Windows' share sheet").
- Tests: sysd's unit tests (files, names, clean-up, the `DataPackage` read
  back through Windows), the host test `ShareRulesTest`, the broker golden
  file, and the guest tests `sharing_with_windows_*` in
  crates/andruna-sysd/tests/tasks.rs, which put a stand-in in place of the
  sheet.
