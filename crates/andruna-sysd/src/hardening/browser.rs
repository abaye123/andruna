//! Which processes are the installed WebView2 runtime's.
//!
//! They are known by the file they run: `<location>\<version>\msedgewebview2.exe`,
//! where Windows' registry names the location, as WebView2's loader finds it.
//! An app cannot write there (its AppContainer writes to its own folders
//! only), and a file of its own with the same name is not taken for it.

use std::path::{Path, PathBuf};

const FILE: &str = "msedgewebview2.exe";

/// The folders the runtime is installed in: for the PC, for the user. With
/// none, no process is taken for its.
pub struct Browser(Vec<PathBuf>);

impl Browser {
    pub fn installed() -> Self {
        Self::at(super::win::webview2_locations())
    }

    /// The runtime in `locations`; what is no full path is left out.
    pub fn at(locations: Vec<PathBuf>) -> Self {
        Self(locations.into_iter().filter(|l| l.is_absolute()).collect())
    }

    /// Whether `image`, the full path of a process's file as Windows names
    /// it, is one of the runtime's. An update leaves processes of the
    /// version before, so each version counts.
    pub fn is(&self, image: &Path) -> bool {
        let same = |a: &Path, b: &Path| {
            // Without a slash at the end, which the registry may have.
            let words = |p: &Path| -> Vec<String> {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                    .collect()
            };
            words(a) == words(b)
        };
        image
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(FILE))
            && image
                .parent()
                .and_then(Path::parent)
                .is_some_and(|location| self.0.iter().any(|l| same(l, location)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_installed_files_are_the_browsers() {
        let b = Browser::at(vec![
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\".into(),
            r"relative".into(),
        ]);
        for ok in [
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\1.2.3.4\msedgewebview2.exe",
            r"c:\program files (X86)\microsoft\EdgeWebView\application\1.2.3.5\MSEDGEWEBVIEW2.EXE",
        ] {
            assert!(b.is(Path::new(ok)), "{ok}");
        }
        for bad in [
            r"C:\apps\a.b\1.2.3.4\msedgewebview2.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\msedgewebview2.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\1.2.3.4\other.exe",
            r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\1\2\msedgewebview2.exe",
            r"D:\Program Files (x86)\Microsoft\EdgeWebView\Application\1.2.3.4\msedgewebview2.exe",
            r"relative\1.2.3.4\msedgewebview2.exe",
            r"msedgewebview2.exe",
            "",
        ] {
            assert!(!b.is(Path::new(bad)), "{bad}");
        }
        assert!(!Browser::at(vec![]).is(Path::new(r"C:\a\1\msedgewebview2.exe")));
    }
}
