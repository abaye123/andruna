//! When a download is tried again and where it goes on (ADR 0220): the
//! rules of Android's DownloadThread, without network or files.
//!
//! One attempt runs here; the system server keeps what it left
//! ([`andruna_ipc::broker::DownloadPart`]) and starts the next one after
//! the delay (`DownloadRetry.java`).

use super::status;

/// Attempts without any data before a download fails (`MAX_RETRIES`).
pub const MAX_RETRIES: u32 = 5;
/// The bounds of a `Retry-After`, in seconds (`MIN_RETRY_AFTER`,
/// `MAX_RETRY_AFTER`).
const MIN_RETRY_AFTER: i32 = 30;
const MAX_RETRY_AFTER: i32 = 24 * 60 * 60;

/// `DownloadThread.isStatusRetryable`.
fn retryable(s: u16) -> bool {
    matches!(s, status::HTTP_DATA_ERROR | 503 | 500 | status::FILE_ERROR)
}

/// What an attempt that ended with the error `s` leaves, as
/// `DownloadThread.run` decides: the status and the failure count.
/// `failed` is the count before, `progress` whether this attempt got data,
/// `etag` whether what it got can be checked later.
pub fn after_failure(s: u16, failed: u32, progress: bool, etag: bool) -> (u16, u32) {
    if !retryable(s) {
        return (s, failed);
    }
    let failed = if progress {
        1
    } else {
        failed.saturating_add(1)
    };
    if failed >= MAX_RETRIES {
        (s, failed)
    } else if progress && !etag {
        (status::CANNOT_RESUME, failed)
    } else {
        (status::WAITING_TO_RETRY, failed)
    }
}

/// The seconds a 503 with this `Retry-After` waits: a number of seconds
/// within bounds, else (none, a date) the least, as
/// `DownloadThread.parseUnavailableHeaders`.
pub fn retry_after(header: Option<&str>) -> u32 {
    header
        .and_then(|h| h.trim().parse::<i32>().ok())
        .unwrap_or(-1)
        .clamp(MIN_RETRY_AFTER, MAX_RETRY_AFTER) as u32
}

/// The `ETag` that says two responses have the same bytes; `None` without
/// one. A weak one (`W/"..."`) promises only the same meaning, so nothing
/// is joined on it.
pub fn strong_etag(header: Option<&str>) -> Option<String> {
    let e = header?.trim();
    let ok = !e.is_empty()
        && !e.starts_with("W/")
        && !e.starts_with("w/")
        && e.bytes().all(|b| (0x20..0x7f).contains(&b));
    ok.then(|| e.to_string())
}

/// A `Content-Range: bytes first-last/total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentRange {
    pub first: u64,
    pub last: u64,
    /// `None` for `*`.
    pub total: Option<u64>,
}

impl ContentRange {
    pub fn parse(h: &str) -> Option<Self> {
        let h = h.trim();
        let unit = h.get(..5)?;
        if !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (range, total) = h[5..].trim().split_once('/')?;
        let (first, last) = range.split_once('-')?;
        let r = Self {
            first: first.trim().parse().ok()?,
            last: last.trim().parse().ok()?,
            total: match total.trim() {
                "*" => None,
                t => Some(t.parse().ok()?),
            },
        };
        (r.first <= r.last && r.total.is_none_or(|t| r.last < t)).then_some(r)
    }
}

/// The size of the whole file when a 206 goes on where the partial file
/// ends, or `None` when it does not fit it: it starts elsewhere, is of
/// another size or version, or does not say.
///
/// `bytes`, `total` (-1 for unknown) and `etag` are the partial file's.
/// Android only asks with `If-Match` and trusts the answer; a server that
/// ignores that header would give the end of another version.
pub fn continues(
    range: Option<&str>,
    etag_now: Option<&str>,
    bytes: u64,
    total: i64,
    etag: &str,
) -> Option<u64> {
    let r = ContentRange::parse(range?)?;
    if r.first != bytes || etag_now.is_some_and(|e| e.trim() != etag) {
        return None;
    }
    match (u64::try_from(total).ok(), r.total) {
        (Some(t), Some(now)) if t != now => None,
        (Some(t), _) => (r.last < t).then_some(t),
        (None, now) => now,
    }
}

/// Whether the end of the body will be known to be its end: with a length,
/// a chunked body or a connection the server closes after it
/// (`DownloadThread.transferData`).
pub fn finish_known(total: i64, transfer_encoding: Option<&str>, connection: Option<&str>) -> bool {
    let is = |h: Option<&str>, v: &str| h.is_some_and(|h| h.trim().eq_ignore_ascii_case(v));
    total >= 0 || is(connection, "close") || is(transfer_encoding, "chunked")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_wait_and_give_up_as_androids() {
        let data = status::HTTP_DATA_ERROR;
        // Without data: four more tries, then the error itself.
        let mut failed = 0;
        let mut seen = Vec::new();
        for _ in 0..5 {
            let (s, f) = after_failure(data, failed, false, false);
            seen.push((s, f));
            failed = f;
        }
        let w = status::WAITING_TO_RETRY;
        assert_eq!(seen, [(w, 1), (w, 2), (w, 3), (w, 4), (data, 5)]);
        // Data starts the count again.
        assert_eq!(after_failure(data, 4, true, true), (w, 1));
        // Data that cannot be checked cannot be joined.
        assert_eq!(
            after_failure(data, 0, true, false),
            (status::CANNOT_RESUME, 1)
        );
        for s in [500, 503, status::FILE_ERROR] {
            assert_eq!(after_failure(s, 0, false, false), (w, 1), "{s}");
        }
        for s in [
            404,
            412,
            502,
            504,
            status::CANNOT_RESUME,
            status::TOO_MANY_REDIRECTS,
            status::INSUFFICIENT_SPACE,
        ] {
            assert_eq!(after_failure(s, 2, true, true), (s, 2), "{s}");
        }
    }

    #[test]
    fn retry_after_is_kept_within_androids_bounds() {
        for (h, want) in [
            (None, 30),
            (Some("0"), 30),
            (Some("-5"), 30),
            (Some("31"), 31),
            (Some(" 120 "), 120),
            (Some("86401"), 86_400),
            (Some("99999999999"), 30),
            (Some("Wed, 23 Dec 2026 10:00:00 GMT"), 30),
        ] {
            assert_eq!(retry_after(h), want, "{h:?}");
        }
    }

    #[test]
    fn only_a_strong_etag_joins() {
        assert_eq!(strong_etag(Some(" \"a\" ")).as_deref(), Some("\"a\""));
        assert_eq!(strong_etag(Some("bare")).as_deref(), Some("bare"));
        for none in [None, Some(""), Some("W/\"a\""), Some("\"\u{5d0}\"")] {
            assert_eq!(strong_etag(none), None, "{none:?}");
        }
    }

    #[test]
    fn a_partial_answer_must_fit_the_file() {
        let e = "\"v1\"";
        let fits = |r: &str, now: Option<&str>, total: i64| continues(Some(r), now, 10, total, e);
        assert_eq!(fits("bytes 10-99/100", Some(e), 100), Some(100));
        assert_eq!(fits("bytes 10-99/100", None, 100), Some(100));
        assert_eq!(fits("bytes 10-99/*", Some(e), 100), Some(100));
        // The size was not known before.
        assert_eq!(fits("bytes 10-99/100", Some(e), -1), Some(100));
        assert_eq!(fits("bytes 10-99/*", Some(e), -1), None);
        // Another place, size or version.
        assert_eq!(fits("bytes 0-99/100", Some(e), 100), None);
        assert_eq!(fits("bytes 11-99/100", Some(e), 100), None);
        assert_eq!(fits("bytes 10-119/120", Some(e), 100), None);
        assert_eq!(fits("bytes 10-100/*", Some(e), 100), None);
        assert_eq!(fits("bytes 10-99/100", Some("\"v2\""), 100), None);
        assert_eq!(continues(None, Some(e), 10, 100, e), None);
        for bad in [
            "",
            "bytes",
            "bytes */100",
            "bytes 10-9/100",
            "bytes 10-100/100",
            "items 10-99/100",
            "bytes 10-99",
            "\u{5d0}\u{5d1}\u{5d2}",
        ] {
            assert_eq!(fits(bad, None, 100), None, "{bad:?}");
        }
    }

    #[test]
    fn a_body_needs_an_end() {
        assert!(finish_known(0, None, None));
        assert!(finish_known(-1, Some("Chunked"), None));
        assert!(finish_known(-1, None, Some("close")));
        assert!(!finish_known(-1, None, None));
        assert!(!finish_known(-1, Some("gzip"), Some("keep-alive")));
    }
}
