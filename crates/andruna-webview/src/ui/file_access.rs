//! `WebSettings.setAllowUniversalAccessFromFileURLs`: a `file://` page may
//! read any origin, as Android's WebView lets it (hybrid apps load their
//! UI from `file:///android_asset/` and call their servers with XHR or
//! `fetch`). The page runs on [`url::FILE_ORIGIN`] here, so WebView2
//! applies CORS to those requests and servers that never answered a
//! `file://` page with CORS headers are refused.
//!
//! While the setting is on, the view's responses pause in the DevTools
//! `Fetch` domain. A response to a cross-origin request of a page on the
//! file origin gets the CORS headers that let that origin read it, and a
//! preflight is answered as allowed; every other response goes on as it
//! came. Nothing changes for pages of other origins.

use super::*;

/// The Fetch domain's resource types whose responses a page's script reads.
const SCRIPT_TYPES: [&str; 4] = ["XHR", "Fetch", "Preflight", "EventSource"];

/// What a preflight is answered with when it names no method.
const ANY_METHOD: &str = "GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS";

/// Turns the relief on or off for a view (`Fetch.enable` with a pattern
/// for every response, or `Fetch.disable`).
pub(super) fn set(wv: &ICoreWebView2, on: bool) {
    let (method, params) = if on {
        (
            w!("Fetch.enable"),
            hs(r#"{"patterns":[{"urlPattern":"*","requestStage":"Response"}]}"#),
        )
    } else {
        (w!("Fetch.disable"), hs("{}"))
    };
    // SAFETY: a DevTools call on this thread; the handler is a COM object
    // WebView2 keeps until it completes.
    let r = unsafe {
        wv.CallDevToolsProtocolMethod(
            method,
            &params,
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(()))),
        )
    };
    if let Err(e) = r {
        log(format_args!("file access relief: {e}"));
    }
}

/// Registers the handler of paused responses for a view.
pub(super) fn add_handler(wv: &ICoreWebView2) -> windows::core::Result<()> {
    let mut token = Default::default();
    // SAFETY: a DevTools event registration on this thread; the handler is
    // a COM object WebView2 keeps until the view closes, and its DevTools
    // calls run on this thread too.
    unsafe {
        let r = wv.GetDevToolsProtocolEventReceiver(w!("Fetch.requestPaused"))?;
        r.add_DevToolsProtocolEventReceived(
            &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |s, a| {
                if let (Some(wv), Some(a)) = (s, a) {
                    let params = get_str!(a, ParameterObjectAsJson);
                    let page = get_str!(wv, Source);
                    let (method, args) = answer(&params, &page);
                    let id = args["requestId"].clone();
                    let again = wv.clone();
                    let _ = wv.CallDevToolsProtocolMethod(
                        &hs(method),
                        &hs(&args.to_string()),
                        &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                            move |r, _| {
                                if r.is_err() && method != "Fetch.continueRequest" {
                                    // Chromium did not take the answer (a
                                    // runtime without continueResponse):
                                    // the response goes on unchanged, never
                                    // held.
                                    let plain = json!({ "requestId": id }).to_string();
                                    let _ = again.CallDevToolsProtocolMethod(
                                        w!("Fetch.continueRequest"),
                                        &hs(&plain),
                                        &CallDevToolsProtocolMethodCompletedHandler::create(
                                            Box::new(|_, _| Ok(())),
                                        ),
                                    );
                                }
                                Ok(())
                            },
                        )),
                    );
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

/// The DevTools call that lets a paused response go on: `params` is the
/// `Fetch.requestPaused` event, `page` the view's document URL (browser
/// form). Unchanged unless the request is a cross-origin read by a page
/// on the file origin.
pub(crate) fn answer(params: &str, page: &str) -> (&'static str, Value) {
    let p: Value = serde_json::from_str(params).unwrap_or(Value::Null);
    let id = p["requestId"].clone();
    let plain = ("Fetch.continueResponse", json!({ "requestId": id }));
    if let Some(reason) = p.get("responseErrorReason") {
        // It failed: it fails as it did.
        return (
            "Fetch.failRequest",
            json!({ "requestId": id, "errorReason": reason }),
        );
    }
    if p.get("responseStatusCode").is_none() {
        // Paused at the request stage, which is not asked for: as it is.
        return ("Fetch.continueRequest", json!({ "requestId": id }));
    }
    let request = &p["request"];
    let target = request["url"].as_str().unwrap_or("");
    let headers = request["headers"].as_object();
    let header = |name: &str| {
        headers.and_then(|h| {
            h.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .and_then(|(_, v)| v.as_str())
        })
    };
    // The reading page: the request's Origin, else the view's document
    // for the types a script reads.
    let from_file = match header("Origin") {
        Some(o) => o == url::FILE_ORIGIN,
        None => {
            page.starts_with(url::FILE_ORIGIN)
                && SCRIPT_TYPES.contains(&p["resourceType"].as_str().unwrap_or(""))
        }
    };
    let own = url::file_path(target).is_some() || target.starts_with(url::BRIDGE_ORIGIN);
    if !from_file || own {
        return plain;
    }
    let mut out: Vec<Value> = p["responseHeaders"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|h| {
                    let n = h["name"].as_str().unwrap_or("").to_ascii_lowercase();
                    !n.starts_with("access-control-allow-") && n != "access-control-expose-headers"
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let exposed: Vec<String> = out
        .iter()
        .filter_map(|h| h["name"].as_str().map(str::to_string))
        .collect();
    let mut add = |name: &str, value: &str| out.push(json!({"name": name, "value": value}));
    add("Access-Control-Allow-Origin", url::FILE_ORIGIN);
    add("Access-Control-Allow-Credentials", "true");
    let preflight = request["method"].as_str() == Some("OPTIONS")
        && (p["resourceType"].as_str() == Some("Preflight")
            || header("Access-Control-Request-Method").is_some());
    let mut status = p["responseStatusCode"].as_u64().unwrap_or(200);
    if preflight {
        add(
            "Access-Control-Allow-Methods",
            header("Access-Control-Request-Method").unwrap_or(ANY_METHOD),
        );
        add(
            "Access-Control-Allow-Headers",
            header("Access-Control-Request-Headers").unwrap_or("*"),
        );
        // The preflight is allowed whatever the server said of OPTIONS.
        if !(200..300).contains(&status) {
            status = 204;
        }
    } else if !exposed.is_empty() {
        add("Access-Control-Expose-Headers", &exposed.join(", "));
    }
    (
        "Fetch.continueResponse",
        json!({ "requestId": id, "responseCode": status, "responseHeaders": out }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://file.andruna.invalid/android_asset/www/index.html";

    fn paused(url: &str, method: &str, kind: &str, headers: Value, status: u64) -> String {
        json!({
            "requestId": "r1",
            "request": {"url": url, "method": method, "headers": headers},
            "resourceType": kind,
            "responseStatusCode": status,
            "responseHeaders": [
                {"name": "Content-Type", "value": "application/json"},
                {"name": "Access-Control-Allow-Origin", "value": "https://elsewhere.example"}
            ]
        })
        .to_string()
    }

    fn header<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
        v["responseHeaders"]
            .as_array()?
            .iter()
            .find(|h| h["name"] == name)
            .and_then(|h| h["value"].as_str())
    }

    #[test]
    fn a_file_page_reads_another_origin() {
        let p = paused(
            "https://api.example/v1/cards",
            "GET",
            "XHR",
            json!({"Origin": url::FILE_ORIGIN}),
            200,
        );
        let (m, a) = answer(&p, PAGE);
        assert_eq!(m, "Fetch.continueResponse");
        assert_eq!(a["responseCode"], 200);
        assert_eq!(
            header(&a, "Access-Control-Allow-Origin"),
            Some(url::FILE_ORIGIN)
        );
        assert_eq!(header(&a, "Access-Control-Allow-Credentials"), Some("true"));
        assert_eq!(
            header(&a, "Access-Control-Expose-Headers"),
            Some("Content-Type")
        );
        // The server's own allow header is replaced, not doubled.
        let allow = a["responseHeaders"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|h| h["name"] == "Access-Control-Allow-Origin")
            .count();
        assert_eq!(allow, 1);
    }

    #[test]
    fn a_preflight_is_allowed() {
        let p = paused(
            "https://api.example/v1/cards",
            "OPTIONS",
            "Preflight",
            json!({"origin": url::FILE_ORIGIN, "Access-Control-Request-Method": "PUT",
                   "Access-Control-Request-Headers": "content-type,x-token"}),
            405,
        );
        let (_, a) = answer(&p, PAGE);
        assert_eq!(a["responseCode"], 204);
        assert_eq!(header(&a, "Access-Control-Allow-Methods"), Some("PUT"));
        assert_eq!(
            header(&a, "Access-Control-Allow-Headers"),
            Some("content-type,x-token")
        );
    }

    #[test]
    fn without_an_origin_header_the_document_decides() {
        let p = paused("https://api.example/x", "GET", "Fetch", json!({}), 200);
        let (_, a) = answer(&p, PAGE);
        assert!(header(&a, "Access-Control-Allow-Origin") == Some(url::FILE_ORIGIN));
        // A page of another origin, or a resource no script reads: as it came.
        let (m, a) = answer(&p, "https://site.example/");
        assert_eq!(m, "Fetch.continueResponse");
        assert!(a.get("responseHeaders").is_none());
        let img = paused("https://api.example/x.png", "GET", "Image", json!({}), 200);
        assert!(answer(&img, PAGE).1.get("responseHeaders").is_none());
    }

    #[test]
    fn other_pages_and_the_file_origin_are_left_alone() {
        let other = paused(
            "https://api.example/x",
            "GET",
            "XHR",
            json!({"Origin": "https://site.example"}),
            200,
        );
        assert!(answer(&other, PAGE).1.get("responseHeaders").is_none());
        let own = paused(
            "https://file.andruna.invalid/android_asset/data.json",
            "GET",
            "XHR",
            json!({"Origin": url::FILE_ORIGIN}),
            200,
        );
        assert!(answer(&own, PAGE).1.get("responseHeaders").is_none());
    }

    #[test]
    fn requests_and_failures_go_on_unchanged() {
        let req = json!({"requestId": "r2", "request": {"url": "https://a.example/"}});
        assert_eq!(
            answer(&req.to_string(), PAGE),
            ("Fetch.continueRequest", json!({"requestId": "r2"}))
        );
        let failed = json!({"requestId": "r3", "responseErrorReason": "Failed"});
        assert_eq!(
            answer(&failed.to_string(), PAGE),
            (
                "Fetch.failRequest",
                json!({"requestId": "r3", "errorReason": "Failed"})
            )
        );
    }
}
