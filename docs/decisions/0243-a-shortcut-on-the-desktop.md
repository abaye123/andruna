# 0243 - An app's shortcut on the desktop

**Status:** accepted, 2026-12-23 (the maintainer chose the option of a
desktop shortcut at install on 2026-12-22).

## Context

Installed apps are in the Start menu
([ADR 0034](0034-file-association-and-shortcuts.md)). Many people open
programs from the desktop, and had to make that shortcut by hand; a copy
made by hand stays behind, broken, when the app is uninstalled.

## Decision

- **Only when asked for.** The confirmation of a first install has a check
  box, off by default. An update does not ask, and leaves the desktop as it
  is. The app's page in the manager has a button that adds or removes the
  shortcut at any time. An install another app asks for (ADR 0211) does not
  offer it.
- **sysd makes and removes it** (`GetDesktopShortcut` 0x0072,
  `SetDesktopShortcut` 0x0073), and the package's record keeps its path. It
  is the same shortcut as in the Start menu: `andruna-launch.exe <package>`,
  the package's AppUserModelID and icon, for the first launcher activity. A
  name that is taken gets ` (Android)`, as there.
- **What the user does on the desktop counts.** A shortcut the user deleted
  is not made again. Before Andruna removes a file it checks that it is
  still a shortcut with the package's AppUserModelID.
- **It goes with the app:** on uninstall (also when the data is kept), when
  an update has no launcher activity left, and when Andruna itself is
  uninstalled (every shortcut on the desktop that starts its
  `andruna-launch.exe`, as in the Start menu).

## Consequences

- A shortcut the user renames or moves to another folder is no longer known
  to Andruna. The app's page offers to add one, and uninstalling the app
  leaves the renamed one; uninstalling Andruna removes a renamed one that is
  still on the desktop.
- When an update changes the app's name, the shortcut on the desktop keeps
  the old one.
