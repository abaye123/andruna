//! The keystore service: keystore2's calls on per-package namespaces.
//!
//! The namespace of every call is the calling package, which sysd takes
//! from the caller's identity (its AppContainer SID, through the Binder
//! uid), never from what the app names; an app cannot reach another
//! package's keys or operations.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::backend::{self, Backend, BackendInfo, Choice, OpenError};
use crate::cert::{self, Public};
use crate::cng::{self, Curve, Hash, KeyAlg, NKey, ProviderKind};
use crate::der;
use crate::ops::{self, Op, Private};
use crate::params::{
    KeyParam, KsError, KsResult, Params, algorithm, block_mode, digest, ec_curve, error, origin,
    padding, purpose, security_level, tag,
};
use crate::store::{Entry, Material, Store};

/// How a call names a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyRef {
    /// `Domain.APP` with an alias.
    Alias(String),
    /// `Domain.KEY_ID`: the id from the key's metadata.
    Id(i64),
}

/// `KeyMetadata`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub id: i64,
    pub alias: String,
    /// Where the key material is: `TRUSTED_ENVIRONMENT` for a private key
    /// in the TPM, `SOFTWARE` otherwise.
    pub level: i32,
    /// (security level, parameter): what enforces each authorization.
    pub authorizations: Vec<(i32, KeyParam)>,
    pub cert: Option<Vec<u8>>,
    pub chain: Option<Vec<u8>>,
    pub modified_ms: i64,
}

/// A started operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub op: u64,
    /// Parameters the operation chose (the nonce of an encryption).
    pub params: Vec<KeyParam>,
    /// The operation's challenge, for a key that needs the user's
    /// authentication for every use (ADR 0169): the operation runs only
    /// after a verification of the user for this challenge
    /// ([`Keystore::authorize_challenge`]). `None` for other keys.
    pub challenge: Option<u64>,
}

/// `HardwareAuthenticatorType` bits of `USER_AUTH_TYPE`.
pub mod authenticator {
    /// A PIN, pattern or password: what Windows Hello verifies (ADR 0169).
    pub const PASSWORD: i32 = 1;
    pub const FINGERPRINT: i32 = 2;
}

/// The file of the user's secure id (ADR 0169).
const USER_SID_FILE: &str = "user-sid";

/// The most operations a namespace may have open.
pub const MAX_OPS_PER_NAMESPACE: usize = 32;

/// How long an operation is unused before a new one may take its place.
const PRUNE_AFTER: Duration = Duration::from_secs(5);

/// The most aliases one `list` returns (as keystore2's batches).
pub const LIST_BATCH: usize = 1000;

struct OpSlot {
    ns: String,
    key_id: i64,
    op: Option<Op>,
    /// The challenge of an operation that needs the user's authentication
    /// (ADR 0169), and whether a verification for it happened.
    challenge: Option<u64>,
    authorized: bool,
    used: Instant,
}

impl OpSlot {
    /// An operation of a key that needs the user's authentication for
    /// every use runs only once a verification authorized it.
    fn check_auth(&self) -> KsResult<()> {
        if self.challenge.is_some() && !self.authorized {
            return Err(err(
                error::KEY_USER_NOT_AUTHENTICATED,
                "the operation needs the user's authentication",
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
struct State {
    namespaces: HashMap<String, Vec<Entry>>,
    ops: HashMap<u64, Arc<Mutex<OpSlot>>>,
    /// Open CNG keys, by provider key name.
    keys: HashMap<String, Arc<NKey>>,
}

type LockCheck = Box<dyn Fn() -> bool + Send + Sync>;

/// The keystore of one Windows user.
pub struct Keystore {
    dir: PathBuf,
    backend: Backend,
    store: Store,
    state: Mutex<State>,
    device_locked: LockCheck,
    prune_after: Duration,
    /// The user's secure id: what keys requiring user authentication are
    /// bound to (`USER_SECURE_ID`), the gatekeeper's root SID (ADR 0169).
    /// A new one replaces it when the user's Windows Hello PIN is removed
    /// ([`Keystore::credential_removed`]).
    user_sid: AtomicU64,
    /// When the user was last verified (ms since the Unix epoch), for keys
    /// with an authentication timeout.
    last_auth_ms: Mutex<Option<i64>>,
}

/// A new random user secure id: positive as a Java long, not 0.
fn new_user_sid() -> cng::Result<u64> {
    loop {
        let b = cng::random(8)?;
        let v = u64::from_le_bytes(b.try_into().unwrap()) & (u64::MAX >> 1);
        if v != 0 {
            return Ok(v);
        }
    }
}

/// The user's secure id kept in `dir`, made the first time.
fn load_user_sid(dir: &Path) -> Result<u64, OpenError> {
    let path = dir.join(USER_SID_FILE);
    if let Ok(b) = std::fs::read(&path)
        && let Ok(b) = <[u8; 8]>::try_from(b.as_slice())
    {
        let v = u64::from_le_bytes(b);
        if v != 0 {
            return Ok(v);
        }
    }
    let v = new_user_sid()?;
    std::fs::write(&path, v.to_le_bytes()).map_err(OpenError::Io)?;
    Ok(v)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn err(code: i32, m: impl Into<String>) -> KsError {
    KsError::new(code, m)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Tags the keystore does not store with the key: they shape the
/// certificate or the call, or attest.
fn transient(t: i32) -> bool {
    matches!(
        t,
        tag::CERTIFICATE_SERIAL
            | tag::CERTIFICATE_SUBJECT
            | tag::CERTIFICATE_NOT_BEFORE
            | tag::CERTIFICATE_NOT_AFTER
            | tag::ATTESTATION_CHALLENGE
            | tag::ATTESTATION_APPLICATION_ID
            | tag::APPLICATION_ID
            | tag::APPLICATION_DATA
            | tag::INCLUDE_UNIQUE_ID
            | tag::NONCE
            | tag::ASSOCIATED_DATA
            | tag::MAC_LENGTH
            | tag::CREATION_DATETIME
            | tag::ORIGIN
            | tag::USER_ID
    )
}

/// Tags whose enforcement Andruna does not offer: refused at generation
/// so that no key claims a protection it does not have.
fn unsupported(t: i32) -> Option<i32> {
    Some(match t {
        tag::ROLLBACK_RESISTANCE => error::ROLLBACK_RESISTANCE_UNAVAILABLE,
        tag::MAX_USES_PER_BOOT
        | tag::MIN_SECONDS_BETWEEN_OPS
        | tag::TRUSTED_USER_PRESENCE_REQUIRED
        | tag::EARLY_BOOT_ONLY
        | tag::BOOTLOADER_ONLY
        | tag::STORAGE_KEY
        | tag::MAX_BOOT_LEVEL
        | tag::DEVICE_UNIQUE_ATTESTATION
        | tag::IDENTITY_CREDENTIAL_KEY => error::UNSUPPORTED_TAG,
        _ => return None,
    })
}

/// Tags whose security level is the key's own (they describe the key
/// material); the rest are enforced by sysd (`KEYSTORE`).
fn material_tag(t: i32) -> bool {
    matches!(
        t,
        tag::ALGORITHM | tag::KEY_SIZE | tag::EC_CURVE | tag::RSA_PUBLIC_EXPONENT | tag::ORIGIN
    )
}

fn app_binding(params: &[KeyParam]) -> KsResult<Vec<u8>> {
    let id = params.bytes(tag::APPLICATION_ID);
    let data = params.bytes(tag::APPLICATION_DATA);
    if id.is_none() && data.is_none() {
        return Ok(Vec::new());
    }
    let mut h = cng::Hasher::new(Hash::Sha256)?;
    for part in [id, data] {
        let p = part.unwrap_or_default();
        h.update(&(p.len() as u32).to_le_bytes())?;
        h.update(p)?;
    }
    Ok(h.finish()?)
}

/// The curve a generation or import asks for.
fn curve_of(params: &[KeyParam]) -> KsResult<Curve> {
    let by_size = |s: i32| match s {
        256 => Ok(Curve::P256),
        384 => Ok(Curve::P384),
        521 => Ok(Curve::P521),
        224 => Err(err(error::UNSUPPORTED_EC_CURVE, "P-224 is not supported")),
        _ => Err(err(error::UNSUPPORTED_KEY_SIZE, format!("EC key size {s}"))),
    };
    let c = match params.int(tag::EC_CURVE) {
        Some(ec_curve::P_256) => Curve::P256,
        Some(ec_curve::P_384) => Curve::P384,
        Some(ec_curve::P_521) => Curve::P521,
        Some(c) => {
            return Err(err(
                error::UNSUPPORTED_EC_CURVE,
                format!("EC curve {c} is not supported"),
            ));
        }
        None => by_size(
            params
                .int(tag::KEY_SIZE)
                .ok_or_else(|| err(error::UNSUPPORTED_KEY_SIZE, "no EC curve or key size"))?,
        )?,
    };
    if let Some(s) = params.int(tag::KEY_SIZE)
        && by_size(s).ok() != Some(c)
    {
        return Err(err(error::INVALID_ARGUMENT, "EC curve and key size differ"));
    }
    Ok(c)
}

fn curve_tag(c: Curve) -> i32 {
    match c {
        Curve::P256 => ec_curve::P_256,
        Curve::P384 => ec_curve::P_384,
        Curve::P521 => ec_curve::P_521,
    }
}

fn only(values: &[i32], allowed: &[i32], code: i32, what: &str) -> KsResult<()> {
    match values.iter().find(|v| !allowed.contains(v)) {
        Some(v) => Err(err(code, format!("{what} {v} is not supported"))),
        None => Ok(()),
    }
}

/// Whether an RSA key with these authorizations can live in the TPM: the
/// TPM signs with PKCS#1 v1.5 or PSS and decrypts PKCS#1 v1.5 or OAEP
/// with MGF1 over the OAEP digest, never unpadded; a key that may need
/// anything else is kept by the software provider.
fn rsa_fits_tpm(params: &[KeyParam], bits: u32) -> bool {
    let paddings = params.ints(tag::PADDING);
    let digests = params.ints(tag::DIGEST);
    let purposes = params.ints(tag::PURPOSE);
    let private_use = purposes.contains(&purpose::SIGN) || purposes.contains(&purpose::DECRYPT);
    if bits != 2048 || (private_use && paddings.contains(&padding::NONE)) {
        return false;
    }
    if digests.contains(&digest::MD5) {
        return false;
    }
    // PC TPMs sign PSS with SHA-1, SHA-256 and SHA-384, not SHA-512
    // (measured: NTE_NOT_SUPPORTED); PKCS#1 v1.5 takes all four.
    if purposes.contains(&purpose::SIGN)
        && paddings.contains(&padding::RSA_PSS)
        && digests.contains(&digest::SHA_2_512)
    {
        return false;
    }
    if purposes.contains(&purpose::DECRYPT) && paddings.contains(&padding::RSA_OAEP) {
        let mgf = params.ints(tag::RSA_OAEP_MGF_DIGEST);
        let sha1_only = |v: &[i32]| v.iter().all(|&d| d == digest::SHA1 || d == digest::NONE);
        // The framework's default MGF1 digest is SHA-1; the TPM can only
        // use the OAEP digest for MGF1.
        if !sha1_only(&digests) || !sha1_only(&mgf) {
            return false;
        }
    }
    true
}

impl Keystore {
    /// Opens (or creates) the keystore in `dir`.
    pub fn open(dir: &Path, choice: Choice) -> Result<Self, OpenError> {
        let backend = backend::open(dir, choice)?;
        let store = Store::new(dir, backend.store_key.clone());
        let user_sid = load_user_sid(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            backend,
            store,
            state: Mutex::new(State::default()),
            device_locked: Box::new(|| false),
            prune_after: PRUNE_AFTER,
            user_sid: AtomicU64::new(user_sid),
            last_auth_ms: Mutex::new(None),
        })
    }

    /// The user's secure id (ADR 0169): the root SID the framework binds
    /// keys requiring user authentication to.
    pub fn user_secure_id(&self) -> u64 {
        self.user_sid.load(Ordering::SeqCst)
    }

    /// The user's Windows Hello PIN was removed (Windows Hello is not set
    /// up any more): as Android does when the lock screen credential is
    /// removed, every key bound to the user's authentication becomes
    /// permanently unusable (`KEY_PERMANENTLY_INVALIDATED`, which the app
    /// sees as `KeyPermanentlyInvalidatedException`), also after a new PIN
    /// is set up. The user's secure id is replaced by a new one, kept in
    /// the keystore's directory, and the last verification is forgotten.
    /// Returns the new secure id.
    pub fn credential_removed(&self) -> KsResult<u64> {
        let v = new_user_sid()?;
        std::fs::write(self.dir.join(USER_SID_FILE), v.to_le_bytes()).map_err(|e| {
            err(
                error::SYSTEM_ERROR,
                format!("writing the user's secure id: {e}"),
            )
        })?;
        self.user_sid.store(v, Ordering::SeqCst);
        *self.last_auth_ms.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(v)
    }

    /// Records a verification of the user at `at_ms` (ms since the Unix
    /// epoch): keys with an authentication timeout are usable until it
    /// runs out (ADR 0169). Only a real Windows Hello verification calls
    /// this.
    pub fn record_user_auth(&self, at_ms: i64) {
        let mut l = self.last_auth_ms.lock().unwrap_or_else(|e| e.into_inner());
        if l.is_none_or(|t| at_ms > t) {
            *l = Some(at_ms);
        }
    }

    /// Authorizes the open operation of namespace `ns` that has
    /// `challenge`, after a verification of the user for it (ADR 0169);
    /// false when there is none (finished, unknown, or another
    /// package's).
    pub fn authorize_challenge(&self, ns: &str, challenge: u64) -> bool {
        let slots: Vec<_> = self.lock().ops.values().cloned().collect();
        for s in slots {
            let mut g = s.lock().unwrap_or_else(|e| e.into_inner());
            if g.ns == ns && g.challenge == Some(challenge) && g.op.is_some() {
                g.authorized = true;
                return true;
            }
        }
        false
    }

    /// Whether a key with these authorizations may be used at `now`, as
    /// far as the user's authentication goes; `Some(challenge)` when each
    /// operation needs a verification of its own.
    fn check_user_auth(&self, params: &[KeyParam], now: i64) -> KsResult<Option<u64>> {
        if params.has(tag::NO_AUTH_REQUIRED) || !params.has(tag::USER_SECURE_ID) {
            return Ok(None);
        }
        let sid = self.user_secure_id();
        let bound = params.iter().any(|p| {
            p.tag == tag::USER_SECURE_ID && p.value == crate::params::Value::Long(sid as i64)
        });
        if !bound {
            // Bound to a secure id that is no longer the user's: the
            // Windows Hello PIN it was made under was removed, or it was
            // never Andruna's. No verification can unlock it again.
            return Err(err(
                error::KEY_PERMANENTLY_INVALIDATED,
                "the key was invalidated: it is bound to a secure user id Windows Hello no longer \
                 verifies",
            ));
        }
        let types = params.int(tag::USER_AUTH_TYPE).unwrap_or(0);
        if types & authenticator::PASSWORD == 0 {
            // Only a strong biometric may unlock the key, and Andruna has
            // none: Windows Hello's verification may be the PIN.
            return Err(err(
                error::KEY_USER_NOT_AUTHENTICATED,
                "the key needs a strong biometric, which Andruna does not offer",
            ));
        }
        match params.int(tag::AUTH_TIMEOUT) {
            Some(timeout) => {
                let last = *self.last_auth_ms.lock().unwrap_or_else(|e| e.into_inner());
                let limit = i64::from(timeout as u32) * 1000;
                if last.is_some_and(|t| now >= t && now - t <= limit) {
                    Ok(None)
                } else {
                    Err(err(
                        error::KEY_USER_NOT_AUTHENTICATED,
                        "the user was not verified within the key's timeout",
                    ))
                }
            }
            None => loop {
                let b = cng::random(8)?;
                let c = u64::from_le_bytes(b.try_into().unwrap());
                if c != 0 {
                    break Ok(Some(c));
                }
            },
        }
    }

    /// The directory of the keystore's files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// What protects the keys.
    pub fn info(&self) -> &BackendInfo {
        &self.backend.info
    }

    /// How to tell whether the device is locked (the Windows session),
    /// for `UNLOCKED_DEVICE_REQUIRED` keys.
    pub fn set_device_locked(&mut self, f: impl Fn() -> bool + Send + Sync + 'static) {
        self.device_locked = Box::new(f);
    }

    /// Replaces [`PRUNE_AFTER`] (tests).
    pub fn set_prune_after(&mut self, d: Duration) {
        self.prune_after = d;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn entries<'a>(&self, st: &'a mut State, ns: &str) -> KsResult<&'a mut Vec<Entry>> {
        if !st.namespaces.contains_key(ns) {
            let loaded = self.store.load(ns)?;
            st.namespaces.insert(ns.to_string(), loaded);
        }
        Ok(st.namespaces.get_mut(ns).unwrap())
    }

    fn find<'a>(entries: &'a [Entry], key: &KeyRef) -> KsResult<&'a Entry> {
        entries
            .iter()
            .find(|e| match key {
                KeyRef::Alias(a) => &e.alias == a,
                KeyRef::Id(i) => e.id == *i,
            })
            .ok_or_else(|| err(error::KEY_NOT_FOUND, "no such key"))
    }

    fn metadata(e: &Entry) -> Metadata {
        let mut auths = Vec::new();
        for p in &e.params {
            let level = if material_tag(p.tag) {
                e.level
            } else {
                security_level::KEYSTORE
            };
            auths.push((level, p.clone()));
        }
        Metadata {
            id: e.id,
            alias: e.alias.clone(),
            level: e.level,
            authorizations: auths,
            cert: e.cert.clone(),
            chain: e.chain.clone(),
            modified_ms: e.modified_ms,
        }
    }

    /// Checks generation or import parameters common to all algorithms
    /// and returns the algorithm.
    fn check_common(params: &[KeyParam], attestation_key: bool) -> KsResult<i32> {
        if let Some(p) = params.iter().find(|p| !p.is_well_formed()) {
            return Err(err(
                error::INVALID_ARGUMENT,
                format!("parameter {} has the wrong kind of value", p.tag),
            ));
        }
        if attestation_key || params.has(tag::ATTESTATION_CHALLENGE) {
            return Err(err(
                error::ATTESTATION_KEYS_NOT_PROVISIONED,
                "Andruna has no attestation keys",
            ));
        }
        for p in params {
            if let Some(code) = unsupported(p.tag) {
                return Err(err(code, format!("tag {} is not supported", p.tag)));
            }
        }
        params
            .int(tag::ALGORITHM)
            .ok_or_else(|| err(error::UNSUPPORTED_ALGORITHM, "no algorithm"))
    }

    /// The parameters stored with a new key: the caller's, without the
    /// transient ones, with the facts the keystore adds.
    fn stored_params(params: &[KeyParam], extra: Vec<KeyParam>, origin_v: i32) -> Vec<KeyParam> {
        let mut out: Vec<KeyParam> = params
            .iter()
            .filter(|p| !transient(p.tag))
            .cloned()
            .collect();
        for e in extra {
            if !out.iter().any(|p| p.tag == e.tag) {
                out.push(e);
            }
        }
        out.push(KeyParam::int(tag::ORIGIN, origin_v));
        out.push(KeyParam::long(tag::CREATION_DATETIME, now_ms()));
        out
    }

    fn check_symmetric(alg: i32, params: &[KeyParam], bits: u32) -> KsResult<()> {
        let purposes = params.ints(tag::PURPOSE);
        match alg {
            algorithm::AES => {
                if ![128, 192, 256].contains(&bits) {
                    return Err(err(error::UNSUPPORTED_KEY_SIZE, format!("AES-{bits}")));
                }
                only(
                    &purposes,
                    &[purpose::ENCRYPT, purpose::DECRYPT],
                    error::UNSUPPORTED_PURPOSE,
                    "purpose",
                )?;
                let modes = params.ints(tag::BLOCK_MODE);
                only(
                    &modes,
                    &[
                        block_mode::ECB,
                        block_mode::CBC,
                        block_mode::CTR,
                        block_mode::GCM,
                    ],
                    error::UNSUPPORTED_BLOCK_MODE,
                    "block mode",
                )?;
                only(
                    &params.ints(tag::PADDING),
                    &[padding::NONE, padding::PKCS7],
                    error::UNSUPPORTED_PADDING_MODE,
                    "padding",
                )?;
                if modes.contains(&block_mode::GCM) {
                    let min = params.int(tag::MIN_MAC_LENGTH).ok_or_else(|| {
                        err(
                            error::MISSING_MIN_MAC_LENGTH,
                            "GCM keys need a minimum MAC length",
                        )
                    })?;
                    if min % 8 != 0 || !(96..=128).contains(&min) {
                        return Err(err(error::UNSUPPORTED_MIN_MAC_LENGTH, "minimum MAC length"));
                    }
                }
            }
            algorithm::HMAC => {
                if !(64..=512).contains(&bits) || !bits.is_multiple_of(8) {
                    return Err(err(
                        error::UNSUPPORTED_KEY_SIZE,
                        format!("HMAC key of {bits} bits"),
                    ));
                }
                only(
                    &purposes,
                    &[purpose::SIGN, purpose::VERIFY],
                    error::UNSUPPORTED_PURPOSE,
                    "purpose",
                )?;
                let ds = params.ints(tag::DIGEST);
                if ds.len() != 1 || ds[0] == digest::NONE {
                    return Err(err(error::UNSUPPORTED_DIGEST, "HMAC keys take one digest"));
                }
                let h = ops::hash_of(ds[0])?
                    .ok_or_else(|| err(error::UNSUPPORTED_DIGEST, "HMAC digest"))?;
                if h == Hash::Md5 {
                    return Err(err(error::UNSUPPORTED_DIGEST, "HMAC-MD5"));
                }
                let min = params.int(tag::MIN_MAC_LENGTH).ok_or_else(|| {
                    err(
                        error::MISSING_MIN_MAC_LENGTH,
                        "HMAC keys need a minimum MAC length",
                    )
                })?;
                if min % 8 != 0 || min < 64 || min as usize > h.digest_len() * 8 {
                    return Err(err(error::UNSUPPORTED_MIN_MAC_LENGTH, "minimum MAC length"));
                }
            }
            algorithm::TRIPLE_DES => {
                return Err(err(error::UNSUPPORTED_ALGORITHM, "3DES is not supported"));
            }
            _ => {
                return Err(err(
                    error::UNSUPPORTED_ALGORITHM,
                    format!("algorithm {alg}"),
                ));
            }
        }
        Ok(())
    }

    fn check_asymmetric_purposes(alg: i32, params: &[KeyParam]) -> KsResult<()> {
        let allowed: &[i32] = if alg == algorithm::RSA {
            &[
                purpose::SIGN,
                purpose::VERIFY,
                purpose::ENCRYPT,
                purpose::DECRYPT,
            ]
        } else {
            &[purpose::SIGN, purpose::VERIFY]
        };
        only(
            &params.ints(tag::PURPOSE),
            allowed,
            error::UNSUPPORTED_PURPOSE,
            "purpose",
        )
    }

    fn new_key_name() -> KsResult<String> {
        Ok(format!(
            "{}{}",
            crate::backend::APP_KEY_PREFIX,
            hex(&cng::random(16)?)
        ))
    }

    fn new_id(entries: &[Entry]) -> KsResult<i64> {
        loop {
            let b = cng::random(8)?;
            let id = i64::from_le_bytes(b.try_into().unwrap()) & i64::MAX;
            if id != 0 && !entries.iter().any(|e| e.id == id) {
                return Ok(id);
            }
        }
    }

    /// Creates a private key: in the TPM when `tpm_ok` and the backend has
    /// one (falling back to the software provider when the TPM refuses),
    /// otherwise in the software provider.
    fn create_private(
        &self,
        alg: KeyAlg,
        tpm_ok: bool,
    ) -> KsResult<(Arc<NKey>, ProviderKind, String)> {
        let name = Self::new_key_name()?;
        if tpm_ok
            && let Some(t) = &self.backend.tpm
            && let Ok(k) = t.create_key(&name, alg)
        {
            return Ok((Arc::new(k), ProviderKind::Platform, name));
        }
        let k = self.backend.software.create_key(&name, alg)?;
        Ok((Arc::new(k), ProviderKind::Software, name))
    }

    fn public_of(key: &NKey, alg: KeyAlg) -> KsResult<Public> {
        Ok(match alg {
            KeyAlg::Rsa(_) => {
                let (modulus, exponent) = key.rsa_public()?;
                Public::Rsa { modulus, exponent }
            }
            KeyAlg::Ec(curve) => {
                let (x, y) = key.ec_public()?;
                Public::Ec { curve, x, y }
            }
        })
    }

    /// The key's certificate, signed by the key when it may sign.
    fn certificate(params: &[KeyParam], public: &Public, key: &NKey) -> KsResult<Vec<u8>> {
        let can_sign = params.ints(tag::PURPOSE).contains(&purpose::SIGN);
        let sign = |tbs: &[u8]| -> KsResult<Vec<u8>> {
            match public {
                Public::Rsa { .. } => {
                    let h = cng::digest(Hash::Sha256, tbs)?;
                    Ok(key.rsa_sign_pkcs1(Some(Hash::Sha256), &h)?)
                }
                Public::Ec { curve, .. } => {
                    let hash = match curve {
                        Curve::P256 => Hash::Sha256,
                        Curve::P384 => Hash::Sha384,
                        Curve::P521 => Hash::Sha512,
                    };
                    let h = cng::digest(hash, tbs)?;
                    Ok(der::ecdsa_sig_to_der(&key.ecdsa_sign(&h)?))
                }
            }
        };
        cert::build(params, public, if can_sign { Some(&sign) } else { None })
    }

    /// Adds `entry` to `ns`, replacing an entry with the same alias (whose
    /// provider key is deleted).
    fn insert(&self, ns: &str, mut entry: Entry, key: Option<Arc<NKey>>) -> KsResult<Metadata> {
        let mut st = self.lock();
        let entries = self.entries(&mut st, ns)?;
        entry.id = Self::new_id(entries)?;
        let old = entries
            .iter()
            .position(|e| e.alias == entry.alias)
            .map(|i| entries.remove(i));
        entries.push(entry.clone());
        let saved = self.store.save(ns, entries);
        if let Err(e) = saved {
            entries.pop();
            if let Some(o) = old {
                entries.push(o);
            }
            return Err(e);
        }
        if let Some(Material::Cng { name, .. }) = &entry.material
            && let Some(k) = key
        {
            st.keys.insert(name.clone(), k);
        }
        if let Some(o) = old {
            self.drop_material(&mut st, &o);
        }
        Ok(Self::metadata(&entry))
    }

    fn drop_material(&self, st: &mut State, e: &Entry) {
        if let Some(Material::Cng { provider, name }) = &e.material {
            st.keys.remove(name);
            if let Ok(p) = self.backend.provider(*provider) {
                let _ = p.delete_key(name);
            }
        }
        st.ops
            .retain(|_, slot| slot.lock().map(|s| s.key_id != e.id).unwrap_or(false));
    }

    /// `generateKey`. `attestation_key`: the caller named an attestation
    /// key (refused: Andruna has none).
    pub fn generate(
        &self,
        ns: &str,
        alias: &str,
        params: &[KeyParam],
        attestation_key: bool,
    ) -> KsResult<Metadata> {
        let alg = Self::check_common(params, attestation_key)?;
        let binding = app_binding(params)?;
        let now = now_ms();
        match alg {
            algorithm::AES | algorithm::HMAC | algorithm::TRIPLE_DES => {
                let bits = params
                    .int(tag::KEY_SIZE)
                    .ok_or_else(|| err(error::UNSUPPORTED_KEY_SIZE, "no key size"))?
                    as u32;
                Self::check_symmetric(alg, params, bits)?;
                let material = cng::random(bits as usize / 8)?;
                let entry = Entry {
                    id: 0,
                    alias: alias.to_string(),
                    material: Some(Material::Secret(material)),
                    public: None,
                    level: security_level::SOFTWARE,
                    params: Self::stored_params(params, Vec::new(), origin::GENERATED),
                    app_binding: binding,
                    cert: None,
                    chain: None,
                    modified_ms: now,
                    uses: 0,
                };
                self.insert(ns, entry, None)
            }
            algorithm::RSA | algorithm::EC => {
                Self::check_asymmetric_purposes(alg, params)?;
                let (kalg, extra, tpm_ok) = if alg == algorithm::RSA {
                    let bits = params
                        .int(tag::KEY_SIZE)
                        .ok_or_else(|| err(error::UNSUPPORTED_KEY_SIZE, "no key size"))?
                        as u32;
                    if !(1024..=8192).contains(&bits) || !bits.is_multiple_of(64) {
                        return Err(err(error::UNSUPPORTED_KEY_SIZE, format!("RSA-{bits}")));
                    }
                    let e = params.long(tag::RSA_PUBLIC_EXPONENT).unwrap_or(65537);
                    if e != 65537 {
                        return Err(err(
                            error::INVALID_ARGUMENT,
                            "only the public exponent 65537 is supported",
                        ));
                    }
                    (
                        KeyAlg::Rsa(bits),
                        vec![KeyParam::long(tag::RSA_PUBLIC_EXPONENT, 65537)],
                        rsa_fits_tpm(params, bits),
                    )
                } else {
                    let c = curve_of(params)?;
                    (
                        KeyAlg::Ec(c),
                        vec![
                            KeyParam::int(tag::EC_CURVE, curve_tag(c)),
                            KeyParam::int(tag::KEY_SIZE, c.bits() as i32),
                        ],
                        c != Curve::P521,
                    )
                };
                let (key, provider, name) = self.create_private(kalg, tpm_ok)?;
                let built = (|| {
                    let public = Self::public_of(&key, kalg)?;
                    let stored = Self::stored_params(params, extra, origin::GENERATED);
                    let cert = Self::certificate(params, &public, &key)?;
                    Ok::<_, KsError>((public, stored, cert))
                })();
                let (public, stored, cert) = match built {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = self.backend.provider(provider)?.delete_key(&name);
                        return Err(e);
                    }
                };
                let entry = Entry {
                    id: 0,
                    alias: alias.to_string(),
                    material: Some(Material::Cng { provider, name }),
                    public: Some(public),
                    level: if provider == ProviderKind::Platform {
                        security_level::TRUSTED_ENVIRONMENT
                    } else {
                        security_level::SOFTWARE
                    },
                    params: stored,
                    app_binding: binding,
                    cert: Some(cert),
                    chain: None,
                    modified_ms: now,
                    uses: 0,
                };
                self.insert(ns, entry, Some(key))
            }
            _ => Err(err(
                error::UNSUPPORTED_ALGORITHM,
                format!("algorithm {alg}"),
            )),
        }
    }

    /// `importKey`: raw bytes for AES and HMAC, PKCS #8 for RSA and EC.
    pub fn import(
        &self,
        ns: &str,
        alias: &str,
        params: &[KeyParam],
        data: &[u8],
        attestation_key: bool,
    ) -> KsResult<Metadata> {
        let alg = Self::check_common(params, attestation_key)?;
        let binding = app_binding(params)?;
        let now = now_ms();
        match alg {
            algorithm::AES | algorithm::HMAC | algorithm::TRIPLE_DES => {
                let bits = (data.len() * 8) as u32;
                if let Some(s) = params.int(tag::KEY_SIZE)
                    && s as u32 != bits
                {
                    return Err(err(error::IMPORT_PARAMETER_MISMATCH, "key size"));
                }
                Self::check_symmetric(alg, params, bits)?;
                let entry = Entry {
                    id: 0,
                    alias: alias.to_string(),
                    material: Some(Material::Secret(data.to_vec())),
                    public: None,
                    level: security_level::SOFTWARE,
                    params: Self::stored_params(
                        params,
                        vec![KeyParam::int(tag::KEY_SIZE, bits as i32)],
                        origin::IMPORTED,
                    ),
                    app_binding: binding,
                    cert: None,
                    chain: None,
                    modified_ms: now,
                    uses: 0,
                };
                self.insert(ns, entry, None)
            }
            algorithm::RSA | algorithm::EC => {
                Self::check_asymmetric_purposes(alg, params)?;
                let parsed = der::parse_pkcs8(data).ok_or_else(|| {
                    err(error::UNSUPPORTED_KEY_FORMAT, "not a PKCS#8 RSA or EC key")
                })?;
                let name = Self::new_key_name()?;
                let (kalg, blob, extra, tpm_ok) = match (alg, parsed) {
                    (
                        algorithm::RSA,
                        der::Pkcs8::Rsa {
                            modulus,
                            exponent,
                            p,
                            q,
                        },
                    ) => {
                        let bits = (modulus.len() * 8) as u32;
                        if let Some(s) = params.int(tag::KEY_SIZE)
                            && s as u32 != bits
                        {
                            return Err(err(error::IMPORT_PARAMETER_MISMATCH, "key size"));
                        }
                        let e = exponent
                            .iter()
                            .fold(0u64, |a, &b| a.saturating_mul(256).saturating_add(b as u64));
                        let blob = cng::rsa_private_blob(&modulus, &exponent, &p, &q);
                        (
                            KeyAlg::Rsa(bits),
                            blob,
                            vec![
                                KeyParam::int(tag::KEY_SIZE, bits as i32),
                                KeyParam::long(tag::RSA_PUBLIC_EXPONENT, e as i64),
                            ],
                            rsa_fits_tpm(params, bits),
                        )
                    }
                    (algorithm::EC, der::Pkcs8::Ec { curve, d, public }) => {
                        let c = [Curve::P256, Curve::P384, Curve::P521]
                            .into_iter()
                            .find(|&c| der::oid_content(cert::curve_oid(c)) == curve)
                            .ok_or_else(|| err(error::UNSUPPORTED_EC_CURVE, "curve"))?;
                        if (params.has(tag::EC_CURVE) || params.has(tag::KEY_SIZE))
                            && curve_of(params)? != c
                        {
                            return Err(err(error::IMPORT_PARAMETER_MISMATCH, "curve"));
                        }
                        let n = c.coord_len();
                        let point = public.ok_or_else(|| {
                            err(
                                error::UNSUPPORTED_KEY_FORMAT,
                                "EC keys are imported with their public point",
                            )
                        })?;
                        if point.len() != 1 + 2 * n || point[0] != 4 {
                            return Err(err(error::INVALID_ARGUMENT, "EC public point"));
                        }
                        let d = der::left_pad(der::uint_content(&d).unwrap_or(&d), n)
                            .ok_or_else(|| err(error::INVALID_ARGUMENT, "EC private value"))?;
                        let blob = cng::ec_private_blob(c, &point[1..1 + n], &point[1 + n..], &d);
                        (
                            KeyAlg::Ec(c),
                            blob,
                            vec![
                                KeyParam::int(tag::EC_CURVE, curve_tag(c)),
                                KeyParam::int(tag::KEY_SIZE, c.bits() as i32),
                            ],
                            c != Curve::P521,
                        )
                    }
                    _ => {
                        return Err(err(
                            error::INCOMPATIBLE_ALGORITHM,
                            "key and algorithm differ",
                        ));
                    }
                };
                let rsa = matches!(kalg, KeyAlg::Rsa(_));
                let mut placed = None;
                if tpm_ok
                    && let Some(t) = &self.backend.tpm
                    && let Ok(k) = t.import_key(&name, rsa, &blob)
                {
                    placed = Some((Arc::new(k), ProviderKind::Platform));
                }
                let (key, provider) = match placed {
                    Some(p) => p,
                    None => (
                        Arc::new(
                            self.backend
                                .software
                                .import_key(&name, rsa, &blob)
                                .map_err(|e| err(error::INVALID_ARGUMENT, e.to_string()))?,
                        ),
                        ProviderKind::Software,
                    ),
                };
                let built = (|| {
                    let public = Self::public_of(&key, kalg)?;
                    let cert = Self::certificate(params, &public, &key)?;
                    Ok::<_, KsError>((public, cert))
                })();
                let (public, cert) = match built {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = self.backend.provider(provider)?.delete_key(&name);
                        return Err(e);
                    }
                };
                let entry = Entry {
                    id: 0,
                    alias: alias.to_string(),
                    material: Some(Material::Cng { provider, name }),
                    public: Some(public),
                    level: if provider == ProviderKind::Platform {
                        security_level::TRUSTED_ENVIRONMENT
                    } else {
                        security_level::SOFTWARE
                    },
                    params: Self::stored_params(params, extra, origin::IMPORTED),
                    app_binding: binding,
                    cert: Some(cert),
                    chain: None,
                    modified_ms: now,
                    uses: 0,
                };
                self.insert(ns, entry, Some(key))
            }
            _ => Err(err(
                error::UNSUPPORTED_ALGORITHM,
                format!("algorithm {alg}"),
            )),
        }
    }

    /// `getKeyEntry`.
    pub fn get(&self, ns: &str, key: &KeyRef) -> KsResult<Metadata> {
        let mut st = self.lock();
        let entries = self.entries(&mut st, ns)?;
        Ok(Self::metadata(Self::find(entries, key)?))
    }

    /// `updateSubcomponent`: replaces the certificate and chain of an
    /// entry; for an alias without an entry and a chain only, creates a
    /// certificate entry (`KeyStore.setCertificateEntry`).
    pub fn update_subcomponent(
        &self,
        ns: &str,
        key: &KeyRef,
        cert: Option<Vec<u8>>,
        chain: Option<Vec<u8>>,
    ) -> KsResult<()> {
        let mut st = self.lock();
        let entries = self.entries(&mut st, ns)?;
        let pos = entries.iter().position(|e| match key {
            KeyRef::Alias(a) => &e.alias == a,
            KeyRef::Id(i) => e.id == *i,
        });
        let backup = entries.clone();
        match pos {
            Some(i) => {
                let e = &mut entries[i];
                e.cert = cert;
                e.chain = chain;
                e.modified_ms = now_ms();
            }
            None => {
                let KeyRef::Alias(alias) = key else {
                    return Err(err(error::KEY_NOT_FOUND, "no such key"));
                };
                if cert.is_some() || chain.is_none() {
                    return Err(err(error::KEY_NOT_FOUND, "no such key"));
                }
                let id = Self::new_id(entries)?;
                entries.push(Entry {
                    id,
                    alias: alias.clone(),
                    material: None,
                    public: None,
                    level: security_level::SOFTWARE,
                    params: Vec::new(),
                    app_binding: Vec::new(),
                    cert: None,
                    chain,
                    modified_ms: now_ms(),
                    uses: 0,
                });
            }
        }
        if let Err(e) = self.store.save(ns, entries) {
            *entries = backup;
            return Err(e);
        }
        Ok(())
    }

    /// `listEntriesBatched`: aliases after `start_past`, sorted, at most
    /// [`LIST_BATCH`].
    pub fn list(&self, ns: &str, start_past: Option<&str>) -> KsResult<Vec<String>> {
        let mut st = self.lock();
        let entries = self.entries(&mut st, ns)?;
        let mut aliases: Vec<String> = entries
            .iter()
            .map(|e| e.alias.clone())
            .filter(|a| start_past.is_none_or(|s| a.as_str() > s))
            .collect();
        aliases.sort();
        aliases.truncate(LIST_BATCH);
        Ok(aliases)
    }

    /// `getNumberOfEntries`.
    pub fn count(&self, ns: &str) -> KsResult<usize> {
        let mut st = self.lock();
        Ok(self.entries(&mut st, ns)?.len())
    }

    /// `deleteKey`.
    pub fn delete(&self, ns: &str, key: &KeyRef) -> KsResult<()> {
        let mut st = self.lock();
        let entries = self.entries(&mut st, ns)?;
        let i = entries
            .iter()
            .position(|e| match key {
                KeyRef::Alias(a) => &e.alias == a,
                KeyRef::Id(id) => e.id == *id,
            })
            .ok_or_else(|| err(error::KEY_NOT_FOUND, "no such key"))?;
        let e = entries.remove(i);
        if let Err(x) = self.store.save(ns, entries) {
            entries.insert(i, e);
            return Err(x);
        }
        self.drop_material(&mut st, &e);
        Ok(())
    }

    /// Removes every key of a namespace (the package was uninstalled).
    pub fn clear_namespace(&self, ns: &str) -> KsResult<()> {
        let mut st = self.lock();
        let entries = std::mem::take(self.entries(&mut st, ns)?);
        self.store.save(ns, &[])?;
        for e in &entries {
            self.drop_material(&mut st, e);
        }
        st.ops
            .retain(|_, s| s.lock().map(|s| s.ns != ns).unwrap_or(false));
        st.namespaces.remove(ns);
        Ok(())
    }

    fn open_key(&self, st: &mut State, provider: ProviderKind, name: &str) -> KsResult<Arc<NKey>> {
        if let Some(k) = st.keys.get(name) {
            return Ok(k.clone());
        }
        let k = Arc::new(
            self.backend
                .provider(provider)?
                .open_key(name)
                .map_err(|e| err(error::INVALID_KEY_BLOB, format!("the key is gone: {e}")))?,
        );
        st.keys.insert(name.to_string(), k.clone());
        Ok(k)
    }

    /// `createOperation`.
    pub fn begin(&self, ns: &str, key: &KeyRef, params: &[KeyParam]) -> KsResult<Started> {
        let mut st = self.lock();
        let entries = self.entries(&mut st, ns)?;
        let entry = Self::find(entries, key)?.clone();
        let Some(material) = &entry.material else {
            return Err(err(error::KEY_NOT_FOUND, "a certificate entry has no key"));
        };
        if app_binding(params)? != entry.app_binding {
            return Err(err(
                error::INVALID_KEY_BLOB,
                "application id or data differ",
            ));
        }
        let now = now_ms();
        let p = params.int(tag::PURPOSE).unwrap_or(-1);
        if let Some(t) = entry.params.long(tag::ACTIVE_DATETIME)
            && now < t
        {
            return Err(err(error::KEY_NOT_YET_VALID, "the key is not valid yet"));
        }
        let origination = p == purpose::ENCRYPT || p == purpose::SIGN;
        let expiry = if origination {
            tag::ORIGINATION_EXPIRE_DATETIME
        } else {
            tag::USAGE_EXPIRE_DATETIME
        };
        if let Some(t) = entry.params.long(expiry)
            && now > t
        {
            return Err(err(error::KEY_EXPIRED, "the key has expired"));
        }
        if let Some(limit) = entry.params.int(tag::USAGE_COUNT_LIMIT)
            && entry.uses >= limit as u32
        {
            return Err(err(
                error::KEY_MAX_OPS_EXCEEDED,
                "usage count limit reached",
            ));
        }
        let challenge = self.check_user_auth(&entry.params, now)?;
        if entry.params.has(tag::TRUSTED_CONFIRMATION_REQUIRED) {
            return Err(err(
                error::NO_USER_CONFIRMATION,
                "no protected confirmation",
            ));
        }
        if entry.params.has(tag::UNLOCKED_DEVICE_REQUIRED) && (self.device_locked)() {
            return Err(err(error::DEVICE_LOCKED, "the Windows session is locked"));
        }
        let private = match material {
            Material::Secret(s) => Private::Secret(s.clone()),
            Material::Cng { provider, name } => Private::Cng {
                key: self.open_key(&mut st, *provider, name)?,
                provider: *provider,
            },
        };
        self.make_room(&mut st, ns)?;
        let begun = ops::begin(&self.backend, &entry, private, params)?;
        let id = loop {
            let b = cng::random(8)?;
            let id = u64::from_le_bytes(b.try_into().unwrap());
            if id != 0 && !st.ops.contains_key(&id) {
                break id;
            }
        };
        st.ops.insert(
            id,
            Arc::new(Mutex::new(OpSlot {
                ns: ns.to_string(),
                key_id: entry.id,
                op: Some(begun.op),
                challenge,
                authorized: false,
                used: Instant::now(),
            })),
        );
        Ok(Started {
            op: id,
            params: begun.out,
            challenge,
        })
    }

    /// Room for one more operation of `ns`: when it has as many as it may,
    /// the one unused for the longest ends, as keystore2 prunes operations
    /// that apps left open; its app then finds an invalid handle. When all
    /// are in use, the new one waits.
    fn make_room(&self, st: &mut State, ns: &str) -> KsResult<()> {
        let mut open: Vec<(Instant, u64)> = st
            .ops
            .iter()
            .filter_map(|(id, s)| {
                let s = s.lock().unwrap_or_else(|e| e.into_inner());
                (s.ns == ns).then_some((s.used, *id))
            })
            .collect();
        if open.len() < MAX_OPS_PER_NAMESPACE {
            return Ok(());
        }
        open.sort_unstable();
        match open.first() {
            Some((used, id)) if used.elapsed() >= self.prune_after => {
                st.ops.remove(id);
                Ok(())
            }
            _ => Err(err(error::BACKEND_BUSY, "too many operations")),
        }
    }

    /// How many unfinished operations `ns` has.
    pub fn open_operations(&self, ns: &str) -> usize {
        let st = self.lock();
        let ours = |s: &&Arc<Mutex<OpSlot>>| s.lock().is_ok_and(|s| s.ns == ns);
        st.ops.values().filter(ours).count()
    }

    fn slot(&self, ns: &str, op: u64) -> KsResult<Arc<Mutex<OpSlot>>> {
        let st = self.lock();
        let s = st
            .ops
            .get(&op)
            .cloned()
            .ok_or_else(|| err(error::INVALID_OPERATION_HANDLE, "no such operation"))?;
        drop(st);
        let ok = s.lock().is_ok_and(|mut s| {
            let ours = s.ns == ns;
            if ours {
                s.used = Instant::now();
            }
            ours
        });
        if !ok {
            // Another package's operation looks the same as none.
            return Err(err(error::INVALID_OPERATION_HANDLE, "no such operation"));
        }
        Ok(s)
    }

    fn end(&self, op: u64) {
        self.lock().ops.remove(&op);
    }

    /// `IKeystoreOperation.updateAad`.
    pub fn update_aad(&self, ns: &str, op: u64, aad: &[u8]) -> KsResult<()> {
        let s = self.slot(ns, op)?;
        let mut g = s.lock().unwrap_or_else(|e| e.into_inner());
        let r = g.check_auth().and_then(|()| match g.op.as_mut() {
            Some(o) => o.update_aad(aad),
            None => Err(err(error::INVALID_OPERATION_HANDLE, "finished")),
        });
        if r.is_err() {
            g.op = None;
            drop(g);
            self.end(op);
        }
        r
    }

    /// `IKeystoreOperation.update`.
    pub fn update(&self, ns: &str, op: u64, input: &[u8]) -> KsResult<Vec<u8>> {
        let s = self.slot(ns, op)?;
        let mut g = s.lock().unwrap_or_else(|e| e.into_inner());
        let r = g.check_auth().and_then(|()| match g.op.as_mut() {
            Some(o) => o.update(input),
            None => Err(err(error::INVALID_OPERATION_HANDLE, "finished")),
        });
        if r.is_err() {
            g.op = None;
            drop(g);
            self.end(op);
        }
        r
    }

    /// `IKeystoreOperation.finish`. Ends the operation either way.
    pub fn finish(
        &self,
        ns: &str,
        op: u64,
        input: &[u8],
        signature: Option<&[u8]>,
    ) -> KsResult<Vec<u8>> {
        let s = self.slot(ns, op)?;
        let (taken, key_id, auth) = {
            let mut g = s.lock().unwrap_or_else(|e| e.into_inner());
            (g.op.take(), g.key_id, g.check_auth())
        };
        self.end(op);
        auth?;
        let o = taken.ok_or_else(|| err(error::INVALID_OPERATION_HANDLE, "finished"))?;
        let out = o.finish(input, signature)?;
        self.count_use(ns, key_id);
        Ok(out)
    }

    /// Counts a finished operation for `USAGE_COUNT_LIMIT`; a key that
    /// reached its limit is deleted, as keystore2 does.
    fn count_use(&self, ns: &str, key_id: i64) {
        let mut st = self.lock();
        let Ok(entries) = self.entries(&mut st, ns) else {
            return;
        };
        let Some(i) = entries.iter().position(|e| e.id == key_id) else {
            return;
        };
        let Some(limit) = entries[i].params.int(tag::USAGE_COUNT_LIMIT) else {
            return;
        };
        entries[i].uses += 1;
        if entries[i].uses >= limit as u32 {
            let e = entries.remove(i);
            let _ = self.store.save(ns, entries);
            self.drop_material(&mut st, &e);
        } else {
            let _ = self.store.save(ns, entries);
        }
    }

    /// `IKeystoreOperation.abort`.
    pub fn abort(&self, ns: &str, op: u64) -> KsResult<()> {
        let s = self.slot(ns, op)?;
        s.lock().unwrap_or_else(|e| e.into_inner()).op = None;
        self.end(op);
        Ok(())
    }

    /// Deletes the provider keys of the namespaces this instance loaded
    /// and the wrapping key, and removes the directory (tests).
    pub fn destroy(self) -> Result<(), OpenError> {
        let dir = self.dir.clone();
        {
            let mut st = self.lock();
            let all: Vec<String> = st.namespaces.keys().cloned().collect();
            for ns in all {
                let entries = std::mem::take(st.namespaces.get_mut(&ns).unwrap());
                for e in &entries {
                    self.drop_material(&mut st, e);
                }
            }
        }
        drop(self);
        backend::destroy(&dir)?;
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
