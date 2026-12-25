//! The keystore on the real software provider (Microsoft Software Key
//! Storage Provider): every algorithm the framework's AndroidKeyStore
//! provider uses, authorization checks with KeyMint's error codes,
//! namespaces, persistence and tamper detection. `tests/tpm.rs` repeats
//! the private-key parts on the TPM.

mod common;

use andruna_keystore::cert::Public;
use andruna_keystore::cng::{self, Hash};
use andruna_keystore::keystore::{MAX_OPS_PER_NAMESPACE, authenticator};
use andruna_keystore::params::{
    algorithm, block_mode, digest, ec_curve, error, padding, purpose, security_level, tag,
};
use andruna_keystore::wire::{self, Request, Response};
use andruna_keystore::{BackendInfo, Choice, KeyParam, KeyRef, pad};
use common::*;

const A: &str = "org.example.alpha";
const B: &str = "org.example.beta";

fn alias(a: &str) -> KeyRef {
    KeyRef::Alias(a.into())
}

fn aes_params(bits: i32, mode: i32, pad_mode: i32) -> Vec<KeyParam> {
    let mut p = vec![
        int(tag::ALGORITHM, algorithm::AES),
        int(tag::KEY_SIZE, bits),
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::PURPOSE, purpose::DECRYPT),
        int(tag::BLOCK_MODE, mode),
        int(tag::PADDING, pad_mode),
        KeyParam::flag(tag::NO_AUTH_REQUIRED),
    ];
    if mode == block_mode::GCM {
        p.push(int(tag::MIN_MAC_LENGTH, 128));
    }
    p
}

#[test]
fn software_backend_is_reported() {
    let t = open("info", Choice::Software).unwrap();
    match t.ks().info() {
        BackendInfo::Software { reason } => assert!(!reason.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn aes_gcm_as_the_framework_uses_it() {
    let t = open("gcm", Choice::Software).unwrap();
    let ks = t.ks();
    let m = ks
        .generate(
            A,
            "master",
            &aes_params(256, block_mode::GCM, padding::NONE),
            false,
        )
        .unwrap();
    assert_eq!(m.level, security_level::SOFTWARE);
    assert!(m.cert.is_none());
    assert_eq!(origin_level(&m), security_level::SOFTWARE);
    // The framework uses the key id after loading the key.
    let key = KeyRef::Id(m.id);
    let enc = [
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::BLOCK_MODE, block_mode::GCM),
        int(tag::PADDING, padding::NONE),
        int(tag::MAC_LENGTH, 128),
    ];
    let s = ks.begin(A, &key, &enc).unwrap();
    let nonce = s.params[0].clone();
    assert_eq!(nonce.tag, tag::NONCE);
    ks.update_aad(A, s.op, b"header").unwrap();
    let mut ct = ks.update(A, s.op, b"hello ").unwrap();
    ct.extend(ks.finish(A, s.op, b"world", None).unwrap());
    assert_eq!(ct.len(), 11 + 16);
    // The handle is gone after finish.
    assert_eq!(
        ks.update(A, s.op, b"x").unwrap_err().code,
        error::INVALID_OPERATION_HANDLE
    );

    let mut dec = vec![
        int(tag::PURPOSE, purpose::DECRYPT),
        int(tag::BLOCK_MODE, block_mode::GCM),
        int(tag::PADDING, padding::NONE),
        int(tag::MAC_LENGTH, 128),
    ];
    // Decryption without the nonce.
    assert_eq!(
        ks.begin(A, &key, &dec).unwrap_err().code,
        error::MISSING_NONCE
    );
    dec.push(nonce);
    let s = ks.begin(A, &key, &dec).unwrap();
    ks.update_aad(A, s.op, b"header").unwrap();
    let pt = ks.finish(A, s.op, &ct, None).unwrap();
    assert_eq!(pt, b"hello world");
    // A changed byte or other associated data fails the tag.
    let mut bad = ct.clone();
    bad[0] ^= 1;
    let s = ks.begin(A, &key, &dec).unwrap();
    ks.update_aad(A, s.op, b"header").unwrap();
    assert_eq!(
        ks.finish(A, s.op, &bad, None).unwrap_err().code,
        error::VERIFICATION_FAILED
    );
    let s = ks.begin(A, &key, &dec).unwrap();
    assert_eq!(
        ks.finish(A, s.op, &ct, None).unwrap_err().code,
        error::VERIFICATION_FAILED
    );
    // A caller nonce for encryption needs CALLER_NONCE on the key.
    let mut with_nonce = enc.to_vec();
    with_nonce.push(KeyParam::bytes(tag::NONCE, [0u8; 12]));
    assert_eq!(
        ks.begin(A, &key, &with_nonce).unwrap_err().code,
        error::CALLER_NONCE_PROHIBITED
    );
    // MAC length below the key's minimum.
    let short = [
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::BLOCK_MODE, block_mode::GCM),
        int(tag::MAC_LENGTH, 96),
    ];
    assert_eq!(
        ks.begin(A, &key, &short).unwrap_err().code,
        error::INVALID_MAC_LENGTH
    );
    // A block mode the key does not authorize.
    let cbc = [
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::BLOCK_MODE, block_mode::CBC),
    ];
    assert_eq!(
        ks.begin(A, &key, &cbc).unwrap_err().code,
        error::INCOMPATIBLE_BLOCK_MODE
    );
}

#[test]
fn aes_cbc_ctr_ecb() {
    let t = open("aes-modes", Choice::Software).unwrap();
    let ks = t.ks();
    for (mode, pad_mode, len) in [
        (block_mode::CBC, padding::PKCS7, 37usize),
        (block_mode::CBC, padding::NONE, 32),
        (block_mode::CTR, padding::NONE, 41),
        (block_mode::ECB, padding::PKCS7, 5),
    ] {
        let name = format!("k{mode}-{pad_mode}");
        ks.generate(A, &name, &aes_params(128, mode, pad_mode), false)
            .unwrap();
        let data: Vec<u8> = (0..len as u8).collect();
        let p = |purp| {
            vec![
                int(tag::PURPOSE, purp),
                int(tag::BLOCK_MODE, mode),
                int(tag::PADDING, pad_mode),
            ]
        };
        let (ct, out) = run(ks, A, &alias(&name), &p(purpose::ENCRYPT), &data, None).unwrap();
        assert_ne!(ct[..len.min(ct.len())], data[..]);
        let mut dp = p(purpose::DECRYPT);
        dp.extend(out);
        let (pt, _) = run(ks, A, &alias(&name), &dp, &ct, None).unwrap();
        assert_eq!(pt, data, "mode {mode} padding {pad_mode}");
    }
    // Unpadded CBC needs whole blocks.
    let p = [
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::BLOCK_MODE, block_mode::CBC),
        int(tag::PADDING, padding::NONE),
    ];
    assert_eq!(
        run(ks, A, &alias("k2-1"), &p, &[1, 2, 3], None)
            .unwrap_err()
            .code,
        error::INVALID_INPUT_LENGTH
    );
    // CTR against an independent computation: AES-ECB of the counters.
    let key = cng::random(16).unwrap();
    let mut params = aes_params(128, block_mode::CTR, padding::NONE);
    params.push(KeyParam::flag(tag::CALLER_NONCE));
    params.retain(|p| p.tag != tag::KEY_SIZE);
    ks.import(A, "ctr", &params, &key, false).unwrap();
    let iv = [0xFFu8; 16];
    let enc = [
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::BLOCK_MODE, block_mode::CTR),
        KeyParam::bytes(tag::NONCE, iv),
    ];
    let (ct, _) = run(ks, A, &alias("ctr"), &enc, &[0u8; 32], None).unwrap();
    let mut ctrs = iv.to_vec();
    ctrs.extend_from_slice(&[0u8; 16]); // the counter wraps to zero
    assert_eq!(ct, cng::aes_ecb(&key, &ctrs, true).unwrap());
}

#[test]
fn hmac_sign_and_verify() {
    let t = open("hmac", Choice::Software).unwrap();
    let ks = t.ks();
    let key = b"0123456789abcdef0123456789abcdef".to_vec();
    let params = vec![
        int(tag::ALGORITHM, algorithm::HMAC),
        int(tag::PURPOSE, purpose::SIGN),
        int(tag::PURPOSE, purpose::VERIFY),
        int(tag::DIGEST, digest::SHA_2_256),
        int(tag::MIN_MAC_LENGTH, 128),
        KeyParam::flag(tag::NO_AUTH_REQUIRED),
    ];
    ks.import(A, "mac", &params, &key, false).unwrap();
    let sign = [
        int(tag::PURPOSE, purpose::SIGN),
        int(tag::DIGEST, digest::SHA_2_256),
        int(tag::MAC_LENGTH, 256),
    ];
    let (mac, _) = run(ks, A, &alias("mac"), &sign, b"message", None).unwrap();
    let mut h = cng::Hasher::hmac(Hash::Sha256, &key).unwrap();
    h.update(b"message").unwrap();
    assert_eq!(mac, h.finish().unwrap());
    let verify = [
        int(tag::PURPOSE, purpose::VERIFY),
        int(tag::DIGEST, digest::SHA_2_256),
    ];
    run(ks, A, &alias("mac"), &verify, b"message", Some(&mac)).unwrap();
    // A truncated MAC down to the minimum verifies; shorter does not.
    run(ks, A, &alias("mac"), &verify, b"message", Some(&mac[..16])).unwrap();
    assert_eq!(
        run(ks, A, &alias("mac"), &verify, b"message", Some(&mac[..8]))
            .unwrap_err()
            .code,
        error::INVALID_MAC_LENGTH
    );
    assert_eq!(
        run(ks, A, &alias("mac"), &verify, b"other", Some(&mac))
            .unwrap_err()
            .code,
        error::VERIFICATION_FAILED
    );
    let short = [int(tag::PURPOSE, purpose::SIGN), int(tag::MAC_LENGTH, 64)];
    assert_eq!(
        ks.begin(A, &alias("mac"), &short).unwrap_err().code,
        error::INVALID_MAC_LENGTH
    );
    // Generation checks.
    let mut no_min = params.clone();
    no_min.retain(|p| p.tag != tag::MIN_MAC_LENGTH);
    no_min.push(int(tag::KEY_SIZE, 256));
    assert_eq!(
        ks.generate(A, "x", &no_min, false).unwrap_err().code,
        error::MISSING_MIN_MAC_LENGTH
    );
}

fn rsa_params(bits: i32, extra: &[KeyParam]) -> Vec<KeyParam> {
    let mut p = vec![
        int(tag::ALGORITHM, algorithm::RSA),
        int(tag::KEY_SIZE, bits),
        KeyParam::long(tag::RSA_PUBLIC_EXPONENT, 65537),
        KeyParam::flag(tag::NO_AUTH_REQUIRED),
        KeyParam::bytes(tag::CERTIFICATE_SERIAL, [1]),
        KeyParam::long(tag::CERTIFICATE_NOT_BEFORE, 0),
        KeyParam::long(tag::CERTIFICATE_NOT_AFTER, 2_461_449_600_000),
    ];
    p.extend_from_slice(extra);
    p
}

#[test]
fn rsa_sign_and_decrypt_in_the_software_provider() {
    let t = open("rsa", Choice::Software).unwrap();
    let ks = t.ks();
    let m = ks
        .generate(
            A,
            "rsa",
            &rsa_params(
                2048,
                &[
                    int(tag::PURPOSE, purpose::SIGN),
                    int(tag::PURPOSE, purpose::VERIFY),
                    int(tag::PURPOSE, purpose::DECRYPT),
                    int(tag::PURPOSE, purpose::ENCRYPT),
                    int(tag::DIGEST, digest::SHA_2_256),
                    int(tag::DIGEST, digest::SHA1),
                    int(tag::DIGEST, digest::NONE),
                    int(tag::PADDING, padding::RSA_PKCS1_1_5_SIGN),
                    int(tag::PADDING, padding::RSA_PSS),
                    int(tag::PADDING, padding::RSA_OAEP),
                    int(tag::PADDING, padding::RSA_PKCS1_1_5_ENCRYPT),
                    int(tag::PADDING, padding::NONE),
                ],
            ),
            false,
        )
        .unwrap();
    assert_eq!(m.level, security_level::SOFTWARE);
    assert!(cert_is_self_signed(&m));
    assert!(has(&m, tag::CREATION_DATETIME) && !has(&m, tag::CERTIFICATE_SERIAL));
    let public = public_of(&m);
    for pad_mode in [padding::RSA_PKCS1_1_5_SIGN, padding::RSA_PSS] {
        let p = [
            int(tag::PURPOSE, purpose::SIGN),
            int(tag::DIGEST, digest::SHA_2_256),
            int(tag::PADDING, pad_mode),
        ];
        let (sig, _) = run(ks, A, &alias("rsa"), &p, b"data to sign", None).unwrap();
        assert!(verify(
            &public,
            pad_mode,
            Hash::Sha256,
            b"data to sign",
            &sig
        ));
        assert!(!verify(
            &public,
            pad_mode,
            Hash::Sha256,
            b"other data",
            &sig
        ));
    }
    let Public::Rsa { modulus, exponent } = &public else {
        panic!()
    };
    // OAEP with SHA-256 and MGF1 with SHA-1: the framework's default.
    let em = pad::oaep_encode(Hash::Sha256, Hash::Sha1, b"wrapped key", 256).unwrap();
    let ct = cng::rsa_public_raw(modulus, exponent, &em).unwrap();
    let p = [
        int(tag::PURPOSE, purpose::DECRYPT),
        int(tag::DIGEST, digest::SHA_2_256),
        int(tag::PADDING, padding::RSA_OAEP),
    ];
    let (pt, _) = run(ks, A, &alias("rsa"), &p, &ct, None).unwrap();
    assert_eq!(pt, b"wrapped key");
    let em = pad::pkcs1_encrypt_encode(b"legacy", 256).unwrap();
    let ct = cng::rsa_public_raw(modulus, exponent, &em).unwrap();
    let p = [
        int(tag::PURPOSE, purpose::DECRYPT),
        int(tag::PADDING, padding::RSA_PKCS1_1_5_ENCRYPT),
    ];
    let (pt, _) = run(ks, A, &alias("rsa"), &p, &ct, None).unwrap();
    assert_eq!(pt, b"legacy");
    // A damaged ciphertext reports bad padding.
    let mut bad = ct.clone();
    bad[10] ^= 0xFF;
    assert_eq!(
        run(ks, A, &alias("rsa"), &p, &bad, None).unwrap_err().code,
        error::INVALID_ARGUMENT
    );
    // Public-key operations belong to the framework, as with KeyMint.
    let p = [
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::PADDING, padding::RSA_OAEP),
        int(tag::DIGEST, digest::SHA_2_256),
    ];
    assert_eq!(
        ks.begin(A, &alias("rsa"), &p).unwrap_err().code,
        error::UNSUPPORTED_PURPOSE
    );
    // Unpadded signing (software keys only).
    let p = [
        int(tag::PURPOSE, purpose::SIGN),
        int(tag::DIGEST, digest::NONE),
        int(tag::PADDING, padding::NONE),
    ];
    let (raw, _) = run(ks, A, &alias("rsa"), &p, &[5u8; 20], None).unwrap();
    let back = cng::rsa_public_raw(modulus, exponent, &raw).unwrap();
    assert!(back[..236].iter().all(|&b| b == 0) && back[236..] == [5u8; 20]);
    // A digest the key does not authorize.
    let p = [
        int(tag::PURPOSE, purpose::SIGN),
        int(tag::DIGEST, digest::SHA_2_512),
        int(tag::PADDING, padding::RSA_PSS),
    ];
    assert_eq!(
        ks.begin(A, &alias("rsa"), &p).unwrap_err().code,
        error::INCOMPATIBLE_DIGEST
    );
}

#[test]
fn ec_keys_and_import() {
    let t = open("ec", Choice::Software).unwrap();
    let ks = t.ks();
    for (curve, size) in [
        (ec_curve::P_256, 256),
        (ec_curve::P_384, 384),
        (ec_curve::P_521, 521),
    ] {
        let name = format!("ec{size}");
        let m = ks
            .generate(
                A,
                &name,
                &[
                    int(tag::ALGORITHM, algorithm::EC),
                    int(tag::EC_CURVE, curve),
                    int(tag::PURPOSE, purpose::SIGN),
                    int(tag::DIGEST, digest::SHA_2_256),
                    int(tag::DIGEST, digest::NONE),
                    KeyParam::flag(tag::NO_AUTH_REQUIRED),
                ],
                false,
            )
            .unwrap();
        assert!(cert_is_self_signed(&m), "{name}");
        assert!(has(&m, tag::KEY_SIZE));
        let p = [
            int(tag::PURPOSE, purpose::SIGN),
            int(tag::DIGEST, digest::SHA_2_256),
        ];
        let (sig, _) = run(ks, A, &alias(&name), &p, b"payload", None).unwrap();
        assert!(
            verify(&public_of(&m), 0, Hash::Sha256, b"payload", &sig),
            "{name}"
        );
    }
    // A verify-only key gets an unsigned certificate.
    let m = ks
        .generate(
            A,
            "verify-only",
            &[
                int(tag::ALGORITHM, algorithm::EC),
                int(tag::KEY_SIZE, 256),
                int(tag::PURPOSE, purpose::VERIFY),
                int(tag::DIGEST, digest::SHA_2_256),
            ],
            false,
        )
        .unwrap();
    assert!(!cert_is_self_signed(&m));
    // Unsupported curves and purposes.
    let p224 = [
        int(tag::ALGORITHM, algorithm::EC),
        int(tag::EC_CURVE, ec_curve::P_224),
        int(tag::PURPOSE, purpose::SIGN),
    ];
    assert_eq!(
        ks.generate(A, "x", &p224, false).unwrap_err().code,
        error::UNSUPPORTED_EC_CURVE
    );
    let agree = [
        int(tag::ALGORITHM, algorithm::EC),
        int(tag::EC_CURVE, ec_curve::P_256),
        int(tag::PURPOSE, purpose::AGREE_KEY),
    ];
    assert_eq!(
        ks.generate(A, "x", &agree, false).unwrap_err().code,
        error::UNSUPPORTED_PURPOSE
    );
}

/// A PKCS #8 P-256 key (the key pair of RFC 6979, A.2.5), imported and
/// used.
#[test]
fn import_pkcs8_ec() {
    use andruna_keystore::der;
    let t = open("import", Choice::Software).unwrap();
    let ks = t.ks();
    let d = hexv("C9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721");
    let x = hexv("60FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB6");
    let y = hexv("7903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299");
    let mut point = vec![4u8];
    point.extend_from_slice(&x);
    point.extend_from_slice(&y);
    let ec_key = der::seq(&[
        &der::small_uint(1),
        &der::octet_string(&d),
        &der::explicit(1, &der::bit_string(&point)),
    ]);
    let pkcs8 = der::seq(&[
        &der::small_uint(0),
        &der::seq(&[&der::oid(der::OID_EC_PUBLIC_KEY), &der::oid(der::OID_P256)]),
        &der::octet_string(&ec_key),
    ]);
    let m = ks
        .import(
            A,
            "imported-ec",
            &[
                int(tag::ALGORITHM, algorithm::EC),
                int(tag::PURPOSE, purpose::SIGN),
                int(tag::DIGEST, digest::SHA_2_256),
            ],
            &pkcs8,
            false,
        )
        .unwrap();
    assert_eq!(
        public_of(&m),
        Public::Ec {
            curve: cng::Curve::P256,
            x: x.clone(),
            y: y.clone()
        }
    );
    let origin = m
        .authorizations
        .iter()
        .find(|(_, p)| p.tag == tag::ORIGIN)
        .unwrap();
    assert_eq!(origin.1, KeyParam::int(tag::ORIGIN, 2));
    let p = [
        int(tag::PURPOSE, purpose::SIGN),
        int(tag::DIGEST, digest::SHA_2_256),
    ];
    let (sig, _) = run(ks, A, &alias("imported-ec"), &p, b"sample", None).unwrap();
    assert!(verify(&public_of(&m), 0, Hash::Sha256, b"sample", &sig));
    // Not PKCS#8.
    assert_eq!(
        ks.import(
            A,
            "bad",
            &[int(tag::ALGORITHM, algorithm::RSA)],
            b"junk",
            false
        )
        .unwrap_err()
        .code,
        error::UNSUPPORTED_KEY_FORMAT
    );
}

fn hexv(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn namespaces_are_separate() {
    let t = open("ns", Choice::Software).unwrap();
    let ks = t.ks();
    let m = ks
        .generate(
            A,
            "secret",
            &aes_params(256, block_mode::GCM, padding::NONE),
            false,
        )
        .unwrap();
    // B sees neither the alias nor the id.
    assert_eq!(
        ks.get(B, &alias("secret")).unwrap_err().code,
        error::KEY_NOT_FOUND
    );
    assert_eq!(
        ks.get(B, &KeyRef::Id(m.id)).unwrap_err().code,
        error::KEY_NOT_FOUND
    );
    assert!(ks.list(B, None).unwrap().is_empty());
    assert_eq!(
        ks.delete(B, &alias("secret")).unwrap_err().code,
        error::KEY_NOT_FOUND
    );
    // B cannot drive A's operation.
    let s = ks
        .begin(
            A,
            &alias("secret"),
            &[
                int(tag::PURPOSE, purpose::ENCRYPT),
                int(tag::BLOCK_MODE, block_mode::GCM),
                int(tag::MAC_LENGTH, 128),
            ],
        )
        .unwrap();
    assert_eq!(
        ks.update(B, s.op, b"x").unwrap_err().code,
        error::INVALID_OPERATION_HANDLE
    );
    assert_eq!(
        ks.abort(B, s.op).unwrap_err().code,
        error::INVALID_OPERATION_HANDLE
    );
    ks.abort(A, s.op).unwrap();
    // Same alias in B is a different key.
    ks.generate(
        B,
        "secret",
        &aes_params(128, block_mode::CBC, padding::PKCS7),
        false,
    )
    .unwrap();
    assert_ne!(ks.get(B, &alias("secret")).unwrap().id, m.id);
    assert_eq!(ks.list(A, None).unwrap(), vec!["secret".to_string()]);
    // Uninstall clears the namespace.
    ks.clear_namespace(A).unwrap();
    assert!(ks.list(A, None).unwrap().is_empty());
    assert_eq!(ks.count(B).unwrap(), 1);
}

#[test]
fn entries_persist_and_tampering_is_detected() {
    let mut t = open("persist", Choice::Software).unwrap();
    let ec = t
        .ks()
        .generate(
            A,
            "ec",
            &[
                int(tag::ALGORITHM, algorithm::EC),
                int(tag::EC_CURVE, ec_curve::P_256),
                int(tag::PURPOSE, purpose::SIGN),
                int(tag::DIGEST, digest::SHA_2_256),
            ],
            false,
        )
        .unwrap();
    t.ks()
        .generate(
            A,
            "aes",
            &aes_params(256, block_mode::CBC, padding::PKCS7),
            false,
        )
        .unwrap();
    let p = [
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::BLOCK_MODE, block_mode::CBC),
        int(tag::PADDING, padding::PKCS7),
    ];
    let (ct, iv) = run(t.ks(), A, &alias("aes"), &p, b"kept across restarts", None).unwrap();
    t.reopen(Choice::Software);
    let ks = t.ks();
    assert_eq!(
        ks.list(A, None).unwrap(),
        vec!["aes".to_string(), "ec".to_string()]
    );
    assert_eq!(ks.get(A, &alias("ec")).unwrap(), ec);
    let mut d = vec![
        int(tag::PURPOSE, purpose::DECRYPT),
        int(tag::BLOCK_MODE, block_mode::CBC),
        int(tag::PADDING, padding::PKCS7),
    ];
    d.extend(iv);
    assert_eq!(
        run(ks, A, &alias("aes"), &d, &ct, None).unwrap().0,
        b"kept across restarts"
    );
    let s = ks
        .begin(
            A,
            &KeyRef::Id(ec.id),
            &[
                int(tag::PURPOSE, purpose::SIGN),
                int(tag::DIGEST, digest::SHA_2_256),
            ],
        )
        .unwrap();
    let sig = ks.finish(A, s.op, b"m", None).unwrap();
    assert!(verify(&public_of(&ec), 0, Hash::Sha256, b"m", &sig));
    // The namespace file holds no readable alias or key bytes.
    let files: Vec<_> = std::fs::read_dir(&t.dir)
        .unwrap()
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "ns"))
        .collect();
    assert_eq!(files.len(), 1);
    let path = files[0].path();
    let bytes = std::fs::read(&path).unwrap();
    assert!(!bytes.windows(3).any(|w| w == b"aes"));
    // One changed byte: the file is refused.
    let mut changed = bytes.clone();
    let i = changed.len() / 2;
    changed[i] ^= 1;
    std::fs::write(&path, &changed).unwrap();
    t.reopen(Choice::Software);
    assert_eq!(
        t.ks().list(A, None).unwrap_err().code,
        error::VALUE_CORRUPTED
    );
    std::fs::write(&path, &bytes).unwrap();
    t.reopen(Choice::Software);
    assert_eq!(t.ks().count(A).unwrap(), 2);
}

#[test]
fn deleting_a_key_deletes_the_provider_key() {
    let t = open("delete", Choice::Software).unwrap();
    let ks = t.ks();
    ks.generate(
        A,
        "ec",
        &[
            int(tag::ALGORITHM, algorithm::EC),
            int(tag::EC_CURVE, ec_curve::P_256),
            int(tag::PURPOSE, purpose::SIGN),
            int(tag::DIGEST, digest::SHA_2_256),
        ],
        false,
    )
    .unwrap();
    let before = provider_key_names(&t.dir);
    assert_eq!(before.len(), 1);
    ks.delete(A, &alias("ec")).unwrap();
    let sw = cng::Provider::open(cng::ProviderKind::Software).unwrap();
    assert!(sw.open_key(&before[0]).err().unwrap().is_missing_key());
    assert_eq!(
        ks.get(A, &alias("ec")).unwrap_err().code,
        error::KEY_NOT_FOUND
    );
}

/// Names of the provider keys the keystore created (from a fresh load).
fn provider_key_names(dir: &std::path::Path) -> Vec<String> {
    // The names are inside the encrypted namespace file.
    let key = andruna_keystore::backend::open(dir, Choice::Software).unwrap();
    let store = andruna_keystore::store::Store::new(dir, key.store_key);
    store
        .load(A)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.material {
            Some(andruna_keystore::store::Material::Cng { name, .. }) => Some(name),
            _ => None,
        })
        .collect()
}

#[test]
fn refused_parameters_and_limits() {
    let t = open("limits", Choice::Software).unwrap();
    let ks = t.ks();
    // No attestation, ever.
    let mut p = rsa_params(2048, &[int(tag::PURPOSE, purpose::SIGN)]);
    p.push(KeyParam::bytes(
        tag::ATTESTATION_CHALLENGE,
        b"challenge".to_vec(),
    ));
    assert_eq!(
        ks.generate(A, "att", &p, false).unwrap_err().code,
        error::ATTESTATION_KEYS_NOT_PROVISIONED
    );
    assert_eq!(
        ks.generate(
            A,
            "att",
            &aes_params(128, block_mode::GCM, padding::NONE),
            true
        )
        .unwrap_err()
        .code,
        error::ATTESTATION_KEYS_NOT_PROVISIONED
    );
    let mut rr = aes_params(128, block_mode::CBC, padding::PKCS7);
    rr.push(KeyParam::flag(tag::ROLLBACK_RESISTANCE));
    assert_eq!(
        ks.generate(A, "rr", &rr, false).unwrap_err().code,
        error::ROLLBACK_RESISTANCE_UNAVAILABLE
    );
    // A key bound to a secure user id that is not the user's: no
    // verification can unlock it.
    let mut auth = aes_params(128, block_mode::CBC, padding::PKCS7);
    auth.retain(|p| p.tag != tag::NO_AUTH_REQUIRED);
    auth.push(KeyParam::long(tag::USER_SECURE_ID, 42));
    auth.push(int(tag::USER_AUTH_TYPE, authenticator::PASSWORD));
    ks.generate(A, "auth", &auth, false).unwrap();
    let enc = [
        int(tag::PURPOSE, purpose::ENCRYPT),
        int(tag::BLOCK_MODE, block_mode::CBC),
        int(tag::PADDING, padding::PKCS7),
    ];
    ks.record_user_auth(now_ms());
    assert_eq!(
        ks.begin(A, &alias("auth"), &enc).unwrap_err().code,
        error::KEY_PERMANENTLY_INVALIDATED
    );
    // Validity dates.
    let mut expired = aes_params(128, block_mode::CBC, padding::PKCS7);
    expired.push(KeyParam::long(tag::ORIGINATION_EXPIRE_DATETIME, 1000));
    ks.generate(A, "expired", &expired, false).unwrap();
    assert_eq!(
        ks.begin(A, &alias("expired"), &enc).unwrap_err().code,
        error::KEY_EXPIRED
    );
    let mut later = aes_params(128, block_mode::CBC, padding::PKCS7);
    later.push(KeyParam::long(tag::ACTIVE_DATETIME, i64::MAX / 2));
    ks.generate(A, "later", &later, false).unwrap();
    assert_eq!(
        ks.begin(A, &alias("later"), &enc).unwrap_err().code,
        error::KEY_NOT_YET_VALID
    );
    // A single-use key is gone after one operation.
    let mut once = aes_params(128, block_mode::CBC, padding::PKCS7);
    once.push(int(tag::USAGE_COUNT_LIMIT, 1));
    ks.generate(A, "once", &once, false).unwrap();
    run(ks, A, &alias("once"), &enc, b"x", None).unwrap();
    assert_eq!(
        ks.get(A, &alias("once")).unwrap_err().code,
        error::KEY_NOT_FOUND
    );
    // Application id binding.
    let mut bound = aes_params(128, block_mode::CBC, padding::PKCS7);
    bound.push(KeyParam::bytes(tag::APPLICATION_ID, b"id".to_vec()));
    ks.generate(A, "bound", &bound, false).unwrap();
    assert_eq!(
        ks.begin(A, &alias("bound"), &enc).unwrap_err().code,
        error::INVALID_KEY_BLOB
    );
    let mut with_id = enc.to_vec();
    with_id.push(KeyParam::bytes(tag::APPLICATION_ID, b"id".to_vec()));
    run(ks, A, &alias("bound"), &with_id, b"x", None).unwrap();
    // Unsupported sizes.
    assert_eq!(
        ks.generate(
            A,
            "x",
            &aes_params(100, block_mode::CBC, padding::PKCS7),
            false
        )
        .unwrap_err()
        .code,
        error::UNSUPPORTED_KEY_SIZE
    );
    // Wrong value kinds.
    let bad = [KeyParam::long(tag::ALGORITHM, 32)];
    assert_eq!(
        ks.generate(A, "x", &bad, false).unwrap_err().code,
        error::INVALID_ARGUMENT
    );
    // The device-locked check.
    let mut unlocked = aes_params(128, block_mode::CBC, padding::PKCS7);
    unlocked.push(KeyParam::flag(tag::UNLOCKED_DEVICE_REQUIRED));
    ks.generate(A, "unlocked", &unlocked, false).unwrap();
    run(ks, A, &alias("unlocked"), &enc, b"x", None).unwrap();
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// An AES key that needs the user's authentication (ADR 0169), as the
/// framework generates it: bound to the user's secure id, with these
/// authenticator types and timeout.
fn user_auth_key(sid: u64, types: i32, timeout_s: Option<i32>) -> Vec<KeyParam> {
    let mut p = aes_params(128, block_mode::CBC, padding::PKCS7);
    p.retain(|p| p.tag != tag::NO_AUTH_REQUIRED);
    p.push(KeyParam::long(tag::USER_SECURE_ID, sid as i64));
    p.push(int(tag::USER_AUTH_TYPE, types));
    if let Some(t) = timeout_s {
        p.push(int(tag::AUTH_TIMEOUT, t));
    }
    p
}

const CBC_ENC: [KeyParam; 3] = [
    KeyParam {
        tag: tag::PURPOSE,
        value: andruna_keystore::Value::Int(purpose::ENCRYPT),
    },
    KeyParam {
        tag: tag::BLOCK_MODE,
        value: andruna_keystore::Value::Int(block_mode::CBC),
    },
    KeyParam {
        tag: tag::PADDING,
        value: andruna_keystore::Value::Int(padding::PKCS7),
    },
];

#[test]
fn user_secure_id_is_kept_and_not_zero() {
    let mut t = open("sid", Choice::Software).unwrap();
    let sid = t.ks().user_secure_id();
    assert_ne!(sid, 0);
    assert!(sid as i64 > 0, "positive as a Java long");
    t.reopen(Choice::Software);
    assert_eq!(t.ks().user_secure_id(), sid);
}

#[test]
fn time_bound_keys_need_a_verification_within_their_timeout() {
    let mut t = open("auth-timeout", Choice::Software).unwrap();
    let ks = t.ks();
    let sid = ks.user_secure_id();
    ks.generate(
        A,
        "t30",
        &user_auth_key(
            sid,
            authenticator::PASSWORD | authenticator::FINGERPRINT,
            Some(30),
        ),
        false,
    )
    .unwrap();
    // Never verified: refused.
    assert_eq!(
        ks.begin(A, &alias("t30"), &CBC_ENC).unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
    // Verified 31 s ago: out of the window.
    ks.record_user_auth(now_ms() - 31_000);
    assert_eq!(
        ks.begin(A, &alias("t30"), &CBC_ENC).unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
    // Verified 5 s ago: usable, by every package's keys of the user (as
    // Android's auth tokens), with no challenge.
    ks.record_user_auth(now_ms() - 5_000);
    let started = ks.begin(A, &alias("t30"), &CBC_ENC).unwrap();
    assert_eq!(started.challenge, None);
    ks.abort(A, started.op).unwrap();
    run(ks, A, &alias("t30"), &CBC_ENC, b"x", None).unwrap();
    ks.generate(
        B,
        "t30",
        &user_auth_key(sid, authenticator::PASSWORD, Some(30)),
        false,
    )
    .unwrap();
    run(ks, B, &alias("t30"), &CBC_ENC, b"x", None).unwrap();
    // An older verification does not move the time back.
    ks.record_user_auth(now_ms() - 60_000);
    run(ks, A, &alias("t30"), &CBC_ENC, b"x", None).unwrap();
    // A key that only a strong biometric may unlock stays unusable:
    // Windows Hello's verification may be the PIN.
    ks.generate(
        A,
        "bio",
        &user_auth_key(sid, authenticator::FINGERPRINT, Some(30)),
        false,
    )
    .unwrap();
    assert_eq!(
        ks.begin(A, &alias("bio"), &CBC_ENC).unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
    // The verification lives in this keystore instance only: a new sysd
    // (a reopened keystore) needs a new one.
    t.reopen(Choice::Software);
    assert_eq!(
        t.ks().begin(A, &alias("t30"), &CBC_ENC).unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
}

#[test]
fn per_use_keys_need_a_verification_for_each_operation() {
    let t = open("auth-per-use", Choice::Software).unwrap();
    let ks = t.ks();
    let sid = ks.user_secure_id();
    ks.generate(
        A,
        "each",
        &user_auth_key(sid, authenticator::PASSWORD, None),
        false,
    )
    .unwrap();
    // A recent verification does not unlock a per-use key.
    ks.record_user_auth(now_ms());
    let s = ks.begin(A, &alias("each"), &CBC_ENC).unwrap();
    let challenge = s
        .challenge
        .expect("a per-use key's operation has a challenge");
    assert_ne!(challenge, 0);
    // Before the verification: update fails and ends the operation.
    assert_eq!(
        ks.update(A, s.op, b"data").unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
    assert_eq!(
        ks.finish(A, s.op, b"", None).unwrap_err().code,
        error::INVALID_OPERATION_HANDLE
    );
    // Finish without a verification fails too.
    let s = ks.begin(A, &alias("each"), &CBC_ENC).unwrap();
    assert_eq!(
        ks.finish(A, s.op, b"data", None).unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
    // Another package cannot authorize it, nor an unknown challenge.
    let s = ks.begin(A, &alias("each"), &CBC_ENC).unwrap();
    let c = s.challenge.unwrap();
    assert!(!ks.authorize_challenge(B, c));
    assert!(!ks.authorize_challenge(A, c ^ 1));
    assert_eq!(
        ks.update(A, s.op, b"data").unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
    // A verification for this operation's challenge lets it run once.
    let s = ks.begin(A, &alias("each"), &CBC_ENC).unwrap();
    let c = s.challenge.unwrap();
    assert!(ks.authorize_challenge(A, c));
    ks.update(A, s.op, b"0123456789abcdef").unwrap();
    let out = ks.finish(A, s.op, b"tail", None).unwrap();
    assert!(!out.is_empty());
    // The finished operation's challenge authorizes nothing more, and the
    // next operation needs its own verification.
    assert!(!ks.authorize_challenge(A, c));
    let s = ks.begin(A, &alias("each"), &CBC_ENC).unwrap();
    assert_ne!(s.challenge, Some(c));
    assert_eq!(
        ks.finish(A, s.op, b"x", None).unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
    // Through the wire, as the system server sees it.
    match wire::handle(
        ks,
        A,
        Request::Begin {
            key: alias("each"),
            params: CBC_ENC.to_vec(),
        },
    ) {
        Response::Started(s) => assert!(s.challenge.is_some()),
        other => panic!("{other:?}"),
    }
}

/// What `BiometricPrompt.CryptoObject` unlocks besides a `Cipher`: a
/// `Signature` (EC) and a `Mac` (HMAC) of a key for every use, each
/// operation with its own challenge (ADR 0169).
#[test]
fn per_use_signature_and_mac_keys_need_a_verification() {
    let t = open("auth-sign-mac", Choice::Software).unwrap();
    let ks = t.ks();
    let sid = ks.user_secure_id();
    let bound = |mut p: Vec<KeyParam>| {
        p.push(KeyParam::long(tag::USER_SECURE_ID, sid as i64));
        p.push(int(
            tag::USER_AUTH_TYPE,
            authenticator::PASSWORD | authenticator::FINGERPRINT,
        ));
        p
    };
    ks.generate(
        A,
        "sig",
        &bound(vec![
            int(tag::ALGORITHM, algorithm::EC),
            int(tag::EC_CURVE, ec_curve::P_256),
            int(tag::PURPOSE, purpose::SIGN),
            int(tag::DIGEST, digest::SHA_2_256),
        ]),
        false,
    )
    .unwrap();
    ks.generate(
        A,
        "mac",
        &bound(vec![
            int(tag::ALGORITHM, algorithm::HMAC),
            int(tag::KEY_SIZE, 256),
            int(tag::PURPOSE, purpose::SIGN),
            int(tag::DIGEST, digest::SHA_2_256),
            int(tag::MIN_MAC_LENGTH, 128),
        ]),
        false,
    )
    .unwrap();
    let sign = [
        int(tag::PURPOSE, purpose::SIGN),
        int(tag::DIGEST, digest::SHA_2_256),
    ];
    let mac = [
        int(tag::PURPOSE, purpose::SIGN),
        int(tag::DIGEST, digest::SHA_2_256),
        int(tag::MAC_LENGTH, 256),
    ];
    for (name, params) in [("sig", &sign[..]), ("mac", &mac[..])] {
        // Without a verification for its challenge the operation fails.
        let s = ks.begin(A, &alias(name), params).unwrap();
        assert!(s.challenge.is_some(), "{name}");
        assert_eq!(
            ks.update(A, s.op, b"message").unwrap_err().code,
            error::KEY_USER_NOT_AUTHENTICATED,
            "{name}"
        );
        // With one it signs.
        let s = ks.begin(A, &alias(name), params).unwrap();
        assert!(ks.authorize_challenge(A, s.challenge.unwrap()), "{name}");
        ks.update(A, s.op, b"message").unwrap();
        let out = ks.finish(A, s.op, b"", None).unwrap();
        assert!(!out.is_empty(), "{name}");
    }
}

/// Removing the Windows Hello PIN invalidates every key bound to the
/// user's authentication for good, as removing the lock screen credential
/// does on Android: `KEY_PERMANENTLY_INVALIDATED`
/// (`KeyPermanentlyInvalidatedException`), also once a new PIN is set up
/// and the user is verified again. Keys made afterwards work.
#[test]
fn removing_the_credential_invalidates_keys_bound_to_the_user() {
    let mut t = open("auth-removed", Choice::Software).unwrap();
    let ks = t.ks();
    let old = ks.user_secure_id();
    ks.generate(
        A,
        "timed",
        &user_auth_key(old, authenticator::PASSWORD, Some(30)),
        false,
    )
    .unwrap();
    ks.generate(
        A,
        "each",
        &user_auth_key(old, authenticator::PASSWORD, None),
        false,
    )
    .unwrap();
    ks.generate(
        A,
        "plain",
        &aes_params(128, block_mode::CBC, padding::PKCS7),
        false,
    )
    .unwrap();
    ks.record_user_auth(now_ms());
    run(ks, A, &alias("timed"), &CBC_ENC, b"x", None).unwrap();

    let new = ks.credential_removed().unwrap();
    assert_ne!(new, old);
    assert_ne!(new, 0);
    assert!(new as i64 > 0);
    assert_eq!(ks.user_secure_id(), new);
    for name in ["timed", "each"] {
        assert_eq!(
            ks.begin(A, &alias(name), &CBC_ENC).unwrap_err().code,
            error::KEY_PERMANENTLY_INVALIDATED,
            "{name}"
        );
    }
    // The last verification is forgotten with the credential.
    ks.generate(
        A,
        "after",
        &user_auth_key(new, authenticator::PASSWORD, Some(30)),
        false,
    )
    .unwrap();
    assert_eq!(
        ks.begin(A, &alias("after"), &CBC_ENC).unwrap_err().code,
        error::KEY_USER_NOT_AUTHENTICATED
    );
    // A new verification unlocks the new key, never the old ones.
    ks.record_user_auth(now_ms());
    run(ks, A, &alias("after"), &CBC_ENC, b"x", None).unwrap();
    assert_eq!(
        ks.begin(A, &alias("timed"), &CBC_ENC).unwrap_err().code,
        error::KEY_PERMANENTLY_INVALIDATED
    );
    // Keys without user authentication are not touched.
    run(ks, A, &alias("plain"), &CBC_ENC, b"x", None).unwrap();
    // The new secure id is kept.
    t.reopen(Choice::Software);
    assert_eq!(t.ks().user_secure_id(), new);
}

#[test]
fn certificate_entries_and_listing() {
    let t = open("certs", Choice::Software).unwrap();
    let ks = t.ks();
    ks.update_subcomponent(A, &alias("ca"), None, Some(vec![0x30, 0x00]))
        .unwrap();
    let m = ks.get(A, &alias("ca")).unwrap();
    assert_eq!(m.chain, Some(vec![0x30, 0x00]));
    assert!(m.cert.is_none());
    // A certificate entry cannot start an operation.
    assert_eq!(
        ks.begin(A, &alias("ca"), &[int(tag::PURPOSE, purpose::SIGN)])
            .unwrap_err()
            .code,
        error::KEY_NOT_FOUND
    );
    for i in 0..5 {
        ks.generate(
            A,
            &format!("k{i}"),
            &aes_params(128, block_mode::CBC, padding::PKCS7),
            false,
        )
        .unwrap();
    }
    assert_eq!(ks.count(A).unwrap(), 6);
    assert_eq!(
        ks.list(A, Some("k2")).unwrap(),
        vec!["k3".to_string(), "k4".to_string()]
    );
    // Generating over an alias replaces the key.
    let old = ks.get(A, &alias("k0")).unwrap().id;
    ks.generate(
        A,
        "k0",
        &aes_params(256, block_mode::CBC, padding::PKCS7),
        false,
    )
    .unwrap();
    assert_ne!(ks.get(A, &alias("k0")).unwrap().id, old);
    assert_eq!(ks.count(A).unwrap(), 6);
}

#[test]
fn wire_requests_reach_the_keystore() {
    let t = open("wire", Choice::Software).unwrap();
    let ks = t.ks();
    let generate = Request::Generate {
        alias: "w".into(),
        attestation_key: false,
        params: aes_params(256, block_mode::GCM, padding::NONE),
    };
    let r = wire::handle(ks, A, Request::decode(&generate.encode()).unwrap());
    let Response::Metadata(m) = Response::decode(&r.encode()).unwrap() else {
        panic!("{r:?}")
    };
    let begin = Request::Begin {
        key: KeyRef::Id(m.id),
        params: vec![
            int(tag::PURPOSE, purpose::ENCRYPT),
            int(tag::BLOCK_MODE, block_mode::GCM),
            int(tag::MAC_LENGTH, 128),
        ],
    };
    let Response::Started(s) = wire::handle(ks, A, begin) else {
        panic!()
    };
    assert_eq!(
        wire::handle(
            ks,
            A,
            Request::Update {
                op: s.op,
                data: b"abc".to_vec()
            }
        ),
        Response::Data(None)
    );
    let Response::Data(Some(ct)) = wire::handle(
        ks,
        A,
        Request::Finish {
            op: s.op,
            input: None,
            signature: None,
        },
    ) else {
        panic!()
    };
    assert_eq!(ct.len(), 3 + 16);
    assert_eq!(
        wire::handle(ks, B, Request::GetKeyEntry { key: alias("w") }),
        Response::Error {
            code: error::KEY_NOT_FOUND,
            message: "no such key".into()
        }
    );
    assert_eq!(wire::handle(ks, A, Request::Count), Response::Count(1));
}

/// An app that leaves operations open can still start new ones: the one
/// unused for the longest ends. Nothing in use ends, nor another app's.
#[test]
fn a_new_operation_takes_the_place_of_one_left_open() {
    let mut t = open("prune", Choice::Software).unwrap();
    for ns in [A, B] {
        let p = aes_params(128, block_mode::CBC, padding::PKCS7);
        t.ks().generate(ns, "key", &p, false).unwrap();
    }
    let begin = |t: &TestStore, ns| t.ks().begin(ns, &alias("key"), &CBC_ENC).map(|s| s.op);
    let other = begin(&t, B).unwrap();
    let ops: Vec<u64> = (0..MAX_OPS_PER_NAMESPACE)
        .map(|_| begin(&t, A).unwrap())
        .collect();
    // All are in use: the framework tries again, or tells the app.
    assert_eq!(begin(&t, A).unwrap_err().code, error::BACKEND_BUSY);
    let another = begin(&t, B).unwrap();
    t.ks().abort(B, another).unwrap();
    // The first one is used, so the second is the one left open.
    t.ks.as_mut()
        .unwrap()
        .set_prune_after(std::time::Duration::ZERO);
    t.ks().update(A, ops[0], b"a").unwrap();
    let new = begin(&t, A).unwrap();
    assert_eq!(
        t.ks().update(A, ops[1], b"a").unwrap_err().code,
        error::INVALID_OPERATION_HANDLE
    );
    for op in [ops[0], ops[2], new] {
        t.ks().finish(A, op, b"", None).unwrap();
    }
    t.ks().finish(B, other, b"", None).unwrap();
}
