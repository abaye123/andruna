# 0160 - URI handoff between Android apps and Windows' handlers

**Status:** proposed, 2026-12-03 (direction A implemented; direction B
carried out by [ADR 0199](0199-links-from-windows-open-the-app.md), which
has what changed)

## Context
On a phone, a browser takes `ACTION_VIEW` of `http` and `https`, a mail
app takes `mailto:`, the dialer `tel:`, and so on. Andruna has no such
apps, so every app that opens a web link ("rate us", privacy policy,
links in mail, OAuth sign-in) got `ActivityNotFoundException`, and many
crashed (issue #1: Mailtice tapping a link). Apps that check first
(`resolveActivity`, `queryIntentActivities`) showed "no browser
installed". The PC has handlers for these schemes: Windows' default
browser, mail app and the apps the user installed (WhatsApp, Telegram,
Zoom) register them.

The other direction is in the spec (D-17): an Android app's intent
filters registered with Windows, so that an OAuth redirect
(`com.example.app:/oauth2redirect`) or a `whatsapp:` link reaches the
Android app, only after the user agrees.

## Decision

### A. Android to Windows

An implicit intent that no installed Android app handles goes to
Windows' registered handler for its URI's scheme.

- **Intents.** `ACTION_VIEW` of a URI of any scheme; `ACTION_DIAL` of
  `tel:`; `ACTION_SENDTO` of `mailto:` or `sms:` (`smsto:`, `mms:`),
  with the subject and text extras added to the URI (RFC 6068, RFC
  5724); `ACTION_SEND` of text to `EXTRA_EMAIL` addresses, without
  attachments, as a `mailto:` URI. Categories may only be `DEFAULT` and
  `BROWSABLE`. `ACTION_CALL` is never handed off: it would place a call
  without the user. A share without addresses or with attachments is
  not handed off (a URI cannot carry files).
- **`market:`** links open the store's web page
  (`https://play.google.com/store/apps/details?id=...`): the page is what
  the link shows, and no store app is pretended (no
  `com.android.vending` package).
- **Android first.** The caller's own activities win. For schemes other
  than `http` and `https`, an exported activity of another installed app
  wins and is started (its process started by sysd, as for pending
  intents). Where several handle it, the user chooses among them and
  Windows' handler (ADR 0187, stage 4). Other apps' web filters would need Android's domain
  verification, which Andruna does not do yet; as Android 12 and later
  treat unverified links, those go to the browser.
- **Honest resolution.** The system server models the handler as a
  system activity, `org.andruna.windowshandlers/.WindowsHandler`
  (uid 1000, signed like the platform, its label the Windows handler's
  name, `Google Chrome` or `Outlook`). `resolveActivity` and
  `queryIntentActivities` report it exactly when sysd says Windows has a
  usable handler (`Call::UriHandoff` without `open`, cached 5 s);
  otherwise nothing, and `startActivity` throws
  `ActivityNotFoundException`, as on a phone without an app for it.
  Binding `CustomTabsService` in that package fails (no such service),
  as on a phone whose browser does not support Custom Tabs; the Custom
  Tabs library then starts a plain `ACTION_VIEW` with its extras, which
  is handed off like any other.
- **sysd decides what Windows opens** (`crates/andruna-sysd/src/uri.rs`):
  a scheme of two or more characters (a one-letter one is a drive), at
  most 8 KiB; not denied: `file`, `javascript`, `vbscript`, `data`,
  `shell`, `search`, `ftp`, `smb` and other local or remote file and
  script schemes, every `ms-*`, `search-*`, `windows*` and `microsoft*`
  scheme (`ms-msdt`, `ms-officecmd`, `ms-appinstaller`, `search-ms`),
  and Android's own (`content`, `intent`, `package`); a handler that
  Windows really chose (`AssocQueryStringW` with `ASSOCF_IS_PROTOCOL`:
  not `Undecided`, the "pick an app" dialog) and that is not a script
  host (`cmd`, `powershell`, `wscript`, `mshta`, `rundll32`...). The URI
  is percent-encoded outside RFC 3986's characters, so quotes and spaces
  cannot end the argument of the handler's command line. sysd starts it
  with `ShellExecuteExW` outside the AppContainers, on a thread of its
  own (the app does not wait for the browser).
- **Abuse.** Only from an app in the foreground (an activity resumed or
  visible); a background start is dropped without an exception, as
  Android blocks background activity starts. At most 5 opens per package
  in 10 s (the rest are dropped). sysd logs the package, scheme, host and
  handler, never the whole URI. A result the caller asked for is
  `RESULT_CANCELED` at once, as Android answers a start into a new task.

### B. Windows to Android (spec D-17)

- An installed app can become Windows' handler for the custom schemes
  of its `BROWSABLE` `ACTION_VIEW` filters (`com.example.app:`,
  `whatsapp:`; later verified `https` app links): sysd writes
  `HKCU\Software\Classes\<scheme>` (`URL Protocol`, a `shell\open\command`
  that runs `andruna-launch --package <pkg> --view "%1"`, and an
  ownership value naming Andruna and the package), and the app receives
  `ACTION_VIEW` with the URI.
- Only after the user agrees: a prompt at install (or on the app page)
  listing the schemes, and a per-scheme switch on the app page.
- Never for schemes Windows or other programs own (`http`, `https`,
  `mailto`, `tel`, `file`, `ms-*`, every denied scheme, any scheme whose
  key exists without Andruna's ownership value), unless the user picks
  the app in Windows' Default apps.
- Removed on uninstall, and when the user turns the switch off; only
  keys with Andruna's ownership value for that package are removed.
- Implemented later, with changes: ADR 0199.

## Consequences
- Links, mail, `market:` and other schemes work in every app; apps that
  check first see a handler only when one will open.
- An Andruna app can open any non-denied Windows handler the user has.
  The denylist is the boundary; handlers that misuse their arguments are
  the user's installed programs, as on Windows itself.
- No domain verification: another app's `https` filter never wins
  (since ADR 0249 it does when the site names the app).

## Amendment of 2026-12-23: events for the calendar

`ACTION_INSERT` (or `ACTION_EDIT` without an event's id) of
`CalendarContract.Events` had no handler: "add to calendar" did nothing or
threw. It now goes to Windows' program for `.ics` files, resolved, limited
and logged (without the event's content) like the URIs above.

- The system server gives sysd the event's times, repetition, title,
  place and description as one `android.event:` URI, a scheme apps
  cannot use themselves. Long texts are cut at 8 KiB.
- sysd writes them as an iCalendar file in `cache/events` and opens it.
  The file has these fields only, each checked or escaped, so an app
  cannot add an alarm, an attachment or an organizer. Files older than a
  day are removed when the next is written.
- The user keeps the event or not in their calendar. The app learns
  nothing back, as on a phone (`RESULT_CANCELED`).
- Not carried: guests, reminders, availability, access level, and an
  event's own time zone; a repetition the calendar file cannot hold is
  left out, and the calendar shows a single event.
- The calendar provider stays absent: an app cannot read the user's
  events, and one that writes events through the provider without asking
  the user still cannot.
