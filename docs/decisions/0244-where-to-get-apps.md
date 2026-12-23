# 0244 - Where to get apps, and installing Aurora Store

**Status:** accepted, 2026-12-23 (the maintainer chose both the page and the
button on 2026-12-22).

## Context

Andruna has no store. A person who installed it has to know where APK files
come from, and searching the web for them leads to altered copies.

## Decision

- **A page of the library** names places others run: Aurora Store, F-Droid
  and the website of an app's maker. It says that what they offer is not
  checked by Andruna.
- **A button installs Aurora Store.** Nothing is asked of the network before
  the click. The manager then reads the project's public release list at
  GitLab and downloads the newest release's APK for phones from the same
  project. The requests carry nothing about the user or the PC.
- **Only the developers' own build is installed.** The certificate in the
  project's README (SHA-256
  `4c626157ad02bda3401a7263555f68a79663fc3e13a4d4369a12570941aa280f`) and
  the package name are part of the manager. sysd reads and verifies the
  file as any other; when the signer or the name is another one, the
  install dialog ends there, before the user can confirm.
- **The user confirms** in the usual install dialog, with the permissions.
  The downloaded file is deleted afterwards.
- Andruna ships nothing of Aurora Store, which is under the GPL.

## Consequences

- The file's address is in the text of the release. When the project writes
  its releases another way, or moves, the button fails and says so, and the
  link to the project's page is beside it.
- F-Droid's build of Aurora Store has F-Droid's certificate: one version
  does not update the other.
- When the developers change their certificate, Andruna needs an update.
- An internet filter may block the download; the page says so.
