# 0180 - Google sign-in on microG's own screen

**Status:** proposed, 2026-12-06; tier notes amended by ADR 0182

## Context
Tier 1 of Google services (ADR 0004,
[07-google-services.md](../spec/07-google-services.md)) needs the user's
Google account. Google's sign-in is a web page (EmbeddedSetup) that ends
by handing a token to the device; microG has its own sign-in activity
that shows this page in an Android WebView, reads the result and turns it
into a master token. Two ways to show the page were possible:
1. microG's sign-in activity, in Andruna's WebView (WebView2 through
   andruna-webview), as on an Android device;
2. a window of the management app with its own WebView2 that loads the
   page and passes the result to microG.

## Decision
1. **microG's own screen.** sysd starts microG's sign-in activity
   (`org.microg.gms.auth.login.LoginActivity`) when the management app asks
   (`BeginGoogleSignIn`, ADR 0181). The page is in Andruna's WebView in
   microG's task window; microG adds the account through the account
   manager, which sysd keeps (ADR 0181). Andruna adds no code that reads
   the page, the cookies or the password: the user types only into
   Google's page, and microG, not Andruna, talks to Google.
2. **Honest user agent.** The page sees the WebView's default user agent
   (`org.andruna.webkit.Provider`): Android WebView with Andruna's Android
   version, model and build id, and the WebView2 Chromium version. Nothing
   claims another browser or device.
3. **A throwaway profile.** microG's WebView2 user data folder is deleted
   before the screen opens and after it closes, with microG stopped, so no
   cookie or cache of the sign-in stays on the disk.
4. **The end.** The sign-in ends when microG's task window closes: signed
   in if microG added the account (tier 1 on), otherwise cancelled (tier 0).
   A screen that does not open within 60 seconds, or does not start, ends
   it as failed with the reason. `CancelGoogleSignIn` stops microG.

## Consequences
- The sign-in behaves as microG's on a device; a change of Google's page
  is followed by microG's updates, not by Andruna.
- microG must be installed and visible while the sign-in runs, also at
  tier 0 (`GoogleServices::microg_enabled`), and its WebView must work in
  its AppContainer.
- Other WebView data of microG is deleted with the sign-in profile; microG
  uses its WebView only for the sign-in.
- Option 2 was not chosen: it would need Andruna's own code between the
  page and microG, which is the part that must stay microG's.
