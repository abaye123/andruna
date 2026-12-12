//! Windows Hello for the apps (ADR 0169): the system server's `auth`,
//! `trust` and gatekeeper services ask sysd whether Windows Hello can
//! verify the user ([`HelloService::status`]), and to verify the user for
//! an app ([`HelloService::verify`]): Windows' own dialog
//! (`UserConsentVerifier`), owned by the app's task window, which sysd
//! created. sysd never answers for the user: a verification is what
//! Windows answered.
//!
//! A successful verification is recorded in the keystore: keys bound to
//! the user's authentication with a timeout become usable for that long,
//! and the one operation whose challenge the app passed (a
//! `BiometricPrompt.CryptoObject`) may run. The user's secure id, the root
//! SID such keys are bound to, is the keystore's
//! ([`andruna_keystore::Keystore::user_secure_id`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use andruna_ipc::broker::{Caller, HelloState, Reply, hello};

use crate::keystore::{KeystoreService, OPEN_WAIT};
use crate::{info, warn};

/// How long Windows' availability answer is reused: `canAuthenticate` is
/// called often, and each answer is a Windows Runtime call.
const STATUS_TTL: Duration = Duration::from_secs(2);

/// Set to cancel a verification; the verifier watches it.
#[derive(Default)]
pub struct Cancel(AtomicBool);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_canceled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// What sysd asks Windows. [`WindowsVerifier`] in sysd; tests may give
/// another one to exercise the service without a person at the PC.
pub trait Verifier: Send + Sync {
    /// `UserConsentVerifier.CheckAvailabilityAsync` as an availability
    /// code ([`hello::AVAILABLE`] and the others).
    fn availability(&self) -> u8;
    /// The biometric factors Windows has sensors for, and those the user
    /// enrolled in Windows Hello ([`hello::FINGERPRINT`] and the others).
    fn biometrics(&self) -> (u8, u8);
    /// Shows Windows Hello's dialog owned by window `hwnd` and waits for
    /// the user; the outcome code. Returns [`hello::CANCELED`] soon after
    /// `cancel` is set.
    fn verify(&self, hwnd: isize, message: &str, cancel: &Cancel) -> u8;
    /// Whether Windows Hello is set up for the user (a PIN exists), asked
    /// apart from the dialog's availability
    /// (`KeyCredentialManager.IsSupportedAsync`); `None` when Windows
    /// does not answer. Asked only when the availability says Windows
    /// Hello is not set up, before keys are invalidated for that.
    fn credential_set_up(&self) -> Option<bool>;
}

/// The task window of a package (its Windows window handle).
pub type WindowLookup = Box<dyn Fn(&str) -> Option<isize> + Send + Sync>;

struct Active {
    package: String,
    request: u32,
    cancel: Arc<Cancel>,
}

pub struct HelloService {
    verifier: Box<dyn Verifier>,
    keystore: Arc<KeystoreService>,
    window_of: WindowLookup,
    cached: Mutex<Option<(Instant, HelloState)>>,
    /// The verification showing now: Windows shows one at a time.
    active: Mutex<Option<Active>>,
    /// The removal of the user's Windows Hello PIN was acted on (keys
    /// bound to the user invalidated); cleared when Windows Hello is
    /// available again.
    removal_handled: AtomicBool,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Whether keys may be bound to the user's authentication in this
/// availability (the gatekeeper's secure user id is not 0): while Windows
/// Hello is set up, also while it is busy, disabled by a policy or did
/// not answer, so that a passing state never makes the framework treat
/// the user's keys as invalidated. Not without a Windows Hello PIN or
/// device.
pub fn has_secure_user_id(availability: u8) -> bool {
    !matches!(
        availability,
        hello::NOT_CONFIGURED | hello::DEVICE_NOT_PRESENT
    )
}

/// Windows' `UserConsentVerifierAvailability` as an availability code.
pub fn availability_code(v: i32) -> u8 {
    match v {
        0 => hello::AVAILABLE,
        1 => hello::DEVICE_NOT_PRESENT,
        2 => hello::NOT_CONFIGURED,
        3 => hello::DISABLED_BY_POLICY,
        4 => hello::DEVICE_BUSY,
        _ => hello::UNKNOWN,
    }
}

/// Windows' `UserConsentVerificationResult` as an outcome code.
pub fn outcome_code(v: i32) -> u8 {
    match v {
        0 => hello::VERIFIED,
        1 => hello::DEVICE_NOT_PRESENT,
        2 => hello::NOT_CONFIGURED,
        3 => hello::DISABLED_BY_POLICY,
        4 => hello::DEVICE_BUSY,
        5 => hello::RETRIES_EXHAUSTED,
        6 => hello::CANCELED,
        _ => hello::FAILED,
    }
}

impl HelloService {
    pub fn new(
        verifier: Box<dyn Verifier>,
        keystore: Arc<KeystoreService>,
        window_of: WindowLookup,
    ) -> Arc<Self> {
        Arc::new(Self {
            verifier,
            keystore,
            window_of,
            cached: Mutex::new(None),
            active: Mutex::new(None),
            removal_handled: AtomicBool::new(false),
        })
    }

    /// Windows Hello is not set up for the user any more (its PIN was
    /// removed, or it never was): as Android does when the lock screen
    /// credential is removed, keys bound to the user's authentication are
    /// invalidated for good (a new secure user id). Done once per removal,
    /// and only when Windows confirms through a second question that no
    /// Windows Hello credential exists, so that an availability answer
    /// that does not mean a removal never costs the user their keys.
    fn credential_gone(&self) {
        if self.removal_handled.load(Ordering::SeqCst) {
            return;
        }
        if self.verifier.credential_set_up() != Some(false) {
            return;
        }
        match self.keystore.get(OPEN_WAIT) {
            Ok(ks) => match ks.credential_removed() {
                Ok(_) => {
                    self.removal_handled.store(true, Ordering::SeqCst);
                    info!("hello_credential_removed");
                }
                Err(e) => warn!("hello_credential_removed_failed", error = e.message),
            },
            Err(e) => warn!("hello_no_keystore", error = e),
        }
    }

    /// Windows Hello's state, and the user's secure id while Windows
    /// Hello can verify the user.
    pub fn status(&self) -> HelloState {
        {
            let c = self.cached.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, s)) = &*c
                && at.elapsed() < STATUS_TTL
            {
                return s.clone();
            }
        }
        let availability = self.verifier.availability();
        let (sensors, enrolled) = self.verifier.biometrics();
        match availability {
            hello::NOT_CONFIGURED => self.credential_gone(),
            hello::AVAILABLE => self.removal_handled.store(false, Ordering::SeqCst),
            _ => {}
        }
        let secure_user_id = if has_secure_user_id(availability) {
            match self.keystore.get(OPEN_WAIT) {
                Ok(ks) => ks.user_secure_id(),
                Err(e) => {
                    warn!("hello_no_keystore", error = e);
                    0
                }
            }
        } else {
            0
        };
        let s = HelloState {
            availability,
            sensors,
            enrolled,
            secure_user_id,
        };
        *self.cached.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), s.clone()));
        s
    }

    /// Verifies the user for `caller` with Windows Hello's dialog over its
    /// task window, and records a success in the keystore.
    pub fn verify(&self, caller: &Caller, request: u32, message: &str, challenge: u64) -> u8 {
        let Some(hwnd) = (self.window_of)(&caller.package) else {
            info!("hello_no_window", package = caller.package);
            return hello::NO_WINDOW;
        };
        let started = Instant::now();
        let Some(outcome) = self.ask(hwnd, &caller.package, request, message) else {
            return hello::BUSY;
        };
        if outcome == hello::VERIFIED {
            match self.keystore.get(OPEN_WAIT) {
                Ok(ks) => {
                    ks.record_user_auth(now_ms());
                    if challenge != 0 && !ks.authorize_challenge(&caller.package, challenge) {
                        info!(
                            "hello_challenge_unknown",
                            package = caller.package,
                            request = request
                        );
                    }
                }
                Err(e) => warn!("hello_no_keystore", error = e),
            }
        }
        info!(
            "hello_verification",
            package = caller.package,
            request = request,
            outcome = outcome,
            ms = started.elapsed().as_millis()
        );
        outcome
    }

    /// Shows Windows Hello's dialog over `hwnd` and waits for its outcome;
    /// `None` while another one shows.
    fn ask(&self, hwnd: isize, package: &str, request: u32, message: &str) -> Option<u8> {
        let cancel = Arc::new(Cancel::default());
        {
            let mut a = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if a.is_some() {
                return None;
            }
            *a = Some(Active {
                package: package.to_string(),
                request,
                cancel: cancel.clone(),
            });
        }
        let outcome = self.verifier.verify(hwnd, message, &cancel);
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Canceled by the app: whatever Windows answered last, the request
        // ended without a verification.
        Some(if cancel.is_canceled() {
            hello::CANCELED
        } else {
            outcome
        })
    }

    /// Whether the user has no Windows Hello to be verified with (ADR
    /// 0208): no PIN, no device, or a policy turned it off. Not when
    /// Windows does not answer or says two things.
    pub fn not_set_up(&self) -> bool {
        match self.status().availability {
            hello::DEVICE_NOT_PRESENT | hello::DISABLED_BY_POLICY => true,
            hello::NOT_CONFIGURED => self.verifier.credential_set_up() != Some(true),
            _ => false,
        }
    }

    /// Verifies the user for sysd itself (a saved password, ADR 0208) over
    /// the window `hwnd`. Not an authentication for the apps' keys: the
    /// keystore is not told.
    pub fn verify_over(&self, hwnd: isize, message: &str) -> u8 {
        let started = Instant::now();
        // No app's request has the empty package: none can cancel it.
        let outcome = self.ask(hwnd, "", 0, message).unwrap_or(hello::BUSY);
        info!(
            "hello_verification",
            purpose = "passwords",
            outcome = outcome,
            ms = started.elapsed().as_millis()
        );
        outcome
    }

    /// [`Self::verify_over`] the task window of `package`.
    pub fn verify_for_app(&self, package: &str, message: &str) -> u8 {
        match (self.window_of)(package) {
            Some(hwnd) => self.verify_over(hwnd, message),
            None => hello::NO_WINDOW,
        }
    }

    /// Cancels `caller`'s verification `request` if it is the one
    /// showing.
    pub fn cancel(&self, caller: &Caller, request: u32) {
        let a = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = &*a
            && a.package == caller.package
            && a.request == request
        {
            a.cancel.cancel();
        }
    }

    /// Answers a broker call of the Hello family.
    pub fn call(&self, call: HelloCall<'_>) -> Reply {
        match call {
            HelloCall::Status => Reply::HelloState(self.status()),
            HelloCall::Verify {
                caller,
                request,
                message,
                challenge,
            } => Reply::HelloResult {
                outcome: self.verify(caller, request, message, challenge),
            },
            HelloCall::Cancel { caller, request } => {
                self.cancel(caller, request);
                Reply::Done
            }
        }
    }
}

/// The broker calls [`HelloService::call`] answers.
pub enum HelloCall<'a> {
    Status,
    Verify {
        caller: &'a Caller,
        request: u32,
        message: &'a str,
        challenge: u64,
    },
    Cancel {
        caller: &'a Caller,
        request: u32,
    },
}

/// Windows' user consent verifier and biometric framework.
pub struct WindowsVerifier;

mod win {
    use std::time::{Duration, Instant};

    use windows::Security::Credentials::KeyCredentialManager;
    use windows::Security::Credentials::UI::{
        UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
    };
    use windows::Win32::Devices::BiometricFramework::{
        WINBIO_IDENTITY, WINBIO_UNIT_SCHEMA, WinBioEnumBiometricUnits, WinBioFree,
        WinBioGetEnrolledFactors,
    };
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
    use windows::core::HSTRING;
    use windows_future::{AsyncStatus, IAsyncOperation};

    use super::Cancel;
    use andruna_ipc::broker::hello;

    // winbio_types.h
    const WINBIO_TYPE_FACIAL_FEATURES: u32 = 0x0000_0002;
    const WINBIO_TYPE_FINGERPRINT: u32 = 0x0000_0008;
    const WINBIO_TYPE_IRIS: u32 = 0x0000_0010;
    const WINBIO_ID_TYPE_SID: u32 = 3;

    /// How long an availability question may take.
    const CALL_LIMIT: Duration = Duration::from_secs(10);
    /// How long a verification may wait for the user before it is given
    /// up (as a canceled one).
    const VERIFY_LIMIT: Duration = Duration::from_secs(10 * 60);

    fn apartment() {
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
        // SAFETY: initializes COM for this thread; a thread that already
        // joined an apartment gets an error, which is fine.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    }

    /// Waits for `op` until it completes, `limit` passes or `cancel` is
    /// set; `None` when it did not complete (and was canceled).
    fn wait<T: windows::core::RuntimeType + 'static>(
        op: &IAsyncOperation<T>,
        limit: Duration,
        cancel: Option<&Cancel>,
    ) -> Option<windows::core::Result<T>> {
        let deadline = Instant::now() + limit;
        loop {
            match op.Status() {
                Ok(AsyncStatus::Started) => {}
                Ok(_) => return Some(op.GetResults()),
                Err(e) => return Some(Err(e)),
            }
            if cancel.is_some_and(Cancel::is_canceled) || Instant::now() >= deadline {
                let _ = op.Cancel();
                return None;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// `KeyCredentialManager.IsSupportedAsync`: whether the user can use
    /// Windows Hello keys, which needs a Windows Hello PIN.
    pub fn credential_set_up() -> Option<bool> {
        apartment();
        let op = KeyCredentialManager::IsSupportedAsync().ok()?;
        match wait::<bool>(&op, CALL_LIMIT, None) {
            Some(Ok(b)) => Some(b),
            _ => None,
        }
    }

    pub fn availability() -> u8 {
        apartment();
        let op = match UserConsentVerifier::CheckAvailabilityAsync() {
            Ok(op) => op,
            Err(_) => return hello::UNKNOWN,
        };
        match wait::<UserConsentVerifierAvailability>(&op, CALL_LIMIT, None) {
            Some(Ok(a)) => super::availability_code(a.0),
            _ => hello::UNKNOWN,
        }
    }

    fn factor_bits(winbio: u32) -> u8 {
        let mut b = 0;
        if winbio & WINBIO_TYPE_FINGERPRINT != 0 {
            b |= hello::FINGERPRINT;
        }
        if winbio & WINBIO_TYPE_FACIAL_FEATURES != 0 {
            b |= hello::FACE;
        }
        if winbio & WINBIO_TYPE_IRIS != 0 {
            b |= hello::IRIS;
        }
        b
    }

    fn sensors() -> u8 {
        let mut b = 0;
        for factor in [
            WINBIO_TYPE_FINGERPRINT,
            WINBIO_TYPE_FACIAL_FEATURES,
            WINBIO_TYPE_IRIS,
        ] {
            let mut units: *mut WINBIO_UNIT_SCHEMA = std::ptr::null_mut();
            let mut n = 0usize;
            // SAFETY: valid out pointers; the array WinBio allocates is
            // freed with WinBioFree.
            unsafe {
                if WinBioEnumBiometricUnits(factor, &mut units, &mut n).is_ok() {
                    if n > 0 {
                        b |= factor_bits(factor);
                    }
                    if !units.is_null() {
                        let _ = WinBioFree(units.cast());
                    }
                }
            }
        }
        b
    }

    fn enrolled() -> u8 {
        let Ok(sid) = crate::appcontainer::current_user_sid() else {
            return 0;
        };
        let bytes = sid.as_bytes();
        let mut id = WINBIO_IDENTITY {
            Type: WINBIO_ID_TYPE_SID,
            ..Default::default()
        };
        if bytes.len() > 68 {
            return 0;
        }
        // SAFETY: AccountSid is the union member of WINBIO_ID_TYPE_SID;
        // the SID fits its 68 bytes (checked).
        unsafe {
            id.Value.AccountSid.Size = bytes.len() as u32;
            id.Value.AccountSid.Data[..bytes.len()].copy_from_slice(bytes);
        }
        // SAFETY: `id` is a valid identity for the call's duration.
        match unsafe { WinBioGetEnrolledFactors(&id) } {
            Ok(f) => factor_bits(f),
            Err(_) => 0,
        }
    }

    pub fn biometrics() -> (u8, u8) {
        let s = sensors();
        (s, enrolled() & s)
    }

    pub fn verify(hwnd: isize, message: &str, cancel: &Cancel) -> u8 {
        apartment();
        let interop =
            match windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>() {
                Ok(i) => i,
                Err(_) => return hello::FAILED,
            };
        // SAFETY: `hwnd` is a top-level window of this process (the app's
        // task window), alive while the dialog it owns shows.
        let op: windows::core::Result<IAsyncOperation<UserConsentVerificationResult>> = unsafe {
            interop.RequestVerificationForWindowAsync(HWND(hwnd as *mut _), &HSTRING::from(message))
        };
        let op = match op {
            Ok(op) => op,
            Err(_) => return hello::FAILED,
        };
        match wait(&op, VERIFY_LIMIT, Some(cancel)) {
            Some(Ok(r)) => super::outcome_code(r.0),
            Some(Err(_)) => hello::FAILED,
            None => hello::CANCELED,
        }
    }
}

impl Verifier for WindowsVerifier {
    fn availability(&self) -> u8 {
        win::availability()
    }

    fn biometrics(&self) -> (u8, u8) {
        win::biometrics()
    }

    fn verify(&self, hwnd: isize, message: &str, cancel: &Cancel) -> u8 {
        win::verify(hwnd, message, cancel)
    }

    fn credential_set_up(&self) -> Option<bool> {
        win::credential_set_up()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_codes_map_one_to_one() {
        assert_eq!(availability_code(0), hello::AVAILABLE);
        assert_eq!(availability_code(1), hello::DEVICE_NOT_PRESENT);
        assert_eq!(availability_code(2), hello::NOT_CONFIGURED);
        assert_eq!(availability_code(3), hello::DISABLED_BY_POLICY);
        assert_eq!(availability_code(4), hello::DEVICE_BUSY);
        assert_eq!(availability_code(99), hello::UNKNOWN);
        assert_eq!(outcome_code(0), hello::VERIFIED);
        assert_eq!(outcome_code(5), hello::RETRIES_EXHAUSTED);
        assert_eq!(outcome_code(6), hello::CANCELED);
        assert_eq!(outcome_code(2), hello::NOT_CONFIGURED);
        assert_eq!(outcome_code(-1), hello::FAILED);
    }

    /// Windows' real answers on this machine: whatever they are, they are
    /// consistent (a code the protocol knows; enrolled factors have a
    /// sensor). Shows no dialog.
    #[test]
    fn windows_availability_on_this_machine() {
        let v = WindowsVerifier;
        let a = v.availability();
        let (sensors, enrolled) = v.biometrics();
        let credential = v.credential_set_up();
        eprintln!(
            "Windows Hello: availability {a}, sensors {sensors:#x}, enrolled {enrolled:#x}, \
             credential {credential:?}"
        );
        assert!(a <= hello::UNKNOWN);
        assert_eq!(enrolled & !sensors, 0);
        assert!(sensors & !(hello::FINGERPRINT | hello::FACE | hello::IRIS) == 0);
    }

    /// A top-level window of this process for the dialog to be owned by.
    fn owner_window() -> isize {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };
        use windows::core::w;
        // SAFETY: the predefined STATIC class; the window lives until the
        // test process ends.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Andruna Windows Hello test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                100,
                100,
                480,
                320,
                None,
                None,
                None,
                None,
            )
        }
        .expect("a window");
        hwnd.0 as isize
    }

    /// Shows Windows Hello's real dialog: only with
    /// `ANDRUNA_HELLO_HUMAN=1`, for a person at the PC. First the dialog is
    /// canceled by the app (no answer needed); then the person verifies
    /// (`ANDRUNA_HELLO_EXPECT=verified`) or closes the dialog
    /// (`canceled`), and the outcome must be that.
    #[test]
    fn windows_hello_dialog_with_a_person() {
        if std::env::var("ANDRUNA_HELLO_HUMAN").as_deref() != Ok("1") {
            eprintln!("skipped: set ANDRUNA_HELLO_HUMAN=1 with a person at the PC");
            return;
        }
        let hwnd = owner_window();
        let v = WindowsVerifier;
        let cancel = Arc::new(Cancel::default());
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            c.cancel();
        });
        assert_eq!(
            v.verify(hwnd, "Andruna test: this dialog closes by itself", &cancel),
            hello::CANCELED
        );
        let expect = match std::env::var("ANDRUNA_HELLO_EXPECT").as_deref() {
            Ok("canceled") => hello::CANCELED,
            _ => hello::VERIFIED,
        };
        let got = v.verify(
            hwnd,
            "Andruna test: verify, or close to cancel",
            &Cancel::default(),
        );
        assert_eq!(got, expect);
    }
}
