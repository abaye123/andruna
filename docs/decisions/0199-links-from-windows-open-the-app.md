# 0199 - Links from Windows open the app (return from a browser sign-in)

**Status:** proposed, 2026-12-11. Carries out part B of
[ADR 0160](0160-uri-handoff-between-android-and-windows.md) and spec decision D-17 for
custom URI schemes, with the two changes named under "Consent".

## Context
Many apps sign in through the browser: they open an `https` page, often
with Custom Tabs, and the site returns to the app with a link of the app's
own scheme (`com.example.app://oauth?code=...`). Andruna opened the page in
Windows' browser (ADR 0160, part A), and there the sign-in ended: Windows
knew no program for the scheme.

A link in a browser is data from anybody: every web page can make one.

## Decision

### Registration
sysd registers a scheme in `HKCU\Software\Classes\<scheme>` while all of
these hold:

- an installed app has an activity for it that a browser may open on
  Android: exported, enabled, with a filter for `ACTION_VIEW`, `BROWSABLE`
  and `DEFAULT` (read from the manifest at install, with the enabled
  states the app set at run time);
- the user agreed for that app;
- nobody else has the scheme: not on a fixed list (the web's, Windows'
  own, `ms-*`, mail, phone, maps and the like, and what part A denies), no
  key of that name in the user's or the machine's classes, and no handler
  Windows names for it.

The key carries the command line also in a value `AndrunaCommand`. A key is
Andruna's only while the two are equal. If another program writes its own
command, Andruna removes its mark and leaves the rest. sysd compares what
is registered with what should be at its start and after every install,
update, uninstall, change of an enabled state and change of the user's
choice, so nothing stays behind, also after a crash. The uninstaller
removes the marked keys of its own folder.

Only the product's sysd does this. One with `--root` registers nothing,
except under a test key below `HKCU\Software\Andruna\Tests`.

### Consent
D-17 says "only after the user agrees". The install confirmation has a
visible box, on by default, that names the schemes; the user's answer is
kept in sysd when the install succeeds. An update asks only when there is
no answer yet. Without an answer (apps installed before, or without the
dialog) nothing is registered, and the app's page has the switch.

ADR 0160 planned a switch per scheme. It is one switch per app: users know
apps, not schemes, and a sign-in works only with all of the app's schemes.

### Opening
Windows starts `andruna-launch.exe --view "<link>"`.

- The launcher takes exactly one argument after `--view` as data. A quote
  in the link that splits the command line makes it refuse; nothing after
  `--view` is ever an option.
- sysd refuses more than 8192 characters, control characters and a scheme
  it would not register, percent-encodes everything that is no URI
  character, and opens at most 10 links in 10 seconds. Only apps with the
  user's consent and an enabled activity for the scheme are candidates.
- The system server resolves the activity with the full filter (host, path),
  again only exported, enabled, `BROWSABLE` ones, and without a permission.
  It builds the intent from the URI alone: `ACTION_VIEW`, `BROWSABLE`, no
  extras, no component or flags from outside.
- When several apps take the link, the launcher asks the user.
- No loop: Windows' handler for an app's link is never Andruna's launcher
  (part A refuses it).
- No process logs a link or its parameters, only the scheme and the
  package. The system server's lines about intents no longer have the URI.

A running app gets the link as on Android and its window comes to the
front, restored when it was minimized; the launcher passes on the
foreground right it has from the browser's click. Otherwise the app starts
with that activity.

### Launch modes
The return depends on them: sign-in libraries hand the redirect to the
activity that waits (`singleTask`, or `CLEAR_TOP` with `SINGLE_TOP`). A link
is started like everything else (the one start path of ADR 0187), so launch
modes, flags and `onNewIntent` work as on Android.

### Custom Tabs
No Custom Tabs service exists and none is claimed. Client libraries then
open the page with a plain `ACTION_VIEW`, which part A hands to the
browser. One thing was missing: sign-in libraries accept as a browser only
a handler whose filter has both `http` and `https` and no host. The filter
of Windows' handler now says so.

### App Links (`https`)
An `https` link that an app has verified cannot return to it. Windows sends
a browser's `https` navigation to a program only through "Apps for
websites": a packaged app declares the host in its manifest
(`windows.appUriHandler`) and the site lists that package in
`windows-app-web-link`. Andruna is not a packaged app, the hosts differ per
installed app, and the sites name Android packages, not ours. Becoming the
user's `https` handler, a browser extension or a local proxy would see all
of the user's browsing; none of them is built. Sites that offer a custom
scheme beside the `https` link work.

## Consequences
- Sign-in through the browser returns to the app, also after the app was
  closed in between.
- The browser asks the user before it opens a link ("Open Andruna?").
- Any web page can offer a link to an app with consent, as on Android; the
  app must check what it gets (`state`, PKCE).
- Two apps on Android that claim the same scheme also get the chooser; a
  hostile app could be chosen by mistake, as on Android.
- `PackageDetails` in sysd's protocol has the schemes; messages 0x0090 to
  0x0092 are new.

## Amendment of 2026-12-23

A web link that an *app* opens goes to the app its site named
([ADR 0249](0249-verified-site-links.md)). Links in a Windows browser stay
there, as decided above.
