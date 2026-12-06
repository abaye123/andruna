//! Windows' WebAuthn API (`webauthn.dll`) for [`super::PasskeyService`]:
//! a registration or an assertion over the app's task window, through
//! the `windows` crate. Every `unsafe` call is here.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use andruna_ipc::broker::passkey as err;
use windows::Win32::Foundation::HWND;
use windows::Win32::Networking::WindowsWebServices::{
    WEBAUTHN_ASSERTION, WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS,
    WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS, WEBAUTHN_CLIENT_DATA,
    WEBAUTHN_COSE_CREDENTIAL_PARAMETER, WEBAUTHN_COSE_CREDENTIAL_PARAMETERS,
    WEBAUTHN_CREDENTIAL_ATTESTATION, WEBAUTHN_CREDENTIAL_EX, WEBAUTHN_CREDENTIAL_LIST,
    WEBAUTHN_RP_ENTITY_INFORMATION, WEBAUTHN_USER_ENTITY_INFORMATION,
    WebAuthNAuthenticatorGetAssertion, WebAuthNAuthenticatorMakeCredential,
    WebAuthNCancelCurrentOperation, WebAuthNFreeAssertion, WebAuthNFreeCredentialAttestation,
    WebAuthNGetApiVersionNumber, WebAuthNGetCancellationId, WebAuthNGetErrorName,
    WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable,
};
use windows::core::{GUID, HRESULT, HSTRING, PCWSTR, w};

use super::{Assertion, Authenticator, CreateRequest, Descriptor, GetRequest, Registration};
use crate::hello::Cancel;

/// `WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY`.
const PUBLIC_KEY: PCWSTR = w!("public-key");
/// `WEBAUTHN_HASH_ALGORITHM_SHA_256`.
const SHA_256: PCWSTR = w!("SHA-256");
/// The structure versions this code fills (the API's first version of
/// each, and version 4 of the options: Windows 10 21H2 and later).
const ENTITY_VERSION: u32 = 1;
const PARAMETER_VERSION: u32 = 1;
const CLIENT_DATA_VERSION: u32 = 1;
const CREDENTIAL_EX_VERSION: u32 = 1;
const OPTIONS_VERSION: u32 = 4;
/// `NTE_USER_CANCELLED`: the user closed Windows' dialog.
const NTE_USER_CANCELLED: HRESULT = HRESULT(0x8009_0036_u32 as i32);
/// `NTE_NOT_FOUND`: no credential of the relying party.
const NTE_NOT_FOUND: HRESULT = HRESULT(0x8009_0011_u32 as i32);

/// Windows' WebAuthn API.
pub struct WindowsAuthenticator;

/// The API version `webauthn.dll` reports (0: none).
pub fn api_version() -> u32 {
    // SAFETY: no arguments; reads the DLL's version.
    unsafe { WebAuthNGetApiVersionNumber() }
}

/// Whether Windows has a platform authenticator that verifies the user
/// (Windows Hello).
pub fn platform_available() -> bool {
    // SAFETY: no arguments; the answer is returned by value.
    unsafe { WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable() }
        .map(|b| b.as_bool())
        .unwrap_or(false)
}

/// The error name of a failed call.
fn error_name(e: &windows::core::Error, cancel: &Cancel) -> String {
    let hr = e.code();
    if cancel.is_canceled() {
        return err::ABORT.to_string();
    }
    if hr == NTE_USER_CANCELLED {
        return err::USER_CANCELED.to_string();
    }
    if hr == NTE_NOT_FOUND {
        return err::NO_CREDENTIAL.to_string();
    }
    // SAFETY: returns a static string of webauthn.dll for any HRESULT.
    let name = unsafe { WebAuthNGetErrorName(hr) };
    if name.is_null() {
        return err::UNKNOWN.to_string();
    }
    // SAFETY: a NUL-terminated static string, not null.
    unsafe { name.to_string() }.unwrap_or_else(|_| err::UNKNOWN.to_string())
}

/// Calls `WebAuthNCancelCurrentOperation` for `id` once `cancel` is set,
/// until the operation ends (`done`).
fn watch_cancel(id: GUID, cancel: &Arc<Cancel>, done: &Arc<AtomicBool>) {
    let cancel = cancel.clone();
    let done = done.clone();
    std::thread::spawn(move || {
        while !done.load(Ordering::SeqCst) {
            if cancel.is_canceled() {
                // SAFETY: `id` is a cancellation id of this process.
                let _ = unsafe { WebAuthNCancelCurrentOperation(&id) };
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
}

/// Credential descriptors for a `WEBAUTHN_CREDENTIAL_LIST`, with the
/// storage their pointers point into.
struct List {
    items: Vec<WEBAUTHN_CREDENTIAL_EX>,
    ptrs: Vec<*mut WEBAUTHN_CREDENTIAL_EX>,
    list: WEBAUTHN_CREDENTIAL_LIST,
}

impl List {
    /// `ds` must outlive the list: its ids are pointed to.
    fn new(ds: &[Descriptor]) -> Box<Self> {
        let mut l = Box::new(List {
            items: ds
                .iter()
                .map(|d| WEBAUTHN_CREDENTIAL_EX {
                    dwVersion: CREDENTIAL_EX_VERSION,
                    cbId: d.id.len() as u32,
                    pbId: d.id.as_ptr() as *mut u8,
                    pwszCredentialType: PUBLIC_KEY,
                    dwTransports: d.transports,
                })
                .collect(),
            ptrs: Vec::new(),
            list: WEBAUTHN_CREDENTIAL_LIST::default(),
        });
        l.ptrs = l.items.iter_mut().map(|i| i as *mut _).collect();
        l.list = WEBAUTHN_CREDENTIAL_LIST {
            cCredentials: l.ptrs.len() as u32,
            ppCredentials: l.ptrs.as_mut_ptr(),
        };
        l
    }

    fn ptr(&mut self) -> *mut WEBAUTHN_CREDENTIAL_LIST {
        if self.items.is_empty() {
            std::ptr::null_mut()
        } else {
            &mut self.list
        }
    }
}

/// Copies `n` bytes at `p` (empty for a null pointer).
///
/// # Safety
/// `p` points to `n` readable bytes, or is null.
unsafe fn bytes(p: *const u8, n: u32) -> Vec<u8> {
    if p.is_null() || n == 0 {
        return Vec::new();
    }
    // SAFETY: the caller's guarantee.
    unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec()
}

fn client_data_struct(client_data: &[u8]) -> WEBAUTHN_CLIENT_DATA {
    WEBAUTHN_CLIENT_DATA {
        dwVersion: CLIENT_DATA_VERSION,
        cbClientDataJSON: client_data.len() as u32,
        pbClientDataJSON: client_data.as_ptr() as *mut u8,
        pwszHashAlgId: SHA_256,
    }
}

impl Authenticator for WindowsAuthenticator {
    fn create(
        &self,
        hwnd: isize,
        r: &CreateRequest,
        client_data: &[u8],
        cancel: &Arc<Cancel>,
    ) -> Result<Registration, String> {
        let rp_id = HSTRING::from(r.rp_id.as_str());
        let rp_name = HSTRING::from(r.rp_name.as_str());
        let user_name = HSTRING::from(r.user_name.as_str());
        let display = HSTRING::from(r.user_display_name.as_str());
        let rp = WEBAUTHN_RP_ENTITY_INFORMATION {
            dwVersion: ENTITY_VERSION,
            pwszId: PCWSTR(rp_id.as_ptr()),
            pwszName: PCWSTR(rp_name.as_ptr()),
            pwszIcon: PCWSTR::null(),
        };
        let user = WEBAUTHN_USER_ENTITY_INFORMATION {
            dwVersion: ENTITY_VERSION,
            cbId: r.user_id.len() as u32,
            pbId: r.user_id.as_ptr() as *mut u8,
            pwszName: PCWSTR(user_name.as_ptr()),
            pwszIcon: PCWSTR::null(),
            pwszDisplayName: PCWSTR(display.as_ptr()),
        };
        let mut params: Vec<WEBAUTHN_COSE_CREDENTIAL_PARAMETER> = r
            .algorithms
            .iter()
            .map(|a| WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
                dwVersion: PARAMETER_VERSION,
                pwszCredentialType: PUBLIC_KEY,
                lAlg: *a,
            })
            .collect();
        let cose = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
            cCredentialParameters: params.len() as u32,
            pCredentialParameters: params.as_mut_ptr(),
        };
        let cd = client_data_struct(client_data);
        let mut exclude = List::new(&r.exclude);
        // SAFETY: no arguments; a new GUID by value.
        let mut id = unsafe { WebAuthNGetCancellationId() }.unwrap_or_default();
        let options = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS {
            dwVersion: OPTIONS_VERSION,
            dwTimeoutMilliseconds: r.timeout_ms,
            dwAuthenticatorAttachment: r.attachment,
            bRequireResidentKey: r.require_resident_key.into(),
            dwUserVerificationRequirement: r.user_verification,
            dwAttestationConveyancePreference: r.attestation,
            pCancellationId: &mut id,
            pExcludeCredentialList: exclude.ptr(),
            bPreferResidentKey: r.prefer_resident_key.into(),
            ..Default::default()
        };
        let done = Arc::new(AtomicBool::new(false));
        watch_cancel(id, cancel, &done);
        // SAFETY: every structure and the strings, ids and lists they point
        // to live until the call returns; `hwnd` is the app's task window,
        // a top-level window of this process.
        let result = unsafe {
            WebAuthNAuthenticatorMakeCredential(
                HWND(hwnd as *mut _),
                &rp,
                &user,
                &cose,
                &cd,
                Some(&options as *const _),
            )
        };
        done.store(true, Ordering::SeqCst);
        let p = result.map_err(|e| error_name(&e, cancel))?;
        if p.is_null() {
            return Err(err::UNKNOWN.to_string());
        }
        // SAFETY: a non-null attestation webauthn.dll returned; read, then
        // freed once.
        let a: &WEBAUTHN_CREDENTIAL_ATTESTATION = unsafe { &*p };
        // SAFETY: each pointer points to its count of bytes in `a`.
        let reg = unsafe {
            Registration {
                credential_id: bytes(a.pbCredentialId, a.cbCredentialId),
                authenticator_data: bytes(a.pbAuthenticatorData, a.cbAuthenticatorData),
                attestation_object: bytes(a.pbAttestationObject, a.cbAttestationObject),
                transport: a.dwUsedTransport,
            }
        };
        // SAFETY: freed once, not used after.
        unsafe { WebAuthNFreeCredentialAttestation(Some(p as *const _)) };
        Ok(reg)
    }

    fn get(
        &self,
        hwnd: isize,
        r: &GetRequest,
        client_data: &[u8],
        cancel: &Arc<Cancel>,
    ) -> Result<Assertion, String> {
        let rp_id = HSTRING::from(r.rp_id.as_str());
        let cd = client_data_struct(client_data);
        let mut allow = List::new(&r.allow);
        // SAFETY: no arguments; a new GUID by value.
        let mut id = unsafe { WebAuthNGetCancellationId() }.unwrap_or_default();
        let options = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
            dwVersion: OPTIONS_VERSION,
            dwTimeoutMilliseconds: r.timeout_ms,
            dwUserVerificationRequirement: r.user_verification,
            pCancellationId: &mut id,
            pAllowCredentialList: allow.ptr(),
            ..Default::default()
        };
        let done = Arc::new(AtomicBool::new(false));
        watch_cancel(id, cancel, &done);
        // SAFETY: as for the registration.
        let result = unsafe {
            WebAuthNAuthenticatorGetAssertion(
                HWND(hwnd as *mut _),
                &rp_id,
                &cd,
                Some(&options as *const _),
            )
        };
        done.store(true, Ordering::SeqCst);
        let p = result.map_err(|e| error_name(&e, cancel))?;
        if p.is_null() {
            return Err(err::UNKNOWN.to_string());
        }
        // SAFETY: a non-null assertion webauthn.dll returned; read, then
        // freed once.
        let a: &WEBAUTHN_ASSERTION = unsafe { &*p };
        // SAFETY: each pointer points to its count of bytes in `a`.
        let out = unsafe {
            Assertion {
                credential_id: bytes(a.Credential.pbId, a.Credential.cbId),
                authenticator_data: bytes(a.pbAuthenticatorData, a.cbAuthenticatorData),
                signature: bytes(a.pbSignature, a.cbSignature),
                user_handle: bytes(a.pbUserId, a.cbUserId),
                transport: a.dwUsedTransport,
            }
        };
        // SAFETY: freed once, not used after.
        unsafe { WebAuthNFreeAssertion(p) };
        Ok(out)
    }
}
