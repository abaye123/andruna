//! Bundle files: what is inside an `.apks`, `.xapk`, `.apkm` or `.zip`
//! file, and which of its APKs this PC installs (ADR 0149).
//!
//! The format is recognized by content, not by the file name's extension:
//!
//! - A zip with `AndroidManifest.xml` at its root is an APK.
//! - A zip with `toc.pb` is an APK set (`.apks`): the table of contents
//!   (a `BuildApksResult` protocol buffer) lists variants, each with the
//!   APKs of each module and their targeting. One variant and its APKs
//!   are chosen for this PC's device spec ([`select`]), the way the
//!   bundle tooling's device-spec extraction chooses them.
//! - A zip with `manifest.json` naming `split_apks` or `package_name` is
//!   an XAPK: the APKs it names (or every `.apk` at its root), and its
//!   expansion files (OBB), which go to the app's `Android/obb/<package>/`.
//! - Any other zip (an unencrypted `.apkm`, a zip of split APKs) holds
//!   loose APKs: every `.apk` entry is taken.
//!
//! An encrypted bundle (encrypted zip entries, or `.apk` entries that are
//! not zip files, or an `.apkm` that is not a zip) is refused with
//! [`Code::EncryptedBundle`].
//!
//! The device spec: the PC's ABIs, most preferred first (`x86_64` then
//! `arm64-v8a` on x64); [`crate::PLATFORM_SDK`]; the primary monitor's
//! density; the hardware features sysd declares; the texture compression
//! formats of Andruna's OpenGL ES ([`TEXTURE_FORMATS`]); no SDK runtime.
//! Density and language splits are all installed, not only those that
//! match (ADR 0149): windows move between monitors of different density
//! and apps switch language at run time, with no store to fetch a
//! missing split from.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::error::{Code, Error, Result};
use crate::manifest::is_valid_package_name;
use crate::progress::{InstallObserver, NoObserver, Step, Tracker, copy_file};
use crate::proto::{Fields, Value};
use crate::sys::MappedFile;
use crate::zip::{self, Archive, Entry};

/// The PC as a device, for choosing what a bundle installs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSpec {
    /// Most preferred first.
    pub abis: Vec<String>,
    pub sdk: u32,
    /// The display density (`densityDpi`) of the primary monitor.
    pub density: u32,
    /// Hardware and software features (`android.hardware.touchscreen`).
    pub features: Vec<String>,
}

/// Texture compression formats Andruna's OpenGL ES offers, best first, by
/// their alias in the targeting (ETC1 and ETC2 are core in OpenGL ES 3,
/// S3TC/DXT1 come from the Direct3D 11 back end; ASTC is not offered).
pub const TEXTURE_FORMATS: &[(u32, &str)] = &[(7, "s3tc"), (6, "dxt1"), (10, "etc2"), (1, "etc1")];

/// Too large a table of contents is refused (bytes).
const MAX_TOC: u64 = 64 << 20;

// ---------------------------------------------------------------------
// The table of contents.

/// A targeting dimension: the values an APK or variant is for, and the
/// values its siblings are for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dim<T> {
    pub value: Vec<T>,
    pub alternatives: Vec<T>,
}

impl<T> Default for Dim<T> {
    fn default() -> Self {
        Self {
            value: Vec::new(),
            alternatives: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VariantTargeting {
    /// Minimum SDK levels.
    pub sdk: Dim<i32>,
    pub abi: Dim<String>,
    pub multi_abi: Dim<Vec<String>>,
    /// Densities in dpi.
    pub density: Dim<u32>,
    /// Texture compression format aliases.
    pub texture: Dim<u32>,
    pub requires_sdk_runtime: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApkTargeting {
    pub abi: Dim<String>,
    pub multi_abi: Dim<Vec<String>>,
    pub language: Dim<String>,
    pub density: Dim<u32>,
    pub sdk: Dim<i32>,
    pub texture: Dim<u32>,
    /// Sanitizer aliases (0: none).
    pub sanitizer: Vec<u32>,
    pub device_tier: Dim<i32>,
    pub country_set: Dim<String>,
    pub device_group: Dim<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleTargeting {
    pub sdk: Dim<i32>,
    /// Required features with their minimum version.
    pub features: Vec<(String, i32)>,
    /// User countries the module is (or with `exclude`, is not) for.
    pub countries: Vec<String>,
    pub countries_exclude: bool,
    pub device_groups: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApkKind {
    /// A split; `master` for the module's main split.
    Split {
        id: String,
        master: bool,
    },
    Standalone,
    /// An asset pack slice; `master` for the pack's main slice.
    AssetSlice {
        id: String,
        master: bool,
    },
    /// Instant, system, APEX or archived APKs: never installed here.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApkDescription {
    pub path: String,
    pub targeting: ApkTargeting,
    pub kind: ApkKind,
}

/// Delivery of a module: installed with the app or later on request.
pub const DELIVERY_UNKNOWN: u32 = 0;
pub const DELIVERY_INSTALL_TIME: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    pub name: String,
    pub delivery: u32,
    pub on_demand_deprecated: bool,
    pub dependencies: Vec<String>,
    pub targeting: ModuleTargeting,
    pub apks: Vec<ApkDescription>,
}

impl Module {
    /// Installed with the app (the base always is).
    fn install_time(&self) -> bool {
        self.name == "base"
            || self.delivery == DELIVERY_INSTALL_TIME
            || (self.delivery == DELIVERY_UNKNOWN && !self.on_demand_deprecated)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Variant {
    pub number: u32,
    pub targeting: VariantTargeting,
    pub modules: Vec<Module>,
}

/// `toc.pb`: what an APK set contains.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toc {
    pub package: String,
    pub variants: Vec<Variant>,
    /// Asset packs (their `targeting` holds countries and device groups
    /// only).
    pub asset_packs: Vec<Module>,
}

fn abi_name(alias: u64) -> String {
    match alias {
        1 => "armeabi",
        2 => "armeabi-v7a",
        3 => "arm64-v8a",
        4 => "x86",
        5 => "x86_64",
        6 => "mips",
        7 => "mips64",
        8 => "riscv64",
        _ => "unknown",
    }
    .to_string()
}

fn density_of_alias(alias: u64) -> u32 {
    match alias {
        2 => 120,
        3 => 160,
        4 => 213,
        5 => 240,
        6 => 320,
        7 => 480,
        8 => 640,
        // NODPI and unspecified: resources for any density.
        _ => 0,
    }
}

type Elem<T> = fn(&[u8]) -> Result<T>;

fn bytes<'a>(v: &Value<'a>) -> Result<&'a [u8]> {
    v.as_bytes().ok_or_else(|| {
        Error::new(
            Code::InvalidArchive,
            "toc.pb: a message field has a numeric wire type",
        )
    })
}

/// A message's field 1 as an unsigned value (0 when absent).
fn field1(b: &[u8]) -> Result<u64> {
    let mut out = 0;
    for f in Fields::new(b) {
        let (n, v) = f?;
        if n == 1 {
            out = v.as_u64().unwrap_or(0);
        }
    }
    Ok(out)
}

fn abi_msg(b: &[u8]) -> Result<String> {
    field1(b).map(abi_name)
}

fn multi_abi_msg(b: &[u8]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for f in Fields::new(b) {
        let (n, v) = f?;
        if n == 1 {
            out.push(abi_msg(bytes(&v)?)?);
        }
    }
    Ok(out)
}

fn density_msg(b: &[u8]) -> Result<u32> {
    let mut out = 0;
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => out = density_of_alias(v.as_u64().unwrap_or(0)),
            2 => out = v.as_i32().unwrap_or(0).max(0) as u32,
            _ => {}
        }
    }
    Ok(out)
}

/// `SdkVersion { Int32Value min = 1; }`; an absent minimum is 1.
fn sdk_msg(b: &[u8]) -> Result<i32> {
    let mut out = 1;
    for f in Fields::new(b) {
        let (n, v) = f?;
        if n == 1 {
            out = field1(bytes(&v)?)? as i64 as i32;
        }
    }
    Ok(out)
}

fn int32_value_msg(b: &[u8]) -> Result<i32> {
    field1(b).map(|v| v as i64 as i32)
}

fn alias_msg(b: &[u8]) -> Result<u32> {
    field1(b).map(|v| v as u32)
}

fn string_elem(b: &[u8]) -> Result<String> {
    String::from_utf8(b.to_vec())
        .map_err(|_| Error::new(Code::InvalidArchive, "toc.pb: a string is not UTF-8"))
}

/// A `*Targeting { repeated T value = vf; repeated T alternatives = af; }`.
fn dim<T>(b: &[u8], vf: u32, af: u32, elem: Elem<T>) -> Result<Dim<T>> {
    let mut d = Dim::default();
    for f in Fields::new(b) {
        let (n, v) = f?;
        if n == vf {
            d.value.push(elem(bytes(&v)?)?);
        } else if n == af {
            d.alternatives.push(elem(bytes(&v)?)?);
        }
    }
    Ok(d)
}

fn variant_targeting(b: &[u8]) -> Result<VariantTargeting> {
    let mut t = VariantTargeting::default();
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => t.sdk = dim(bytes(&v)?, 1, 2, sdk_msg)?,
            2 => t.abi = dim(bytes(&v)?, 1, 2, abi_msg)?,
            3 => t.density = dim(bytes(&v)?, 1, 2, density_msg)?,
            4 => t.multi_abi = dim(bytes(&v)?, 1, 2, multi_abi_msg)?,
            5 => t.texture = dim(bytes(&v)?, 1, 2, alias_msg)?,
            6 => t.requires_sdk_runtime = field1(bytes(&v)?)? != 0,
            _ => {}
        }
    }
    Ok(t)
}

fn apk_targeting(b: &[u8]) -> Result<ApkTargeting> {
    let mut t = ApkTargeting::default();
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => t.abi = dim(bytes(&v)?, 1, 2, abi_msg)?,
            3 => t.language = dim(bytes(&v)?, 1, 2, string_elem)?,
            4 => t.density = dim(bytes(&v)?, 1, 2, density_msg)?,
            5 => t.sdk = dim(bytes(&v)?, 1, 2, sdk_msg)?,
            6 => t.texture = dim(bytes(&v)?, 1, 2, alias_msg)?,
            7 => t.multi_abi = dim(bytes(&v)?, 1, 2, multi_abi_msg)?,
            8 => {
                for g in Fields::new(bytes(&v)?) {
                    let (gn, gv) = g?;
                    if gn == 1 {
                        t.sanitizer.push(alias_msg(bytes(&gv)?)?);
                    }
                }
            }
            9 => t.device_tier = dim(bytes(&v)?, 3, 4, int32_value_msg)?,
            10 => t.country_set = dim(bytes(&v)?, 1, 2, string_elem)?,
            11 => t.device_group = dim(bytes(&v)?, 1, 2, string_elem)?,
            _ => {}
        }
    }
    Ok(t)
}

fn countries(b: &[u8], t: &mut ModuleTargeting) -> Result<()> {
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => t.countries.push(string_elem(bytes(&v)?)?),
            2 => t.countries_exclude = v.as_bool().unwrap_or(false),
            _ => {}
        }
    }
    Ok(())
}

fn device_groups(b: &[u8], t: &mut ModuleTargeting) -> Result<()> {
    for f in Fields::new(b) {
        let (n, v) = f?;
        if n == 1 {
            t.device_groups.push(string_elem(bytes(&v)?)?);
        }
    }
    Ok(())
}

fn module_targeting(b: &[u8]) -> Result<ModuleTargeting> {
    let mut t = ModuleTargeting::default();
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => t.sdk = dim(bytes(&v)?, 1, 2, sdk_msg)?,
            2 => {
                // DeviceFeatureTargeting { DeviceFeature required_feature = 1; }
                for g in Fields::new(bytes(&v)?) {
                    let (gn, gv) = g?;
                    if gn != 1 {
                        continue;
                    }
                    let (mut name, mut version) = (String::new(), 0);
                    for h in Fields::new(bytes(&gv)?) {
                        let (hn, hv) = h?;
                        match hn {
                            1 => name = hv.as_str()?.to_string(),
                            2 => version = hv.as_i32().unwrap_or(0),
                            _ => {}
                        }
                    }
                    t.features.push((name, version));
                }
            }
            3 => countries(bytes(&v)?, &mut t)?,
            5 => device_groups(bytes(&v)?, &mut t)?,
            _ => {}
        }
    }
    Ok(t)
}

fn split_metadata(b: &[u8]) -> Result<(String, bool)> {
    let (mut id, mut master) = (String::new(), false);
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => id = v.as_str()?.to_string(),
            2 => master = v.as_bool().unwrap_or(false),
            _ => {}
        }
    }
    Ok((id, master))
}

fn apk_description(b: &[u8]) -> Result<ApkDescription> {
    let mut d = ApkDescription {
        path: String::new(),
        targeting: ApkTargeting::default(),
        kind: ApkKind::Other,
    };
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => d.targeting = apk_targeting(bytes(&v)?)?,
            2 => d.path = v.as_str()?.to_string(),
            3 => {
                let (id, master) = split_metadata(bytes(&v)?)?;
                d.kind = ApkKind::Split { id, master };
            }
            4 => d.kind = ApkKind::Standalone,
            7 => {
                let (id, master) = split_metadata(bytes(&v)?)?;
                d.kind = ApkKind::AssetSlice { id, master };
            }
            5 | 6 | 8 | 9 => d.kind = ApkKind::Other,
            _ => {}
        }
    }
    Ok(d)
}

/// `ApkSet` (`feature`: module metadata in field 1) or `AssetSliceSet`
/// (asset module metadata in field 1); APK descriptions in field 2.
fn module(b: &[u8], asset: bool) -> Result<Module> {
    let mut m = Module::default();
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => {
                for g in Fields::new(bytes(&v)?) {
                    let (gn, gv) = g?;
                    match (asset, gn) {
                        (_, 1) => m.name = gv.as_str()?.to_string(),
                        (_, 2) => m.on_demand_deprecated = gv.as_bool().unwrap_or(false),
                        (false, 4) => m.dependencies.push(gv.as_str()?.to_string()),
                        (false, 5) => m.targeting = module_targeting(bytes(&gv)?)?,
                        (false, 6) | (true, 4) => m.delivery = gv.as_u64().unwrap_or(0) as u32,
                        (true, 6) => {
                            // AssetModuleTargeting: countries 1, device groups 2.
                            for h in Fields::new(bytes(&gv)?) {
                                let (hn, hv) = h?;
                                match hn {
                                    1 => countries(bytes(&hv)?, &mut m.targeting)?,
                                    2 => device_groups(bytes(&hv)?, &mut m.targeting)?,
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            2 => m.apks.push(apk_description(bytes(&v)?)?),
            _ => {}
        }
    }
    Ok(m)
}

fn variant(b: &[u8]) -> Result<Variant> {
    let mut out = Variant::default();
    for f in Fields::new(b) {
        let (n, v) = f?;
        match n {
            1 => out.targeting = variant_targeting(bytes(&v)?)?,
            2 => out.modules.push(module(bytes(&v)?, false)?),
            3 => out.number = v.as_u64().unwrap_or(0) as u32,
            _ => {}
        }
    }
    Ok(out)
}

impl Toc {
    /// Parses `toc.pb`.
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut t = Toc::default();
        for f in Fields::new(b) {
            let (n, v) = f?;
            match n {
                1 => t.variants.push(variant(bytes(&v)?)?),
                3 => t.asset_packs.push(module(bytes(&v)?, true)?),
                4 => t.package = v.as_str()?.to_string(),
                _ => {}
            }
        }
        Ok(t)
    }
}

// ---------------------------------------------------------------------
// Matching.

/// Whether `d.value` is the device's best choice among the values and
/// alternatives, `score` giving how much the device wants a value (`None`:
/// it cannot use it). A target with no value is the fallback: it matches
/// when the device can use none of the alternatives.
fn best_of<T>(d: &Dim<T>, score: impl Fn(&T) -> Option<i64>) -> bool {
    if d.value.is_empty() {
        return d.alternatives.iter().all(|a| score(a).is_none());
    }
    let Some(v) = d.value.iter().filter_map(&score).max() else {
        return false;
    };
    d.alternatives.iter().filter_map(&score).all(|a| a <= v)
}

/// Android's choice between two densities for a device density: `a` is
/// better than `b` (the density rule of resource selection: the nearest
/// above wins, unless scaling a lower one up is much closer).
pub fn density_better(a: u32, b: u32, device: u32) -> bool {
    if a == b {
        return false;
    }
    let (h, l, a_bigger) = if a > b { (a, b, true) } else { (b, a, false) };
    if device >= h {
        return a_bigger;
    }
    if l >= device {
        return !a_bigger;
    }
    let (h, l, r) = (h as i64, l as i64, device as i64);
    if (2 * l - r) * h > r * r {
        !a_bigger
    } else {
        a_bigger
    }
}

/// The best of `densities` for `device` ([`density_better`]).
pub fn best_density(densities: impl IntoIterator<Item = u32>, device: u32) -> Option<u32> {
    densities.into_iter().reduce(|best, d| {
        if density_better(d, best, device) {
            d
        } else {
            best
        }
    })
}

fn density_matches(d: &Dim<u32>, device: u32) -> bool {
    if d.value.is_empty() {
        return true;
    }
    let best = best_density(d.value.iter().chain(d.alternatives.iter()).copied(), device);
    best.is_some_and(|b| d.value.contains(&b))
}

impl DeviceSpec {
    fn abi_score(&self, abi: &str) -> Option<i64> {
        self.abis
            .iter()
            .position(|a| a == abi)
            .map(|i| (self.abis.len() - i) as i64)
    }

    /// All ABIs of the set must run; the set with the best ABI wins, then
    /// the larger set.
    fn multi_abi_score(&self, set: &[String]) -> Option<i64> {
        let mut best = 0;
        for a in set {
            best = best.max(self.abi_score(a)?);
        }
        Some(best * 64 + set.len() as i64)
    }

    fn sdk_score(&self, min: i32) -> Option<i64> {
        (min as i64 <= self.sdk as i64).then_some(min as i64)
    }

    fn texture_score(alias: u32) -> Option<i64> {
        TEXTURE_FORMATS
            .iter()
            .position(|(a, _)| *a == alias)
            .map(|i| (TEXTURE_FORMATS.len() - i) as i64)
    }

    fn has_feature(&self, name: &str, version: i32) -> bool {
        // `name=version` for Vulkan's, a name alone for the others, whose
        // version is 0.
        self.features.iter().any(|f| {
            let (n, v) = f.split_once('=').unwrap_or((f, "0"));
            n == name && v.parse::<i32>().is_ok_and(|v| version <= v)
        })
    }
}

/// Why no variant fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Miss {
    Sdk,
    Abi,
    Other,
}

fn variant_fits(t: &VariantTargeting, d: &DeviceSpec) -> std::result::Result<(), Miss> {
    if !best_of(&t.sdk, |m| d.sdk_score(*m)) {
        return Err(Miss::Sdk);
    }
    if !best_of(&t.abi, |a| d.abi_score(a)) || !best_of(&t.multi_abi, |s| d.multi_abi_score(s)) {
        return Err(Miss::Abi);
    }
    if t.requires_sdk_runtime
        || !density_matches(&t.density, d.density)
        || !best_of(&t.texture, |a| DeviceSpec::texture_score(*a))
    {
        return Err(Miss::Other);
    }
    Ok(())
}

/// Whether an APK of an installed module goes with the app. Language and
/// density splits always do (ADR 0149).
fn apk_fits(t: &ApkTargeting, d: &DeviceSpec) -> bool {
    best_of(&t.abi, |a| d.abi_score(a))
        && best_of(&t.multi_abi, |s| d.multi_abi_score(s))
        && best_of(&t.sdk, |m| d.sdk_score(*m))
        && best_of(&t.texture, |a| DeviceSpec::texture_score(*a))
        && t.sanitizer.iter().all(|s| *s == 0)
        // The PC is device tier 0 and in no country set or device group.
        && best_of(&t.device_tier, |x| (*x <= 0).then_some(*x as i64))
        && best_of(&t.country_set, |_| None)
        && best_of(&t.device_group, |_| None)
}

fn module_fits(t: &ModuleTargeting, d: &DeviceSpec) -> bool {
    // The user's country is not known: modules only for some countries
    // are left out, those for all but some countries go in.
    let countries_ok = t.countries.is_empty() || t.countries_exclude;
    best_of(&t.sdk, |m| d.sdk_score(*m))
        && t.features.iter().all(|(n, v)| d.has_feature(n, *v))
        && countries_ok
        && t.device_groups.is_empty()
}

/// What [`select`] chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub variant: u32,
    /// Paths of the APKs inside the archive, in table order.
    pub paths: Vec<String>,
}

/// Chooses the variant of `toc` for `d` and the APKs of it to install:
/// the master split of every install-time module that fits the device
/// (and of the modules they depend on), the config splits that fit, and
/// the slices of install-time asset packs. Of several fitting variants,
/// the one with the highest number (the most specific) wins.
pub fn select(toc: &Toc, d: &DeviceSpec) -> Result<Selection> {
    let mut misses = Vec::new();
    let mut chosen: Option<&Variant> = None;
    for v in &toc.variants {
        match variant_fits(&v.targeting, d) {
            Ok(()) => {
                if chosen.is_none_or(|c| v.number >= c.number) {
                    chosen = Some(v);
                }
            }
            Err(m) => misses.push(m),
        }
    }
    let Some(v) = chosen else {
        return Err(no_variant(toc, d, &misses));
    };
    let mut wanted: BTreeSet<&str> = v
        .modules
        .iter()
        .filter(|m| m.name == "base" || (m.install_time() && module_fits(&m.targeting, d)))
        .map(|m| m.name.as_str())
        .collect();
    loop {
        let more: Vec<&str> = v
            .modules
            .iter()
            .filter(|m| wanted.contains(m.name.as_str()))
            .flat_map(|m| m.dependencies.iter().map(String::as_str))
            .filter(|n| !wanted.contains(n))
            .collect();
        if more.is_empty() {
            break;
        }
        wanted.extend(more);
    }
    let mut paths: Vec<String> = Vec::new();
    let mut add = |a: &ApkDescription| {
        let take = match &a.kind {
            ApkKind::Split { master: true, .. } | ApkKind::AssetSlice { master: true, .. } => true,
            ApkKind::Split { .. } | ApkKind::AssetSlice { .. } | ApkKind::Standalone => {
                apk_fits(&a.targeting, d)
            }
            ApkKind::Other => false,
        };
        if take && !paths.contains(&a.path) {
            paths.push(a.path.clone());
        }
    };
    for m in v
        .modules
        .iter()
        .filter(|m| wanted.contains(m.name.as_str()))
    {
        // A module with native code in ABI splits needs one this PC runs.
        let abi_splits: Vec<&ApkDescription> = m
            .apks
            .iter()
            .filter(|a| {
                matches!(a.kind, ApkKind::Split { master: false, .. })
                    && !a.targeting.abi.value.is_empty()
            })
            .collect();
        if !abi_splits.is_empty() && !abi_splits.iter().any(|a| apk_fits(&a.targeting, d)) {
            let abis: BTreeSet<&str> = abi_splits
                .iter()
                .flat_map(|a| a.targeting.abi.value.iter().map(String::as_str))
                .collect();
            return Err(Error::new(
                Code::IncompatibleAbi,
                format!(
                    "the native code of module `{}` is for {}, which this PC cannot run (it runs {})",
                    m.name,
                    abis.into_iter().collect::<Vec<_>>().join(", "),
                    d.abis.join(", ")
                ),
            ));
        }
        m.apks.iter().for_each(&mut add);
    }
    for p in &toc.asset_packs {
        if p.delivery == DELIVERY_INSTALL_TIME && module_fits(&p.targeting, d) {
            p.apks.iter().for_each(&mut add);
        }
    }
    if paths.is_empty() {
        return Err(Error::new(
            Code::InvalidSplits,
            format!(
                "variant {} of the APK set names no APK for this PC",
                v.number
            ),
        ));
    }
    Ok(Selection {
        variant: v.number,
        paths,
    })
}

fn no_variant(toc: &Toc, d: &DeviceSpec, misses: &[Miss]) -> Error {
    if misses.is_empty() {
        return Error::new(Code::InvalidSplits, "the APK set has no variants");
    }
    if misses.iter().all(|m| *m == Miss::Sdk) {
        let min = toc
            .variants
            .iter()
            .flat_map(|v| v.targeting.sdk.value.iter().copied())
            .min()
            .unwrap_or(0);
        if min > d.sdk as i32 {
            return Error::new(
                Code::SdkTooNew,
                format!(
                    "the app needs Android API level {min}; Andruna provides {}",
                    d.sdk
                ),
            );
        }
    }
    if misses.iter().all(|m| *m != Miss::Other) && misses.contains(&Miss::Abi) {
        let mut abis: BTreeSet<String> = BTreeSet::new();
        for v in &toc.variants {
            abis.extend(v.targeting.abi.value.iter().cloned());
            abis.extend(v.targeting.multi_abi.value.iter().flatten().cloned());
        }
        return Error::new(
            Code::IncompatibleAbi,
            format!(
                "the app's native code is for {}, which this PC cannot run (it runs {})",
                abis.into_iter().collect::<Vec<_>>().join(", "),
                d.abis.join(", ")
            ),
        );
    }
    Error::new(
        Code::InvalidSplits,
        "no variant of the APK set fits this PC",
    )
}

// ---------------------------------------------------------------------
// Staging the inputs of an install.

/// An expansion file (OBB) of an XAPK, extracted for the install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedObb {
    pub path: PathBuf,
    /// The file name under `Android/obb/<package>/`.
    pub name: String,
    /// The package whose OBB directory it belongs in.
    pub package: String,
}

/// The inputs of one install as files: APKs (in `dir` as `in-<n>.apk`)
/// and OBB files.
#[derive(Clone, Debug, Default)]
pub struct Staged {
    pub apks: Vec<PathBuf>,
    pub obbs: Vec<StagedObb>,
}

fn io_err(what: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::new(Code::Io, format!("{}: {e}", what.display()))
}

fn encrypted(file: &str) -> Error {
    Error::new(
        Code::EncryptedBundle,
        format!("{file} is encrypted; only unencrypted bundles can be installed"),
    )
}

/// Extracts `e` of `z` to `dst`.
fn extract(z: &Archive<'_>, e: &Entry, dst: &Path) -> Result<()> {
    let f = std::fs::File::create(dst).map_err(io_err(dst))?;
    let mut w = std::io::BufWriter::with_capacity(1 << 20, f);
    z.extract_to(e, &mut w)?;
    std::io::Write::flush(&mut w).map_err(io_err(dst))?;
    Ok(())
}

/// Copies the inputs of one install into `dir`: APK files as they are,
/// the APKs a bundle holds (chosen for `device`), and with `obb_dir` the
/// expansion files of XAPKs (in `obb_dir`; without it they are skipped).
pub fn stage(
    paths: &[PathBuf],
    dir: &Path,
    device: &DeviceSpec,
    obb_dir: Option<&Path>,
) -> Result<Staged> {
    stage_observed(paths, dir, device, obb_dir, &NoObserver)
}

/// [`stage`] reporting [`Step::Copying`] in bytes of the given files to
/// `observer`, and stopping when it cancels.
pub(crate) fn stage_observed(
    paths: &[PathBuf],
    dir: &Path,
    device: &DeviceSpec,
    obb_dir: Option<&Path>,
    observer: &dyn InstallObserver,
) -> Result<Staged> {
    let total: u64 = paths
        .iter()
        .map(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .sum();
    let mut t = Tracker::start(observer, Step::Copying, total)?;
    std::fs::create_dir_all(dir).map_err(io_err(dir))?;
    let mut out = Staged::default();
    let mut before = 0u64;
    for p in paths {
        let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let file = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.display().to_string());
        let ext = p
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let map = MappedFile::open(p).map_err(io_err(p))?;
        // A bundle may be zip64; an APK may not (Android's rule).
        let z = match Archive::parse_bundle(&map) {
            Ok(z) => z,
            Err(e) if ext != "apk" && (ext == "apkm" || zip::is_encryption_error(&e)) => {
                return Err(encrypted(&file));
            }
            Err(e) => return Err(e.context(&file)),
        };
        if z.find("AndroidManifest.xml").is_some() {
            if z.is_zip64() {
                let e = Error::new(Code::InvalidArchive, "an APK must not be a zip64 archive");
                return Err(e.context(&file));
            }
            let dst = dir.join(format!("in-{}.apk", out.apks.len()));
            copy_file(p, &dst, &mut t)?;
            out.apks.push(dst);
        } else {
            stage_bundle(&z, &file, dir, device, obb_dir, &mut out, &mut t).map_err(|e| {
                if e.code == Code::Cancelled {
                    e
                } else {
                    e.context(&file)
                }
            })?;
        }
        // The parts of a bundle not chosen are not read: the file is done.
        before += size;
        t.advance_to(before)?;
    }
    if out.apks.is_empty() {
        return Err(Error::new(Code::InvalidSplits, "no APK was given"));
    }
    Ok(out)
}

fn stage_bundle(
    z: &Archive<'_>,
    file: &str,
    dir: &Path,
    device: &DeviceSpec,
    obb_dir: Option<&Path>,
    out: &mut Staged,
    t: &mut Tracker<'_>,
) -> Result<()> {
    let mut apks: Vec<&Entry> = Vec::new();
    let mut expansions: Vec<(&Entry, String, String)> = Vec::new();
    if let Some(toc) = z.find("toc.pb") {
        let toc = Toc::parse(&z.read_limited(toc, MAX_TOC)?)?;
        for path in select(&toc, device)?.paths {
            let e = z.find(&path).ok_or_else(|| {
                Error::new(
                    Code::InvalidArchive,
                    format!("toc.pb names `{path}`, which the archive lacks"),
                )
            })?;
            apks.push(e);
        }
    } else if let Some(x) = xapk_manifest(z)? {
        for name in &x.apks {
            let e = z.find(name).ok_or_else(|| {
                Error::new(
                    Code::InvalidArchive,
                    format!("manifest.json names `{name}`, which the archive lacks"),
                )
            })?;
            apks.push(e);
        }
        if x.apks.is_empty() {
            apks.extend(
                z.entries()
                    .iter()
                    .filter(|e| !e.name.contains('/') && is_apk_name(&e.name)),
            );
        }
        for (entry, install_path) in &x.expansions {
            let e = z.find(entry).ok_or_else(|| {
                Error::new(
                    Code::InvalidArchive,
                    format!("manifest.json names `{entry}`, which the archive lacks"),
                )
            })?;
            let (package, name) = obb_target(install_path, &x.package)?;
            expansions.push((e, package, name));
        }
    } else {
        apks.extend(z.entries().iter().filter(|e| is_apk_name(&e.name)));
    }
    if apks.is_empty() {
        return Err(Error::new(Code::InvalidSplits, "the bundle holds no APK"));
    }
    for e in apks {
        if !zip::is_safe_name(&e.name) {
            return Err(Error::new(
                Code::InvalidArchive,
                format!("`{}` is not a safe name", e.name),
            ));
        }
        // An APK of an encrypted bundle is not a zip file.
        if z.raw(e).len() >= 4 && e.method == zip::STORED && !z.raw(e).starts_with(b"PK\x03\x04") {
            return Err(encrypted(file));
        }
        let dst = dir.join(format!("in-{}.apk", out.apks.len()));
        extract(z, e, &dst)?;
        t.advance(z.raw(e).len() as u64)?;
        let mut head = [0u8; 4];
        let ok = std::fs::File::open(&dst)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
            .is_ok();
        if !ok || &head != b"PK\x03\x04" {
            return Err(encrypted(file));
        }
        out.apks.push(dst);
    }
    if let Some(obb_dir) = obb_dir.filter(|_| !expansions.is_empty()) {
        std::fs::create_dir_all(obb_dir).map_err(io_err(obb_dir))?;
        for (e, package, name) in expansions {
            if out
                .obbs
                .iter()
                .any(|o| o.name.eq_ignore_ascii_case(&name) && o.package == package)
            {
                return Err(Error::new(
                    Code::InvalidSplits,
                    format!("the expansion file {name} is given twice"),
                ));
            }
            let dst = obb_dir.join(format!("{}.obb", out.obbs.len()));
            extract(z, e, &dst)?;
            t.advance(z.raw(e).len() as u64)?;
            out.obbs.push(StagedObb {
                path: dst,
                name,
                package,
            });
        }
    }
    Ok(())
}

fn is_apk_name(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".apk")
}

/// What an XAPK's `manifest.json` says.
struct Xapk {
    package: String,
    /// The APK entries it names (`split_apks`); empty: every root APK.
    apks: Vec<String>,
    /// Expansion files: entry name and install path.
    expansions: Vec<(String, String)>,
}

/// Reads `manifest.json` when it describes an XAPK.
fn xapk_manifest(z: &Archive<'_>) -> Result<Option<Xapk>> {
    let Some(e) = z.find("manifest.json") else {
        return Ok(None);
    };
    let raw = z.read_limited(e, 4 << 20)?;
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return Ok(None);
    };
    let package = v
        .get("package_name")
        .and_then(|p| p.as_str())
        .unwrap_or_default()
        .to_string();
    let splits = v.get("split_apks").and_then(|s| s.as_array());
    if package.is_empty() && splits.is_none() {
        return Ok(None);
    }
    let apks = splits
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("file").and_then(|f| f.as_str()))
        .map(str::to_string)
        .collect();
    let mut expansions: Vec<(String, String)> = Vec::new();
    match v.get("expansions").and_then(|x| x.as_array()) {
        Some(list) => {
            for x in list {
                let Some(file) = x.get("file").and_then(|f| f.as_str()) else {
                    continue;
                };
                let path = x
                    .get("install_path")
                    .and_then(|p| p.as_str())
                    .unwrap_or(file);
                expansions.push((file.to_string(), path.to_string()));
            }
        }
        // Without a list: the archive's `Android/obb/...` files.
        None => {
            for e in z.entries() {
                if e.name.starts_with("Android/obb/") && !e.is_dir() {
                    expansions.push((e.name.clone(), e.name.clone()));
                }
            }
        }
    }
    Ok(Some(Xapk {
        package,
        apks,
        expansions,
    }))
}

/// The package and file name of an OBB from its install path
/// (`Android/obb/<package>/<name>`; a bare name is the XAPK's package's).
fn obb_target(install_path: &str, package: &str) -> Result<(String, String)> {
    let path = install_path.replace('\\', "/");
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let (pkg, name) = match parts.as_slice() {
        [a, b, pkg, name] if a.eq_ignore_ascii_case("android") && b.eq_ignore_ascii_case("obb") => {
            (pkg.to_string(), name.to_string())
        }
        [name] => (package.to_string(), name.to_string()),
        _ => {
            return Err(Error::new(
                Code::InvalidArchive,
                format!("the expansion file `{install_path}` is not under Android/obb/<package>/"),
            ));
        }
    };
    if !is_valid_package_name(&pkg) || !zip::is_safe_name(&name) || name.contains('/') {
        return Err(Error::new(
            Code::InvalidArchive,
            format!("the expansion file `{install_path}` has an invalid name"),
        ));
    }
    Ok((pkg, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc() -> DeviceSpec {
        DeviceSpec {
            abis: vec!["x86_64".into(), "arm64-v8a".into()],
            sdk: 37,
            density: 240,
            features: vec!["android.hardware.type.pc".into()],
        }
    }

    #[test]
    fn a_feature_has_its_version() {
        let mut d = pc();
        d.features
            .push("android.hardware.vulkan.version=4194307".into());
        assert!(d.has_feature("android.hardware.type.pc", 0));
        assert!(!d.has_feature("android.hardware.type.pc", 1));
        assert!(d.has_feature("android.hardware.vulkan.version", 4194304));
        assert!(!d.has_feature("android.hardware.vulkan.version", 4198400));
        assert!(!d.has_feature("android.hardware.vulkan.level", 0));
    }

    fn dim<T: Clone>(value: &[T], alternatives: &[T]) -> Dim<T> {
        Dim {
            value: value.to_vec(),
            alternatives: alternatives.to_vec(),
        }
    }

    #[test]
    fn density_rule_is_androids() {
        // Nearest above wins.
        assert_eq!(best_density([160, 240, 320, 480], 200), Some(240));
        assert_eq!(best_density([120, 160, 240, 320, 480, 640], 480), Some(480));
        // Above all: the highest.
        assert_eq!(best_density([160, 320], 640), Some(320));
        // Below all: the lowest.
        assert_eq!(best_density([320, 480], 160), Some(320));
        // Scaling 320 down to 300 beats scaling 240 up.
        assert_eq!(best_density([240, 320], 300), Some(320));
        // Just above a lower one: that one is scaled up a little.
        assert_eq!(best_density([160, 640], 170), Some(160));
    }

    #[test]
    fn best_of_handles_values_alternatives_and_fallbacks() {
        let d = pc();
        let abi = |v: &[&str], a: &[&str]| {
            let v: Vec<String> = v.iter().map(|s| s.to_string()).collect();
            let a: Vec<String> = a.iter().map(|s| s.to_string()).collect();
            best_of(&dim(&v, &a), |x| d.abi_score(x))
        };
        assert!(abi(&["x86_64"], &["arm64-v8a", "armeabi-v7a"]));
        assert!(!abi(&["arm64-v8a"], &["x86_64"]));
        assert!(abi(&["arm64-v8a"], &["armeabi-v7a"]));
        assert!(!abi(&["armeabi-v7a"], &[]));
        assert!(abi(&[], &[]));
        // A fallback matches only when no alternative is usable.
        assert!(abi(&[], &["mips"]));
        assert!(!abi(&[], &["x86_64"]));
        // SDK: the highest minimum the device reaches.
        assert!(best_of(&dim(&[33], &[21, 40]), |m| d.sdk_score(*m)));
        assert!(!best_of(&dim(&[21], &[33]), |m| d.sdk_score(*m)));
        assert!(!best_of(&dim(&[40], &[21]), |m| d.sdk_score(*m)));
    }

    #[test]
    fn obb_targets() {
        assert_eq!(
            obb_target("Android/obb/org.x/main.3.org.x.obb", "org.y").unwrap(),
            ("org.x".to_string(), "main.3.org.x.obb".to_string())
        );
        assert_eq!(obb_target("main.3.org.x.obb", "org.x").unwrap().0, "org.x");
        for bad in [
            "Android/obb/org.x/../evil.obb",
            "Android/obb/../x/main.obb",
            "Android/data/org.x/main.obb",
            "Android/obb/org.x/a:b",
            "",
        ] {
            assert!(obb_target(bad, "org.x").is_err(), "{bad}");
        }
    }
}
