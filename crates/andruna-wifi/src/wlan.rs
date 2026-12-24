//! Windows' WLAN API ([`Radio`] in the product).
//!
//! `WlanConnect` with `wlan_connection_mode_temporary_profile` takes the
//! profile's text and stores nothing. Reading the current connection, the
//! networks in range and scanning need Windows' location consent; without it
//! they fail with `ERROR_ACCESS_DENIED`, and the first one of a program
//! makes Windows ask the user.

// The API's constants keep Windows' names.
#![allow(non_upper_case_globals)]

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::Ndis::NDIS_OBJECT_HEADER;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::core::{GUID, PCWSTR};

use crate::ie;
use crate::profile::{Kind, is_ours};
use crate::radio::{
    AccessPoint, Adapter, AdapterId, Connection, Error, Join, Listener, Notice, Radio, Result,
};

/// The most access points passed on.
pub const MAX_ACCESS_POINTS: usize = 256;

fn error(code: u32) -> Error {
    match code {
        5 => Error::Denied,
        // ERROR_FILE_NOT_FOUND, ERROR_NOT_FOUND, ERROR_SERVICE_NOT_ACTIVE,
        // ERROR_SERVICE_DOES_NOT_EXIST
        2 | 1168 | 1062 | 1060 => Error::Gone,
        // ERROR_NDIS_DOT11_POWER_STATE_INVALID
        0x8034_2002 => Error::Off,
        e => Error::Other(e),
    }
}

fn check(code: u32) -> Result<()> {
    if code == 0 { Ok(()) } else { Err(error(code)) }
}

fn guid_text(g: &GUID) -> String {
    format!("{{{g:?}}}")
}

fn guid_of(id: &str) -> Result<GUID> {
    let hex: String = id
        .trim_matches(['{', '}'])
        .chars()
        .filter(|c| *c != '-')
        .collect();
    if hex.len() != 32 {
        return Err(Error::Gone);
    }
    u128::from_str_radix(&hex, 16)
        .map(GUID::from_u128)
        .map_err(|_| Error::Gone)
}

fn text(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

/// A session with the WLAN service.
struct Client(HANDLE);

// SAFETY: a WLAN client handle may be used from any thread.
unsafe impl Send for Client {}
// SAFETY: as above.
unsafe impl Sync for Client {}

impl Client {
    fn open() -> Result<Self> {
        let (mut version, mut h) = (0, HANDLE::default());
        // SAFETY: both are valid out pointers.
        check(unsafe { WlanOpenHandle(WLAN_API_VERSION_2_0, None, &mut version, &mut h) })?;
        Ok(Self(h))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: the handle this owns; closing it waits for its callbacks
        // to end.
        unsafe { WlanCloseHandle(self.0, None) };
    }
}

/// Memory the API allocated.
struct Memory<T>(*mut T);

impl<T> Drop for Memory<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: allocated by a WLAN call, freed once.
            unsafe { WlanFreeMemory(self.0.cast::<c_void>()) };
        }
    }
}

#[derive(Default)]
pub struct Wlan {
    /// The session a network was joined in, open until the next join or the
    /// way back: whether Windows keeps a temporary connection of a closed
    /// session is not documented.
    joined: Mutex<Option<Client>>,
}

impl Wlan {
    fn keep(&self, c: Option<Client>) {
        *self.joined.lock().unwrap_or_else(|e| e.into_inner()) = c;
    }

    /// An interface's value; `min` bytes at least.
    fn query<T: Copy>(c: &Client, g: &GUID, op: WLAN_INTF_OPCODE) -> Result<T> {
        let (mut size, mut data) = (0u32, std::ptr::null_mut::<c_void>());
        // SAFETY: the pointers are valid for the call.
        let r = unsafe { WlanQueryInterface(c.0, g, op, None, &mut size, &mut data, None) };
        let m = Memory(data);
        check(r)?;
        if m.0.is_null() || (size as usize) < size_of::<T>() {
            return Err(Error::Other(13));
        }
        // SAFETY: Windows gave at least `size_of::<T>()` bytes.
        Ok(unsafe { m.0.cast::<T>().read_unaligned() })
    }

    fn radio_on(c: &Client, g: &GUID) -> bool {
        let Ok(s) = Self::query::<WLAN_RADIO_STATE>(c, g, wlan_intf_opcode_radio_state) else {
            return false;
        };
        s.PhyRadioState
            .iter()
            .take(s.dwNumberOfPhys as usize)
            .any(|p| {
                p.dot11SoftwareRadioState == dot11_radio_state_on
                    && p.dot11HardwareRadioState == dot11_radio_state_on
            })
    }

    fn profiles(c: &Client, g: &GUID) -> Result<Vec<String>> {
        let mut list = std::ptr::null_mut();
        // SAFETY: a valid out pointer.
        let r = unsafe { WlanGetProfileList(c.0, g, None, &mut list) };
        let m = Memory(list);
        check(r)?;
        if m.0.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: the list has `dwNumberOfItems` entries.
        let items = unsafe {
            std::slice::from_raw_parts(
                (&raw const (*m.0).ProfileInfo).cast::<WLAN_PROFILE_INFO>(),
                (*m.0).dwNumberOfItems as usize,
            )
        };
        Ok(items.iter().map(|p| text(&p.strProfileName)).collect())
    }
}

fn kind_of(a: DOT11_AUTH_ALGORITHM) -> Option<Kind> {
    match a {
        DOT11_AUTH_ALGO_80211_OPEN => Some(Kind::Open),
        DOT11_AUTH_ALGO_OWE => Some(Kind::Owe),
        DOT11_AUTH_ALGO_RSNA_PSK | DOT11_AUTH_ALGO_WPA_PSK => Some(Kind::Wpa2),
        DOT11_AUTH_ALGO_WPA3_SAE => Some(Kind::Wpa3),
        _ => None,
    }
}

/// Reads one entry of a BSS list whose memory is `total` bytes from `base`.
///
/// # Safety
/// `base` must be readable for `total` bytes.
unsafe fn access_point(base: *const u8, total: usize, at: usize, now: u64) -> Option<AccessPoint> {
    if at.checked_add(size_of::<WLAN_BSS_ENTRY>())? > total {
        return None;
    }
    // SAFETY: the entry lies in the memory (checked above).
    let e = unsafe { base.add(at).cast::<WLAN_BSS_ENTRY>().read_unaligned() };
    let from = at.checked_add(e.ulIeOffset as usize)?;
    let len = (e.ulIeSize as usize).min(ie::MAX_IES);
    let elements = if from.checked_add(len)? <= total {
        // SAFETY: the elements lie in the memory (checked above).
        unsafe { std::slice::from_raw_parts(base.add(from), len) }.to_vec()
    } else {
        Vec::new()
    };
    let ssid = e
        .dot11Ssid
        .ucSSID
        .get(..e.dot11Ssid.uSSIDLength as usize)?
        .to_vec();
    let (security, capabilities) = ie::describe(&elements, e.usCapabilityInformation & 0x10 != 0);
    Some(AccessPoint {
        ssid,
        bssid: e.dot11Bssid,
        rssi: e.lRssi,
        frequency_mhz: e.ulChCenterFrequency / 1000,
        // 100 ns units, as the system time.
        age_ms: (now.saturating_sub(e.ullHostTimestamp) / 10_000).min(u64::from(u32::MAX)) as u32,
        security,
        capabilities,
        elements,
    })
}

fn system_time() -> u64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // From 1601, as FILETIME.
    (since.as_nanos() / 100) as u64 + 116_444_736_000_000_000
}

impl Radio for Wlan {
    fn adapters(&self) -> Result<Vec<Adapter>> {
        // No WLAN service: a PC without Wi-Fi.
        let c = match Client::open() {
            Err(Error::Gone) => return Ok(Vec::new()),
            c => c?,
        };
        let mut list = std::ptr::null_mut();
        // SAFETY: a valid out pointer.
        let r = unsafe { WlanEnumInterfaces(c.0, None, &mut list) };
        let m = Memory(list);
        check(r)?;
        if m.0.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: the list has `dwNumberOfItems` entries.
        let items = unsafe {
            std::slice::from_raw_parts(
                (&raw const (*m.0).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>(),
                (*m.0).dwNumberOfItems as usize,
            )
        };
        Ok(items
            .iter()
            .filter(|i| i.isState != wlan_interface_state_not_ready || items.len() == 1)
            .map(|i| Adapter {
                id: guid_text(&i.InterfaceGuid),
                radio_on: Self::radio_on(&c, &i.InterfaceGuid),
                connected: i.isState == wlan_interface_state_connected,
            })
            .collect())
    }

    /// Windows asks at the first call that needs it. There is no question
    /// to wait for here: until the user answered, the calls are refused.
    fn consent(&self) -> bool {
        match self.adapters() {
            Ok(a) => a
                .first()
                .is_none_or(|a| self.access_points(&a.id) != Err(Error::Denied)),
            Err(_) => false,
        }
    }

    fn current(&self, id: &AdapterId) -> Result<Option<Connection>> {
        let (c, g) = (Client::open()?, guid_of(id)?);
        let a = match Self::query::<WLAN_CONNECTION_ATTRIBUTES>(
            &c,
            &g,
            wlan_intf_opcode_current_connection,
        ) {
            Ok(a) => a,
            // ERROR_INVALID_STATE: on no network.
            Err(Error::Other(5023)) => return Ok(None),
            Err(e) => return Err(e),
        };
        if a.isState != wlan_interface_state_connected {
            return Ok(None);
        }
        let s = &a.wlanAssociationAttributes;
        let len = (s.dot11Ssid.uSSIDLength as usize).min(32);
        Ok(Some(Connection {
            profile: text(&a.strProfileName),
            stored: matches!(
                a.wlanConnectionMode,
                wlan_connection_mode_profile | wlan_connection_mode_auto
            ),
            ssid: s.dot11Ssid.ucSSID[..len].to_vec(),
            bssid: s.dot11Bssid,
            // Windows' quality is linear from -100 dBm (0) to -50 (100).
            rssi: (s.wlanSignalQuality.min(100) / 2) as i32 - 100,
            rx_kbps: s.ulRxRate,
            tx_kbps: s.ulTxRate,
            kind: kind_of(a.wlanSecurityAttributes.dot11AuthAlgorithm),
        }))
    }

    fn scan(&self, id: &AdapterId) -> Result<()> {
        let (c, g) = (Client::open()?, guid_of(id)?);
        // SAFETY: the handle and the GUID are valid for the call.
        check(unsafe { WlanScan(c.0, &g, None, None, None) })
    }

    fn access_points(&self, id: &AdapterId) -> Result<Vec<AccessPoint>> {
        let (c, g) = (Client::open()?, guid_of(id)?);
        let mut list = std::ptr::null_mut();
        // SAFETY: a valid out pointer; no SSID means all networks.
        let r = unsafe {
            WlanGetNetworkBssList(c.0, &g, None, dot11_BSS_type_any, false, None, &mut list)
        };
        let m = Memory(list);
        check(r)?;
        if m.0.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: the list starts with its size and count.
        let (total, count) = unsafe { ((*m.0).dwTotalSize, (*m.0).dwNumberOfItems) };
        let first = std::mem::offset_of!(WLAN_BSS_LIST, wlanBssEntries);
        let now = system_time();
        let mut all: Vec<AccessPoint> = (0..count as usize)
            .map_while(|i| {
                i.checked_mul(size_of::<WLAN_BSS_ENTRY>())?
                    .checked_add(first)
            })
            .take_while(|at| *at < total as usize)
            // SAFETY: the list is `dwTotalSize` bytes.
            .filter_map(|at| unsafe { access_point(m.0.cast::<u8>(), total as usize, at, now) })
            .collect();
        all.sort_by_key(|a| -a.rssi);
        all.truncate(MAX_ACCESS_POINTS);
        Ok(all)
    }

    fn has_profile(&self, id: &AdapterId, name: &str) -> Result<bool> {
        let (c, g) = (Client::open()?, guid_of(id)?);
        Ok(Self::profiles(&c, &g)?.iter().any(|p| p == name))
    }

    fn own_profiles(&self, id: &AdapterId) -> Result<Vec<String>> {
        let (c, g) = (Client::open()?, guid_of(id)?);
        let mut p = Self::profiles(&c, &g)?;
        p.retain(|n| is_ours(n));
        Ok(p)
    }

    fn watch(&self, listener: Listener) -> Result<Box<dyn Send>> {
        let w = Watch {
            client: Client::open()?,
            listener: Box::new(listener),
        };
        let context = (&raw const *w.listener).cast::<c_void>();
        // Only the connection manager's notices, which need no consent.
        // SAFETY: the context is boxed in `w`, which closes the client (and
        // so waits for the callbacks) before it frees it.
        check(unsafe {
            WlanRegisterNotification(
                w.client.0,
                WLAN_NOTIFICATION_SOURCE_ACM,
                false,
                Some(on_notice),
                Some(context),
                None,
                None,
            )
        })?;
        Ok(Box::new(w))
    }

    fn join(&self, id: &AdapterId, join: &Join) -> Result<()> {
        let (c, g) = (Client::open()?, guid_of(id)?);
        let mut xml: Vec<u16> = Vec::with_capacity(join.profile_xml.len() + 1);
        xml.extend(join.profile_xml.encode_utf16());
        xml.push(0);
        let mut ssid = DOT11_SSID::default();
        let len = join.ssid.len().min(32);
        ssid.uSSIDLength = len as u32;
        ssid.ucSSID[..len].copy_from_slice(&join.ssid[..len]);
        // DOT11_BSSID_LIST with as many addresses as given: its size is
        // rounded up to whole u32s, which also aligns it.
        let n = join.bssids.len();
        let bytes = std::mem::offset_of!(DOT11_BSSID_LIST, BSSIDs) + n * 6;
        let mut list = vec![
            0u32;
            bytes
                .div_ceil(4)
                .max(size_of::<DOT11_BSSID_LIST>().div_ceil(4))
        ];
        let head = list.as_mut_ptr().cast::<DOT11_BSSID_LIST>();
        // SAFETY: `list` is large enough for the header and `n` addresses,
        // and aligned.
        unsafe {
            (*head).Header = NDIS_OBJECT_HEADER {
                // NDIS_OBJECT_TYPE_DEFAULT
                Type: 0x80,
                Revision: DOT11_BSSID_LIST_REVISION_1 as u8,
                Size: size_of::<DOT11_BSSID_LIST>() as u16,
            };
            (*head).uNumOfEntries = n as u32;
            (*head).uTotalNumOfEntries = n as u32;
            let to = (&raw mut (*head).BSSIDs).cast::<u8>();
            for (i, b) in join.bssids.iter().enumerate() {
                std::ptr::copy_nonoverlapping(b.as_ptr(), to.add(i * 6), 6);
            }
        }
        let p = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_temporary_profile,
            strProfile: PCWSTR(xml.as_ptr()),
            pDot11Ssid: &mut ssid,
            pDesiredBssidList: if n == 0 { std::ptr::null_mut() } else { head },
            dot11BssType: dot11_BSS_type_infrastructure,
            dwFlags: 0,
        };
        // SAFETY: everything `p` points to lives until the call returns.
        let r = unsafe { WlanConnect(c.0, &g, &p, None) };
        xml.fill(0);
        std::hint::black_box(&xml);
        check(r)?;
        self.keep(Some(c));
        Ok(())
    }

    fn rejoin(&self, id: &AdapterId, profile: &str) -> Result<()> {
        let (c, g) = (Client::open()?, guid_of(id)?);
        let name: Vec<u16> = profile.encode_utf16().chain([0]).collect();
        let p = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_profile,
            strProfile: PCWSTR(name.as_ptr()),
            pDot11Ssid: std::ptr::null_mut(),
            pDesiredBssidList: std::ptr::null_mut(),
            dot11BssType: dot11_BSS_type_infrastructure,
            dwFlags: 0,
        };
        // SAFETY: `name` lives until the call returns.
        check(unsafe { WlanConnect(c.0, &g, &p, None) })?;
        self.keep(None);
        Ok(())
    }

    fn leave(&self, id: &AdapterId) -> Result<()> {
        let (c, g) = (Client::open()?, guid_of(id)?);
        // SAFETY: the handle and the GUID are valid for the call.
        match check(unsafe { WlanDisconnect(c.0, &g, None) }) {
            // ERROR_INVALID_STATE: on no network.
            Ok(()) | Err(Error::Other(5023)) => {}
            Err(e) => return Err(e),
        }
        self.keep(None);
        Ok(())
    }

    fn delete_own_profile(&self, id: &AdapterId, name: &str) -> Result<()> {
        if !is_ours(name) {
            return Err(Error::Other(87));
        }
        let (c, g) = (Client::open()?, guid_of(id)?);
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: `name` is NUL-terminated and lives until the call returns.
        match check(unsafe { WlanDeleteProfile(c.0, &g, PCWSTR(name.as_ptr()), None) }) {
            // It is not there.
            Err(Error::Gone) => Ok(()),
            r => r,
        }
    }
}

struct Watch {
    // Dropped first: no callback runs after it is closed.
    client: Client,
    listener: Box<Listener>,
}

unsafe extern "system" fn on_notice(data: *mut L2_NOTIFICATION_DATA, context: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if data.is_null() || context.is_null() {
            return;
        }
        // SAFETY: Windows' notification, valid during the callback.
        let code = unsafe { (*data).NotificationCode } as i32;
        // SAFETY: the listener boxed in the live `Watch`.
        let listener: Arc<_> = unsafe { &*context.cast::<Listener>() }.clone();
        match WLAN_NOTIFICATION_ACM(code) {
            wlan_notification_acm_scan_complete => listener(Notice::ScanDone { ok: true }),
            wlan_notification_acm_scan_fail => listener(Notice::ScanDone { ok: false }),
            wlan_notification_acm_connection_complete
            | wlan_notification_acm_disconnected
            | wlan_notification_acm_interface_arrival
            | wlan_notification_acm_interface_removal => listener(Notice::Changed),
            _ => {}
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_ids() {
        let g = GUID::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        assert_eq!(guid_text(&g), "{01234567-89AB-CDEF-0123-456789ABCDEF}");
        assert_eq!(guid_of(&guid_text(&g)).unwrap(), g);
        assert_eq!(guid_of("{0123}"), Err(Error::Gone));
        assert_eq!(
            guid_of("{01234567-89AB-CDEF-0123-456789ABCDEG}"),
            Err(Error::Gone)
        );
    }

    /// A BSS list whose offsets and sizes are not to be trusted.
    #[test]
    fn entries_outside_the_list_are_left_out() {
        let size = size_of::<WLAN_BSS_ENTRY>();
        let mut e = WLAN_BSS_ENTRY::default();
        e.dot11Ssid.uSSIDLength = 2;
        e.dot11Ssid.ucSSID[..2].copy_from_slice(b"ab");
        e.ulChCenterFrequency = 2_437_000;
        let read = |e: &WLAN_BSS_ENTRY, total: usize| {
            let mut m = vec![0u8; size + 8];
            // SAFETY: `m` has room for the entry.
            unsafe { m.as_mut_ptr().cast::<WLAN_BSS_ENTRY>().write_unaligned(*e) };
            // SAFETY: `total` is at most the memory's size.
            unsafe { access_point(m.as_ptr(), total.min(m.len()), 0, 0) }
        };
        e.ulIeOffset = size as u32;
        e.ulIeSize = 8;
        let a = read(&e, size + 8).unwrap();
        assert_eq!((a.ssid.as_slice(), a.frequency_mhz), (&b"ab"[..], 2437));
        assert_eq!(a.elements.len(), 8);
        assert!(read(&e, size - 1).is_none());
        e.ulIeSize = 9;
        assert!(read(&e, size + 8).unwrap().elements.is_empty());
        e.ulIeOffset = u32::MAX;
        assert!(read(&e, size + 8).unwrap().elements.is_empty());
        e.dot11Ssid.uSSIDLength = 33;
        assert!(read(&e, size + 8).is_none());
    }

    /// Only what needs no consent and changes nothing.
    #[test]
    fn the_adapters_of_this_pc() {
        let a = Wlan::default().adapters().unwrap();
        eprintln!("{} Wi-Fi adapter(s)", a.len());
        for a in a {
            assert!(guid_of(&a.id).is_ok());
            assert!(!a.connected || a.radio_on);
        }
        let r = Wlan::default().delete_own_profile(&"{0}".to_string(), "Home");
        assert_eq!(r, Err(Error::Other(87)), "only Andruna's own");
    }
}
