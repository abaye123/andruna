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
//! at once, so that every later request reaches the app again. Nothing says
//! when a granted device opened, so this is repeated while the app is away.

use std::cell::Cell;
use std::rc::Rc;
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
/// The timer that ends the captures again while the app is not in use: a
/// device that was just being opened when they ended, however long it takes.
pub(super) const AGAIN_TIMER: usize = 4;
const AGAIN_MS: u32 = 3000;
/// After this many looks they are rarer.
const AGAIN_OFTEN: u32 = 10;
const AGAIN_LATER_MS: u32 = 30_000;

/// What the pages of this browser were granted: camera, microphone.
#[derive(Default)]
pub(super) struct Captures {
    camera: bool,
    microphone: bool,
    /// How often they were ended since the app was left.
    ended: u32,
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
    with_ui(|ui| ui.captures.ended = 0);
    end_again();
}

/// Ends the captures `now` does not allow, and again after a while for as
/// long as there may be any: nothing tells when a granted device opened.
pub(super) fn end_again() {
    if end(crate::host::in_use()) {
        with_ui(|ui| {
            set_timer(ui, AGAIN_TIMER, again_ms(ui.captures.ended));
            ui.captures.ended += 1;
        });
    }
}

/// The time to the next look after `ended` earlier ones.
fn again_ms(ended: u32) -> u32 {
    if ended < AGAIN_OFTEN {
        AGAIN_MS
    } else {
        AGAIN_LATER_MS
    }
}

/// Ends the captures `now` does not allow; whether there may be any.
/// With a camera's the sound of the same `getUserMedia` call ends, as the
/// browser has them as one, and with it that page's other sound from the
/// same microphone.
fn end(now: InUse) -> bool {
    let Some((ending, views, first)) = with_ui(|ui| {
        // They all have one browser, and it all the captures. A view of an
        // earlier browser is still there, but of no use.
        let views: Vec<_> = ui
            .views
            .values()
            .filter(|v| v.generation == ui.env_generation)
            .filter_map(|v| v.webview.clone())
            .collect();
        if views.is_empty() {
            // Without a view there is no page.
            ui.captures = Captures::default();
        }
        let mut ending = Vec::new();
        if ui.captures.camera {
            ending.push(CAMERA);
        }
        if ui.captures.microphone {
            ending.push(MICROPHONE);
        }
        (ending, views, ui.captures.ended == 0)
    }) else {
        return false;
    };
    let ending = not_allowed(ending, now);
    if ending.is_empty() {
        return false;
    }
    end_in(views, ending, first);
    true
}

const CAMERA: &str = "camera";
const MICROPHONE: &str = "microphone";

fn not_allowed(mut names: Vec<&'static str>, now: InUse) -> Vec<&'static str> {
    names.retain(|n| {
        !if *n == CAMERA {
            now.camera
        } else {
            now.microphone
        }
    });
    names
}

/// Has the browser end the captures with `ending`, through the first of
/// `views` that can.
fn end_in(mut views: Vec<ICoreWebView2>, ending: Vec<&'static str>, first: bool) {
    let Some(wv) = views.pop() else {
        log(format_args!("not in use: not ended: {}", ending.join(", ")));
        return;
    };
    let mut calls: Vec<_> = ending
        .iter()
        // Without an origin: for all of them.
        .map(|name| ("Browser.setPermission", denied(name)))
        .collect();
    calls.push(("Browser.resetPermissions", json!({})));
    let left = Cell::new(calls.len());
    let failed = Cell::new(false);
    let rest = Cell::new(Some((views, ending)));
    let done = Rc::new(move |ok: bool| {
        failed.set(failed.get() || !ok);
        left.set(left.get() - 1);
        if left.get() > 0 {
            return;
        }
        let Some((views, ending)) = rest.take() else {
            return;
        };
        if failed.get() {
            // The app may be in use again by now.
            let ending = not_allowed(ending, crate::host::in_use());
            if !ending.is_empty() {
                end_in(views, ending, first);
            }
        } else if first {
            log(format_args!("not in use: ended {}", ending.join(", ")));
        }
    });
    for (method, params) in calls {
        let done = done.clone();
        browser(&wv, method, params, move |ok| done(ok));
    }
}

fn denied(name: &str) -> Value {
    json!({"permission": {"name": name}, "setting": "denied"})
}

/// A DevTools call; the browser takes them in order. `done` hears whether
/// it was carried out.
fn browser(
    wv: &ICoreWebView2,
    method: &'static str,
    params: Value,
    done: impl Fn(bool) + Clone + 'static,
) {
    let completed = done.clone();
    // SAFETY: a DevTools call on this thread; the handler is a COM object
    // WebView2 keeps until it completes.
    let r = unsafe {
        wv.CallDevToolsProtocolMethod(
            &hs(method),
            &hs(&params.to_string()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, _| {
                if let Err(e) = &hr {
                    log(format_args!("{method}: {e}"));
                }
                completed(hr.is_ok());
                Ok(())
            })),
        )
    };
    if let Err(e) = r {
        log(format_args!("{method}: {e}"));
        done(false);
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
