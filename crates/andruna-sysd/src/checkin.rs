//! The device check-in microG makes for an Android ID, as a protocol
//! buffer request built from Andruna's [`DeviceIdentity`]: the fields of
//! `android.os.Build` microG fills in are the ones the identity gives the
//! guest's system properties, so this request carries what microG sends.
//!
//! Used by the gate test (`tests/microg_checkin.rs`, ignored in CI), which
//! sends it to Google's check-in server once and reports whether an
//! Android ID is issued to Andruna's honest identity. Nothing in sysd
//! sends it on its own: microG makes the check-in itself, at tier 1.

use crate::identity::DeviceIdentity;

/// Google's device check-in address.
pub const URL: &str = "https://android.clients.google.com/checkin";

/// The request's content type.
pub const CONTENT_TYPE: &str = "application/x-protobuffer";

/// The user agent microG's check-in client sends.
pub fn user_agent(id: &DeviceIdentity) -> String {
    format!("Android-Checkin/2.0 ({} {}); gzip", id.device, id.build_id)
}

/// A first check-in: no Android ID, no security token, no account.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    pub identity: &'a DeviceIdentity,
    /// microG's GmsCore version code (`Build.packageVersionCode`).
    pub gms_version: u64,
    /// Locale (`en_US`) and time zone (`Europe/Berlin`).
    pub locale: String,
    pub time_zone: String,
    /// Milliseconds since 1970, the event's time.
    pub now_ms: u64,
    /// A random logging id and a random Wi-Fi address, as microG makes
    /// them for a device without readable ones.
    pub logging_id: u64,
    pub mac: String,
    /// Andruna's device serial ([`crate::serial`]), as `Build.getSerial()` gives it.
    pub serial: String,
}

// CheckinRequest fields.
const REQ_DIGEST: u32 = 3;
const REQ_CHECKIN: u32 = 4;
const REQ_LOCALE: u32 = 6;
const REQ_LOGGING_ID: u32 = 7;
const REQ_MAC: u32 = 9;
const REQ_TIME_ZONE: u32 = 12;
const REQ_VERSION: u32 = 14;
const REQ_OTA_CERT: u32 = 15;
const REQ_SERIAL: u32 = 16;
const REQ_MAC_TYPE: u32 = 19;
const REQ_FRAGMENT: u32 = 20;
const REQ_USER_SERIAL: u32 = 22;
// Checkin fields.
const CHECKIN_BUILD: u32 = 1;
const CHECKIN_LAST_MS: u32 = 2;
const CHECKIN_EVENT: u32 = 3;
const CHECKIN_ROAMING: u32 = 8;
const CHECKIN_USER: u32 = 9;
// Event fields.
const EVENT_TAG: u32 = 1;
const EVENT_TIME: u32 = 3;
// Build fields.
pub const BUILD_FINGERPRINT: u32 = 1;
pub const BUILD_HARDWARE: u32 = 2;
pub const BUILD_BRAND: u32 = 3;
pub const BUILD_RADIO: u32 = 4;
pub const BUILD_BOOTLOADER: u32 = 5;
pub const BUILD_CLIENT_ID: u32 = 6;
pub const BUILD_TIME: u32 = 7;
pub const BUILD_GMS_VERSION: u32 = 8;
pub const BUILD_DEVICE: u32 = 9;
pub const BUILD_SDK: u32 = 10;
pub const BUILD_MODEL: u32 = 11;
pub const BUILD_MANUFACTURER: u32 = 12;
pub const BUILD_PRODUCT: u32 = 13;
pub const BUILD_OTA_INSTALLED: u32 = 14;
// CheckinResponse fields.
const RESP_STATS_OK: u32 = 1;
const RESP_TIME_MS: u32 = 3;
const RESP_DIGEST: u32 = 4;
const RESP_MARKET_OK: u32 = 6;
const RESP_ANDROID_ID: u32 = 7;
const RESP_SECURITY_TOKEN: u32 = 8;

/// The digest a device sends on its first check-in.
const FIRST_DIGEST: &str = "1-929a0dca0eee55513280171a8585da7dcd3700f8";

impl Request<'_> {
    /// The `Build` message.
    pub fn build_message(&self) -> Vec<u8> {
        let id = self.identity;
        let mut b = Vec::new();
        string(&mut b, BUILD_FINGERPRINT, &id.fingerprint);
        string(&mut b, BUILD_HARDWARE, &id.hardware);
        string(&mut b, BUILD_BRAND, &id.brand);
        // No radio field: a PC has no cellular radio, so there is no
        // baseband version to report (the field is optional).
        string(&mut b, BUILD_BOOTLOADER, &id.bootloader);
        string(&mut b, BUILD_CLIENT_ID, "android-google");
        varint_field(&mut b, BUILD_TIME, id.build_time);
        varint_field(&mut b, BUILD_GMS_VERSION, self.gms_version);
        string(&mut b, BUILD_DEVICE, &id.device);
        varint_field(&mut b, BUILD_SDK, u64::from(id.sdk));
        string(&mut b, BUILD_MODEL, &id.model);
        string(&mut b, BUILD_MANUFACTURER, &id.manufacturer);
        string(&mut b, BUILD_PRODUCT, &id.product);
        varint_field(&mut b, BUILD_OTA_INSTALLED, 0);
        b
    }

    /// The whole `CheckinRequest`.
    pub fn encode(&self) -> Vec<u8> {
        let mut event = Vec::new();
        string(&mut event, EVENT_TAG, "event_log_start");
        varint_field(&mut event, EVENT_TIME, self.now_ms);

        let mut checkin = Vec::new();
        bytes(&mut checkin, CHECKIN_BUILD, &self.build_message());
        varint_field(&mut checkin, CHECKIN_LAST_MS, 0);
        bytes(&mut checkin, CHECKIN_EVENT, &event);
        string(&mut checkin, CHECKIN_ROAMING, "WIFI::");
        varint_field(&mut checkin, CHECKIN_USER, 0);

        let mut r = Vec::new();
        string(&mut r, REQ_DIGEST, FIRST_DIGEST);
        bytes(&mut r, REQ_CHECKIN, &checkin);
        string(&mut r, REQ_LOCALE, &self.locale);
        varint_field(&mut r, REQ_LOGGING_ID, self.logging_id);
        string(&mut r, REQ_MAC, &self.mac);
        string(&mut r, REQ_TIME_ZONE, &self.time_zone);
        varint_field(&mut r, REQ_VERSION, 3);
        string(&mut r, REQ_OTA_CERT, "--no-output--");
        string(&mut r, REQ_SERIAL, &self.serial);
        string(&mut r, REQ_MAC_TYPE, "wifi");
        varint_field(&mut r, REQ_FRAGMENT, 0);
        varint_field(&mut r, REQ_USER_SERIAL, 0);
        r
    }
}

/// What the server answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Response {
    pub stats_ok: Option<bool>,
    pub market_ok: Option<bool>,
    pub time_ms: Option<u64>,
    pub digest: Option<String>,
    /// The Android ID issued; `None` or 0 when none was.
    pub android_id: Option<u64>,
    pub security_token: Option<u64>,
}

impl Response {
    /// Reads a `CheckinResponse`; `None` when it is not a protocol buffer.
    pub fn decode(data: &[u8]) -> Option<Self> {
        let mut r = Response::default();
        for (field, value) in fields(data)? {
            match (field, value) {
                (RESP_STATS_OK, Value::Varint(v)) => r.stats_ok = Some(v != 0),
                (RESP_MARKET_OK, Value::Varint(v)) => r.market_ok = Some(v != 0),
                (RESP_TIME_MS, Value::Varint(v)) => r.time_ms = Some(v),
                (RESP_DIGEST, Value::Bytes(b)) => {
                    r.digest = Some(String::from_utf8_lossy(b).into_owned())
                }
                (RESP_ANDROID_ID, Value::Fixed64(v)) => r.android_id = Some(v),
                (RESP_SECURITY_TOKEN, Value::Fixed64(v)) => r.security_token = Some(v),
                _ => {}
            }
        }
        Some(r)
    }

    /// The Android ID, when one was issued.
    pub fn issued(&self) -> Option<u64> {
        self.android_id.filter(|&id| id != 0)
    }
}

/// One field's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

/// The fields of a protocol buffer message, in order; `None` when it is
/// malformed.
pub fn fields(mut data: &[u8]) -> Option<Vec<(u32, Value<'_>)>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let key = read_varint(&mut data)?;
        let field = u32::try_from(key >> 3).ok()?;
        let value = match key & 7 {
            0 => Value::Varint(read_varint(&mut data)?),
            1 => {
                let (v, rest) = data.split_first_chunk::<8>()?;
                data = rest;
                Value::Fixed64(u64::from_le_bytes(*v))
            }
            2 => {
                let len = usize::try_from(read_varint(&mut data)?).ok()?;
                if len > data.len() {
                    return None;
                }
                let (v, rest) = data.split_at(len);
                data = rest;
                Value::Bytes(v)
            }
            5 => {
                let (v, rest) = data.split_first_chunk::<4>()?;
                data = rest;
                Value::Fixed32(u32::from_le_bytes(*v))
            }
            _ => return None,
        };
        out.push((field, value));
    }
    Some(out)
}

fn read_varint(data: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..10 {
        let (&b, rest) = data.split_first()?;
        *data = rest;
        v |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn key(out: &mut Vec<u8>, field: u32, wire: u8) {
    varint(out, (u64::from(field) << 3) | u64::from(wire));
}

fn varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    key(out, field, 0);
    varint(out, v);
}

fn bytes(out: &mut Vec<u8>, field: u32, v: &[u8]) {
    key(out, field, 2);
    varint(out, v.len() as u64);
    out.extend_from_slice(v);
}

fn string(out: &mut Vec<u8>, field: u32, v: &str) {
    bytes(out, field, v.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(msg: &'a [u8], field: u32) -> Value<'a> {
        fields(msg)
            .unwrap()
            .into_iter()
            .find(|(f, _)| *f == field)
            .map(|(_, v)| v)
            .unwrap_or_else(|| panic!("no field {field}"))
    }

    fn text(msg: &[u8], field: u32) -> String {
        match find(msg, field) {
            Value::Bytes(b) => String::from_utf8(b.to_vec()).unwrap(),
            v => panic!("{field}: {v:?}"),
        }
    }

    fn message(msg: &[u8], field: u32) -> Vec<u8> {
        match find(msg, field) {
            Value::Bytes(b) => b.to_vec(),
            v => panic!("{field}: {v:?}"),
        }
    }

    #[test]
    fn the_request_carries_andrunas_identity() {
        let id = DeviceIdentity::new("Contoso Ltd.", "Workstation 7");
        let req = Request {
            identity: &id,
            gms_version: 252432036,
            locale: "en_US".into(),
            time_zone: "Europe/Berlin".into(),
            now_ms: 1_800_000_000_000,
            logging_id: 42,
            mac: "020000000000".into(),
            serial: "ABCDEFGH12345678".into(),
        };
        let wire = req.encode();
        let checkin = message(&wire, REQ_CHECKIN);
        let build = message(&checkin, CHECKIN_BUILD);
        assert_eq!(text(&build, BUILD_MANUFACTURER), "Contoso Ltd.");
        assert_eq!(text(&build, BUILD_MODEL), "Workstation 7");
        assert_eq!(text(&build, BUILD_BRAND), "andruna");
        assert_eq!(text(&build, BUILD_PRODUCT), "andruna");
        assert_eq!(text(&build, BUILD_DEVICE), "andruna");
        assert_eq!(text(&build, BUILD_FINGERPRINT), id.fingerprint);
        assert_eq!(find(&build, BUILD_SDK), Value::Varint(37));
        assert_eq!(find(&build, BUILD_GMS_VERSION), Value::Varint(252432036));
        // A first check-in: no Android ID and no token are sent.
        assert!(
            fields(&wire)
                .unwrap()
                .iter()
                .all(|(f, _)| *f != 2 && *f != 13)
        );
        assert_eq!(text(&wire, REQ_LOCALE), "en_US");
        assert!(user_agent(&id).starts_with("Android-Checkin/2.0 (andruna "));
        assert_eq!(text(&wire, REQ_SERIAL), "ABCDEFGH12345678");
        assert_eq!(text(&build, BUILD_BOOTLOADER), id.bootloader);
        assert_eq!(find(&build, BUILD_TIME), Value::Varint(id.build_time));
        // No placeholder anywhere: no `unknown` and no empty text, no
        // radio field (a PC has none), a build time.
        for msg in [&wire, &checkin, &build] {
            for (field, v) in fields(msg).unwrap() {
                if let Value::Bytes(b) = v {
                    assert!(!b.is_empty(), "field {field} empty");
                    assert_ne!(b, b"unknown", "field {field}");
                }
            }
        }
        assert!(
            fields(&build)
                .unwrap()
                .iter()
                .all(|(f, _)| *f != BUILD_RADIO)
        );
        assert!(id.build_time > 0);
    }

    #[test]
    fn a_response_gives_the_android_id() {
        let mut r = Vec::new();
        varint_field(&mut r, RESP_STATS_OK, 1);
        varint_field(&mut r, RESP_TIME_MS, 5);
        string(&mut r, RESP_DIGEST, "d");
        key(&mut r, RESP_ANDROID_ID, 1);
        r.extend_from_slice(&0x1234_5678_9abc_def0u64.to_le_bytes());
        key(&mut r, RESP_SECURITY_TOKEN, 1);
        r.extend_from_slice(&7u64.to_le_bytes());
        let d = Response::decode(&r).unwrap();
        assert_eq!(d.issued(), Some(0x1234_5678_9abc_def0));
        assert_eq!(d.security_token, Some(7));
        assert_eq!(d.stats_ok, Some(true));
        assert_eq!(Response::decode(&[0x0a, 0x05]), None);
        assert_eq!(Response::decode(&[]).unwrap().issued(), None);
    }
}
