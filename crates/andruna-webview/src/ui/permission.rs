//! A page's requests for the camera and the microphone, asked of the app
//! (`WebChromeClient.onPermissionRequest`, ADR 0117). WebView2 raises one
//! event for each device; Android asks once for both, so the events of one
//! `getUserMedia` call are gathered. Two calls at once, one for each
//! device, look the same, so each device gets its own answer: a call for
//! both fails when either is refused. Everything else a page asks for is
//! denied, and nothing is remembered: every request reaches the app.

use super::*;

/// How long the second device's event is waited for.
const GATHER_MS: u32 = 50;
/// The timer that ends the gathering.
pub(super) const TIMER: usize = 2;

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
    if let Some(q) = with_ui(|ui| ui.asked.remove(&token)).flatten() {
        complete(q, video, audio);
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
        if q.sent {
            emit("permissionCanceled", json!({"id": id, "request": t}));
        }
        complete(q, false, false);
    }
}
