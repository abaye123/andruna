//! One HTTP GET of a download with WinHTTP (ADR 0220): the user's proxy,
//! no automatic redirects (the caller follows them as Android's
//! DownloadThread does), Android's time limit. Every `unsafe` call is
//! here.

use std::ffi::c_void;
use std::net::SocketAddr;

use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NAMED_PROXY,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_CONNECTION_INFO, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_CONNECTION_INFO, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_QUERY_CONNECTION, WINHTTP_QUERY_CONTENT_DISPOSITION, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_CONTENT_LOCATION, WINHTTP_QUERY_CONTENT_RANGE, WINHTTP_QUERY_CONTENT_TYPE,
    WINHTTP_QUERY_ETAG, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
    WINHTTP_QUERY_RETRY_AFTER, WINHTTP_QUERY_STATUS_CODE, WINHTTP_QUERY_TRANSFER_ENCODING,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_STORAGE,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::Url;

/// Android's DownloadThread time limit for connecting and for each read
/// (`DEFAULT_TIMEOUT`, 20 s).
pub const TIMEOUT_MS: i32 = 20_000;

/// A WinHTTP handle, closed when dropped.
struct Handle(*mut c_void);

// SAFETY: WinHTTP handles may be used from any thread; each is used by one
// thread at a time here.
unsafe impl Send for Handle {}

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

/// A response whose body is being read.
pub struct Response {
    // Dropped in this order: the request before its connection and session.
    request: Handle,
    _connection: Handle,
    _session: Handle,
    pub status: u32,
}

/// The proxy of a request.
#[derive(Clone, Copy, Debug)]
pub enum Proxy {
    Windows,
    None,
    /// For every address but the PC's own, which WinHTTP connects to itself.
    At(std::net::SocketAddrV4),
}

/// Sends `GET url` with `headers` (`Name: value` each) and waits for the
/// response's headers. `resume` asks for the rest of a file from a byte
/// on, if it still has this `ETag`.
pub fn get(
    url: &Url,
    headers: &[String],
    resume: Option<(u64, &str)>,
    proxy: Proxy,
) -> Result<Response, String> {
    let at = match proxy {
        Proxy::At(a) => HSTRING::from(a.to_string()),
        _ => HSTRING::new(),
    };
    let (access, name) = match proxy {
        Proxy::Windows => (WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null()),
        Proxy::None => (WINHTTP_ACCESS_TYPE_NO_PROXY, PCWSTR::null()),
        Proxy::At(_) => (WINHTTP_ACCESS_TYPE_NAMED_PROXY, PCWSTR(at.as_ptr())),
    };
    // SAFETY: a new session; the proxy's name outlives the call; closed by
    // its Handle.
    let session = open(
        unsafe { WinHttpOpen(w!("Andruna"), access, name, PCWSTR::null(), 0) },
        "session",
    )?;
    // SAFETY: a live session handle.
    unsafe { WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS) }
        .map_err(|e| format!("timeouts: {e}"))?;
    let host_w = HSTRING::from(url.host.as_str());
    // SAFETY: a live session; the host string outlives the call.
    let connection = open(
        unsafe { WinHttpConnect(session.0, &host_w, url.port, 0) },
        "connect",
    )?;
    let path_w = HSTRING::from(url.path.as_str());
    let flags = if url.secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    // SAFETY: a live connection; the strings outlive the call; no accept
    // types.
    let request = open(
        unsafe {
            WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                &path_w,
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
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
    for h in headers {
        add_header(&request, h, WINHTTP_ADDREQ_FLAG_ADD)?;
    }
    // As Android: no transparent compression, no connection reuse.
    add_header(
        &request,
        "Accept-Encoding: identity",
        WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
    )?;
    add_header(
        &request,
        "Connection: close",
        WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
    )?;
    if let Some((from, etag)) = resume {
        for h in [format!("If-Match: {etag}"), format!("Range: bytes={from}-")] {
            add_header(
                &request,
                &h,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )?;
        }
    }
    // SAFETY: a live request without a body.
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
    Ok(Response {
        request,
        _connection: connection,
        _session: session,
        status,
    })
}

fn add_header(request: &Handle, header: &str, flags: u32) -> Result<(), String> {
    let h: Vec<u16> = header.encode_utf16().collect();
    // SAFETY: a live request; the header is a complete line without CR or
    // LF (checked by the caller).
    unsafe { WinHttpAddRequestHeaders(request.0, &h, flags) }.map_err(|e| format!("header: {e}"))
}

impl Response {
    fn header(&self, which: u32) -> Option<String> {
        let mut buf = vec![0u16; 2048];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: a live request with a response; `buf` holds `len` bytes.
        let ok = unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                which,
                PCWSTR::null(),
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut len,
                std::ptr::null_mut(),
            )
        };
        ok.ok()?;
        let n = (len as usize / 2).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }

    /// `Location`.
    /// The address the request went to.
    pub fn remote(&self) -> Option<SocketAddr> {
        let mut info = WINHTTP_CONNECTION_INFO {
            cbSize: size_of::<WINHTTP_CONNECTION_INFO>() as u32,
            ..Default::default()
        };
        let mut len = info.cbSize;
        // SAFETY: a live request with a response; `info` has `len` bytes.
        unsafe {
            WinHttpQueryOption(
                self.request.0,
                WINHTTP_OPTION_CONNECTION_INFO,
                Some(&mut info as *mut WINHTTP_CONNECTION_INFO as *mut c_void),
                &mut len,
            )
        }
        .ok()?;
        let a = info.RemoteAddress;
        match a.ss_family {
            AF_INET => {
                // SAFETY: the family says which address it is.
                let v4 = unsafe { *(&a as *const SOCKADDR_STORAGE as *const SOCKADDR_IN) };
                // SAFETY: every form of the address is four bytes.
                let ip = unsafe { v4.sin_addr.S_un.S_addr }.to_ne_bytes();
                Some(SocketAddr::from((ip, u16::from_be(v4.sin_port))))
            }
            AF_INET6 => {
                // SAFETY: as above.
                let v6 = unsafe { *(&a as *const SOCKADDR_STORAGE as *const SOCKADDR_IN6) };
                // SAFETY: every form of the address is sixteen bytes.
                let ip = unsafe { v6.sin6_addr.u.Byte };
                Some(SocketAddr::from((ip, u16::from_be(v6.sin6_port))))
            }
            _ => None,
        }
    }

    pub fn location(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_LOCATION)
    }

    /// `Content-Length`; `None` without one (a chunked answer).
    pub fn content_length(&self) -> Option<u64> {
        self.header(WINHTTP_QUERY_CONTENT_LENGTH)?
            .trim()
            .parse()
            .ok()
    }

    pub fn etag(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_ETAG)
    }

    pub fn content_range(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_CONTENT_RANGE)
    }

    pub fn retry_after(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_RETRY_AFTER)
    }

    pub fn transfer_encoding(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_TRANSFER_ENCODING)
    }

    pub fn connection(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_CONNECTION)
    }

    pub fn content_type(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_CONTENT_TYPE)
    }

    pub fn content_disposition(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_CONTENT_DISPOSITION)
    }

    pub fn content_location(&self) -> Option<String> {
        self.header(WINHTTP_QUERY_CONTENT_LOCATION)
    }

    /// Reads the next part of the body into `buf`: 0 at its end.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, String> {
        // Only what is there: a read that waits for a full buffer loses
        // what came when the connection ends within a chunked body.
        let mut there = 0u32;
        // SAFETY: a live request with a response; `there` is a DWORD.
        unsafe { WinHttpQueryDataAvailable(self.request.0, &mut there) }
            .map_err(|e| format!("read: {e}"))?;
        if there == 0 {
            return Ok(0);
        }
        let mut read = 0u32;
        // SAFETY: a live request; `buf` holds `buf.len()` bytes.
        unsafe {
            WinHttpReadData(
                self.request.0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len().min(there as usize) as u32,
                &mut read,
            )
        }
        .map_err(|e| format!("read: {e}"))?;
        Ok(read as usize)
    }
}
