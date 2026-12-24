# Google services

Many apps use Google Play services for sign-in, push messages, licence checks
and location. Andruna offers three tiers. The user chooses; the default is
microG, with or without a Google account
([ADR 0182](../decisions/0182-microg-on-by-default.md)).

| Tier | What runs | Default | What works |
| --- | --- | --- | --- |
| 0: none | Nothing. `GoogleApiAvailability` reports the services missing, as on a device without them | Only when the user chooses "No Google services" | Apps that do not need Google services |
| 1: microG | microG (Apache-2.0), shipped with Andruna as a system package | On by default, without an account | Firebase Cloud Messaging, fused location; with an account also sign in with Google and Play licence checks |
| 2: Google's own services (experimental) | Google Play services, Google Services Framework and Play Store, downloaded by the user | Off | The Play Store, and apps that require Google's own services |

Never, in any tier: Play Integrity or SafetyNet attestation, Play Protect
certification, Play Billing, Widevine. They return Android's standard
"unavailable" results, and the management app explains why.

In every tier, the user may set an app as installed from Google Play in
the app's settings; this changes only what the platform reports as the
app's installer, never a licence check or Play Integrity result, and it
is the one exception to "no automatic reports"
([installer of record set by the user](06-compatibility-policy.md#installer-of-record-set-by-the-user),
[ADR 0174](../decisions/0174-installer-of-record-set-by-the-user.md)).

## The user's choice

- The management app's Google page offers "What runs now": microG
  (selected by default) or No Google services. It is kept in
  `system\google-tier.txt` and applied at once: the microG packages are
  shown to the system server (as at its start) or hidden (their processes
  stop and the system server forgets them, as at an uninstall).
- Signing in turns microG on; signing out removes the account and keeps
  the tier.
- Without an account microG contacts Google: the device check-in
  (`android.clients.google.com/checkin`) and, when an app registers for
  push messages, the push registration and connection
  (`android.clients.google.com/c2dm/register3`, `mtalk.google.com:5228`).
  ADR 0182 lists the fields; the privacy page and the installer's terms
  say so. Andruna itself adds no connection to Google.

## Account sign-in

- Google's own sign-in page in a WebView2 window with a private profile.
  Andruna never sees the password.
- The resulting master token is stored only by sysd, encrypted with DPAPI.
- Apps get scoped tokens through `AccountManager.getAuthToken`, issued by the
  account authenticator for the calling package, identified by sysd from the
  caller's AppContainer.
- One Google account in the first release; multiple accounts later.

## Tier 1: microG

- Shipped unmodified, signed by microG's key, installed as a privileged
  system package.
- microG requires the platform to present Google's public signing
  certificate on its behalf ("signature spoofing"). Andruna does this **only**
  for a package with microG's package name **and** microG's signing
  certificate, and documents it as a decided desktop adaptation in the
  [compatibility policy](06-compatibility-policy.md)
  ([ADR 0179](../decisions/0179-microg-signature-for-microg-only.md)). No other package can
  obtain it.
- microG updates ship with Andruna updates: the build fetches the release
  pinned in `microg.json` by version and SHA-256, and sysd installs it as
  system packages at its first start after an install or update
  ([ADR 0178](../decisions/0178-microg-fetched-pinned-and-installed.md)),
  shown to apps unless the user chose No Google services (ADR 0182).
- A user may have installed Google's own services as an ordinary app before
  microG was there. microG cannot be installed beside them, and they do not
  work without the permissions of a system image: the Google page says so
  and leads to their page. Once they are uninstalled, sysd installs microG
  at once.
- The management app says the same before and after such an install, with a
  way to the Google page: in the install dialog, for a file named
  `com.google.android.gms` or `com.google.android.gsf` that microG did not
  sign, and in the window for an app that stopped, when the user installed
  one of these. These are words only: the install goes on as for any app,
  and applications see no difference.

## Tier 2: Google's own services

- Enabled by the user in the management app's Google page, with a clear
  "experimental" label.
- Andruna does not distribute Google's apps. A setup wizard lets the user
  obtain them (download source to be decided, see
  [open questions](../open-questions.md)) or drop files they already have.
- Every file is verified before install: signed by Google, compatible with
  the CPU (x64 or arm64 variant), and with the API level Andruna presents.
  Anything else is refused with a reason.
- When tier 2 is on, microG is disabled; the two never run together.
- Uncertified device: a guided flow for Google's registration page for
  uncertified devices, using the device's real Android ID. Andruna never
  claims certification.
- Background updates by the Play Store run only while Andruna is running,
  on mains power and an unmetered network.

## Testing

- Tier 1: FCM delivery to a stopped app, sign-in, licence check against a
  test app with a known licence state; microG visible and announced with no
  account and no tier file (`crates/andruna-sysd/tests/microg_default.rs`);
  a capture of what microG sends with no account (quality debt).
- Tier 2: manual test protocol per release (sign-in, install a free app from
  the Play Store, update), since it depends on Google's servers.
