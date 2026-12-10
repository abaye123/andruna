# 0193 - Automatic updates, asked before the download

**Status:** Proposed, 2026-12-10. The maintainer asked for it on that day;
it brings the self-update of roadmap phase 8 forward (P-5, M-5).

## Context
Until now a user had to find, download (about 410 MB) and run each new
installer. Every release so far is a pre-release, so GitHub's "latest
release" finds none. Releases are signed with the project's own
certificate, which Windows does not trust: Authenticode answers "untrusted
root" for a genuine installer. Many users are behind filtering providers
that open TLS with a root certificate of their own in Windows' store, so
TLS alone does not prove where a file comes from. The installer replaced
files in place, and in silent mode skipped a file it could not write: the
result was a mix of two versions that reported success.

## Decision

### Where it runs
- **In the manager, in C#** (`ui/src/Andruna.Manager.Core/Updates`). There
  is no tray icon and no service of its own. The updater works as long as
  the manager process does: with its window, and without one while sysd
  runs. When both are gone a download stops and the next start of the
  manager (also the one andruna-launch makes for an app) continues it.
- **Only an installed copy** (its uninstaller is next to it) updates
  itself. The source and the signer are constants; another source exists
  only in Debug builds, on the loopback address, and a test checks that.

### Check
- The release list of this repository's GitHub API (30 newest), over
  Windows' certificate store and proxy settings. Drafts are left out.
  Versions compare by SemVer precedence; the newest newer one wins, never
  an older one. A stable version is not offered pre-releases; a
  pre-release is offered both.
- At a start of the manager, at most once an hour, and every 24 h (+-10%).
  After a failure 15 minutes, doubling up to a day, or as long as GitHub
  asks. The request is conditional (ETag) and carries a fixed user agent,
  `Andruna-Updater`: no version, no identifier, no user data. GitHub sees
  the internet address.
- Failures show only in Settings, next to the time of the last check and
  "Check now".

### Consent and download
- **Nothing of the installer is requested before the user agrees** to that
  version in a dialog with version, size and what is new: Download, Later
  (asked again after a day at the earliest), Skip this version. It stays
  in Settings in each case. On a metered connection the dialog says so,
  and agreeing there counts for it; otherwise a download pauses while the
  connection is metered, with "Continue anyway".
- The consent is a record on disk that names one version. While it exists
  the download continues over page changes, crashes, sign-out and restart
  without a new question. Pause is kept; Cancel deletes the file and the
  record. A newer version is asked about and never downloaded on the old
  consent; a withdrawn version is dropped.
- The partial file is named after the published SHA-256 and continues with
  `Range` and `If-Range`. An ignored range, another ETag or another
  published file starts over, so two files are never joined. Free space
  for the rest and for the installation is checked first.

### What may run
Before it is offered, and again right before it runs, the installer is
opened so that nobody can write, rename or delete it, stays open until it
runs, and must pass all of:
1. the published size and SHA-256;
2. an intact Authenticode signature (status 0 or "untrusted root", nothing
   else) by exactly a pinned certificate, compared by SHA-1 thumbprint and
   SHA-256;
3. product name Andruna and the offered version in its version resource,
   so an old signed installer cannot be passed off as a new one.

A file that fails 2 or 3 is deleted, remembered and never fetched again.
The folder `%LOCALAPPDATA%\Andruna\updates` gives access only to the user,
SYSTEM and administrators: no AppContainer reaches it.

**Changing the certificate.** The pins are a list. A release signed with
the old certificate must first ship the new pin; only releases after it may
use the new one. A PC that skipped that release refuses the newest
installer and is then offered the next older one that passes, which is the
bridge, so it must not be withdrawn. There is no way to revoke a pin: if
the key leaks, whoever has it and can also answer for GitHub can make
users install their file until they install a release without that pin by
hand. Losing the key means that installed copies cannot update themselves.

### Installation
- After the download a second dialog, once per version: "Update now" or
  "Update when Andruna closes". The second is also the only confirmation
  P-5 asks for.
- **Update now** names the open apps and closes them only after consent,
  never while an app is being installed, and starts Andruna again.
- **When Andruna closes**: for 20 s without a break there is no manager
  window, no app window and no app process that works without one (music, a
  sync). microG, the system server, sysd and the manager without a window
  do not count. Not while Windows shuts down. The installer looks once more
  after it unpacked and gives up if something was opened. It does not
  start Andruna afterwards.
- Settings has a switch for the automatic check (off: no request except
  "Check now") and one for the automatic installation (off: only "Update
  now" installs). Both are on by default.
- **The installer** unpacks next to the installed version and then swaps
  the two folders, with a way back. A file in use or a full disk leaves the
  installed version whole. It reports how it ended in `result.ini`, and the
  next start of the manager shows it. Its parameters are an interface
  between versions (installer/README.md, "Updates"). An update shows no
  terms page.
- Release notes are text from outside: plain text, at most 6,000
  characters, no links.

## Consequences
- Version 0.1.0-alpha.3 and earlier cannot update themselves; their users
  install the first version with this by hand. The privacy page, which
  promised no update checks, changes with it (amends ADR 0161).
- An update needs about 1.3 times the installed size (853 MB for alpha.3)
  free besides the download, for a moment.
- With a push connection (ADR 0182) sysd and the manager keep running
  without any app, so a download goes on and a waiting update is
  installed then. Andruna is not started again after it, so push messages
  wait until the user opens Andruna or an app.
- "Nothing is open" is read from the processes of the install folder, not
  from sysd. When sysd keeps ended apps in memory (ADR 0187, later stages),
  they would hold a waiting update back (docs/plan/quality-debt.md).
- Releases must keep their asset name, carry the digest GitHub computes,
  and be signed. A release that must not spread is withdrawn or made a
  draft.
