//! The guest build farm (ADR 0059): which stages CI builds, the inputs of
//! each stage, its input key, how it is built and which outputs it uploads.
//!
//! A stage's key is a SHA-256 over everything its outputs are made from, as
//! committed (`git ls-tree` blob ids, so line endings and untracked files do
//! not matter): the lock entries of the AOSP projects it uses and their
//! patches, the build glue in `aosp/`, the stage's own inputs, the keys of
//! the stages it is built from, the stage's entry in [`STAGES`] and its
//! recipe version. Two commits with the same key
//! give the same outputs, so a farm run reuses the artifact of an earlier run
//! with the same key instead of building again, and `fetch-guest` can use the
//! outputs of any commit whose key matches.
//!
//! CI builds each stage with only the projects listed here checked out
//! (`farm-prepare` moves the others aside), so a stage that starts using a
//! project not in its list fails to build instead of getting a key that
//! misses an input.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::aosp::{self, Lock};
use crate::build_cmd::Arch;
use crate::util::{self, Context, Error, Result};

/// Bump when the manifest format or the meaning of a key changes.
pub const FORMAT: u32 = 1;

/// The llvm-project tag whose runtimes (libc++, libc++abi, compiler-rt
/// builtins) the sysroot stage builds; the farm workflows check it out.
pub const LLVM_PROJECT_TAG: &str = "llvmorg-23.1.6";

/// The farm workflow (`.github/workflows/<WORKFLOW>`).
pub const WORKFLOW: &str = "guest-farm.yml";

/// Where a stage's manifest lives, in the artifact and in the checkout.
pub const MANIFEST_DIR: &str = "out/farm/manifests";

/// A stage this one is built from.
#[derive(Debug)]
pub enum Dep {
    /// The same stage name for the same architecture.
    Same(&'static str),
    /// A stage for a fixed architecture (`any` for architecture-independent
    /// stages).
    Fixed(&'static str, &'static str),
}

/// Outputs, as repository-relative paths with `{arch}` and `{isa}` (ART's
/// instruction set name) replaced.
#[derive(Debug)]
pub enum Out {
    /// A directory tree, replaced as a whole by `fetch-guest`.
    Tree(&'static str),
    /// The ELF files directly inside a build directory.
    Elf(&'static str),
    /// One file, left out when it does not exist.
    File(&'static str),
}

pub struct Stage {
    pub name: &'static str,
    pub about: &'static str,
    /// Built once for both architectures (`arch` is `any`).
    pub arch_independent: bool,
    /// Order of a farm run: 0 has no dependencies and runs at once, 1 needs
    /// nothing but sources, 2 needs wave 1, 3 needs wave 2.
    pub wave: u8,
    pub deps: &'static [Dep],
    /// `path` of the aosp.lock projects the stage reads.
    pub projects: &'static [&'static str],
    /// The build glue under `aosp/` the stage reads (files or directories;
    /// documentation is left out). CI keeps only these in the checkout
    /// before building ([`prune_glue`]) and fails a build whose CMake
    /// files, compiler flags or included headers name any other repository
    /// file ([`check_reads`]), so a stage cannot read glue its key misses.
    pub glue: &'static [&'static str],
    /// Further repository paths (files or directories) the stage reads.
    pub inputs: &'static [&'static str],
    pub outputs: &'static [Out],
    /// Version of the stage's build recipe ([`build`] and the stage job in
    /// guest-farm-stage.yml): bump it when a change there changes the
    /// outputs, so the key changes.
    pub recipe: u32,
}

/// Paths every stage's key includes: the fetch and patch code and the
/// toolchain pin. The stage's own table entry is part of the key too; its
/// build recipe is versioned by `Stage::recipe`.
const COMMON_INPUTS: &[&str] = &["xtask/src/aosp.rs", "xtask/src/toolchain.rs"];

/// AOSP layers 1 and 2 (aosp/CMakeLists.txt), configured by every guest
/// stage that adds the aosp directory.
macro_rules! layers {
    ($($extra:literal),* $(,)?) => {
        &[
            "art", "bionic", "external/fmtlib", "external/googletest", "external/lz4",
            "external/tinyxml2", "external/zlib", "frameworks/libs/modules-utils",
            "libnativehelper", "system/core", "system/libbase", "system/libziparchive",
            "system/logging", $($extra),*
        ]
    };
}

/// The glue of every stage that configures aosp/guest with build_guest.py.
macro_rules! guest_glue {
    ($($extra:literal),* $(,)?) => {
        &[
            "aosp/cmake/android-elf.cmake", "aosp/cmake/android.cmake",
            "aosp/cmake/blueprint.cmake", "aosp/cmake/toolchain-android-elf.cmake",
            "aosp/guest/CMakeLists.txt", "aosp/overlay/include", "aosp/tools/blueprint.py",
            "aosp/tools/build_guest.py", $($extra),*
        ]
    };
}

/// [`guest_glue`] and the modules of layers 1 and 2 (aosp/CMakeLists.txt).
macro_rules! layers_glue {
    ($($extra:literal),* $(,)?) => {
        guest_glue![
            "aosp/CMakeLists.txt", "aosp/modules/fmtlib.cmake", "aosp/modules/libartbase.cmake",
            "aosp/modules/libartpalette.cmake", "aosp/modules/libbase.cmake",
            "aosp/modules/libcutils.cmake", "aosp/modules/libdexfile.cmake",
            "aosp/modules/liblog.cmake", "aosp/modules/liblz4.cmake",
            "aosp/modules/libutils.cmake", "aosp/modules/libz.cmake",
            "aosp/modules/libziparchive.cmake", "aosp/tools/aconfig_cc.py", $($extra),*
        ]
    };
}

/// [`layers_glue`] and the runtime the art stage builds
/// (ANDRUNA_AOSP_RUNTIME in aosp/CMakeLists.txt, aosp/guest/art.cmake).
macro_rules! art_glue {
    ($($extra:literal),* $(,)?) => {
        layers_glue![
            "aosp/guest/art.cmake", "aosp/guest/unwindstack_unavailable.cpp",
            "aosp/modules/art_elf.cmake", "aosp/modules/boringssl.cmake",
            "aosp/modules/conscrypt.cmake", "aosp/modules/dex2oat.cmake",
            "aosp/modules/icu.cmake", "aosp/modules/libart.cmake",
            "aosp/modules/libart_compiler.cmake", "aosp/modules/libcore_natives.cmake",
            "aosp/modules/libexpat.cmake", "aosp/modules/libfdlibm.cmake",
            "aosp/overlay/art-gen", "aosp/overlay/dex2oat", $($extra),*
        ]
    };
}

pub const STAGES: &[Stage] = &[
    Stage {
        name: "sysroot",
        about: "bionic headers and libraries, compiler-rt builtins (arm64), libc++",
        arch_independent: false,
        wave: 1,
        deps: &[],
        projects: &[
            "bionic",
            "external/arm-optimized-routines",
            "external/google-highway",
            "external/gwp_asan",
            "external/llvm-libc",
            "external/scudo",
            "system/core",
            "system/logging",
        ],
        glue: guest_glue![
            "aosp/bionic",
            "aosp/modules/bionic.cmake",
            "aosp/modules/bionic_libc.cmake",
            "aosp/modules/bionic_libdl.cmake",
            "aosp/modules/bionic_libm.cmake",
            "aosp/tools/gen_android_ids.py",
            "aosp/tools/gensyscalls_andruna.py",
        ],
        inputs: &[],
        recipe: 2,
        outputs: &[
            Out::Tree("out/guest/{arch}/sysroot"),
            Out::Tree("out/guest/{arch}/libcxx-install"),
            Out::File("out/guest/{arch}/builtins/libclang_rt.builtins.a"),
        ],
    },
    Stage {
        name: "java",
        about: "boot class path jars (core-oj, core-libart, core-icu4j, bouncycastle, conscrypt, okhttp), their classes and the S1 test dex files",
        arch_independent: true,
        wave: 1,
        deps: &[],
        projects: &[
            "art",
            "external/boringssl",
            "external/bouncycastle",
            "external/conscrypt",
            "external/flatbuffers",
            "external/icu",
            "external/okhttp",
            "libcore",
        ],
        glue: &[],
        inputs: &["spikes/s1/java"],
        recipe: 1,
        outputs: &[Out::Tree("out/s1/java")],
    },
    Stage {
        name: "host",
        about: "host tools of the framework build (aidl.exe, rsg-generator.exe)",
        arch_independent: false,
        wave: 1,
        deps: &[],
        projects: &[
            "external/fmtlib",
            "external/googletest",
            // rsg-generator, RenderScript's API source generator (ADR 0222).
            "frameworks/rs",
            "system/core",
            "system/libbase",
            "system/logging",
            "system/tools/aidl",
        ],
        glue: &[
            "aosp/cmake/toolchain-llvm-mingw.cmake",
            "aosp/host",
            "aosp/tools/build_host.py",
        ],
        inputs: &[],
        recipe: 2,
        outputs: &[Out::Tree("out/host/{arch}/bin")],
    },
    Stage {
        name: "angle",
        about: "ANGLE (libEGL.dll, libGLESv2.dll, D3D11 back end)",
        arch_independent: false,
        wave: 0,
        deps: &[],
        projects: &["external/angle", "external/zlib"],
        glue: &["aosp/angle", "aosp/cmake/toolchain-llvm-mingw.cmake"],
        inputs: &["xtask/src/angle.rs", "xtask/src/aosp_build.rs"],
        recipe: 1,
        outputs: &[Out::Tree("out/angle/{arch}/bin")],
    },
    Stage {
        name: "tests",
        about: "liblog.so, libbase.so, libbase_test and bionic_tests",
        arch_independent: false,
        wave: 2,
        deps: &[Dep::Same("sysroot")],
        projects: layers!["external/gwp_asan"],
        glue: layers_glue!["aosp/guest/bionic_tests.cmake", "aosp/guest/libbase.cmake"],
        inputs: &[],
        recipe: 1,
        outputs: &[
            Out::Elf("out/guest/{arch}/aosp"),
            Out::Elf("out/guest/{arch}/tests"),
        ],
    },
    Stage {
        name: "art",
        about: "the ART root: bionic, libc++, ART, ICU, libcore and Conscrypt natives, dalvikvm, dex2oat, boot jars, ICU data, tzdata",
        arch_independent: false,
        wave: 2,
        deps: &[Dep::Same("sysroot"), Dep::Fixed("java", "any")],
        projects: layers![
            "external/boringssl",
            "external/conscrypt",
            "external/cpu_features",
            "external/dlmalloc",
            "external/expat",
            "external/fdlibm",
            "external/icu",
            "external/lzma",
            "external/vixl",
            "external/xz-embedded",
            "libcore",
            "system/libprocinfo",
            "system/timezone",
            "system/unwinding",
        ],
        glue: art_glue![],
        inputs: &[],
        recipe: 1,
        outputs: &[Out::Tree("out/guest/{arch}/art-root")],
    },
    Stage {
        name: "binder",
        about: "libbinder, libbinder_ndk, servicemanager and the binder test programs (system-root)",
        arch_independent: false,
        wave: 2,
        deps: &[Dep::Same("sysroot"), Dep::Fixed("host", "x64")],
        projects: layers!["frameworks/base", "frameworks/native", "system/libhwbinder"],
        glue: layers_glue!["aosp/guest/binder"],
        inputs: &[],
        recipe: 1,
        outputs: &[
            Out::Tree("out/guest/{arch}/system-root"),
            Out::Elf("out/guest/{arch}/binder"),
        ],
    },
    // The system root sysd starts servicemanager and andruna_inputd from
    // (installer/README.md): the binder stage's output and libinput, its
    // test programs and the generic key maps. A superset of the binder
    // stage's system-root, so it comes after binder in this table and
    // `fetch-guest` installs it last when both are fetched.
    Stage {
        name: "input",
        about: "the binder stage's system-root with libinput, andruna_inputd, the input test programs and the generic key maps",
        arch_independent: false,
        wave: 2,
        deps: &[Dep::Same("sysroot"), Dep::Fixed("host", "x64")],
        projects: layers!["frameworks/base", "frameworks/native", "system/libhwbinder"],
        glue: layers_glue!["aosp/guest/binder", "aosp/guest/input"],
        inputs: &[],
        recipe: 1,
        outputs: &[
            Out::Tree("out/guest/{arch}/system-root"),
            Out::Elf("out/guest/{arch}/input"),
        ],
    },
    // andruna-gles's guest stubs (ADR 0048) and its guest test programs;
    // the Khronos headers of the tests come from ANGLE's sources.
    Stage {
        name: "gles",
        about: "andruna-gles's guest stubs (libEGL.so, libGLESv1_CM.so, libGLESv2.so, libGLESv3.so, libandruna_window.so), andruna-vulkan's libvulkan.so and guest test programs",
        arch_independent: false,
        wave: 2,
        deps: &[Dep::Same("sysroot")],
        projects: &["external/angle"],
        glue: &[],
        inputs: &[
            "crates/andruna-gles/guest",
            "crates/andruna-gles/tests/guest",
            "crates/andruna-gles/tools/build_guest.py",
            // libandruna_webview.so (ADR 0116), built with the stubs.
            "crates/andruna-webview/guest",
            // libvulkan.so (ADR 0265), in a directory of its own.
            "crates/andruna-vulkan/guest",
            "crates/andruna-vulkan/tools/build_guest.py",
        ],
        recipe: 2,
        outputs: &[
            Out::Elf("out/gles/{arch}/guest"),
            Out::File("out/gles/{arch}/guest/vulkan/libvulkan.so"),
        ],
    },
    Stage {
        name: "hwui",
        about: "Skia, libui, libgui, libnativewindow, libnativedisplay, libhwui and the binder libraries they link, the Skia and HWUI test programs (hwui/out)",
        arch_independent: false,
        wave: 2,
        deps: &[Dep::Same("sysroot"), Dep::Fixed("host", "x64")],
        projects: layers![
            "external/angle",
            "external/boringssl",
            "external/expat",
            "external/freetype",
            "external/google-highway",
            "external/harfbuzz_ng",
            "external/icu",
            "external/libjpeg-turbo",
            "external/libpng",
            "external/skia",
            "external/vulkan-headers",
            "external/webp",
            "external/wuffs-mirror-release-c",
            "frameworks/base",
            "frameworks/minikin",
            "frameworks/native",
            "hardware/interfaces",
            "hardware/libhardware",
            "system/incremental_delivery",
            "system/libhwbinder",
        ],
        // hwui.cmake, the binder build it runs first, graphics/ (gralloc,
        // statsd, the JNI loader), view/ (included by hwui.cmake) and the
        // incfs stub of libandroidfw.cmake; not the framework's natives, so
        // a framework-only change does not rebuild this stage.
        glue: layers_glue![
            "aosp/guest/binder",
            "aosp/guest/graphics",
            "aosp/guest/hwui.cmake",
            "aosp/guest/incfs_unavailable.cpp",
            "aosp/guest/view",
            "aosp/modules/boringssl.cmake",
            "aosp/modules/hwui.cmake",
            "aosp/modules/hwui_deps.cmake",
            "aosp/modules/hwui_gen.cmake",
            "aosp/modules/icu.cmake",
            "aosp/modules/libandroidfw.cmake",
            "aosp/modules/libexpat.cmake",
            "aosp/modules/libgui.cmake",
            "aosp/modules/skia.cmake",
            "aosp/modules/skia_deps.cmake",
            "aosp/overlay/skia",
            "aosp/tools/hidl_types_h.py",
            "aosp/tools/sysprop_cc.py",
        ],
        inputs: &[
            "crates/andruna-gles/guest",
            "crates/andruna-gles/tests/guest",
            "crates/andruna-gles/tools/build_guest.py",
            "tests/hwui",
            "tests/skia/skia_scene.cpp",
        ],
        recipe: 3,
        outputs: &[Out::Tree("out/guest/{arch}/hwui/out")],
    },
    Stage {
        name: "framework-java",
        about: "framework.jar, framework-location.jar, framework-telecom.jar, framework-res.apk, org.apache.http.legacy.jar, their classes and the framework test dex (out/framework, out/framework-tests)",
        arch_independent: true,
        wave: 2,
        deps: &[Dep::Fixed("java", "any"), Dep::Fixed("host", "x64")],
        projects: &[
            "external/perfetto",
            "external/protobuf",
            "frameworks/base",
            "frameworks/libs/modules-utils",
            "frameworks/native",
            "frameworks/proto_logging",
            "system/core",
            "system/server_configurable_flags",
        ],
        glue: &["aosp/framework", "aosp/tools/blueprint.py"],
        inputs: &[
            "tests/framework",
            "spikes/s1/java/build_boot.py",
            // Compiled into configchangescheck.dex (its build-with lines).
            "java/services/src/org/andruna/server/ConfigChanges.java",
            "java/services/src/org/andruna/server/TaskConfig.java",
        ],
        recipe: 1,
        outputs: &[
            Out::File("out/framework/framework.jar"),
            Out::File("out/framework/framework-location.jar"),
            Out::File("out/framework/framework-telecom.jar"),
            Out::File("out/framework/framework-connectivity-t.jar"),
            Out::File("out/framework/framework-connectivity-t-classes.jar"),
            Out::File("out/framework/framework-res.apk"),
            Out::File("out/framework/framework-classes.jar"),
            Out::File("out/framework/framework-location-classes.jar"),
            Out::File("out/framework/framework-telecom-classes.jar"),
            Out::File("out/framework/org.apache.http.legacy.jar"),
            Out::File("out/framework/org.apache.http.legacy-classes.jar"),
            Out::File("out/framework/report.json"),
            Out::File("out/framework/api-check.json"),
            Out::File("out/framework/stubbed.json"),
            Out::Tree("out/framework/boot-module"),
            // TrafficStats' JNI sources for the framework stage.
            Out::Tree("out/framework/deps/packages/modules/Connectivity/framework-t/jni"),
            // PdfRenderer's JNI sources (libpdfclient) for the framework stage.
            Out::Tree(
                "out/framework/deps/packages/providers/MediaProvider/pdf/framework/libs/pdfClient",
            ),
            // The sources of libmediandk and libcamera2ndk (ADR 0198) for the
            // framework stage.
            Out::Tree("out/framework/deps/frameworks/av/camera/ndk"),
            Out::Tree("out/framework/deps/frameworks/av/include/media"),
            Out::Tree("out/framework/deps/frameworks/av/media"),
            Out::File("out/framework-tests/frameworkbasics.dex"),
            Out::File("out/framework-tests/frameworkinput.dex"),
            Out::File("out/framework-tests/choreographerframes.dex"),
            Out::File("out/framework-tests/configchangescheck.dex"),
            Out::File("out/framework-tests/fusedlocationparcels.dex"),
        ],
    },
    Stage {
        name: "framework",
        about: "the framework's natives (libandroidfw, libandroid_runtime, andruna_app_process) with the binder stage's libraries and the framework jars, staged into the ART root",
        arch_independent: false,
        wave: 3,
        deps: &[
            Dep::Same("sysroot"),
            Dep::Same("art"),
            Dep::Fixed("host", "x64"),
            Dep::Fixed("framework-java", "any"),
        ],
        projects: layers![
            "external/boringssl",
            "external/conscrypt",
            "external/cpu_features",
            "external/dlmalloc",
            "external/expat",
            "external/fdlibm",
            // FreeType, libjpeg, libpng and PDFium for libpdfclient (ADR 0168).
            "external/freetype",
            "external/icu",
            "external/libjpeg-turbo",
            "external/libpng",
            "external/lzma",
            // mksh, the guest's /system/bin/sh (ADR 0226).
            "external/mksh",
            "external/pdfium",
            "external/sqlite",
            // The commands of the guest's /system/bin (ADR 0268).
            "external/toybox",
            "external/vixl",
            "external/xz-embedded",
            "frameworks/base",
            "frameworks/native",
            // RenderScript's runtime and CPU driver (ADR 0222).
            "frameworks/rs",
            // hardware/gralloc.h for RenderScript's YUV intrinsic (headers).
            "hardware/libhardware",
            "libcore",
            "system/incremental_delivery",
            "system/libhwbinder",
            "system/libprocinfo",
            // libcamera_metadata, for CameraMetadataNative's natives.
            "system/media",
            "system/memory/libmeminfo",
            "system/server_configurable_flags",
            "system/timezone",
            "system/unwinding",
        ],
        // The art stage's glue (its static libraries are configured again)
        // and aosp/guest as a whole: the binder build it runs first,
        // framework.cmake and the natives' sources (jni/, graphics/, ...).
        glue: art_glue![
            "aosp/guest",
            "aosp/modules/framework_natives.cmake",
            "aosp/modules/libandroidfw.cmake",
            "aosp/modules/pdfium.cmake",
            "aosp/modules/sqlite.cmake",
        ],
        inputs: &[],
        recipe: 1,
        outputs: &[
            Out::Tree("out/guest/{arch}/art-root/framework"),
            Out::File("out/guest/{arch}/art-root/bin/andruna_app_process"),
            // The guest's /system/bin (ADR 0225, ADR 0268).
            Out::Tree("out/guest/{arch}/art-root/system-bin"),
            Out::File("out/guest/{arch}/art-root/lib64/libtoybox.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libandroidfw.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libandroid_runtime.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libandroid.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libOpenSLES.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libjnigraphics.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libframework-connectivity-tiramisu-jni.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libframework-connectivity-jni.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libnetd_client.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libstats_jni.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libmediaparser-jni.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libsoundpool.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libaudioeffect_jni.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libmedia_jni.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libaaudio.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libmediandk.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libcamera2ndk.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libsync.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libamidi.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libpdfclient.so"),
            // RenderScript (ADR 0222).
            Out::File("out/guest/{arch}/art-root/lib64/librs_jni.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libRS.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libRS_internal.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libRSDriver.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libRSCpuRef.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libRSCacheDir.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libOpenSLES.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libutils.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libcutils.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libbinder.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libinput.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libvndksupport.so"),
            Out::File("out/guest/{arch}/art-root/lib64/libapexsupport.so"),
        ],
    },
    Stage {
        name: "libcore-tests",
        about: "the selected libcore tests as a dex jar (out/libcore-tests)",
        arch_independent: true,
        wave: 2,
        deps: &[Dep::Fixed("java", "any")],
        projects: &["libcore"],
        glue: &[],
        inputs: &["tests/libcore"],
        recipe: 1,
        outputs: &[
            Out::File("out/libcore-tests/libcore-tests.jar"),
            Out::File("out/libcore-tests/classes.txt"),
            Out::File("out/libcore-tests/build-report.json"),
        ],
    },
    Stage {
        name: "boot-image",
        about: "the boot image of the ART root (art-root/javalib/<isa>), compiled by dex2oat under andruna-app",
        arch_independent: false,
        wave: 3,
        deps: &[Dep::Same("art")],
        projects: &[],
        glue: &[],
        inputs: &["crates/andruna-app/src"],
        recipe: 1,
        outputs: &[Out::Tree("out/guest/{arch}/art-root/javalib/{isa}")],
    },
];

pub fn stage(name: &str) -> Result<&'static Stage> {
    STAGES.iter().find(|s| s.name == name).ok_or_else(|| {
        let names: Vec<_> = STAGES.iter().map(|s| s.name).collect();
        Error::msg(format!(
            "unknown stage `{name}`; stages: {}",
            names.join(", ")
        ))
    })
}

/// The architecture name a stage is keyed and named with.
pub fn stage_arch(s: &Stage, arch: &str) -> &'static str {
    if s.arch_independent {
        "any"
    } else if arch == "arm64" {
        "arm64"
    } else {
        "x64"
    }
}

/// The artifact holding a stage's outputs.
pub fn artifact_name(stage: &str, arch: &str) -> String {
    format!("guest-{stage}-{arch}")
}

/// The small artifact that marks a stage's outputs for one key (it holds
/// the manifest); found by exact name through the GitHub API.
pub fn marker_name(stage: &str, arch: &str, key: &str) -> String {
    format!("farm-key-{stage}-{arch}-{}", &key[..32.min(key.len())])
}

pub fn manifest_path(stage: &str, arch: &str) -> String {
    format!("{MANIFEST_DIR}/{stage}-{arch}.json")
}

/// The stages (name, arch) a stage is built from.
pub fn deps_of(s: &Stage, arch: &str) -> Vec<(&'static Stage, &'static str)> {
    s.deps
        .iter()
        .map(|d| match d {
            Dep::Same(n) => {
                let ds = stage(n).expect("dependency names are in STAGES");
                (ds, stage_arch(ds, arch))
            }
            Dep::Fixed(n, a) => (stage(n).expect("dependency names are in STAGES"), *a),
        })
        .collect()
}

pub fn isa(arch: &str) -> &'static str {
    if arch == "arm64" { "arm64" } else { "x86_64" }
}

fn expand(p: &str, arch: &str) -> String {
    p.replace("{arch}", arch).replace("{isa}", isa(arch))
}

// ---------------------------------------------------------------------------
// Keys

/// The committed tree of one commit, for hashing.
pub struct Tree {
    pub commit: String,
    /// path -> "mode type blob"
    entries: BTreeMap<String, String>,
    lock: Lock,
}

impl Tree {
    pub fn at(commit: &str) -> Result<Self> {
        let root = util::repo_root();
        let commit = util::output(
            Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["rev-parse", "--verify"])
                .arg(format!("{commit}^{{commit}}")),
        )?;
        let raw = util::output_raw(Command::new("git").arg("-C").arg(&root).args([
            "ls-tree",
            "-r",
            "--full-tree",
            "-z",
            &commit,
        ]))?;
        let mut entries = BTreeMap::new();
        for rec in raw.split('\0').filter(|r| !r.is_empty()) {
            let (meta, path) = rec
                .split_once('\t')
                .ok_or_else(|| Error::msg(format!("unexpected git ls-tree line `{rec}`")))?;
            entries.insert(path.to_string(), meta.to_string());
        }
        let lock_text = util::output_raw(
            Command::new("git")
                .arg("-C")
                .arg(&root)
                .arg("show")
                .arg(format!("{commit}:aosp/aosp.lock")),
        )?;
        let lock = Lock::parse(&lock_text)?;
        Ok(Self {
            commit,
            entries,
            lock,
        })
    }

    fn under<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = (&'a String, &'a String)> {
        let dir = format!("{}/", prefix.trim_end_matches('/'));
        self.entries
            .iter()
            .filter(move |(p, _)| p.as_str() == prefix || p.starts_with(&dir))
    }
}

/// `path` is `prefix` or below it.
fn under_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// A committed file of `aosp/` that is part of the stage's glue.
pub fn glue_wanted(s: &Stage, path: &str) -> bool {
    if path == "aosp/aosp.lock" || path.ends_with(".md") {
        return false;
    }
    s.glue.iter().any(|g| under_prefix(path, g))
}

/// The text a stage's key is the SHA-256 of; `memo` caches dependency keys.
pub fn key_material(
    tree: &Tree,
    s: &Stage,
    arch: &str,
    memo: &mut BTreeMap<String, String>,
) -> Result<String> {
    let arch = stage_arch(s, arch);
    let mut lines = vec![
        format!("format {FORMAT}"),
        format!("stage {} {arch} recipe {}", s.name, s.recipe),
        format!("inputs {:?}", s.inputs),
        format!("outputs {:?}", s.outputs),
    ];
    for (ds, da) in deps_of(s, arch) {
        lines.push(format!("dep {}-{da} {}", ds.name, key(tree, ds, da, memo)?));
    }
    if s.name == "sysroot" {
        lines.push(format!("llvm-project {LLVM_PROJECT_TAG}"));
    }
    if !s.projects.is_empty() {
        lines.push(format!("lock {} {}", tree.lock.remote, tree.lock.tag));
    }
    for path in s.projects {
        match tree.lock.projects.iter().find(|p| p.path == *path) {
            Some(p) => lines.push(format!(
                "project {} {} {} exclude={}",
                p.path,
                p.name,
                p.commit,
                p.exclude.join(",")
            )),
            None => lines.push(format!("project {path} absent")),
        }
        for (p, meta) in tree.under(&format!("patches/{path}")) {
            lines.push(format!("file {meta} {p}"));
        }
    }
    // The glue list itself is not hashed, only the files it selects: a
    // narrower or wider list that selects the same files builds the same.
    for (p, meta) in tree.under("aosp") {
        if glue_wanted(s, p) {
            lines.push(format!("file {meta} {p}"));
        }
    }
    for input in COMMON_INPUTS.iter().chain(s.inputs) {
        for (p, meta) in tree.under(input) {
            lines.push(format!("file {meta} {p}"));
        }
    }
    Ok(lines.join("\n") + "\n")
}

pub fn key(
    tree: &Tree,
    s: &Stage,
    arch: &str,
    memo: &mut BTreeMap<String, String>,
) -> Result<String> {
    let arch = stage_arch(s, arch);
    let id = format!("{}-{arch}", s.name);
    if let Some(k) = memo.get(&id) {
        return Ok(k.clone());
    }
    let material = key_material(tree, s, arch, memo)?;
    let k = util::hex(&Sha256::digest(material.as_bytes()));
    memo.insert(id, k.clone());
    Ok(k)
}

/// Repository paths of a stage's inputs that differ between the commit and
/// the working tree (uncommitted changes the key does not see).
pub fn dirty_inputs(s: &Stage) -> Result<Vec<String>> {
    let root = util::repo_root();
    let mut paths: Vec<String> = COMMON_INPUTS
        .iter()
        .chain(s.inputs)
        .map(|p| p.to_string())
        .collect();
    paths.extend(s.projects.iter().map(|p| format!("patches/{p}")));
    paths.push("aosp".into());
    let out = util::output_raw(
        Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["status", "--porcelain", "--untracked-files=no", "--"])
            .args(&paths),
    )?;
    Ok(out
        .lines()
        .filter_map(|l| l.get(3..))
        .filter(|p| !p.ends_with(".md"))
        .filter(|p| {
            !p.starts_with("aosp/")
                || (*p == "aosp/aosp.lock" && !s.projects.is_empty())
                || glue_wanted(s, p)
        })
        .map(|p| p.to_string())
        .collect())
}

// ---------------------------------------------------------------------------
// Manifest and packing

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Manifest {
    pub format: u32,
    pub stage: String,
    pub arch: String,
    pub key: String,
    /// The commit the outputs were built from.
    pub commit: String,
    pub git_ref: String,
    pub run_id: String,
    pub run_attempt: String,
    /// Unix time of the pack.
    pub created: u64,
    /// Wall time of the build step, when the job recorded its start.
    pub build_seconds: Option<u64>,
    /// Directories `fetch-guest` replaces as a whole.
    pub roots: Vec<String>,
    pub total_size: u64,
    pub files: Vec<FileEntry>,
}

fn is_elf(p: &Path) -> bool {
    let mut magic = [0u8; 4];
    fs::File::open(p)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"\x7fELF"
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(dir).context(|| format!("cannot read {}", dir.display()))? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() {
            walk(&e.path(), out)?;
        } else if t.is_file() {
            out.push(e.path());
        }
    }
    Ok(())
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The output files of a stage in the checkout, as repository-relative
/// paths, and the directories it replaces as a whole.
pub fn collect_outputs(s: &Stage, arch: &str) -> Result<(Vec<String>, Vec<String>)> {
    collect_outputs_in(&util::repo_root(), s, arch)
}

/// [`collect_outputs`] in another tree laid out like the repository (the
/// development roots of `guest-dev`).
pub fn collect_outputs_in(
    root: &Path,
    s: &Stage,
    arch: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    let arch = stage_arch(s, arch);
    let (mut files, mut roots) = (Vec::new(), Vec::new());
    for o in s.outputs {
        match o {
            Out::Tree(p) => {
                let p = expand(p, arch);
                let dir = root.join(&p);
                if !dir.is_dir() {
                    return Err(Error::msg(format!("{p} was not built")));
                }
                let mut found = Vec::new();
                walk(&dir, &mut found)?;
                files.extend(found.iter().map(|f| rel(root, f)));
                roots.push(p);
            }
            Out::Elf(p) => {
                let p = expand(p, arch);
                let dir = root.join(&p);
                for e in fs::read_dir(&dir).context(|| format!("{p} was not built"))? {
                    let path = e?.path();
                    if path.is_file() && is_elf(&path) {
                        files.push(rel(root, &path));
                    }
                }
            }
            Out::File(p) => {
                let p = expand(p, arch);
                if root.join(&p).is_file() {
                    files.push(p);
                }
            }
        }
    }
    files.sort();
    files.dedup();
    if files.is_empty() {
        return Err(Error::msg(format!("stage {} has no outputs", s.name)));
    }
    Ok((files, roots))
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Writes the artifact directory of a stage: its outputs at their
/// repository-relative paths (hard links where possible) and the manifest;
/// and the marker directory, which holds the manifest alone.
pub fn pack(s: &Stage, arch: &str, key: &str, dir: &Path, marker: &Path) -> Result<Manifest> {
    let root = util::repo_root();
    let arch = stage_arch(s, arch);
    let (paths, roots) = collect_outputs(s, arch)?;
    util::remove_dir_all_if_exists(dir)?;
    util::remove_dir_all_if_exists(marker)?;
    let mut files = Vec::new();
    for p in &paths {
        let src = root.join(p);
        let dst = dir.join(p);
        fs::create_dir_all(dst.parent().expect("output paths have a parent"))?;
        if fs::hard_link(&src, &dst).is_err() {
            fs::copy(&src, &dst).context(|| format!("copying {p}"))?;
        }
        files.push(FileEntry {
            path: p.clone(),
            size: fs::metadata(&src)?.len(),
            sha256: util::sha256_file(&src)?,
        });
    }
    let commit = match env("GITHUB_SHA") {
        c if !c.is_empty() => c,
        _ => util::output(
            Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["rev-parse", "HEAD"]),
        )?,
    };
    let build_seconds = env("FARM_BUILD_START")
        .parse::<u64>()
        .ok()
        .map(|t| now().saturating_sub(t));
    let m = Manifest {
        format: FORMAT,
        stage: s.name.into(),
        arch: arch.into(),
        key: key.into(),
        commit,
        git_ref: env("GITHUB_REF"),
        run_id: env("GITHUB_RUN_ID"),
        run_attempt: env("GITHUB_RUN_ATTEMPT"),
        created: now(),
        build_seconds,
        roots,
        total_size: files.iter().map(|f| f.size).sum(),
        files,
    };
    let text = serde_json::to_string_pretty(&m).map_err(|e| Error::msg(e.to_string()))? + "\n";
    let mp = dir.join(manifest_path(s.name, arch));
    fs::create_dir_all(mp.parent().expect("manifest path has a parent"))?;
    fs::write(&mp, &text)?;
    fs::create_dir_all(marker)?;
    fs::write(marker.join(format!("{}-{arch}.json", s.name)), &text)?;
    println!(
        "packed {} for {arch}: {} files, {:.1} MB, key {}",
        s.name,
        m.files.len(),
        m.total_size as f64 / 1e6,
        &key[..16]
    );
    Ok(m)
}

// ---------------------------------------------------------------------------
// CI: sources and build

/// Leaves only a stage's projects in third_party/aosp (the others move to
/// third_party/aosp-unused) and only its glue in aosp/ ([`prune_glue`]),
/// fetches what is missing and applies the patches from a clean checkout.
/// CI only: it rearranges the checkout.
pub fn prepare(s: &Stage) -> Result<()> {
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        return Err(Error::msg(
            "farm-prepare rearranges third_party/aosp and runs in CI only",
        ));
    }
    prune_glue(s)?;
    if s.projects.is_empty() {
        println!("stage {} uses no AOSP sources", s.name);
        return Ok(());
    }
    let root = util::repo_root();
    let aosp_dir = root.join("third_party").join("aosp");
    let unused = root.join("third_party").join("aosp-unused");
    let lock = Lock::load(&root.join("aosp").join("aosp.lock"))?;
    for p in &lock.projects {
        let dir = aosp_dir.join(&p.path);
        if s.projects.contains(&p.path.as_str()) || !dir.exists() {
            continue;
        }
        let dst = unused.join(&p.path);
        fs::create_dir_all(dst.parent().expect("project paths have a parent"))?;
        util::rename_with_retry(&dir, &dst)
            .context(|| format!("moving {} aside", dir.display()))?;
        println!("{}: not used by stage {}, moved aside", p.path, s.name);
    }
    // The restored checkout set may be an earlier one (main's, for another
    // lock): a stage project at another commit is fetched again.
    for p in &lock.projects {
        let dir = aosp_dir.join(&p.path);
        if !s.projects.contains(&p.path.as_str()) {
            continue;
        }
        if let Some(c) = aosp::head_commit(&dir)?
            && c != p.commit
        {
            println!("{}: restored at {c}, the lock wants {}", p.path, p.commit);
            util::remove_dir_all_if_exists(&dir)?;
        }
    }
    let projects: Vec<String> = s.projects.iter().map(|p| p.to_string()).collect();
    let sel = aosp::Selection::only(projects);
    aosp::fetch(&sel)?;
    aosp::patch(&sel, &root.join("patches"), true, false)
}

/// Deletes the committed files of aosp/ that are not the stage's glue (the
/// lock and documentation stay), so that a build reading one of them fails
/// instead of getting a key that misses it. CI only (from [`prepare`]).
fn prune_glue(s: &Stage) -> Result<()> {
    let root = util::repo_root();
    let tree = Tree::at("HEAD")?;
    let mut removed = 0;
    for (p, _) in tree.under("aosp") {
        if p == "aosp/aosp.lock" || p.ends_with(".md") || glue_wanted(s, p) {
            continue;
        }
        let f = root.join(p);
        if f.is_file() {
            fs::remove_file(&f).context(|| format!("removing {p}"))?;
            removed += 1;
        }
    }
    println!(
        "stage {}: {removed} files of aosp/ that are not its glue removed",
        s.name
    );
    Ok(())
}

/// Build directories directly below `out/<group>/<arch>/` that hold a
/// `build.ninja` (CMake build directories of the stages).
pub fn build_dirs(arch: &str) -> Vec<PathBuf> {
    let root = util::repo_root();
    let mut dirs = Vec::new();
    for group in ["guest", "host", "angle", "gles"] {
        let base = root.join("out").join(group).join(arch);
        let Ok(rd) = fs::read_dir(&base) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.join("build.ninja").is_file() {
                dirs.push(p);
            }
        }
    }
    dirs.sort();
    dirs
}

fn ninja() -> String {
    std::env::var("ANDRUNA_NINJA").unwrap_or_else(|_| "ninja".into())
}

/// Repository paths (relative, `/`-separated) a CMake build directory
/// names: in build.ninja (the CMake files read at configure time, sources,
/// compiler flags such as include directories and forced includes, custom
/// commands and their scripts) and, when `deps` is set, in Ninja's record
/// of the headers each object included (`ninja -t deps`). Paths below
/// `out/`, `third_party/` and `target/` are left out.
pub fn reads_of(build_dir: &Path, deps: bool) -> Result<std::collections::BTreeSet<String>> {
    let mut text = fs::read_to_string(build_dir.join("build.ninja"))
        .context(|| format!("reading {}/build.ninja", build_dir.display()))?;
    if deps {
        let out = Command::new(ninja())
            .arg("-C")
            .arg(build_dir)
            .args(["-t", "deps"])
            .output()
            .context(|| format!("running {} -t deps", ninja()))?;
        if !out.status.success() {
            return Err(Error::msg(format!(
                "ninja -t deps failed in {}",
                build_dir.display()
            )));
        }
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&out.stdout));
    }
    Ok(repo_paths_in(&text, &util::repo_root()))
}

/// `a/b/../c/./d` as `a/c/d` (CMake writes `aosp/modules/../tools/x.py`).
fn lexical(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    parts.join("/")
}

/// The repository paths named in `text` (absolute paths below `root`, as
/// CMake and Ninja write them on Windows: `$:` escapes, either slash).
fn repo_paths_in(text: &str, root: &Path) -> std::collections::BTreeSet<String> {
    let text = text.replace("$:", ":").replace('\\', "/");
    let lower = text.to_ascii_lowercase();
    let mut prefix = root
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    prefix.push('/');
    let mut found = std::collections::BTreeSet::new();
    let mut at = 0;
    while let Some(i) = lower[at..].find(&prefix) {
        let start = at + i + prefix.len();
        let end = text[start..]
            .find(|c: char| c.is_whitespace() || "\"';$,()|<>=".contains(c))
            .map_or(text.len(), |n| start + n);
        let rel = lexical(text[start..end].trim_end_matches(['/', ':']));
        let rel = rel.as_str();
        let skip = rel.is_empty()
            || ["out", "third_party", "target", ".git"]
                .iter()
                .any(|d| under_prefix(rel, d));
        if !skip {
            found.insert(rel.to_string());
        }
        at = end.max(start);
    }
    found
}

/// The paths of `reads` (from [`reads_of`]) that the stage's key does not
/// cover: not below its glue, its inputs or the common inputs. A directory
/// (an include directory, a CMake source directory) counts as covered when
/// glue lies below it, since the files read from it are checked one by
/// one through Ninja's header records.
pub fn uncovered<'a>(s: &Stage, reads: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let root = util::repo_root();
    let covered: Vec<&str> = s
        .glue
        .iter()
        .chain(s.inputs)
        .chain(COMMON_INPUTS)
        .copied()
        .collect();
    reads
        .into_iter()
        .filter(|p| !p.ends_with(".md"))
        .filter(|p| !covered.iter().any(|c| under_prefix(p, c)))
        .filter(|p| !(root.join(p).is_dir() && covered.iter().any(|c| under_prefix(c, p))))
        .cloned()
        .collect()
}

/// CI, after a build: fails when a build directory of the stage names a
/// repository file its key does not cover (see [`uncovered`]).
pub fn check_reads(s: &Stage, arch: &str) -> Result<()> {
    let arch = stage_arch(s, arch);
    let mut bad = std::collections::BTreeSet::new();
    let dirs = build_dirs(arch);
    for d in &dirs {
        let reads = reads_of(d, true)?;
        for p in uncovered(s, &reads) {
            bad.insert(p);
        }
    }
    if bad.is_empty() {
        println!(
            "stage {}: the {} build directories read no repository file outside its key",
            s.name,
            dirs.len()
        );
        return Ok(());
    }
    let list: Vec<String> = bad.into_iter().collect();
    Err(Error::msg(format!(
        "stage {} reads repository files its key does not cover; add them to its \
         `glue` (aosp/) or `inputs` in xtask/src/farm.rs:\n  {}",
        s.name,
        list.join("\n  ")
    )))
}

fn python() -> Command {
    Command::new(std::env::var("PYTHON").unwrap_or_else(|_| "python".into()))
}

fn run_py(args: &[&str], envs: &[(&str, String)]) -> Result<()> {
    let root = util::repo_root();
    let mut c = python();
    c.args(args).current_dir(&root);
    for (k, v) in envs {
        c.env(k, v);
    }
    util::run(&mut c)
}

/// Builds a stage from sources, its dependencies' outputs already in place.
pub fn build(s: &Stage, arch: &str) -> Result<()> {
    let arch = stage_arch(s, arch);
    let root = util::repo_root();
    let guest = "aosp/tools/build_guest.py";
    match s.name {
        "sysroot" => run_py(
            &[
                guest, "--arch", arch, "sysroot", "builtins", "bionic", "libcxx",
            ],
            &[],
        ),
        "tests" => run_py(&[guest, "--arch", arch, "aosp", "tests"], &[]),
        "art" => run_py(&[guest, "--arch", arch, "art"], &[]),
        "binder" => {
            let aidl = root.join("out/host/x64/bin/aidl.exe");
            run_py(
                &[guest, "--arch", arch, "binder"],
                &[("ANDRUNA_AIDL", aidl.display().to_string())],
            )
        }
        "input" => {
            let aidl = root.join("out/host/x64/bin/aidl.exe");
            run_py(
                &[guest, "--arch", arch, "input"],
                &[("ANDRUNA_AIDL", aidl.display().to_string())],
            )
        }
        "gles" => {
            run_py(
                &["crates/andruna-gles/tools/build_guest.py", "--arch", arch],
                &[],
            )?;
            run_py(
                &["crates/andruna-vulkan/tools/build_guest.py", "--arch", arch],
                &[],
            )
        }
        "hwui" => {
            run_py(
                &["crates/andruna-gles/tools/build_guest.py", "--arch", arch],
                &[],
            )?;
            let jobs = std::env::var("ANDRUNA_JOBS").unwrap_or_else(|_| "4".into());
            let aidl = root.join("out/host/x64/bin/aidl.exe").display().to_string();
            // KEEP_GOING: a failed build reports every source that fails,
            // not the first one only.
            let env = [
                ("ANDRUNA_JOBS", jobs),
                ("ANDRUNA_AIDL", aidl),
                ("KEEP_GOING", "1".into()),
            ];
            run_py(&[guest, "--arch", arch, "hwui"], &env)
        }
        "java" => run_py(&["spikes/s1/java/build_boot.py", "--skip-verify"], &[]),
        "libcore-tests" => run_py(&["tests/libcore/build.py"], &[]),
        "framework-java" => {
            run_py(&["aosp/framework/build.py"], &[])?;
            run_py(&["tests/framework/build.py"], &[])
        }
        // The input stage (stage binder and libinput) again for the
        // generated headers, which its artifact does not carry, then the
        // framework's natives with the input natives on libinput.
        "framework" => {
            let aidl = root.join("out/host/x64/bin/aidl.exe");
            run_py(
                &[guest, "--arch", arch, "input", "framework"],
                &[("ANDRUNA_AIDL", aidl.display().to_string())],
            )
        }
        "host" => run_py(
            &[
                "aosp/tools/build_host.py",
                "--arch",
                arch,
                "aidl",
                "rsg-generator",
            ],
            &[],
        ),
        "angle" => crate::angle::build(&crate::angle::Options {
            arch: Arch::parse(arch)?,
            debug: false,
        }),
        "boot-image" => {
            let a = Arch::parse(arch)?;
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            util::run(
                Command::new(cargo)
                    .args(["build", "--release", "-p", "andruna-app", "--target"])
                    .arg(a.rust_target())
                    .current_dir(&root),
            )?;
            let app = root
                .join("target")
                .join(a.rust_target())
                .join("release")
                .join("andruna-app.exe");
            util::run(
                Command::new(app)
                    .arg("--art-root")
                    .arg(root.join(format!("out/guest/{arch}/art-root")))
                    .arg("--compile-boot")
                    .current_dir(&root),
            )
        }
        other => Err(Error::msg(format!("no build recipe for stage {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_consistent() {
        for s in STAGES {
            for (d, a) in deps_of(s, "x64") {
                assert!(d.wave < s.wave, "{} must come after {}", s.name, d.name);
                assert_eq!(a, stage_arch(d, a));
            }
            for p in s.projects {
                assert!(!p.ends_with('/'));
            }
            assert!(!s.outputs.is_empty());
        }
    }

    /// RenderScript (ADR 0222): stage host builds rsg-generator from
    /// frameworks/rs, the framework stage (after host) the libraries, which
    /// it uploads; frameworks/rs is pinned in aosp.lock.
    #[test]
    fn renderscript_comes_from_host_and_framework() {
        let host = stage("host").unwrap();
        let fw = stage("framework").unwrap();
        assert!(host.projects.contains(&"frameworks/rs"));
        assert!(fw.projects.contains(&"frameworks/rs"));
        assert!(
            deps_of(fw, "x64")
                .iter()
                .any(|(d, a)| d.name == "host" && *a == "x64")
        );
        for lib in [
            "librs_jni.so",
            "libRS.so",
            "libRS_internal.so",
            "libRSDriver.so",
            "libRSCpuRef.so",
            "libRSCacheDir.so",
        ] {
            let want = format!("out/guest/{{arch}}/art-root/lib64/{lib}");
            assert!(
                fw.outputs
                    .iter()
                    .any(|o| matches!(o, Out::File(p) if *p == want)),
                "{lib} is not a framework output"
            );
        }
        let lock = Lock::parse(
            &fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../aosp/aosp.lock"))
                .unwrap(),
        )
        .unwrap();
        assert!(lock.projects.iter().any(|p| p.path == "frameworks/rs"));
    }

    #[test]
    fn input_replaces_the_binder_system_root_after_it() {
        // Both stages write system-root; input's is a superset and must be
        // installed last (fetch-guest installs in table order per wave).
        let pos = |n: &str| STAGES.iter().position(|s| s.name == n).unwrap();
        assert!(pos("input") > pos("binder"));
        assert_eq!(stage("input").unwrap().wave, stage("binder").unwrap().wave);
        assert_eq!(
            stage("input").unwrap().projects,
            stage("binder").unwrap().projects
        );
    }

    #[test]
    fn names() {
        let k = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(artifact_name("art", "x64"), "guest-art-x64");
        assert_eq!(
            marker_name("art", "x64", k),
            "farm-key-art-x64-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(
            expand("out/{arch}/javalib/{isa}", "x64"),
            "out/x64/javalib/x86_64"
        );
        assert_eq!(stage_arch(stage("java").unwrap(), "arm64"), "any");
    }

    #[test]
    fn glue_selection() {
        let art = stage("art").unwrap();
        let fw = stage("framework").unwrap();
        assert!(glue_wanted(art, "aosp/modules/libart.cmake"));
        assert!(glue_wanted(art, "aosp/overlay/art-gen/src/statsd_none.cc"));
        assert!(!glue_wanted(art, "aosp/aosp.lock"));
        assert!(!glue_wanted(art, "aosp/README.md"));
        assert!(!glue_wanted(art, "aosp/angle/CMakeLists.txt"));
        assert!(!glue_wanted(art, "aosp/host/aidl.cmake"));
        // The framework's natives are not the art stage's glue.
        assert!(!glue_wanted(art, "aosp/modules/framework_natives.cmake"));
        assert!(!glue_wanted(art, "aosp/modules/sqlite.cmake"));
        assert!(!glue_wanted(art, "aosp/guest/jni/andruna_jni.h"));
        assert!(!glue_wanted(art, "aosp/guest/framework.cmake"));
        assert!(glue_wanted(fw, "aosp/modules/sqlite.cmake"));
        assert!(glue_wanted(fw, "aosp/guest/jni/andruna_jni.h"));
        assert!(glue_wanted(fw, "aosp/modules/libart.cmake"));
        // Prefixes match whole path components.
        assert!(!glue_wanted(art, "aosp/guest/art.cmake.orig"));
        assert!(!glue_wanted(art, "aosp/modules/libart.cmake2"));
        assert!(glue_wanted(stage("host").unwrap(), "aosp/host/aidl.cmake"));
        assert!(!glue_wanted(
            stage("host").unwrap(),
            "aosp/modules/libbase.cmake"
        ));
        assert!(glue_wanted(
            stage("angle").unwrap(),
            "aosp/angle/CMakeLists.txt"
        ));
        assert!(!glue_wanted(
            stage("java").unwrap(),
            "aosp/tools/build_guest.py"
        ));
    }

    #[test]
    fn every_aosp_file_is_some_stages_glue_or_not_a_build_input() {
        // Files of aosp/ no stage lists: they must not be build inputs.
        // Adding a file to aosp/ that a stage reads without listing it
        // fails that stage's farm build (check_reads, prune_glue).
        let tree = Tree::at("HEAD").unwrap();
        let unlisted: Vec<&String> = tree
            .under("aosp")
            .map(|(p, _)| p)
            .filter(|p| *p != "aosp/aosp.lock" && !p.ends_with(".md"))
            .filter(|p| !STAGES.iter().any(|s| glue_wanted(s, p)))
            .collect();
        for p in &unlisted {
            assert!(
                p.starts_with("aosp/tools/")
                    || p.starts_with("aosp/fonts/")
                    || p.starts_with("aosp/guest/")
                    || p.starts_with("aosp/cmake/"),
                "{p} is no stage's glue"
            );
        }
    }

    #[test]
    fn repo_paths_are_found_in_ninja_text() {
        let root = Path::new(r"D:\a\andruna\andruna");
        let text = "build x.o: CXX_COMPILER__t D$:/a/andruna/andruna/aosp/guest/jni/a.cpp || gen\n\
            FLAGS = -isystem D:/a/andruna/andruna/aosp/overlay/include \"-ID:/a/andruna/andruna/aosp/guest/graphics\"\n\
            -include;D:/A/andruna/andruna/aosp/guest/jni/andruna_jni.h\n\
            command = cmake -SD:/a/andruna/andruna/aosp/guest -BD:/a/andruna/andruna/out/guest/x64/art\n\
            COMMAND python D:/a/andruna/andruna/aosp/modules/../tools/gen_android_ids.py\n\
            D:/a/andruna/andruna/out/guest/../../aosp/cmake/./android.cmake\n\
            D:\\a\\andruna\\andruna\\third_party\\aosp\\art\\x.h\n    D:\\a\\andruna\\andruna\\aosp\\overlay\\include\\andruna\\data_model.h\n";
        let found: Vec<String> = repo_paths_in(text, root).into_iter().collect();
        assert_eq!(
            found,
            [
                "aosp/cmake/android.cmake",
                "aosp/guest",
                "aosp/guest/graphics",
                "aosp/guest/jni/a.cpp",
                "aosp/guest/jni/andruna_jni.h",
                "aosp/overlay/include",
                "aosp/overlay/include/andruna/data_model.h",
                "aosp/tools/gen_android_ids.py",
            ]
        );
    }

    #[test]
    fn reads_outside_the_glue_are_reported() {
        let art = stage("art").unwrap();
        let reads: Vec<String> = [
            "aosp/guest",
            "aosp/guest/art.cmake",
            "aosp/overlay/include/andruna/data_model.h",
            "aosp/modules/sqlite.cmake",
            "aosp/guest/jni/andruna_jni.h",
            "crates/andruna-gles/guest/egl.c",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            uncovered(art, &reads),
            [
                "aosp/modules/sqlite.cmake",
                "aosp/guest/jni/andruna_jni.h",
                "crates/andruna-gles/guest/egl.c"
            ]
        );
        assert!(uncovered(stage("framework").unwrap(), &reads[..3]).is_empty());
        // hwui does not read the framework's natives.
        assert_eq!(
            uncovered(
                stage("hwui").unwrap(),
                &["aosp/guest/jni/andruna_jni.h".to_string()]
            ),
            ["aosp/guest/jni/andruna_jni.h"]
        );
    }

    #[test]
    fn keys_of_head_are_stable_and_distinct() {
        let tree = Tree::at("HEAD").unwrap();
        let mut memo = BTreeMap::new();
        let a = key(&tree, stage("art").unwrap(), "x64", &mut memo).unwrap();
        let b = key(&tree, stage("art").unwrap(), "arm64", &mut BTreeMap::new()).unwrap();
        let again = key(&tree, stage("art").unwrap(), "x64", &mut BTreeMap::new()).unwrap();
        assert_eq!(a, again);
        assert_ne!(a, b);
        // The dependency keys are part of the material.
        let m = key_material(&tree, stage("art").unwrap(), "x64", &mut memo).unwrap();
        assert!(m.contains(&format!("dep sysroot-x64 {}", memo["sysroot-x64"])));
        assert!(m.contains("project art platform/art "));
        assert!(m.contains("file 100644 blob "));
        assert!(!m.contains("aosp/README.md"));
    }
}
