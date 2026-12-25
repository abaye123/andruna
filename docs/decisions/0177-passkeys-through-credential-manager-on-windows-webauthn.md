# 0177 - Passkeys through Credential Manager on Windows' WebAuthn

**Status:** proposed, 2026-12-06

## Context
Banking and service apps sign the user in with passkeys through Android's
Credential Manager: androidx.credentials sends a
`CreatePublicKeyCredentialRequest` or a `GetPublicKeyCredentialOption`
(WebAuthn JSON) to the platform's `credential` service, which on Android
hands it to a credential provider (on most phones, Google Play services)
that checks the relying party and creates or uses a passkey. Andruna has
no `credential` service, so `CredentialManager` is null and these apps
fall back to passwords or fail. Windows has the PC's real equivalent:
`webauthn.dll` (the Windows WebAuthn API), whose platform authenticator
keeps passkeys in Windows Hello (ADR 0169) and whose dialog also offers a
phone or a security key.

## Decision
- **The `credential` service** (`ICredentialManager`) runs in the system
  server. Create and get requests of type
  `androidx.credentials.TYPE_PUBLIC_KEY_CREDENTIAL` go to sysd over the
  broker channel (`PASSKEY` with the request JSON, `PASSKEY_CANCEL`);
  the answer goes straight to the app's callback (`onResponse`, or
  `onError` with the type androidx turns into its exception). There is no
  provider selection screen: Windows' own dialog is the selection. Other
  credential types (passwords, digital credentials, custom types) get
  `TYPE_NO_CREATE_OPTIONS` and `TYPE_NO_CREDENTIAL`: Andruna has no
  credential provider services (since ADR 0282 microG's is asked for its
  types). `clearCredentialState` succeeds (nothing
  is kept); provider management calls are not answered.
- **sysd calls Windows' WebAuthn API** (`WebAuthNAuthenticatorMakeCredential`,
  `WebAuthNAuthenticatorGetAssertion`) with the app's task window as owner,
  so the dialog shows over the app. Options map one to one (user
  verification, resident key, attachment, attestation preference,
  excluded and allowed credentials, timeout); the app's cancel cancels the
  operation (`WebAuthNCancelCurrentOperation`). The answer is the WebAuthn
  JSON androidx expects (`RegistrationResponseJSON`,
  `AuthenticationResponseJSON`, base64url fields, with `authenticatorData`,
  `publicKey` and `publicKeyAlgorithm` for a registration).
- **The origin is the app's, as on Android.** sysd writes the client data
  itself (`WEBAUTHN_CLIENT_DATA`): type, the request's challenge, origin
  `android:apk-key-hash:<base64url of the SHA-256 of the signing
  certificate>` and `androidPackageName`. An app cannot pass another
  origin: `CreatePublicKeyCredentialRequest.origin` and a client data hash
  need `CREDENTIAL_MANAGER_SET_ORIGIN`, a privileged permission no app
  holds in Andruna; a request with them is refused (`NotAllowedError`).
- **The relying party must name the app (Digital Asset Links).** As
  Android's provider does, sysd accepts a request only when the relying
  party id is a registrable domain name (no IP address, port or path) and
  `https://<rp id>/.well-known/assetlinks.json` has a statement with
  relation `delegate_permission/common.get_login_creds` or
  `delegate_permission/common.handle_all_urls` whose target is the
  caller's package with one of its signing certificates' SHA-256
  fingerprints. Otherwise the app gets `SecurityError`, and Windows is not
  asked.
- **The check is online, by sysd.** There is no offline source of truth:
  the relying party publishes the statement and changes it when it signs
  its app anew, and Android's provider reads it from the network as well.
- **The one network request, exactly** (an exception to ADR 0161's "no
  connections of its own", confirmed by the maintainer on 2026-12-06 and
  listed in docs/user/en/privacy.md and docs/user/he/privacy.md):
  - *When:* only while an app asks for a passkey (create or get) for the
    user, and only when no answer for that relying party is kept. Never
    in the background, at start, on a schedule or as a retry.
  - *What:* one HTTPS `GET https://<rp id>/.well-known/assetlinks.json`
    with WinHTTP, the user's proxy settings and the user agent `Andruna`;
    no body, no cookies, no query, no identifiers of the user, the PC,
    the app or the request. The relying party id is the one the app put
    in its own request. No redirects are followed, at most 256 KiB are
    read, each step times out after 10 s.
  - *Kept:* the answer for an hour and a failure for a minute, in sysd's
    memory only; nothing is written to disk.
  - *Nothing else:* the challenge, the client data, credential ids, the
    response of Windows and the user's choices never leave the PC through
    Andruna (Windows' WebAuthn API talks to a phone or security key on
    its own when the user picks one).
  The request tells the relying party's server that this PC is about to
  use its app's sign-in, which the app's sign-in itself tells it anyway.
- **FIDO2's older API** (`com.google.android.gms.fido.fido2`) is part of
  Google Play services, not of Android, and Andruna ships no Play
  services: it is not offered. Apps that use only it keep failing as on
  a phone without Play services.

## Consequences
- Apps that use Credential Manager for passkeys get real platform passkeys
  kept by Windows Hello, which the user also sees and removes in Windows'
  settings, and which websites of the same relying party can use in the
  PC's browsers.
- A relying party whose asset links do not name the app's signing
  certificate gets `SecurityError`, as on Android. A test relying party
  needs a source of asset links of its own; sysd's tests and the guest
  test give one to the passkey service, the shipped sysd always fetches.
- Statements that `include` another file are not followed, and the answer
  is kept in sysd's memory only (quality debt).
- The conditional UI (`PendingGetCredentialRequest`, autofill of passkeys
  in text fields) and `prepareGetCredential` are not offered.
