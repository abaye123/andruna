//! The extended options of `android_dlopen_ext` (bionic's
//! `<android/dlext.h>`), with bionic's checks and messages (ADR 0198).

use crate::error::{Error, Result};
use crate::image::PAGE;

/// `ANDROID_DLEXT_*`.
pub mod flag {
    pub const RESERVED_ADDRESS: u64 = 0x1;
    pub const RESERVED_ADDRESS_HINT: u64 = 0x2;
    pub const WRITE_RELRO: u64 = 0x4;
    pub const USE_RELRO: u64 = 0x8;
    pub const USE_LIBRARY_FD: u64 = 0x10;
    pub const USE_LIBRARY_FD_OFFSET: u64 = 0x20;
    pub const FORCE_LOAD: u64 = 0x40;
    pub const USE_NAMESPACE: u64 = 0x200;
    pub const RESERVED_ADDRESS_RECURSIVE: u64 = 0x400;
    pub const VALID: u64 = RESERVED_ADDRESS
        | RESERVED_ADDRESS_HINT
        | WRITE_RELRO
        | USE_RELRO
        | USE_LIBRARY_FD
        | USE_LIBRARY_FD_OFFSET
        | FORCE_LOAD
        | USE_NAMESPACE
        | RESERVED_ADDRESS_RECURSIVE;
}

/// bionic's `android_dlextinfo` (LP64).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AndroidDlextinfo {
    pub flags: u64,
    pub reserved_addr: u64,
    pub reserved_size: u64,
    pub relro_fd: i32,
    pub library_fd: i32,
    pub library_fd_offset: i64,
    pub library_namespace: u64,
}

const _: () = {
    assert!(size_of::<AndroidDlextinfo>() == 48);
    assert!(core::mem::offset_of!(AndroidDlextinfo, reserved_addr) == 8);
    assert!(core::mem::offset_of!(AndroidDlextinfo, reserved_size) == 16);
    assert!(core::mem::offset_of!(AndroidDlextinfo, relro_fd) == 24);
    assert!(core::mem::offset_of!(AndroidDlextinfo, library_fd) == 28);
    assert!(core::mem::offset_of!(AndroidDlextinfo, library_fd_offset) == 32);
    assert!(core::mem::offset_of!(AndroidDlextinfo, library_namespace) == 40);
};

/// Address space the caller reserved for the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reserved {
    pub addr: u64,
    pub size: u64,
    /// Fail when the library does not fit (`ANDROID_DLEXT_RESERVED_ADDRESS`)
    /// instead of mapping it elsewhere (`.._HINT`).
    pub mandatory: bool,
}

impl Reserved {
    /// Takes `span` bytes for `name` from the start of the reservation;
    /// `None`: it does not fit and may be mapped elsewhere.
    pub fn take(&mut self, span: u64, name: &str) -> Result<Option<u64>> {
        if span > self.size {
            if self.mandatory {
                return Err(Error::new(format!(
                    "reserved address space {} smaller than {span} bytes needed for \"{name}\"",
                    self.size
                )));
            }
            return Ok(None);
        }
        let at = self.addr;
        self.addr += span;
        self.size -= span;
        Ok(Some(at))
    }
}

/// A file that holds or receives the relocated RELRO pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Relro {
    pub fd: i32,
    pub write: bool,
}

/// What a load does differently from a plain `dlopen`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtInfo {
    pub reserved: Option<Reserved>,
    /// The reservation and the RELRO file serve the dependencies too, not
    /// only the library named.
    pub recursive: bool,
    pub relro: Option<Relro>,
    /// The library's file, open in the caller, and where it starts.
    pub library: Option<(i32, i64)>,
    /// Load again even when the file is loaded already.
    pub force_load: bool,
}

impl ExtInfo {
    /// Checks and decodes the guest's structure (the namespace is the
    /// caller's to resolve).
    pub fn parse(x: &AndroidDlextinfo) -> Result<Self> {
        use flag::*;
        let f = x.flags;
        if f & !VALID != 0 {
            return Err(Error::new(format!(
                "invalid extended flags to android_dlopen_ext: {f:#x}"
            )));
        }
        if f & USE_LIBRARY_FD == 0 && f & USE_LIBRARY_FD_OFFSET != 0 {
            return Err(Error::new(format!(
                "invalid extended flag combination (ANDROID_DLEXT_USE_LIBRARY_FD_OFFSET without \
                 ANDROID_DLEXT_USE_LIBRARY_FD): {f:#x}"
            )));
        }
        if f & USE_NAMESPACE != 0 && x.library_namespace == 0 {
            return Err(Error::new(
                "ANDROID_DLEXT_USE_NAMESPACE is set but extinfo->library_namespace is null",
            ));
        }
        Ok(ExtInfo {
            reserved: (f & (RESERVED_ADDRESS | RESERVED_ADDRESS_HINT) != 0).then_some(Reserved {
                addr: x.reserved_addr,
                size: x.reserved_size,
                mandatory: f & RESERVED_ADDRESS != 0,
            }),
            recursive: f & RESERVED_ADDRESS_RECURSIVE != 0,
            relro: (f & (WRITE_RELRO | USE_RELRO) != 0).then_some(Relro {
                fd: x.relro_fd,
                write: f & WRITE_RELRO != 0,
            }),
            library: (f & USE_LIBRARY_FD != 0).then_some((
                x.library_fd,
                if f & USE_LIBRARY_FD_OFFSET != 0 {
                    x.library_fd_offset
                } else {
                    0
                },
            )),
            force_load: f & FORCE_LOAD != 0,
        })
    }
}

/// Checks where the library starts in a file of `size` bytes.
pub fn check_offset(name: &str, off: i64, size: u64) -> Result<u64> {
    let bad = |why: String| {
        Err(Error::new(format!(
            "file offset for the library \"{name}\" {why}"
        )))
    };
    if off % PAGE as i64 != 0 {
        return bad(format!("is not page-aligned: {off}"));
    }
    if off < 0 {
        return bad(format!("is negative: {off}"));
    }
    if off as u64 >= size {
        return bad(format!(">= file size: {off} >= {size}"));
    }
    Ok(off as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(flags: u64) -> AndroidDlextinfo {
        AndroidDlextinfo {
            flags,
            reserved_addr: 0x7000_0000,
            reserved_size: 0x5000,
            relro_fd: 7,
            library_fd: 8,
            library_fd_offset: 0x4000,
            library_namespace: 0,
        }
    }

    #[test]
    fn flags_are_checked_as_bionic_checks_them() {
        let e = |f| ExtInfo::parse(&info(f)).unwrap_err().to_string();
        assert!(e(0x80).contains("invalid extended flags to android_dlopen_ext: 0x80"));
        assert!(e(0x20).contains("invalid extended flag combination"));
        assert!(e(0x200).contains("library_namespace is null"));
        assert_eq!(ExtInfo::parse(&info(0)).unwrap(), ExtInfo::default());
    }

    #[test]
    fn options_are_decoded() {
        let x = ExtInfo::parse(&info(0x1 | 0x4 | 0x10)).unwrap();
        assert!(x.reserved.unwrap().mandatory);
        assert_eq!(x.relro, Some(Relro { fd: 7, write: true }));
        assert_eq!(x.library, Some((8, 0)));
        let x = ExtInfo::parse(&info(0x2 | 0x8 | 0x30 | 0x40 | 0x400)).unwrap();
        assert!(!x.reserved.unwrap().mandatory);
        assert!(!x.relro.unwrap().write);
        assert_eq!(x.library, Some((8, 0x4000)));
        assert!(x.force_load && x.recursive);
    }

    #[test]
    fn a_reservation_is_used_up() {
        let mut r = ExtInfo::parse(&info(1)).unwrap().reserved.unwrap();
        assert_eq!(r.take(0x3000, "a").unwrap(), Some(0x7000_0000));
        assert_eq!(r.take(0x2000, "b").unwrap(), Some(0x7000_3000));
        assert!(
            r.take(0x1000, "c")
                .unwrap_err()
                .to_string()
                .contains("reserved address space 0 smaller than 4096 bytes needed for \"c\"")
        );
        r.mandatory = false;
        assert_eq!(r.take(0x1000, "c").unwrap(), None);
    }

    #[test]
    fn offsets_are_checked() {
        assert_eq!(check_offset("l", 0x2000, 0x3000).unwrap(), 0x2000);
        for (off, why) in [
            (1, "page-aligned"),
            (-4096, "negative"),
            (0x3000, ">= file"),
        ] {
            let e = check_offset("l", off, 0x3000).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
    }
}
