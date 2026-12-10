//! Reading an APK set: each APK parsed and verified, the set checked to be
//! one package, splits and ABI selected.
//!
//! Rules applied, as Android's installer applies them:
//!
//! - `AndroidManifest.xml` must parse; the package name must be valid.
//! - From target SDK 30, `resources.arsc` must be stored uncompressed and
//!   4-byte aligned, and the APK must be signed with scheme v2 or later.
//! - With `extractNativeLibs="false"`, native libraries must be stored
//!   uncompressed and page (4096) aligned.
//! - `minSdkVersion` above the platform's API level is refused.
//! - A set has exactly one base APK; every split has the base's package
//!   name, version code and signers, and a unique split name.
//! - A base APK that cannot run without splits (`isSplitRequired`, the
//!   `com.android.vending.splits.required` meta-data, or
//!   `requiredSplitTypes`) is refused without them, as is a set whose
//!   splits do not provide every required split type
//!   (`INSTALL_FAILED_MISSING_SPLIT`).
//!
//! ABI policy (ADR 0028, proposed): Andruna runs 64-bit code only. On x64
//! PCs `x86_64` is preferred and `arm64-v8a` is accepted (translated, phase
//! 5); on ARM64 PCs only `arm64-v8a`. A package whose native code is only
//! for other ABIs (`armeabi-v7a`, `x86`, ...) is refused (P-14).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::arsc::{Preferences, ResTable};
use crate::axml::Value;
use crate::error::{Code, Error, Result};
use crate::manifest::{self, Manifest, ResString};
use crate::protection::DeclaredPermission;
use crate::sig::{self, Scheme, SigningDetails, VerifyOptions};
use crate::sys::MappedFile;
use crate::zip::{self, Archive};

/// Largest `AndroidManifest.xml` or `resources.arsc` read (bytes).
const MAX_META: u64 = 64 << 20;

/// One parsed and verified APK.
#[derive(Clone, Debug)]
pub struct ParsedApk {
    pub path: PathBuf,
    pub manifest: Manifest,
    pub signing: SigningDetails,
    /// ABIs with libraries under `lib/<abi>/`, sorted.
    pub abis: Vec<String>,
    pub size: u64,
}

/// The ABIs this PC can run, most preferred first.
pub fn supported_abis() -> Vec<String> {
    if cfg!(target_arch = "aarch64") {
        vec!["arm64-v8a".into()]
    } else {
        vec!["x86_64".into(), "arm64-v8a".into()]
    }
}

/// The instruction set directory of an ABI under the app's
/// `nativeLibraryRootDir` (`lib/arm64` for `arm64-v8a`), as Android's
/// package manager names it (`VMRuntime.getInstructionSet`).
pub fn instruction_set(abi: &str) -> &str {
    match abi {
        "arm64-v8a" => "arm64",
        "armeabi" | "armeabi-v7a" => "arm",
        other => other,
    }
}

fn native_abis(apk: &Archive<'_>) -> Vec<String> {
    let mut set = BTreeSet::new();
    for e in apk.entries() {
        if let Some(rest) = e.name.strip_prefix("lib/")
            && let Some((abi, file)) = rest.split_once('/')
            && !file.contains('/')
            && file.ends_with(".so")
        {
            set.insert(abi.to_string());
        }
    }
    set.into_iter().collect()
}

/// The manifest of the APK at `path`, without the other checks of
/// [`parse_file`] (for an APK already installed).
pub fn manifest_of(path: &Path) -> Result<manifest::Manifest> {
    let bytes = MappedFile::open(path)
        .map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
    let apk = Archive::parse(&bytes)?;
    let entry = apk
        .find("AndroidManifest.xml")
        .ok_or_else(|| Error::new(Code::InvalidManifest, "the APK has no AndroidManifest.xml"))?;
    manifest::parse(&apk.read_limited(entry, MAX_META)?)
}

/// The permissions the base APK at `path` declares, with the certificates
/// its `knownCerts` list. A name declared twice counts once, as the first.
pub fn declared_permissions(path: &Path) -> Result<Vec<DeclaredPermission>> {
    let bytes = MappedFile::open(path)
        .map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
    let apk = Archive::parse(&bytes)?;
    let entry = apk
        .find("AndroidManifest.xml")
        .ok_or_else(|| Error::new(Code::InvalidManifest, "the APK has no AndroidManifest.xml"))?;
    let m = manifest::parse(&apk.read_limited(entry, MAX_META)?)?;
    let by_resource = |d: &manifest::PermissionDeclaration| {
        matches!(d.known_certs, Some(manifest::ResString::Resource(_)))
    };
    let table = match apk.find("resources.arsc") {
        Some(e) if m.declared.iter().any(by_resource) => Some(ResTable::parse(&apk.read(e)?)?),
        _ => None,
    };
    let mut out: Vec<DeclaredPermission> = Vec::new();
    for d in m.declared {
        if out.iter().any(|o| o.name == d.name) {
            continue;
        }
        let known_certs = match (&d.known_certs, &table) {
            (Some(manifest::ResString::Literal(s)), _) => vec![s.to_ascii_lowercase()],
            (Some(manifest::ResString::Resource(id)), Some(t)) => strings(t, *id),
            _ => Vec::new(),
        };
        out.push(DeclaredPermission {
            name: d.name,
            level: d.level,
            known_certs,
        });
    }
    Ok(out)
}

/// The strings of the string or string array resource `id`, in lowercase.
fn strings(table: &ResTable, id: u32) -> Vec<String> {
    let prefs = Preferences::for_locale("en");
    let text = |v: &Value| match v {
        Value::Reference(r) => match table.resolve(*r, &prefs)?.value {
            Value::String(s) => Some(s),
            _ => None,
        },
        v => v.as_str().map(str::to_string),
    };
    match table.bag(id, &prefs) {
        Some(b) => b.items.iter().filter_map(|(_, v)| text(v)).collect(),
        None => text(&Value::Reference(id)).into_iter().collect::<Vec<_>>(),
    }
    .into_iter()
    .map(|s| s.to_ascii_lowercase())
    .collect()
}

/// Parses and verifies one APK held in memory.
pub fn parse_bytes(path: &Path, bytes: &[u8]) -> Result<ParsedApk> {
    let ctx = |e: Error| {
        e.context(
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    };
    let apk = Archive::parse(bytes).map_err(ctx)?;
    let entry = apk.find("AndroidManifest.xml").ok_or_else(|| {
        ctx(Error::new(
            Code::InvalidManifest,
            "the APK has no AndroidManifest.xml",
        ))
    })?;
    let m = manifest::parse(&apk.read_limited(entry, MAX_META).map_err(ctx)?).map_err(ctx)?;
    if m.target_sdk >= 30
        && let Some(r) = apk.find("resources.arsc")
        && (r.method != zip::STORED || r.data_offset % 4 != 0)
    {
        return Err(ctx(Error::new(
            Code::Alignment,
            "apps that target API 30 or later must store resources.arsc uncompressed and 4-byte aligned",
        )));
    }
    if !m.extract_native_libs {
        for e in apk.entries() {
            if e.name.starts_with("lib/")
                && e.name.ends_with(".so")
                && (e.method != zip::STORED || e.data_offset % 4096 != 0)
            {
                return Err(ctx(Error::new(
                    Code::Alignment,
                    format!(
                        "`{}` must be stored uncompressed and page aligned (extractNativeLibs is false)",
                        e.name
                    ),
                )));
            }
        }
    }
    let signing = sig::verify(&apk, VerifyOptions::default()).map_err(ctx)?;
    if m.target_sdk >= 30 && signing.scheme == Scheme::V1 {
        return Err(ctx(Error::new(
            Code::InvalidSignature,
            "apps that target API 30 or later must be signed with APK Signature Scheme v2 or later",
        )));
    }
    Ok(ParsedApk {
        path: path.to_path_buf(),
        abis: native_abis(&apk),
        manifest: m,
        signing,
        size: bytes.len() as u64,
    })
}

/// Maps, parses and verifies one APK file.
pub fn parse_file(path: &Path) -> Result<ParsedApk> {
    let map = MappedFile::open(path)
        .map_err(|e| Error::new(Code::Io, format!("{}: {e}", path.display())))?;
    parse_bytes(path, &map)
}

/// A verified set: one base and its splits.
#[derive(Clone, Debug)]
pub struct ApkSet {
    pub base: ParsedApk,
    pub splits: Vec<ParsedApk>,
    /// The ABI whose native libraries are installed; `None` without native
    /// code.
    pub abi: Option<String>,
}

impl ApkSet {
    pub fn package(&self) -> &str {
        &self.base.manifest.package
    }

    pub fn all(&self) -> impl Iterator<Item = &ParsedApk> {
        std::iter::once(&self.base).chain(self.splits.iter())
    }

    /// Native ABIs across the set, sorted.
    pub fn abis(&self) -> Vec<String> {
        let mut v: Vec<String> = self.all().flat_map(|a| a.abis.iter().cloned()).collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn size(&self) -> u64 {
        self.all().map(|a| a.size).sum()
    }
}

/// The ABI a config split is for (`config.arm64_v8a` -> `arm64-v8a`; a
/// feature module's `feature.config.x86_64` -> `x86_64`).
pub fn split_abi(name: &str) -> Option<String> {
    let rest = match name.strip_prefix("config.") {
        Some(r) => r,
        None => name.rsplit_once(".config.")?.1,
    };
    let abi = rest.replace('_', "-");
    let known = [
        "arm64-v8a",
        "armeabi-v7a",
        "armeabi",
        "x86",
        "x86-64",
        "mips",
        "mips64",
        "riscv64",
    ];
    known
        .contains(&abi.as_str())
        .then(|| abi.replace("x86-64", "x86_64"))
}

/// Checks that `apks` form one package (the way Android's installer
/// checks the APKs of one session), drops config splits for other ABIs,
/// and selects the ABI.
///
/// Density and language splits are all kept (ADR 0149): a window moves
/// between monitors of different densities, and the user or the app
/// changes the language, without a reinstall; Android picks among the
/// installed splits' resources at run time.
pub fn assemble(apks: Vec<ParsedApk>, supported: &[String]) -> Result<ApkSet> {
    let packages: BTreeSet<&str> = apks.iter().map(|a| a.manifest.package.as_str()).collect();
    if packages.len() > 1 {
        return Err(Error::new(
            Code::MixedPackages,
            format!(
                "the files are parts of different apps: {}",
                packages.into_iter().collect::<Vec<_>>().join(", ")
            ),
        ));
    }
    let mut bases = apks.iter().filter(|a| a.manifest.split.is_none());
    let base = bases
        .next()
        .ok_or_else(|| {
            Error::new(
                Code::MissingBase,
                "the files are splits only; the app's base APK is missing",
            )
        })?
        .clone();
    if bases.next().is_some() {
        return Err(Error::new(
            Code::InvalidSplits,
            "the set has more than one base APK",
        ));
    }
    let mut splits: Vec<ParsedApk> = Vec::new();
    for a in apks.into_iter().filter(|a| a.manifest.split.is_some()) {
        let name = a.manifest.split.clone().unwrap_or_default();
        if a.signing.signers != base.signing.signers {
            return Err(Error::new(
                Code::MixedSigners,
                format!("split `{name}` is signed by another key than the base APK"),
            ));
        }
        if a.manifest.version_code != base.manifest.version_code {
            return Err(Error::new(
                Code::InvalidSplits,
                format!(
                    "split `{name}` has version code {}, the base APK {}",
                    a.manifest.version_code, base.manifest.version_code
                ),
            ));
        }
        if splits.iter().any(|s| s.manifest.split == a.manifest.split) {
            return Err(Error::new(
                Code::InvalidSplits,
                format!("split `{name}` is given twice"),
            ));
        }
        splits.push(a);
    }
    missing_splits(&base, &splits)?;
    if base.manifest.min_sdk > crate::PLATFORM_SDK {
        return Err(Error::new(
            Code::SdkTooNew,
            format!(
                "the app needs Android API level {}; Andruna provides {}",
                base.manifest.min_sdk,
                crate::PLATFORM_SDK
            ),
        ));
    }
    // ABI: from the libraries in the base and in ABI splits.
    let mut available: BTreeSet<String> = base.abis.iter().cloned().collect();
    for s in &splits {
        if let Some(abi) = s.manifest.split.as_deref().and_then(split_abi) {
            available.insert(abi);
        }
        available.extend(s.abis.iter().cloned());
    }
    let abi = if available.is_empty() {
        None
    } else {
        match supported.iter().find(|a| available.contains(*a)) {
            Some(a) => Some(a.clone()),
            None => {
                return Err(Error::new(
                    Code::IncompatibleAbi,
                    format!(
                        "the app's native code is for {}, which this PC cannot run (it runs {})",
                        available.into_iter().collect::<Vec<_>>().join(", "),
                        supported.join(", ")
                    ),
                ));
            }
        }
    };
    // Keep the selected ABI's splits (of the base and of feature modules).
    splits.retain(|s| match s.manifest.split.as_deref().and_then(split_abi) {
        Some(a) => Some(a) == abi,
        None => true,
    });
    splits.sort_by(|a, b| a.manifest.split.cmp(&b.manifest.split));
    Ok(ApkSet { base, splits, abi })
}

/// Refuses a set that lacks splits its APKs require, as Android's installer
/// does: a base that requires splits needs at least one, and the split
/// types the base and the splits require must all be provided by the
/// splits given (before splits for other ABIs are dropped).
pub fn missing_splits(base: &ParsedApk, splits: &[ParsedApk]) -> Result<()> {
    let required: BTreeSet<&str> = std::iter::once(base)
        .chain(splits)
        .flat_map(|a| a.manifest.required_split_types.iter().map(String::as_str))
        .collect();
    let provided: BTreeSet<&str> = splits
        .iter()
        .flat_map(|a| a.manifest.split_types.iter().map(String::as_str))
        .collect();
    let needs_splits = base.manifest.split_required || !required.is_empty();
    if needs_splits && splits.is_empty() {
        return Err(Error::new(
            Code::MissingSplits,
            format!(
                "`{}` requires splits and none were given; install the full APK set",
                base.manifest.package
            ),
        ));
    }
    let missing: Vec<&str> = required.difference(&provided).copied().collect();
    if !missing.is_empty() {
        return Err(Error::new(
            Code::MissingSplits,
            format!(
                "`{}` requires split types {} that no split given provides",
                base.manifest.package,
                missing.join(", ")
            ),
        ));
    }
    Ok(())
}

/// Labels of the application, by locale tag (`""` default, `he`,
/// `fr-CA`), resolved from the base APK's resources.
pub fn labels(table: Option<&ResTable>, label: Option<&ResString>) -> Vec<(String, String)> {
    match label {
        None => Vec::new(),
        Some(ResString::Literal(s)) => vec![(String::new(), s.clone())],
        Some(ResString::Resource(id)) => {
            let Some(t) = table else { return Vec::new() };
            let mut out = Vec::new();
            if let Some(r) = t.resolve(*id, &Preferences::default())
                && let Some(s) = r.value.as_str()
            {
                out.push((String::new(), s.to_string()));
            }
            for (lang, region) in t.locales_of(*id) {
                let tag = if region.is_empty() {
                    lang.clone()
                } else {
                    format!("{lang}-{region}")
                };
                if let Some(r) = t.resolve(*id, &Preferences::for_locale(&tag))
                    && let Some(s) = r.value.as_str()
                {
                    out.push((tag, s.to_string()));
                }
            }
            out
        }
    }
}

/// Picks the label for a locale tag from [`labels`] output: exact tag,
/// then language, then the default.
pub fn label_for(labels: &[(String, String)], locale: &str) -> Option<String> {
    let p = Preferences::for_locale(locale);
    let (lang, region) = p.locales.first().cloned().unwrap_or_default();
    let full = format!("{lang}-{region}");
    labels
        .iter()
        .find(|(t, _)| !region.is_empty() && *t == full)
        .or_else(|| labels.iter().find(|(t, _)| *t == lang))
        .or_else(|| labels.iter().find(|(t, _)| t.is_empty()))
        .or_else(|| labels.first())
        .map(|(_, l)| l.clone())
}
