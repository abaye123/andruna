//! URLs the host rewrites, and cookie strings.
//!
//! WebView2 cannot read the app's files: assets live inside the APK and
//! the app's own files under its guest paths. A `file://` URL is therefore
//! loaded as `https://file.andruna.invalid/<path>` (the [`FILE_ORIGIN`]),
//! whose requests the host intercepts and the Java side answers from the
//! APK's assets or the file system. Every URL reported to the app is
//! mapped back, so the app sees its `file://` URLs. Pages see the https
//! origin (relative links, `fetch` and storage work as on one origin).
//!
//! Calls of `addJavascriptInterface` objects are synchronous requests to
//! [`BRIDGE_ORIGIN`] (`/<object>/<method>`, the arguments as a JSON array
//! in the body), answered by the Java side.

/// Where `file://` documents are served from.
pub const FILE_ORIGIN: &str = "https://file.andruna.invalid";

/// Where JavaScript interface calls go.
pub const BRIDGE_ORIGIN: &str = "https://bridge.andruna.invalid";

/// The URL WebView2 loads for an app URL.
pub fn to_browser(url: &str) -> String {
    match strip_prefix_ignore_case(url, "file://") {
        // file:///path and file://localhost/path
        Some(rest) => {
            let path = rest.strip_prefix("localhost").unwrap_or(rest);
            format!("{FILE_ORIGIN}{path}")
        }
        None => url.to_string(),
    }
}

/// The URL the app sees for a URL WebView2 reports.
pub fn to_app(url: &str) -> String {
    match url.strip_prefix(FILE_ORIGIN) {
        Some(path) if path.is_empty() || path.starts_with('/') => format!("file://{path}"),
        _ => url.to_string(),
    }
}

/// The path of a [`FILE_ORIGIN`] request (query and fragment removed,
/// percent-decoded), or `None` for another URL.
pub fn file_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix(FILE_ORIGIN)?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    Some(percent_decode(&rest[..end]))
}

/// The object and method of a [`BRIDGE_ORIGIN`] request.
pub fn bridge_call(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix(BRIDGE_ORIGIN)?.strip_prefix('/')?;
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    let (object, method) = rest[..end].split_once('/')?;
    if object.is_empty() || method.is_empty() || method.contains('/') {
        return None;
    }
    Some((percent_decode(object), percent_decode(method)))
}

/// The origin of an app URL as Android's WebView names it to the app
/// (`onGeolocationPermissionsShowPrompt`, `GeolocationPermissions`):
/// `scheme://host[:port]/` without user info or a default port, and
/// `file:///` for files. `None` for a URL without one (`data:`, `about:`).
pub fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "file" {
        return Some("file:///".into());
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let mut host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, h)| h)
        .to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" | "wss" => Some(":443"),
        "http" | "ws" => Some(":80"),
        _ => None,
    };
    if let Some(p) = default_port
        && host.ends_with(p)
    {
        host.truncate(host.len() - p.len());
    }
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}/"))
}

/// The browser origin (`location.origin`) a `postWebMessage` target origin
/// names, or `*` for any (`*` and an empty target, as on Android). `None`:
/// no document has it.
pub fn target_origin(target: &str) -> Option<String> {
    if target.is_empty() || target == "*" {
        return Some("*".into());
    }
    let o = origin(target)?;
    if o == "file:///" {
        return Some(FILE_ORIGIN.into());
    }
    Some(o.trim_end_matches('/').to_string())
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// The host of a URL (lower case, without port), for cookie domains.
pub fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let auth = &rest[..end];
    let auth = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    let h = if auth.starts_with('[') {
        &auth[..auth.find(']').map_or(auth.len(), |i| i + 1)]
    } else {
        auth.split(':').next().unwrap_or("")
    };
    (!h.is_empty()).then(|| h.to_ascii_lowercase())
}

/// A cookie from a `Set-Cookie` style string (`CookieManager.setCookie`).
#[derive(Debug, PartialEq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// Seconds since the Unix epoch; `None`: a session cookie.
    pub expires: Option<f64>,
    pub secure: bool,
    pub http_only: bool,
}

/// Parses `value` as `CookieManager.setCookie(url, value)` takes it.
/// `now` is the current time in seconds since the Unix epoch (for
/// `Max-Age`).
pub fn parse_cookie(url: &str, value: &str, now: f64) -> Option<Cookie> {
    let mut parts = value.split(';');
    let (name, val) = parts.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut c = Cookie {
        name: name.to_string(),
        value: val.trim().to_string(),
        domain: host(url)?,
        path: "/".into(),
        expires: None,
        secure: false,
        http_only: false,
    };
    for attr in parts {
        let (k, v) = attr.split_once('=').unwrap_or((attr, ""));
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "domain" if !v.is_empty() => c.domain = v.to_ascii_lowercase(),
            "path" if v.starts_with('/') => c.path = v.to_string(),
            "max-age" => {
                if let Ok(s) = v.parse::<f64>() {
                    c.expires = Some(now + s);
                }
            }
            "expires" if c.expires.is_none() => c.expires = parse_http_date(v),
            "secure" => c.secure = true,
            "httponly" => c.http_only = true,
            _ => {}
        }
    }
    Some(c)
}

/// An RFC 1123 date (`Wed, 21 Oct 2015 07:28:00 GMT`) in seconds since
/// the Unix epoch.
pub fn parse_http_date(s: &str) -> Option<f64> {
    let s = s.split_once(',').map_or(s, |(_, r)| r).trim();
    let f: Vec<&str> = s.split([' ', '-']).filter(|x| !x.is_empty()).collect();
    if f.len() < 4 {
        return None;
    }
    let day: i64 = f[0].parse().ok()?;
    let month = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|m| f[1].to_ascii_lowercase().starts_with(m))? as i64
        + 1;
    let mut year: i64 = f[2].parse().ok()?;
    if year < 100 {
        year += if year < 70 { 2000 } else { 1900 };
    }
    let t: Vec<i64> = f[3].split(':').filter_map(|x| x.parse().ok()).collect();
    if t.len() != 3 {
        return None;
    }
    // Days from the civil date (proleptic Gregorian).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + t[0] * 3600 + t[1] * 60 + t[2]) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_urls_round_trip() {
        let b = to_browser("file:///android_asset/index.html");
        assert_eq!(b, "https://file.andruna.invalid/android_asset/index.html");
        assert_eq!(to_app(&b), "file:///android_asset/index.html");
        assert_eq!(
            to_browser("FILE://localhost/data/x.html"),
            "https://file.andruna.invalid/data/x.html"
        );
        assert_eq!(to_browser("https://example.com/"), "https://example.com/");
        assert_eq!(to_app("https://example.com/"), "https://example.com/");
        assert_eq!(
            to_app("https://file.andruna.invalid.example.com/"),
            "https://file.andruna.invalid.example.com/"
        );
        assert_eq!(
            file_path("https://file.andruna.invalid/android_asset/a%20b.css?x=1#f").as_deref(),
            Some("/android_asset/a b.css")
        );
        assert_eq!(file_path("https://example.com/a"), None);
    }

    #[test]
    fn bridge_calls() {
        assert_eq!(
            bridge_call("https://bridge.andruna.invalid/Android/showToast"),
            Some(("Android".into(), "showToast".into()))
        );
        assert_eq!(bridge_call("https://bridge.andruna.invalid/Android"), None);
        assert_eq!(bridge_call("https://bridge.andruna.invalid/a/b/c"), None);
        assert_eq!(bridge_call("https://example.com/a/b"), None);
    }

    #[test]
    fn origins() {
        assert_eq!(
            origin("https://localhost/index.html").as_deref(),
            Some("https://localhost/")
        );
        assert_eq!(
            origin("HTTPS://User@Example.COM:443/a?b#c").as_deref(),
            Some("https://example.com/")
        );
        assert_eq!(
            origin("http://example.com:8080").as_deref(),
            Some("http://example.com:8080/")
        );
        assert_eq!(
            origin("file:///android_asset/features.html").as_deref(),
            Some("file:///")
        );
        assert_eq!(
            origin(&to_app("https://file.andruna.invalid/android_asset/a.html")).as_deref(),
            Some("file:///")
        );
        assert_eq!(origin("data:text/html,x"), None);
        assert_eq!(origin("about:blank"), None);
    }

    #[test]
    fn target_origins() {
        let t = |s: &str| target_origin(s);
        assert_eq!(t("*").as_deref(), Some("*"));
        assert_eq!(t("").as_deref(), Some("*"));
        for s in [
            "https://Example.com",
            "https://example.com/",
            "https://example.com:443/a?b",
        ] {
            assert_eq!(t(s).as_deref(), Some("https://example.com"), "{s}");
        }
        assert_eq!(
            t("http://127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(t("file://").as_deref(), Some(FILE_ORIGIN));
        assert_eq!(
            t("file:///android_asset/a.html").as_deref(),
            Some(FILE_ORIGIN)
        );
        // Never taken for "any".
        for s in ["example.com", "null", "about:blank", "https://", "data:,x"] {
            assert_eq!(t(s), None, "{s}");
        }
    }

    #[test]
    fn hosts() {
        assert_eq!(
            host("https://User@Example.COM:8443/x").as_deref(),
            Some("example.com")
        );
        assert_eq!(host("http://[::1]:80/").as_deref(), Some("[::1]"));
        assert_eq!(host("about:blank"), None);
    }

    #[test]
    fn cookies() {
        let c = parse_cookie(
            "https://www.example.com/a/b",
            "sid=abc; Path=/a; Max-Age=60; Secure; HttpOnly",
            1000.0,
        )
        .unwrap();
        assert_eq!(
            c,
            Cookie {
                name: "sid".into(),
                value: "abc".into(),
                domain: "www.example.com".into(),
                path: "/a".into(),
                expires: Some(1060.0),
                secure: true,
                http_only: true,
            }
        );
        let c = parse_cookie(
            "https://example.com",
            "a=b; domain=.Example.com; expires=Wed, 21 Oct 2015 07:28:00 GMT",
            0.0,
        )
        .unwrap();
        assert_eq!(c.domain, ".example.com");
        assert_eq!(c.expires, Some(1445412480.0));
        assert!(parse_cookie("https://example.com", "novalue", 0.0).is_none());
    }
}
