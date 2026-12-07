//! The Google services tier the user's actions chose
//! (docs/spec/07-google-services.md): `system\google-tier.txt`,
//!
//! ```text
//! andruna-google-tier 1
//! <tier>
//! ```
//!
//! with the tier as `andruna_ipc::proto::google::tier` numbers it. No file,
//! or one that cannot be read: tier 0, nothing runs. Sign-in sets tier 1,
//! sign-out sets tier 0 ([`super::GoogleServices`]). What tier 1 means for
//! the microG package (enabled, its components on) is decided where the
//! package is installed; it learns the changes through
//! [`super::GoogleServices::set_microg_listener`].

use std::io;
use std::path::{Path, PathBuf};

use andruna_ipc::proto::google::tier;

const HEADER: &str = "andruna-google-tier 1";

fn file(system_dir: &Path) -> PathBuf {
    system_dir.join("google-tier.txt")
}

/// The tier kept in `system_dir`.
pub fn get(system_dir: &Path) -> u8 {
    let Ok(text) = std::fs::read_to_string(file(system_dir)) else {
        return tier::NONE;
    };
    let mut lines = text.lines().map(str::trim);
    if lines.next() != Some(HEADER) {
        return tier::NONE;
    }
    match lines.next() {
        Some("1") => tier::MICROG,
        _ => tier::NONE,
    }
}

/// Keeps `t` ([`tier::NONE`] or [`tier::MICROG`]).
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
    fn the_tier_is_kept_and_defaults_to_none() {
        let d = std::env::temp_dir().join(format!("andruna-tier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(get(&d), tier::NONE);
        set(&d, tier::MICROG).unwrap();
        assert_eq!(get(&d), tier::MICROG);
        set(&d, tier::NONE).unwrap();
        assert_eq!(get(&d), tier::NONE);
        assert!(set(&d, 2).is_err());
        std::fs::write(file(&d), "something else\n1\n").unwrap();
        assert_eq!(get(&d), tier::NONE);
        let _ = std::fs::remove_dir_all(&d);
    }
}
