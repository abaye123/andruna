//! `fetch-nasm`: the pinned NASM, which assembles the AV1 decoder's x64
//! code (`andruna-app/video-asm`, ADR 0257). A build tool; it is not shipped.
//!
//! Downloaded once from nasm.us into `.cache/nasm-<version>/` and checked
//! against its pinned SHA-256; `ANDRUNA_NASM` names another `nasm.exe`.

use std::path::PathBuf;
use std::process::Command;

use crate::util::{self, Error, Result};

const VERSION: &str = "3.02";
const SHA256: &str = "161d0bfaff53c2f9e9f3e69fd0672323ebabafd1268976a5cec11be92a19aee7";

/// `nasm.exe`, fetched when it is not there yet.
pub fn ensure() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("ANDRUNA_NASM").map(PathBuf::from) {
        return if p.is_file() {
            Ok(p)
        } else {
            Err(Error::msg(format!(
                "ANDRUNA_NASM: {} does not exist",
                p.display()
            )))
        };
    }
    let dir = util::repo_root()
        .join(".cache")
        .join(format!("nasm-{VERSION}"));
    let exe = dir.join(format!("nasm-{VERSION}")).join("nasm.exe");
    if exe.is_file() {
        return Ok(exe);
    }
    std::fs::create_dir_all(&dir)?;
    let zip = dir.join(format!("nasm-{VERSION}-win64.zip"));
    let url = format!(
        "https://www.nasm.us/pub/nasm/releasebuilds/{VERSION}/win64/nasm-{VERSION}-win64.zip"
    );
    println!("downloading {url}");
    util::run(
        Command::new("curl.exe")
            .args(["-fsSL", "--retry", "3", "--max-time", "300", "-o"])
            .arg(&zip)
            .arg(&url),
    )?;
    let got = util::sha256_file(&zip)?;
    if got != SHA256 {
        let _ = std::fs::remove_file(&zip);
        return Err(Error::msg(format!(
            "checksum mismatch for {url}: expected {SHA256}, got {got}"
        )));
    }
    // Windows' own tar, which extracts zip archives.
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    util::run(
        Command::new(PathBuf::from(root).join("System32").join("tar.exe"))
            .arg("-xf")
            .arg(&zip)
            .arg("-C")
            .arg(&dir),
    )?;
    if exe.is_file() {
        Ok(exe)
    } else {
        Err(Error::msg(format!(
            "{} is not in the archive",
            exe.display()
        )))
    }
}

/// `cargo xtask fetch-nasm`: fetches it and, in GitHub Actions, names it to
/// the later steps (`NASM`, which the decoder's build script reads).
pub fn fetch() -> Result<()> {
    let exe = ensure()?;
    println!("{}", exe.display());
    if let Some(f) = std::env::var_os("GITHUB_ENV") {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(f)?;
        writeln!(f, "NASM={}", exe.display())?;
    }
    Ok(())
}
