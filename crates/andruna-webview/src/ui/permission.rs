//! A page's requests for the camera and the microphone, asked of the app
//! (`WebChromeClient.onPermissionRequest`, ADR 0117). WebView2 raises one
//! event for each device; Android asks once for both, so the events of one
//! `getUserMedia` call are gathered. Two calls at once, one for each
//! device, look the same, so each device gets its own answer: a call for
//! both fails when either is refused. Everything else a page asks for is
//! denied, and nothing is remembered: every request reaches the app.
//!
//! What was granted ends when the app is no longer in use
//! ([`crate::host::set_in_use`], ADR 0248). WebView2 captures by itself and
//! has no call of its own that stops it, but its browser process ends every
//! capture whose permission is taken back, whatever the page does: the
//! tracks end (`ended`), as Android's do when their camera is taken away.
//! DevTools' `Browser.setPermission` takes it back (the profile's
//! `SetPermissionState` does not reach a capture that runs); it is lifted
//! at once, so that every later request reaches the app again.

use std::time::{Duration, Instant};

use super::*;
use crate::host::InUse;

/// How long the second device's event is waited for.
const GATHER_MS: u32 = 50;
/// The timer that ends the gathering.
pub(super) const TIMER: usize = 2;
/// How long a grant waits for the word that the app is in use, which may
/// follow the page's request (as sysd's `apps::in_use::SETTLE`).
const SETTLE: Duration = Duration::from_secs(2);
/// The timer that looks at the waiting grants, and how often it does.
pub(super) const SETTLE_TIMER: usize = 3;
const SETTLE_MS: u32 = 100;
/// The timer that ends the captures once more: one that was just being
/// opened when they ended.
pub(super) const AGAIN_TIMER: usize = 4;
const AGAIN_MS: u32 = 3000;

/// What pages were granted since it was last ended: camera, microphone.
#[derive(Default)]
pub(super) struct Captures {
    camera: bool,
    microphone: bool,
}

struct Device {
    camera: bool,
    args: ICoreWebView2PermissionRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

/// A request of a page, by token.
pub(super) struct Asked {
    id: u32,
    origin: String,
    devices: Vec<Device>,
    /// The app has it; no more devices are added.
    sent: bool,
    /// What the app granted (camera, microphone), and until when that waits
    /// for the app to be in use.
    granted: Option<(bool, bool, Instant)>,
}

/// `PermissionRequested`.
pub(super) fn requested(id: u32, a: ICoreWebView2PermissionRequestedEventArgs) {
    let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
    // SAFETY: getters and setters of the event's arguments. Denied unless
    // the app grants it, and never kept in the profile (an older runtime
    // without the setter keeps no answer to a deferred request it was not
    // told to).
    unsafe {
        let _ = a.PermissionKind(&mut kind);
        let _ = a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
        if let Ok(a3) = a.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
            let _ = a3.SetSavesInProfile(false);
        }
    }
    let camera = kind == COREWEBVIEW2_PERMISSION_KIND_CAMERA;
    if !camera && kind != COREWEBVIEW2_PERMISSION_KIND_MICROPHONE {
        return;
    }
    let Some(origin) = url::origin(&url::to_app(&get_str!(a, Uri))) else {
        return;
    };
    // SAFETY: the deferral of the event's arguments.
    let Ok(deferral) = (unsafe { a.GetDeferral() }) else {
        return;
    };
    let device = Device {
        camera,
        args: a,
        deferral,
    };
    with_ui(|ui| {
        let open = ui.asked.values_mut().find(|q| {
            q.id == id
                && !q.sent
                && q.origin == origin
                && q.devices.iter().all(|d| d.camera != camera)
        });
        if let Some(q) = open {
            q.devices.push(device);
            return;
        }
        let t = ui.next_token;
        ui.next_token += 1;
        ui.asked.insert(
            t,
            Asked {
                id,
                origin,
                devices: vec![device],
                sent: false,
                granted: None,
            },
        );
        if let Some(v) = ui.views.get(&id) {
            // SAFETY: a timer of this view's own window.
            unsafe { SetTimer(Some(v.hwnd), TIMER, GATHER_MS, None) };
        }
    });
}

/// The gathering ended: the app is asked.
pub(super) fn ask(id: u32) {
    let mut ready: Vec<(u64, Value)> = with_ui(|ui| {
        ui.asked
            .iter_mut()
            .filter(|(_, q)| q.id == id && !q.sent)
            .map(|(t, q)| {
                q.sent = true;
                let has = |camera| q.devices.iter().any(|d| d.camera == camera);
                (
                    *t,
                    json!({"id": id, "token": t, "origin": q.origin,
                           "video": has(true), "audio": has(false)}),
                )
            })
            .collect()
    })
    .unwrap_or_default();
    ready.sort_by_key(|r| r.0);
    for (_, e) in ready {
        emit("permission", e);
    }
}

/// The app's answer.
pub(super) fn answer(token: u64, video: bool, audio: bool) {
    with_ui(|ui| {
        if let Some(q) = ui.asked.get_mut(&token) {
            q.granted = Some((video, audio, Instant::now() + SETTLE));
        }
    });
    settle();
}

/// Whether nothing the app granted has to wait for the app to be in use.
fn allowed(now: InUse, q: &Asked, video: bool, audio: bool) -> bool {
    q.devices.iter().all(|d| {
        if d.camera {
            !video || now.camera
        } else {
            !audio || now.microphone
        }
    })
}

/// Gives pages the app's answers: a grant while the app is in use, or
/// refused when it is not after [`SETTLE`].
pub(super) fn settle() {
    let now = crate::host::in_use();
    let ready: Vec<(Asked, InUse)> = with_ui(|ui| {
        let ready = ui
            .asked
            .extract_if(|_, q| {
                q.granted.is_some_and(|(video, audio, until)| {
                    Instant::now() >= until || allowed(now, q, video, audio)
                })
            })
            .map(|(_, q)| {
                let (video, audio, _) = q.granted.unwrap_or((false, false, Instant::now()));
                let give = InUse {
                    camera: video && now.camera,
                    microphone: audio && now.microphone,
                };
                let has = |camera| q.devices.iter().any(|d| d.camera == camera);
                ui.captures.camera |= give.camera && has(true);
                ui.captures.microphone |= give.microphone && has(false);
                (q, give)
            })
            .collect();
        if ui.asked.values().any(|q| q.granted.is_some()) {
            set_timer(ui, SETTLE_TIMER, SETTLE_MS);
        }
        ready
    })
    .unwrap_or_default();
    for (q, give) in ready {
        complete(q, give.camera, give.microphone);
    }
}

fn set_timer(ui: &Ui, timer: usize, ms: u32) {
    let wake = HWND(ui.shared.wake.load(Ordering::Acquire) as *mut _);
    // SAFETY: a timer of this thread's own message window.
    unsafe { SetTimer(Some(wake), timer, ms, None) };
}

/// sysd said what the app may use now: captures with anything else end.
pub(super) fn in_use_changed() {
    settle();
    let now = crate::host::in_use();
    if end(now) {
        with_ui(|ui| set_timer(ui, AGAIN_TIMER, AGAIN_MS));
    }
}

/// Ends the captures again, and forgets them: nothing was granted since.
pub(super) fn end_again() {
    let now = crate::host::in_use();
    end(now);
    with_ui(|ui| {
        ui.captures.camera &= now.camera;
        ui.captures.microphone &= now.microphone;
    });
}

/// Ends the captures `now` does not allow; whether there may have been any.
/// With a camera's the sound of the same `getUserMedia` call ends, as the
/// browser has them as one, and with it that page's other sound from the
/// same microphone.
fn end(now: InUse) -> bool {
    let Some((camera, microphone, wv)) = with_ui(|ui| {
        (
            ui.captures.camera && !now.camera,
            ui.captures.microphone && !now.microphone,
            // They all have one browser, and it all the captures.
            ui.views.values().find_map(|v| v.webview.clone()),
        )
    }) else {
        return false;
    };
    let ending: Vec<_> = [(camera, "camera"), (microphone, "microphone")]
        .into_iter()
        .filter_map(|(ends, name)| ends.then_some(name))
        .collect();
    // Without a view there is no page.
    if let Some(wv) = &wv
        && !ending.is_empty()
    {
        for name in &ending {
            // Without an origin: for all of them.
            browser(wv, "Browser.setPermission", denied(name));
        }
        browser(wv, "Browser.resetPermissions", json!({}));
        log(format_args!("not in use: ended {}", ending.join(", ")));
    }
    !ending.is_empty()
}

fn denied(name: &str) -> Value {
    json!({"permission": {"name": name}, "setting": "denied"})
}

/// A DevTools call; the browser takes them in order.
fn browser(wv: &ICoreWebView2, method: &'static str, params: Value) {
    // SAFETY: a DevTools call on this thread; the handler is a COM object
    // WebView2 keeps until it completes.
    let r = unsafe {
        wv.CallDevToolsProtocolMethod(
            &hs(method),
            &hs(&params.to_string()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, _| {
                if let Err(e) = hr {
                    log(format_args!("{method}: {e}"));
                }
                Ok(())
            })),
        )
    };
    if let Err(e) = r {
        log(format_args!("{method}: {e}"));
    }
}

fn complete(q: Asked, video: bool, audio: bool) {
    for d in q.devices {
        // SAFETY: a setter and the deferral of the event's arguments.
        unsafe {
            if if d.camera { video } else { audio } {
                let _ = d.args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW);
            }
            let _ = d.deferral.Complete();
        }
    }
}

/// The view's document is gone, or the view closes: its requests are
/// denied, and the app is told of those it has.
pub(super) fn cancel(id: u32) {
    let gone: Vec<(u64, Asked)> =
        with_ui(|ui| ui.asked.extract_if(|_, q| q.id == id).collect()).unwrap_or_default();
    for (t, q) in gone {
        if q.sent && q.granted.is_none() {
            emit("permissionCanceled", json!({"id": id, "request": t}));
        }
        complete(q, false, false);
    }
}
