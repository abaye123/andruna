//! The messages between the Java provider (`org.andruna.webkit`) and the
//! host: commands as JSON objects (`op` names the command) with an
//! optional binary payload, events as JSON objects (`ev` names the event).
//!
//! The Java side builds and reads them with `org.json`; this module is the
//! one place that defines their fields. Every view is named by an `id` the
//! Java side chooses; replies to an event carry the event's `token`.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::body::BodyRef;

/// A view's frame in its app window, in pixels (`View.getLocationInWindow`,
/// or its place in the task for a view in a dialog); the host places it in
/// the task window by the app's area ([`crate::host::ContentArea`]).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    #[serde(default)]
    pub visible: bool,
    /// The visible part of the view, relative to its frame (`[left, top,
    /// right, bottom]`); `None`: all of it.
    #[serde(default)]
    pub clip: Option<[i32; 4]>,
    /// The view is in its activity's main window (not a dialog or popup):
    /// it is clipped by the rectangles of the task's surfaces above that
    /// window's (`surface`, ADR 0116).
    #[serde(default = "yes")]
    pub main: bool,
    /// Parts of the view that views of its own window draw over (an
    /// image or a close button on top of it), relative to its frame
    /// (`[left, top, right, bottom]` each): the host window is cut there so
    /// they show, as the view's window is above all composed content.
    #[serde(default)]
    pub holes: Vec<[i32; 4]>,
    /// The number of the process's task window the view is in (ADR 0270);
    /// 0 when no window shows it.
    #[serde(default)]
    pub window: u32,
    /// The id of the surface of the window the view is in, as the compositor
    /// names it; 0 when it is not known: then all of them clip it.
    #[serde(default)]
    pub surface: u64,
}

fn yes() -> bool {
    true
}

fn ok() -> u16 {
    200
}

/// The standard reason phrase of an HTTP status.
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

/// The response headers WebView2 gets for an answer, as one string
/// (`Name: value` lines): the content type from the MIME type and the
/// encoding, then the app's headers. Lines that would break the header
/// block are left out.
pub fn response_headers(
    mime: &str,
    encoding: Option<&str>,
    headers: &[(String, String)],
    cors: bool,
) -> String {
    let clean = |s: &str| !s.contains(['\r', '\n']);
    let mut lines: Vec<String> = Vec::new();
    let typed = !mime.is_empty() && clean(mime);
    if typed {
        match encoding.filter(|e| !e.is_empty() && clean(e)) {
            Some(e) if !mime.to_ascii_lowercase().contains("charset=") => {
                lines.push(format!("Content-Type: {mime}; charset={e}"))
            }
            _ => lines.push(format!("Content-Type: {mime}")),
        }
    }
    for (k, v) in headers {
        if k.is_empty() || k.contains(':') || !clean(k) || !clean(v) {
            continue;
        }
        // The MIME type is the content type, as Android's WebView uses it.
        if typed && k.eq_ignore_ascii_case("content-type") {
            continue;
        }
        lines.push(format!("{k}: {v}"));
    }
    if cors {
        lines.push("Access-Control-Allow-Origin: *".into());
    }
    lines.join("\r\n")
}

/// What `WebSettings` maps to.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub javascript: bool,
    /// `None`: WebView2's own.
    pub user_agent: Option<String>,
    /// CSS pixels per device pixel: the Android density (`dp`), so pages
    /// lay out as on a device with the window's density.
    pub scale: f64,
    /// `setBuiltInZoomControls` and `setSupportZoom`.
    pub zoom: bool,
    /// `WebView.setWebContentsDebuggingEnabled`.
    pub debugging: bool,
    /// `setSupportMultipleWindows`: `window.open` goes to
    /// `WebChromeClient.onCreateWindow` instead of loading in this view.
    pub multiple_windows: bool,
    /// `WebView.setBackgroundColor` (ARGB): the page's base color where it
    /// draws nothing. `None`: white.
    pub background: Option<u32>,
    /// `setAllowUniversalAccessFromFileURLs`: `file://` pages read any
    /// origin without CORS.
    pub universal_access: bool,
    /// Pages see `prefers-color-scheme: dark` (ADR 0227): the app's theme
    /// is dark (target 33+), or its force dark settings ask for the web
    /// theme (below 33). Otherwise they see light.
    pub dark_scheme: bool,
    /// Algorithmic darkening (ADR 0227): a page that does not declare
    /// support for a dark color scheme is darkened.
    pub auto_dark: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            javascript: false,
            user_agent: None,
            scale: 1.0,
            zoom: false,
            debugging: false,
            multiple_windows: false,
            background: None,
            universal_access: false,
            dark_scheme: false,
            auto_dark: false,
        }
    }
}

/// A command from the Java side.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Command {
    /// The data directory suffix of this process, before its first view.
    Profile {
        suffix: String,
    },
    /// A new view. `language` is the app's locale (BCP 47), used for the
    /// environment when this is the first view.
    #[serde(rename_all = "camelCase")]
    Create {
        id: u32,
        bounds: Bounds,
        #[serde(default)]
        settings: Settings,
        #[serde(default)]
        language: Option<String>,
    },
    Bounds {
        id: u32,
        bounds: Bounds,
    },
    Settings {
        id: u32,
        settings: Settings,
    },
    /// `loadUrl`: `file://` URLs are served from the app (see
    /// [`crate::url`]).
    Load {
        id: u32,
        url: String,
        #[serde(default)]
        headers: Vec<(String, String)>,
    },
    /// `postUrl`: loads the URL with POST; the payload is the body.
    Post {
        id: u32,
        url: String,
    },
    /// `postWebMessage`: the payload is the text (as a JSON string, which
    /// can hold unpaired surrogates: escaped) for the main frame's
    /// document, if its origin is `origin` (`*` or empty: any). `ports`
    /// name the ports it gets; the names are unguessable.
    PostMessage {
        id: u32,
        origin: String,
        #[serde(default)]
        ports: Vec<String>,
    },
    /// A message (the payload, as above) for the port `port` that a page of the view
    /// holds.
    PortMessage {
        id: u32,
        port: String,
        #[serde(default)]
        ports: Vec<String>,
    },
    /// The app closed the other end of a page's port.
    PortClose {
        id: u32,
        port: String,
    },
    /// The answer to a `permission` event (`PermissionRequest`): what the
    /// page may capture. One `getUserMedia` call gets all it asked for or
    /// nothing.
    Permission {
        token: u64,
        #[serde(default)]
        video: bool,
        #[serde(default)]
        audio: bool,
    },
    /// `loadDataWithBaseURL`: the payload is the document, served as the
    /// response for `base_url` (or shown as a string without one).
    #[serde(rename_all = "camelCase")]
    LoadData {
        id: u32,
        #[serde(default)]
        base_url: Option<String>,
        mime: String,
        #[serde(default)]
        history_url: Option<String>,
    },
    /// Continues a navigation that `shouldOverrideUrlLoading` let through.
    Navigate {
        id: u32,
        url: String,
    },
    Eval {
        id: u32,
        token: u64,
        script: String,
    },
    /// The page as a PDF on a paper of this size, in inches (`margins`:
    /// left, top, right, bottom), of the pages `pages` ("1-3,5"; empty:
    /// all). Answered with a `pdf` event, whose bytes `pdfRead` gives.
    Pdf {
        id: u32,
        token: u64,
        width: f64,
        height: f64,
        margins: [f64; 4],
        #[serde(default)]
        pages: String,
    },
    /// The next bytes of the PDF made for `token`, answered at once;
    /// nothing at its end. `drop`: the rest is not read.
    PdfRead {
        token: u64,
        #[serde(default)]
        drop: bool,
    },
    Back {
        id: u32,
    },
    Forward {
        id: u32,
    },
    Reload {
        id: u32,
    },
    Stop {
        id: u32,
    },
    /// Whether navigations the page starts are first offered to
    /// `shouldOverrideUrlLoading`.
    Override {
        id: u32,
        ask: bool,
    },
    /// `addJavascriptInterface`: `methods` are the object's
    /// `@JavascriptInterface` methods.
    AddInterface {
        id: u32,
        name: String,
        methods: Vec<String>,
    },
    RemoveInterface {
        id: u32,
        name: String,
    },
    /// The answer to a `resource` event: the payload is the body, or its
    /// first part when `more` (the rest follows in `resourceData`).
    /// `pass`: no answer, WebView2 loads the request itself
    /// (`shouldInterceptRequest` returned null).
    #[serde(rename_all = "camelCase")]
    Resource {
        token: u64,
        #[serde(default = "ok")]
        status: u16,
        #[serde(default)]
        mime: String,
        /// The reason phrase; `None`: the status code's own.
        #[serde(default)]
        reason: Option<String>,
        /// The charset of a text body (`WebResourceResponse.getEncoding`).
        #[serde(default)]
        encoding: Option<String>,
        #[serde(default)]
        headers: Vec<(String, String)>,
        /// The host's own answer (an app file), readable from any origin.
        #[serde(default)]
        cors: bool,
        #[serde(default)]
        pass: bool,
        #[serde(default)]
        more: bool,
        /// The streamed body (set by [`crate::jni::call`] when `more`).
        #[serde(skip)]
        body: BodyRef,
    },
    /// A further part of a resource's body; `end` with the last one,
    /// `failed` when the app's stream could not be read to its end.
    /// Answered at once, with `{"closed": true}` when WebView2 no longer
    /// reads the body.
    ResourceData {
        token: u64,
        #[serde(default)]
        end: bool,
        #[serde(default)]
        failed: bool,
    },
    /// Whether every request of the view is offered to the app
    /// (`shouldInterceptRequest`, `onLoadResource`, a service worker
    /// client), not only its `file://` ones.
    Intercept {
        id: u32,
        on: bool,
    },
    /// The answer to a `jsCall` event: `result` is JSON
    /// (`{"value": ...}` or `{"error": "..."}`).
    JsReply {
        token: u64,
        result: String,
    },
    Focus {
        id: u32,
    },
    /// A key the app's view hierarchy delivered to the focused WebView
    /// (Android's input path, while Windows' keyboard focus is elsewhere):
    /// passed to the page as the browser's own key event.
    #[serde(rename_all = "camelCase")]
    Key {
        id: u32,
        down: bool,
        /// DOM `KeyboardEvent.key`.
        key: String,
        /// DOM `KeyboardEvent.code`.
        #[serde(default)]
        code: String,
        /// The text the key types (empty for none).
        #[serde(default)]
        text: String,
        /// The Windows virtual key code.
        #[serde(default)]
        windows_key: i32,
        /// DevTools modifiers: 1 Alt, 2 Ctrl, 4 Meta, 8 Shift.
        #[serde(default)]
        modifiers: i32,
    },
    /// Text input from the WebView's `InputConnection` (the app's IME
    /// path): a DevTools `Input` domain method (`Input.insertText`,
    /// `Input.imeSetComposition`) with its JSON parameters. Other domains
    /// are refused.
    Input {
        id: u32,
        method: String,
        params: String,
    },
    /// The answer to a `newWindow` event: the view the new window shows
    /// in (`None`: no window, `window.open` returns null).
    NewWindow {
        token: u64,
        #[serde(default)]
        view: Option<u32>,
    },
    Destroy {
        id: u32,
    },
    /// The answer to an `httpAuth` event (`HttpAuthHandler`): the
    /// credentials of `proceed`, or none for `cancel`.
    HttpAuth {
        token: u64,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        password: Option<String>,
    },
    /// The answer to an `sslError` event (`SslErrorHandler`).
    SslError {
        token: u64,
        proceed: bool,
    },
    /// The answer to a `clientCert` event (`ClientCertRequest`): the
    /// request continues without a certificate, or with `abort` it fails.
    ClientCert {
        token: u64,
        #[serde(default)]
        abort: bool,
    },
    /// `clearSslPreferences`: certificate errors the app let through are
    /// asked about again.
    ClearSsl {
        id: u32,
    },
    CookieSet {
        token: u64,
        url: String,
        value: String,
    },
    CookieGet {
        token: u64,
        url: String,
    },
    #[serde(rename_all = "camelCase")]
    CookieRemove {
        token: u64,
        session_only: bool,
    },
    /// The browser's version (answered at once, not by the UI thread).
    Version,
    /// Places every view again (the task's occluders changed); sent by
    /// the host itself.
    Reclip,
    /// Moves every view to where views go now (the process's window opened
    /// or closes); sent by the host itself.
    Rehome,
    /// What pages may capture with changed ([`crate::host::set_in_use`]);
    /// sent by the host itself.
    InUse,
}

/// Parses a command.
pub fn parse(json: &[u8]) -> Result<Command, String> {
    serde_json::from_slice(json).map_err(|e| e.to_string())
}

/// An event for the Java side.
pub fn event(name: &str, fields: Value) -> Value {
    let mut v = fields;
    if let Value::Object(m) = &mut v {
        m.insert("ev".into(), json!(name));
    }
    v
}

/// Android's `WebViewClient.ERROR_*` for a WebView2 error status.
pub fn android_error(status: i32) -> i32 {
    // COREWEBVIEW2_WEB_ERROR_STATUS values (WebView2.h).
    match status {
        // CERTIFICATE_COMMON_NAME_IS_INCORRECT .. CERTIFICATE_IS_INVALID
        1..=5 => -11, // ERROR_FAILED_SSL_HANDSHAKE
        // SERVER_UNREACHABLE
        6 => -2, // ERROR_HOST_LOOKUP
        // TIMEOUT
        7 => -8, // ERROR_TIMEOUT
        // ERROR_HTTP_INVALID_SERVER_RESPONSE
        8 => -1,
        // CONNECTION_ABORTED, CONNECTION_RESET, DISCONNECTED, CANNOT_CONNECT
        9..=12 => -6, // ERROR_CONNECT
        // HOST_NAME_NOT_RESOLVED
        13 => -2, // ERROR_HOST_LOOKUP
        // REDIRECT_FAILED
        15 => -9, // ERROR_REDIRECT_LOOP
        // VALID_AUTHENTICATION_CREDENTIALS_REQUIRED, ..._PROXY_...
        17 | 18 => -4, // ERROR_AUTHENTICATION
        _ => -1,       // ERROR_UNKNOWN
    }
}

/// Android's `SslError.SSL_*` for a WebView2 certificate error status, as
/// Chromium on Android maps its own errors (WebView2 reports an issuer
/// that is not trusted as an invalid certificate).
pub fn ssl_error(status: i32) -> i32 {
    // COREWEBVIEW2_WEB_ERROR_STATUS values (WebView2.h).
    match status {
        // CERTIFICATE_COMMON_NAME_IS_INCORRECT
        1 => 2, // SSL_IDMISMATCH
        // CERTIFICATE_EXPIRED (before or after its validity)
        2 => 4, // SSL_DATE_INVALID
        // CERTIFICATE_IS_INVALID: mostly an issuer that is not trusted
        5 => 3, // SSL_UNTRUSTED
        // CLIENT_CERTIFICATE_CONTAINS_ERRORS, CERTIFICATE_REVOKED, others
        _ => 5, // SSL_INVALID
    }
}

/// The realm of an HTTP authentication challenge (`Basic
/// realm="..."`); a challenge without one is taken as the realm itself.
pub fn realm(challenge: &str) -> String {
    let lower = challenge.to_ascii_lowercase();
    let Some(i) = lower.find("realm=") else {
        return challenge.trim().to_string();
    };
    let rest = &challenge[i + "realm=".len()..];
    if let Some(q) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = q.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => out.extend(chars.next()),
                c => out.push(c),
            }
        }
        out
    } else {
        rest.split([',', ' ']).next().unwrap_or("").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realms_of_challenges() {
        assert_eq!(realm(r#"Basic realm="Andruna Basic""#), "Andruna Basic");
        assert_eq!(
            realm(r#"Digest realm="a \"b\" c", qop="auth", nonce="1""#),
            r#"a "b" c"#
        );
        assert_eq!(realm("Basic Realm=plain, charset=UTF-8"), "plain");
        // WebView2 may give the realm alone.
        assert_eq!(realm("Just a realm"), "Just a realm");
        assert_eq!(realm("NTLM"), "NTLM");
    }

    #[test]
    fn ssl_errors_are_androids() {
        assert_eq!(ssl_error(1), 2);
        assert_eq!(ssl_error(2), 4);
        assert_eq!(ssl_error(5), 3);
        assert_eq!(ssl_error(4), 5);
        assert_eq!(ssl_error(3), 5);
    }

    #[test]
    fn universal_access_parses() {
        let c = parse(br#"{"op":"settings","id":3,"settings":{"universalAccess":true}}"#).unwrap();
        let Command::Settings { settings, .. } = c else {
            panic!("not settings: {c:?}");
        };
        assert!(settings.universal_access);
        assert!(!Settings::default().universal_access);
        let c =
            parse(br#"{"op":"settings","id":3,"settings":{"darkScheme":true,"autoDark":true}}"#)
                .unwrap();
        let Command::Settings { settings, .. } = c else {
            panic!("not settings: {c:?}");
        };
        assert!(settings.dark_scheme && settings.auto_dark);
        assert!(!Settings::default().dark_scheme && !Settings::default().auto_dark);
    }

    #[test]
    fn answers_parse() {
        assert_eq!(
            parse(br#"{"op":"httpAuth","token":4,"user":"u","password":"p"}"#).unwrap(),
            Command::HttpAuth {
                token: 4,
                user: Some("u".into()),
                password: Some("p".into())
            }
        );
        assert_eq!(
            parse(br#"{"op":"httpAuth","token":5}"#).unwrap(),
            Command::HttpAuth {
                token: 5,
                user: None,
                password: None
            }
        );
        assert_eq!(
            parse(br#"{"op":"sslError","token":6,"proceed":true}"#).unwrap(),
            Command::SslError {
                token: 6,
                proceed: true
            }
        );
        assert_eq!(
            parse(br#"{"op":"clientCert","token":7}"#).unwrap(),
            Command::ClientCert {
                token: 7,
                abort: false
            }
        );
        assert_eq!(
            parse(br#"{"op":"clearSsl","id":2}"#).unwrap(),
            Command::ClearSsl { id: 2 }
        );
    }

    #[test]
    fn commands_parse() {
        let c = parse(
            br#"{"op":"create","id":3,"bounds":{"x":1,"y":2,"width":30,"height":40,"visible":true},
                "settings":{"javascript":true,"scale":1.5},"language":"he-IL"}"#,
        )
        .unwrap();
        assert_eq!(
            c,
            Command::Create {
                id: 3,
                bounds: Bounds {
                    x: 1,
                    y: 2,
                    width: 30,
                    height: 40,
                    visible: true,
                    clip: None,
                    main: true,
                    holes: Vec::new(),
                    window: 0,
                    surface: 0,
                },
                settings: Settings {
                    javascript: true,
                    scale: 1.5,
                    ..Default::default()
                },
                language: Some("he-IL".into()),
            }
        );
        assert_eq!(
            parse(br#"{"op":"loadData","id":1,"baseUrl":null,"mime":"text/html"}"#).unwrap(),
            Command::LoadData {
                id: 1,
                base_url: None,
                mime: "text/html".into(),
                history_url: None
            }
        );
        assert_eq!(
            parse(br#"{"op":"cookieRemove","token":9,"sessionOnly":true}"#).unwrap(),
            Command::CookieRemove {
                token: 9,
                session_only: true
            }
        );
        assert_eq!(parse(br#"{"op":"version"}"#).unwrap(), Command::Version);
        assert!(parse(br#"{"op":"nope"}"#).is_err());
        assert!(parse(b"not json").is_err());
    }

    #[test]
    fn resource_answers_parse() {
        // The old form (app files) still parses.
        assert_eq!(
            parse(br#"{"op":"resource","token":4,"status":404,"mime":"text/plain"}"#).unwrap(),
            Command::Resource {
                token: 4,
                status: 404,
                mime: "text/plain".into(),
                reason: None,
                encoding: None,
                headers: Vec::new(),
                cors: false,
                pass: false,
                more: false,
                body: BodyRef::default(),
            }
        );
        let Command::Resource {
            status,
            reason,
            encoding,
            headers,
            pass,
            more,
            ..
        } = parse(
            br#"{"op":"resource","token":5,"mime":"text/html","reason":"Fine","encoding":"utf-8",
                "headers":[["X-A","1"]],"more":true}"#,
        )
        .unwrap()
        else {
            panic!()
        };
        assert_eq!(status, 200);
        assert_eq!(reason.as_deref(), Some("Fine"));
        assert_eq!(encoding.as_deref(), Some("utf-8"));
        assert_eq!(headers, vec![("X-A".to_string(), "1".to_string())]);
        assert!(!pass && more);
        assert_eq!(
            parse(br#"{"op":"resourceData","token":5,"end":true}"#).unwrap(),
            Command::ResourceData {
                token: 5,
                end: true,
                failed: false
            }
        );
        assert_eq!(
            parse(br#"{"op":"intercept","id":2,"on":true}"#).unwrap(),
            Command::Intercept { id: 2, on: true }
        );
    }

    #[test]
    fn response_headers_from_an_answer() {
        assert_eq!(
            response_headers(
                "text/html",
                Some("utf-8"),
                &[
                    ("X-Custom".into(), "yes".into()),
                    ("content-type".into(), "text/plain".into()),
                    ("Bad\r\nInjected".into(), "x".into()),
                    ("X-Split".into(), "a\nb".into()),
                ],
                false
            ),
            "Content-Type: text/html; charset=utf-8\r\nX-Custom: yes"
        );
        // Without a MIME type the app's own content type stays.
        assert_eq!(
            response_headers(
                "",
                None,
                &[("Content-Type".into(), "image/png".into())],
                true
            ),
            "Content-Type: image/png\r\nAccess-Control-Allow-Origin: *"
        );
        assert_eq!(
            response_headers("text/css; charset=latin1", Some("utf-8"), &[], false),
            "Content-Type: text/css; charset=latin1"
        );
        assert_eq!(reason_phrase(404), "Not Found");
        assert_eq!(reason_phrase(299), "Unknown");
    }

    #[test]
    fn events_carry_their_name() {
        let e = event("title", json!({"id": 1, "title": "t"}));
        assert_eq!(e["ev"], "title");
        assert_eq!(e["title"], "t");
    }

    #[test]
    fn error_codes() {
        assert_eq!(android_error(13), -2);
        assert_eq!(android_error(7), -8);
        assert_eq!(android_error(12), -6);
        assert_eq!(android_error(0), -1);
    }
}
