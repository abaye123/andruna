//! The GATT client on `BluetoothLEDevice` and `GattSession`.
//!
//! Attributes are named by their handles, as Android names them
//! (`BluetoothGattCharacteristic.getInstanceId`). Results carry Android's
//! GATT status: 0 for success, the ATT error the device answered, or
//! [`GATT_FAILURE`] when the device cannot be reached.
//!
//! Windows does not let a program write the Client Characteristic
//! Configuration descriptor (0x2902) as data: a write to it becomes
//! `WriteClientCharacteristicConfigurationDescriptor` on its characteristic,
//! and with notifications or indications on, the characteristic's value
//! changes go to the event callback ([`Event::Value`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattClientCharacteristicConfigurationDescriptorValue,
    GattCommunicationStatus, GattDescriptor, GattSession, GattValueChangedEventArgs,
    GattWriteOption,
};
use windows::Devices::Bluetooth::{
    BluetoothAddressType, BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Foundation::TypedEventHandler;
use windows::core::GUID;

use crate::{Error, Result, buffer_of, bytes_of};

/// `GATT_FAILURE`: the operation could not be done (Android's 0x101).
pub const GATT_FAILURE: i32 = 0x101;
/// `GATT_READ_NOT_PERMITTED` / `GATT_WRITE_NOT_PERMITTED`.
pub const GATT_READ_NOT_PERMITTED: i32 = 2;
pub const GATT_WRITE_NOT_PERMITTED: i32 = 3;
/// The Client Characteristic Configuration descriptor.
pub const CCCD: &str = "00002902-0000-1000-8000-00805f9b34fb";

/// Android's string form of a UUID (lower case).
pub fn uuid_string(g: GUID) -> String {
    let v = g.to_u128();
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        (v >> 96) as u32,
        (v >> 80) as u16,
        (v >> 64) as u16,
        (v >> 48) as u16,
        v & 0xffff_ffff_ffff
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub uuid: String,
    pub handle: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Characteristic {
    pub uuid: String,
    pub handle: u16,
    /// Android's `PROPERTY_*` bits (the low byte of Windows' properties is
    /// the same).
    pub properties: u8,
    pub descriptors: Vec<Descriptor>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub uuid: String,
    pub handle: u16,
    pub characteristics: Vec<Characteristic>,
}

/// What a connection reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Connected(bool),
    /// A notification or indication.
    Value {
        handle: u16,
        value: Vec<u8>,
    },
}

enum Attribute {
    Characteristic(GattCharacteristic),
    Descriptor(GattDescriptor, GattCharacteristic),
}

/// A connection to an LE device; dropping it disconnects.
pub struct Client {
    device: BluetoothLEDevice,
    session: GattSession,
    status_token: i64,
    attributes: Mutex<HashMap<u16, Attribute>>,
    /// Characteristics with notifications on: their value-changed tokens.
    subscribed: Mutex<HashMap<u16, (GattCharacteristic, i64)>>,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
    /// The address type Windows found the device by.
    random: bool,
    /// Whether the link was up at any time.
    ever_connected: Arc<AtomicBool>,
}

fn status_of(s: GattCommunicationStatus, protocol: Option<u8>, write: bool) -> i32 {
    match s {
        GattCommunicationStatus::Success => 0,
        GattCommunicationStatus::ProtocolError => protocol.map_or(GATT_FAILURE, i32::from),
        GattCommunicationStatus::AccessDenied => {
            if write {
                GATT_WRITE_NOT_PERMITTED
            } else {
                GATT_READ_NOT_PERMITTED
            }
        }
        _ => GATT_FAILURE,
    }
}

impl Client {
    /// Connects to `address` (a random address when `random`); events go
    /// to `on_event` on Windows' threads.
    pub fn connect(
        address: u64,
        random: bool,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Client> {
        let kind = if random {
            BluetoothAddressType::Random
        } else {
            BluetoothAddressType::Public
        };
        // A paired device is listed by its address without its type: the
        // other type is tried too.
        let other = if random {
            BluetoothAddressType::Public
        } else {
            BluetoothAddressType::Random
        };
        let (device, random) =
            BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(address, kind)?
                .join()
                .map(|d| (d, random))
                .or_else(|_| {
                    BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(
                        address, other,
                    )?
                    .join()
                    .map(|d| (d, !random))
                })
                .map_err(|_| Error(format!("no LE device {}", crate::format_address(address))))?;
        let on_event: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(on_event);
        let cb = on_event.clone();
        let ever_connected = Arc::new(AtomicBool::new(false));
        let ever = ever_connected.clone();
        let status_token = device.ConnectionStatusChanged(&TypedEventHandler::new(
            move |d: windows::core::Ref<BluetoothLEDevice>, _| {
                if let Ok(d) = d.ok() {
                    let up = d.ConnectionStatus()? == BluetoothConnectionStatus::Connected;
                    if up {
                        ever.store(true, Ordering::SeqCst);
                    }
                    cb(Event::Connected(up));
                }
                Ok(())
            },
        ))?;
        // A session that keeps the link up makes Windows connect now.
        let session = GattSession::FromDeviceIdAsync(&device.BluetoothDeviceId()?)?.join()?;
        session.SetMaintainConnection(true)?;
        Ok(Client {
            device,
            session,
            status_token,
            attributes: Mutex::default(),
            subscribed: Mutex::default(),
            on_event,
            random,
            ever_connected,
        })
    }

    pub fn connected(&self) -> bool {
        let up = self
            .device
            .ConnectionStatus()
            .is_ok_and(|s| s == BluetoothConnectionStatus::Connected);
        if up {
            self.ever_connected.store(true, Ordering::SeqCst);
        }
        up
    }

    /// Whether the link was up at any time since the connect.
    pub fn has_connected(&self) -> bool {
        self.ever_connected.load(Ordering::SeqCst) || self.connected()
    }

    /// Whether Windows found the device by its random address type.
    pub fn random(&self) -> bool {
        self.random
    }

    /// The largest ATT PDU Windows negotiated (Android's MTU).
    pub fn mtu(&self) -> u16 {
        self.session.MaxPduSize().unwrap_or(23)
    }

    /// Discovers the services, their characteristics and descriptors
    /// (from the device, not Windows' cache).
    pub fn discover(&self) -> Result<Vec<Service>> {
        let r = self
            .device
            .GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)?
            .join()?;
        if r.Status()? != GattCommunicationStatus::Success {
            return Err(Error(format!(
                "service discovery failed: {:?}",
                r.Status()?
            )));
        }
        let mut out = Vec::new();
        let mut attrs = HashMap::new();
        let services = r.Services()?;
        for i in 0..services.Size()? {
            let s = services.GetAt(i)?;
            let mut chars = Vec::new();
            // A service Windows keeps for itself (HID) answers AccessDenied:
            // it is listed without characteristics.
            if let Ok(cr) = s
                .GetCharacteristicsWithCacheModeAsync(BluetoothCacheMode::Uncached)?
                .join()
                && cr.Status()? == GattCommunicationStatus::Success
            {
                let list = cr.Characteristics()?;
                for j in 0..list.Size()? {
                    let c = list.GetAt(j)?;
                    let mut descs = Vec::new();
                    if let Ok(dr) = c
                        .GetDescriptorsWithCacheModeAsync(BluetoothCacheMode::Uncached)?
                        .join()
                        && dr.Status()? == GattCommunicationStatus::Success
                    {
                        let dl = dr.Descriptors()?;
                        for k in 0..dl.Size()? {
                            let d = dl.GetAt(k)?;
                            let handle = d.AttributeHandle()?;
                            descs.push(Descriptor {
                                uuid: uuid_string(d.Uuid()?),
                                handle,
                            });
                            attrs.insert(handle, Attribute::Descriptor(d, c.clone()));
                        }
                    }
                    let handle = c.AttributeHandle()?;
                    chars.push(Characteristic {
                        uuid: uuid_string(c.Uuid()?),
                        handle,
                        properties: (c.CharacteristicProperties()?.0 & 0xff) as u8,
                        descriptors: descs,
                    });
                    attrs.insert(handle, Attribute::Characteristic(c));
                }
            }
            out.push(Service {
                uuid: uuid_string(s.Uuid()?),
                handle: s.AttributeHandle()?,
                characteristics: chars,
            });
        }
        *self.attributes.lock().unwrap_or_else(|e| e.into_inner()) = attrs;
        Ok(out)
    }

    fn attribute<T>(&self, handle: u16, f: impl FnOnce(&Attribute) -> T) -> Result<T> {
        let a = self.attributes.lock().unwrap_or_else(|e| e.into_inner());
        a.get(&handle)
            .map(f)
            .ok_or_else(|| Error(format!("no attribute {handle} (discover first)")))
    }

    /// Reads a characteristic's or descriptor's value: (status, value).
    pub fn read(&self, handle: u16) -> Result<(i32, Vec<u8>)> {
        enum Which {
            C(GattCharacteristic),
            D(GattDescriptor),
        }
        let w = self.attribute(handle, |a| match a {
            Attribute::Characteristic(c) => Which::C(c.clone()),
            Attribute::Descriptor(d, _) => Which::D(d.clone()),
        })?;
        let r = match w {
            Which::C(c) => c
                .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)?
                .join()?,
            Which::D(d) => d
                .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)?
                .join()?,
        };
        let protocol = r.ProtocolError().ok().and_then(|p| p.Value().ok());
        let status = status_of(r.Status()?, protocol, false);
        let value = if status == 0 {
            bytes_of(&r.Value()?)?
        } else {
            Vec::new()
        };
        Ok((status, value))
    }

    /// Writes a characteristic (with or without a response) or a
    /// descriptor; returns the status.
    pub fn write(&self, handle: u16, value: &[u8], with_response: bool) -> Result<i32> {
        enum Which {
            C(GattCharacteristic),
            Cccd(GattCharacteristic),
            D(GattDescriptor),
        }
        let w = self.attribute(handle, |a| match a {
            Attribute::Characteristic(c) => Which::C(c.clone()),
            Attribute::Descriptor(d, c) => {
                if d.Uuid().map(uuid_string).is_ok_and(|u| u == CCCD) {
                    Which::Cccd(c.clone())
                } else {
                    Which::D(d.clone())
                }
            }
        })?;
        let r = match w {
            Which::C(c) => {
                let option = if with_response {
                    GattWriteOption::WriteWithResponse
                } else {
                    GattWriteOption::WriteWithoutResponse
                };
                c.WriteValueWithResultAndOptionAsync(&buffer_of(value)?, option)?
                    .join()?
            }
            Which::D(d) => d.WriteValueWithResultAsync(&buffer_of(value)?)?.join()?,
            Which::Cccd(c) => return self.configure(c, value),
        };
        let protocol = r.ProtocolError().ok().and_then(|p| p.Value().ok());
        Ok(status_of(r.Status()?, protocol, true))
    }

    /// A CCCD write: notifications (bit 0), indications (bit 1) or none.
    fn configure(&self, c: GattCharacteristic, value: &[u8]) -> Result<i32> {
        let bits = value.first().copied().unwrap_or(0);
        let mode = if bits & 1 != 0 {
            GattClientCharacteristicConfigurationDescriptorValue::Notify
        } else if bits & 2 != 0 {
            GattClientCharacteristicConfigurationDescriptorValue::Indicate
        } else {
            GattClientCharacteristicConfigurationDescriptorValue::None
        };
        let handle = c.AttributeHandle()?;
        let mut subs = self.subscribed.lock().unwrap_or_else(|e| e.into_inner());
        if mode != GattClientCharacteristicConfigurationDescriptorValue::None
            && !subs.contains_key(&handle)
        {
            let cb = self.on_event.clone();
            let token = c.ValueChanged(&TypedEventHandler::new(
                move |_, args: windows::core::Ref<GattValueChangedEventArgs>| {
                    if let Ok(a) = args.ok()
                        && let Ok(v) = bytes_of(&a.CharacteristicValue()?)
                    {
                        cb(Event::Value { handle, value: v });
                    }
                    Ok(())
                },
            ))?;
            subs.insert(handle, (c.clone(), token));
        }
        let r = c
            .WriteClientCharacteristicConfigurationDescriptorWithResultAsync(mode)?
            .join()?;
        let protocol = r.ProtocolError().ok().and_then(|p| p.Value().ok());
        let status = status_of(r.Status()?, protocol, true);
        if (mode == GattClientCharacteristicConfigurationDescriptorValue::None || status != 0)
            && let Some((c, t)) = subs.remove(&handle)
        {
            let _ = c.RemoveValueChanged(t);
        }
        Ok(status)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        for (_, (c, t)) in self
            .subscribed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
        {
            let _ = c.RemoveValueChanged(t);
        }
        self.attributes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let _ = self.session.SetMaintainConnection(false);
        let _ = self.session.Close();
        let _ = self.device.RemoveConnectionStatusChanged(self.status_token);
        let _ = self.device.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_as_android_writes_them() {
        let g = GUID::from_u128(0x0000_180f_0000_1000_8000_0080_5f9b_34fb);
        assert_eq!(uuid_string(g), "0000180f-0000-1000-8000-00805f9b34fb");
    }
}
