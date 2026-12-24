# 0161 - Problem reports sent from the app

**Status:** accepted by the maintainer, 2026-12-03; "no update checks" is
amended by [ADR 0193](0193-automatic-updates.md) (Proposed); since
[ADR 0266](0266-report-center-and-installation-files.md) (proposed) the
manager also asks the worker without a report being sent, the body may be
384 KiB, and the limits are counted exactly by a Durable Object

## Context
Until now a problem report left the PC only through the user: the manager
saved a `.zip`, opened a prefilled GitHub issue in the browser, and the user
attached the file and submitted. That needs a GitHub account, which most
users do not have, and several manual steps. The project also promised
that Andruna makes no network connections of its own (one exception: the
OpenStreetMap tiles of the manual location map, ADR 0136).

## Decision
- **One more exception, started by the user.** The manager may send a
  report when the user chooses **Send report**, after a review screen that
  shows exactly what will be sent. Nothing else changes: no telemetry, no
  automatic crash upload, no update checks, no background traffic, no
  retries.
- **The flow.** A description (optional for a crash, at least 10
  characters for a problem or a suggestion, at most 2,000), then the review:
  every metadata field, the crash and the log after redaction in a
  read-only box, an "Include the log" check box (ticked by default), and a
  warning that the report becomes a public GitHub issue that anyone can
  read and that the log lists installed apps and what they printed. Then
  one HTTPS POST. "Save report and open GitHub" stays as the manual way and
  is offered whenever sending fails.
- **Redaction.** Everything sent goes through the redactor of the manual
  report (profile paths, e-mail addresses, account SIDs, user and machine
  names), extended for both ways with IPv4 and IPv6 addresses (not
  loopback), MAC addresses and Wi-Fi names written as `ssid=`; since
  2026-12-22 also with passwords, tokens, cookies and keys, by their form
  or by the name written before them. The log is
  the end of `sysd.log` and `host.log`, at most 50,000 characters, newest
  end kept.
- **The server.** A Cloudflare Worker in `services/report-worker/` (plain
  JavaScript, no dependencies) files the issue in `abaye123/andruna` with a
  fine-grained token that can only read and write that repository's
  issues. It validates fixed enums, the package name, versions and lengths,
  caps the body at 256 KiB, strips control characters, makes user text
  inert (mentions, issue references, links and HTML broken), keeps logs
  inside their code block, rate limits per IP, app and reason through the
  Cache API (best effort), and adds a report of an already open crash (a
  hidden marker built from the exception type and top frames, or the exit
  code) as a comment instead of a new issue. Labels: `bug` or
  `enhancement`, and `from-app`.
- **The shared key is not authentication.** The app sends `X-Report-Key`;
  the key ships in every copy of the app and anyone can read it. It only
  keeps casual scanners out. The limits above are the protection.
- **Configuration.** The worker's address and key are constants in
  `ui/src/Andruna.Manager.Core/Diagnostics/ReportSender.cs`. While the
  address is empty the Send report buttons are hidden and the manager
  never connects. Debug builds (and Release builds made with
  `AndrunaDevOverrides`) read `ANDRUNA_REPORT_ENDPOINT` and
  `ANDRUNA_REPORT_KEY` instead.
- **Failures are explained.** A network error, a timeout (30 s), the rate
  limit (429), a refused key (401, 403), a refused report (4xx) and a
  server failure (5xx) each have a message. An answer that is not the
  worker's JSON, such as a filter's HTML block page, and a TLS handshake a
  filter broke, are explained as "the connection was blocked by your
  network's filter".

## Consequences
- Users can report without a GitHub account; the reports are public, and
  the review screen says so before anything is sent.
- The privacy pages, the README, the site and the release notes of the
  next version describe the new exception.
- The maintainer runs and pays for nothing beyond Cloudflare's free tier,
  but owns a token that must be renewed when it expires, and must rotate
  the key and ship a new app version if the key is abused.
- The worker's rate limits are per data center and may let a burst through;
  if spam appears, the worker can move to a Durable Object or KV counter.
- Reports from the app carry less than the manual `.zip` (no missing
  function counts, a shorter log); the manual way remains for those.

## Amendment, 2026-12-05
One decided exception to "no telemetry, no background traffic, no
retries": when the user changes the per-app "Set as installed from Google
Play" setting, by hand or by trying it from the suggestion dialog, the
manager sends a short report to the worker's `POST /installer` endpoint
without a review screen and without an opt-out, as disclosed in the install
terms. A report that cannot be sent is queued and retried at the next
start, at most 3 attempts. Nothing else is sent automatically; problem
reports keep the flow above. See
[ADR 0174](0174-installer-of-record-set-by-the-user.md).

## Amendment, 2026-12-06

By the maintainer's decision, sending through the worker is the only way
to report from the manager. The Diagnostics page has one reporting flow,
"Report a problem" (with "Suggest a feature" beside it); the crash
dialog's "Send report" opens the same flow. The browser path ("Save report
and open GitHub", "Open GitHub", the prefilled new-issue link) is removed.
"Save report to file" stays as a secondary choice inside the flow: always
offered on the review screen, and again when sending fails. It saves the
redacted `.zip` under `diagnostics\reports` and shows it in File Explorer;
the full `.zip` (missing function counts, all logs) remains available
that way.

## Amendment, 2026-12-23

[ADR 0261](0261-one-report-flow-with-screenshots.md) makes one flow of the
ways to report, adds public screenshots and splits the log into the app's
and the system's. It also says what of this is built.
