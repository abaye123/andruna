# Reporting a problem

[עברית](../he/reporting-problems.md) | [User guide](README.md)

Before you report, check [What works and what does not yet](status.md):
some things are expected not to work in this version.

## Reporting from the app

You do not need a GitHub account.

1. On the **Diagnostics** page choose **Report a problem** (or **Suggest
   a feature**). In a crash dialog, **Send report** starts the same report
   about the app that stopped.
2. Choose whether it is a problem or a suggestion, and the app if it is
   about one, and describe what happened. For a crash the description is
   optional; a problem or a suggestion needs at least 10 characters.
3. Andruna shows exactly what will be sent, field by field: the versions
   of Andruna and Windows, the processor, the app's language, the app,
   your description, the crash when there is one, and the end of
   Andruna's logs. Your user name, your PC's name, e-mail addresses, the
   folders of your user profile, account IDs, IP and MAC addresses,
   Wi-Fi network names, and passwords and sign-in codes it recognizes are
   already replaced. You can untick **Include the log**.
4. Choose **Send**. The report is published on GitHub as a **public**
   issue, and Andruna shows you its number with a link. If the same crash
   was already reported, your report is added to that issue.

On the same screen, **Save report to file** saves the problem report
(below) and shows it in File Explorer, whether you send or not. If
sending fails (no connection, too many reports from your network in the
last hour, or your network's filter blocks the report service), Andruna
says what happened and offers **Save report to file** again.

## The problem report

**Save report to file** saves a `.zip` in the `diagnostics\reports`
folder of Andruna's data (`%LOCALAPPDATA%\Andruna`). It contains:

- `summary.txt`: the date, the versions of Andruna and Windows, the
  processor architecture, the state of the service, the recent app crashes
  and, for each app, the missing functions it called most;
- the `logs` folder: Andruna's logs (`sysd.log`, `host.log` and their older
  copies).

Personal data is replaced in both, as above. It contains **no app data**:
no files, settings or sign-ins of your apps. The logs do contain the names
of your installed apps and the text apps write to their log, which can
include anything an app chose to print. Open the `.zip` and look before
you send it if you are unsure. Issues on GitHub are public.

Nothing is sent automatically. The file stays on your PC until you send
it yourself, and a report from the app is sent only when you choose
**Send**.

## Without the Andruna app

Open an issue at <https://github.com/abaye123/andruna/issues/new/choose>
and include what you did, what you expected and what happened, the app's
name and where the APK came from (a link if it is public), and the
problem report if you have one. You can write in English or Hebrew.

## What the maintainer does with it

When an app or Andruna crashes, the log records, for each step of the
crash, which file it was in and where. Release builds ship without their
debugging information to keep the download small. For every release that
information is kept separately, in a **symbol archive** per processor
architecture that is not part of the installer. The maintainer runs the
problem report through it and gets the exact place in the source code. You
do not need to download or install anything for this.

<!-- Sources: sending from the app: ADR 0161,
ui/src/Andruna.Manager.Core/Diagnostics/ReportSender.cs,
ui/src/Andruna.Manager/Pages/DiagnosticsPage.Send.cs, services/report-worker
(deduplication, rate limits, labels);
ui/README.md "Diagnostics" and "Crash dialog";
ui/src/Andruna.Manager.Core/Diagnostics/IssueReport.cs (Redactor: profile
paths, e-mail addresses, SIDs, user and machine names, secrets);
ui/src/Andruna.Manager.Core/ViewModels/DiagnosticsViewModel.cs
SaveReportAsync (logs redacted line by line);
ui/src/Andruna.Manager/Pages/DiagnosticsPage.xaml.cs SaveReportFileAsync
(report saved under %LOCALAPPDATA%\Andruna\diagnostics\reports and shown
in Explorer). Issue forms:
.github/ISSUE_TEMPLATE. Symbol archive: installer/README.md "Symbol
archive", docs/plan/phase4/symbols.md (ADR 0063). -->
