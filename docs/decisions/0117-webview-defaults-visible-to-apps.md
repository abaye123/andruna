# 0117 - WebView defaults visible to apps

**Status:** proposed, 2026-12-02; amended 2026-12-02 (new windows, file
inputs, keys, permissions); amended 2026-12-12 (page geolocation through
the app); amended 2026-12-13 (downloads, credentials and certificates,
[ADR 0214](0214-webview-downloads-credentials-and-certificates.md));
amended 2026-12-18 (back/forward list, androidx.webkit features);
amended 2026-12-23 (a page's camera and microphone, web messages, POST)

## Context
WebView2 and Android's WebView differ in defaults that apps and pages can
observe. ADR 0116 puts every WebView on WebView2; this ADR records which
behavior an app sees where the two differ.

## Decision
- **User agent.** Android WebView's form with the installed WebView2's
  version: `Mozilla/5.0 (Linux; Android <release>; <model> Build/<id>; wv)
  AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/<version>
  Mobile Safari/537.36` (`WebSettings.getDefaultUserAgent`,
  `getUserAgentString`). Sites serve the pages they serve to Android
  WebViews, which apps expect; `setUserAgentString` replaces it.
- **CSS pixels are the app's dp**: the WebView2 view's rasterization scale
  is the window's density (`DisplayMetrics.density`), not the monitor's
  scale, so pages lay out as on a device with the window's density.
- **Settings defaults are Android's**: JavaScript off, file access off
  from target SDK 30, zoom controls off, no multiple windows. A page that
  opens a new window loads in the same WebView; with
  `setSupportMultipleWindows(true)` it goes to
  `WebChromeClient.onCreateWindow`, whose WebView (through
  `WebViewTransport`) shows it, and `window.close` reaches
  `onCloseWindow`.
- **File inputs** go to `WebChromeClient.onShowFileChooser` (accept types,
  single or multiple); the files it returns (any `Uri` the app can open)
  become the input's files. Without an override nothing is chosen, as on
  Android.
- **Keys** typed while the WebView's own window has Windows' keyboard
  focus go to WebView2 directly. Keys that reach the focused WebView
  through Android's input path (the task window had the focus) are passed
  to the page as the browser's own key events. Alt+Left, Android's back
  key in a task window, goes to the app's window as `KEYCODE_BACK` in
  both cases.
- **Camera and microphone for pages (amended 2026-12-23).** A page's
  `getUserMedia` reaches `WebChromeClient.onPermissionRequest` once for
  all it asks for, with the page's origin. It captures only when the app
  grants every resource asked for and itself holds `CAMERA` /
  `RECORD_AUDIO` at that moment; without an override, on `deny()`, or when
  the page is gone (`onPermissionRequestCanceled`) it gets
  `NotAllowedError`. Two calls at the same moment, one for each device,
  reach the app as one request, and each call gets the answer for its
  device. No answer is remembered. An app targeting an API
  level below 23 is refused (sysd's own question at the first capture
  would be skipped). WebView2 captures, not sysd's broker: what that
  leaves out is in the quality debt. Other permissions (notifications,
  MIDI, protected media) are denied without asking the app.
- **Web messages (amended 2026-12-23).** `postWebMessage` reaches the main
  frame's document only if its origin is the target's when the message is
  delivered, checked in that document; `*` and an empty target are any.
  A port transferred to a page belongs to that document: what is sent on
  it later never reaches the next one. Events have an empty `origin` and
  no `source`, and ports refuse what Android's refuse.
- **POST (amended 2026-12-23).** `postUrl` sends its body as
  `application/x-www-form-urlencoded`; it is never sent as a GET instead.
  `shouldOverrideUrlLoading` is not called for a page's own POST.
- **Page geolocation (amended 2026-12-12)** is decided as Android's
  WebView decides it, and its positions are the app's: a page's
  `navigator.geolocation` asks the provider (a page script on the
  reserved bridge object), never WebView2, so Windows is never asked
  behind sysd's back. Refused when `setGeolocationEnabled(false)`; a
  decision the app retained (`GeolocationPermissions`, kept in the app's
  preferences) answers at once; otherwise the app's
  `WebChromeClient.onGeolocationPermissionsShowPrompt` decides, and
  without a client that overrides it the page gets `PERMISSION_DENIED`
  ("User denied Geolocation"). A grant lasts for the document: it ends
  when WebView2 announces the next one (`ContentLoading`), in order with the
  pages' calls, not when a navigation starts. The
  positions come from the app's own `LocationManager` (fused provider,
  high accuracy when asked), so the app's location permission, approximate
  location, a location chosen for the app and the location indicator
  apply (ADR 0136, 0145); without the permission the page gets
  `POSITION_UNAVAILABLE`, as Chromium on Android reports the app's
  SecurityException. Only secure contexts of the document's own origin
  ask; another origin's frame is refused.
- **Downloads** are not saved by WebView2: they go to the app's
  `DownloadListener` with their content disposition, as on Android; a
  navigation that becomes a download reports no error (ADR 0214).
- **Credentials and certificates (amended 2026-12-13, ADR 0214).** HTTP
  authentication, certificate errors and client certificate requests go
  to `onReceivedHttpAuthRequest`, `onReceivedSslError` and
  `onReceivedClientCertRequest`; the defaults cancel, as on Android.
  WebView2's own dialogs, error page and Windows' certificate picker are
  never shown. A client certificate the app holds cannot be presented.
- **A page's process that is gone (amended 2026-12-23)** reaches
  `onRenderProcessGone` when it is the page's renderer or the whole
  browser; WebView2's GPU and utility processes, which it starts again
  itself, do not. An app that does not handle it ends on Android; here the
  page is loaded again first, and the app ends when that happens twice in a
  minute or the browser is gone. An unresponsive renderer reaches
  `WebViewRenderProcessClient`, not `onRenderProcessGone`.
- **No browser keys or status bar**: WebView2's accelerator keys (find,
  print, reload) and status bar are off; developer tools only with
  `WebView.setWebContentsDebuggingEnabled(true)`.
- **Console messages** reach `WebChromeClient.onConsoleMessage`; without a
  client they are logged under the tag `chromium`, as Android logs them.
  Uncaught exceptions are console errors ("Uncaught ...").
- **HTTP errors** of the main document reach `onReceivedHttpError` and the
  page still finishes; network errors reach `onReceivedError` with
  Android's `ERROR_*` codes, then `onPageFinished`.
- **Back/forward list (amended 2026-12-18).** `copyBackForwardList` is
  the view's session history as WebView2 has it (DevTools
  `Page.getNavigationHistory` after each history change: URLs, titles,
  the current index), never null; empty with index -1 before the first
  page commits, as on Android. Items have no favicon.
- **androidx.webkit (amended 2026-12-18).** The provider answers
  androidx.webkit's lookup of its factory, so a feature that needs the
  WebView's side is supported exactly when the provider implements it.
  The only one so far is `ALGORITHMIC_DARKENING`: the setting is kept per
  WebView and reported back (also through the framework's
  `WebSettings`), but the page is not darkened, since WebView2 cannot
  darken one view's content (quality debt). Before this, every such
  feature was missing and `WebSettingsCompat.setAlgorithmicDarkeningAllowed`
  threw `UnsupportedOperationException`.

## Consequences
- What an app observes matches Android's WebView for these points; where
  WebView2 offers no counterpart (DOM storage and database switches, text
  zoom, form data, saved state, find in page) the setting is kept and
  reported back, and the gap is listed in docs/plan/quality-debt.md.
