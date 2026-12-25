# 0286 - Extra components: packages the user may add

**Status:** proposed, 2026-12-25.

## Context
Some things apps ask for come from another app, such as a speech recogniser
(ADR 0285). Andruna's installer does not bring them. The maintainer wants a
page where the user takes them with one click, from packages the maintainer
uploads to a public server. The address is not known yet.

## Invariants
1. Nothing is contacted before the user opens the page, and nothing at all
   while there is no address. Requests say nothing about the user or the PC.
2. Only what the maintainer signed is used. Any doubt means that nothing is
   installed.
3. Every app goes through the usual install dialog and sysd's checks.
4. Only works whose licence lets others give them out. Google's apps are
   never in a package, and Andruna links to no package that has them.
5. What an install that did not end left behind is removed or named.

## Decision
- **A page of the manager**, "Extra components". The address is one constant
  (`ComponentSource.ProductCatalogue`), empty for now: the page then says
  that no packages are offered yet.
- **A signed list.** `catalogue.json.p7` is a PKCS #7 message with the JSON
  inside, one file, so list and signature cannot get out of step. It is
  signed with the certificate that signs Andruna, and checked by Windows'
  code against the updater's pins (ADR 0193). There is no second key to keep,
  and a change of certificate is prepared in one place. The list names each
  zip by size and SHA-256, and each file in it, so the zips need no signature
  and the server need not be trusted. A plain file cannot carry an
  Authenticode signature, so `InstallerVerifier` itself does not fit.
- **The maintainer signs** with one `signtool` command
  (installer/components/README.md); the tool that makes the packages never
  touches the certificate.
- **A serial number** grows with each list. An older list than one seen is
  refused. The certificate signs other things too, so the list also names
  its format.
- **An entry** has id, version, least Andruna version, names and description
  in English and Hebrew, licences and source with links, file, contents and
  steps. Unknown fields, an unknown step, a name with a folder in it or any
  other broken rule leaves the entry out, and the page says how many. An
  entry for a newer Andruna is named and not offered.
- **Steps are a closed list with one step, `install`**: APK files, the package
  name and the signing certificate they must have. There is no step "make it
  the default recogniser", because Andruna has no such setting: the
  recogniser installed first is used (ADR 0285).
- **Google.** Package names under `com.google` and `com.android` and Google's
  certificate (ADR 0179) are refused by the manager. The packaging tool also
  refuses any certificate that names Google, which includes keys Google holds
  for others (Play App Signing). For Google's apps the page leads to "Where
  to get apps" (ADR 0244).
- **Download**: https only, beside the list, with the updater's code: it
  continues where it stopped, or starts over when the file changed. Free
  space is checked first (the rest of the zip, twice the contents, 200 MB).
- **Check, then ask.** The zip's hash is checked before it is opened; its
  files must be exactly the listed ones, and unpacking stops at the stated
  size. sysd reads every app of the package before the first dialog.
- **Undo.** When an app is not installed, those this install added are
  uninstalled again (data the user had kept from before stays); an app that
  was updated stays updated. The state is written before each app's dialog,
  so an install cut off by a crash is shown and can be finished or removed.
  What an earlier run left is never undone silently, since the user may have
  installed it since; nor is anything while sysd's answer is missing.
- **Removal** uninstalls the apps the component brought, with their data,
  after a question that names them. Apps the user had before, and apps
  another component has too, stay.

## Consequences
- The maintainer answers for the licences; the tool knows a list of licences
  and refuses others.
- Whoever can sign as Andruna can offer packages, as with updates.
- The server sees the user's internet address, which privacy.md says.
- A server can hold back a newer list; it cannot bring an older one back.
