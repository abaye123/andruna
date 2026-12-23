# 0249 - A web link opens the app its site named

**Status:** proposed 2026-12-23; the behaviour (Android's App Links) was
approved by the maintainer on 2026-12-22

## Context

An app names its websites in filters with `android:autoVerify`. On Android
12 and later a link to one opens the app only when
`https://<host>/.well-known/assetlinks.json` names the app's package with
its certificate; every other web link is the browser's. Andruna verified
nothing: a web link went to the caller's own activity or to the browser (ADR
0160), and `DomainVerificationManager` had no service behind it, so an app
that asked it crashed.

Windows sends a browser's `https` links only to packaged programs that a
site names (ADR 0199). Nothing here changes that.

## Decision

- **Which hosts.** Those Android's DomainVerificationCollector finds: of
  filters with `autoVerify`, `VIEW`, `BROWSABLE` and `DEFAULT` that take only
  `http` and `https`; for a target below API 31, of all web filters once one
  of them says `autoVerify`. `*.example.com` is asked of `example.com`. At
  most 200 per app; IP addresses and names without a dot never.
- **What confirms one.** HTTPS with a certificate Windows trusts, status 200,
  no redirect, at most 256 KiB, 10 seconds a step and 30 for the body. A
  statement must have the relation
  `delegate_permission/common.handle_all_urls` and the target `android_app`
  with the package's name and one of its certificates (as
  AndroidAppAssetMatcher compares them).
- **When.** Once after an install or an update, and when the user chooses
  "Check again" on the app's page. Never when a link is opened, and not by a
  timer. One thread reads one site at a time; after three sites in a row that
  could not be read, the PC is taken to be offline and the rest is not tried.
- **"Could not check" is not "confirmed".** Such a host stays the browser's.
  A host that confirmed the app before, for the same certificates, stays
  confirmed when an update finds the site unreachable (or answering 429 or
  5xx); any other answer that does not name the app ends it. Other
  certificates start from nothing.
- **Kept** in `system\site-links.json`, per package. An uninstall removes it.
- **Who applies it.** sysd tells the system server the confirmed hosts
  (`package-links`); the system server resolves with them. An app has no part
  in it: it can neither confirm itself nor change the state of another.
- **Which app.** The caller's own activity still takes the caller's own
  links (ADR 0160). Else the confirmed app; of several, the one installed
  last, as on Android. Else Windows' browser.
- **A switch per app**, on at first as on Android, apart from the one for the
  app's own schemes in the browser (ADR 0199), which needs consent first:
  these links come from apps, not from web pages.
- **`DomainVerificationManager`** answers with the same state: verified or
  none per host, and whether links may open the app. What only a system app
  may call throws `SecurityException`.

## Consequences

- The sites an app names see one request from the PC's internet address after
  an install or an update. It carries no name of the app. The privacy page
  says so.
- An app can have the PC read that one path of a host it chose, also one that
  resolves to the home network; it learns nothing but "confirmed".
- An app installed while the PC is offline has unconfirmed links until the
  user checks again or it is updated. The app's page says which.
- When the kept file cannot be read, what the user turned off is not known:
  the links of every installed app are off until the user turns them on, and
  the file is kept beside the new one (`site-links.damaged.json`).
- Not done (quality-debt): `include` statements, `relation_extensions`
  (dynamic rules), the user's own choice of unverified hosts.
