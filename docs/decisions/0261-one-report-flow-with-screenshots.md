# 0261 - One report flow, with screenshots

**Status:** accepted 2026-12-23 by the maintainer for the decisions listed
first; the design below them is proposed. Built so far: the report worker's
part. Not built yet: the manager's page, the entry points and the capture.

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

## Design: the manager and the app's window (not built)
- One page: what it is about, what happened, pictures, logs, "see exactly
  what is sent", Send. Pictures come from the window, a file or the
  clipboard, can be removed or partly blacked out, and are re-encoded.
- The app's own lines get most of the 50,000 characters.
- **sysd owns the way in.** By default the app's process owns its window
  (`window_owner=app`, ADR 0172) and draws its title bar, so a message from
  it is no proof of a click. The icon is therefore a window of sysd over the
  title bar, as the location indicator is, and sysd takes the package from
  its own records.
- **The window menu needs care.** In an app-owned window its command
  arrives in the app's process, which could send it unasked. sysd can
  require that the window has the foreground and limit how often it counts,
  but that lowers the risk and does not remove it. Whatever comes this way
  only opens the page: it never sends.
- **sysd takes the picture**, of that window's client area only, before the
  manager comes forward; the app is never asked for pixels.
- **Protected windows are not captured.** The runtime does not carry
  Android's `FLAG_SECURE` to the Windows window today: no code in `crates/`
  reads it. Capture from a window must wait until it does, for example as
  the window's display affinity, else a protected screen would be offered
  for a public issue.

## Consequences
- A public picture cannot be redacted automatically; the user has to look.
- Images in issues older than 180 days are broken links.
- KV allows 1,000 writes a day on the free plan, shared by the account;
  when they run out reports are filed without pictures.
- Two uploads of one ticket at the same moment may race on KV's limit of
  one write a second to a key, and the one that fails removes the
  pictures. The manager must send one upload at a time.
