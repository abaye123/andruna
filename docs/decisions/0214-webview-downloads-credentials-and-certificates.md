# 0214 - WebView downloads, credentials and certificates go to the app

**Status:** accepted, 2026-12-13, by the maintainer. Amends
[ADR 0117](0117-webview-defaults-visible-to-apps.md).

## Context
Android's WebView asks the app whenever a page's server asks the browser
for something: `WebViewClient.onReceivedHttpAuthRequest` (HTTP 401 and
407: Basic, Digest, NTLM; `HttpAuthHandler.proceed` or `cancel`),
`onReceivedSslError` (`SslErrorHandler.proceed` or `cancel`) and
`onReceivedClientCertRequest` (`ClientCertRequest.proceed` with a key and
chain, `ignore`, `cancel`). `WebViewClient`'s defaults cancel. Apps keep
HTTP credentials in `WebViewDatabase` (also through
`WebView.setHttpAuthUsernamePassword`).

On WebView2 none of these reached the app. WebView2 showed its own sign-in
dialog, its own "connection is not private" page (with a way past it) and
Windows' certificate picker: windows and choices the app never asked for.
A navigation that turned into a download was reported to
`DownloadListener` and then, because WebView2 ends it as aborted
(`CONNECTION_ABORTED`), to `onReceivedError` as well: apps showed "no
connection" instead of the download.

## Decision
- **Downloads.** A navigation that becomes a download goes to
  `DownloadListener.onDownloadStart` with its content disposition, and
  ends without `onReceivedError`, as on Android; `onPageFinished` follows
  for the page that stays (the provider reported `onPageStarted` before
  the response showed it was a download).
- **HTTP authentication** (WebView2's `BasicAuthenticationRequested`,
  which covers Basic, Digest, NTLM and proxy challenges) goes to
  `onReceivedHttpAuthRequest` with the server's host and the challenge's
  realm. The request waits for the app's answer. `proceed` sends the
  credentials; `cancel` (the default) loads the server's own 401 page,
  which reaches `onReceivedHttpError`. `useHttpAuthUsernamePassword` is
  true until the server refuses credentials the app gave in the same
  navigation. Repeated deliveries of one challenge are answered once.
- **Stored credentials** (`WebViewDatabase` and the WebView's deprecated
  methods) are kept in the app's own preferences, until the app clears
  them or its data goes. The provider never sends them by itself.
- **Certificate errors** (`ServerCertificateErrorDetected`) go to
  `onReceivedSslError` with the URL, the server certificate and Android's
  `SSL_*` error (an untrusted issuer is `SSL_UNTRUSTED`, a wrong name
  `SSL_IDMISMATCH`, an expired certificate `SSL_DATE_INVALID`, others
  `SSL_INVALID`). `cancel` (the default) stops the load without
  `onReceivedError`, as Chromium on Android cancels it; `proceed` loads it
  and is kept for the host and certificate until `clearSslPreferences`.
  WebView2's error page is never shown.
- **Client certificates** (`ClientCertificateRequested`) go to
  `onReceivedClientCertRequest` with the host, port and the certificate
  authorities the server accepts. `ignore` continues without a
  certificate; `cancel` (the default) does too and is kept for the host
  and port until `clearClientCertPreferences`, as Chromium on Android
  keeps it. WebView2 can present only certificates whose private key is
  in Windows' certificate store, never a key the app holds: `proceed`
  makes the request fail with `ERROR_FAILED_SSL_HANDSHAKE` (logged),
  rather than reach the server without the certificate the app chose. A
  certificate from Windows' store is never chosen for an app: that would
  sign in as the Windows user with a key the app does not hold.
  `getKeyTypes` is null (WebView2 does not report them).
- No dialog of WebView2's or Windows' opens for any of these.

## Consequences
- Apps that sign in to intranet sites, accept a self-signed development
  server or decline a client certificate behave as on Android.
- Gaps (docs/plan/quality-debt.md): a client certificate the app holds
  cannot be used; `proceed` with an empty user name and password cancels
  (WebView2 shows its dialog for an empty response); a proxy's challenge
  is reported with the request's host, as WebView2 does not tell a 407
  from a 401; WebView2's `CERTIFICATE_IS_INVALID` covers more than an
  untrusted issuer and is reported as `SSL_UNTRUSTED`.
- Windows' integrated sign-in (NTLM, Negotiate) with the user's own
  account is not offered by the provider. WebView2's browser runs in the
  app's AppContainer, which has no enterprise authentication capability,
  so a challenge comes to the app as above; this was not measured
  against a domain server.
