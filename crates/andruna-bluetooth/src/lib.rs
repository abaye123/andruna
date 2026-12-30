//! The PC's Bluetooth radio for sysd (ADR 0135), on Windows' Bluetooth
//! APIs (WinRT, `Windows.Devices.Bluetooth`). App processes never open the
//! radio: the system server's Bluetooth services ask sysd, which calls
//! this crate.
//!
//! - [`adapter`]: the radio (present, on or off, name, address, LE and
//!   classic support), turning it on or off.
//! - [`bonded`]: the devices paired with Windows.
//! - [`Scanner`]: LE scanning (advertisements with their raw AD
//!   structures, RSSI, address type, connectable).
//! - [`gatt`]: the GATT client.
//! - [`classic`], [`win`]: classic discovery, pairing and RFCOMM (ADR
//!   0268), which apps use through [`sockets`].
//!
//! Windows' asynchronous calls are waited for (`join`) on the caller's
//! thread; events arrive on Windows' threads and go to the callbacks given.

/// The tests' synthetic radio is shared with other crates' tests.
#[cfg(test)]
extern crate self as andruna_bluetooth;

pub mod audio;
pub mod classic;
pub mod gatt;
mod scan;
pub mod sdp;
pub mod service;
pub mod sockets;
pub mod win;
pub mod wire;

pub use scan::{Advertisement, Scanner};

use windows::Devices::Bluetooth::{BluetoothAdapter, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioState};
use windows::Foundation::IReference;
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows::Win32::Devices::Bluetooth::{
    BLUETOOTH_FIND_RADIO_PARAMS, BluetoothFindFirstRadio, BluetoothFindRadioClose,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::core::{GUID, HSTRING, Interface};

/// An error of Windows' Bluetooth APIs, as text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Self(format!("{} ({:#010x})", e.message(), e.code().0))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The PC's Bluetooth adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    /// The radio is on.
    pub on: bool,
    /// The radio's name in Windows (for example "Bluetooth").
    pub radio_name: String,
    /// The adapter's public address (48 bits).
    pub address: u64,
    pub low_energy: bool,
    pub classic: bool,
    /// LE central role (scanning and connecting).
    pub central: bool,
    pub peripheral: bool,
    /// The largest LE advertisement Windows can send.
    pub max_advertisement_len: u32,
}

/// The default adapter, `None` when the PC has no Bluetooth radio.
pub fn adapter() -> Result<Option<Adapter>> {
    let Ok(a) = BluetoothAdapter::GetDefaultAsync()?.join() else {
        return Ok(None);
    };
    let radio = a.GetRadioAsync().and_then(|r| r.join()).ok();
    // Windows may keep the radio itself from a program (its privacy
    // settings), which does not mean that it is off.
    let on = radio
        .as_ref()
        .and_then(|r| r.State().ok())
        .map_or_else(radio_found, |s| s == RadioState::On);
    let radio_name = radio
        .as_ref()
        .and_then(|r| r.Name().ok())
        .map(|n| n.to_string())
        .unwrap_or_default();
    Ok(Some(Adapter {
        on,
        radio_name,
        address: a.BluetoothAddress()?,
        low_energy: a.IsLowEnergySupported()?,
        classic: a.IsClassicSupported()?,
        central: a.IsCentralRoleSupported()?,
        peripheral: a.IsPeripheralRoleSupported()?,
        max_advertisement_len: a.MaxAdvertisementDataLength().unwrap_or(31),
    }))
}

/// Whether Windows' older API finds a radio, which it does while it is on.
pub fn radio_found() -> bool {
    let params = BLUETOOTH_FIND_RADIO_PARAMS {
        dwSize: size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
    };
    let mut radio = HANDLE::default();
    // SAFETY: `params` and `radio` live across the call; both handles it
    // gives are closed once.
    unsafe {
        let Ok(find) = BluetoothFindFirstRadio(&params, &mut radio) else {
            return false;
        };
        let _ = BluetoothFindRadioClose(find);
        let _ = CloseHandle(radio);
    }
    true
}

fn radio() -> Result<Radio> {
    let a = BluetoothAdapter::GetDefaultAsync()?
        .join()
        .map_err(|_| Error("no Bluetooth adapter".into()))?;
    Ok(a.GetRadioAsync()?.join()?)
}

/// Turns the radio on or off; whether Windows let this program do it (the
/// user may deny it in Windows' privacy settings, or the radio may be off
/// in airplane mode).
pub fn set_radio(on: bool) -> Result<bool> {
    let access = Radio::RequestAccessAsync()?.join()?;
    if access != RadioAccessStatus::Allowed {
        return Ok(false);
    }
    let r = radio()?;
    let want = if on { RadioState::On } else { RadioState::Off };
    let status = r.SetStateAsync(want)?.join()?;
    Ok(status == RadioAccessStatus::Allowed)
}

/// A device paired with Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bonded {
    pub address: u64,
    pub name: String,
    /// Paired as an LE device (else classic).
    pub low_energy: bool,
    /// The classic device's class of device (0 for LE).
    pub class_of_device: u32,
    pub connected: bool,
    /// The audio profiles Windows uses it with, and which are connected
    /// ([`audio::A2DP`] and the like).
    pub audio: u8,
}

/// The devices paired with Windows, classic and LE (a dual-mode device
/// appears once, as classic).
pub fn bonded() -> Result<Vec<Bonded>> {
    /// The device that Windows takes several of its parts to be.
    const CONTAINER: &str = "System.Devices.Aep.ContainerId";
    let mut out: Vec<Bonded> = Vec::new();
    let more: windows_collections::IIterable<HSTRING> = vec![HSTRING::from(CONTAINER)].into();
    let classic = DeviceInformation::FindAllAsyncAqsFilterAndAdditionalProperties(
        &BluetoothDevice::GetDeviceSelectorFromPairingState(true)?,
        &more,
    )?
    .join()?;
    // The container and the services of each.
    let mut more_of = Vec::new();
    for i in 0..classic.Size()? {
        let info = classic.GetAt(i)?;
        let Ok(d) = BluetoothDevice::FromIdAsync(&info.Id()?)?.join() else {
            continue;
        };
        let container = info
            .Properties()
            .and_then(|p| p.Lookup(&HSTRING::from(CONTAINER)))
            .and_then(|v| v.cast::<IReference<GUID>>()?.Value());
        more_of.push((
            container.ok().map(|g| format!("{{{g:?}}}")),
            win::known_services(&d).unwrap_or_default(),
        ));
        out.push(Bonded {
            address: d.BluetoothAddress()?,
            name: d.Name()?.to_string(),
            low_energy: false,
            class_of_device: d.ClassOfDevice().and_then(|c| c.RawValue()).unwrap_or(0),
            connected: d.ConnectionStatus().map(|s| s.0 == 1).unwrap_or(false),
            audio: 0,
        });
    }
    if !out.is_empty() {
        let all = audio::Endpoints::read().ok();
        for (b, (container, services)) in out.iter_mut().zip(&more_of) {
            let endpoints = all.as_ref().map(|a| a.of(b.address, container.as_deref()));
            b.audio = audio::profiles(services, endpoints.unwrap_or(0));
        }
    }
    let le = DeviceInformation::FindAllAsyncAqsFilter(
        &BluetoothLEDevice::GetDeviceSelectorFromPairingState(true)?,
    )?
    .join()?;
    for i in 0..le.Size()? {
        let info = le.GetAt(i)?;
        let Ok(d) = BluetoothLEDevice::FromIdAsync(&info.Id()?)?.join() else {
            continue;
        };
        let address = d.BluetoothAddress()?;
        if out.iter().any(|b| b.address == address) {
            continue;
        }
        out.push(Bonded {
            address,
            name: d.Name()?.to_string(),
            low_energy: true,
            class_of_device: 0,
            connected: d.ConnectionStatus().map(|s| s.0 == 1).unwrap_or(false),
            audio: 0,
        });
    }
    out.sort_by_key(|b| b.address);
    Ok(out)
}

/// `AA:BB:CC:DD:EE:FF` for a 48-bit address.
pub fn format_address(a: u64) -> String {
    let b = a.to_be_bytes();
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        b[2], b[3], b[4], b[5], b[6], b[7]
    )
}

/// The 48-bit address of `AA:BB:CC:DD:EE:FF`.
pub fn parse_address(s: &str) -> Option<u64> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut v = 0u64;
    for p in parts {
        if p.len() != 2 {
            return None;
        }
        v = v << 8 | u64::from(u8::from_str_radix(p, 16).ok()?);
    }
    Some(v)
}

pub(crate) fn bytes_of(b: &IBuffer) -> Result<Vec<u8>> {
    let r = DataReader::FromBuffer(b)?;
    let mut v = vec![0u8; r.UnconsumedBufferLength()? as usize];
    r.ReadBytes(&mut v)?;
    Ok(v)
}

pub(crate) fn buffer_of(v: &[u8]) -> Result<IBuffer> {
    let w = DataWriter::new()?;
    w.WriteBytes(v)?;
    Ok(w.DetachBuffer()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(format_address(0x0011_22AA_BBCC), "00:11:22:AA:BB:CC");
        assert_eq!(parse_address("00:11:22:aa:bb:cc"), Some(0x0011_22AA_BBCC));
        assert_eq!(parse_address("00:11:22:aa:bb"), None);
        assert_eq!(parse_address("00:11:22:aa:bb:cg"), None);
    }
}
