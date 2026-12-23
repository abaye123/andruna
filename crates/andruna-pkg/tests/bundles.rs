//! Bundle files end to end (ADR 0149): APK sets (`.apks`) with a table of
//! contents written at test time, XAPKs with expansion files, APKM and
//! zip files of splits, several APK files as one install, and the
//! refusals (encrypted bundles, files of different apps or signers, no
//! base APK). APKs are built and signed at test time.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use andruna_pkg::Code;
use andruna_pkg::bundle::{self, DeviceSpec, Toc};
use andruna_pkg::store::{Store, StoreConfig, obb_dir};
use andruna_pkg::testkit::apk::ApkSpec;
use andruna_pkg::testkit::protow::{
    ApkTargeting, TocApk, TocModule, TocVariant, abi_dim, density_dim, language_dim, sdk_dim, toc,
};
use andruna_pkg::testkit::sign::{KeyKind, SignConfig, TestKey};
use andruna_pkg::testkit::zipw::{ZipEntry, ZipWriter};

const PKG: &str = "org.example.bundle";

fn key() -> &'static TestKey {
    static K: OnceLock<TestKey> = OnceLock::new();
    K.get_or_init(|| TestKey::generate(KeyKind::P256, "Bundle test"))
}

fn other_key() -> &'static TestKey {
    static K: OnceLock<TestKey> = OnceLock::new();
    K.get_or_init(|| TestKey::generate(KeyKind::P256, "Other"))
}

struct Env {
    dir: PathBuf,
    store: Store,
}

impl Env {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("andruna-pkg-bundle-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = StoreConfig::new(dir.join("root"));
        cfg.abis = vec!["x86_64".into(), "arm64-v8a".into()];
        cfg.density_dpi = Some(240);
        cfg.features = vec!["android.hardware.type.pc".into()];
        Self {
            store: Store::open(cfg).unwrap(),
            dir,
        }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn base() -> ApkSpec {
    ApkSpec::new(PKG)
}

fn split(name: &str, abi: Option<&str>) -> ApkSpec {
    let mut s = ApkSpec::split_of(&base(), name);
    if let Some(a) = abi {
        s.native_abis = vec![a.into()];
    }
    s
}

fn signed(spec: &ApkSpec) -> Vec<u8> {
    spec.build(&SignConfig::new(key().clone()))
}

fn zip(entries: Vec<(String, Vec<u8>)>) -> Vec<u8> {
    let mut w = ZipWriter::new();
    for (name, data) in entries {
        w.add(ZipEntry::stored(&name, data));
    }
    w.finish()
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn abi_split(path: &str, id: &str, abi: &str, all: &[&str]) -> TocApk {
    let others: Vec<&str> = all.iter().copied().filter(|a| *a != abi).collect();
    TocApk::split(
        path,
        id,
        ApkTargeting {
            abi: Some(abi_dim(&[abi], &others)),
            ..Default::default()
        },
    )
}

fn density_split(path: &str, id: &str, dpi: u32, all: &[u32]) -> TocApk {
    let others: Vec<u32> = all.iter().copied().filter(|d| *d != dpi).collect();
    TocApk::split(
        path,
        id,
        ApkTargeting {
            density: Some(density_dim(&[dpi], &others)),
            ..Default::default()
        },
    )
}

fn language_split(path: &str, id: &str, lang: &str, all: &[&str]) -> TocApk {
    let others: Vec<&str> = all.iter().copied().filter(|l| *l != lang).collect();
    TocApk::split(
        path,
        id,
        ApkTargeting {
            language: Some(language_dim(&[lang], &others)),
            ..Default::default()
        },
    )
}

/// An APK set as bundletool's default mode writes it for a modern app:
/// standalone APKs for old devices (variant 1), split APKs from API 21
/// (variant 2) and from API 33 (variant 3), each split variant with ABI,
/// density and language splits; an install-time feature module, an
/// on-demand module, a module that needs a camera, and an install-time
/// asset pack.
fn apk_set(abis: &[&str]) -> Vec<u8> {
    let densities = [160, 320, 480];
    let langs = ["fr", "he"];
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add = |path: &str, spec: &ApkSpec| entries.push((path.to_string(), signed(spec)));

    // Variant 1: standalone APKs (each a whole app, so a base).
    let mut standalone = Vec::new();
    for abi in abis {
        let path = format!("standalones/standalone-{abi}.apk");
        let mut s = base();
        s.native_abis = vec![abi.to_string()];
        add(&path, &s);
        let others: Vec<&str> = abis.iter().copied().filter(|a| a != abi).collect();
        standalone.push(TocApk::standalone(
            &path,
            ApkTargeting {
                abi: Some(abi_dim(&[abi], &others)),
                ..Default::default()
            },
        ));
    }
    let v1 = TocVariant {
        number: 0,
        sdk: sdk_dim(&[1], &[21, 33]),
        abi: None,
        density: None,
        modules: vec![TocModule::new("base", 1, standalone)],
    };

    // Variants 2 and 3: splits, under `splits-<n>/`.
    let split_variant = |n: u32, sdk: i32, alts: &[i32], add: &mut dyn FnMut(&str, &ApkSpec)| {
        let dir = format!("splits-{n}");
        let p = |name: &str| format!("{dir}/{name}.apk");
        add(&p("base-master"), &base());
        let mut base_apks = vec![TocApk::master(&p("base-master"))];
        for abi in abis {
            let id = format!("config.{}", abi.replace('-', "_"));
            add(&p(&format!("base-{abi}")), &split(&id, Some(abi)));
            base_apks.push(abi_split(&p(&format!("base-{abi}")), &id, abi, abis));
        }
        for (d, name) in densities.iter().zip(["mdpi", "xhdpi", "xxhdpi"]) {
            let id = format!("config.{name}");
            add(&p(&format!("base-{name}")), &split(&id, None));
            base_apks.push(density_split(
                &p(&format!("base-{name}")),
                &id,
                *d,
                &densities,
            ));
        }
        for l in langs {
            let id = format!("config.{l}");
            add(&p(&format!("base-{l}")), &split(&id, None));
            base_apks.push(language_split(&p(&format!("base-{l}")), &id, l, &langs));
        }
        // A marker split only this variant has.
        let marker = format!("v{n}");
        add(&p(&marker), &split(&marker, None));
        base_apks.push(TocApk::split(&p(&marker), &marker, ApkTargeting::default()));

        // Install-time feature module with its own ABI split.
        add(&p("feat-master"), &split("feat", None));
        let mut feat = vec![TocApk::master(&p("feat-master"))];
        for abi in abis {
            let id = format!("feat.config.{}", abi.replace('-', "_"));
            add(&p(&format!("feat-{abi}")), &split(&id, Some(abi)));
            feat.push(abi_split(&p(&format!("feat-{abi}")), &id, abi, abis));
        }
        let mut feat = TocModule::new("feat", 1, feat);
        feat.dependencies = vec!["lib".into()];
        // `lib` is on demand but `feat` depends on it.
        add(&p("lib-master"), &split("lib", None));
        let lib = TocModule::new("lib", 2, vec![TocApk::master(&p("lib-master"))]);
        // On demand: not installed.
        add(&p("dyn-master"), &split("dyn", None));
        let dynamic = TocModule::new("dyn", 2, vec![TocApk::master(&p("dyn-master"))]);
        // Needs a camera, which the PC does not declare.
        add(&p("cam-master"), &split("cam", None));
        let mut cam = TocModule::new("cam", 1, vec![TocApk::master(&p("cam-master"))]);
        cam.features = vec!["android.hardware.camera".into()];
        TocVariant {
            number: n,
            sdk: sdk_dim(&[sdk], alts),
            abi: None,
            density: None,
            modules: vec![
                TocModule::new("base", 1, base_apks),
                feat,
                lib,
                dynamic,
                cam,
            ],
        }
    };
    let v2 = split_variant(1, 21, &[1, 33], &mut add);
    let v3 = split_variant(2, 33, &[1, 21], &mut add);
    // Install-time asset pack.
    add("asset-slices/assets-master.apk", &split("assets", None));
    let assets = TocModule::new(
        "assets",
        1,
        vec![TocApk {
            path: "asset-slices/assets-master.apk".into(),
            split_id: "assets".into(),
            master: true,
            standalone: false,
            targeting: ApkTargeting::default(),
        }],
    );
    add("asset-slices/later-master.apk", &split("later", None));
    let later = TocModule::new(
        "later",
        2,
        vec![TocApk::master("asset-slices/later-master.apk")],
    );
    entries.push(("toc.pb".into(), toc(PKG, &[v1, v2, v3], &[assets, later])));
    zip(entries)
}

#[test]
fn apk_set_installs_the_variant_and_splits_for_this_pc() {
    let env = Env::new("apks");
    let all = ["armeabi-v7a", "arm64-v8a", "x86", "x86_64"];
    let apks = env.write("app.apks", &apk_set(&all));
    let r = env.store.install(&[apks]).unwrap();
    assert_eq!(r.record.abi.as_deref(), Some("x86_64"));
    // Variant 2 (API 33 and later), the x86_64 splits, every density and
    // language split, the install-time modules and their dependency, the
    // install-time asset pack.
    assert_eq!(
        r.record.splits,
        [
            "assets",
            "config.fr",
            "config.he",
            "config.mdpi",
            "config.x86_64",
            "config.xhdpi",
            "config.xxhdpi",
            "feat",
            "feat.config.x86_64",
            "lib",
            "v2"
        ]
    );
    let app = env.store.app_dir(PKG);
    assert!(app.join("lib").join("x86_64").join("libtest.so").is_file());
    assert!(!app.join("lib").join("arm64").exists());
}

#[test]
fn apk_set_prefers_x86_64_then_arm64() {
    let env = Env::new("apks-arm");
    let apks = env.write("arm.apks", &apk_set(&["armeabi-v7a", "arm64-v8a"]));
    let r = env.store.install(&[apks]).unwrap();
    assert_eq!(r.record.abi.as_deref(), Some("arm64-v8a"));
    assert!(r.record.splits.contains(&"config.arm64_v8a".to_string()));
    assert!(
        r.record
            .splits
            .contains(&"feat.config.arm64_v8a".to_string())
    );
    assert!(!r.record.splits.iter().any(|s| s.contains("armeabi")));

    let apks = env.write("arm32.apks", &apk_set(&["armeabi-v7a", "x86"]));
    let e = env.store.install(&[apks]).unwrap_err();
    assert_eq!(e.code, Code::IncompatibleAbi, "{e}");
    assert!(e.message.contains("armeabi-v7a"), "{e}");
}

#[test]
fn apk_set_for_a_newer_android_is_refused() {
    let env = Env::new("apks-sdk");
    let mut entries = vec![("base.apk".to_string(), signed(&base()))];
    let v = TocVariant {
        number: 1,
        sdk: sdk_dim(&[40], &[]),
        abi: None,
        density: None,
        modules: vec![TocModule::new("base", 1, vec![TocApk::master("base.apk")])],
    };
    entries.push(("toc.pb".into(), toc(PKG, &[v], &[])));
    let e = env
        .store
        .install(&[env.write("new.apks", &zip(entries))])
        .unwrap_err();
    assert_eq!(e.code, Code::SdkTooNew, "{e}");

    // A table of contents naming a file the archive lacks.
    let v = TocVariant {
        number: 1,
        sdk: sdk_dim(&[21], &[]),
        abi: None,
        density: None,
        modules: vec![TocModule::new("base", 1, vec![TocApk::master("gone.apk")])],
    };
    let entries = vec![("toc.pb".to_string(), toc(PKG, &[v], &[]))];
    let e = env
        .store
        .install(&[env.write("gone.apks", &zip(entries))])
        .unwrap_err();
    assert_eq!(e.code, Code::InvalidArchive, "{e}");
}

#[test]
fn table_of_contents_selection() {
    let all = ["armeabi-v7a", "arm64-v8a", "x86_64"];
    let raw = apk_set(&all);
    let a = andruna_pkg::zip::Archive::parse(&raw).unwrap();
    let toc = Toc::parse(&a.read_name("toc.pb").unwrap().unwrap()).unwrap();
    assert_eq!(toc.package, PKG);
    assert_eq!(toc.variants.len(), 3);
    let pc = DeviceSpec {
        abis: vec!["x86_64".into(), "arm64-v8a".into()],
        sdk: 37,
        density: 160,
        features: Vec::new(),
    };
    let s = bundle::select(&toc, &pc).unwrap();
    assert_eq!(s.variant, 2);
    assert!(
        s.paths
            .iter()
            .all(|p| p.starts_with("splits-2/") || p.starts_with("asset-slices/assets"))
    );
    // An old device gets the standalone APK for its ABI.
    let old = DeviceSpec {
        abis: vec!["arm64-v8a".into()],
        sdk: 19,
        ..pc.clone()
    };
    let s = bundle::select(&toc, &old).unwrap();
    assert_eq!(s.variant, 0);
    assert!(
        s.paths
            .contains(&"standalones/standalone-arm64-v8a.apk".to_string())
    );
    assert!(!s.paths.iter().any(|p| p.contains("x86_64")));
    // API 30: the variant from API 21.
    let mid = DeviceSpec { sdk: 30, ..pc };
    assert_eq!(bundle::select(&toc, &mid).unwrap().variant, 1);
}

fn xapk(package_in_obb_path: &str, obb: &[u8], version: u32) -> Vec<u8> {
    xapk_writer(package_in_obb_path, obb, version).finish()
}

fn xapk_writer(package_in_obb_path: &str, obb: &[u8], version: u32) -> ZipWriter {
    let mut b = base();
    b.version_code = version;
    let mk = |name: &str, abi: Option<&str>| {
        let mut s = split(name, abi);
        s.version_code = version;
        s
    };
    let obb_path =
        format!("Android/obb/{package_in_obb_path}/main.{version}.{package_in_obb_path}.obb");
    let manifest = serde_json::json!({
        "xapk_version": 2,
        "package_name": PKG,
        "version_code": version.to_string(),
        "split_apks": [
            {"file": "org.example.bundle.apk", "id": "base"},
            {"file": "config.x86_64.apk", "id": "config.x86_64"},
            {"file": "config.arm64_v8a.apk", "id": "config.arm64_v8a"},
            {"file": "config.xxhdpi.apk", "id": "config.xxhdpi"}
        ],
        "expansions": [
            {"file": obb_path, "install_location": "EXTERNAL_STORAGE", "install_path": obb_path}
        ]
    });
    let mut w = ZipWriter::new();
    w.add(ZipEntry::deflated(
        "manifest.json",
        serde_json::to_vec(&manifest).unwrap(),
    ));
    w.add(ZipEntry::stored("org.example.bundle.apk", signed(&b)));
    w.add(ZipEntry::stored(
        "config.x86_64.apk",
        signed(&mk("config.x86_64", Some("x86_64"))),
    ));
    w.add(ZipEntry::stored(
        "config.arm64_v8a.apk",
        signed(&mk("config.arm64_v8a", Some("arm64-v8a"))),
    ));
    w.add(ZipEntry::stored(
        "config.xxhdpi.apk",
        signed(&mk("config.xxhdpi", None)),
    ));
    w.add(ZipEntry::stored("icon.png", vec![0; 16]));
    w.add(ZipEntry::deflated(&obb_path, obb.to_vec()));
    w
}

#[test]
fn zip64_xapk_installs_and_a_zip64_apk_is_refused() {
    let env = Env::new("zip64");
    let obb: Vec<u8> = (0..300_000u32).map(|i| (i % 241) as u8).collect();
    let bytes = xapk_writer(PKG, &obb, 1).finish_zip64();
    let r = env.store.install(&[env.write("b.xapk", &bytes)]).unwrap();
    assert_eq!(r.obbs, 1);
    assert_eq!(r.record.splits, ["config.x86_64", "config.xxhdpi"]);
    let dir = obb_dir(&env.store.data_dir(PKG), PKG);
    assert!(std::fs::read(dir.join(format!("main.1.{PKG}.obb"))).unwrap() == obb);

    // A file with a manifest is an APK, whatever its name: Android does
    // not read zip64, so neither does the install.
    let mut w = ZipWriter::new();
    w.add(ZipEntry::stored("AndroidManifest.xml", vec![0; 8]));
    w.add(ZipEntry::stored("classes.dex", vec![0; 8]));
    let apk = w.finish_zip64();
    for name in ["zip64.apk", "zip64.zip"] {
        let e = env.store.install(&[env.write(name, &apk)]).unwrap_err();
        assert_eq!(e.code, Code::InvalidArchive, "{e}");
        assert!(e.message.contains("zip64"), "{e}");
    }
    assert_eq!(env.store.get(PKG).unwrap().version_code, 1);
}

/// One stored entry of [`write_big_xapk`]: its local record is written to
/// `out` and its central directory entry is added to `cd`. Sizes and the
/// offset go into zip64 fields only where they do not fit 32 bits, as
/// most writers do.
fn stored_entry(
    out: &mut (impl std::io::Write + std::io::Seek),
    cd: &mut Vec<u8>,
    name: &str,
    size: u64,
    mut fill: impl FnMut(&mut [u8], u64),
) {
    use std::io::SeekFrom;
    let offset = out.stream_position().unwrap();
    let big = size >= u32::MAX as u64;
    let short = if big { u32::MAX } else { size as u32 };
    let header = |crc: u32| {
        let mut h = Vec::new();
        h.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        h.extend_from_slice(&45u16.to_le_bytes());
        h.extend_from_slice(&[0; 6]); // flags, method, time
        h.extend_from_slice(&0x21u16.to_le_bytes());
        h.extend_from_slice(&crc.to_le_bytes());
        h.extend_from_slice(&short.to_le_bytes());
        h.extend_from_slice(&short.to_le_bytes());
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&(if big { 20u16 } else { 0 }).to_le_bytes());
        h.extend_from_slice(name.as_bytes());
        if big {
            h.extend_from_slice(&1u16.to_le_bytes());
            h.extend_from_slice(&16u16.to_le_bytes());
            h.extend_from_slice(&size.to_le_bytes());
            h.extend_from_slice(&size.to_le_bytes());
        }
        h
    };
    out.write_all(&header(0)).unwrap();
    let mut crc = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 4 << 20];
    let mut done = 0u64;
    while done < size {
        let n = buf.len().min((size - done) as usize);
        fill(&mut buf[..n], done);
        crc.update(&buf[..n]);
        out.write_all(&buf[..n]).unwrap();
        done += n as u64;
    }
    let crc = crc.finalize();
    let end = out.stream_position().unwrap();
    out.seek(SeekFrom::Start(offset)).unwrap();
    out.write_all(&header(crc)).unwrap();
    out.seek(SeekFrom::Start(end)).unwrap();

    let far = offset >= u32::MAX as u64;
    let wide: u16 = (if big { 16 } else { 0 }) + (if far { 8 } else { 0 });
    cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    cd.extend_from_slice(&45u16.to_le_bytes());
    cd.extend_from_slice(&45u16.to_le_bytes());
    cd.extend_from_slice(&[0; 6]);
    cd.extend_from_slice(&0x21u16.to_le_bytes());
    cd.extend_from_slice(&crc.to_le_bytes());
    cd.extend_from_slice(&short.to_le_bytes());
    cd.extend_from_slice(&short.to_le_bytes());
    cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
    cd.extend_from_slice(&(if wide > 0 { wide + 4 } else { 0 }).to_le_bytes());
    cd.extend_from_slice(&[0; 12]); // comment, disk, attributes
    cd.extend_from_slice(&(if far { u32::MAX } else { offset as u32 }).to_le_bytes());
    cd.extend_from_slice(name.as_bytes());
    if wide > 0 {
        cd.extend_from_slice(&1u16.to_le_bytes());
        cd.extend_from_slice(&wide.to_le_bytes());
        if big {
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
        }
        if far {
            cd.extend_from_slice(&offset.to_le_bytes());
        }
    }
}

/// The content of the big expansion file at `at`.
fn big_obb_fill(buf: &mut [u8], at: u64) {
    for (i, b) in buf.iter_mut().enumerate() {
        let p = at + i as u64;
        *b = (p ^ (p >> 20)) as u8;
    }
}

const BIG_OBB: u64 = (4 << 30) + (3 << 20) + 17;

/// Writes an XAPK whose expansion file is larger than 4 GiB and comes
/// first, so its sizes and every later entry's offset need zip64.
fn write_big_xapk(path: &Path) {
    let obb_path = format!("Android/obb/{PKG}/main.1.{PKG}.obb");
    let manifest = serde_json::json!({
        "xapk_version": 2,
        "package_name": PKG,
        "version_code": "1",
        "split_apks": [{"file": "org.example.bundle.apk", "id": "base"}],
        "expansions": [
            {"file": obb_path, "install_location": "EXTERNAL_STORAGE", "install_path": obb_path}
        ]
    });
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut cd = Vec::new();
    stored_entry(&mut out, &mut cd, &obb_path, BIG_OBB, big_obb_fill);
    let mut small = |name: &str, data: Vec<u8>| {
        stored_entry(&mut out, &mut cd, name, data.len() as u64, |buf, at| {
            buf.copy_from_slice(&data[at as usize..at as usize + buf.len()]);
        });
    };
    small("manifest.json", serde_json::to_vec(&manifest).unwrap());
    small("org.example.bundle.apk", signed(&base()));
    use std::io::{Seek, Write};
    let cd_offset = out.stream_position().unwrap();
    out.write_all(&cd).unwrap();
    let record = out.stream_position().unwrap();
    let mut end = Vec::new();
    end.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
    end.extend_from_slice(&44u64.to_le_bytes());
    end.extend_from_slice(&45u16.to_le_bytes());
    end.extend_from_slice(&45u16.to_le_bytes());
    end.extend_from_slice(&[0; 8]);
    end.extend_from_slice(&3u64.to_le_bytes());
    end.extend_from_slice(&3u64.to_le_bytes());
    end.extend_from_slice(&(cd.len() as u64).to_le_bytes());
    end.extend_from_slice(&cd_offset.to_le_bytes());
    end.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
    end.extend_from_slice(&0u32.to_le_bytes());
    end.extend_from_slice(&record.to_le_bytes());
    end.extend_from_slice(&1u32.to_le_bytes());
    end.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    end.extend_from_slice(&[0; 4]);
    end.extend_from_slice(&3u16.to_le_bytes());
    end.extend_from_slice(&3u16.to_le_bytes());
    end.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    end.extend_from_slice(&u32::MAX.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    out.write_all(&end).unwrap();
    out.flush().unwrap();
}

/// The real case: a bundle file larger than 4 GiB. It writes and reads
/// about 13 GiB of disk, so it runs only when asked:
///
/// ```text
/// cargo test -p andruna-pkg --test bundles -- --ignored xapk_larger_than_4_gib
/// ```
#[test]
#[ignore = "writes about 13 GiB to the temporary directory"]
fn xapk_larger_than_4_gib_installs() {
    use std::io::Read;
    let env = Env::new("big");
    let file = env.dir.join("big.xapk");
    write_big_xapk(&file);
    assert!(std::fs::metadata(&file).unwrap().len() > 1 << 32);
    let r = env.store.install(std::slice::from_ref(&file)).unwrap();
    assert_eq!(r.obbs, 1);
    let dir = obb_dir(&env.store.data_dir(PKG), PKG);
    let obb = dir.join(format!("main.1.{PKG}.obb"));
    assert_eq!(std::fs::metadata(&obb).unwrap().len(), BIG_OBB);
    let mut f = std::fs::File::open(&obb).unwrap();
    let mut got = vec![0u8; 4 << 20];
    let mut want = vec![0u8; 4 << 20];
    let mut at = 0u64;
    while at < BIG_OBB {
        let n = got.len().min((BIG_OBB - at) as usize);
        f.read_exact(&mut got[..n]).unwrap();
        big_obb_fill(&mut want[..n], at);
        assert!(got[..n] == want[..n], "the file differs near {at}");
        at += n as u64;
    }
}

#[test]
fn xapk_installs_splits_and_expansion_files() {
    let env = Env::new("xapk");
    let obb: Vec<u8> = (0..200_000u32).map(|i| (i % 253) as u8).collect();
    let r = env
        .store
        .install(&[env.write("app.xapk", &xapk(PKG, &obb, 1))])
        .unwrap();
    assert_eq!(r.obbs, 1);
    assert_eq!(r.record.splits, ["config.x86_64", "config.xxhdpi"]);
    let dir = obb_dir(&env.store.data_dir(PKG), PKG);
    assert_eq!(files(&dir), [format!("main.1.{PKG}.obb")]);
    assert!(std::fs::read(dir.join(format!("main.1.{PKG}.obb"))).unwrap() == obb);
    // The OBB staging is gone.
    let data_root = env.dir.join("root").join("data");
    assert_eq!(files(&data_root), [PKG]);

    // An update replaces the expansion file of the same name and adds new
    // ones; the app's own files there stay.
    std::fs::write(dir.join("progress.dat"), b"kept").unwrap();
    let r = env
        .store
        .install(&[env.write("app2.xapk", &xapk(PKG, b"second", 2))])
        .unwrap();
    assert!(r.updated);
    assert_eq!(
        files(&dir),
        [
            format!("main.1.{PKG}.obb"),
            format!("main.2.{PKG}.obb"),
            "progress.dat".to_string()
        ]
    );

    // An expansion file for another app: refused, nothing changes.
    let e = env
        .store
        .install(&[env.write("bad.xapk", &xapk("org.example.other", b"x", 3))])
        .unwrap_err();
    assert_eq!(e.code, Code::MixedPackages, "{e}");
    assert_eq!(env.store.get(PKG).unwrap().version_code, 2);
    assert!(!obb_dir(&env.store.data_dir(PKG), "org.example.other").exists());
}

/// The app can make a link of its own data directory: an update through it
/// and an uninstall change nothing where it leads.
#[test]
fn a_link_in_the_place_of_the_data_is_not_followed() {
    let env = Env::new("datalink");
    env.store
        .install(&[env.write("app.xapk", &xapk(PKG, b"first", 1))])
        .unwrap();
    let other = env.dir.join("other");
    let obb = obb_dir(&other, PKG);
    std::fs::create_dir_all(&obb).unwrap();
    let theirs = obb.join(format!("main.2.{PKG}.obb"));
    std::fs::write(&theirs, b"the user's").unwrap();
    let data = env.store.data_dir(PKG);
    std::fs::remove_dir_all(&data).unwrap();
    let o = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&data)
        .arg(&other)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");

    env.store
        .install(&[env.write("app2.xapk", &xapk(PKG, b"second", 2))])
        .unwrap_err();
    assert_eq!(env.store.get(PKG).unwrap().version_code, 1);
    assert_eq!(std::fs::read(&theirs).unwrap(), b"the user's");
    env.store.uninstall(PKG, false).unwrap();
    assert!(std::fs::symlink_metadata(&data).is_err());
    assert_eq!(std::fs::read(&theirs).unwrap(), b"the user's");
    assert_eq!(files(&obb), [format!("main.2.{PKG}.obb")]);
}

#[test]
fn xapk_without_an_expansion_list() {
    let env = Env::new("xapk1");
    let manifest = serde_json::json!({"package_name": PKG, "version_code": "1"});
    let obb_path = format!("Android/obb/{PKG}/patch.1.{PKG}.obb");
    let bytes = zip(vec![
        (
            "manifest.json".into(),
            serde_json::to_vec(&manifest).unwrap(),
        ),
        (format!("{PKG}.apk"), signed(&base())),
        (obb_path, b"patch".to_vec()),
    ]);
    let r = env.store.install(&[env.write("v1.xapk", &bytes)]).unwrap();
    assert_eq!(r.obbs, 1);
    let dir = obb_dir(&env.store.data_dir(PKG), PKG);
    assert_eq!(
        std::fs::read(dir.join(format!("patch.1.{PKG}.obb"))).unwrap(),
        b"patch"
    );
    // Inspecting does not extract expansion files.
    let i = env.store.inspect(&[env.dir.join("v1.xapk")], "en").unwrap();
    assert_eq!(i.set.package(), PKG);
}

#[test]
fn apkm_and_zip_of_splits() {
    let env = Env::new("apkm");
    let bytes = zip(vec![
        (
            "info.json".into(),
            br#"{"pname":"org.example.bundle"}"#.to_vec(),
        ),
        ("base.apk".into(), signed(&base())),
        (
            "split_config.he.apk".into(),
            signed(&split("config.he", None)),
        ),
        (
            "split_config.x86_64.apk".into(),
            signed(&split("config.x86_64", Some("x86_64"))),
        ),
    ]);
    let r = env.store.install(&[env.write("app.apkm", &bytes)]).unwrap();
    assert_eq!(r.record.splits, ["config.he", "config.x86_64"]);
    // The same files as a plain zip.
    let r = env.store.install(&[env.write("app.zip", &bytes)]).unwrap();
    assert!(r.updated);
}

#[test]
fn encrypted_bundles_are_refused() {
    let env = Env::new("encrypted");
    // Not a zip at all.
    let noise: Vec<u8> = (0..4096u32).map(|i| (i * 31 % 256) as u8).collect();
    let e = env
        .store
        .install(&[env.write("app.apkm", &noise)])
        .unwrap_err();
    assert_eq!(e.code, Code::EncryptedBundle, "{e}");
    // A zip whose APKs are not zip files (their contents encrypted).
    let bytes = zip(vec![
        ("info.json".into(), b"{}".to_vec()),
        ("base.apk".into(), noise.clone()),
    ]);
    for name in ["enc.apkm", "enc.xapk", "enc.zip"] {
        let e = env.store.install(&[env.write(name, &bytes)]).unwrap_err();
        assert_eq!(e.code, Code::EncryptedBundle, "{name}: {e}");
    }
    // Zip encryption (flag bit 0 in the local and central headers).
    let mut bytes = zip(vec![("base.apk".into(), signed(&base()))]);
    let a = andruna_pkg::zip::Archive::parse(&bytes).unwrap();
    let local = a.entries()[0].local_offset as usize;
    let cd = a.cd_offset() as usize;
    bytes[local + 6] |= 1;
    bytes[cd + 8] |= 1;
    let e = env
        .store
        .install(&[env.write("zipcrypto.apks", &bytes)])
        .unwrap_err();
    assert_eq!(e.code, Code::EncryptedBundle, "{e}");
    // A plain APK that is not a zip stays a damaged APK.
    let e = env
        .store
        .install(&[env.write("junk.apk", &noise)])
        .unwrap_err();
    assert_eq!(e.code, Code::InvalidArchive, "{e}");
    assert!(env.store.list().is_empty());
}

#[test]
fn several_files_are_one_install() {
    let env = Env::new("session");
    let b = env.write("base.apk", &signed(&base()));
    let x64 = env.write("x64.apk", &signed(&split("config.x86_64", Some("x86_64"))));
    let he = env.write("he.apk", &signed(&split("config.he", None)));
    let r = env
        .store
        .install(&[he.clone(), b.clone(), x64.clone()])
        .unwrap();
    assert_eq!(r.record.splits, ["config.he", "config.x86_64"]);

    // Files of another app among them.
    let other = env.write("other.apk", &signed(&ApkSpec::new("org.example.other")));
    let e = env.store.install(&[b.clone(), other.clone()]).unwrap_err();
    assert_eq!(e.code, Code::MixedPackages, "{e}");
    assert!(e.message.contains("org.example.other"), "{e}");
    // A split of another app.
    let mut foreign = ApkSpec::split_of(&ApkSpec::new("org.example.other"), "config.fr");
    foreign.version_code = 1;
    let foreign = env.write("foreign.apk", &signed(&foreign));
    let e = env.store.install(&[b.clone(), foreign]).unwrap_err();
    assert_eq!(e.code, Code::MixedPackages, "{e}");
    // A split signed by another key.
    let fr = split("config.fr", None).build(&SignConfig::new(other_key().clone()));
    let fr = env.write("fr.apk", &fr);
    let e = env.store.install(&[b.clone(), fr]).unwrap_err();
    assert_eq!(e.code, Code::MixedSigners, "{e}");
    // Splits only.
    let e = env.store.install(&[x64.clone(), he.clone()]).unwrap_err();
    assert_eq!(e.code, Code::MissingBase, "{e}");
    // An APK and a bundle of the same app together.
    let bundle = env.write(
        "splits.zip",
        &zip(vec![("fr.apk".into(), signed(&split("config.fr", None)))]),
    );
    let r = env.store.install(&[b, bundle]).unwrap();
    assert_eq!(r.record.splits, ["config.fr"]);
    // Nothing of the refused installs is left behind.
    assert_eq!(env.store.list().len(), 1);
}
