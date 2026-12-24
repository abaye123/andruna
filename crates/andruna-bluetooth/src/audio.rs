//! Which paired devices Windows plays through and talks with, and whether
//! each of these connections is up now (ADR 0268). Windows connects the
//! audio profiles itself; its audio endpoints say which device and profile
//! they belong to and whether it is connected.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_ContainerId;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATEMASK_ALL, Handset, Headset, IMMDevice,
    IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator, PKEY_AudioEndpoint_FormFactor, eAll,
    eCapture,
};
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantToStringAlloc, PropVariantToUInt32,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, Interface};

use crate::Result;
use crate::sdp::{Uuid, uuid32};

/// Bits of [`crate::Bonded::audio`].
pub const A2DP: u8 = 1;
pub const A2DP_CONNECTED: u8 = 2;
pub const HEADSET: u8 = 4;
pub const HEADSET_CONNECTED: u8 = 8;

/// The device that an endpoint belongs to: `{1}.<instance id>`.
const DEVICE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb3f8fa53_0004_438e_9003_51a46e139bfc),
    pid: 2,
};

/// The profiles among a device's services: it plays music, it is a headset
/// or hands-free.
fn offered(services: &[Uuid]) -> u8 {
    let has = |any: &[u32]| any.iter().any(|u| services.contains(&uuid32(*u)));
    let mut bits = 0;
    if has(&[0x110b]) {
        bits |= A2DP;
    }
    if has(&[0x1108, 0x111e]) {
        bits |= HEADSET;
    }
    bits
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Endpoint {
    container: String,
    /// The hands-free endpoints do not name it.
    address: Option<u64>,
    bits: u8,
}

/// What an endpoint is, from what Windows says of it; `None` when it is no
/// profile that Android has a service for. `calls`: it has a microphone or
/// is for calls. Where the sound chip talks to the radio itself, a device
/// has endpoints of the chip too, which only the container ties to it.
fn endpoint(device: &str, container: &str, calls: bool, active: bool) -> Option<Endpoint> {
    let d = device.to_ascii_uppercase();
    let headset = if d.contains("BTHENUM\\{0000110B-") {
        false
    } else if d.contains("BTHHFENUM\\") || d.contains("BTHENUM\\{0000111E-") {
        true
    } else if d.contains("BTHENUM\\") {
        return None;
    } else {
        calls
    };
    let (has, up) = if headset {
        (HEADSET, HEADSET_CONNECTED)
    } else {
        (A2DP, A2DP_CONNECTED)
    };
    // ...&0&001122AABBCC_C00000000
    let address = d
        .rsplit(['&', '\\'])
        .next()
        .and_then(|l| l.split('_').next())
        .filter(|a| a.len() == 12 && a.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|a| u64::from_str_radix(a, 16).ok());
    Some(Endpoint {
        container: container.to_ascii_uppercase(),
        address,
        bits: has | if active { up } else { 0 },
    })
}

/// `container`: the device's own, `{...}`, if Windows says.
fn bits_of(address: u64, container: Option<&str>, all: &[Endpoint]) -> u8 {
    let same = |e: &Endpoint| container.is_some_and(|c| c.eq_ignore_ascii_case(&e.container));
    all.iter()
        .filter(|e| match e.address {
            Some(a) => a == address,
            None => same(e),
        })
        .fold(0, |b, e| b | e.bits)
}

/// The profiles of a device by its services and by its endpoints: these also
/// tell what is connected, but only of a profile the device offers, when its
/// services are known (a phone has endpoints for the PC as its speaker).
pub fn profiles(services: &[Uuid], endpoints: u8) -> u8 {
    if services.is_empty() {
        return endpoints;
    }
    let has = offered(services);
    has | endpoints & (has | has << 1)
}

/// The endpoints of audio devices, connected or not.
pub struct Endpoints(Vec<Endpoint>);

impl Endpoints {
    /// The profiles of the device at `address` ([`A2DP`] and the like).
    pub fn of(&self, address: u64, container: Option<&str>) -> u8 {
        bits_of(address, container, &self.0)
    }

    pub fn read() -> Result<Endpoints> {
        struct Com(bool);
        impl Drop for Com {
            fn drop(&mut self) {
                if self.0 {
                    // SAFETY: balances the successful call below.
                    unsafe { CoUninitialize() };
                }
            }
        }
        // SAFETY: no pointers. A thread that has another apartment keeps it.
        let _com = Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());
        let mut out = Vec::new();
        // SAFETY: COM calls on interfaces this function owns.
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let all = e.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATEMASK_ALL))?;
            for i in 0..all.GetCount()? {
                let Ok(d) = all.Item(i) else { continue };
                out.extend(read_one(&d));
            }
        }
        Ok(Endpoints(out))
    }
}

fn read_one(d: &IMMDevice) -> Option<Endpoint> {
    // SAFETY: COM calls on a live interface.
    let (store, active) = unsafe {
        (
            d.OpenPropertyStore(STGM_READ).ok()?,
            d.GetState().ok()? == DEVICE_STATE_ACTIVE,
        )
    };
    let container = text(&store, &PKEY_Device_ContainerId).unwrap_or_default();
    // SAFETY: COM calls on live interfaces.
    let calls = unsafe {
        let capture = d.cast::<IMMEndpoint>().and_then(|e| e.GetDataFlow()) == Ok(eCapture);
        let form = store
            .GetValue(&PKEY_AudioEndpoint_FormFactor)
            .and_then(|v| PropVariantToUInt32(&v));
        capture || form.is_ok_and(|f| f == Headset.0 as u32 || f == Handset.0 as u32)
    };
    endpoint(&text(&store, &DEVICE)?, &container, calls, active)
}

fn text(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: a live interface and key; the string is freed once.
    unsafe {
        let v = store.GetValue(key).ok()?;
        let s = PropVariantToStringAlloc(&v).ok()?;
        let t = s.to_string().ok();
        CoTaskMemFree(Some(s.0.cast()));
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_address;

    const HEADPHONES: &str = r"{1}.BTHENUM\{0000110B-0000-1000-8000-00805F9B34FB}_VID&0001004C_PID&2027\6&1615A215&0&001122AABBCC_C00000000";
    const HANDS_FREE: &str = r"{1}.BTHHFENUM\BTHHFPAUDIO\8&2C4F0B2&0&97";

    #[test]
    fn profiles_of_devices() {
        let a = parse_address("00:11:22:AA:BB:CC").unwrap();
        let all = |music, calls| {
            vec![
                endpoint(HEADPHONES, "{c1}", false, music).unwrap(),
                endpoint(HANDS_FREE, "{C1}", true, calls).unwrap(),
                endpoint(HANDS_FREE, "{C2}", true, true).unwrap(),
            ]
        };
        let c = Some("{c1}");
        assert_eq!(bits_of(a, c, &all(false, false)), A2DP | HEADSET);
        assert_eq!(
            bits_of(a, c, &all(true, false)),
            A2DP | A2DP_CONNECTED | HEADSET
        );
        assert_eq!(
            bits_of(a, c, &all(false, true)),
            A2DP | HEADSET | HEADSET_CONNECTED
        );
        // One for calls only, whose endpoints name no address.
        assert_eq!(
            bits_of(a + 1, Some("{C2}"), &all(true, false)),
            HEADSET | HEADSET_CONNECTED
        );
        assert_eq!(bits_of(a + 1, None, &all(true, true)), 0);
        assert_eq!(bits_of(a, c, &[]), 0);
        assert_eq!(offered(&[]), 0);
        assert_eq!(offered(&[uuid32(0x110a), uuid32(0x111f)]), 0, "a phone");
        assert_eq!(offered(&[uuid32(0x110b), uuid32(0x111e)]), A2DP | HEADSET);
        // The PC as the speaker of a phone, and another service.
        for d in [
            &HEADPHONES.replace("110B", "110A")[..],
            &HEADPHONES.replace("110B", "1112"),
        ] {
            assert_eq!(endpoint(d, "", false, true), None);
        }
    }

    /// The endpoints as a PC has them whose sound chip talks to the radio:
    /// Windows' own one stays unplugged while the chip's plays.
    #[test]
    fn endpoints_of_the_sound_chip() {
        const CHIP: &str = r"{1}.INTELAUDIO\CTLR_DEV_A828&LINKTYPE_03\5&39F886AA&0&0000";
        let a = parse_address("00:11:22:AA:BB:CC").unwrap();
        let all = [
            endpoint(HEADPHONES, "{C1}", false, false).unwrap(),
            endpoint(CHIP, "{C1}", false, true).unwrap(),
            endpoint(CHIP, "{C1}", true, false).unwrap(),
            // The PC's own speakers and microphone.
            endpoint(CHIP, "{00000000-0000-0000-FFFF-FFFFFFFFFFFF}", true, true).unwrap(),
        ];
        let bits = bits_of(a, Some("{C1}"), &all);
        assert_eq!(bits, A2DP | A2DP_CONNECTED | HEADSET);
        let (music, calls) = (uuid32(0x110b), uuid32(0x111e));
        assert_eq!(profiles(&[music, calls], bits), bits);
        assert_eq!(profiles(&[music], bits), A2DP | A2DP_CONNECTED);
        assert_eq!(profiles(&[uuid32(0x110a)], bits), 0, "a phone");
        assert_eq!(profiles(&[], bits), bits);
        assert_eq!(bits_of(a, Some("{C9}"), &all), A2DP);
    }
}
