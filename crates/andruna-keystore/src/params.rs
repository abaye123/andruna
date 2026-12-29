//! KeyMint's key parameters, enumerations and error codes
//! (`android.hardware.security.keymint`, version 5) and keystore2's
//! response codes (`android.system.keystore2`, version 6): the values the
//! framework's AndroidKeyStore provider sends and expects.

/// Tag types (the top four bits of a tag).
pub mod tag_type {
    pub const ENUM: u32 = 1 << 28;
    pub const ENUM_REP: u32 = 2 << 28;
    pub const UINT: u32 = 3 << 28;
    pub const UINT_REP: u32 = 4 << 28;
    pub const ULONG: u32 = 5 << 28;
    pub const DATE: u32 = 6 << 28;
    pub const BOOL: u32 = 7 << 28;
    pub const BIGNUM: u32 = 8 << 28;
    pub const BYTES: u32 = 9 << 28;
    pub const ULONG_REP: u32 = 10 << 28;
    pub const MASK: u32 = 0xF << 28;
}

/// Tags (`Tag.aidl`).
pub mod tag {
    use super::tag_type::*;
    const fn t(ty: u32, n: u32) -> i32 {
        (ty | n) as i32
    }
    pub const PURPOSE: i32 = t(ENUM_REP, 1);
    pub const ALGORITHM: i32 = t(ENUM, 2);
    pub const KEY_SIZE: i32 = t(UINT, 3);
    pub const BLOCK_MODE: i32 = t(ENUM_REP, 4);
    pub const DIGEST: i32 = t(ENUM_REP, 5);
    pub const PADDING: i32 = t(ENUM_REP, 6);
    pub const CALLER_NONCE: i32 = t(BOOL, 7);
    pub const MIN_MAC_LENGTH: i32 = t(UINT, 8);
    pub const EC_CURVE: i32 = t(ENUM, 10);
    pub const RSA_PUBLIC_EXPONENT: i32 = t(ULONG, 200);
    pub const INCLUDE_UNIQUE_ID: i32 = t(BOOL, 202);
    pub const RSA_OAEP_MGF_DIGEST: i32 = t(ENUM_REP, 203);
    pub const BOOTLOADER_ONLY: i32 = t(BOOL, 302);
    pub const ROLLBACK_RESISTANCE: i32 = t(BOOL, 303);
    pub const HARDWARE_TYPE: i32 = t(ENUM, 304);
    pub const EARLY_BOOT_ONLY: i32 = t(BOOL, 305);
    pub const ACTIVE_DATETIME: i32 = t(DATE, 400);
    pub const ORIGINATION_EXPIRE_DATETIME: i32 = t(DATE, 401);
    pub const USAGE_EXPIRE_DATETIME: i32 = t(DATE, 402);
    pub const MIN_SECONDS_BETWEEN_OPS: i32 = t(UINT, 403);
    pub const MAX_USES_PER_BOOT: i32 = t(UINT, 404);
    pub const USAGE_COUNT_LIMIT: i32 = t(UINT, 405);
    pub const USER_ID: i32 = t(UINT, 501);
    pub const USER_SECURE_ID: i32 = t(ULONG_REP, 502);
    pub const NO_AUTH_REQUIRED: i32 = t(BOOL, 503);
    pub const USER_AUTH_TYPE: i32 = t(ENUM, 504);
    pub const AUTH_TIMEOUT: i32 = t(UINT, 505);
    pub const ALLOW_WHILE_ON_BODY: i32 = t(BOOL, 506);
    pub const TRUSTED_USER_PRESENCE_REQUIRED: i32 = t(BOOL, 507);
    pub const TRUSTED_CONFIRMATION_REQUIRED: i32 = t(BOOL, 508);
    pub const UNLOCKED_DEVICE_REQUIRED: i32 = t(BOOL, 509);
    pub const APPLICATION_ID: i32 = t(BYTES, 601);
    pub const APPLICATION_DATA: i32 = t(BYTES, 700);
    pub const CREATION_DATETIME: i32 = t(DATE, 701);
    pub const ORIGIN: i32 = t(ENUM, 702);
    pub const ROOT_OF_TRUST: i32 = t(BYTES, 704);
    pub const OS_VERSION: i32 = t(UINT, 705);
    pub const OS_PATCHLEVEL: i32 = t(UINT, 706);
    pub const UNIQUE_ID: i32 = t(BYTES, 707);
    pub const ATTESTATION_CHALLENGE: i32 = t(BYTES, 708);
    pub const ATTESTATION_APPLICATION_ID: i32 = t(BYTES, 709);
    pub const ATTESTATION_ID_BRAND: i32 = t(BYTES, 710);
    pub const ATTESTATION_ID_MODEL: i32 = t(BYTES, 717);
    pub const VENDOR_PATCHLEVEL: i32 = t(UINT, 718);
    pub const BOOT_PATCHLEVEL: i32 = t(UINT, 719);
    pub const DEVICE_UNIQUE_ATTESTATION: i32 = t(BOOL, 720);
    pub const IDENTITY_CREDENTIAL_KEY: i32 = t(BOOL, 721);
    pub const STORAGE_KEY: i32 = t(BOOL, 722);
    pub const ASSOCIATED_DATA: i32 = t(BYTES, 1000);
    pub const NONCE: i32 = t(BYTES, 1001);
    pub const MAC_LENGTH: i32 = t(UINT, 1003);
    pub const RESET_SINCE_ID_ROTATION: i32 = t(BOOL, 1004);
    pub const CONFIRMATION_TOKEN: i32 = t(BYTES, 1005);
    pub const CERTIFICATE_SERIAL: i32 = t(BIGNUM, 1006);
    pub const CERTIFICATE_SUBJECT: i32 = t(BYTES, 1007);
    pub const CERTIFICATE_NOT_BEFORE: i32 = t(DATE, 1008);
    pub const CERTIFICATE_NOT_AFTER: i32 = t(DATE, 1009);
    pub const MAX_BOOT_LEVEL: i32 = t(UINT, 1010);
}

pub mod algorithm {
    pub const RSA: i32 = 1;
    pub const EC: i32 = 3;
    pub const AES: i32 = 32;
    pub const TRIPLE_DES: i32 = 33;
    pub const HMAC: i32 = 128;
}

pub mod purpose {
    pub const ENCRYPT: i32 = 0;
    pub const DECRYPT: i32 = 1;
    pub const SIGN: i32 = 2;
    pub const VERIFY: i32 = 3;
    pub const WRAP_KEY: i32 = 5;
    pub const AGREE_KEY: i32 = 6;
    pub const ATTEST_KEY: i32 = 7;
}

pub mod digest {
    pub const NONE: i32 = 0;
    pub const MD5: i32 = 1;
    pub const SHA1: i32 = 2;
    pub const SHA_2_224: i32 = 3;
    pub const SHA_2_256: i32 = 4;
    pub const SHA_2_384: i32 = 5;
    pub const SHA_2_512: i32 = 6;
}

pub mod padding {
    pub const NONE: i32 = 1;
    pub const RSA_OAEP: i32 = 2;
    pub const RSA_PSS: i32 = 3;
    pub const RSA_PKCS1_1_5_ENCRYPT: i32 = 4;
    pub const RSA_PKCS1_1_5_SIGN: i32 = 5;
    pub const PKCS7: i32 = 64;
}

pub mod block_mode {
    pub const ECB: i32 = 1;
    pub const CBC: i32 = 2;
    pub const CTR: i32 = 3;
    pub const GCM: i32 = 32;
}

pub mod ec_curve {
    pub const P_224: i32 = 0;
    pub const P_256: i32 = 1;
    pub const P_384: i32 = 2;
    pub const P_521: i32 = 3;
    pub const CURVE_25519: i32 = 4;
}

pub mod origin {
    pub const GENERATED: i32 = 0;
    pub const IMPORTED: i32 = 2;
}

/// `SecurityLevel.aidl`.
pub mod security_level {
    pub const SOFTWARE: i32 = 0;
    pub const TRUSTED_ENVIRONMENT: i32 = 1;
    pub const STRONGBOX: i32 = 2;
    /// Enforced by keystore (here: sysd), not by the key's hardware.
    pub const KEYSTORE: i32 = 100;
}

/// `KeyFormat.aidl`.
pub mod key_format {
    pub const X509: i32 = 0;
    pub const PKCS8: i32 = 1;
    pub const RAW: i32 = 3;
}

/// KeyMint `ErrorCode.aidl` (negative) and keystore2 `ResponseCode.aidl`
/// (positive): what an error reports to the framework, which throws them
/// as `ServiceSpecificException`.
pub mod error {
    pub const UNSUPPORTED_PURPOSE: i32 = -2;
    pub const INCOMPATIBLE_PURPOSE: i32 = -3;
    pub const UNSUPPORTED_ALGORITHM: i32 = -4;
    pub const INCOMPATIBLE_ALGORITHM: i32 = -5;
    pub const UNSUPPORTED_KEY_SIZE: i32 = -6;
    pub const UNSUPPORTED_BLOCK_MODE: i32 = -7;
    pub const INCOMPATIBLE_BLOCK_MODE: i32 = -8;
    pub const UNSUPPORTED_MAC_LENGTH: i32 = -9;
    pub const UNSUPPORTED_PADDING_MODE: i32 = -10;
    pub const INCOMPATIBLE_PADDING_MODE: i32 = -11;
    pub const UNSUPPORTED_DIGEST: i32 = -12;
    pub const INCOMPATIBLE_DIGEST: i32 = -13;
    pub const UNSUPPORTED_KEY_FORMAT: i32 = -17;
    pub const INVALID_INPUT_LENGTH: i32 = -21;
    pub const KEY_NOT_YET_VALID: i32 = -24;
    pub const KEY_EXPIRED: i32 = -25;
    pub const KEY_USER_NOT_AUTHENTICATED: i32 = -26;
    pub const INVALID_OPERATION_HANDLE: i32 = -28;
    pub const VERIFICATION_FAILED: i32 = -30;
    pub const TOO_MANY_OPERATIONS: i32 = -31;
    pub const INVALID_KEY_BLOB: i32 = -33;
    pub const INVALID_ARGUMENT: i32 = -38;
    pub const UNSUPPORTED_TAG: i32 = -39;
    pub const IMPORT_PARAMETER_MISMATCH: i32 = -44;
    pub const UNSUPPORTED_EC_FIELD: i32 = -50;
    pub const MISSING_NONCE: i32 = -51;
    pub const INVALID_NONCE: i32 = -52;
    pub const MISSING_MAC_LENGTH: i32 = -53;
    pub const CALLER_NONCE_PROHIBITED: i32 = -55;
    pub const KEY_MAX_OPS_EXCEEDED: i32 = -56;
    pub const INVALID_MAC_LENGTH: i32 = -57;
    pub const MISSING_MIN_MAC_LENGTH: i32 = -58;
    pub const UNSUPPORTED_MIN_MAC_LENGTH: i32 = -59;
    pub const UNSUPPORTED_EC_CURVE: i32 = -61;
    pub const ROLLBACK_RESISTANCE_UNAVAILABLE: i32 = -67;
    pub const HARDWARE_TYPE_UNAVAILABLE: i32 = -68;
    pub const NO_USER_CONFIRMATION: i32 = -71;
    pub const DEVICE_LOCKED: i32 = -72;
    pub const EARLY_BOOT_ENDED: i32 = -73;
    pub const ATTESTATION_KEYS_NOT_PROVISIONED: i32 = -74;
    pub const INCOMPATIBLE_MGF_DIGEST: i32 = -78;
    pub const UNSUPPORTED_MGF_DIGEST: i32 = -79;
    pub const UNIMPLEMENTED: i32 = -100;
    pub const UNKNOWN_ERROR: i32 = -1000;

    pub const SYSTEM_ERROR: i32 = 4;
    pub const PERMISSION_DENIED: i32 = 6;
    pub const KEY_NOT_FOUND: i32 = 7;
    pub const VALUE_CORRUPTED: i32 = 8;
    /// keystore2's ResponseCode: a key bound to the user's authentication
    /// that can never be unlocked again (`KeyPermanentlyInvalidatedException`).
    pub const KEY_PERMANENTLY_INVALIDATED: i32 = 17;
    /// No room for one more operation now: the framework tries again, or
    /// tells the app (`BackendBusyException`).
    pub const BACKEND_BUSY: i32 = 18;
    pub const INVALID_ARGUMENT_RESPONSE: i32 = 20;
    pub const TOO_MUCH_DATA: i32 = 21;
}

/// The value of a key parameter; which variant a tag carries follows from
/// its tag type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// ENUM, ENUM_REP, UINT, UINT_REP.
    Int(i32),
    /// ULONG, ULONG_REP, DATE.
    Long(i64),
    /// BOOL (present means true).
    Bool,
    /// BYTES, BIGNUM.
    Bytes(Vec<u8>),
}

/// One `KeyParameter`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyParam {
    pub tag: i32,
    pub value: Value,
}

impl KeyParam {
    pub fn int(tag: i32, v: i32) -> Self {
        Self {
            tag,
            value: Value::Int(v),
        }
    }
    pub fn long(tag: i32, v: i64) -> Self {
        Self {
            tag,
            value: Value::Long(v),
        }
    }
    pub fn flag(tag: i32) -> Self {
        Self {
            tag,
            value: Value::Bool,
        }
    }
    pub fn bytes(tag: i32, v: impl Into<Vec<u8>>) -> Self {
        Self {
            tag,
            value: Value::Bytes(v.into()),
        }
    }

    /// Whether `value` has the kind the tag's type calls for.
    pub fn is_well_formed(&self) -> bool {
        let ty = self.tag as u32 & tag_type::MASK;
        matches!(
            (ty, &self.value),
            (
                tag_type::ENUM | tag_type::ENUM_REP | tag_type::UINT | tag_type::UINT_REP,
                Value::Int(_)
            ) | (
                tag_type::ULONG | tag_type::ULONG_REP | tag_type::DATE,
                Value::Long(_)
            ) | (tag_type::BOOL, Value::Bool)
                | (tag_type::BYTES | tag_type::BIGNUM, Value::Bytes(_))
        )
    }
}

/// Lookups in a parameter list.
pub trait Params {
    fn all(&self) -> &[KeyParam];

    fn ints(&self, tag: i32) -> Vec<i32> {
        self.all()
            .iter()
            .filter(|p| p.tag == tag)
            .filter_map(|p| match p.value {
                Value::Int(v) => Some(v),
                _ => None,
            })
            .collect()
    }
    fn int(&self, tag: i32) -> Option<i32> {
        self.ints(tag).first().copied()
    }
    fn long(&self, tag: i32) -> Option<i64> {
        self.all()
            .iter()
            .find(|p| p.tag == tag)
            .and_then(|p| match p.value {
                Value::Long(v) => Some(v),
                _ => None,
            })
    }
    fn has(&self, tag: i32) -> bool {
        self.all().iter().any(|p| p.tag == tag)
    }
    fn bytes(&self, tag: i32) -> Option<&[u8]> {
        self.all()
            .iter()
            .find(|p| p.tag == tag)
            .and_then(|p| match &p.value {
                Value::Bytes(v) => Some(v.as_slice()),
                _ => None,
            })
    }
}

impl Params for [KeyParam] {
    fn all(&self) -> &[KeyParam] {
        self
    }
}

impl Params for Vec<KeyParam> {
    fn all(&self) -> &[KeyParam] {
        self
    }
}

/// An error for the framework: a KeyMint `ErrorCode` (negative) or a
/// keystore2 `ResponseCode` (positive) and a message for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KsError {
    pub code: i32,
    pub message: String,
}

impl KsError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for KsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for KsError {}

impl From<crate::cng::CngError> for KsError {
    fn from(e: crate::cng::CngError) -> Self {
        Self::new(error::SYSTEM_ERROR, e.to_string())
    }
}

pub type KsResult<T> = Result<T, KsError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_values_match_keymint() {
        // Values printed in Tag.aidl (KeyMint version 5).
        assert_eq!(tag::PURPOSE, 536870913);
        assert_eq!(tag::ALGORITHM, 268435458);
        assert_eq!(tag::RSA_PUBLIC_EXPONENT, 1342177480);
        assert_eq!(tag::USER_SECURE_ID, -1610612234);
        assert_eq!(tag::NO_AUTH_REQUIRED, 1879048695);
        assert_eq!(tag::APPLICATION_ID, -1879047591);
        assert_eq!(tag::NONCE, -1879047191);
        assert_eq!(tag::CERTIFICATE_SERIAL, -2147482642);
        assert_eq!(tag::CERTIFICATE_NOT_AFTER, 1610613745);
        assert_eq!(tag::MAX_BOOT_LEVEL, 805307378);
    }

    #[test]
    fn well_formed_values() {
        assert!(KeyParam::int(tag::PURPOSE, 2).is_well_formed());
        assert!(!KeyParam::long(tag::PURPOSE, 2).is_well_formed());
        assert!(KeyParam::flag(tag::NO_AUTH_REQUIRED).is_well_formed());
        assert!(KeyParam::bytes(tag::CERTIFICATE_SERIAL, [1]).is_well_formed());
        assert!(KeyParam::long(tag::CERTIFICATE_NOT_BEFORE, 0).is_well_formed());
    }
}
