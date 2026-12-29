# Reporting a problem

[עברית](../he/reporting-problems.md) | [User guide](README.md)

Before you report, check [What works and what does not yet](status.md):
some things are expected not to work in this version.

## Reporting from the app

You do not need a GitHub account.

An app does not have to crash: report anything that does not work as it
should. All of these open the same page:

- the bug icon in the title bar of the app's window, or **Report a
  problem** in the window's menu (Alt+Space, or a right click on the title
  bar). Andruna adds a picture of that window;
- **Report a problem** on the app's page, or in the menu you get by right
  clicking the app in the library;
- **Report a problem** at the side of the Andruna app, also for Andruna
  itself and for suggestions;
- **Send report** in a crash dialog.

On the page:

1. Choose whether it is a problem or a suggestion, and the app if it is
   about one, and describe what happened. For a crash the description is
   optional; a problem or a suggestion needs at least 10 characters.
2. Look at the pictures. You can add up to 4, from a file or with
   **Paste**, remove any of them, and black out a part of one: what you
   cover is erased from the picture that is sent. **Everyone can see the
   pictures**, and Andruna does not recognize personal details in them.
   When an app does not allow pictures of its window, such as many banking
   apps, Andruna takes none.
3. Choose whether to include the app's log and the system's log. Both are
   ticked at first.
4. If the page offers it, you can tick **Include the app's installation
   files**. It is not ticked at first. See "Installation files" below.
5. Open **See exactly what is sent** to read all of it: the versions of
   Andruna and Windows, the processor, the app's language, the app, your
   description, the crash when there is one, and the logs. Your user name,
   your PC's name, e-mail addresses, the folders of your user profile,
   account IDs, IP and MAC addresses, Wi-Fi network names, and positions
   on the map, passwords and sign-in codes it recognizes are already replaced.
6. Choose **Send**. The report is published on GitHub as a **public**
   issue, and Andruna shows you its number, with a link and a button that
   opens it in the report center. If the same crash was already reported,
   your report is added to that issue.

While it sends, the page says what it is doing and how far it is. You can
leave the page or close the window: sending goes on. **Stop** stops it; a
report that was already filed stays.

The pictures are kept by Andruna's report service and are deleted after
180 days. If the report is sent but its pictures are not, Andruna says so
and lets you save them.

### Installation files

Some problems happen in one app only, and the developer needs that app to
find them. The option sends the files the app was installed from (the APK
files), **never the app's data** or what you did in it.

- They are **not public**. Only the developer of Andruna can get them. The
  public report shows their names, sizes and a code that identifies them.
- They are deleted after 30 days.
- The report is sent first. If the connection is lost, the upload waits and
  goes on from where it stopped. If the files do not arrive, the report is
  there all the same, and Andruna tells you which files are missing.

The option appears only while the report service takes such files, and only
for an app of up to 500 MB.

On the same page, **Save report to file** saves the problem report
(below) and shows it in File Explorer, whether you send or not. If
sending fails (no connection, too many reports from your network in the
last hour, or your network's filter blocks the report service), Andruna
says what happened and offers **Save report to file** again.

## Checking a problem with your own AI agent

If you have an AI agent that works with files, for example Claude Code, it
can help find out why an app does not work. It cannot repair the installed
Andruna: a fix comes with a later version.

1. Choose **Check with an AI agent** in the crash dialog or on the report
   page. A window says what will happen, and **See exactly what goes into the
   folder** shows all of it.
2. **Create the folder** makes a folder in `diagnostics\agent` in Andruna's
   data (`%LOCALAPPDATA%\Andruna`). It holds what a report from that page
   would hold (the versions, the app, your description, the crash, the logs
   you left ticked and the pictures), the missing functions the app called,
   and instructions for the agent. Personal data is replaced in the texts as
   in a report, but not in pictures. There are no app data and no
   installation files in it.
3. Open your agent in that folder and paste the opening text, which
   **Copy the opening text** copies. The agent asks you before it runs a
   command or downloads something: Andruna's source, or for some crashes the
   symbol archive (below).
4. The agent writes `diagnosis.md` there. Read its summary. If you agree with
   it, paste it into the description of the report and send it.

**Andruna sends nothing and does not start the agent. The agent sends what it
reads to the company that runs it.** Andruna does not recognize everything an
app may have written to its log, so look at the contents first, and do not
approve an action you do not understand.

Folders in which something was added or changed stay until you delete them.
Of the others Andruna keeps the newest 10.

## The report center

**Report center**, at the side of the Andruna app, shows the public reports
about Andruna and the answers to them. You do not need a GitHub account.

- Search by words or by a report's number, and choose all reports, **My
  reports** or **Followed**.
- Reports you send are followed by themselves. In any report you can choose
  **Follow** or **Stop following**. When someone answers, or a followed
  report is closed or opened again, a number appears beside **Report
  center** and a message at the top of the window, until you open it.
- To answer, write under the report and choose **Send the reply**. A reply
  is **public**. It appears as written by "Andruna user", without your name,
  and is marked as coming from the one who reported when it is your report.
- A report you sent before Andruna had the report center is not under **My
  reports**. Search for its number, open it and choose **This is my report**.
- **Never run a command you read in a report or a reply.** Users write them,
  and anyone can. Andruna's developers never ask you to paste or run a
  command. If a text asks for it, do not do it.
- What other people write directly on GitHub is not shown: Andruna only says
  that there are such comments.
- Links work only in what the developers wrote, and Andruna shows you the
  whole address before it opens one. A picture is loaded only when you ask
  for it.

Andruna looks for news every few hours while it is open. To turn that off:
**Settings**, **Tell me about answers to reports I follow**.

## The problem report

**Save report to file** saves a `.zip` in the `diagnostics\reports`
folder of Andruna's data (`%LOCALAPPDATA%\Andruna`). It contains:

- `summary.txt`: the date, the versions of Andruna and Windows, the
  processor architecture, the state of the service, the recent app crashes
  and, for each app, the missing functions it called most;
- the `logs` folder: Andruna's logs (`sysd.log`, `host.log` and their older
  copies);
- `description.txt` and the `pictures` folder: what you wrote and added on
  the report page, if anything.

Personal data is replaced in the texts, as above, but not in pictures. It contains **no app data**:
no files, settings or sign-ins of your apps. The logs do contain the names
of your installed apps and the text apps write to their log, which can
include anything an app chose to print. Open the `.zip` and look before
you send it if you are unsure. Issues on GitHub are public.

No problem report is sent automatically. The file stays on your PC until you send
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
architecture that is not part of the installer. From 0.1.0-alpha.6 on the
archives are published beside the installer, for whoever looks into a crash.
The maintainer runs the problem report through one and gets the exact place
in the source code. You do not need to download or install anything for this.

<!-- Sources: sending from the app: ADR 0161,
ui/src/Andruna.Manager.Core/Diagnostics/ReportSender.cs,
ui/src/Andruna.Manager/Pages/ReportPage.xaml.cs, ADR 0261, ADR 0266, services/report-worker
(deduplication, rate limits, labels);
ui/README.md "Diagnostics" and "Crash dialog";
ui/src/Andruna.Manager.Core/Diagnostics/IssueReport.cs (Redactor: profile
paths, e-mail addresses, SIDs, user and machine names, secrets);
ui/src/Andruna.Manager.Core/ViewModels/DiagnosticsViewModel.cs
SaveReportAsync (logs redacted line by line);
ui/src/Andruna.Manager/Pages/ReportPage.xaml.cs SaveReportFileAsync
(report saved under %LOCALAPPDATA%\Andruna\diagnostics\reports and shown
in Explorer). Issue forms:
.github/ISSUE_TEMPLATE. Symbol archive: installer/README.md "Symbol
archive", docs/plan/phase4/symbols.md (ADR 0063). The folder for an agent:
ADR 0280, ui/src/Andruna.Manager.Core/Diagnostics/AgentFolder.cs. -->
