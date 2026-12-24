//! A builder for small test APKs: manifest, resources (localized label,
//! PNG or adaptive icon), activities, permissions, native libraries, code,
//! and split APKs.

use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};

use super::arscw::{TableBuilder, Val};
use super::axmlw::{XmlAttr, XmlElement, XmlValue, write_xml};
use super::sign::{SignConfig, sign};
use super::zipw::ZipEntry;
use crate::manifest::{
    ACTION_MAIN, ACTION_VIEW, CATEGORY_BROWSABLE, CATEGORY_DEFAULT, CATEGORY_LAUNCHER, attr,
};

/// The launcher icon of a test APK.
#[derive(Clone, Debug)]
pub enum IconSpec {
    None,
    /// A legacy PNG icon: a filled circle of this ARGB color.
    Png(u32),
    /// An adaptive icon: a background color and a vector foreground (a
    /// circle of radius 20 at the center of the 108 viewport), with a PNG
    /// fallback for older platforms.
    Adaptive {
        background: u32,
        foreground: u32,
    },
}

#[derive(Clone, Debug)]
pub struct ActivitySpec {
    /// Class name as written in the manifest (`.Main` or fully qualified).
    pub name: String,
    pub launcher: bool,
    pub enabled: bool,
    /// URI schemes of a BROWSABLE VIEW filter; with any, it is exported.
    pub schemes: Vec<String>,
}

impl ActivitySpec {
    pub fn launcher(name: &str) -> Self {
        Self {
            name: name.into(),
            launcher: true,
            enabled: true,
            schemes: Vec::new(),
        }
    }
    /// An exported activity a browser may open with links of `schemes`.
    pub fn links(name: &str, schemes: &[&str]) -> Self {
        Self {
            schemes: schemes.iter().map(|s| s.to_string()).collect(),
            ..Self::plain(name)
        }
    }
    pub fn plain(name: &str) -> Self {
        Self {
            name: name.into(),
            launcher: false,
            enabled: true,
            schemes: Vec::new(),
        }
    }
}

/// A service with the XML resource that describes what it offers.
#[derive(Clone, Debug)]
pub struct ServiceSpec {
    pub name: String,
    /// The action of its intent filter, and the name of its meta-data.
    pub action: String,
    pub meta: String,
    /// The resource's document.
    pub xml: XmlElement,
}

impl ServiceSpec {
    /// An account authenticator of `account_type`.
    pub fn authenticator(name: &str, account_type: &str) -> Self {
        let a = crate::accounts::AUTHENTICATOR;
        Self {
            name: name.into(),
            action: a.into(),
            meta: a.into(),
            xml: XmlElement::new("account-authenticator").attr(XmlAttr::android_str(
                "accountType",
                crate::accounts::attr::ACCOUNT_TYPE,
                account_type,
            )),
        }
    }

    /// A sync adapter of `authority` for accounts of `account_type`.
    pub fn sync_adapter(name: &str, account_type: &str, authority: &str) -> Self {
        let a = crate::accounts::SYNC_ADAPTER;
        Self {
            name: name.into(),
            action: a.into(),
            meta: a.into(),
            xml: XmlElement::new("sync-adapter")
                .attr(XmlAttr::android_str(
                    "contentAuthority",
                    crate::accounts::attr::CONTENT_AUTHORITY,
                    authority,
                ))
                .attr(XmlAttr::android_str(
                    "accountType",
                    crate::accounts::attr::ACCOUNT_TYPE,
                    account_type,
                )),
        }
    }
}

/// What `<application>` says about backups ([`crate::backup_rules`]).
#[derive(Clone, Debug, Default)]
pub struct BackupSpec {
    /// `android:allowBackup`; none: no attribute.
    pub allow: Option<bool>,
    /// `android:fullBackupContent` as a boolean.
    pub full_backup: Option<bool>,
    /// The document of `android:fullBackupContent`.
    pub full_backup_rules: Option<XmlElement>,
    /// The document of `android:dataExtractionRules`.
    pub extraction_rules: Option<XmlElement>,
    pub restore_any_version: bool,
}

#[derive(Clone, Debug)]
pub struct ApkSpec {
    pub package: String,
    pub version_code: u32,
    pub version_name: String,
    pub min_sdk: u32,
    pub target_sdk: u32,
    /// Label per qualifier (`""` default, `iw`, `fr-rCA`, ...).
    pub labels: Vec<(String, String)>,
    pub icon: IconSpec,
    pub activities: Vec<ActivitySpec>,
    pub services: Vec<ServiceSpec>,
    pub permissions: Vec<String>,
    /// `<uses-permission android:maxSdkVersion>`: name and level.
    pub permissions_until: Vec<(String, u32)>,
    /// `<permission>` elements: name, protection level, and the digests of
    /// `android:knownCerts` (a string array resource; none: no attribute).
    pub declared: Vec<(String, u32, Vec<String>)>,
    /// `lib/<abi>/libtest.so` for each ABI.
    pub native_abis: Vec<String>,
    pub extract_native_libs: bool,
    /// `classes.dex`; without it the manifest says `hasCode="false"`.
    pub dex: Option<Vec<u8>>,
    /// Set for a split APK (`config.x86_64`, `config.he`, ...).
    pub split: Option<String>,
    pub extra: Vec<ZipEntry>,
    /// Store `resources.arsc` compressed (an alignment error from API 30).
    pub compress_resources: bool,
    /// `<application android:isSplitRequired="true">`.
    pub is_split_required: bool,
    /// The `com.android.vending.splits.required` meta-data set to true.
    pub splits_required_meta: bool,
    /// `<manifest android:requiredSplitTypes>`.
    pub required_split_types: Vec<String>,
    /// `<manifest android:splitTypes>`.
    pub split_types: Vec<String>,
    pub backup: BackupSpec,
}

impl ApkSpec {
    pub fn new(package: &str) -> Self {
        Self {
            package: package.into(),
            version_code: 1,
            version_name: "1.0".into(),
            min_sdk: 24,
            target_sdk: 34,
            labels: vec![
                ("".into(), "Test App".into()),
                ("iw".into(), "\u{05d9}\u{05d9}\u{05e9}\u{05d5}\u{05dd} \u{05d1}\u{05d3}\u{05d9}\u{05e7}\u{05d4}".into()),
            ],
            icon: IconSpec::Adaptive {
                background: 0xFF1E88E5,
                foreground: 0xFFFFFFFF,
            },
            activities: vec![ActivitySpec::launcher(".MainActivity")],
            services: Vec::new(),
            permissions: vec!["android.permission.INTERNET".into()],
            permissions_until: Vec::new(),
            declared: Vec::new(),
            native_abis: Vec::new(),
            extract_native_libs: true,
            dex: None,
            split: None,
            extra: Vec::new(),
            compress_resources: false,
            is_split_required: false,
            splits_required_meta: false,
            required_split_types: Vec::new(),
            split_types: Vec::new(),
            backup: BackupSpec::default(),
        }
    }

    /// A config split of this package.
    pub fn split_of(base: &ApkSpec, split: &str) -> Self {
        let mut s = Self::new(&base.package);
        s.version_code = base.version_code;
        s.version_name = base.version_name.clone();
        s.split = Some(split.into());
        s.labels = Vec::new();
        s.icon = IconSpec::None;
        s.activities = Vec::new();
        s.permissions = Vec::new();
        s.declared = Vec::new();
        s
    }

    fn manifest(
        &self,
        label: Option<u32>,
        icon: Option<u32>,
        certs: &[Option<u32>],
        services: &[u32],
        backup: &[Option<u32>; 2],
    ) -> Vec<u8> {
        let mut m = XmlElement::new("manifest")
            .attr(XmlAttr::plain_str("package", &self.package))
            .attr(XmlAttr::android_int(
                "versionCode",
                attr::VERSION_CODE,
                self.version_code,
            ))
            .attr(XmlAttr::android_str(
                "versionName",
                attr::VERSION_NAME,
                &self.version_name,
            ));
        if let Some(s) = &self.split {
            m = m.attr(XmlAttr::plain_str("split", s));
        }
        if !self.required_split_types.is_empty() {
            m = m.attr(XmlAttr::android_str(
                "requiredSplitTypes",
                attr::REQUIRED_SPLIT_TYPES,
                &self.required_split_types.join(","),
            ));
        }
        if !self.split_types.is_empty() {
            m = m.attr(XmlAttr::android_str(
                "splitTypes",
                attr::SPLIT_TYPES,
                &self.split_types.join(","),
            ));
        }
        m = m.child(
            XmlElement::new("uses-sdk")
                .attr(XmlAttr::android_int(
                    "minSdkVersion",
                    attr::MIN_SDK_VERSION,
                    self.min_sdk,
                ))
                .attr(XmlAttr::android_int(
                    "targetSdkVersion",
                    attr::TARGET_SDK_VERSION,
                    self.target_sdk,
                )),
        );
        for p in &self.permissions {
            m = m.child(
                XmlElement::new("uses-permission").attr(XmlAttr::android_str(
                    "name",
                    attr::NAME,
                    p,
                )),
            );
        }
        for (name, max) in &self.permissions_until {
            m = m.child(
                XmlElement::new("uses-permission")
                    .attr(XmlAttr::android_str("name", attr::NAME, name))
                    .attr(XmlAttr::android_int(
                        "maxSdkVersion",
                        attr::MAX_SDK_VERSION,
                        *max,
                    )),
            );
        }
        for ((name, level, _), certs) in self.declared.iter().zip(certs) {
            let mut p = XmlElement::new("permission")
                .attr(XmlAttr::android_str("name", attr::NAME, name))
                .attr(XmlAttr::android_int(
                    "protectionLevel",
                    attr::PROTECTION_LEVEL,
                    *level,
                ));
            if let Some(id) = certs {
                p = p.attr(XmlAttr::android_ref("knownCerts", attr::KNOWN_CERTS, *id));
            }
            m = m.child(p);
        }
        let mut app = XmlElement::new("application")
            .attr(XmlAttr::android_bool(
                "hasCode",
                attr::HAS_CODE,
                self.dex.is_some(),
            ))
            .attr(XmlAttr::android_bool(
                "extractNativeLibs",
                attr::EXTRACT_NATIVE_LIBS,
                self.extract_native_libs,
            ));
        if let Some(l) = label {
            app = app.attr(XmlAttr::android_ref("label", attr::LABEL, l));
        }
        use crate::backup_rules::attr as backup_attr;
        if let Some(v) = self.backup.allow {
            app = app.attr(XmlAttr::android_bool(
                "allowBackup",
                backup_attr::ALLOW_BACKUP,
                v,
            ));
        }
        if self.backup.restore_any_version {
            app = app.attr(XmlAttr::android_bool(
                "restoreAnyVersion",
                backup_attr::RESTORE_ANY_VERSION,
                true,
            ));
        }
        if let Some(v) = self.backup.full_backup {
            app = app.attr(XmlAttr::android_bool(
                "fullBackupContent",
                backup_attr::FULL_BACKUP_CONTENT,
                v,
            ));
        }
        if let Some(id) = backup[0] {
            app = app.attr(XmlAttr::android_ref(
                "fullBackupContent",
                backup_attr::FULL_BACKUP_CONTENT,
                id,
            ));
        }
        if let Some(id) = backup[1] {
            app = app.attr(XmlAttr::android_ref(
                "dataExtractionRules",
                backup_attr::DATA_EXTRACTION_RULES,
                id,
            ));
        }
        if self.is_split_required {
            app = app.attr(XmlAttr::android_bool(
                "isSplitRequired",
                attr::IS_SPLIT_REQUIRED,
                true,
            ));
        }
        if self.splits_required_meta {
            app = app.child(
                XmlElement::new("meta-data")
                    .attr(XmlAttr::android_str(
                        "name",
                        attr::NAME,
                        crate::manifest::META_SPLITS_REQUIRED,
                    ))
                    .attr(XmlAttr::android_bool("value", attr::VALUE, true)),
            );
        }
        if let Some(i) = icon {
            app = app.attr(XmlAttr::android_ref("icon", attr::ICON, i));
        }
        for a in &self.activities {
            let mut el = XmlElement::new("activity")
                .attr(XmlAttr::android_str("name", attr::NAME, &a.name))
                .attr(XmlAttr::android_bool(
                    "exported",
                    attr::EXPORTED,
                    a.launcher || !a.schemes.is_empty(),
                ))
                .attr(XmlAttr::android(
                    "enabled",
                    attr::ENABLED,
                    XmlValue::Bool(a.enabled),
                ));
            if a.launcher {
                el = el.child(
                    XmlElement::new("intent-filter")
                        .child(XmlElement::new("action").attr(XmlAttr::android_str(
                            "name",
                            attr::NAME,
                            ACTION_MAIN,
                        )))
                        .child(XmlElement::new("category").attr(XmlAttr::android_str(
                            "name",
                            attr::NAME,
                            CATEGORY_LAUNCHER,
                        ))),
                );
            }
            if !a.schemes.is_empty() {
                let named = |tag: &str, v: &str| {
                    XmlElement::new(tag).attr(XmlAttr::android_str("name", attr::NAME, v))
                };
                let mut f = XmlElement::new("intent-filter")
                    .child(named("action", ACTION_VIEW))
                    .child(named("category", CATEGORY_DEFAULT))
                    .child(named("category", CATEGORY_BROWSABLE));
                for s in &a.schemes {
                    f = f.child(XmlElement::new("data").attr(XmlAttr::android_str(
                        "scheme",
                        attr::SCHEME,
                        s,
                    )));
                }
                el = el.child(f);
            }
            app = app.child(el);
        }
        for (s, id) in self.services.iter().zip(services) {
            let named = |tag: &str, v: &str| {
                XmlElement::new(tag).attr(XmlAttr::android_str("name", attr::NAME, v))
            };
            app = app.child(
                named("service", &s.name)
                    .attr(XmlAttr::android_bool("exported", attr::EXPORTED, true))
                    .child(XmlElement::new("intent-filter").child(named("action", &s.action)))
                    .child(named("meta-data", &s.meta).attr(XmlAttr::android_ref(
                        "resource",
                        attr::RESOURCE,
                        *id,
                    ))),
            );
        }
        write_xml(&m.child(app), false)
    }

    /// The archive entries, unsigned.
    pub fn entries(&self) -> Vec<ZipEntry> {
        let mut t = TableBuilder::new(&self.package);
        let mut files = Vec::new();
        let label = (!self.labels.is_empty()).then(|| {
            let vals: Vec<(&str, Val)> = self
                .labels
                .iter()
                .map(|(q, l)| (q.as_str(), Val::Str(l.clone())))
                .collect();
            t.add("string", "app_name", &vals)
        });
        let icon = match &self.icon {
            IconSpec::None => None,
            IconSpec::Png(c) => {
                files.push(ZipEntry::stored(
                    "res/mipmap-xxxhdpi/ic_launcher.png",
                    circle_png(192, *c),
                ));
                Some(t.add(
                    "mipmap",
                    "ic_launcher",
                    &[(
                        "xxxhdpi",
                        Val::Str("res/mipmap-xxxhdpi/ic_launcher.png".into()),
                    )],
                ))
            }
            IconSpec::Adaptive {
                background,
                foreground,
            } => {
                let bg = t.add("color", "ic_bg", &[("", Val::Color(*background))]);
                let fg_color = t.add("color", "ic_fg", &[("", Val::Color(*foreground))]);
                let fg = t.add(
                    "drawable",
                    "ic_fg",
                    &[("", Val::Str("res/drawable/ic_fg.xml".into()))],
                );
                let vector = XmlElement::new("vector")
                    .attr(XmlAttr::android(
                        "width",
                        0x0101_0159,
                        XmlValue::Dimension((108 << 8) | 1),
                    ))
                    .attr(XmlAttr::android(
                        "height",
                        0x0101_0155,
                        XmlValue::Dimension((108 << 8) | 1),
                    ))
                    .attr(XmlAttr::android(
                        "viewportWidth",
                        0x0101_0402,
                        XmlValue::Float(108.0),
                    ))
                    .attr(XmlAttr::android(
                        "viewportHeight",
                        0x0101_0403,
                        XmlValue::Float(108.0),
                    ))
                    .child(
                        XmlElement::new("path")
                            .attr(XmlAttr::android(
                                "fillColor",
                                0x0101_0404,
                                XmlValue::Ref(fg_color),
                            ))
                            .attr(XmlAttr::android_str(
                                "pathData",
                                0x0101_0405,
                                "M54,34a20,20 0 1,1 0,40a20,20 0 1,1 0,-40z",
                            )),
                    );
                files.push(ZipEntry::deflated(
                    "res/drawable/ic_fg.xml",
                    write_xml(&vector, false),
                ));
                let adaptive = XmlElement::new("adaptive-icon")
                    .child(XmlElement::new("background").attr(XmlAttr::android_ref(
                        "drawable",
                        0x0101_0199,
                        bg,
                    )))
                    .child(XmlElement::new("foreground").attr(XmlAttr::android_ref(
                        "drawable",
                        0x0101_0199,
                        fg,
                    )));
                files.push(ZipEntry::deflated(
                    "res/mipmap-anydpi-v26/ic_launcher.xml",
                    write_xml(&adaptive, false),
                ));
                files.push(ZipEntry::stored(
                    "res/mipmap-xxxhdpi/ic_launcher.png",
                    circle_png(192, *background),
                ));
                Some(t.add(
                    "mipmap",
                    "ic_launcher",
                    &[
                        (
                            "xxxhdpi",
                            Val::Str("res/mipmap-xxxhdpi/ic_launcher.png".into()),
                        ),
                        (
                            "anydpi-v26",
                            Val::Str("res/mipmap-anydpi-v26/ic_launcher.xml".into()),
                        ),
                    ],
                ))
            }
        };
        let certs: Vec<Option<u32>> = self
            .declared
            .iter()
            .enumerate()
            .map(|(i, (_, _, certs))| {
                let items: Vec<(u32, Val)> = (0x0200_0000u32..)
                    .zip(certs)
                    .map(|(n, c)| (n, Val::Str(c.clone())))
                    .collect();
                (!items.is_empty())
                    .then(|| t.add_bag("array", &format!("certs{i}"), &[("", 0, &items)]))
            })
            .collect();
        let services: Vec<u32> = self
            .services
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let path = format!("res/xml/service{i}.xml");
                files.push(ZipEntry::deflated(&path, write_xml(&s.xml, false)));
                t.add("xml", &format!("service{i}"), &[("", Val::Str(path))])
            })
            .collect();
        let mut rules = |name: &str, xml: &Option<XmlElement>| {
            xml.as_ref().map(|x| {
                let path = format!("res/xml/{name}.xml");
                files.push(ZipEntry::deflated(&path, write_xml(x, false)));
                t.add("xml", name, &[("", Val::Str(path))])
            })
        };
        let backup = [
            rules("backup_content", &self.backup.full_backup_rules),
            rules("extraction_rules", &self.backup.extraction_rules),
        ];
        let mut out = vec![ZipEntry::deflated(
            "AndroidManifest.xml",
            self.manifest(label, icon, &certs, &services, &backup),
        )];
        if let Some(dex) = &self.dex {
            out.push(ZipEntry::deflated("classes.dex", dex.clone()));
        }
        if label.is_some()
            || icon.is_some()
            || !services.is_empty()
            || certs.iter().any(Option::is_some)
            || backup.iter().any(Option::is_some)
        {
            let arsc = ZipEntry::stored("resources.arsc", t.build()).align(4);
            out.push(if self.compress_resources {
                ZipEntry::deflated("resources.arsc", arsc.data)
            } else {
                arsc
            });
        }
        out.extend(files);
        for abi in &self.native_abis {
            let so = fake_elf(abi);
            let name = format!("lib/{abi}/libtest.so");
            out.push(if self.extract_native_libs {
                ZipEntry::deflated(&name, so)
            } else {
                ZipEntry::stored(&name, so).align(4096)
            });
        }
        out.extend(self.extra.iter().cloned());
        out
    }

    /// The signed APK.
    pub fn build(&self, cfg: &SignConfig) -> Vec<u8> {
        sign(&self.entries(), cfg)
    }
}

/// A PNG of a filled circle.
pub fn circle_png(size: u32, argb: u32) -> Vec<u8> {
    let mut pm = Pixmap::new(size, size).unwrap();
    let mut paint = Paint::default();
    paint.set_color_rgba8(
        (argb >> 16) as u8,
        (argb >> 8) as u8,
        argb as u8,
        (argb >> 24) as u8,
    );
    paint.anti_alias = true;
    let r = size as f32 / 2.0;
    let path = PathBuilder::from_circle(r, r, r * 0.9).unwrap();
    pm.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    pm.encode_png().unwrap()
}

/// Bytes that start like an ELF shared object for `abi` (the installer
/// copies native libraries; it does not load them).
pub fn fake_elf(abi: &str) -> Vec<u8> {
    let machine: u16 = match abi {
        "x86_64" => 62,
        "arm64-v8a" => 183,
        "x86" => 3,
        _ => 40,
    };
    let class = if abi.contains("64") { 2u8 } else { 1 };
    let mut v = vec![0x7f, b'E', b'L', b'F', class, 1, 1, 0];
    v.extend_from_slice(&[0u8; 8]);
    v.extend_from_slice(&3u16.to_le_bytes());
    v.extend_from_slice(&machine.to_le_bytes());
    v.extend(std::iter::repeat_n(0u8, 512));
    v
}
