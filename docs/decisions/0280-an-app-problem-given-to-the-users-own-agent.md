# 0280 - An app problem given to the user's own agent

**Status:** accepted, 2026-12-24. Stage 1 is built.

## Context
A user whose app fails can report it ([ADR 0261](0261-one-report-flow-with-screenshots.md))
and wait. Some have a coding agent of their own that could find the cause.
Today it has nothing to start from:

- The crash details ([ADR 0190](0190-what-is-a-crash-and-what-a-report-says.md))
  are only in the crash window and the report page, in memory.
- The files in `logs` are not redacted. Only what the report page sends or
  saves is.
- An installation has no developer diagnostics. `xtask` is not shipped, so
  nothing speaks to the driver's pipe, which is off as well
  ([ADR 0164](0164-background-driver.md)). `ANDRUNA_STRACE` and
  `ANDRUNA_TRACE` cannot reach an installed app: sysd reads
  `ANDRUNA_APP_ENV` only with `--root`. Symbol archives
  ([ADR 0063](0063-symbol-archive-and-crash-frame-format.md)) were kept and
  not published.

What an agent can do for a user is therefore a diagnosis from evidence and
source. It cannot repair the installed Andruna.

## Decision (stage 1, for 0.1.0-alpha.6)
- **A second button beside "Send report"** in the crash window, and one on
  the report page. Both lead to one dialog of the report page, which says
  what happens, shows the text that goes into the folder, and creates it.
- **The folder** is `diagnostics\agent\<package> <time>` in Andruna's data.
  Not Documents, which is often synchronized to a cloud. It holds the
  payload the report page would send, as files (facts, description, crash,
  log), the missing functions, the pictures left on the page, and the
  guidance. The description, the ticks and the redaction are the page's:
  one path decides what leaves Andruna's own files. The files are made in
  memory, the dialog shows all of them, and the same ones are written.
  Reporter hash and request id stay out. The missing functions, which a
  report does not have, go through the same redaction.
- **Any agent.** The guidance is plain Markdown: `AGENTS.md`, a `CLAUDE.md`
  that only refers to it, and `diagnose.md`. They ship with the manager from
  `docs/agents/`, so they fit the installed version. Andruna starts no
  agent; it copies an opening text and opens the folder when asked.
- **Andruna sends nothing.** The dialog says that the agent sends what it
  reads to its provider, and that redaction knows forms of personal data
  and not everything an app may print.
- **The symbol archives are published**, x64 and arm64, beside the installer
  of each release, from 0.1.0-alpha.6 on, under the names
  `installer/build.ps1` gives them
  (`Andruna-<version>-symbols-<arch>.zip`). `diagnose.md` says how a frame
  becomes a file and line with them. The agent asks before the download.
- **Whole or not there.** The folder is written under another name and gets
  its own when it is complete.
- **App text is data.** What an app wrote is only in the evidence files,
  without control, format and other characters a person does not see. The guidance and the opening text hold
  nothing from the app, not even its label; the package name, which is
  validated, is in `facts.md`.
- **The result is a diagnosis** that the user reads and sends as a report or
  a reply, within their 2,000 characters. The manager does not mention pull
  requests.
- **Fixes have a gate in the repository**: `docs/agents/contribute.md` and a
  pull request template ask for a report, a reproduction, a test that failed
  first and a person who answers for it, and stop while `CLA.md` says that
  outside contributions are not accepted. A pull request without them is
  closed by hand. There is no limit of open pull requests for one person.

## Later stages
1. The manager attaches `diagnosis.md` to a report as a part of its own, with
   a label. This changes the report worker.
2. A longer log, and a command that makes the folder without the page.
3. A diagnostic run the user starts for one app (system call trace, more log
   lines).
4. Driving the app through the driver's pipe, with consent for one app and a
   limited time. Needs a security decision: every program of the user could
   then see and control that app.

## Consequences
- Prompt injection is made harder, not impossible: an agent may still follow
  a text in a log. What limits the damage is the agent's own permission
  prompts and the user, who sends everything themselves.
- Diagnoses are strangers' text, also for agents that work for the project.
- More reports and pull requests may come that sound right and are wrong.
- The log is what a report carries (50,000 characters), so a cause long
  before the end can be missing.
- A folder in which anything was added or changed, such as `diagnosis.md`,
  stays until the user deletes it or removes Andruna's data. Of those that
  are still as Andruna wrote them the newest 10 stay; older ones go when a
  new one is made.
- Each release has about 350 MB more to upload. The archives hold function
  names and source paths of a public source, and paths of the build machine.
- The privacy page and the page about reporting describe the button.

## Rejected
- **Starting an agent, or a service of ours that runs one**: running a found
  program with a prompt is a new way in, and a service costs money and
  receives the logs.
- **Pointing the agent at the live `logs` folder**: not redacted, and beside
  the apps' data.
- **Shipping `xtask` or turning the driver on**: for an alpha, too much
  access for too little.
- **Opening pull requests from the manager**: it would invite unreviewed
  changes to one maintainer.
- **A format for one agent only**: `docs/agents/` can be wrapped later.
