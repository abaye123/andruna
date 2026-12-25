//! Passkeys for the apps (ADR 0177): the system server's `credential`
//! service hands an app's WebAuthn request (androidx.credentials'
//! `requestJson`) to sysd, which checks the relying party as Android's
//! credential provider does, writes the client data with the app's origin
//! and asks Windows' WebAuthn API over the app's task window.
//!
//! - The relying party id must be a domain name whose Digital Asset Links
//!   (`https://<rp id>/.well-known/assetlinks.json`) name the app's package
//!   with one of its signing certificates ([`links_allow`]); fetched by
//!   sysd ([`fetch`]) and kept for an hour.
//! - The origin is `android:apk-key-hash:` and the base64url SHA-256 of
//!   the app's signing certificate ([`origin`]); the app cannot choose it.
//! - The answer is the WebAuthn response JSON androidx expects
//!   ([`registration_json`], [`assertion_json`]), or the error's name
//!   ([`andruna_ipc::broker::passkey`]).

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use andruna_ipc::broker::{Caller, Reply, passkey as err};
use serde_json::{Value, json};

use crate::hello::Cancel;
use crate::{info, warn};

pub mod fetch;
mod webauthn;

pub use webauthn::{WindowsAuthenticator, api_version, platform_available};

/// How long an asset links answer is reused.
const LINKS_TTL: Duration = Duration::from_secs(3600);
/// How long a failed asset links fetch is remembered.
const LINKS_FAILURE_TTL: Duration = Duration::from_secs(60);
/// The longest request JSON taken from an app.
pub const MAX_REQUEST: usize = 64 * 1024;
/// The default and the longest time Windows' dialog waits (WebAuthn's
/// recommended range).
const DEFAULT_TIMEOUT_MS: u32 = 300_000;
const MAX_TIMEOUT_MS: u32 = 600_000;

/// The asset links relations that let an app use the site's credentials.
const RELATIONS: [&str; 2] = [
    "delegate_permission/common.get_login_creds",
    "delegate_permission/common.handle_all_urls",
];

/// WebAuthn's user verification requirement, as Windows numbers it.
pub mod uv {
    pub const ANY: u32 = 0;
    pub const REQUIRED: u32 = 1;
    pub const PREFERRED: u32 = 2;
    pub const DISCOURAGED: u32 = 3;
}

/// WebAuthn's authenticator attachment, as Windows numbers it.
pub mod attachment {
    pub const ANY: u32 = 0;
    pub const PLATFORM: u32 = 1;
    pub const CROSS_PLATFORM: u32 = 2;
}

/// WebAuthn's attestation conveyance preference, as Windows numbers it.
pub mod attestation {
    pub const ANY: u32 = 0;
    pub const NONE: u32 = 1;
    pub const INDIRECT: u32 = 2;
    pub const DIRECT: u32 = 3;
}

/// A credential a request names (`excludeCredentials`,
/// `allowCredentials`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub id: Vec<u8>,
    /// Windows' transport bits (`WEBAUTHN_CTAP_TRANSPORT_*`).
    pub transports: u32,
}

/// A registration request (`PublicKeyCredentialCreationOptionsJSON`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateRequest {
    pub rp_id: String,
    pub rp_name: String,
    pub user_id: Vec<u8>,
    pub user_name: String,
    pub user_display_name: String,
    pub challenge: Vec<u8>,
    /// COSE algorithms, in the relying party's order.
    pub algorithms: Vec<i32>,
    pub timeout_ms: u32,
    pub exclude: Vec<Descriptor>,
    pub attachment: u32,
    pub require_resident_key: bool,
    pub prefer_resident_key: bool,
    pub user_verification: u32,
    pub attestation: u32,
}

/// An assertion request (`PublicKeyCredentialRequestOptionsJSON`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetRequest {
    pub rp_id: String,
    pub challenge: Vec<u8>,
    pub timeout_ms: u32,
    pub allow: Vec<Descriptor>,
    pub user_verification: u32,
}

/// What Windows answered for a registration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registration {
    pub credential_id: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    pub attestation_object: Vec<u8>,
    /// Windows' transport bit of the authenticator used.
    pub transport: u32,
}

/// What Windows answered for an assertion.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Assertion {
    pub credential_id: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    pub signature: Vec<u8>,
    pub user_handle: Vec<u8>,
    pub transport: u32,
}

/// What sysd asks Windows. [`WindowsAuthenticator`] in sysd; tests give
/// another one to exercise the service without a person at the PC.
pub trait Authenticator: Send + Sync {
    /// `WebAuthNAuthenticatorMakeCredential` over window `hwnd`; an error
    /// name of [`andruna_ipc::broker::passkey`] on failure. Asks Windows
    /// to end once `cancel` is set; Windows may not do it.
    fn create(
        &self,
        hwnd: isize,
        request: &CreateRequest,
        client_data: &[u8],
        cancel: &Arc<Cancel>,
    ) -> Result<Registration, String>;
    /// `WebAuthNAuthenticatorGetAssertion` over window `hwnd`.
    fn get(
        &self,
        hwnd: isize,
        request: &GetRequest,
        client_data: &[u8],
        cancel: &Arc<Cancel>,
    ) -> Result<Assertion, String>;
}

/// Where the relying party's asset links come from: the network
/// ([`fetch::Https`]) in sysd.
pub trait AssetLinks: Send + Sync {
    /// The body of `https://<rp_id>/.well-known/assetlinks.json`, or why
    /// it could not be read.
    fn fetch(&self, rp_id: &str) -> Result<String, String>;
}

/// The SHA-256 digests (lowercase hex) of a package's signing
/// certificates.
pub type SignerLookup = Box<dyn Fn(&str) -> Vec<String> + Send + Sync>;

// --- base64url ----------------------------------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url without padding (WebAuthn's JSON encoding).
pub fn b64url(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        let chars = c.len() + 1;
        for i in 0..chars {
            s.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    s
}

/// Decodes base64url, also padded or in the standard alphabet (relying
/// parties send both).
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for ch in s.trim_end_matches('=').bytes() {
        let v = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    // A single leftover character carries no whole byte.
    if bits >= 6 {
        return None;
    }
    Some(out)
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

// --- rules --------------------------------------------------------------

/// Whether `id` may be a relying party id here: a lowercase domain name
/// with at least two labels (no IP address, port, path or bare host).
pub fn valid_rp_id(id: &str) -> bool {
    andruna_pkg::links::is_domain(id)
}

/// The app's WebAuthn origin, as Android's provider writes it:
/// `android:apk-key-hash:` and the base64url SHA-256 of the signing
/// certificate (`signer`, lowercase hex).
pub fn origin(signer: &str) -> Option<String> {
    let digest = hex_decode(signer).filter(|d| d.len() == 32)?;
    Some(format!("android:apk-key-hash:{}", b64url(&digest)))
}

/// The client data sysd writes for the app (WebAuthn's
/// `CollectedClientData`, in Android's field order).
pub fn client_data(create: bool, challenge: &[u8], origin: &str, package: &str) -> Vec<u8> {
    let kind = if create {
        "webauthn.create"
    } else {
        "webauthn.get"
    };
    // serde_json keeps the fields in this order (no sorted maps here):
    // written by hand so the bytes are exactly Android's.
    format!(
        "{{\"type\":{},\"challenge\":{},\"origin\":{},\"androidPackageName\":{}}}",
        Value::from(kind),
        Value::from(b64url(challenge)),
        Value::from(origin),
        Value::from(package),
    )
    .into_bytes()
}

/// Whether the asset links in `json` let `package`, signed by one of
/// `signers` (lowercase hex SHA-256), use the site's credentials.
pub fn links_allow(json: &str, package: &str, signers: &[String]) -> bool {
    statement_names(json, &RELATIONS, package, signers)
}

/// Whether a statement of the asset links in `json` gives one of
/// `relations` to `package`, signed by one of `signers`.
pub fn statement_names(json: &str, relations: &[&str], package: &str, signers: &[String]) -> bool {
    let Ok(Value::Array(statements)) = serde_json::from_str::<Value>(json) else {
        return false;
    };
    let delegates = |v: &Value| v.as_str().is_some_and(|v| relations.contains(&v));
    statements.iter().any(|s| {
        let relation_ok = s["relation"]
            .as_array()
            .is_some_and(|r| r.iter().any(delegates));
        let t = &s["target"];
        relation_ok
            && t["namespace"] == "android_app"
            && t["package_name"] == package
            && t["sha256_cert_fingerprints"].as_array().is_some_and(|fps| {
                fps.iter().filter_map(Value::as_str).any(|fp| {
                    let fp = fp.replace(':', "").to_ascii_lowercase();
                    signers.contains(&fp)
                })
            })
    })
}

fn transports(v: &Value) -> u32 {
    let mut bits = 0;
    for t in v.as_array().into_iter().flatten().filter_map(Value::as_str) {
        bits |= match t {
            "usb" => 0x1,
            "nfc" => 0x2,
            "ble" => 0x4,
            "internal" => 0x10,
            "hybrid" | "cable" => 0x20,
            _ => 0,
        };
    }
    bits
}

fn transport_names(bits: u32) -> Vec<&'static str> {
    [
        (0x1, "usb"),
        (0x2, "nfc"),
        (0x4, "ble"),
        (0x10, "internal"),
        (0x20, "hybrid"),
    ]
    .iter()
    .filter(|(b, _)| bits & b != 0)
    .map(|(_, n)| *n)
    .collect()
}

fn descriptors(v: &Value) -> Result<Vec<Descriptor>, &'static str> {
    let mut out = Vec::new();
    for d in v.as_array().into_iter().flatten() {
        if d["type"].as_str().unwrap_or("public-key") != "public-key" {
            continue;
        }
        let id = d["id"].as_str().and_then(b64url_decode).ok_or(err::DATA)?;
        out.push(Descriptor {
            id,
            transports: transports(&d["transports"]),
        });
    }
    Ok(out)
}

fn user_verification(v: &Value) -> u32 {
    match v.as_str() {
        Some("required") => uv::REQUIRED,
        Some("discouraged") => uv::DISCOURAGED,
        // WebAuthn's default.
        _ => uv::PREFERRED,
    }
}

fn timeout(v: &Value) -> u32 {
    match v.as_u64() {
        Some(t) if t > 0 => t.min(u64::from(MAX_TIMEOUT_MS)) as u32,
        _ => DEFAULT_TIMEOUT_MS,
    }
}

fn b64_field(v: &Value) -> Result<Vec<u8>, &'static str> {
    v.as_str().and_then(b64url_decode).ok_or(err::DATA)
}

/// Parses an app's registration request JSON; an error name for a
/// malformed one.
pub fn parse_create(json: &str) -> Result<CreateRequest, &'static str> {
    let v: Value = serde_json::from_str(json).map_err(|_| err::DATA)?;
    let rp_id = v["rp"]["id"].as_str().ok_or(err::DATA)?.to_string();
    let user = &v["user"];
    let challenge = b64_field(&v["challenge"])?;
    let user_id = b64_field(&user["id"])?;
    if challenge.is_empty() || user_id.is_empty() || user_id.len() > 64 {
        return Err(err::DATA);
    }
    let mut algorithms = Vec::new();
    for p in v["pubKeyCredParams"].as_array().into_iter().flatten() {
        if p["type"] == "public-key"
            && let Some(a) = p["alg"].as_i64()
            && let Ok(a) = i32::try_from(a)
        {
            algorithms.push(a);
        }
    }
    if algorithms.is_empty() {
        return Err(err::NOT_SUPPORTED);
    }
    let sel = &v["authenticatorSelection"];
    let resident = sel["residentKey"].as_str();
    let require_resident_key =
        resident == Some("required") || sel["requireResidentKey"].as_bool() == Some(true);
    Ok(CreateRequest {
        rp_name: v["rp"]["name"].as_str().unwrap_or(&rp_id).to_string(),
        rp_id,
        user_id,
        user_name: user["name"].as_str().unwrap_or_default().to_string(),
        user_display_name: user["displayName"].as_str().unwrap_or_default().to_string(),
        challenge,
        algorithms,
        timeout_ms: timeout(&v["timeout"]),
        exclude: descriptors(&v["excludeCredentials"])?,
        attachment: match sel["authenticatorAttachment"].as_str() {
            Some("platform") => attachment::PLATFORM,
            Some("cross-platform") => attachment::CROSS_PLATFORM,
            _ => attachment::ANY,
        },
        require_resident_key,
        prefer_resident_key: require_resident_key || resident == Some("preferred"),
        user_verification: user_verification(&sel["userVerification"]),
        attestation: match v["attestation"].as_str() {
            Some("indirect") => attestation::INDIRECT,
            Some("direct") | Some("enterprise") => attestation::DIRECT,
            _ => attestation::NONE,
        },
    })
}

/// Parses an app's assertion request JSON.
pub fn parse_get(json: &str) -> Result<GetRequest, &'static str> {
    let v: Value = serde_json::from_str(json).map_err(|_| err::DATA)?;
    let challenge = b64_field(&v["challenge"])?;
    if challenge.is_empty() {
        return Err(err::DATA);
    }
    Ok(GetRequest {
        rp_id: v["rpId"].as_str().ok_or(err::DATA)?.to_string(),
        challenge,
        timeout_ms: timeout(&v["timeout"]),
        allow: descriptors(&v["allowCredentials"])?,
        user_verification: user_verification(&v["userVerification"]),
    })
}

/// The credential's public key in a registration's authenticator data:
/// its COSE algorithm, and for a P-256 key its SubjectPublicKeyInfo (DER),
/// which androidx's `RegistrationResponseJSON` carries.
pub fn public_key(auth_data: &[u8]) -> Option<(i64, Option<Vec<u8>>)> {
    // rpIdHash (32), flags (1), signCount (4); attested credential data
    // (flag 0x40): aaguid (16), id length (2), id, COSE key.
    let flags = *auth_data.get(32)?;
    if flags & 0x40 == 0 {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([
        *auth_data.get(53)?,
        *auth_data.get(54)?,
    ]));
    let key = auth_data.get(55 + len..)?;
    let map = cose_map(key)?;
    let int = |k: i64| match map.iter().find(|(key, _)| *key == k) {
        Some((_, Cbor::Int(v))) => Some(*v),
        _ => None,
    };
    let bytes = |k: i64| match map.iter().find(|(key, _)| *key == k) {
        Some((_, Cbor::Bytes(v))) => Some(v.clone()),
        _ => None,
    };
    let alg = int(3)?;
    // kty EC2, crv P-256: the uncompressed point after the fixed prefix.
    let spki = if int(1) == Some(2) && int(-1) == Some(1) {
        match (bytes(-2), bytes(-3)) {
            (Some(x), Some(y)) if x.len() == 32 && y.len() == 32 => {
                let mut d = P256_SPKI_PREFIX.to_vec();
                d.push(4);
                d.extend_from_slice(&x);
                d.extend_from_slice(&y);
                Some(d)
            }
            _ => None,
        }
    } else {
        None
    };
    Some((alg, spki))
}

/// The DER of a P-256 SubjectPublicKeyInfo up to its point.
const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

enum Cbor {
    Int(i64),
    Bytes(Vec<u8>),
    Other,
}

/// The integer-keyed entries of the CBOR map at the start of `b` (a COSE
/// key: integers and byte strings only).
fn cose_map(b: &[u8]) -> Option<Vec<(i64, Cbor)>> {
    let mut pos = 0;
    let (major, n) = cbor_head(b, &mut pos)?;
    if major != 5 || n > 32 {
        return None;
    }
    let mut out = Vec::new();
    for _ in 0..n {
        let key = match cbor_item(b, &mut pos)? {
            Cbor::Int(k) => k,
            _ => return None,
        };
        out.push((key, cbor_item(b, &mut pos)?));
    }
    Some(out)
}

fn cbor_head(b: &[u8], pos: &mut usize) -> Option<(u8, u64)> {
    let first = *b.get(*pos)?;
    *pos += 1;
    let info = first & 0x1f;
    let n = match info {
        0..=23 => u64::from(info),
        24 => {
            let v = u64::from(*b.get(*pos)?);
            *pos += 1;
            v
        }
        25 => {
            let v = u64::from(u16::from_be_bytes([*b.get(*pos)?, *b.get(*pos + 1)?]));
            *pos += 2;
            v
        }
        _ => return None,
    };
    Some((first >> 5, n))
}

fn cbor_item(b: &[u8], pos: &mut usize) -> Option<Cbor> {
    let (major, n) = cbor_head(b, pos)?;
    Some(match major {
        0 => Cbor::Int(n as i64),
        1 => Cbor::Int(-1 - n as i64),
        2 | 3 => {
            let end = pos.checked_add(n as usize)?;
            let v = b.get(*pos..end)?.to_vec();
            *pos = end;
            if major == 2 {
                Cbor::Bytes(v)
            } else {
                Cbor::Other
            }
        }
        _ => return None,
    })
}

fn attachment_name(transport: u32) -> &'static str {
    if transport & 0x10 != 0 {
        "platform"
    } else {
        "cross-platform"
    }
}

/// androidx's `RegistrationResponseJSON` for a registration.
pub fn registration_json(r: &Registration, client_data: &[u8]) -> String {
    let mut response = json!({
        "clientDataJSON": b64url(client_data),
        "attestationObject": b64url(&r.attestation_object),
        "authenticatorData": b64url(&r.authenticator_data),
        "transports": transport_names(r.transport),
    });
    if let Some((alg, spki)) = public_key(&r.authenticator_data) {
        response["publicKeyAlgorithm"] = json!(alg);
        if let Some(spki) = spki {
            response["publicKey"] = json!(b64url(&spki));
        }
    }
    let id = b64url(&r.credential_id);
    json!({
        "id": id,
        "rawId": id,
        "type": "public-key",
        "authenticatorAttachment": attachment_name(r.transport),
        "response": response,
        "clientExtensionResults": {},
    })
    .to_string()
}

/// androidx's `AuthenticationResponseJSON` for an assertion.
pub fn assertion_json(a: &Assertion, client_data: &[u8]) -> String {
    let mut response = json!({
        "clientDataJSON": b64url(client_data),
        "authenticatorData": b64url(&a.authenticator_data),
        "signature": b64url(&a.signature),
    });
    if !a.user_handle.is_empty() {
        response["userHandle"] = json!(b64url(&a.user_handle));
    }
    let id = b64url(&a.credential_id);
    json!({
        "id": id,
        "rawId": id,
        "type": "public-key",
        "authenticatorAttachment": attachment_name(a.transport),
        "response": response,
        "clientExtensionResults": {},
    })
    .to_string()
}

// --- the service --------------------------------------------------------

struct Active;

/// A cancel whose request does not run: it comes yet, or was answered.
struct Early {
    package: String,
    pid: u32,
    request: u32,
    at: Instant,
}

/// How long and how many of them are kept.
const EARLY_KEPT: Duration = Duration::from_secs(10);
const EARLY_MAX: usize = 32;

/// A request in [`PasskeyService::running`], until it is answered.
struct Running<'a>(&'a PasskeyService, Arc<Cancel>);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(_, _, c)| !Arc::ptr_eq(c, &self.1));
    }
}

/// Frees the place of the request Windows showed, also after a panic.
struct Showing(Arc<Mutex<Option<Active>>>);

impl Drop for Showing {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// How long Windows gets to end a request the app canceled. Some Windows
/// builds accept the cancel and keep their dialog: the app is answered
/// then, as Android answers a cancel at once.
const CANCEL_GRACE: Duration = Duration::from_secs(2);

type Cached = (Instant, Result<String, String>);

pub struct PasskeyService {
    authenticator: Arc<dyn Authenticator>,
    links: Mutex<Arc<dyn AssetLinks>>,
    signers: SignerLookup,
    window_of: crate::hello::WindowLookup,
    cache: Mutex<HashMap<String, Cached>>,
    /// The request Windows shows now: one at a time, also one the app
    /// canceled and Windows did not end yet.
    active: Arc<Mutex<Option<Active>>>,
    /// The requests that run, also those still checked: what cancels them.
    running: Mutex<Vec<(String, u32, Arc<Cancel>)>>,
    /// Cancels that came before their request: each call has a thread of its
    /// own. Taken with `running` held.
    early: Mutex<VecDeque<Early>>,
}

fn fail(error: &str) -> Reply {
    Reply::Passkey {
        error: error.to_string(),
        json: String::new(),
    }
}

impl PasskeyService {
    pub fn new(
        authenticator: Box<dyn Authenticator>,
        links: Arc<dyn AssetLinks>,
        signers: SignerLookup,
        window_of: crate::hello::WindowLookup,
    ) -> Arc<Self> {
        Arc::new(Self {
            authenticator: authenticator.into(),
            links: Mutex::new(links),
            signers,
            window_of,
            cache: Mutex::new(HashMap::new()),
            active: Arc::new(Mutex::new(None)),
            running: Mutex::new(Vec::new()),
            early: Mutex::new(VecDeque::new()),
        })
    }

    /// Replaces where asset links come from, and forgets the answers kept
    /// (a test's relying party, which has no site).
    pub fn set_links(&self, links: Arc<dyn AssetLinks>) {
        *self.links.lock().unwrap_or_else(|e| e.into_inner()) = links;
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn links(&self, rp_id: &str) -> Result<String, String> {
        {
            let c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, r)) = c.get(rp_id) {
                let ttl = if r.is_ok() {
                    LINKS_TTL
                } else {
                    LINKS_FAILURE_TTL
                };
                if at.elapsed() < ttl {
                    return r.clone();
                }
            }
        }
        let source = self.links.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let r = source.fetch(rp_id);
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(rp_id.to_string(), (Instant::now(), r.clone()));
        r
    }

    /// Checks that `rp_id` names the caller's app; its origin.
    fn check(&self, caller: &Caller, rp_id: &str) -> Result<String, &'static str> {
        if !valid_rp_id(rp_id) {
            info!("passkey_bad_rp", package = caller.package, rp = rp_id);
            return Err(err::SECURITY);
        }
        let signers = (self.signers)(&caller.package);
        let Some(origin) = signers.first().and_then(|s| origin(s)) else {
            warn!("passkey_no_signer", package = caller.package);
            return Err(err::SECURITY);
        };
        match self.links(rp_id) {
            Ok(body) if links_allow(&body, &caller.package, &signers) => Ok(origin),
            Ok(_) => {
                info!("passkey_not_linked", package = caller.package, rp = rp_id);
                Err(err::SECURITY)
            }
            Err(e) => {
                info!(
                    "passkey_links_unreadable",
                    package = caller.package,
                    rp = rp_id,
                    error = e
                );
                Err(err::SECURITY)
            }
        }
    }

    /// Answers a `Passkey` call: a registration with `create`, else an
    /// assertion.
    pub fn call(&self, caller: &Caller, request: u32, create: bool, json: &str) -> Reply {
        let started = Instant::now();
        let r = self.run(caller, request, create, json);
        let error = match &r {
            Reply::Passkey { error, .. } => error.as_str(),
            _ => "",
        };
        info!(
            "passkey_request",
            package = caller.package,
            request = request,
            create = create,
            error = error,
            ms = started.elapsed().as_millis()
        );
        r
    }

    fn run(&self, caller: &Caller, request: u32, create: bool, json: &str) -> Reply {
        let cancel = Arc::new(Cancel::default());
        {
            let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
            running.push((caller.package.clone(), request, cancel.clone()));
            let mut early = self.early.lock().unwrap_or_else(|e| e.into_inner());
            early.retain(|e| e.at.elapsed() < EARLY_KEPT);
            if let Some(i) = early.iter().position(|e| {
                e.package == caller.package && e.pid == caller.pid && e.request == request
            }) {
                early.remove(i);
                cancel.cancel();
            }
        }
        let _running = Running(self, cancel.clone());
        if cancel.is_canceled() {
            return fail(err::ABORT);
        }
        if json.len() > MAX_REQUEST {
            return fail(err::DATA);
        }
        enum Parsed {
            Create(CreateRequest),
            Get(GetRequest),
        }
        let parsed = if create {
            parse_create(json).map(Parsed::Create)
        } else {
            parse_get(json).map(Parsed::Get)
        };
        let parsed = match parsed {
            Ok(p) => p,
            Err(e) => return fail(e),
        };
        let (rp_id, challenge) = match &parsed {
            Parsed::Create(c) => (&c.rp_id, &c.challenge),
            Parsed::Get(g) => (&g.rp_id, &g.challenge),
        };
        let origin = match self.check(caller, rp_id) {
            Ok(o) => o,
            Err(e) => return fail(e),
        };
        let client_data = client_data(create, challenge, &origin, &caller.package);
        if cancel.is_canceled() {
            return fail(err::ABORT);
        }
        let Some(hwnd) = (self.window_of)(&caller.package) else {
            info!("passkey_no_window", package = caller.package);
            return fail(err::NOT_ALLOWED);
        };
        {
            let mut a = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if cancel.is_canceled() {
                // While the site was asked: Windows shows nothing.
                return fail(err::ABORT);
            }
            if a.is_some() {
                return fail(err::NOT_ALLOWED);
            }
            *a = Some(Active);
        }
        let showing = Showing(self.active.clone());
        let authenticator = self.authenticator.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let asked = cancel.clone();
        std::thread::spawn(move || {
            let answer = match &parsed {
                Parsed::Create(c) => authenticator
                    .create(hwnd, c, &client_data, &asked)
                    .map(|r| registration_json(&r, &client_data)),
                Parsed::Get(g) => authenticator
                    .get(hwnd, g, &client_data, &asked)
                    .map(|a| assertion_json(&a, &client_data)),
            };
            drop(showing);
            // Nobody listens once the app was told of its cancel.
            let _ = tx.send(answer);
        });
        let mut canceled: Option<Instant> = None;
        let answer = loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(a) => break a,
                Err(RecvTimeoutError::Disconnected) => break Err(err::UNKNOWN.to_string()),
                Err(RecvTimeoutError::Timeout) if cancel.is_canceled() => {
                    if canceled.get_or_insert_with(Instant::now).elapsed() >= CANCEL_GRACE {
                        warn!("passkey_cancel_ignored", package = caller.package);
                        break Err(err::ABORT.to_string());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        match answer {
            _ if cancel.is_canceled() => fail(err::ABORT),
            Ok(json) => Reply::Passkey {
                error: String::new(),
                json,
            },
            Err(e) => fail(&e),
        }
    }

    /// Cancels `caller`'s request `request`, also when it comes after this.
    pub fn cancel(&self, caller: &Caller, request: u32) {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let mut found = false;
        for (package, number, cancel) in running.iter() {
            if *package == caller.package && *number == request {
                cancel.cancel();
                found = true;
            }
        }
        if !found {
            let mut early = self.early.lock().unwrap_or_else(|e| e.into_inner());
            if early.len() >= EARLY_MAX {
                early.pop_front();
            }
            early.push_back(Early {
                package: caller.package.clone(),
                pid: caller.pid,
                request,
                at: Instant::now(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows as some builds are: the cancel changes nothing, the request
    /// ends when the test says so.
    struct Deaf(Arc<std::sync::atomic::AtomicBool>);

    impl Deaf {
        fn wait<T>(&self) -> Result<T, String> {
            while !self.0.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err::NOT_ALLOWED.to_string())
        }
    }

    impl Authenticator for Deaf {
        fn create(
            &self,
            _: isize,
            _: &CreateRequest,
            _: &[u8],
            _: &Arc<Cancel>,
        ) -> Result<Registration, String> {
            self.wait()
        }
        fn get(
            &self,
            _: isize,
            _: &GetRequest,
            _: &[u8],
            _: &Arc<Cancel>,
        ) -> Result<Assertion, String> {
            self.wait()
        }
    }

    struct Links(String);

    impl AssetLinks for Links {
        fn fetch(&self, _: &str) -> Result<String, String> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_cancel_windows_ignores_is_answered_and_its_request_stays_the_only_one() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let signer = "ab".repeat(32);
        let fp = vec!["AB"; 32].join(":");
        let links = format!(
            r#"[{{"relation":["delegate_permission/common.get_login_creds"],
                 "target":{{"namespace":"android_app","package_name":"com.example.bank",
                 "sha256_cert_fingerprints":["{fp}"]}}}}]"#
        );
        let ended = Arc::new(AtomicBool::new(false));
        let service = PasskeyService::new(
            Box::new(Deaf(ended.clone())),
            Arc::new(Links(links)),
            Box::new(move |_| vec![signer.clone()]),
            Box::new(|_| Some(1)),
        );
        let caller = Caller {
            uid: 10001,
            package: "com.example.bank".into(),
            pid: 0,
        };
        let error = |r: Reply| match r {
            Reply::Passkey { error, .. } => error,
            r => panic!("{r:?}"),
        };
        let get = r#"{"challenge":"AAAA","rpId":"example.com"}"#;
        let (s, c) = (service.clone(), caller.clone());
        let first = std::thread::spawn(move || s.call(&c, 7, false, get));
        let start = Instant::now();
        while service.active.lock().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(10), "never asked");
            std::thread::sleep(Duration::from_millis(5));
        }
        let canceled = Instant::now();
        service.cancel(&caller, 7);
        assert_eq!(error(first.join().unwrap()), err::ABORT);
        assert!(canceled.elapsed() < Duration::from_secs(10));
        // Windows still shows it, so there is no place for another.
        assert_eq!(
            error(service.call(&caller, 8, false, get)),
            err::NOT_ALLOWED
        );
        assert!(service.active.lock().unwrap().is_some());
        ended.store(true, Ordering::SeqCst);
        let start = Instant::now();
        while service.active.lock().unwrap().is_some() {
            assert!(start.elapsed() < Duration::from_secs(10), "place not freed");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A site that answers once the test says so.
    struct Slow(
        Mutex<std::sync::mpsc::Receiver<()>>,
        std::sync::mpsc::Sender<()>,
    );

    impl AssetLinks for Slow {
        fn fetch(&self, _: &str) -> Result<String, String> {
            self.1.send(()).unwrap();
            self.0.lock().unwrap().recv().unwrap();
            let fp = vec!["AB"; 32].join(":");
            Ok(format!(
                r#"[{{"relation":["delegate_permission/common.get_login_creds"],
                     "target":{{"namespace":"android_app","package_name":"com.example.bank",
                     "sha256_cert_fingerprints":["{fp}"]}}}}]"#
            ))
        }
    }

    #[test]
    fn a_cancel_while_the_site_is_asked_shows_nothing() {
        let (answer, wait) = std::sync::mpsc::channel();
        let (tx, asked) = std::sync::mpsc::channel();
        let service = PasskeyService::new(
            // Answers at once: with something else than the cancel.
            Box::new(Deaf(Arc::new(true.into()))),
            Arc::new(Slow(Mutex::new(wait), tx)),
            Box::new(|_| vec!["ab".repeat(32)]),
            Box::new(|_| panic!("a window for a canceled request")),
        );
        let caller = Caller {
            uid: 10001,
            package: "com.example.bank".into(),
            pid: 0,
        };
        let get = r#"{"challenge":"AAAA","rpId":"example.com"}"#;
        let (s, c) = (service.clone(), caller.clone());
        let first = std::thread::spawn(move || s.call(&c, 7, false, get));
        asked.recv_timeout(Duration::from_secs(10)).unwrap();
        service.cancel(&caller, 7);
        answer.send(()).unwrap();
        match first.join().expect("no window is asked for") {
            Reply::Passkey { error, .. } => assert_eq!(error, err::ABORT),
            r => panic!("{r:?}"),
        }
        assert!(service.running.lock().unwrap().is_empty());
    }

    /// The app's cancel is served on a thread of its own and may come first.
    #[test]
    fn a_cancel_that_overtakes_its_request_counts() {
        let service = PasskeyService::new(
            Box::new(Deaf(Arc::new(true.into()))),
            Arc::new(Links("[]".into())),
            Box::new(|_| vec!["ab".repeat(32)]),
            Box::new(|_| Some(1)),
        );
        let app = |pid| Caller {
            uid: 10001,
            package: "com.example.bank".into(),
            pid,
        };
        let get = r#"{"challenge":"AAAA","rpId":"example.com"}"#;
        let ask = |pid, request| match service.call(&app(pid), request, false, get) {
            Reply::Passkey { error, .. } => error,
            r => panic!("{r:?}"),
        };
        service.cancel(&app(1), 7);
        assert_eq!(ask(1, 8), err::SECURITY, "another request");
        assert_eq!(ask(2, 7), err::SECURITY, "of another process");
        assert_eq!(ask(1, 7), err::ABORT);
        // It counts once, and only so many are kept.
        assert_eq!(ask(1, 7), err::SECURITY);
        for request in 0..1000 {
            service.cancel(&app(1), request);
        }
        assert_eq!(ask(1, 0), err::SECURITY);
        assert_eq!(ask(1, 999), err::ABORT);
    }

    #[test]
    fn base64url_round_trips() {
        for n in 0..40u8 {
            let data: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(b64url_decode(&b64url(&data)).unwrap(), data);
        }
        assert_eq!(b64url(b"\xfb\xff"), "-_8");
        assert_eq!(b64url_decode("+/8=").unwrap(), b"\xfb\xff");
        assert_eq!(b64url_decode("A"), None);
        assert_eq!(b64url_decode("a b"), None);
    }

    #[test]
    fn relying_party_ids_are_domain_names() {
        for ok in [
            "example.com",
            "login.bank.co.il",
            "passkeys.andruna.invalid",
            "a-1.b2.io",
        ] {
            assert!(valid_rp_id(ok), "{ok}");
        }
        for bad in [
            "",
            "localhost",
            "127.0.0.1",
            "example.com:443",
            "example.com/x",
            "Example.com",
            "-a.com",
            "a..com",
            "https://example.com",
        ] {
            assert!(!valid_rp_id(bad), "{bad}");
        }
    }

    #[test]
    fn origin_is_the_signing_certificate_hash() {
        let signer = "00".repeat(31) + "ff";
        assert_eq!(
            origin(&signer).unwrap(),
            format!(
                "android:apk-key-hash:{}",
                b64url(&hex_decode(&signer).unwrap())
            )
        );
        assert_eq!(origin("abc"), None);
        assert_eq!(origin(&"00".repeat(20)), None);
    }

    #[test]
    fn asset_links_name_the_package_and_its_certificate() {
        let signer = "ab".repeat(32);
        let fp = vec!["AB"; 32].join(":");
        let links = format!(
            r#"[{{"relation":["delegate_permission/common.get_login_creds"],
                 "target":{{"namespace":"android_app","package_name":"com.example.bank",
                 "sha256_cert_fingerprints":["{fp}"]}}}}]"#
        );
        let signers = vec![signer.clone()];
        assert!(links_allow(&links, "com.example.bank", &signers));
        assert!(!links_allow(&links, "com.example.other", &signers));
        assert!(!links_allow(&links, "com.example.bank", &["cd".repeat(32)]));
        let web_only = links.replace("android_app", "web");
        assert!(!links_allow(&web_only, "com.example.bank", &signers));
        let other_relation = links.replace("get_login_creds", "use_as_origin");
        assert!(!links_allow(&other_relation, "com.example.bank", &signers));
        let all_urls = links.replace("get_login_creds", "handle_all_urls");
        assert!(links_allow(&all_urls, "com.example.bank", &signers));
        assert!(!links_allow("not json", "com.example.bank", &signers));
        assert!(!links_allow("{}", "com.example.bank", &signers));
    }

    #[test]
    fn client_data_is_androids() {
        let c = client_data(
            true,
            &[1, 2, 3],
            "android:apk-key-hash:AQ",
            "com.example.bank",
        );
        assert_eq!(
            String::from_utf8(c).unwrap(),
            "{\"type\":\"webauthn.create\",\"challenge\":\"AQID\",\
             \"origin\":\"android:apk-key-hash:AQ\",\"androidPackageName\":\"com.example.bank\"}"
        );
        let g = client_data(false, &[1], "o", "p");
        assert!(
            String::from_utf8(g)
                .unwrap()
                .starts_with("{\"type\":\"webauthn.get\"")
        );
    }

    #[test]
    fn requests_parse_as_androidx_sends_them() {
        let c = parse_create(
            r#"{"challenge":"AAEC","rp":{"id":"example.com","name":"Example"},
                "user":{"id":"dXNlcg","name":"a@example.com","displayName":"A"},
                "pubKeyCredParams":[{"type":"public-key","alg":-7},{"type":"public-key","alg":-257}],
                "timeout":60000,
                "excludeCredentials":[{"type":"public-key","id":"AQ","transports":["internal","hybrid"]}],
                "authenticatorSelection":{"authenticatorAttachment":"platform",
                    "residentKey":"required","userVerification":"required"},
                "attestation":"none"}"#,
        )
        .unwrap();
        assert_eq!(c.rp_id, "example.com");
        assert_eq!(c.rp_name, "Example");
        assert_eq!(c.user_id, b"user");
        assert_eq!(c.challenge, vec![0, 1, 2]);
        assert_eq!(c.algorithms, vec![-7, -257]);
        assert_eq!(c.timeout_ms, 60_000);
        assert_eq!(
            c.exclude,
            vec![Descriptor {
                id: vec![1],
                transports: 0x30
            }]
        );
        assert_eq!(c.attachment, attachment::PLATFORM);
        assert!(c.require_resident_key && c.prefer_resident_key);
        assert_eq!(c.user_verification, uv::REQUIRED);
        assert_eq!(c.attestation, attestation::NONE);

        let g = parse_get(
            r#"{"challenge":"AAEC","rpId":"example.com","allowCredentials":[],
                "userVerification":"preferred"}"#,
        )
        .unwrap();
        assert_eq!(g.rp_id, "example.com");
        assert_eq!(g.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert_eq!(g.user_verification, uv::PREFERRED);

        assert_eq!(parse_get("{}"), Err(err::DATA));
        assert_eq!(parse_get("[1"), Err(err::DATA));
        assert_eq!(
            parse_create(r#"{"challenge":"AA","rp":{"id":"a.com"},"user":{"id":"AA"}}"#),
            Err(err::NOT_SUPPORTED)
        );
    }

    /// Authenticator data with an attested P-256 credential.
    pub fn auth_data_with_key(cred_id: &[u8]) -> Vec<u8> {
        let mut d = vec![7u8; 32];
        d.push(0x45); // UP, UV, AT
        d.extend_from_slice(&[0, 0, 0, 1]);
        d.extend_from_slice(&[0u8; 16]);
        d.extend_from_slice(&(cred_id.len() as u16).to_be_bytes());
        d.extend_from_slice(cred_id);
        // {1: 2, 3: -7, -1: 1, -2: x, -3: y}
        d.extend_from_slice(&[0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
        d.extend_from_slice(&[0x11; 32]);
        d.extend_from_slice(&[0x22, 0x58, 0x20]);
        d.extend_from_slice(&[0x22; 32]);
        d
    }

    #[test]
    fn the_public_key_comes_from_the_authenticator_data() {
        let (alg, spki) = public_key(&auth_data_with_key(&[9, 9])).unwrap();
        assert_eq!(alg, -7);
        let spki = spki.unwrap();
        assert_eq!(spki.len(), 91);
        assert_eq!(&spki[..26], &P256_SPKI_PREFIX);
        assert_eq!(spki[26], 4);
        assert_eq!(&spki[27..59], &[0x11; 32]);
        assert_eq!(&spki[59..], &[0x22; 32]);
        // No attested credential data: nothing.
        let mut plain = vec![7u8; 32];
        plain.extend_from_slice(&[0x05, 0, 0, 0, 1]);
        assert_eq!(public_key(&plain), None);
        assert_eq!(public_key(&[]), None);
    }

    #[test]
    fn responses_are_webauthn_json() {
        let r = Registration {
            credential_id: vec![9, 9],
            authenticator_data: auth_data_with_key(&[9, 9]),
            attestation_object: vec![0xa0],
            transport: 0x10,
        };
        let v: Value = serde_json::from_str(&registration_json(&r, b"{}")).unwrap();
        assert_eq!(v["id"], "CQk");
        assert_eq!(v["rawId"], "CQk");
        assert_eq!(v["type"], "public-key");
        assert_eq!(v["authenticatorAttachment"], "platform");
        assert_eq!(v["response"]["clientDataJSON"], "e30");
        assert_eq!(v["response"]["attestationObject"], "oA");
        assert_eq!(v["response"]["transports"], json!(["internal"]));
        assert_eq!(v["response"]["publicKeyAlgorithm"], -7);
        assert!(v["response"]["publicKey"].as_str().unwrap().len() > 100);

        let a = Assertion {
            credential_id: vec![9],
            authenticator_data: vec![1; 37],
            signature: vec![2; 70],
            user_handle: b"user".to_vec(),
            transport: 0x20,
        };
        let v: Value = serde_json::from_str(&assertion_json(&a, b"{}")).unwrap();
        assert_eq!(v["authenticatorAttachment"], "cross-platform");
        assert_eq!(v["response"]["userHandle"], "dXNlcg");
        assert_eq!(v["response"]["signature"], b64url(&[2; 70]));
    }
}
