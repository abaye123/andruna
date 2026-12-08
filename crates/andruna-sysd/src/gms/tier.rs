//! The Google services tier (docs/spec/07-google-services.md, ADR 0182):
//! `system\google-tier.txt`,
//!
//! ```text
//! andruna-google-tier 2
//! <tier>
//! ```
//!
//! with the tier as `andruna_ipc::proto::google::tier` numbers it.
//!
//! microG is the default: no file (a fresh install, or an upgrade from a
//! version that never wrote one) is tier 1. Only the user's own choice on
//! the management app's Google page ([`super::GoogleServices::set_tier`])
//! writes the file, so only that choice turns microG off. A file of the
//! earlier format (`andruna-google-tier 1`), which sign-in and sign-out
//! wrote on their own, is not the user's choice and reads as the default;
//! so does a file that cannot be read. What tier 1 means for the microG
//! packages (shown to the framework, or hidden and stopped) is decided
//! where they are installed; it learns the changes through
//! [`super::GoogleServices::set_microg_listener`].

use std::io;
use std::path::{Path, PathBuf};

use andruna_ipc::proto::google::tier;

const HEADER: &str = "andruna-google-tier 2";

/// The tier when the user has not chosen one.
pub const DEFAULT: u8 = tier::MICROG;

fn file(system_dir: &Path) -> PathBuf {
    system_dir.join("google-tier.txt")
}

/// The tier the user chose, if a readable choice is kept in `system_dir`.
pub fn chosen(system_dir: &Path) -> Option<u8> {
    let text = std::fs::read_to_string(file(system_dir)).ok()?;
    let mut lines = text.lines().map(str::trim);
    if lines.next()? != HEADER {
        return None;
    }
    match lines.next()? {
        "0" => Some(tier::NONE),
        "1" => Some(tier::MICROG),
        _ => None,
    }
}

/// The tier kept in `system_dir`: the user's choice, else [`DEFAULT`].
pub fn get(system_dir: &Path) -> u8 {
    chosen(system_dir).unwrap_or(DEFAULT)
}

/// Keeps the user's choice `t` ([`tier::NONE`] or [`tier::MICROG`]).
pub fn set(system_dir: &Path, t: u8) -> io::Result<()> {
    if t != tier::NONE && t != tier::MICROG {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a tier: {t}"),
        ));
    }
    std::fs::create_dir_all(system_dir)?;
    let path = file(system_dir);
    let tmp = path.with_extension("txt.new");
    std::fs::write(&tmp, format!("{HEADER}\n{t}\n"))?;
    std::fs::rename(&tmp, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microg_is_the_default_and_only_a_kept_choice_turns_it_off() {
        let d = std::env::temp_dir().join(format!("andruna-tier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // A fresh install: no file.
        assert_eq!(get(&d), tier::MICROG);
        assert_eq!(chosen(&d), None);
        set(&d, tier::NONE).unwrap();
        assert_eq!(get(&d), tier::NONE);
        assert_eq!(chosen(&d), Some(tier::NONE));
        set(&d, tier::MICROG).unwrap();
        assert_eq!(get(&d), tier::MICROG);
        assert!(set(&d, 2).is_err());
        // Not the user's choice: the default.
        for text in [
            "something else\n0\n",
            "andruna-google-tier 2\n7\n",
            "andruna-google-tier 2\n",
            // Written by an earlier sign-out, not chosen by the user.
            "andruna-google-tier 1\n0\n",
        ] {
            std::fs::write(file(&d), text).unwrap();
            assert_eq!(get(&d), tier::MICROG, "{text:?}");
            assert_eq!(chosen(&d), None, "{text:?}");
        }
        std::fs::write(file(&d), "andruna-google-tier 2\r\n0\r\n").unwrap();
        assert_eq!(get(&d), tier::NONE);
        let _ = std::fs::remove_dir_all(&d);
    }
}
