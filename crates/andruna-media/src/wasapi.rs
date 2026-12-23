//! The WASAPI and MMDevice calls, in small wrappers: every `unsafe` block
//! of the crate's audio paths is here.

use std::ffi::c_void;

use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_EnumeratorName, PKEY_Device_FriendlyName,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AudioSessionStateExpired, DEVICE_STATE_ACTIVE,
    EDataFlow, ERole, IAudioCaptureClient, IAudioClient, IAudioClient3, IAudioClock,
    IAudioRenderClient, IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2,
    IAudioSessionNotification, IAudioSessionNotification_Impl, IMMDevice, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, ISimpleAudioVolume, MMDeviceEnumerator,
    PKEY_AudioEndpoint_FormFactor, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
    eCapture, eMultimedia, eRender,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantToStringAlloc, PropVariantToUInt32,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, SetEvent,
    WaitForMultipleObjects,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCWSTR, Result, implement, w};

pub use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED;

/// The direction of an endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    Render,
    Capture,
}

impl Flow {
    fn edf(self) -> EDataFlow {
        match self {
            Flow::Render => eRender,
            Flow::Capture => eCapture,
        }
    }
}

/// COM on the current thread (multithreaded apartment) for its lifetime.
pub struct ComThread(bool);

impl ComThread {
    pub fn init() -> ComThread {
        // SAFETY: plain COM initialization of the calling thread; balanced
        // in Drop when it succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComThread(hr.is_ok())
    }
}

impl Drop for ComThread {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx of this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// The calling thread in MMCSS's "Pro Audio" class while alive.
pub struct Mmcss(HANDLE);

impl Mmcss {
    pub fn pro_audio() -> Mmcss {
        let mut index = 0u32;
        // SAFETY: a constant task name and a valid out pointer.
        let h = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) };
        Mmcss(h.unwrap_or_default())
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the handle AvSetMmThreadCharacteristicsW returned for
            // this thread.
            let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
        }
    }
}

/// An auto-reset Windows event.
pub struct Event(HANDLE);

// SAFETY: an event handle may be signaled and waited on from any thread.
unsafe impl Send for Event {}
// SAFETY: as above; SetEvent and waits are thread-safe.
unsafe impl Sync for Event {}

impl Event {
    pub fn new() -> Result<Event> {
        // SAFETY: an unnamed auto-reset event with default security.
        let h = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }?;
        Ok(Event(h))
    }

    pub fn set(&self) {
        // SAFETY: the handle is a live event owned by self.
        let _ = unsafe { SetEvent(self.0) };
    }

    pub fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: closes the handle CreateEventW returned, once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Waits up to `ms` milliseconds for one of `handles`; returns its index,
/// or `None` on time-out.
pub fn wait_any(handles: &[HANDLE], ms: u32) -> Option<usize> {
    // SAFETY: the handles are live events owned by the caller.
    let r = unsafe { WaitForMultipleObjects(handles, false, ms) };
    if r == WAIT_TIMEOUT {
        return None;
    }
    let i = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    (i < handles.len()).then_some(i)
}

/// The performance counter in 100 ns units (IAudioClock's QPC unit).
pub fn qpc_100ns() -> u64 {
    let mut c = 0i64;
    let mut f = 0i64;
    // SAFETY: valid out pointers.
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
    }
    if f <= 0 {
        return 0;
    }
    ((c as i128) * 10_000_000 / (f as i128)) as u64
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: creates the system's device enumerator on a COM thread.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub fn default_device(e: &IMMDeviceEnumerator, flow: Flow) -> Result<IMMDevice> {
    // SAFETY: a COM call on a live interface.
    unsafe { e.GetDefaultAudioEndpoint(flow.edf(), eMultimedia) }
}

/// The active endpoints of `flow`.
pub fn active_devices(e: &IMMDeviceEnumerator, flow: Flow) -> Result<Vec<IMMDevice>> {
    // SAFETY: COM calls on live interfaces; indexes below the count.
    unsafe {
        let c = e.EnumAudioEndpoints(flow.edf(), DEVICE_STATE_ACTIVE)?;
        let n = c.GetCount()?;
        (0..n).map(|i| c.Item(i)).collect()
    }
}

pub fn device_id(d: &IMMDevice) -> Result<String> {
    // SAFETY: GetId returns a CoTaskMemAlloc'ed string that is read, then
    // freed once.
    unsafe {
        let p = d.GetId()?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const c_void));
        Ok(s)
    }
}

/// What Windows says about an endpoint.
#[derive(Clone, Debug, Default)]
pub struct Props {
    pub name: String,
    /// The device's enumerator (`USB`, `BTHENUM`, `HDAUDIO`, ...).
    pub enumerator: String,
    /// `EndpointFormFactor`.
    pub form_factor: u32,
}

fn prop_string(
    store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore,
    key: &PROPERTYKEY,
) -> String {
    // SAFETY: GetValue returns an owned PROPVARIANT (dropped by its Drop);
    // the converted string is CoTaskMemAlloc'ed and freed once.
    unsafe {
        let Ok(v) = store.GetValue(key) else {
            return String::new();
        };
        match PropVariantToStringAlloc(&v) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const c_void));
                s
            }
            Err(_) => String::new(),
        }
    }
}

pub fn props(d: &IMMDevice) -> Props {
    // SAFETY: COM calls on live interfaces.
    let Ok(store) = (unsafe { d.OpenPropertyStore(STGM_READ) }) else {
        return Props::default();
    };
    // SAFETY: as above; the PROPVARIANT is owned and dropped.
    let form_factor = unsafe {
        store
            .GetValue(&PKEY_AudioEndpoint_FormFactor)
            .ok()
            .and_then(|v| PropVariantToUInt32(&v).ok())
            .unwrap_or(9)
    };
    Props {
        name: prop_string(&store, &PKEY_Device_FriendlyName),
        enumerator: prop_string(&store, &PKEY_Device_EnumeratorName),
        form_factor,
    }
}

/// The engine's mix format of an endpoint.
#[derive(Clone, Copy, Debug)]
pub struct MixFormat {
    pub rate: u32,
    pub channels: u16,
    pub mask: u32,
}

fn activate(d: &IMMDevice) -> Result<IAudioClient3> {
    // SAFETY: a COM activation on a live device.
    unsafe { d.Activate::<IAudioClient3>(CLSCTX_ALL, None) }
}

fn mix_of(c: &IAudioClient) -> Result<MixFormat> {
    // SAFETY: GetMixFormat returns a CoTaskMemAlloc'ed WAVEFORMATEX (or
    // WAVEFORMATEXTENSIBLE when its tag says so); it is read unaligned,
    // then freed once.
    unsafe {
        let p = c.GetMixFormat()?;
        let f = std::ptr::read_unaligned(p);
        let mut mask = 0;
        if u32::from(f.wFormatTag) == WAVE_FORMAT_EXTENSIBLE && f.cbSize >= 22 {
            let x = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
            mask = x.dwChannelMask;
        }
        CoTaskMemFree(Some(p as *const c_void));
        if mask == 0 {
            mask = match f.nChannels {
                1 => 0x4,
                2 => 0x3,
                n => (1u32 << n.min(18)) - 1,
            };
        }
        Ok(MixFormat {
            rate: f.nSamplesPerSec,
            channels: f.nChannels,
            mask,
        })
    }
}

pub fn mix_format(d: &IMMDevice) -> Result<MixFormat> {
    let c = activate(d)?;
    mix_of(&c.cast()?)
}

/// 32-bit float, `channels` with `mask`, at `rate`.
fn float_format(rate: u32, channels: u16, mask: u32) -> WAVEFORMATEXTENSIBLE {
    let block = 4 * channels;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(block),
            nBlockAlign: block,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: mask,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

// Keep the PCM constants referenced: they document the alternatives the
// engine accepts and keep the imports honest across windows versions.
const _: (GUID, u32) = (KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_IEEE_FLOAT);

/// How a stream is opened.
#[derive(Clone, Copy, Debug)]
pub struct Open {
    pub flow: Flow,
    /// Loopback capture of a render endpoint.
    pub loopback: bool,
    /// The stream's rate; `None` for the engine's.
    pub rate: Option<u32>,
    /// The engine's smallest period (IAudioClient3) when the rate is the
    /// engine's.
    pub low_latency: bool,
}

/// An initialized shared-mode stream.
pub struct Client {
    audio: IAudioClient,
    render: Option<IAudioRenderClient>,
    capture: Option<IAudioCaptureClient>,
    clock: IAudioClock,
    clock_freq: u64,
    pub event: Event,
    pub rate: u32,
    pub channels: u16,
    /// The engine's rate.
    pub mix_rate: u32,
    pub buffer_frames: u32,
    pub period_frames: u32,
    /// The stream latency Windows reports, in frames.
    pub latency_frames: u32,
    /// Opened with the engine's smallest period (IAudioClient3).
    pub low_latency: bool,
}

// SAFETY: the interfaces are free-threaded WASAPI objects created in the
// multithreaded apartment; a Client is used by one thread at a time (its
// stream thread) and only moved between threads of that apartment.
unsafe impl Send for Client {}

fn ns100_to_frames(t: i64, rate: u32) -> u32 {
    ((t.max(0) as u128 * u128::from(rate)) / 10_000_000) as u32
}

impl Client {
    pub fn open(d: &IMMDevice, o: Open) -> Result<Client> {
        let c3 = activate(d)?;
        let audio: IAudioClient = c3.cast()?;
        let mix = mix_of(&audio)?;
        let rate = o.rate.unwrap_or(mix.rate);
        let fmt = float_format(rate, mix.channels, mix.mask);
        let pf = &fmt as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX;
        let mut low = false;
        let mut period = 0u32;
        if rate == mix.rate && !o.loopback {
            let (mut def, mut fund, mut min, mut max) = (0u32, 0u32, 0u32, 0u32);
            // SAFETY: a valid format and out pointers; the format lives
            // across both calls.
            let r = unsafe {
                c3.GetSharedModeEnginePeriod(pf, &mut def, &mut fund, &mut min, &mut max)
                    .and_then(|_| {
                        let p = if o.low_latency { min } else { def };
                        c3.InitializeSharedAudioStream(
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            p,
                            pf,
                            None,
                        )
                        .map(|_| p)
                    })
            };
            if let Ok(p) = r {
                low = o.low_latency && min < def;
                period = p;
            }
        }
        let audio = if period == 0 {
            // A fresh client: a failed InitializeSharedAudioStream leaves
            // the first one unusable.
            let c: IAudioClient = activate(d)?.cast()?;
            let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if o.loopback {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            let (mut def, mut min) = (0i64, 0i64);
            // SAFETY: valid out pointers; then a valid format that lives
            // across the call.
            unsafe {
                c.GetDevicePeriod(Some(&mut def), Some(&mut min))?;
                c.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    if o.low_latency { 0 } else { 2 * def },
                    0,
                    pf,
                    None,
                )?;
            }
            period = ns100_to_frames(def, rate).max(1);
            c
        } else {
            audio
        };
        let event = Event::new()?;
        // SAFETY: COM calls on the initialized client; the event outlives
        // the client (both owned by the returned Client, the event dropped
        // after it is no longer signaled by a released client).
        unsafe {
            audio.SetEventHandle(event.handle())?;
            let buffer_frames = audio.GetBufferSize()?;
            let latency_frames = ns100_to_frames(audio.GetStreamLatency().unwrap_or(0), rate);
            let (render, capture) = match o.flow {
                Flow::Render if !o.loopback => {
                    (Some(audio.GetService::<IAudioRenderClient>()?), None)
                }
                _ => (None, Some(audio.GetService::<IAudioCaptureClient>()?)),
            };
            let clock: IAudioClock = audio.GetService()?;
            let clock_freq = clock.GetFrequency()?;
            if !o.loopback {
                apply_session_name(&audio);
            }
            Ok(Client {
                audio,
                render,
                capture,
                clock,
                clock_freq,
                event,
                rate,
                channels: mix.channels,
                mix_rate: mix.rate,
                buffer_frames,
                period_frames: period,
                latency_frames,
                low_latency: low,
            })
        }
    }

    pub fn start(&self) -> Result<()> {
        // SAFETY: a COM call on the initialized client.
        unsafe { self.audio.Start() }
    }

    pub fn stop(&self) -> Result<()> {
        // SAFETY: as above.
        unsafe { self.audio.Stop() }
    }

    pub fn reset(&self) -> Result<()> {
        // SAFETY: as above (the client is stopped).
        unsafe { self.audio.Reset() }
    }

    pub fn padding(&self) -> Result<u32> {
        // SAFETY: as above.
        unsafe { self.audio.GetCurrentPadding() }
    }

    /// Fills `frames` frames of the render buffer with `f` (float frames
    /// of `channels` channels).
    pub fn write(&self, frames: u32, f: impl FnOnce(&mut [f32])) -> Result<()> {
        let r = self.render.as_ref().expect("a render client");
        // SAFETY: GetBuffer returns a buffer of `frames` frames of the
        // stream's float format, writable until ReleaseBuffer; the slice
        // does not outlive it.
        unsafe {
            let p = r.GetBuffer(frames)?;
            let s = std::slice::from_raw_parts_mut(
                p as *mut f32,
                frames as usize * usize::from(self.channels),
            );
            f(s);
            r.ReleaseBuffer(frames, 0)
        }
    }

    /// Takes the next captured packet, if any, passing its float frames
    /// (`None` for a silent packet), its frame count and the performance
    /// counter time (100 ns) of its first frame to `f`.
    pub fn read(&self, f: impl FnOnce(Option<&[f32]>, usize, u64)) -> Result<bool> {
        let c = self.capture.as_ref().expect("a capture client");
        // SAFETY: GetNextPacketSize/GetBuffer/ReleaseBuffer on the
        // initialized capture client; the packet is readable until
        // ReleaseBuffer and the slice does not outlive it.
        unsafe {
            if c.GetNextPacketSize()? == 0 {
                return Ok(false);
            }
            let mut p = std::ptr::null_mut();
            let mut n = 0u32;
            let mut flags = 0u32;
            let mut qpc = 0u64;
            c.GetBuffer(&mut p, &mut n, &mut flags, None, Some(&mut qpc))?;
            let silent =
                flags & windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            if silent || p.is_null() {
                f(None, n as usize, qpc);
            } else {
                let s = std::slice::from_raw_parts(
                    p as *const f32,
                    n as usize * usize::from(self.channels),
                );
                f(Some(s), n as usize, qpc);
            }
            c.ReleaseBuffer(n)?;
            Ok(true)
        }
    }

    /// The stream position in frames and its time (performance counter,
    /// 100 ns units).
    pub fn position(&self) -> Result<(u64, u64)> {
        let mut pos = 0u64;
        let mut qpc = 0u64;
        // SAFETY: valid out pointers.
        unsafe { self.clock.GetPosition(&mut pos, Some(&mut qpc))? };
        let frames = if self.clock_freq == 0 {
            0
        } else {
            (u128::from(pos) * u128::from(self.rate) / u128::from(self.clock_freq)) as u64
        };
        Ok((frames, qpc))
    }
}

fn apply_session_name(audio: &IAudioClient) {
    let Some((name, icon)) = crate::session_name() else {
        return;
    };
    // SAFETY: COM calls on the session of an initialized client, with
    // NUL-terminated strings that outlive the calls.
    unsafe {
        if let Ok(s) = audio.GetService::<IAudioSessionControl>() {
            let _ = s.SetDisplayName(&HSTRING::from(name.as_str()), std::ptr::null());
            if let Some(i) = icon {
                let _ = s.SetIconPath(&HSTRING::from(i.as_str()), std::ptr::null());
            }
        }
    }
}

/// The session's volume and mute (this process's entry in the volume mixer)
/// through a client of the default render endpoint.
pub fn session_volume(d: &IMMDevice, set: Option<(f32, bool)>) -> Result<(f32, bool)> {
    let c: IAudioClient = activate(d)?.cast()?;
    let mix = mix_of(&c)?;
    let fmt = float_format(mix.rate, mix.channels, mix.mask);
    // SAFETY: a valid format for the shared-mode Initialize; then COM calls
    // on the session's volume interface.
    unsafe {
        c.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            0,
            200_000,
            0,
            &fmt as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX,
            None,
        )?;
        apply_session_name(&c);
        let v: ISimpleAudioVolume = c.GetService()?;
        if let Some((level, mute)) = set {
            v.SetMasterVolume(level.clamp(0.0, 1.0), std::ptr::null())?;
            v.SetMute(mute, std::ptr::null())?;
        }
        Ok((v.GetMasterVolume()?, v.GetMute()?.as_bool()))
    }
}

/// The endpoint's master volume and mute, optionally set first.
pub fn endpoint_volume(
    d: &IMMDevice,
    set_level: Option<f32>,
    set_mute: Option<bool>,
) -> Result<(f32, bool)> {
    // SAFETY: COM activation and calls on a live device.
    unsafe {
        let v: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None)?;
        if let Some(l) = set_level {
            v.SetMasterVolumeLevelScalar(l.clamp(0.0, 1.0), std::ptr::null())?;
        }
        if let Some(m) = set_mute {
            v.SetMute(m, std::ptr::null())?;
        }
        Ok((v.GetMasterVolumeLevelScalar()?, v.GetMute()?.as_bool()))
    }
}

/// Endpoint notifications, forwarded to [`crate::devices::changed`].
#[implement(IMMNotificationClient)]
struct Notifier;

impl IMMNotificationClient_Impl for Notifier_Impl {
    fn OnDeviceStateChanged(
        &self,
        _id: &PCWSTR,
        _state: windows::Win32::Media::Audio::DEVICE_STATE,
    ) -> Result<()> {
        crate::devices::changed();
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        crate::devices::changed();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        crate::devices::changed();
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, role: ERole, _id: &PCWSTR) -> Result<()> {
        if role == eMultimedia {
            crate::devices::changed();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

/// Registers the notification client on `e` (kept alive by the caller).
pub fn watch(e: &IMMDeviceEnumerator) -> Result<IMMNotificationClient> {
    let n: IMMNotificationClient = Notifier.into();
    // SAFETY: a COM call with a live notification object, which the caller
    // keeps registered for the process's lifetime.
    unsafe { e.RegisterEndpointNotificationCallback(&n)? };
    Ok(n)
}

/// Endpoint volume notifications, forwarded to
/// [`crate::devices::volume_changed`].
#[implement(IAudioEndpointVolumeCallback)]
struct VolumeNotifier;

impl IAudioEndpointVolumeCallback_Impl for VolumeNotifier_Impl {
    fn OnNotify(
        &self,
        _data: *mut windows::Win32::Media::Audio::AUDIO_VOLUME_NOTIFICATION_DATA,
    ) -> Result<()> {
        crate::devices::volume_changed();
        Ok(())
    }
}

/// The default output's volume interface with a change notification
/// registered on it; unregistered on drop.
pub struct VolumeWatch {
    pub key: String,
    volume: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
}

impl VolumeWatch {
    pub fn new(e: &IMMDeviceEnumerator) -> Result<VolumeWatch> {
        let d = default_device(e, Flow::Render)?;
        let key = device_id(&d)?;
        let callback: IAudioEndpointVolumeCallback = VolumeNotifier.into();
        // SAFETY: COM activation on a live device, then a registration with a
        // live callback object that the watch keeps until it unregisters.
        let volume: IAudioEndpointVolume = unsafe {
            let v: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None)?;
            v.RegisterControlChangeNotify(&callback)?;
            v
        };
        Ok(VolumeWatch {
            key,
            volume,
            callback,
        })
    }
}

impl Drop for VolumeWatch {
    fn drop(&mut self) {
        // SAFETY: unregisters the callback registered in `new`.
        let _ = unsafe { self.volume.UnregisterControlChangeNotify(&self.callback) };
    }
}

/// New sessions of an endpoint, forwarded to the capture guard.
#[implement(IAudioSessionNotification)]
struct SessionNotifier(std::sync::Arc<crate::capture_guard::Found>);

impl IAudioSessionNotification_Impl for SessionNotifier_Impl {
    fn OnSessionCreated(&self, session: windows_core::Ref<'_, IAudioSessionControl>) -> Result<()> {
        if let Some(pid) = session.as_ref().and_then(session_pid) {
            self.0.add(pid);
        }
        Ok(())
    }
}

/// The process of a session that is not over.
fn session_pid(s: &IAudioSessionControl) -> Option<u32> {
    // SAFETY: COM calls on a live session.
    unsafe {
        if s.GetState().ok()? == AudioSessionStateExpired {
            return None;
        }
        s.cast::<IAudioSessionControl2>().ok()?.GetProcessId().ok()
    }
    .filter(|&pid| pid != 0)
}

/// Watches the sessions of an endpoint; until dropped.
pub struct SessionWatch {
    manager: IAudioSessionManager2,
    callback: IAudioSessionNotification,
}

impl SessionWatch {
    /// Reports the processes of `d`'s sessions, those there are first.
    pub fn new(
        d: &IMMDevice,
        found: std::sync::Arc<crate::capture_guard::Found>,
    ) -> Result<SessionWatch> {
        let callback: IAudioSessionNotification = SessionNotifier(found.clone()).into();
        // SAFETY: COM activation on a live device, then a registration with
        // a live callback object that the watch keeps until it unregisters.
        // Windows notifies only after the sessions were enumerated.
        unsafe {
            let manager: IAudioSessionManager2 = d.Activate(CLSCTX_ALL, None)?;
            manager.RegisterSessionNotification(&callback)?;
            let watch = SessionWatch { manager, callback };
            let sessions = watch.manager.GetSessionEnumerator()?;
            for i in 0..sessions.GetCount()? {
                if let Some(pid) = sessions.GetSession(i).ok().as_ref().and_then(session_pid) {
                    found.add(pid);
                }
            }
            Ok(watch)
        }
    }
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        // SAFETY: unregisters the callback registered in `new`.
        let _ = unsafe { self.manager.UnregisterSessionNotification(&self.callback) };
    }
}

/// True when `e` is the error of an endpoint that went away.
pub fn is_invalidated(e: &windows::core::Error) -> bool {
    let c: HRESULT = e.code();
    c == AUDCLNT_E_DEVICE_INVALIDATED
        || c == windows::Win32::Media::Audio::AUDCLNT_E_SERVICE_NOT_RUNNING
        || c == windows::Win32::Media::Audio::AUDCLNT_E_RESOURCES_INVALIDATED
}
