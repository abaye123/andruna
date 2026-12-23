# 0251: An app's own shortcuts are in its jump list

Status: accepted (2026-12-23)

## Context

Android apps offer shortcuts to parts of themselves (compose, a recent
chat): static ones in a resource file their launcher activity names
(`android.app.shortcuts`), and dynamic ones set with `ShortcutManager`. A
launcher shows them on a long press of the app's icon. Andruna kept the
dynamic ones and showed nothing.

Windows has the same thing: the jump list, shown for a right click on an
app's taskbar button or Start menu entry. Every app has its own
AppUserModelID already (ADR 0027).

## Decision

- **What is shown.** The enabled manifest shortcuts, then the dynamic ones
  by rank, at most 10, as the tasks of the app's jump list, with the short
  label in the app's language. The user has nothing to turn on: Android
  shows them without asking too.
- **Who reads what.** The system server parses the shortcuts file from the
  app's resources by Android's rules and sends sysd the whole list
  (`shortcuts` line) when it changed and when the app's process starts.
  sysd draws the icons from the app's drawables or the bitmap the app gave,
  keeps them as `.ico` files in `<root>\shortcuts`, and writes the list with
  `ICustomDestinationList`.
- **Choosing one** runs `andruna-launch.exe --shortcut <id> <package>`,
  which asks sysd (`OpenShortcut`). The request names the shortcut only; the
  intents are the ones the system server holds, started as the app's own,
  so they may name activities that are not exported, and nothing from the
  command line gets into an intent. A shortcut that is gone opens the app.
- **Privacy.** An id or a label may name a person, so neither is logged. The
  jump list itself is Windows' and is kept in the user's profile, as other
  programs' are. It goes when the app is uninstalled, and the dynamic
  shortcuts go when its data is cleared.
- **Other instances** than the product's do not touch the user's jump
  lists: they write the same shell links to a folder of their own, which is
  what the tests read.

## Consequences

- An app's calls that would change a manifest shortcut throw, as on
  Android.
- Pinned shortcuts and share targets are not supported
  ([quality debt](../plan/quality-debt.md)).
- After an update of Andruna an app's list appears when the app next runs.
