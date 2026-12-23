# 0261 - One report flow, with screenshots

**Status:** accepted 2026-12-23 by the maintainer for the decisions listed
first; the design below them is proposed. One point needs his word: a
request from an app-owned window ("The way in" below).

## Context
[ADR 0161](0161-reports-sent-from-the-app.md) gave the manager a way to
send reports, but it starts on the Diagnostics page or after a crash. Users
do not see that an app that merely misbehaves can be reported, they cannot
send a picture of what is wrong, and the log is the mixed end of `sysd.log`
and `host.log`, where the reported app may hardly appear.

## Decided by the maintainer
- **Pictures are public**, inside the GitHub issue, and the user is warned
  plainly before sending.
- **One flow, many ways in**, with the app already chosen where there is
  one: an icon in the app window's title bar, "Report a problem" in the
  window menu, the app's page and the app list's context menu, an item of
  its own in the manager's side navigation, and the crash window.
  Diagnostics only links to it.
- **Attached by default**, each with its own check box: the app's log and
  the system's log.
- It ships in the next preview.

## Design: transport of pictures (built)
- **The report first, then its pictures.** The report's JSON says how many
  pictures follow. The worker files the issue and answers with an upload
  ticket (128 random bits, 10 minutes). The app then sends the pictures in
  one multipart request, and the worker adds them to that issue or comment.
  A failed picture never loses a report. An older worker ignores the
  field and gives no ticket, so the manager can say that the pictures were
  not sent; an older manager sends no field and gets the old answer.
  Pictures inside the JSON were rejected: an older worker would refuse the
  whole report as too large, and decoding Base64 costs processor time that
  the free plan limits to 10 ms a request.
- **Workers KV holds them** (`REPORT_PICTURES`), and the worker serves them
  at an unguessable address that the issue embeds. The GitHub token still
  may only write issues.
- **Nothing is stored without an issue.** The names are fixed with the
  ticket, so repeating an upload cannot add more, and what was stored is
  removed when the issue cannot be changed.
- **Only pictures.** At most 4, 1 MiB and 4,096 pixels a side each; one
  whole PNG or JPEG without text, EXIF, XMP, ICC, animation or trailing
  data, checked by its structure and not by its declared type.
- **They expire** after 180 days, since the free plan holds 1 GB. The
  maintainer deletes one earlier with `wrangler kv key delete`; there is no
  delete endpoint, so no further secret.

## Design: the manager
- One page: what it is about, what happened, pictures, logs, "See exactly
  what is sent", Send. Pictures come from the window, a file or the
  clipboard, can be removed or partly blacked out (in the pixels), and are
  decoded and encoded again, which drops their metadata.
- The log stays within 50,000 characters. With an app chosen, its own lines
  get 32,000 of them, the rest of `sysd.log` 8,000 and of `host.log` 2,000,
  the launcher and the installer 4,000 each.
- The page keeps a draft while the user looks elsewhere in the manager, and
  asks before another report replaces it.
- Pictures that did not get through can be saved, and "Save report to file"
  includes the description and the pictures.

## Design: the way in from an app's window
- The button and the menu item are the compositor's, in both kinds of
  window owner (ADR 0172). Starting windows have none.
- **An app-owned window's request is no proof of a click**: its title bar
  and menu run in the app's process. `FromApp::ReportProblem` therefore
  carries nothing. sysd takes the package from its own records and the
  picture itself, and accepts the request only while that window is in
  front, within 3 seconds of the user's last input, and once in 2 seconds.
- What remains: an app the user is using at that moment can open the page
  for itself. It cannot send, choose another app, or supply a picture or
  text. A window of sysd over the icon, as the location indicator has,
  would close this for the icon but not for the menu, so it was left out.
- `ChromeText` got the button's names, which changes the bytes of `Spec`:
  the window protocol is version 2.

## Design: the picture of the window
- **sysd takes it**, of that window alone, before the manager comes
  forward, within 2 seconds, and never one the app supplies (a window
  minimized meanwhile gives none). It is a file with a random name in
  `diagnostics\report-capture`; the manager deletes it when it reads it,
  sysd when no manager started, after 5 minutes, or at its next start.
- **Protected windows are not captured.** The system server tells sysd per
  package whether one of its windows has `FLAG_SECURE`
  (`@andruna secure`). sysd takes a picture only after an explicit "no",
  and asks again after taking it. An unknown state counts as protected.

## Consequences
- A public picture cannot be redacted automatically; the user has to look.
- Images in issues older than 180 days are broken links.
- KV allows 1,000 writes a day on the free plan, shared by the account;
  when they run out reports are filed without pictures.
- Two uploads of one ticket at the same moment may race on KV's limit of
  one write a second to a key, and the one that fails removes the
  pictures. The manager must send one upload at a time.
