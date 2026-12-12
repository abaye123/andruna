# 0208 - Saved passwords

**Status:** accepted, 2026-12-11 (stage 1 now; stages 2 and 3 are decided after it)

## Context
Apps that do not keep the user signed in ask for the name and password each
time. On Android the autofill service offers the saved ones in the sign-in
fields, and Credential Manager gives them to apps that ask. Andruna has
neither: there is no `autofill` service, so `AutofillManager` does nothing,
and Credential Manager answers passkeys only (ADR 0177). The built-in
WebView (ADR 0116) does not turn on WebView2's password saving either.

## Decision
- **One password store, in sysd**, for the Windows user: a file encrypted
  with DPAPI, as the account store is (ADR 0181, ADR 0206). Nothing is sent
  over the network, synchronized, logged or included in reports. It is not
  Windows' own credential list.
- **A saved sign-in belongs to one app**: the package name and its signing
  certificate, from sysd's records and never from what the app says. Another
  app, or the same name signed by someone else, is not offered it and does
  not learn that it exists.
- **Autofill, the platform's way.** The system server serves `autofill`
  (`IAutoFillManager`) with one built-in provider. It finds the sign-in
  fields by the app's `autofillHints`, then by password input types with the
  text field before them. One-time codes, payment cards and new-password
  fields are not filled. Fields an app excludes from autofill are not
  offered on their own; a manual request follows Android's rules.
- **Andruna draws the offer, not the app.** The list under the field shows
  user names only. The app gets the password when the user has chosen an
  entry and Windows Hello has verified them (ADR 0169); for the same app a
  verification holds for five minutes. Without Windows Hello set up the
  choice alone fills.
- **Saving is asked each time** there is something new, after the sign-in
  form ends: save (or update), not now, never for this app. Nothing is kept
  before the answer.
- **The manager has a page**: search, show, copy, edit, delete, the "never"
  list and a switch for the whole feature, on by default. Showing and
  copying always need Windows Hello and are not available without it. A
  copied password stays out of the clipboard history and is cleared after a
  minute.
- **Uninstalling an app keeps its sign-ins**, so that a reinstall finds
  them; the page marks them and the uninstall dialog offers to delete them.

## Stages
1. The store, autofill in the apps' own fields, saving, the manager's page.
2. Sign-in pages in the built-in WebView (bound to app and site), and
   passwords through Credential Manager.
3. Password managers installed as Android apps, as the autofill provider.

## Not offered
Synchronization, import from browsers, sharing between apps, and password
generation. Each is a decision of its own.

## Consequences
- DPAPI protects a copy of the disk or profile. It does not stop a program
  that runs as the same Windows user, and Windows Hello is a question to the
  user here, not the key of the file (docs/spec/04-security.md). Binding the
  file to a Windows Hello key would lose every password when the PIN is
  reset.
- A reset Windows password set by an administrator, or a move to another PC,
  makes the file unreadable. It is moved aside, not deleted, and the user
  saves again.
- Apps that exclude their fields from autofill, as some banks do, are not
  filled on their own.
- Tests drive a test app through save and fill, and check that a second app
  and a re-signed one are offered nothing, and that logs and reports hold no
  password.
