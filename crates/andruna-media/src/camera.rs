//! The PC's cameras on Media Foundation (ADR 0151).
//!
//! sysd lists the video capture devices ([`devices`]), with the frame
//! sizes and rates each one reports, and captures from one for an app
//! ([`Capture`]): the source reader converts what the camera delivers
//! (NV12, YUY2, MJPEG, ...) to NV12, and every frame reaches the caller
//! tightly packed (`width` bytes per row, the chroma plane after the
//! luma), stamped with CLOCK_MONOTONIC (the interrupt time, the clock
//! andruna-lx gives guest code) when Media Foundation handed it over.
//!
//! [`jpeg`] encodes a frame with Windows Imaging Component's JPEG
//! encoder, for still pictures in the app process.
//!
//! Media Foundation runs on threads of its own (multithreaded apartment);
//! guest threads never call COM.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use windows::Win32::Media::DirectShow::{
    CameraControl_Flags_Auto, CameraControl_Flags_Manual, CameraControl_Focus, IAMCameraControl,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample,
    IMFSourceReader, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF_VERSION, MFCreateAttributes, MFCreateDeviceSource, MFCreateMediaType,
    MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFMediaType_Video, MFSTARTUP_LITE,
    MFShutdown, MFStartup, MFVideoFormat_NV12, MFVideoFormat_YUY2,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, HSTRING, Interface, PWSTR};

use crate::camera_focus::{Focuser, Lens, Requests};
use crate::errno;

/// Where a camera sits, from the device's physical location (ACPI `_PLD`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    /// On the display's side (a laptop's or all-in-one's user-facing camera).
    Front,
    /// On the back of the device.
    Back,
    /// A built-in camera on another panel (top, bottom, side).
    Other,
    /// No physical location: a camera plugged into the PC (USB).
    External,
    /// Not a device: the image the user chooses in place of a camera
    /// ([`crate::camera_image`], ADR 0175).
    Image,
}

impl Panel {
    pub fn code(self) -> u32 {
        match self {
            Panel::Front => 0,
            Panel::Back => 1,
            Panel::Other => 2,
            Panel::External => 3,
            Panel::Image => 4,
        }
    }

    pub fn from_code(c: u32) -> Panel {
        match c {
            0 => Panel::Front,
            1 => Panel::Back,
            2 => Panel::Other,
            4 => Panel::Image,
            _ => Panel::External,
        }
    }
}

/// A frame size with the highest whole frame rate the camera reports for it
/// and the lowest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
    pub min_fps: u32,
}

/// A video capture device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    /// The device interface path Media Foundation opens it by.
    pub link: String,
    pub panel: Panel,
    /// Largest first.
    pub modes: Vec<Mode>,
    /// Whether it focuses by itself (ADR 0253).
    pub autofocus: bool,
}

/// Runs `f` on a new multithreaded-apartment thread with Media Foundation
/// started.
fn on_mf_thread<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> Result<T, i32> + Send + 'static,
) -> Result<T, i32> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _com = crate::wasapi::ComThread::init();
            // SAFETY: MFStartup/MFShutdown are balanced on this thread.
            if unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.is_err() {
                return Err(errno::EIO);
            }
            let r = f();
            // SAFETY: balances the MFStartup above.
            let _ = unsafe { MFShutdown() };
            r
        })
        .map_err(|_| errno::ENOMEM)?
        .join()
        .unwrap_or(Err(errno::EIO))
}

/// How often a failed enumeration is tried in all, and the pause between
/// tries: Media Foundation can fail for a moment (its device service
/// starting, a device arriving), and an empty answer would hide the PC's
/// cameras from an app process for its lifetime.
const LIST_TRIES: u32 = 3;
const LIST_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(200);

/// Calls `f` until it succeeds, at most `tries` times, pausing `pause`
/// between calls; the last error otherwise.
pub fn with_retries<T>(
    tries: u32,
    pause: std::time::Duration,
    mut f: impl FnMut() -> Result<T, i32>,
) -> Result<T, i32> {
    let mut left = tries.max(1);
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if left <= 1 => return Err(e),
            Err(_) => {
                left -= 1;
                std::thread::sleep(pause);
            }
        }
    }
}

/// The video capture devices Media Foundation lists, with their modes.
/// A device that cannot be opened to read its modes (taken away, or
/// refused by Windows' camera privacy setting) is listed without modes.
/// An error when Media Foundation could not enumerate (tried again a few
/// times first), as opposed to an empty list for a PC without cameras.
pub fn try_devices() -> Result<Vec<Device>, i32> {
    with_retries(LIST_TRIES, LIST_RETRY_PAUSE, || {
        on_mf_thread("andruna-camera-list", || list(true))
    })
}

/// [`try_devices`], none when the enumeration failed.
pub fn devices() -> Vec<Device> {
    try_devices().unwrap_or_default()
}

/// The video capture devices without their modes and without whether they
/// focus (no device is opened); none when the enumeration failed (tried
/// again a few times first).
pub fn present() -> Vec<Device> {
    with_retries(LIST_TRIES, LIST_RETRY_PAUSE, || {
        on_mf_thread("andruna-camera-list", || list(false))
    })
    .unwrap_or_default()
}

/// Where the video capture devices sit ([`present`]).
pub fn panels() -> Vec<Panel> {
    present().iter().map(|d| d.panel).collect()
}

fn vidcap_attributes(link: Option<&str>) -> windows::core::Result<IMFAttributes> {
    let mut a: Option<IMFAttributes> = None;
    // SAFETY: plain Media Foundation calls with valid out pointers.
    unsafe {
        MFCreateAttributes(&mut a, 2)?;
        let a = a.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?;
        a.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        if let Some(l) = link {
            a.SetString(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                &HSTRING::from(l),
            )?;
        }
        Ok(a)
    }
}

fn string_of(a: &IMFActivate, key: &GUID) -> Option<String> {
    let mut p = PWSTR::null();
    let mut n = 0u32;
    // SAFETY: Media Foundation allocates the string; it is copied and freed
    // with CoTaskMemFree.
    unsafe {
        a.GetAllocatedString(key, &mut p, &mut n).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// The devices; `EIO` when Media Foundation cannot enumerate them.
fn list(with_modes: bool) -> Result<Vec<Device>, i32> {
    let attrs = vidcap_attributes(None).map_err(|e| {
        crate::log(true, format_args!("camera list: {e}"));
        errno::EIO
    })?;
    let mut arr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: MFEnumDeviceSources fills a CoTaskMem array of `count`
    // activation objects; each is taken out (so released once) and the
    // array freed.
    let activates: Vec<IMFActivate> = unsafe {
        if let Err(e) = MFEnumDeviceSources(&attrs, &mut arr, &mut count) {
            crate::log(true, format_args!("camera list: {e}"));
            return Err(errno::EIO);
        }
        if arr.is_null() {
            return Ok(vec![]);
        }
        let v = (0..count as usize)
            .filter_map(|i| (*arr.add(i)).take())
            .collect();
        CoTaskMemFree(Some(arr as *const _));
        v
    };
    let mut out = Vec::new();
    for a in activates {
        let Some(link) = string_of(&a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)
        else {
            continue;
        };
        let name = string_of(&a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or_default();
        // SAFETY: the activation object creates the source; it is shut down
        // after its types are read.
        let (modes, autofocus) = if !with_modes {
            (vec![], false)
        } else {
            // SAFETY: as above.
            unsafe { modes_of_activate(&a, &name) }
        };
        out.push(Device {
            panel: panel_of(&link),
            name,
            link,
            modes,
            autofocus,
        });
    }
    Ok(out)
}

/// # Safety
///
/// A Media Foundation thread.
unsafe fn modes_of_activate(a: &IMFActivate, name: &str) -> (Vec<Mode>, bool) {
    // SAFETY: the caller's Media Foundation thread.
    unsafe {
        match a.ActivateObject::<IMFMediaSource>() {
            Ok(src) => {
                let focuses = MfLens::of(&src).is_some();
                let m = MFCreateSourceReaderFromMediaSource(&src, None)
                    .map(|r| modes_of(&r))
                    .unwrap_or_default();
                let _ = a.ShutdownObject();
                (m, focuses)
            }
            Err(e) => {
                crate::log(true, format_args!("camera {name}: {e}"));
                (vec![], false)
            }
        }
    }
}

/// (width, height, frame rate numerator, denominator) of a media type.
fn type_mode(t: &IMFMediaType) -> Option<(u32, u32, u32, u32)> {
    // SAFETY: attribute reads with valid keys.
    unsafe {
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let rate = t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(30u64 << 32 | 1);
        Some((
            (size >> 32) as u32,
            size as u32,
            (rate >> 32) as u32,
            (rate as u32).max(1),
        ))
    }
}

fn modes_of(r: &IMFSourceReader) -> Vec<Mode> {
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let mut modes: Vec<Mode> = Vec::new();
    for i in 0.. {
        // SAFETY: enumeration of the reader's native types until it fails.
        let Ok(t) = (unsafe { r.GetNativeMediaType(stream, i) }) else {
            break;
        };
        let Some((w, h, num, den)) = type_mode(&t) else {
            continue;
        };
        if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
            continue;
        }
        let fps = (num / den).max(1);
        match modes.iter_mut().find(|m| m.width == w && m.height == h) {
            Some(m) => {
                m.max_fps = m.max_fps.max(fps);
                m.min_fps = m.min_fps.min(fps);
            }
            None => modes.push(Mode {
                width: w,
                height: h,
                max_fps: fps,
                min_fps: fps,
            }),
        }
    }
    sort_modes(&mut modes);
    modes
}

/// Largest area first, then the higher rate.
pub fn sort_modes(m: &mut [Mode]) {
    m.sort_by(|a, b| {
        (u64::from(b.width) * u64::from(b.height), b.max_fps)
            .cmp(&(u64::from(a.width) * u64::from(a.height), a.max_fps))
    });
}

/// The panel of the device behind interface `link`, from its `_PLD`
/// (bits 67 to 69: 4 front, 5 back; 6 unknown).
fn panel_of(link: &str) -> Panel {
    match physical_location(link) {
        Some(pld) => panel_from_pld(&pld),
        None => Panel::External,
    }
}

/// The panel a `_PLD` buffer names.
pub fn panel_from_pld(pld: &[u8]) -> Panel {
    if pld.len() < 9 {
        return Panel::External;
    }
    match (pld[8] >> 3) & 7 {
        4 => Panel::Front,
        5 => Panel::Back,
        6 => Panel::External,
        _ => Panel::Other,
    }
}

fn physical_location(link: &str) -> Option<Vec<u8>> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_PropertyW, CM_LOCATE_DEVNODE_NORMAL,
        CM_Locate_DevNodeW, CR_SUCCESS,
    };
    use windows::Win32::Devices::Properties::{
        DEVPKEY_Device_InstanceId, DEVPKEY_Device_PhysicalDeviceLocation, DEVPROPTYPE,
    };
    let link = HSTRING::from(link);
    let mut ty = DEVPROPTYPE::default();
    let mut buf = vec![0u8; 512];
    let mut n = buf.len() as u32;
    // SAFETY: property reads into a buffer of the size given.
    unsafe {
        if CM_Get_Device_Interface_PropertyW(
            &link,
            &DEVPKEY_Device_InstanceId,
            &mut ty,
            Some(buf.as_mut_ptr()),
            &mut n,
            0,
        ) != CR_SUCCESS
        {
            return None;
        }
        let wide: Vec<u16> = buf[..n as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let id = HSTRING::from_wide(wide.split(|c| *c == 0).next().unwrap_or(&[]));
        let mut inst = 0u32;
        if CM_Locate_DevNodeW(&mut inst, &id, CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
            return None;
        }
        let mut n = buf.len() as u32;
        if CM_Get_DevNode_PropertyW(
            inst,
            &DEVPKEY_Device_PhysicalDeviceLocation,
            &mut ty,
            Some(buf.as_mut_ptr()),
            &mut n,
            0,
        ) != CR_SUCCESS
        {
            return None;
        }
        buf.truncate(n as usize);
        Some(buf)
    }
}

/// The focus motor of a camera that focuses by itself, through Windows'
/// camera control.
struct MfLens(IAMCameraControl);

impl MfLens {
    /// The motor of `src`; `None` when the camera has none, or one that
    /// only a person can set.
    fn of(src: &IMFMediaSource) -> Option<MfLens> {
        let c = src.cast::<IAMCameraControl>().ok()?;
        let (mut min, mut max, mut step, mut default, mut caps) = (0, 0, 0, 0, 0);
        // SAFETY: valid out pointers.
        unsafe {
            c.GetRange(
                CameraControl_Focus.0,
                &mut min,
                &mut max,
                &mut step,
                &mut default,
                &mut caps,
            )
        }
        .ok()?;
        (caps & CameraControl_Flags_Auto.0 != 0 && max > min).then_some(MfLens(c))
    }

    /// The position and the flags (auto or manual).
    fn get(&self) -> Option<(i32, i32)> {
        let (mut value, mut flags) = (0, 0);
        // SAFETY: valid out pointers.
        unsafe { self.0.Get(CameraControl_Focus.0, &mut value, &mut flags) }.ok()?;
        Some((value, flags))
    }

    fn set(&self, value: i32, flags: i32) -> bool {
        // SAFETY: no pointers.
        unsafe { self.0.Set(CameraControl_Focus.0, value, flags) }.is_ok()
    }
}

impl Lens for MfLens {
    fn run(&self) -> bool {
        let at = self.get().map_or(0, |(v, _)| v);
        self.set(at, CameraControl_Flags_Auto.0)
    }
    fn position(&self) -> Option<i32> {
        self.get().map(|(v, _)| v)
    }
    fn hold(&self, position: i32) -> bool {
        self.set(position, CameraControl_Flags_Manual.0)
    }
}

/// One captured frame: NV12, tightly packed.
pub struct Frame<'a> {
    pub width: u32,
    pub height: u32,
    pub data: &'a [u8],
    /// CLOCK_MONOTONIC, in nanoseconds.
    pub time_ns: i64,
    /// How the last focus request stands
    /// ([`crate::camera_focus::state_word`]); 0: none.
    pub focus: u16,
}

/// Bytes of a tightly packed NV12 frame.
pub fn nv12_bytes(width: u32, height: u32) -> usize {
    width as usize * height as usize * 3 / 2
}

/// Receives the frames of a [`Capture`] on its thread.
pub type Sink = Box<dyn FnMut(&Frame<'_>) + Send>;

/// A media source shared with the thread that stops a capture.
struct SharedSource {
    src: IMFMediaSource,
    /// The focus the camera had before the app's first request: a camera
    /// keeps what it was set to, and the next program expects it as it was.
    focus: Option<(i32, i32)>,
}

// SAFETY: Media Foundation's media sources are free-threaded; the source is
// only shut down through it, once, under the mutex that holds it.
unsafe impl Send for SharedSource {}

type SourceSlot = Arc<std::sync::Mutex<Option<SharedSource>>>;

/// Shuts the source in `slot` down, once.
fn shut_down(slot: &SourceSlot) {
    let taken = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(SharedSource { src, focus }) = taken {
        if let (Some((value, flags)), Some(lens)) = (focus, MfLens::of(&src)) {
            lens.set(value, flags);
        }
        // SAFETY: a source this capture opened; Shutdown is called once.
        let _ = unsafe { src.Shutdown() };
    }
}

/// A running capture of one device.
pub struct Capture {
    stop: Arc<AtomicBool>,
    source: SourceSlot,
    thread: Option<JoinHandle<()>>,
    pub mode: Mode,
}

impl Capture {
    /// Opens the device at `link` with the mode closest to `want` (the same
    /// size at the highest rate not above `want.max_fps`), and calls `sink`
    /// with each frame until stopped or dropped. `ended` is called once when
    /// the device stops delivering (it went away) rather than being
    /// stopped.
    ///
    /// Errors: `EACCES` when Windows refuses the camera (its privacy
    /// setting), `EBUSY` when another program holds it exclusively,
    /// `ENODEV` when the device is gone, `EINVAL` for a size it does not
    /// have.
    pub fn open(
        link: &str,
        want: Mode,
        mut sink: Sink,
        ended: Box<dyn FnOnce() + Send>,
        focus: Arc<Requests>,
    ) -> Result<Capture, i32> {
        let link = link.to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let source: SourceSlot = Arc::default();
        let source2 = source.clone();
        let (tx, rx) = mpsc::channel::<Result<Mode, i32>>();
        let thread = std::thread::Builder::new()
            .name("andruna-camera".into())
            .spawn(move || {
                let _com = crate::wasapi::ComThread::init();
                // SAFETY: MFStartup/MFShutdown are balanced on this thread.
                if unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.is_err() {
                    let _ = tx.send(Err(errno::EIO));
                    return;
                }
                match open_reader(&link, want) {
                    Err(e) => {
                        let _ = tx.send(Err(e));
                    }
                    Ok((src, reader, mode)) => {
                        let lens = MfLens::of(&src);
                        *source2.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(SharedSource { src, focus: None });
                        let _ = tx.send(Ok(mode));
                        let gone = {
                            let mut focuser = Focuser::default();
                            let mut step = || {
                                let asked = focus.take();
                                if asked.is_some()
                                    && let Some(l) = &lens
                                    && let Some(s) =
                                        source2.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                                    && s.focus.is_none()
                                {
                                    s.focus = l.get();
                                }
                                let lens = lens.as_ref().map(|l| l as &dyn Lens);
                                focuser.step(lens, asked, std::time::Instant::now())
                            };
                            pump(&reader, mode, &stop2, &mut sink, &mut step)
                        };
                        drop(reader);
                        shut_down(&source2);
                        if gone {
                            ended();
                        }
                    }
                }
                // SAFETY: balances the MFStartup above.
                let _ = unsafe { MFShutdown() };
            })
            .map_err(|_| errno::ENOMEM)?;
        match rx.recv() {
            Ok(Ok(mode)) => Ok(Capture {
                stop,
                source,
                thread: Some(thread),
                mode,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(errno::EIO)
            }
        }
    }

    /// Stops the capture and closes the device.
    ///
    /// A camera may deliver a frame only every few seconds; shutting its
    /// source down ends the read that waits for one, so stopping does not
    /// wait for the next frame.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        shut_down(&self.source);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn hr_errno(e: &windows::core::Error) -> i32 {
    const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
    // MF_E_HW_MFT_FAILED_START_STREAMING and the sharing violation of a
    // camera another program holds.
    const MF_E_HW_MFT_FAILED_START_STREAMING: i32 = 0xC00D_3704_u32 as i32;
    const SHARING_VIOLATION: i32 = 0x8007_0020_u32 as i32;
    const MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED: i32 = 0xC00D_3E7D_u32 as i32;
    const NO_DEVICE: i32 = 0x8007_048F_u32 as i32;
    match e.code().0 {
        E_ACCESSDENIED => errno::EACCES,
        MF_E_HW_MFT_FAILED_START_STREAMING | SHARING_VIOLATION => errno::EBUSY,
        MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED | NO_DEVICE => errno::ENODEV,
        _ => errno::EIO,
    }
}

fn open_reader(link: &str, want: Mode) -> Result<(IMFMediaSource, IMFSourceReader, Mode), i32> {
    let fail = |e: windows::core::Error| {
        crate::log(true, format_args!("camera open: {e}"));
        hr_errno(&e)
    };
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    // SAFETY: Media Foundation calls on this MTA thread with valid
    // arguments.
    unsafe {
        let attrs = vidcap_attributes(Some(link)).map_err(fail)?;
        let src = MFCreateDeviceSource(&attrs).map_err(fail)?;
        let mut ra: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut ra, 1).map_err(fail)?;
        let ra = ra.ok_or(errno::ENOMEM)?;
        ra.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
            .map_err(fail)?;
        let reader = MFCreateSourceReaderFromMediaSource(&src, &ra).map_err(fail)?;
        // The native type of that size with the best rate up to the one
        // asked for (or the lowest rate when all are above it); at the
        // same rate, NV12 (no conversion), then YUY2, then the rest
        // (MJPEG needs a decoder).
        let mut best: Option<(IMFMediaType, (bool, i64, u32))> = None;
        for i in 0.. {
            let Ok(t) = reader.GetNativeMediaType(stream, i) else {
                break;
            };
            let Some((w, h, num, den)) = type_mode(&t) else {
                continue;
            };
            if w != want.width || h != want.height {
                continue;
            }
            let fps = (num / den).max(1);
            let fits = fps <= want.max_fps.max(1);
            let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
            let rank = if sub == MFVideoFormat_NV12 {
                3
            } else if sub == MFVideoFormat_YUY2 {
                2
            } else {
                1
            };
            // Fitting rates rank by rate; above it, the lowest first.
            let key = (
                fits,
                if fits {
                    i64::from(fps)
                } else {
                    -i64::from(fps)
                },
                rank,
            );
            if best.as_ref().is_none_or(|(_, k)| key > *k) {
                best = Some((t, key));
            }
        }
        let best = best.map(|(t, (_, f, _))| (t, f.unsigned_abs() as u32));
        let Some((native, fps)) = best else {
            let _ = src.Shutdown();
            return Err(errno::EINVAL);
        };
        reader
            .SetCurrentMediaType(stream, None, &native)
            .map_err(fail)?;
        let out = MFCreateMediaType().map_err(fail)?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(fail)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(fail)?;
        out.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(want.width) << 32) | u64::from(want.height),
        )
        .map_err(fail)?;
        reader
            .SetCurrentMediaType(stream, None, &out)
            .map_err(fail)?;
        Ok((
            src,
            reader,
            Mode {
                width: want.width,
                height: want.height,
                max_fps: fps,
                min_fps: fps,
            },
        ))
    }
}

/// Reads frames until stopped; true when the device stopped delivering.
/// `focus` is asked for each frame's focus state.
fn pump(
    r: &IMFSourceReader,
    mode: Mode,
    stop: &AtomicBool,
    sink: &mut Sink,
    focus: &mut dyn FnMut() -> u16,
) -> bool {
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let mut frame = vec![0u8; nv12_bytes(mode.width, mode.height)];
    let mut errors = 0;
    while !stop.load(Ordering::SeqCst) {
        let mut flags = 0u32;
        let mut sample: Option<IMFSample> = None;
        // SAFETY: a synchronous read with valid out pointers.
        let r = unsafe { r.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample)) };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        if let Err(e) = r {
            crate::log(true, format_args!("camera read: {e}"));
            errors += 1;
            if errors > 3 {
                return true;
            }
            continue;
        }
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0
        {
            return true;
        }
        let Some(s) = sample else {
            continue;
        };
        let time_ns = andruna_lx::time::monotonic_ns() as i64;
        if copy_nv12(&s, mode.width, mode.height, &mut frame).is_ok() {
            errors = 0;
            sink(&Frame {
                width: mode.width,
                height: mode.height,
                data: &frame,
                time_ns,
                focus: focus(),
            });
        }
    }
    false
}

/// Copies the sample's NV12 picture into `out`, dropping the row padding.
fn copy_nv12(s: &IMFSample, w: u32, h: u32, out: &mut [u8]) -> Result<(), ()> {
    let (w, h) = (w as usize, h as usize);
    // SAFETY: the buffer is read between its Lock and Unlock only, within
    // the length or pitch it reports.
    unsafe {
        let buf = s.ConvertToContiguousBuffer().map_err(|_| ())?;
        if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
            let mut p = std::ptr::null_mut();
            let mut pitch = 0i32;
            if b2.Lock2D(&mut p, &mut pitch).is_ok() {
                let ok = pitch > 0 && pitch as usize >= w;
                if ok {
                    let pitch = pitch as usize;
                    for row in 0..h + h / 2 {
                        let src = std::slice::from_raw_parts(p.add(row * pitch), w);
                        out[row * w..row * w + w].copy_from_slice(src);
                    }
                }
                let _ = b2.Unlock2D();
                return if ok { Ok(()) } else { Err(()) };
            }
        }
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len)).map_err(|_| ())?;
        let need = w * h * 3 / 2;
        let ok = len as usize >= need;
        if ok {
            out[..need].copy_from_slice(std::slice::from_raw_parts(p, need));
        }
        let _ = buf.Unlock();
        if ok { Ok(()) } else { Err(()) }
    }
}

/// BT.601 limited range YCbCr to RGB, as cameras deliver NV12.
#[inline]
pub fn yuv_to_rgb(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
    let c = (i32::from(y) - 16).max(0) * 298;
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    let r = (c + 409 * e + 128) >> 8;
    let g = (c - 100 * d - 208 * e + 128) >> 8;
    let b = (c + 516 * d + 128) >> 8;
    (
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
    )
}

/// NV12 to 24-bit BGR rows (`w * 3` bytes each).
pub fn nv12_to_bgr(nv12: &[u8], w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; w * h * 3];
    let uv = &nv12[w * h..];
    for y in 0..h {
        for x in 0..w {
            let yy = nv12[y * w + x];
            let i = (y / 2) * w + (x / 2) * 2;
            let (r, g, b) = yuv_to_rgb(yy, uv[i], uv[i + 1]);
            let o = (y * w + x) * 3;
            out[o] = b;
            out[o + 1] = g;
            out[o + 2] = r;
        }
    }
    out
}

/// Encodes an NV12 frame as a baseline JPEG (`quality` 1 to 100) with
/// Windows Imaging Component.
pub fn jpeg(nv12: &[u8], width: u32, height: u32, quality: u32) -> Result<Vec<u8>, i32> {
    if width == 0
        || height == 0
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || nv12.len() < nv12_bytes(width, height)
    {
        return Err(errno::EINVAL);
    }
    let bgr = nv12_to_bgr(nv12, width, height);
    let q = quality.clamp(1, 100) as f32 / 100.0;
    std::thread::Builder::new()
        .name("andruna-camera-jpeg".into())
        .spawn(move || {
            let _com = crate::wasapi::ComThread::init();
            encode_jpeg(&bgr, width, height, q).map_err(|e| {
                crate::log(true, format_args!("jpeg: {e}"));
                errno::EIO
            })
        })
        .map_err(|_| errno::ENOMEM)?
        .join()
        .unwrap_or(Err(errno::EIO))
}

fn encode_jpeg(bgr: &[u8], w: u32, h: u32, quality: f32) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
        IWICImagingFactory, WICBitmapEncoderNoCache,
    };
    use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, CoCreateInstance, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::SHCreateMemStream;
    // SAFETY: WIC calls on this MTA thread with valid arguments; the pixel
    // buffer outlives WritePixels.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = SHCreateMemStream(None).ok_or_else(windows::core::Error::empty)?;
        let enc = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut props: Option<IPropertyBag2> = None;
        enc.CreateNewFrame(&mut frame, &mut props)?;
        let frame = frame.ok_or_else(windows::core::Error::empty)?;
        if let Some(p) = &props {
            let mut name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
            let bag = PROPBAG2 {
                pstrName: PWSTR(name.as_mut_ptr()),
                ..Default::default()
            };
            let v = VARIANT::from(quality);
            let _ = p.Write(1, &bag, &v);
        }
        frame.Initialize(props.as_ref())?;
        frame.SetSize(w, h)?;
        let mut fmt = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut fmt)?;
        frame.WritePixels(h, w * 3, bgr)?;
        frame.Commit()?;
        enc.Commit()?;
        let mut st = STATSTG::default();
        stream.Stat(&mut st, STATFLAG_NONAME)?;
        let size = st.cbSize as usize;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut out = vec![0u8; size];
        let mut got = 0u32;
        stream
            .Read(out.as_mut_ptr() as *mut _, size as u32, Some(&mut got))
            .ok()?;
        out.truncate(got as usize);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_enumeration_is_tried_again() {
        let pause = std::time::Duration::ZERO;
        // Fails once, then lists: the list, after two calls.
        let mut calls = 0;
        let r = with_retries(3, pause, || {
            calls += 1;
            if calls == 1 { Err(errno::EIO) } else { Ok(7) }
        });
        assert_eq!((r, calls), (Ok(7), 2));
        // Fails every time: the error, after every try.
        let mut calls = 0;
        let r: Result<(), i32> = with_retries(3, pause, || {
            calls += 1;
            Err(errno::EIO)
        });
        assert_eq!((r, calls), (Err(errno::EIO), 3));
        // An empty list is an answer, not a failure.
        let mut calls = 0;
        let r = with_retries(3, pause, || {
            calls += 1;
            Ok(Vec::<Device>::new())
        });
        assert_eq!((r, calls), (Ok(vec![]), 1));
    }

    #[test]
    fn panels_from_the_physical_location() {
        let mut pld = vec![0u8; 20];
        pld[8] = 4 << 3;
        assert_eq!(panel_from_pld(&pld), Panel::Front);
        pld[8] = 5 << 3 | 1;
        assert_eq!(panel_from_pld(&pld), Panel::Back);
        pld[8] = 0;
        assert_eq!(panel_from_pld(&pld), Panel::Other);
        pld[8] = 6 << 3;
        assert_eq!(panel_from_pld(&pld), Panel::External);
        assert_eq!(panel_from_pld(&[0; 4]), Panel::External);
        for p in [
            Panel::Front,
            Panel::Back,
            Panel::Other,
            Panel::External,
            Panel::Image,
        ] {
            assert_eq!(Panel::from_code(p.code()), p);
        }
    }

    #[test]
    fn modes_sort_largest_first() {
        let m = |w, h, f| Mode {
            width: w,
            height: h,
            max_fps: f,
            min_fps: f,
        };
        let mut v = vec![m(640, 480, 30), m(1280, 720, 30), m(640, 480, 60)];
        sort_modes(&mut v);
        assert_eq!(v, vec![m(1280, 720, 30), m(640, 480, 60), m(640, 480, 30)]);
    }

    #[test]
    fn yuv_colors() {
        assert_eq!(yuv_to_rgb(16, 128, 128), (0, 0, 0));
        assert_eq!(yuv_to_rgb(235, 128, 128), (255, 255, 255));
        let (r, g, b) = yuv_to_rgb(81, 90, 240);
        assert!(r > 240 && g < 10 && b < 10, "{r} {g} {b}");
    }

    #[test]
    fn encodes_a_jpeg() {
        let (w, h) = (64u32, 48u32);
        let mut f = vec![128u8; nv12_bytes(w, h)];
        for (i, p) in f[..(w * h) as usize].iter_mut().enumerate() {
            *p = (i % 200) as u8 + 16;
        }
        let j = jpeg(&f, w, h, 90).expect("WIC encodes JPEG");
        assert_eq!(&j[..2], &[0xff, 0xd8]);
        assert_eq!(&j[j.len() - 2..], &[0xff, 0xd9]);
        assert_eq!(jpeg(&f, 63, 48, 90).err(), Some(errno::EINVAL));
    }

    /// With `ANDRUNA_TEST_PC_CAMERA=1` (it turns the camera on): lists the
    /// PC's cameras and, when there is one, captures a few frames with
    /// increasing timestamps.
    #[test]
    fn lists_and_captures_when_the_pc_has_a_camera() {
        if std::env::var_os("ANDRUNA_TEST_PC_CAMERA").is_none_or(|v| v != "1") {
            eprintln!("skipped: ANDRUNA_TEST_PC_CAMERA=1 is not set");
            return;
        }
        let list = devices();
        eprintln!("cameras: {list:#?}");
        let Some(d) = list.iter().find(|d| !d.modes.is_empty()) else {
            eprintln!("no camera with modes: capture not tested");
            return;
        };
        let mode = *d
            .modes
            .iter()
            .find(|m| m.width <= 1280)
            .unwrap_or(&d.modes[0]);
        let (tx, rx) = mpsc::channel();
        let t0 = std::time::Instant::now();
        let cap = Capture::open(
            &d.link,
            mode,
            Box::new(move |f: &Frame<'_>| {
                let _ = tx.send((f.time_ns, f.data.len(), f.width));
            }),
            Box::new(|| {}),
            Arc::default(),
        );
        let cap = match cap {
            Ok(c) => c,
            // Windows' privacy setting or another program.
            Err(e) => {
                eprintln!("camera did not open ({e}): capture not tested");
                return;
            }
        };
        eprintln!("opened {:?} in {:?}", cap.mode, t0.elapsed());
        let mut last = i64::MIN;
        for _ in 0..10 {
            let (t, n, w) = rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("a frame");
            assert!(t > last);
            assert_eq!(n, nv12_bytes(cap.mode.width, cap.mode.height));
            assert_eq!(w, mode.width);
            last = t;
        }
        // Closing and opening the device again at another size, as an app
        // does when it changes the preview size.
        let t0 = std::time::Instant::now();
        drop(cap);
        eprintln!("closed in {:?}", t0.elapsed());
        let Some(other) = d.modes.iter().find(|m| m.width != mode.width).copied() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let t0 = std::time::Instant::now();
        let cap = Capture::open(
            &d.link,
            other,
            Box::new(move |f: &Frame<'_>| {
                let _ = tx.send(f.width);
            }),
            Box::new(|| {}),
            Arc::default(),
        )
        .expect("the camera opens again");
        eprintln!("opened again {:?} in {:?}", cap.mode, t0.elapsed());
        for _ in 0..3 {
            let w = rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("a frame after opening again");
            assert_eq!(w, other.width);
        }
        eprintln!("3 frames after opening again in {:?}", t0.elapsed());
    }
}
