//! What a page's server asks of the browser, asked of the app as Android's
//! WebView asks it (ADR 0214): HTTP authentication
//! (`onReceivedHttpAuthRequest`), certificate errors
//! (`onReceivedSslError`) and client certificates
//! (`onReceivedClientCertRequest`). Each event holds WebView2's deferral
//! until the Java side answers, so WebView2 never shows a dialog or an
//! error page of its own for them and nothing is answered behind the
//! app's back.

use super::*;

/// An event the Java side has not answered yet, by token.
pub(super) enum Pending {
    /// Every delivery of one challenge (WebView2 may raise the same
    /// challenge more than once): answered together.
    Auth {
        id: u32,
        /// The request's URI and challenge.
        key: String,
        /// Host and realm, as `auth_tried` keeps them.
        scope: String,
        /// It is for the page being loaded, not for something a page loads.
        page: bool,
        waiting: Vec<(
            ICoreWebView2BasicAuthenticationRequestedEventArgs,
            ICoreWebView2Deferral,
        )>,
    },
    Ssl {
        id: u32,
        /// The request's browser URI.
        uri: String,
        args: ICoreWebView2ServerCertificateErrorDetectedEventArgs,
        deferral: ICoreWebView2Deferral,
    },
    Cert {
        id: u32,
        host: String,
        args: ICoreWebView2ClientCertificateRequestedEventArgs,
        deferral: ICoreWebView2Deferral,
    },
}

impl Pending {
    fn view(&self) -> u32 {
        match self {
            Pending::Auth { id, .. } | Pending::Ssl { id, .. } | Pending::Cert { id, .. } => *id,
        }
    }
}

/// What happened to the main frame's navigation in progress that its
/// completion reports as Android's WebView does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum NavNote {
    #[default]
    None,
    /// It became a download, given to the app's `DownloadListener`: no
    /// `onReceivedError` (WebView2 ends it as aborted).
    Download,
    /// The app canceled its certificate error: the load stops without
    /// `onReceivedError`, as Chromium on Android cancels it.
    SslCanceled,
    /// The app chose a client certificate of its own, which WebView2
    /// cannot present: the request was aborted and fails with
    /// `ERROR_FAILED_SSL_HANDSHAKE`.
    CertAborted,
}

/// Registers the handlers on a new view. A runtime without one of the
/// events (older than WebView2 1.0.1245) is logged: it would show its own
/// dialog there.
pub(super) fn add_handlers(id: u32, wv: &ICoreWebView2) -> windows::core::Result<()> {
    let mut token = Default::default();
    // SAFETY: (the whole function) event registrations on this thread; the
    // handlers are COM objects WebView2 keeps until the view closes.
    unsafe {
        match wv.cast::<ICoreWebView2_10>() {
            Ok(wv10) => wv10.add_BasicAuthenticationRequested(
                &BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        auth_requested(id, a);
                    }
                    Ok(())
                })),
                &mut token,
            )?,
            Err(_) => log(format_args!("runtime without BasicAuthenticationRequested")),
        }
        match wv.cast::<ICoreWebView2_14>() {
            Ok(wv14) => wv14.add_ServerCertificateErrorDetected(
                &ServerCertificateErrorDetectedEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        ssl_error(id, a);
                    }
                    Ok(())
                })),
                &mut token,
            )?,
            Err(_) => log(format_args!(
                "runtime without ServerCertificateErrorDetected"
            )),
        }
        match wv.cast::<ICoreWebView2_5>() {
            Ok(wv5) => wv5.add_ClientCertificateRequested(
                &ClientCertificateRequestedEventHandler::create(Box::new(move |_, a| {
                    if let Some(a) = a {
                        cert_requested(id, a);
                    }
                    Ok(())
                })),
                &mut token,
            )?,
            Err(_) => log(format_args!("runtime without ClientCertificateRequested")),
        }
    }
    Ok(())
}

fn new_token(ui: &mut Ui) -> u64 {
    let t = ui.next_token;
    ui.next_token += 1;
    t
}

fn auth_requested(id: u32, a: ICoreWebView2BasicAuthenticationRequestedEventArgs) {
    let uri = get_str!(a, Uri);
    let challenge = get_str!(a, Challenge);
    // SAFETY: the deferral of the event's arguments.
    let Ok(deferral) = (unsafe { a.GetDeferral() }) else {
        return;
    };
    let host = url::host(&uri).unwrap_or_default();
    let realm = proto::realm(&challenge);
    let key = format!("{uri}\n{challenge}");
    let scope = format!("{host}\n{realm}");
    let asked = with_ui(|ui| {
        // The same challenge again while the app decides: one answer.
        for p in ui.pending.values_mut() {
            if let Pending::Auth {
                id: i,
                key: k,
                waiting,
                ..
            } = p
                && *i == id
                && *k == key
            {
                waiting.push((a.clone(), deferral.clone()));
                return None;
            }
        }
        let first = ui
            .views
            .get(&id)
            .is_none_or(|v| !v.auth_tried.contains(&scope));
        let page = ui
            .views
            .get(&id)
            .and_then(|v| v.nav.as_deref())
            .is_some_and(|n| same_document(n, &uri));
        let t = new_token(ui);
        ui.pending.insert(
            t,
            Pending::Auth {
                page,
                id,
                key,
                scope,
                waiting: vec![(a.clone(), deferral.clone())],
            },
        );
        Some((t, first))
    });
    match asked {
        Some(Some((t, first))) => emit(
            "httpAuth",
            json!({"id": id, "token": t, "url": url::to_app(&uri), "host": host,
                   "realm": realm, "first": first}),
        ),
        Some(None) => {}
        // The state is gone: refused, never WebView2's dialog.
        None => {
            // SAFETY: setters and the deferral of the event's arguments.
            unsafe {
                let _ = a.SetCancel(true);
                let _ = deferral.Complete();
            }
        }
    }
}

/// Whether the view waits for credentials for its next page, or for
/// WebView2 to load that page again with them.
pub(super) fn page_waiting(ui: &Ui, id: u32) -> bool {
    auth_waiting(ui, id) || ui.views.get(&id).is_some_and(|v| v.auth_resume)
}

/// Whether the view waits for the app's answer to a credentials request
/// for the page being loaded.
/// WebView2 completes the navigation with an empty document (the 401)
/// while it waits; that completion is not the page's.
pub(super) fn auth_waiting(ui: &Ui, id: u32) -> bool {
    ui.pending
        .values()
        .any(|p| matches!(p, Pending::Auth { id: i, page: true, .. } if *i == id))
}

/// The Java side's answer to `httpAuth`.
pub(super) fn answer_auth(token: u64, user: Option<String>, password: Option<String>) {
    let Some(Some(Pending::Auth {
        id,
        scope,
        page,
        waiting,
        ..
    })) = with_ui(|ui| ui.pending.remove(&token))
    else {
        return;
    };
    let credentials = match (user, password) {
        (Some(u), Some(p)) if !(u.is_empty() && p.is_empty()) => Some((u, p)),
        (Some(_), Some(_)) => {
            // WebView2 shows its own dialog for a response without a user
            // name and a password; the app's empty credentials cannot be
            // sent (docs/plan/quality-debt.md).
            log(format_args!(
                "HTTP authentication: empty credentials are not sent; canceled"
            ));
            None
        }
        _ => None,
    };
    with_ui(|ui| {
        if let Some(v) = ui.views.get_mut(&id) {
            if credentials.is_some() {
                v.auth_tried.insert(scope);
            }
            // WebView2 loads the page again with the answer (the server's
            // 401 page, or the request with the credentials): the same
            // page to the app, not a new one.
            if page {
                v.auth_resume = true;
            }
        }
    });
    for (a, d) in waiting {
        // SAFETY: setters and the deferral of the event's arguments.
        unsafe {
            match (&credentials, a.Response()) {
                (Some((u, p)), Ok(r)) => {
                    let _ = r.SetUserName(&hs(u));
                    let _ = r.SetPassword(&hs(p));
                }
                _ => {
                    let _ = a.SetCancel(true);
                }
            }
            let _ = d.Complete();
        }
    }
}

fn ssl_error(id: u32, a: ICoreWebView2ServerCertificateErrorDetectedEventArgs) {
    let uri = get_str!(a, RequestUri);
    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
    // SAFETY: getters and the deferral of the event's arguments.
    let (pem, deferral) = unsafe {
        let _ = a.ErrorStatus(&mut status);
        let pem = a
            .ServerCertificate()
            .map(|c| get_str!(c, ToPemEncoding))
            .unwrap_or_default();
        (pem, a.GetDeferral())
    };
    let Ok(deferral) = deferral else {
        return;
    };
    let token = with_ui(|ui| {
        let t = new_token(ui);
        ui.pending.insert(
            t,
            Pending::Ssl {
                id,
                uri: uri.clone(),
                args: a.clone(),
                deferral: deferral.clone(),
            },
        );
        t
    });
    match token {
        Some(t) => emit(
            "sslError",
            json!({"id": id, "token": t, "url": url::to_app(&uri),
                   "error": proto::ssl_error(status.0), "certificate": pem}),
        ),
        None => {
            // SAFETY: a setter and the deferral of the event's arguments.
            unsafe {
                let _ = a.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL);
                let _ = deferral.Complete();
            }
        }
    }
}

/// The Java side's answer to `sslError`. WebView2 keeps a `proceed` for
/// the host and certificate until `clearSslPreferences`, as Android does.
pub(super) fn answer_ssl(token: u64, proceed: bool) {
    let Some(Some(Pending::Ssl {
        id,
        uri,
        args,
        deferral,
    })) = with_ui(|ui| ui.pending.remove(&token))
    else {
        return;
    };
    if !proceed {
        note_main(id, |nav| same_document(nav, &uri), NavNote::SslCanceled);
    }
    let action = if proceed {
        COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW
    } else {
        COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL
    };
    // SAFETY: a setter and the deferral of the event's arguments.
    unsafe {
        let _ = args.SetAction(action);
        let _ = deferral.Complete();
    }
}

/// `clearSslPreferences`.
pub(super) fn clear_ssl(wv: &ICoreWebView2) {
    if let Ok(wv14) = wv.cast::<ICoreWebView2_14>() {
        // SAFETY: a COM call on this thread; the handler is a COM object
        // WebView2 keeps until it completes.
        let _ = unsafe {
            wv14.ClearServerCertificateErrorActions(
                &ClearServerCertificateErrorActionsCompletedHandler::create(Box::new(|_| Ok(()))),
            )
        };
    }
}

fn cert_requested(id: u32, a: ICoreWebView2ClientCertificateRequestedEventArgs) {
    let host = get_str!(a, Host);
    let mut port = 0i32;
    let mut proxy = BOOL::default();
    let mut principals = Vec::new();
    // SAFETY: getters and the deferral of the event's arguments.
    let deferral = unsafe {
        let _ = a.Port(&mut port);
        let _ = a.IsProxy(&mut proxy);
        if let Ok(c) = a.AllowedCertificateAuthorities() {
            let mut n = 0u32;
            let _ = c.Count(&mut n);
            for i in 0..n {
                let mut p = PWSTR::null();
                if c.GetValueAtIndex(i, &mut p).is_ok() {
                    principals.push(take_pwstr(p));
                }
            }
        }
        a.GetDeferral()
    };
    let Ok(deferral) = deferral else {
        return;
    };
    let token = with_ui(|ui| {
        let t = new_token(ui);
        ui.pending.insert(
            t,
            Pending::Cert {
                id,
                host: host.clone(),
                args: a.clone(),
                deferral: deferral.clone(),
            },
        );
        t
    });
    match token {
        // The principals: base64 of each DER-encoded distinguished name.
        Some(t) => emit(
            "clientCert",
            json!({"id": id, "token": t, "host": host, "port": port,
                   "proxy": proxy.as_bool(), "principals": principals}),
        ),
        None => {
            // SAFETY: a setter and the deferral of the event's arguments.
            unsafe {
                let _ = a.SetCancel(true);
                let _ = deferral.Complete();
            }
        }
    }
}

/// The Java side's answer to `clientCert`: without a certificate
/// (`ignore`, `cancel`), or aborted (`proceed` with the app's own key,
/// which WebView2 cannot present). A certificate from Windows' store is
/// never chosen for the app.
pub(super) fn answer_cert(token: u64, abort: bool) {
    let Some(Some(Pending::Cert {
        id,
        host,
        args,
        deferral,
    })) = with_ui(|ui| ui.pending.remove(&token))
    else {
        return;
    };
    if abort {
        note_main(
            id,
            |nav| url::host(nav).is_some_and(|h| h.eq_ignore_ascii_case(&host)),
            NavNote::CertAborted,
        );
    }
    // SAFETY: setters and the deferral of the event's arguments.
    unsafe {
        if abort {
            let _ = args.SetCancel(true);
        } else {
            let _ = args.SetHandled(true);
        }
        let _ = deferral.Complete();
    }
}

/// Notes `note` on the view's navigation in progress when `matches` its
/// URL.
fn note_main(id: u32, matches: impl Fn(&str) -> bool, note: NavNote) {
    with_ui(|ui| {
        if let Some(v) = ui.views.get_mut(&id)
            && v.nav.as_deref().is_some_and(&matches)
        {
            v.note = note;
        }
    });
}

/// A view closes: what it still waits for is refused.
pub(super) fn drop_view(id: u32) {
    let gone: Vec<Pending> = with_ui(|ui| {
        let tokens: Vec<u64> = ui
            .pending
            .iter()
            .filter(|(_, p)| p.view() == id)
            .map(|(t, _)| *t)
            .collect();
        tokens
            .into_iter()
            .filter_map(|t| ui.pending.remove(&t))
            .collect()
    })
    .unwrap_or_default();
    for p in gone {
        // SAFETY: setters and deferrals of the events' arguments.
        unsafe {
            match p {
                Pending::Auth { waiting, .. } => {
                    for (a, d) in waiting {
                        let _ = a.SetCancel(true);
                        let _ = d.Complete();
                    }
                }
                Pending::Ssl { args, deferral, .. } => {
                    let _ = args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL);
                    let _ = deferral.Complete();
                }
                Pending::Cert { args, deferral, .. } => {
                    let _ = args.SetCancel(true);
                    let _ = deferral.Complete();
                }
            }
        }
    }
}
