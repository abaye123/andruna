//! Pages printed to a PDF for the Java side (ADR 0242).
//!
//! The UI thread puts the finished PDF here under the request's token; the
//! Java side reads it piece by piece ([`read`]) until its end.

use std::collections::HashMap;
use std::sync::Mutex;

/// The most a page's PDF may have.
pub const LIMIT: usize = 256 << 20;
/// The bytes [`read`] gives at a time.
const PIECE: usize = 1 << 20;

/// A PDF, with how many of its bytes were read.
type Pdf = (Vec<u8>, usize);

/// The PDFs not read to their end, by token.
static READY: Mutex<Option<HashMap<u64, Pdf>>> = Mutex::new(None);

/// Keeps `pdf` for the request `token`.
pub fn put(token: u64, pdf: Vec<u8>) {
    let mut g = READY.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_default().insert(token, (pdf, 0));
}

/// The next bytes of the PDF of `token`; `None` at its end, when it is
/// forgotten. `drop` forgets it now.
pub fn read(token: u64, drop: bool) -> Option<Vec<u8>> {
    let mut g = READY.lock().unwrap_or_else(|e| e.into_inner());
    let all = g.as_mut()?;
    let (pdf, at) = all.get_mut(&token)?;
    if drop || *at == pdf.len() {
        all.remove(&token);
        return None;
    }
    let end = pdf.len().min(*at + PIECE);
    let piece = pdf[*at..end].to_vec();
    *at = end;
    Some(piece)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_is_read_once_in_pieces() {
        let pdf: Vec<u8> = (0..PIECE * 2 + 7).map(|i| (i % 251) as u8).collect();
        put(u64::MAX, pdf.clone());
        put(u64::MAX - 1, vec![1]);
        let mut got = Vec::new();
        let mut pieces = 0;
        while let Some(p) = read(u64::MAX, false) {
            got.extend(p);
            pieces += 1;
        }
        assert_eq!((pieces, got == pdf), (3, true));
        assert_eq!(read(u64::MAX, false), None);
        assert_eq!(read(u64::MAX - 1, true), None);
        assert_eq!(read(u64::MAX - 1, false), None);
    }
}
