# 0191 - A Google sign-in that does not get on ends by itself

**Status:** proposed, 2026-12-10; amends ADR 0180 (the end of a sign-in)

## Context
The sign-in is microG's own screen (ADR 0180). Users behind a filtering
provider reported that it stays on "connecting to Google" for minutes.
microG has three waits without a limit and without an error on the screen:
- its check-in and its token requests set no connect or read timeout, so a
  server or filter that accepts the connection and never answers holds them
  (the check-in runs here only with device registration turned on in
  microG's settings, which the pinned build has off);
- its WebView stays invisible until Google's page shows itself, and load
  errors are not handled, so a page that fails or is replaced by a filter's
  own page is never seen;
- it waits for the answer of `CookieManager.removeAllCookies`, which our
  WebView never gave when WebView2 could not start.

Trust and proxy were checked and stay as they are: microG's requests use
the Windows roots and proxy settings (ADR 0148), WebView2 uses Windows'
own, and sysd connects to nothing.

## Decision
1. **The process reports, sysd decides.** The app process of a sign-in
   (`Attach::google_sign_in`) sends sysd how far its WebView came
   (`FromHost::SignIn`): cookies asked for and deleted, page requested,
   loaded with its HTTP status or failed with WebView2's error, shown,
   hidden, cookies read. No address, content or cookie is in it, and no
   other process sends it.
2. **Limits only where a program or server is waited for:** 30 s for
   WebView2, 60 s for the check-in, 60 s for the page, 30 s for the page to
   show itself (not while the window is minimized), 60 s for the token
   after Google's page. A failed load ends it at once. The user has no
   limit, neither on microG's first screen nor on Google's page.
3. **The end says what failed.** sysd stops microG, deletes the sign-in's
   profile and ends the sign-in with one of four outcomes (WebView2, no
   answer from Google's servers, page not loaded, another page in place of
   Google's). The management app says it in the user's language, with the
   servers a filter has to allow, and its "Sign in" button is the retry: a
   new microG process, because the old one's check-in holds a lock.
4. **Cookie calls are always answered**, with `false` when WebView2 cannot
   start. This holds for every app.

## Alternatives
- Default timeouts for every app's `HttpURLConnection`: a behavior Android
  does not have.
- A patched microG: the shipped one stays the pinned, signed build
  (ADR 0178).
- One limit for the whole sign-in: it would end one in which the user
  looks up a password or waits for a code.

## Consequences
- The message is in the management app, where the sign-in was started; the
  microG window closes.
- A connection that needs more than a minute for the check-in cannot sign
  in. The limits are in `gms::signin::Limits`.
- The same screen opened from microG's own settings, outside a sign-in of
  the management app, has no watchdog (quality debt).
