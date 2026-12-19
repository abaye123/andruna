//! Package directories, as the supervisor sees them.
//!
//! The installed packages are the records of andruna-pkg's database
//! (`system\packages.json`, served by [`crate::pkg`]). The supervisor checks
//! the install directory `app\<package>\`
//! ([file layout](../../docs/spec/02-architecture.md#data-on-disk)) before
//! starting a host: andruna-pkg creates it with the record and removes it
//! with the record, so both agree outside an install in progress.

use std::fs;
use std::io;
use std::path::Path;

use andruna_ipc::is_valid_package_name;

/// Names of the installed packages, sorted. A missing `app` directory
/// means no packages. Entries that are not directories or not valid
/// package names are ignored.
pub fn installed(app_dir: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(app_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str()
            && is_installed(app_dir, name)
        {
            out.push(name.to_string());
        }
    }
    out.sort();
    Ok(out)
}

/// Whether `package` (already validated) is installed.
pub fn is_installed(app_dir: &Path, package: &str) -> bool {
    // An uninstalled package whose files another program still held
    // leaves its directory, marked, until they can go.
    is_valid_package_name(package)
        && app_dir.join(package).is_dir()
        && !app_dir
            .join(package)
            .join(andruna_pkg::store::REMOVED_MARKER)
            .exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_valid_package_directories() {
        let dir = std::env::temp_dir().join(format!("andruna-pkg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(installed(&dir).unwrap(), Vec::<String>::new());
        fs::create_dir_all(dir.join("org.example.b")).unwrap();
        fs::create_dir_all(dir.join("com.example.a")).unwrap();
        fs::create_dir_all(dir.join("not a package")).unwrap();
        fs::write(dir.join("com.example.file"), b"").unwrap();
        assert_eq!(
            installed(&dir).unwrap(),
            vec!["com.example.a".to_string(), "org.example.b".to_string()]
        );
        assert!(is_installed(&dir, "com.example.a"));
        assert!(!is_installed(&dir, "com.example.file"));
        assert!(!is_installed(&dir, "com.example.missing"));
        // An uninstall another program held up is not installed.
        fs::create_dir_all(dir.join("com.example.removed")).unwrap();
        fs::write(
            dir.join("com.example.removed")
                .join(andruna_pkg::store::REMOVED_MARKER),
            b"",
        )
        .unwrap();
        assert!(!is_installed(&dir, "com.example.removed"));
        assert!(
            !installed(&dir)
                .unwrap()
                .contains(&"com.example.removed".to_string())
        );
        assert!(!is_installed(&dir, ".."));
        fs::remove_dir_all(&dir).unwrap();
    }
}
