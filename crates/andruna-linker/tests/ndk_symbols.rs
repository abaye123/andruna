//! The NDK's symbol lists: every function AOSP's `libmediandk.map.txt` and
//! `libcamera2ndk.map.txt` name is exported by the libraries Andruna ships
//! (ADR 0198), so that an app linked against the NDK's stub of any API level
//! up to the pinned one finds what it needs. libandroid.so and the libraries
//! it needs define what `libandroid.map.txt` names, but for a list of what is
//! not built (ADR 0113). And RenderScript's libraries (ADR 0222) export what
//! libRS.map and libRS's dispatch table name. (The last two also need
//! frameworks/base and frameworks/rs in third_party/aosp, `cargo xtask fetch`.)
//!
//! Needs stages framework and framework-java (`cargo xtask fetch-guest`);
//! without them the test reports that and passes, unless
//! `ANDRUNA_REQUIRE_FRAMEWORK=1` makes that a failure.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use andruna_linker::elf::{DT_NEEDED, Dyn, Ehdr, STB_WEAK, Shdr, Sym, read_at};

const SHT_DYNSYM: u32 = 11;
const SHT_DYNAMIC: u32 = 6;

fn out() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out")
}

/// The file's bytes, or None (skipped) when it is missing.
fn read(path: &Path) -> Option<Vec<u8>> {
    if let Ok(b) = std::fs::read(path) {
        return Some(b);
    }
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{} is missing; run cargo xtask fetch-guest", path.display());
    }
    eprintln!("skipped: {} is missing", path.display());
    None
}

/// The names under `global:` in a symbol list.
fn wanted(map: &str) -> BTreeSet<String> {
    let mut global = false;
    let mut names = BTreeSet::new();
    for line in map.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        match line {
            "global:" => global = true,
            "local:" => global = false,
            _ if global => {
                names.extend(line.strip_suffix(';').map(|n| n.trim().to_string()));
            }
            _ => {}
        }
    }
    names
}

/// A section header of `so`.
fn section(so: &[u8], eh: &Ehdr, i: u64) -> Shdr {
    read_at(so, eh.e_shoff + i * u64::from(eh.e_shentsize)).expect("a section header")
}

/// The NUL-terminated string at `at`.
fn string_at(so: &[u8], at: usize) -> String {
    let name = &so[at..];
    let end = name
        .iter()
        .position(|b| *b == 0)
        .expect("a terminated name");
    String::from_utf8_lossy(&name[..end]).into_owned()
}

/// The named symbols of a shared object's dynamic symbol table.
fn dynamic_symbols(so: &[u8]) -> Vec<(String, Sym)> {
    let eh: Ehdr = read_at(so, 0).expect("an ELF header");
    let dynsym = (0..u64::from(eh.e_shnum))
        .map(|i| section(so, &eh, i))
        .find(|s| s.sh_type == SHT_DYNSYM)
        .expect("a dynamic symbol table");
    let strings = section(so, &eh, u64::from(dynsym.sh_link)).sh_offset as usize;
    let size = std::mem::size_of::<Sym>() as u64;
    (0..dynsym.sh_size / size)
        .filter_map(|i| read_at::<Sym>(so, dynsym.sh_offset + i * size))
        .filter(|s| s.st_name != 0)
        .map(|s| (string_at(so, strings + s.st_name as usize), s))
        .collect()
}

/// The names a shared object defines in its dynamic symbol table.
fn exported(so: &[u8]) -> BTreeSet<String> {
    dynamic_symbols(so)
        .into_iter()
        .filter(|(_, s)| s.is_defined())
        .map(|(n, _)| n)
        .collect()
}

/// The names a shared object needs from others: undefined and not weak.
fn imported(so: &[u8]) -> BTreeSet<String> {
    dynamic_symbols(so)
        .into_iter()
        .filter(|(_, s)| !s.is_defined() && s.bind() != STB_WEAK)
        .map(|(n, _)| n)
        .collect()
}

/// The `DT_NEEDED` entries of a shared object.
fn needed(so: &[u8]) -> Vec<String> {
    let eh: Ehdr = read_at(so, 0).expect("an ELF header");
    let Some(dynamic) = (0..u64::from(eh.e_shnum))
        .map(|i| section(so, &eh, i))
        .find(|s| s.sh_type == SHT_DYNAMIC)
    else {
        return Vec::new();
    };
    let strings = section(so, &eh, u64::from(dynamic.sh_link)).sh_offset as usize;
    let size = std::mem::size_of::<Dyn>() as u64;
    (0..dynamic.sh_size / size)
        .filter_map(|i| read_at::<Dyn>(so, dynamic.sh_offset + i * size))
        .take_while(|d| d.d_tag != 0)
        .filter(|d| d.d_tag == DT_NEEDED)
        .map(|d| string_at(so, strings + d.d_val as usize))
        .collect()
}

/// Asserts that the shipped `<lib>.so` exports the more than `at_least`
/// names of its symbol list in frameworks/av's `dir`.
fn exports_its_symbol_list(lib: &str, dir: &str, at_least: usize) {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    let map = out().join(format!("framework/deps/frameworks/av/{dir}/{lib}.map.txt"));
    let so = out().join(format!("guest/{arch}/art-root/lib64/{lib}.so"));
    let (Some(map), Some(so)) = (read(&map), read(&so)) else {
        return;
    };
    let want = wanted(&String::from_utf8(map).expect("UTF-8"));
    assert!(
        want.len() > at_least,
        "{lib}: only {} names in the list",
        want.len()
    );
    let have = exported(&so);
    let missing: Vec<&String> = want.difference(&have).collect();
    assert!(
        missing.is_empty(),
        "{lib}: {} of {} symbols missing: {missing:?}",
        missing.len(),
        want.len()
    );
}

#[test]
fn libmediandk_exports_the_ndk_symbol_list() {
    exports_its_symbol_list("libmediandk", "media/ndk", 300);
}

#[test]
fn libcamera2ndk_exports_the_ndk_symbol_list() {
    exports_its_symbol_list("libcamera2ndk", "camera/ndk", 70);
}

/// What `libandroid.map.txt` names for apps and Andruna does not build
/// (docs/plan/quality-debt.md, "libandroid coverage"): how the names begin.
/// An app that calls one without asking whether it is there calls address 0.
const LIBANDROID_NOT_BUILT: &[&str] = &[
    // The system's own.
    "AActivityManager_",
    "ARunningAppProcessInfo_",
    "ADynamicInstrumentationManager_",
    // Embedded surfaces' input and the display's color tables.
    "AInputReceiver",
    "AInputTransferToken_",
    "ADisplayLuts",
    "ASurfaceTransaction_setLuts",
    // Services without ART, and the memory of neural processors.
    "ANativeService_",
    "ANpu",
];

/// An app finds a function of the NDK's libandroid in libandroid.so or in a
/// library it needs (libnativewindow, libnativedisplay, libhwui).
#[test]
fn libandroid_and_what_it_needs_define_the_ndk_symbol_list() {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    let map = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/aosp/frameworks/base/native/android/libandroid.map.txt");
    let art = out().join(format!("guest/{arch}/art-root/lib64"));
    let hwui = out().join(format!("guest/{arch}/hwui/out"));
    let (Some(map), Some(so), Some(_)) = (
        read(&map),
        read(&art.join("libandroid.so")),
        read(&hwui.join("libhwui.so")),
    ) else {
        return;
    };
    let map = String::from_utf8(map).expect("UTF-8");
    // The second version is the platform's, with C++ names.
    let (apps, _) = map
        .split_once("LIBANDROID_PLATFORM")
        .expect("the platform's version");
    let want = wanted(apps);
    assert!(want.len() > 400, "only {} names in the list", want.len());
    let mut have = exported(&so);
    for name in needed(&so) {
        if let Some(path) = [&art, &hwui]
            .map(|d| d.join(&name))
            .iter()
            .find(|p| p.is_file())
        {
            have.extend(exported(&std::fs::read(path).expect("readable")));
        }
    }
    let built = |n: &str| !LIBANDROID_NOT_BUILT.iter().any(|p| n.starts_with(p));
    let missing: Vec<&String> = want.difference(&have).filter(|n| built(n)).collect();
    assert!(missing.is_empty(), "not defined: {missing:?}");
    let known: Vec<&String> = want.intersection(&have).filter(|n| !built(n)).collect();
    assert!(
        known.is_empty(),
        "defined, but in the list of what is not built: {known:?}"
    );
}

/// The names `loadSymbols` looks up with `dlsym(handle, "<name>")` in
/// frameworks/rs's `cpp/rsDispatch.cpp`.
fn dispatched(source: &str) -> BTreeSet<String> {
    source
        .split("dlsym(handle, \"")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .map(str::to_string)
        .collect()
}

/// RenderScript (ADR 0222): libRS.so, a public library, exports AOSP's
/// `libRS.map`; libRS_internal.so, which libRS opens for its CPU fallback,
/// every function its dispatch table looks up (a missing one leaves the
/// table empty); libRSDriver.so the driver entry libRS_internal finds;
/// librs_jni.so its JNI_OnLoad.
#[test]
fn renderscript_libraries_export_what_their_callers_look_up() {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    let rs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/aosp/frameworks/rs");
    let lib = |name: &str| out().join(format!("guest/{arch}/art-root/lib64/{name}"));
    let (Some(map), Some(dispatch)) = (
        read(&rs.join("libRS.map")),
        read(&rs.join("cpp/rsDispatch.cpp")),
    ) else {
        return;
    };
    let (Some(rs_so), Some(internal), Some(driver), Some(jni)) = (
        read(&lib("libRS.so")),
        read(&lib("libRS_internal.so")),
        read(&lib("libRSDriver.so")),
        read(&lib("librs_jni.so")),
    ) else {
        return;
    };
    let check = |what: &str, want: &BTreeSet<String>, so: &[u8]| {
        let have = exported(so);
        let missing: Vec<&String> = want.difference(&have).collect();
        assert!(
            missing.is_empty(),
            "{what}: {} of {} symbols missing: {missing:?}",
            missing.len(),
            want.len()
        );
    };
    let want = wanted(&String::from_utf8(map).expect("UTF-8"));
    assert!(want.len() > 100, "only {} names in libRS.map", want.len());
    check("libRS.so", &want, &rs_so);
    let want = dispatched(&String::from_utf8(dispatch).expect("UTF-8"));
    assert!(
        want.len() > 100,
        "only {} names in rsDispatch.cpp",
        want.len()
    );
    check("libRS_internal.so", &want, &internal);
    check(
        "libRSDriver.so",
        &BTreeSet::from(["rsdHalInit".to_string()]),
        &driver,
    );
    check(
        "librs_jni.so",
        &BTreeSet::from(["JNI_OnLoad".to_string()]),
        &jni,
    );
}

/// RenderScript's libraries are linked without --no-undefined (they name
/// the gles and hwui stages' libraries through link-only placeholders,
/// aosp/guest/renderscript.cmake), so this checks what the link would
/// have: every symbol each one needs is defined by a library of its
/// `DT_NEEDED` closure, found where the guest's loader finds them (the ART
/// root, the system root, the hwui stage's output, the guest GLES
/// libraries).
#[test]
fn renderscript_libraries_find_what_they_need() {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    let dirs = [
        out().join(format!("guest/{arch}/art-root/lib64")),
        out().join(format!("guest/{arch}/system-root/lib64")),
        out().join(format!("guest/{arch}/hwui/out")),
        out().join(format!("gles/{arch}/guest")),
    ];
    let find = |name: &str| dirs.iter().map(|d| d.join(name)).find(|p| p.is_file());
    for lib in [
        "librs_jni.so",
        "libRS.so",
        "libRS_internal.so",
        "libRSDriver.so",
        "libRSCpuRef.so",
        "libRSCacheDir.so",
    ] {
        let Some(so) = read(&dirs[0].join(lib)) else {
            return;
        };
        // The closure, breadth first; a library that is not there skips
        // the test (its stage is not fetched), as read() does.
        let mut seen = BTreeSet::new();
        let mut queue = needed(&so);
        let mut defined = BTreeSet::new();
        while let Some(n) = queue.pop() {
            // libandruna_host.so is the loader's own (andruna-elf), not a
            // file; bionic's libraries call it, these do not.
            if n == "libandruna_host.so" || !seen.insert(n.clone()) {
                continue;
            }
            let Some(path) = find(&n) else {
                if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
                    panic!("{lib} needs {n}, which is in none of {dirs:?}");
                }
                eprintln!("skipped: {lib} needs {n}, which is in none of {dirs:?}");
                return;
            };
            let dep = std::fs::read(&path).expect("readable");
            defined.extend(exported(&dep));
            queue.extend(needed(&dep));
        }
        let missing: Vec<String> = imported(&so).difference(&defined).cloned().collect();
        assert!(
            missing.is_empty(),
            "{lib}: {} symbols defined by none of {seen:?}: {missing:?}",
            missing.len()
        );
    }
}

/// ART's libraries are files of their own beside libart.so, as in Android's
/// ART APEX (ADR 0281), and each piece of ART is in one of them: a second
/// copy of libartbase's memory maps, say, would be another list of them.
#[test]
fn art_is_split_into_the_libraries_android_has() {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    let mut of: std::collections::BTreeMap<String, &str> = Default::default();
    for (lib, has) in [
        ("libartpalette", "PaletteSchedSetPriority"),
        ("libartbase", "_ZN3art6MemMap4InitEv"),
        ("libdexfile", "_ZN3art3dex15DexFileVerifier11CheckHeaderEv"),
        ("libprofile", "_ZN3art22ProfileCompilationInfoC1Ev"),
        ("libart", "JNI_CreateJavaVM"),
    ] {
        let Some(so) = read(&out().join(format!("guest/{arch}/art-root/lib64/{lib}.so"))) else {
            return;
        };
        let names: Vec<String> = dynamic_symbols(&so)
            .into_iter()
            .filter(|(_, s)| s.is_defined() && s.bind() != STB_WEAK)
            .map(|(n, _)| n)
            .collect();
        assert!(names.iter().any(|n| n == has), "{lib}.so has no {has}");
        for n in names.into_iter().filter(|n| n.starts_with("_ZN3art")) {
            if let Some(other) = of.insert(n.clone(), lib) {
                panic!("{n} is in {other}.so and in {lib}.so");
            }
        }
    }
}
