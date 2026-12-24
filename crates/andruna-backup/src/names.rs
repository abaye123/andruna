//! The names a backup may contain.
//!
//! A backup file is untrusted input: whoever knows its password can write
//! one. Every name in it must be one that Windows takes literally, so that
//! a path made of them stays below the directory it is joined to. The
//! guest's files have only such names (andruna-lx escapes the others), so
//! nothing an app can have is lost.

/// The longest path below a root, in names, and the longest path in bytes.
pub const MAX_DEPTH: usize = 64;
pub const MAX_PATH: usize = 16 * 1024;
/// The longest name NTFS has, in UTF-16 units.
const MAX_NAME: usize = 255;

/// Whether Windows takes `name` for a device, in any directory and with any
/// extension.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut rest = match upper.strip_prefix("COM").or(upper.strip_prefix("LPT")) {
        Some(r) => r.chars(),
        None => return false,
    };
    // The digits, and superscript one, two and three.
    matches!(
        (rest.next(), rest.next()),
        (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None)
    )
}

/// Whether `name` is one a file or directory in a backup can have.
pub fn is_safe(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        && name.encode_utf16().count() <= MAX_NAME
        && !is_device(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_leave_the_directory_or_are_changed_are_refused() {
        for bad in [
            "",
            ".",
            "..",
            "...",
            "a.",
            "a ",
            " ",
            "a/b",
            "a\\b",
            "/",
            "C:",
            "a:b",
            "a:$DATA",
            "a\0b",
            "a\nb",
            "a*",
            "a?",
            "a|b",
            "a<b",
            "a>b",
            "a\"b",
            "con",
            "CON",
            "con.txt",
            "NUL .txt",
            "aux",
            "prn.a.b",
            "com1",
            "LPT9.x",
            "COM\u{b9}",
            "lpt\u{b3}.y",
            "conin$",
            "CONOUT$",
        ] {
            assert!(!is_safe(bad), "{bad:?}");
        }
        assert!(!is_safe(&"a".repeat(256)));
        for good in [
            "a",
            ".hidden",
            "a.b",
            "a b",
            "com",
            "COM10",
            "console",
            "\u{5d0}.db",
            "a\u{f03a}b",
            "x-journal",
            "con_",
            "LPTx",
        ] {
            assert!(is_safe(good), "{good:?}");
        }
        assert!(is_safe(&"a".repeat(255)));
    }
}
