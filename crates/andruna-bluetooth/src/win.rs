//! Classic Bluetooth on Windows (ADR 0268): discovery and what is known of
//! devices through `Windows.Devices`, sockets and service records through
//! Winsock's `AF_BTH`, pairing through Windows' own dialog.

use std::mem::size_of;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Devices::Bluetooth::{BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DevicePairingResultStatus,
    DeviceWatcher,
};
use windows::Foundation::{IReference, TypedEventHandler};
use windows::Win32::Devices::Bluetooth::*;
use windows::Win32::Networking::WinSock::*;
use windows::core::{GUID, HSTRING, IInspectable, Interface, PWSTR};

use crate::classic::{Classic, Discovery, Fail, Found, Link, Listener, Offer, Target};
use crate::sdp::{self, Uuid};
use crate::{Adapter, Bonded, Error, Result, bytes_of, format_address};

/// As long as Android looks for devices, about.
const DISCOVERY: Duration = Duration::from_secs(13);
/// For a device to answer; Windows itself gives up on one that is away.
const CONNECT: Duration = Duration::from_secs(30);
/// The same when Windows may first ask the user to pair.
const CONNECT_SECURE: Duration = Duration::from_secs(120);
/// For the device to end its side after this one has.
const GOODBYE: Duration = Duration::from_secs(2);
/// Between two looks whether a call is still wanted.
const SLICE: i32 = 200;
/// The most devices of a discovery that are followed.
const MAX_DEVICES: usize = 256;
/// The most service records read of a device.
const MAX_RECORDS: usize = 64;

const SIGNAL_STRENGTH: &str = "System.Devices.Aep.SignalStrength";

/// This PC's radio.
#[derive(Default)]
pub struct Windows;

fn start_winsock() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut d = WSADATA::default();
        // SAFETY: `d` is a valid out pointer; Winsock stays for the process.
        unsafe { WSAStartup(0x0202, &mut d) };
    });
}

fn last() -> WSA_ERROR {
    // SAFETY: no arguments.
    unsafe { WSAGetLastError() }
}

fn fail(e: WSA_ERROR) -> Fail {
    match e {
        WSAENETDOWN | WSAEAFNOSUPPORT => Fail::Off,
        WSAEACCES => Fail::Security,
        WSAEADDRINUSE | WSAEMFILE | WSAENOBUFS => Fail::Busy,
        WSAETIMEDOUT | WSAENETUNREACH | WSAEHOSTDOWN | WSAEHOSTUNREACH | WSAECONNREFUSED
        | WSAECONNRESET | WSASERVICE_NOT_FOUND | WSAEADDRNOTAVAIL => Fail::Unreachable(e.0),
        e => Fail::Other(e.0),
    }
}

/// A socket, closed when dropped.
struct Sock(SOCKET);

impl Drop for Sock {
    fn drop(&mut self) {
        // SAFETY: owned by this value.
        unsafe { closesocket(self.0) };
    }
}

fn address_of(btaddr: u64, service: GUID, port: u32) -> SOCKADDR_BTH {
    SOCKADDR_BTH {
        addressFamily: AF_BTH,
        btAddr: btaddr,
        serviceClassId: service,
        port,
    }
}

const ADDRESS_LEN: i32 = size_of::<SOCKADDR_BTH>() as i32;

impl Sock {
    fn new(secure: bool) -> std::result::Result<Self, Fail> {
        start_winsock();
        // SAFETY: plain values; the socket is owned at once.
        let s = unsafe {
            WSASocketW(
                i32::from(AF_BTH),
                SOCK_STREAM.0,
                BTHPROTO_RFCOMM as i32,
                None,
                0,
                WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
            )
        }
        .map_err(|_| fail(last()))?;
        let s = Self(s);
        if secure {
            for option in [SO_BTH_AUTHENTICATE, SO_BTH_ENCRYPT] {
                let on = 1u32.to_ne_bytes();
                // SAFETY: a live socket and a 4-byte value.
                let r = unsafe { setsockopt(s.0, SOL_RFCOMM as i32, option as i32, Some(&on)) };
                if r != 0 {
                    return Err(fail(last()));
                }
            }
        }
        Ok(s)
    }

    fn blocking(&self, yes: bool) -> std::result::Result<(), Fail> {
        let mut n = u32::from(!yes);
        // SAFETY: a live socket and a valid pointer.
        match unsafe { ioctlsocket(self.0, FIONBIO, &mut n) } {
            0 => Ok(()),
            _ => Err(fail(last())),
        }
    }

    /// The address at the other end, or its own.
    fn name(&self, peer: bool) -> std::result::Result<SOCKADDR_BTH, Fail> {
        let mut a = SOCKADDR_BTH::default();
        let mut n = ADDRESS_LEN;
        let p = (&raw mut a).cast::<SOCKADDR>();
        // SAFETY: `a` has room for `n` bytes.
        let r = unsafe {
            if peer {
                getpeername(self.0, p, &mut n)
            } else {
                getsockname(self.0, p, &mut n)
            }
        };
        if r == 0 { Ok(a) } else { Err(fail(last())) }
    }

    /// Waits a slice until the socket can be read (or written).
    /// `Some(true)`: it can; `Some(false)`: it failed.
    fn wait(&self, write: bool) -> Option<bool> {
        let set = || {
            let mut s = FD_SET {
                fd_count: 1,
                ..Default::default()
            };
            s.fd_array[0] = self.0;
            s
        };
        let (mut ready, mut failed) = (set(), set());
        let t = TIMEVAL {
            tv_sec: 0,
            tv_usec: SLICE * 1000,
        };
        let (r, w) = if write {
            (None, Some(&raw mut ready))
        } else {
            (Some(&raw mut ready), None)
        };
        // SAFETY: the sets and the time outlive the call.
        let n = unsafe { select(0, r, w, Some(&raw mut failed), Some(&raw const t)) };
        match n {
            0 => None,
            n if n < 0 => Some(false),
            _ => Some(ready.fd_count > 0),
        }
    }

    fn error(&self) -> WSA_ERROR {
        let mut v = [0u8; 4];
        let mut n = 4;
        // SAFETY: `v` has room for `n` bytes.
        unsafe {
            getsockopt(
                self.0,
                SOL_SOCKET,
                SO_ERROR,
                windows::core::PSTR(v.as_mut_ptr()),
                &mut n,
            )
        };
        WSA_ERROR(i32::from_ne_bytes(v))
    }

    fn link(self) -> std::result::Result<Arc<dyn Link>, Fail> {
        self.blocking(false)?;
        let a = self.name(true)?;
        // Of a connection that was taken, the channel is this side's.
        let port = match a.port {
            0 => self.name(false)?.port,
            p => p,
        };
        Ok(Arc::new(Socket {
            sock: self,
            peer: a.btAddr,
            channel: port as u8,
            ended: OnceLock::new(),
        }))
    }
}

struct Socket {
    sock: Sock,
    peer: u64,
    channel: u8,
    /// When this side ended it.
    ended: OnceLock<Instant>,
}

fn io_error() -> std::io::Error {
    std::io::Error::from_raw_os_error(last().0)
}

impl Link for Socket {
    fn peer(&self) -> u64 {
        self.peer
    }

    fn channel(&self) -> u8 {
        self.channel
    }

    fn recv(&self, into: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.ended.get().is_some_and(|t| t.elapsed() > GOODBYE) {
                return Ok(0);
            }
            // SAFETY: a live socket and a writable buffer.
            match unsafe { recv(self.sock.0, into, SEND_RECV_FLAGS(0)) } {
                n if n >= 0 => return Ok(n as usize),
                _ if last() == WSAEWOULDBLOCK => drop(self.sock.wait(false)),
                _ => return Err(io_error()),
            }
        }
    }

    fn send(&self, mut data: &[u8], go_on: &dyn Fn() -> bool) -> std::io::Result<()> {
        while !data.is_empty() {
            if self.ended.get().is_some() {
                return Err(std::io::ErrorKind::ConnectionAborted.into());
            }
            // SAFETY: a live socket and a readable buffer.
            match unsafe { send(self.sock.0, data, SEND_RECV_FLAGS(0)) } {
                n if n > 0 => data = &data[n as usize..],
                _ if last() != WSAEWOULDBLOCK => return Err(io_error()),
                _ => {
                    if self.sock.wait(true).is_none() && !go_on() {
                        return Err(std::io::ErrorKind::TimedOut.into());
                    }
                }
            }
        }
        Ok(())
    }

    fn end(&self) {
        self.ended.get_or_init(Instant::now);
        // Only this direction: ending both could drop what was sent.
        // SAFETY: a live socket; it is closed when nobody uses it.
        unsafe { shutdown(self.sock.0, SD_SEND) };
    }
}

/// A service and its record, which goes with this or with the process.
struct Service {
    sock: Sock,
    channel: u8,
    record: Option<(Uuid, String)>,
}

impl Service {
    /// Adds the service record, or takes it away.
    fn record(&self, op: WSAESETSERVICEOP) -> std::result::Result<(), Fail> {
        let Some((service, name)) = &self.record else {
            return Ok(());
        };
        let mut own = self.sock.name(false)?;
        let mut guid = GUID::from_u128(*service);
        let mut name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut at = CSADDR_INFO {
            LocalAddr: SOCKET_ADDRESS {
                lpSockaddr: (&raw mut own).cast(),
                iSockaddrLength: ADDRESS_LEN,
            },
            iSocketType: SOCK_STREAM.0,
            iProtocol: BTHPROTO_RFCOMM as i32,
            ..Default::default()
        };
        let q = WSAQUERYSETW {
            dwSize: size_of::<WSAQUERYSETW>() as u32,
            lpszServiceInstanceName: PWSTR(name.as_mut_ptr()),
            lpServiceClassId: &mut guid,
            dwNameSpace: NS_BTH,
            dwNumberOfCsAddrs: 1,
            lpcsaBuffer: &mut at,
            ..Default::default()
        };
        // SAFETY: everything `q` points to lives until the call returns.
        match unsafe { WSASetServiceW(&q, op, 0) } {
            0 => Ok(()),
            _ => Err(fail(last())),
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.record(RNRSERVICE_DELETE);
    }
}

impl Listener for Service {
    fn channel(&self) -> u8 {
        self.channel
    }

    fn accept(&self, wanted: &dyn Fn() -> bool) -> std::result::Result<Arc<dyn Link>, Fail> {
        loop {
            if !wanted() {
                return Err(Fail::Cancelled);
            }
            match self.sock.wait(false) {
                None => continue,
                Some(false) => return Err(fail(self.sock.error())),
                Some(true) => {}
            }
            // SAFETY: a live listening socket; the new one is owned at once.
            match unsafe { accept(self.sock.0, None, None) } {
                // One that is gone already is no reason to stop.
                Ok(s) => match Sock(s).link() {
                    Ok(l) => return Ok(l),
                    Err(_) => continue,
                },
                Err(_) => match last() {
                    WSAEWOULDBLOCK => continue,
                    // Of one connection, for example one that failed to
                    // authenticate; the service goes on.
                    WSAECONNRESET | WSAECONNABORTED | WSAECONNREFUSED | WSAEHOSTDOWN
                    | WSAEACCES | WSAETIMEDOUT | WSAEDISCON => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    e => return Err(fail(e)),
                },
            }
        }
    }
}

/// Reads the service records of a device over the radio.
fn records(address: u64) -> Result<Vec<Vec<u8>>> {
    start_winsock();
    let mut context: Vec<u16> = format!("({})", format_address(address))
        .encode_utf16()
        .chain([0])
        .collect();
    let mut all = GUID::from_u128(sdp::uuid32(L2CAP_PROTOCOL_UUID16));
    let q = WSAQUERYSETW {
        dwSize: size_of::<WSAQUERYSETW>() as u32,
        lpServiceClassId: &mut all,
        dwNameSpace: NS_BTH,
        lpszContext: PWSTR(context.as_mut_ptr()),
        ..Default::default()
    };
    let mut lookup = windows::Win32::Foundation::HANDLE::default();
    // SAFETY: everything `q` points to lives until the call returns.
    let r = unsafe { WSALookupServiceBeginW(&q, LUP_FLUSHCACHE | LUP_RETURN_BLOB, &mut lookup) };
    if r != 0 {
        return Err(Error(format!("service lookup: {}", last().0)));
    }
    let mut out = Vec::new();
    // Of u64s, for the alignment of the structure at its start.
    let mut b = vec![0u64; 8 * 1024];
    while out.len() < MAX_RECORDS {
        let mut n = (b.len() * 8) as u32;
        let set = b.as_mut_ptr().cast::<WSAQUERYSETW>();
        // SAFETY: `b` has room for `n` bytes and is aligned.
        let r = unsafe { WSALookupServiceNextW(lookup, LUP_RETURN_BLOB, &mut n, Some(set)) };
        if r != 0 {
            break;
        }
        // SAFETY: Windows filled the structure; the blob is in the buffer.
        unsafe {
            let blob = (*set).lpBlob;
            if !blob.is_null() && !(*blob).pBlobData.is_null() {
                let bytes = std::slice::from_raw_parts((*blob).pBlobData, (*blob).cbSize as usize);
                out.push(bytes.to_vec());
            }
        }
    }
    // SAFETY: opened above, ended once.
    unsafe { WSALookupServiceEnd(lookup) };
    Ok(out)
}

/// The services of a device that Windows remembers; it is not asked.
pub(crate) fn known_services(d: &BluetoothDevice) -> Result<Vec<Uuid>> {
    let l = d.SdpRecords()?;
    let n = l.Size()?.min(MAX_RECORDS as u32);
    let records: Vec<Vec<u8>> = (0..n)
        .filter_map(|i| bytes_of(&l.GetAt(i).ok()?).ok())
        .collect();
    Ok(sdp::services(records.iter().map(Vec::as_slice)))
}

enum Heard {
    Device(DeviceInformation),
    /// More of one, for example its name.
    More(DeviceInformationUpdate),
    Through,
}

/// Runs a discovery until it is through, too long, or `heard`'s other end
/// hears that nobody wants it.
fn watch(
    w: &DeviceWatcher,
    heard: &Receiver<Option<Heard>>,
    sink: &(dyn Fn(Discovery) + Send + Sync),
) {
    let end = Instant::now() + DISCOVERY;
    let mut devices: Vec<(DeviceInformation, String)> = Vec::new();
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match heard.recv_timeout(left) {
            Ok(Some(Heard::Device(d))) => {
                if let Some(f) = found(&d) {
                    if devices.len() < MAX_DEVICES {
                        devices.push((d, f.name.clone()));
                    }
                    sink(Discovery::Found(f));
                }
            }
            Ok(Some(Heard::More(u))) => {
                let Some((d, name)) = u
                    .Id()
                    .ok()
                    .and_then(|id| devices.iter_mut().find(|d| d.0.Id().is_ok_and(|i| i == id)))
                else {
                    continue;
                };
                // Told again only when it has another name now.
                if d.Update(&u).is_ok()
                    && d.Name().is_ok_and(|n| n != name.as_str())
                    && let Some(f) = found(d)
                {
                    name.clone_from(&f.name);
                    sink(Discovery::Found(f));
                }
            }
            Ok(Some(Heard::Through) | None) | Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = w.Stop();
    sink(Discovery::Done);
}

fn found(d: &DeviceInformation) -> Option<Found> {
    let device = BluetoothDevice::FromIdAsync(&d.Id().ok()?)
        .ok()?
        .join()
        .ok()?;
    let rssi = d
        .Properties()
        .and_then(|p| p.Lookup(&HSTRING::from(SIGNAL_STRENGTH)))
        .and_then(|v: IInspectable| v.cast::<IReference<i32>>()?.Value())
        .ok()
        .and_then(|v| i16::try_from(v).ok());
    Some(Found {
        address: device.BluetoothAddress().ok()?,
        name: d.Name().map(|n| n.to_string()).unwrap_or_default(),
        class_of_device: device
            .ClassOfDevice()
            .and_then(|c| c.RawValue())
            .unwrap_or(0),
        rssi,
    })
}

/// Says that nobody wants the discovery any more.
struct Stop(Sender<Option<Heard>>);

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.0.send(None);
    }
}

impl Classic for Windows {
    fn is_pc(&self) -> bool {
        true
    }

    fn adapter(&self) -> Result<Option<Adapter>> {
        crate::adapter()
    }

    fn bonded(&self) -> Result<Vec<Bonded>> {
        crate::bonded()
    }

    fn discover(&self, sink: Box<dyn Fn(Discovery) + Send + Sync>) -> Result<Box<dyn Send>> {
        let wanted: windows_collections::IIterable<HSTRING> =
            vec![HSTRING::from(SIGNAL_STRENGTH)].into();
        let w = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
            &BluetoothDevice::GetDeviceSelectorFromPairingState(false)?,
            &wanted,
            DeviceInformationKind::AssociationEndpoint,
        )?;
        let (tx, rx) = channel();
        let t = tx.clone();
        w.Added(&TypedEventHandler::new(
            move |_, d: windows::core::Ref<DeviceInformation>| {
                let _ = t.send(Some(Heard::Device(d.ok()?.clone())));
                Ok(())
            },
        ))?;
        let t = tx.clone();
        w.Updated(&TypedEventHandler::new(
            move |_, u: windows::core::Ref<DeviceInformationUpdate>| {
                let _ = t.send(Some(Heard::More(u.ok()?.clone())));
                Ok(())
            },
        ))?;
        let t = tx.clone();
        w.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
            let _ = t.send(Some(Heard::Through));
            Ok(())
        }))?;
        w.Start()?;
        std::thread::Builder::new()
            .name("bt-discovery".into())
            .spawn(move || watch(&w, &rx, &*sink))
            .map_err(|e| Error(e.to_string()))?;
        Ok(Box::new(Stop(tx)))
    }

    fn pair(&self, address: u64) -> Result<bool> {
        let classic = BluetoothDevice::FromBluetoothAddressAsync(address)?.join();
        if let Ok(d) = classic {
            if d.DeviceInformation()?.Pairing()?.IsPaired()? {
                return Ok(true);
            }
            let mut info = BLUETOOTH_DEVICE_INFO {
                dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
                ..Default::default()
            };
            info.Address.Anonymous.ullLong = address;
            // Windows shows its own pairing window, as no callback is set.
            // SAFETY: `info` has its size and outlives the call.
            let r = unsafe {
                BluetoothAuthenticateDeviceEx(
                    None,
                    None,
                    &mut info,
                    None,
                    MITMProtectionNotRequiredGeneralBonding,
                )
            };
            return Ok(r == 0);
        }
        let d = BluetoothLEDevice::FromBluetoothAddressAsync(address)?.join()?;
        let p = d.DeviceInformation()?.Pairing()?;
        let r = p.PairAsync()?.join()?.Status()?;
        Ok(matches!(
            r,
            DevicePairingResultStatus::Paired | DevicePairingResultStatus::AlreadyPaired
        ))
    }

    fn services(&self, address: u64, fresh: bool) -> Result<Vec<Uuid>> {
        let records = if fresh {
            records(address)?
        } else {
            let d = BluetoothDevice::FromBluetoothAddressAsync(address)?.join()?;
            return known_services(&d);
        };
        Ok(sdp::services(records.iter().map(Vec::as_slice)))
    }

    fn connect(
        &self,
        address: u64,
        target: Target,
        secure: bool,
        wanted: &dyn Fn() -> bool,
    ) -> std::result::Result<Arc<dyn Link>, Fail> {
        let s = Sock::new(secure)?;
        s.blocking(false)?;
        let to = match target {
            Target::Service(u) => address_of(address, GUID::from_u128(u), 0),
            Target::Channel(c) => address_of(address, GUID::zeroed(), u32::from(c)),
        };
        // SAFETY: a live socket and an address of the given length.
        let r = unsafe { connect(s.0, (&raw const to).cast(), ADDRESS_LEN) };
        if r != 0 {
            match last() {
                WSAEWOULDBLOCK => {}
                e => return Err(fail(e)),
            }
            let end = Instant::now() + if secure { CONNECT_SECURE } else { CONNECT };
            loop {
                match s.wait(true) {
                    Some(true) => break,
                    Some(false) => {
                        let e = s.error();
                        return Err(match fail(e) {
                            // Windows says so of other failures too.
                            Fail::Off if matches!(self.adapter(), Ok(Some(a)) if a.on) => {
                                Fail::Unreachable(e.0)
                            }
                            f => f,
                        });
                    }
                    None if !wanted() => return Err(Fail::Cancelled),
                    None if Instant::now() >= end => return Err(Fail::Unreachable(0)),
                    None => {}
                }
            }
        }
        s.link()
    }

    fn listen(&self, offer: &Offer) -> std::result::Result<Box<dyn Listener>, Fail> {
        let s = Sock::new(offer.secure)?;
        // BT_PORT_ANY
        let port = offer.channel.map_or(u32::MAX, u32::from);
        let at = address_of(0, GUID::zeroed(), port);
        // SAFETY: a live socket and an address of the given length.
        let ok =
            unsafe { bind(s.0, (&raw const at).cast(), ADDRESS_LEN) == 0 && listen(s.0, 4) == 0 };
        if !ok {
            return Err(fail(last()));
        }
        s.blocking(false)?;
        let own = s.name(false)?;
        let mut l = Service {
            channel: own.port as u8,
            sock: s,
            record: None,
        };
        if let Some(u) = offer.service {
            l.record = Some((u, offer.name.clone()));
            l.record(RNRSERVICE_REGISTER)?;
        }
        Ok(Box::new(l))
    }
}
