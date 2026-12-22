//! `fetch-microg`: microG's release files, pinned in `microg.json` (ADR
//! 0178).
//!
//! Each file is downloaded once from the release address the pin names
//! into `.cache/microg/<version>/`, checked against its pinned size and
//! SHA-256, and copied into the output folder (default `out/microg`),
//! which the installer stages as the install folder's `microg\`. A file
//! whose digest differs is refused and deleted. Nothing is fetched from
//! anywhere else and nothing goes into the repository.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::util::{self, Error, Result};

#[derive(Debug, Deserialize)]
pub struct Pin {
    pub version: String,
    pub release: String,
    pub signer: String,
    pub packages: Vec<Pinned>,
}

#[derive(Debug, Deserialize)]
pub struct Pinned {
    pub name: String,
    pub file: String,
    pub version_code: u64,
    pub sha256: String,
    pub size: u64,
}

fn is_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Reads and checks the pin.
pub fn parse(text: &str) -> Result<Pin> {
    let pin: Pin = match serde_json::from_str(text) {
        Ok(p) => p,
        Err(e) => return Err(Error::msg(format!("microg.json: {e}"))),
    };
    let bad = |m: String| Err(Error::msg(format!("microg.json: {m}")));
    if !pin.release.starts_with("https://github.com/microg/") || !pin.release.ends_with('/') {
        return bad(format!(
            "release `{}` is not a microG release address",
            pin.release
        ));
    }
    if !is_hex(&pin.signer) {
        return bad("signer is not 64 lowercase hex digits".into());
    }
    if pin.packages.is_empty() {
        return bad("no packages".into());
    }
    for p in &pin.packages {
        if !is_hex(&p.sha256) {
            return bad(format!("{}: sha256 is not 64 lowercase hex digits", p.name));
        }
        if p.file != format!("{}-{}.apk", p.name, p.version_code) {
            return bad(format!("{}: file `{}` does not name it", p.name, p.file));
        }
        if p.size == 0 {
            return bad(format!("{}: size 0", p.name));
        }
    }
    Ok(pin)
}

/// The pin in the repository.
pub fn read() -> Result<Pin> {
    let path = util::repo_root().join("microg.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| Error::msg(format!("{}: {e}", path.display())))?;
    parse(&text)
}

fn verified(path: &Path, p: &Pinned) -> Result<bool> {
    if std::fs::metadata(path).map(|m| m.len()).ok() != Some(p.size) {
        return Ok(false);
    }
    Ok(util::sha256_file(path)? == p.sha256)
}

fn download(url: &str, to: &Path) -> bool {
    let curl = if cfg!(windows) { "curl.exe" } else { "curl" };
    Command::new(curl)
        .args(["-fsSL", "--retry", "3", "--max-time", "900", "-o"])
        .arg(to)
        .arg(url)
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Fetches the pinned files into `out` (default `out/microg`).
pub fn fetch(out: Option<PathBuf>) -> Result<()> {
    let pin = read()?;
    let root = util::repo_root();
    let cache = root.join(".cache").join("microg").join(&pin.version);
    let out = out.unwrap_or_else(|| root.join("out").join("microg"));
    std::fs::create_dir_all(&cache)?;
    std::fs::create_dir_all(&out)?;
    for p in &pin.packages {
        let cached = cache.join(&p.file);
        if verified(&cached, p)? {
            println!("{}: cached, SHA-256 verified", p.file);
        } else {
            let url = format!("{}{}", pin.release, p.file);
            let part = cache.join(format!("{}.part", p.file));
            let _ = std::fs::remove_file(&part);
            println!("{}: downloading {url}", p.file);
            if !download(&url, &part) {
                let _ = std::fs::remove_file(&part);
                return Err(Error::msg(format!("{url}: download failed")));
            }
            if !verified(&part, p)? {
                let got = util::sha256_file(&part)?;
                let _ = std::fs::remove_file(&part);
                return Err(Error::msg(format!(
                    "{url}: SHA-256 {got}, the pin says {}; refused",
                    p.sha256
                )));
            }
            let _ = std::fs::remove_file(&cached);
            std::fs::rename(&part, &cached)?;
            println!("{}: SHA-256 verified", p.file);
        }
        let dst = out.join(&p.file);
        if !verified(&dst, p)? {
            std::fs::copy(&cached, &dst)?;
        }
    }
    // Files of another version left in the output folder would be
    // installed by nobody, but would ship.
    for e in std::fs::read_dir(&out)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !pin.packages.iter().any(|p| p.file == name) {
            std::fs::remove_file(e.path())?;
        }
    }
    println!("microG {} in {}", pin.version, out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repository_pin_is_valid() {
        let pin = read().unwrap();
        assert!(pin.release.ends_with(&format!("v{}/", pin.version)));
        let names: Vec<&str> = pin.packages.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"com.google.android.gms"));
    }

    #[test]
    fn a_bad_pin_is_refused() {
        let good = std::fs::read_to_string(util::repo_root().join("microg.json")).unwrap();
        // A digit that is none, whatever the pinned digest starts with.
        let digit = |field: &str| {
            let from = format!("\"{field}\": \"");
            let at = good.find(&from).expect(field) + from.len();
            (good[..=at].to_string(), format!("{}X", &good[..at]))
        };
        let text = |a: &str, b: &str| (a.to_string(), b.to_string());
        for (from, to) in [
            text("https://github.com/microg/", "https://example.com/"),
            digit("sha256"),
            digit("signer"),
            text(".apk\"", ".zip\""),
        ] {
            let bad = good.replacen(&from, &to, 1);
            assert_ne!(bad, good, "{from}");
            assert!(parse(&bad).is_err(), "{from} -> {to}");
        }
    }
}
