# 0179 - Google's public certificate presented for microG only

**Status:** proposed, 2026-12-06; the tier 0 note amended by ADR 0182

## Context
microG (ADR 0178) replaces Google Play services. Apps and Google's client
libraries check that `com.google.android.gms` (and, for licence checks,
`com.android.vending`) is signed by Google's certificate before they talk
to it, and microG checks the same about itself. microG is signed by its
own key, so it works only when the platform reports Google's public
certificate for it ("signature spoofing"). The compatibility policy listed
this as a proposed adaptation, deferred to phase 7. A general mechanism
(any app that asks gets any certificate) would let an app claim another
app's identity, so it is not acceptable.

## Decision
- The system server's `PackageManager` reports Google's public signing
  certificate (`CN=Android, OU=Android, O=Google Inc.`, SHA-256
  `f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83`) in
  `signatures` and `signingInfo` of `getPackageInfo` for a package only
  when both hold:
  - its name is `com.google.android.gms` or `com.android.vending`, and
  - sysd reports microG's certificate (SHA-256
    `9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165`,
    the `signer` of `microg.json`) as its only signer, from the package
    store's own verification of the APK.
- Nothing else is affected: another package, a package with those names
  signed by any other key, or a package signed by microG's key under
  another name gets its own signature. No permission or manifest entry
  can ask for it. Only Google's one public certificate is ever presented.
- The certificate is a constant in the system server
  (`MicrogSignature.java`); a host test checks its digest and subject,
  the rule, and that its microG digest equals the pin's.
- While Google services are off (tier 0) the packages are not presented
  at all (ADR 0178), so the rule has no effect then. Since ADR 0182 tier 0
  is only the user's choice; microG is on by default.

## Consequences
- microG works unmodified, and apps that verify Google Play services find
  them, at tier 1.
- The compatibility policy row states the rule; changing microG's key
  means changing the pin and this constant together.
- Play Integrity, SafetyNet and certification stay unavailable: the
  certificate makes no claim about the device.
