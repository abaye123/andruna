# 0169 - Windows Hello for BiometricPrompt, KeyguardManager and keys bound to the user

**Status:** proposed, 2026-12-04

## Context
Apps ask `BiometricManager.canAuthenticate` whether the user can be
verified, show `BiometricPrompt` (framework or androidx) to sign the user
in or to unlock a `CryptoObject`, check `KeyguardManager.isDeviceSecure`,
and generate keystore keys with `setUserAuthenticationRequired`. Until now
Andruna had no `auth` service (BiometricManager failed), `isDeviceSecure`
was false (ADR 0137) and the keystore refused every key bound to the
user's authentication. The PC's real equivalent is Windows Hello: a PIN,
and on many PCs a face or fingerprint sensor, verified by Windows' own
dialog (`UserConsentVerifier`).

## Decision
- **The verifier is Windows Hello, in sysd.** The system server asks sysd
  over the broker channel (`HELLO_STATUS`, `HELLO_VERIFY`, `HELLO_CANCEL`).
  sysd asks `UserConsentVerifier.CheckAvailabilityAsync`, the biometric
  framework's sensors and the user's enrolled factors, and shows the
  dialog with `IUserConsentVerifierInterop::RequestVerificationForWindowAsync`
  owned by the app's task window. sysd never answers for the user.
- **Strength.** A Windows Hello PIN is the device credential. Windows
  Hello's face and fingerprint are reported as `BIOMETRIC_WEAK`, never
  `BIOMETRIC_STRONG`: Windows' dialog always offers the PIN and its
  result does not say which factor was used, so no result is a strong
  biometric. `canAuthenticate(BIOMETRIC_STRONG)` is
  `BIOMETRIC_ERROR_NO_HARDWARE`; with `DEVICE_CREDENTIAL` it succeeds when
  a PIN is set up. Without a PIN everything is `NONE_ENROLLED` (or
  `NO_HARDWARE` for biometrics without a sensor); policy, busy or an
  unanswered Windows is `HW_UNAVAILABLE`.
- **Results.** Verified: `onAuthenticationSucceeded`, with result type
  device credential when the app allowed it, else biometric. The user
  closes the dialog: `ERROR_USER_CANCELED`; the app cancels:
  `ERROR_CANCELED`; too many tries: `ERROR_LOCKOUT`; an app with no window
  on the desktop: `ERROR_CANCELED`. Nothing else is a success.
- **`isDeviceSecure`** is true while Windows Hello can verify the user
  (amends ADR 0137).
- **Keys bound to the user.** The user's secure id (the gatekeeper's root
  SID) is a random id kept by sysd's keystore, served by an
  `IGateKeeperService` only while Windows Hello is available (else 0, so
  generation fails as on a device without a lock screen credential).
  `gatekeeper_aidl` is compiled into framework.jar for this. A
  verification records its time in the keystore: keys with an
  authentication timeout are usable for that long. A key for every use
  gets a challenge per operation (`operationChallenge`); the operation runs
  only after a verification for that challenge by the same package. Keys
  only a strong biometric may unlock (`USER_AUTH_TYPE` without the
  password bit) are refused, and `getAuthenticatorIds` is empty, so the
  framework refuses to make them, as on a device without a strong sensor.

## Consequences
- Banking, password manager and notes apps that gate on a biometric or on
  a secure device work with the PC's Windows Hello, through Windows' own
  dialog over the app's window.
- An app that asks for a biometric only may get a user who typed the PIN
  in Windows' dialog: Windows does not let the dialog exclude the PIN
  (quality debt).
- Verification times live in sysd's memory: after sysd restarts the user
  is verified again. Keys survive.
- The prompt's negative button text and the `BiometricManager.Strings`
  labels are not shown or served; Windows' dialog has its own Cancel.
- `IWindowManager.isKeyguardSecure` is not answered yet (answered since
  the amendment below).

## Amendment, 2026-12-06: the gaps apps hit
- **`KeyguardManager.isKeyguardSecure`** (`IWindowManager.isKeyguardSecure`)
  is answered as `isDeviceSecure`.
- **`createConfirmDeviceCredentialIntent`.** Andruna has no Settings app:
  the system server answers `ACTION_CONFIRM_DEVICE_CREDENTIAL` (and its
  per-user form) itself. It pauses the app's activity, shows Windows
  Hello's dialog over the app's window with the intent's title and
  description, and returns `RESULT_OK` only when Windows verified the user
  (the verification is recorded in the keystore, so keys with a timeout
  become usable), else `RESULT_CANCELED`; then the activity resumes.
- **Keys invalidated when the credential goes.** Android invalidates every
  key bound to the user's authentication when the lock screen credential
  is removed. Andruna does the same when the Windows Hello PIN is removed:
  when Windows reports Windows Hello as not set up and confirms through a
  second question (`KeyCredentialManager.IsSupportedAsync`) that no Windows
  Hello credential is left, sysd's keystore replaces the user's secure id
  by a new random one and forgets the last verification. Keys bound to the
  old id fail with `KEY_PERMANENTLY_INVALIDATED`, which the app sees as
  `KeyPermanentlyInvalidatedException`, also after a new PIN is set up.
  A busy, policy-disabled or silent Windows Hello keeps the id, and the
  system server keeps the last id it got while sysd does not answer, so a
  passing state never costs the user's keys.
- **Not invalidated:** enrolling or removing a face or fingerprint. Andruna
  offers no `BIOMETRIC_STRONG`, so no key is bound to the enrolled
  biometrics (`setInvalidatedByBiometricEnrollment` has nothing to act
  on); keys bound to the device credential survive, as on Android.
- **CryptoObject.** `BiometricPrompt` unlocks a `Cipher`, a `Signature` or
  a `Mac` of a key for every use (`setUserAuthenticationParameters(0, ...)`)
  through the operation's challenge, with `BIOMETRIC_STRONG |
  DEVICE_CREDENTIAL` as apps ask; a key with a timeout and
  `AUTH_DEVICE_CREDENTIAL` is usable for its timeout after any
  verification. Tests: `crates/andruna-keystore/tests/keystore.rs`,
  `crates/andruna-sysd/tests/hello.rs` and the guest test
  `crates/andruna-sysd/tests/hello_app.rs` (`tests/hello-app`), whose
  prompts for a person run with `ANDRUNA_HELLO_HUMAN=1`.
