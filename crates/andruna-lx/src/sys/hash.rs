//! SHA-256 from Windows.

use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

use crate::errno::{Errno, SysResult};

pub fn sha256(data: &[u8]) -> SysResult<[u8; 32]> {
    let mut out = [0u8; 32];
    // SAFETY: a pseudo handle of the system's algorithm, no key, and valid
    // buffers; the output has the digest's size.
    let st = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    if st.is_err() {
        return Err(Errno::from_ntstatus(st));
    }
    Ok(out)
}
