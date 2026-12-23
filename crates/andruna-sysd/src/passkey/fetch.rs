//! The relying party's Digital Asset Links over HTTPS (ADR 0177): sysd
//! reads `https://<rp id>/.well-known/assetlinks.json` with WinHTTP, with
//! the user's proxy, no redirects, a size limit and a time limit, as
//! Android's provider reads it. Every `unsafe` call is in [`win`].

use super::AssetLinks;

/// The largest asset links file read.
pub const MAX_BODY: usize = 256 * 1024;
/// The time limit of each step (resolve, connect, send, receive), in ms.
pub const STEP_MS: i32 = 10_000;
/// The time limit for the whole answer after its headers.
const BODY_TIME: std::time::Duration = std::time::Duration::from_secs(30);

/// Asset links from the relying party's site.
pub struct Https;

impl AssetLinks for Https {
    fn fetch(&self, rp_id: &str) -> Result<String, String> {
        if !super::valid_rp_id(rp_id) {
            return Err("not a domain name".into());
        }
        self.asset_links(rp_id).map_err(|e| e.to_string())
    }
}

/// Why a site's asset links were not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    /// The site answered without them: another status than 200 (a redirect
    /// among them), or something that is no such file.
    Refused(String),
    /// Nobody knows what the site says: no connection, no answer in time.
    Failed(String),
}

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Refused(s) | Self::Failed(s)) = self;
        f.write_str(s)
    }
}

impl From<String> for Unread {
    fn from(s: String) -> Self {
        Self::Failed(s)
    }
}

impl Https {
    /// `https://<host>/.well-known/assetlinks.json`; `host` is a domain
    /// name.
    pub fn asset_links(&self, host: &str) -> Result<String, Unread> {
        let body = win::get(host, "/.well-known/assetlinks.json")?;
        String::from_utf8(body).map_err(|_| Unread::Refused("not UTF-8".into()))
    }
}

mod win {
    use std::ffi::c_void;

    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
        WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
        WinHttpSetTimeouts,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    use super::{BODY_TIME, MAX_BODY, STEP_MS, Unread};

    /// A WinHTTP handle, closed when dropped.
    struct Handle(*mut c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a handle WinHTTP returned, closed once.
                let _ = unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn open(p: *mut c_void, what: &str) -> Result<Handle, String> {
        if p.is_null() {
            Err(format!("{what}: {}", std::io::Error::last_os_error()))
        } else {
            Ok(Handle(p))
        }
    }

    /// GET `https://<host><path>`: the body of a 200 answer.
    pub fn get(host: &str, path: &str) -> Result<Vec<u8>, Unread> {
        // SAFETY: a new session with the user's proxy settings; closed by
        // its Handle.
        let session = open(
            unsafe {
                WinHttpOpen(
                    w!("Andruna"),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                )
            },
            "session",
        )?;
        // SAFETY: a live session handle.
        unsafe { WinHttpSetTimeouts(session.0, STEP_MS, STEP_MS, STEP_MS, STEP_MS) }
            .map_err(|e| format!("timeouts: {e}"))?;
        let host_w = HSTRING::from(host);
        // SAFETY: a live session; the host string outlives the call.
        let connection = open(
            unsafe { WinHttpConnect(session.0, &host_w, 443, 0) },
            "connect",
        )?;
        let path_w = HSTRING::from(path);
        // SAFETY: a live connection; the strings outlive the call; no
        // accept types.
        let request = open(
            unsafe {
                WinHttpOpenRequest(
                    connection.0,
                    w!("GET"),
                    &path_w,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                )
            },
            "request",
        )?;
        let no_redirects = WINHTTP_DISABLE_REDIRECTS.to_ne_bytes();
        // SAFETY: a live request; the option's value is a DWORD.
        unsafe {
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&no_redirects),
            )
        }
        .map_err(|e| format!("no redirects: {e}"))?;
        // SAFETY: a live request without headers or a body.
        unsafe { WinHttpSendRequest(request.0, None, None, 0, 0, 0) }
            .map_err(|e| format!("send: {e}"))?;
        // SAFETY: a live request that was sent.
        unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
            .map_err(|e| format!("receive: {e}"))?;
        let mut status = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        // SAFETY: a live request with a response; `status` holds a DWORD.
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut c_void),
                &mut len,
                std::ptr::null_mut(),
            )
        }
        .map_err(|e| format!("status: {e}"))?;
        if status != 200 {
            let why = format!("HTTP status {status}");
            // A server in trouble says nothing about its files.
            return Err(if status >= 500 || status == 429 {
                Unread::Failed(why)
            } else {
                Unread::Refused(why)
            });
        }
        let mut body = Vec::new();
        let end = std::time::Instant::now() + BODY_TIME;
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut read = 0u32;
            // SAFETY: a live request; `buf` holds `buf.len()` bytes.
            unsafe {
                WinHttpReadData(
                    request.0,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut read,
                )
            }
            .map_err(|e| format!("read: {e}"))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buf[..read as usize]);
            if body.len() > MAX_BODY {
                return Err(Unread::Refused("too long".into()));
            }
            if std::time::Instant::now() > end {
                return Err(Unread::Failed("the answer took too long".into()));
            }
        }
        Ok(body)
    }
}
