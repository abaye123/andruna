# 0091 - Android Keystore backed by the TPM

**Status:** accepted by the maintainer, 2026-12-01 (proposed 2026-12-01)

## Context
Apps keep their secrets with the Android Keystore: the framework's
AndroidKeyStore provider calls keystore2 (`IKeystoreService`,
`IKeystoreSecurityLevel`, `IKeystoreOperation`) with KeyMint's
parameters, and the keys live in secure hardware. Jetpack Security, Tink
and most banking and messaging apps wrap their data keys with an AES-GCM
key there. Andruna has no keystore yet. A PC's secure hardware is the TPM
2.0, reached through CNG's Microsoft Platform Crypto Provider (PCP). The
threat to cover is a copied disk or profile and ordinary programs of the
same user reading files; code running as administrator can defeat any of
this and is out of scope (04-security.md).

Measured on the reference laptop (Intel PTT, TPM 2.0 rev 1.59), through
`crates/andruna-keystore/tests/tpm.rs`: RSA-2048 key generation 0.07 to
3.2 s (varies per key), RSA-2048 signature 25 to 60 ms, OAEP decryption
61 ms; P-256 and P-384 generation about 0.3 s, signature 15 to 56 ms;
unwrapping the store key at start 0.1 s; the first creation of the
wrapping key 1.6 to 4.8 s. The PCP offers RSA-2048 only (3072, 4096 and
1024 refused), P-256 and P-384 (not P-521), PKCS#1 v1.5 signatures with
SHA-1 to SHA-512, PSS with SHA-1 to SHA-384 (salt = digest length), PKCS#1
and OAEP decryption with MGF1 over the OAEP digest, and no raw RSA.

## Decision
- **Where it runs.** The keystore is the crate `andruna-keystore`, used
  by sysd (`andruna-sysd::keystore`). The system server's keystore
  service implements the three keystore2 interfaces in Java and forwards
  each call with the calling app over the broker channel
  (`Call::Keystore`, the request encoding of `andruna_keystore::wire`).
  The namespace is the caller's package, which comes from the Binder uid,
  which sysd assigned from the process's AppContainer SID; never from the
  request. `KEY_ID` references and operation handles of another package
  are answered as unknown.
- **Private keys** (RSA, EC) are created persisted and non-exportable in
  the PCP when the TPM can serve every use the key's authorizations
  allow; otherwise (RSA sizes other than 2048, unpadded RSA, OAEP with a
  SHA-2 digest, whose MGF1 default is SHA-1 in the framework, PSS with
  SHA-512, P-521) in the Microsoft Software Key Storage Provider, whose
  keys are encrypted with the user's DPAPI keys. Without a usable TPM 2.0
  everything uses the software provider.
- **Secret keys** (AES 128/192/256 with ECB, CBC, CTR, GCM; HMAC with
  SHA-1 to SHA-512) are random bytes in the keystore's files. Every
  package's file is AES-256-GCM encrypted under a store key that is kept
  only wrapped (RSA-OAEP) by a per-user wrapping key in the TPM (or, as
  fallback, the software provider). A copied profile or disk does not
  decrypt elsewhere; a changed file is refused (`VALUE_CORRUPTED`).
- **Honest security levels.** A key in the TPM reports
  `TRUSTED_ENVIRONMENT` for its material (algorithm, size, curve, origin),
  so `KeyInfo.isInsideSecureHardware()` is true; every other key reports
  `SOFTWARE`. Authorizations that sysd enforces (purposes, digests,
  paddings, modes, validity, usage counts) are reported at the `KEYSTORE`
  level, as keystore2 does for its own enforcement. StrongBox is
  `HARDWARE_TYPE_UNAVAILABLE`.
- **Unfinished operations** end with the app's process. A package has at
  most 32; one more takes the place of the one unused for the longest, when
  that is 5 s or more, and is otherwise `BACKEND_BUSY`, which the framework
  tries again or tells the app (`BackendBusyException`).
- **No attestation.** A generation with an attestation challenge or an
  attestation key fails with `ATTESTATION_KEYS_NOT_PROVISIONED`.
  Certificates are self-signed with the key, or unsigned when the key
  cannot sign (KeyMint's behavior without an attestation key), and carry
  no attestation extension. No Google-rooted chain is ever produced.
- **Unavailable protections are refused, not faked.** Rollback
  resistance, per-boot limits, trusted presence, early-boot keys and
  similar tags fail at generation (`UNSUPPORTED_TAG` and KeyMint's
  specific codes). Keys that need user authentication are created but
  fail at use with `KEY_USER_NOT_AUTHENTICATED` until Windows Hello is
  connected (phase 6). `UNLOCKED_DEVICE_REQUIRED` keys fail while the
  Windows session is locked. Public-key operations are done by the
  framework, as with KeyMint.
- **Lost hardware.** If the store key cannot be unwrapped any more (TPM
  cleared, profile on another PC), sysd moves the keystore aside and
  starts an empty one; apps see their keys gone, as after a reset of a
  phone's secure hardware.
- **Diagnostics** show whether keys are in the TPM or protected by DPAPI,
  and why (`diagnostics\data-protection.txt`, the manager's Diagnostics
  page).

## Consequences
- Apps get working, persistent Android Keystore keys whose private parts
  never leave the TPM; tests run on the real providers
  (`crates/andruna-keystore/tests`; the TPM test is skipped with a message
  where there is none).
- Another program of the same user cannot read the keys from disk, but
  it can ask the PCP to use a TPM key or ask DPAPI to unwrap, because
  Windows binds both to the user, not to the program. The keystore raises
  the bar against copying and casual theft; it is not a defense against
  malware running as the user or as administrator.
- Application-visible: the security level of TPM keys and the absence of
  attestation (compatibility policy table).
- Keys outlive the files unless removed: uninstalling Andruna with
  "remove data" also deletes the user's keystore keys from both providers
  (`andruna-sysd --remove-keystore-keys`); keeping the data keeps them,
  so the keystore opens again after a reinstall.
- Not done: the Java service in the system server (the framework build,
  ADR 0051; what it needs is in docs/plan/phase4/keystore.md), ECDH
  (`AGREE_KEY`), wrapped-key import, grants between apps, 3DES, P-224.
