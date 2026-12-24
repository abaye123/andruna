//! `andruna-app`: the per-app host process (docs/spec/03-components.md).
//!
//! This first version starts ART on andruna-linker with a class path and a
//! main class, as `dalvikvm` does on Android:
//!
//! ```text
//! andruna-app [options] --classpath <dex|jar>[;...] <MainClass> [args...]
//! andruna-app [options] --compile-boot        boot image with dex2oat
//! andruna-app [options] --compile <dex|jar>   app code with dex2oat (AOT)
//! andruna-app [options] --exec <elf> [args...] a native guest program
//! ```
//!
//! Guest code gets OpenGL ES and EGL from andruna-gles (ANGLE on Direct3D
//! 11): [`gles_guest_dir`] holds the guest's `libEGL.so` and friends and is
//! on the library search path, and the process registers andruna-gles's
//! host symbols before the linker starts. With `--compositor <handles>`
//! (inherited handles of a window channel, see andruna-compositor's
//! `producer` module) the guest's windows are the compositor's surfaces.
//!
//! The process mounts the guest file tree with andruna-lx (see [`Layout`]),
//! then andruna-linker loads ART's `dalvikvm` (or `dex2oat`) with the real
//! guest bionic and starts it on a guest main thread; the guest ends the
//! process with its exit status.
//!
//! `andruna-app --host` is the same process started by sysd for a package:
//! the assignment comes over the host channel and the boot image from the
//! view sysd mapped ([`host`]). The framework comes in a later phase.
//!
//! `andruna-app --child <handle>` runs a program a guest started with
//! `execve` after `vfork` ([`child`], ADR 0225).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use andruna_compositor::producer::Connection;

pub mod alloc_sites;
pub mod child;
pub mod display;
pub mod fonts;
pub mod framework;
pub mod host;
pub mod layout;
pub mod memory_maps;
pub mod surfaces;
pub mod web_way;
pub mod window_host;
pub mod window_input;
pub mod window_surface;

pub use layout::{ArtRoot, Layout};

/// The instruction set name ART uses for this build's architecture.
pub const ISA: &str = if cfg!(target_arch = "x86_64") {
    "x86_64"
} else {
    "arm64"
};

/// The boot class path jars, in order: the ART module's core libraries and
/// Bouncy Castle, then Conscrypt (on Android in the com.android.conscrypt
/// APEX; here in the ART root's javalib, ADR 0021).
pub const BOOT_JARS: [&str; 6] = [
    "core-oj.jar",
    "core-libart.jar",
    "core-icu4j.jar",
    "bouncycastle.jar",
    "conscrypt.jar",
    "okhttp.jar",
];

/// The framework's boot class path jars after BOOT_JARS (in
/// `/system/framework`, from the ART root's `framework` directory; built by
/// aosp/framework/build.py, docs/plan/phase2/framework-build.md).
pub const FRAMEWORK_JARS: [&str; 4] = [
    "framework.jar",
    "framework-location.jar",
    "framework-telecom.jar",
    "framework-connectivity-t.jar",
];
/// Guest directory of the framework's jars and framework-res.apk.
pub const SYSTEM_FRAMEWORK: &str = "/system/framework";
/// dex2oat's compiler filter for the boot image extension.
pub const FRAMEWORK_BOOT_FILTER: &str = "speed";
/// Guest path of the boot image extension with the framework's jars (ART
/// inserts the ISA directory; one image file per jar, named after the
/// first).
pub const FRAMEWORK_BOOT_IMAGE: &str = "/system/framework/boot-framework.art";

/// Guest directory of the ART module.
pub const ART_APEX: &str = "/apex/com.android.art";
/// Guest directory of the boot class path jars and the boot image.
pub const JAVALIB: &str = "/apex/com.android.art/javalib";
/// Guest directory of ICU's data file.
pub const ICU_DATA: &str = "/apex/com.android.i18n/etc/icu";
/// Guest directory of the time zone data module.
pub const TZDATA_APEX: &str = "/apex/com.android.tzdata";
/// Guest path of the boot image (ART inserts the ISA directory).
pub const BOOT_IMAGE: &str = "/apex/com.android.art/javalib/boot.art";
/// ART_BASE_ADDRESS of the build (aosp/modules/libartbase.cmake, S2):
/// below it Windows leaves the address space free.
pub const BOOT_IMAGE_BASE: &str = "0x60000000";

/// Most compiler threads of one dex2oat run. dex2oat starts one per
/// processor by default, and each holds its own compiler memory; on a PC
/// with many processors that multiplies what a compilation commits
/// (ADR 0221).
pub const DEX2OAT_MAX_THREADS: usize = 4;

/// dex2oat's `-j`: the processors, at most [`DEX2OAT_MAX_THREADS`].
pub fn dex2oat_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, DEX2OAT_MAX_THREADS)
}

/// How compiled code is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The interpreter only (`-Xint`).
    Int,
    /// The interpreter and the JIT (`-Xusejit:true`).
    Jit,
    /// AOT code from dex2oat (boot image and the app's odex), no JIT.
    Aot,
}

impl Mode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "int" => Ok(Mode::Int),
            "jit" => Ok(Mode::Jit),
            "aot" => Ok(Mode::Aot),
            _ => Err(format!("unknown mode '{s}' (int, jit or aot)")),
        }
    }
}

/// What the process does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Runs `main` of `class` with the class path.
    Run {
        classpath: Vec<PathBuf>,
        class: String,
        args: Vec<String>,
    },
    /// Compiles the boot class path into the boot image (with
    /// [`Options::framework`], the framework's jars into the boot image
    /// extension on top of it).
    CompileBoot,
    /// Compiles the class path entries against the boot image, for a
    /// class loader described by `class_loader_context` (dex2oat's
    /// syntax: `PCL[]`, or with the shared library jars as parents).
    Compile {
        classpath: Vec<PathBuf>,
        class_loader_context: String,
    },
    /// Runs a native guest program (Android ELF) in the app process's
    /// tree: the program's directory is `/data/app/cp0`.
    Exec { exe: PathBuf, args: Vec<String> },
}

/// Parsed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub art_root: Option<PathBuf>,
    pub data: Option<PathBuf>,
    pub mode: Mode,
    /// Start without the boot image even when it exists (the boot class
    /// path then runs interpreted or JIT-compiled too).
    pub no_boot_image: bool,
    /// Extra runtime options for ART (`-X...`), in order.
    pub art_options: Vec<String>,
    /// The window channel's inherited handles (`--compositor`).
    pub compositor: Option<String>,
    /// Run with the framework: the framework jars on the boot class path,
    /// the framework's natives registered (andruna_app_process,
    /// AndroidRuntime::start).
    pub framework: bool,
    /// Handles another process duplicated into this one open as
    /// `/dev/andruna-handle/<value>` (`--adopt-handles`, ADR 0089).
    pub adopt_handles: bool,
    pub action: Action,
}

pub const USAGE: &str = "\
usage: andruna-app [options] --classpath <dex|jar>[;...] <MainClass> [args...]
       andruna-app [options] --compile-boot
       andruna-app [options] --compile <dex|jar>[;...]
       andruna-app [options] --exec <elf> [args...]
       andruna-app --host   (started by sysd, assignment over the host channel)

options:
  --mode int|jit|aot   interpreter, JIT (default) or AOT code from dex2oat
  --no-boot-image      start without the boot image
  --framework          run with the Android framework (framework.jar and its
                       natives, framework-res.apk); main() gets the class
                       name as its first argument, as under app_process;
                       with --compile-boot, compiles the framework's jars
                       into the boot image extension (boot-framework.art)
  --art-root <dir>     the ART module (lib64, bin, javalib, icu); default:
                       ANDRUNA_ART_ROOT, else the art directory next to
                       this executable
  --data <dir>         Windows directory mounted as the guest /; default
                       %TEMP%\\andruna-app
  --compositor <handles>
                       the window channel's inherited handles
                       (section:capacity:to_app:to_compositor, hex); the
                       guest's windows are then the compositor's surfaces
  --adopt-handles      handles passed to this process (inherited or
                       duplicated) open as /dev/andruna-handle/<value>
  --class-loader-context <context>
                       with --compile, the app's class loader in dex2oat's
                       syntax (default PCL[]; with shared libraries
                       PCL[]{PCL[<jar>]}), so that ART uses the code
  -X<option>, -D<name>=<value>, -verbose:<what>
                       passed to ART";

fn split_classpath(s: &str) -> Vec<PathBuf> {
    s.split(';')
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Options, String> {
    // --adopt-handles among the options (before the action and its
    // arguments, which belong to the program).
    let action = args
        .iter()
        .position(|a| {
            matches!(
                a.as_str(),
                "--classpath" | "-cp" | "-classpath" | "--exec" | "--compile" | "--compile-boot"
            )
        })
        .unwrap_or(args.len());
    let adopt_handles = args[..action].iter().any(|a| a == "--adopt-handles");
    let rest: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| *i >= action || *a != "--adopt-handles")
        .map(|(_, a)| a.clone())
        .collect();
    let mut o = parse_options(&rest)?;
    o.adopt_handles = adopt_handles;
    Ok(o)
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut art_root = None;
    let mut data = None;
    let mut mode = Mode::Jit;
    let mut no_boot_image = false;
    let mut framework = false;
    let mut art_options = Vec::new();
    let mut compositor = None;
    let mut context = String::from("PCL[]");
    let mut i = 0;
    let value = |i: usize, name: &str| -> Result<String, String> {
        args.get(i)
            .cloned()
            .ok_or_else(|| format!("{name} needs a value"))
    };
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--art-root" => {
                i += 1;
                art_root = Some(PathBuf::from(value(i, a)?));
            }
            "--data" => {
                i += 1;
                data = Some(PathBuf::from(value(i, a)?));
            }
            "--mode" => {
                i += 1;
                mode = Mode::parse(&value(i, a)?)?;
            }
            "--no-boot-image" => no_boot_image = true,
            "--class-loader-context" => {
                i += 1;
                context = value(i, a)?;
            }
            "--compositor" => {
                i += 1;
                compositor = Some(value(i, a)?);
            }
            "--exec" => {
                i += 1;
                let exe = PathBuf::from(value(i, a)?);
                return Ok(Options {
                    art_root,
                    data,
                    mode,
                    no_boot_image,
                    art_options,
                    compositor,
                    framework: false,
                    adopt_handles: false,
                    action: Action::Exec {
                        exe,
                        args: args[i + 1..].to_vec(),
                    },
                });
            }
            "--framework" => framework = true,
            "--compile-boot" => {
                let mut o = finish(
                    art_root,
                    data,
                    mode,
                    no_boot_image,
                    art_options,
                    compositor,
                    Action::CompileBoot,
                    &args[i + 1..],
                )?;
                o.framework = framework;
                return Ok(o);
            }
            "--compile" => {
                i += 1;
                let classpath = split_classpath(&value(i, a)?);
                let mut o = finish(
                    art_root,
                    data,
                    mode,
                    no_boot_image,
                    art_options,
                    compositor,
                    Action::Compile {
                        classpath,
                        class_loader_context: context,
                    },
                    &args[i + 1..],
                )?;
                o.framework = framework;
                return Ok(o);
            }
            "--classpath" | "-cp" | "-classpath" => {
                i += 1;
                let classpath = split_classpath(&value(i, a)?);
                let class = args
                    .get(i + 1)
                    .cloned()
                    .ok_or("missing main class after the class path")?;
                if class.starts_with('-') {
                    return Err(format!("options go before the class path: {class}"));
                }
                return Ok(Options {
                    art_root,
                    data,
                    mode,
                    no_boot_image,
                    art_options,
                    compositor,
                    framework,
                    adopt_handles: false,
                    action: Action::Run {
                        classpath,
                        class,
                        args: args[i + 2..].to_vec(),
                    },
                });
            }
            x if x.starts_with("-X") || x.starts_with("-D") || x.starts_with("-verbose:") => {
                art_options.push(x.to_string())
            }
            x => return Err(format!("unknown argument '{x}'")),
        }
        i += 1;
    }
    Err("nothing to do: give --classpath, --exec, --compile or --compile-boot".into())
}

#[allow(clippy::too_many_arguments)]
fn finish(
    art_root: Option<PathBuf>,
    data: Option<PathBuf>,
    mode: Mode,
    no_boot_image: bool,
    art_options: Vec<String>,
    compositor: Option<String>,
    action: Action,
    rest: &[String],
) -> Result<Options, String> {
    if let Some(x) = rest.first() {
        return Err(format!("unexpected argument '{x}'"));
    }
    if let Action::Compile { classpath, .. } = &action
        && classpath.is_empty()
    {
        return Err("--compile needs a dex or jar file".into());
    }
    Ok(Options {
        art_root,
        data,
        mode,
        no_boot_image,
        art_options,
        compositor,
        framework: false,
        adopt_handles: false,
        action,
    })
}

/// The class path of an action: what [`Layout::install`] mounts under
/// `/data/app` (for `--exec`, the program).
pub fn mounted_entries(action: &Action) -> Vec<PathBuf> {
    match action {
        Action::Run { classpath, .. } | Action::Compile { classpath, .. } => classpath.clone(),
        Action::Exec { exe, .. } => vec![exe.clone()],
        Action::CompileBoot => vec![],
    }
}

/// Environment variable naming the directory of the guest GLES libraries
/// (`libEGL.so`, `libGLESv1_CM.so`, `libGLESv2.so`, `libGLESv3.so`,
/// `libandruna_window.so`, built by andruna-gles's `tools/build_guest.py`).
pub const GLES_GUEST_VAR: &str = "ANDRUNA_GLES_GUEST";

/// The guest GLES libraries: `ANDRUNA_GLES_GUEST`, else `gles` next to the
/// executable (the runtime layout; ANGLE's DLLs are in `angle` there, see
/// andruna-gles's `angle` module). `None` when neither has `libEGL.so`.
pub fn gles_guest_dir(exe_dir: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os(GLES_GUEST_VAR)
        .map(PathBuf::from)
        .or_else(|| exe_dir.map(|d| d.join("gles")))
        .filter(|d| d.join("libEGL.so").is_file())
}

/// Set by sysd for the processes it starts when the PC gives apps Vulkan
/// (ADR 0265).
pub const VULKAN_VAR: &str = "ANDRUNA_VULKAN";

/// The directory of the guest's `libvulkan.so`, `vulkan` in the GLES
/// libraries' one, for a process whose apps see Vulkan. Without it an app
/// finds no `libvulkan.so`, as on a device without Vulkan.
pub fn vulkan_guest_dir(gles: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os(VULKAN_VAR)?;
    Some(gles?.join("vulkan")).filter(|d| d.join("libvulkan.so").is_file())
}

/// `--vulkan-probe`: prints the features the PC's Vulkan driver gives
/// apps, `name=version` a line; nothing without a usable driver. A process
/// of its own, so that sysd never has the graphics driver in it.
pub fn vulkan_probe() {
    for (name, version) in andruna_vulkan::instance::features() {
        println!("{name}={version}");
    }
}

/// A guest program run: what andruna-linker starts.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The executable (Windows path).
    pub exe: PathBuf,
    /// Its `argv` (guest strings; `argv[0]` is the guest path).
    pub argv: Vec<String>,
    pub env: Vec<String>,
    /// Library directories (Windows paths) for the linker.
    pub search: Vec<PathBuf>,
}

/// The guest boot class path.
pub fn boot_classpath() -> String {
    BOOT_JARS
        .iter()
        .map(|j| format!("{JAVALIB}/{j}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// The guest boot class path with the framework's jars after the ART
/// module's (the order of Android's BOOTCLASSPATH).
pub fn framework_boot_classpath() -> String {
    let mut bcp = boot_classpath();
    for j in FRAMEWORK_JARS {
        bcp.push(':');
        bcp.push_str(&format!("{SYSTEM_FRAMEWORK}/{j}"));
    }
    bcp
}

fn guest_env(layout: &Layout) -> Vec<String> {
    vec![
        "ANDROID_ROOT=/system".into(),
        "ANDROID_DATA=/data".into(),
        format!("ANDROID_ART_ROOT={ART_APEX}"),
        "ANDROID_I18N_ROOT=/apex/com.android.i18n".into(),
        format!("ANDROID_TZDATA_ROOT={TZDATA_APEX}"),
        format!("BOOTCLASSPATH={}", boot_classpath()),
        "HOME=/data/local/tmp".into(),
        "TMPDIR=/data/local/tmp".into(),
        format!("PATH={ART_APEX}/bin:/system/bin"),
        format!("ANDRUNA_DATA={}", layout.data.display()),
    ]
}

/// The guest program for `opts` on `layout`.
pub fn plan(opts: &Options, layout: &Layout) -> Result<Plan, String> {
    let bcp = boot_classpath();
    let art = &layout.art;
    let mut search = vec![art.lib()];
    // Guest libraries link against libEGL.so and libGLESv*.so from here.
    let gles = gles_guest_dir(exe_dir().as_deref());
    search.extend(vulkan_guest_dir(gles.as_deref()));
    search.extend(gles);
    let env = guest_env(layout);
    let runtime = |xs: &[&str]| -> Vec<String> {
        xs.iter()
            .flat_map(|x| ["--runtime-arg".to_string(), x.to_string()])
            .collect()
    };
    match &opts.action {
        Action::Run {
            classpath,
            class,
            args,
        } if opts.framework => {
            // AndroidRuntime::start: the VM options, then the class; the
            // boot class path and class path come from the environment, as
            // on Android (BOOTCLASSPATH, CLASSPATH).
            art.validate_framework()?;
            let fbcp = framework_boot_classpath();
            // RuntimeInit first, as app_process starts every process outside
            // the zygote (commonInit: uncaught exception handlers, time
            // zone, logging, HTTP user agent, socket tagger).
            let mut argv = vec![
                format!("{ART_APEX}/bin/andruna_app_process"),
                "--runtime-init".to_string(),
            ];
            argv.push(format!("-Xbootclasspath:{fbcp}"));
            argv.push(format!("-Xbootclasspath-locations:{fbcp}"));
            let image = !opts.no_boot_image && art.boot_image().is_file();
            if opts.mode == Mode::Aot && !image {
                return Err(format!(
                    "--mode aot needs the boot image ({}); run andruna-app --compile-boot",
                    art.boot_image().display()
                ));
            }
            // The boot image covers the ART module's jars, its extension
            // (when compiled) the framework's; without the extension the
            // framework's jars are opened without an image.
            let extension = image && art.framework_boot_image().is_file();
            argv.push(if extension {
                format!("-Ximage:{BOOT_IMAGE}:{FRAMEWORK_BOOT_IMAGE}")
            } else if image {
                format!("-Ximage:{BOOT_IMAGE}")
            } else {
                format!("-Ximage:{JAVALIB}/none.art")
            });
            argv.push("-Xnoimage-dex2oat".into());
            argv.push(
                match opts.mode {
                    Mode::Int => "-Xint",
                    Mode::Jit => "-Xusejit:true",
                    Mode::Aot => "-Xusejit:false",
                }
                .into(),
            );
            argv.extend(opts.art_options.iter().cloned());
            argv.push(class.clone());
            argv.extend(args.iter().cloned());
            let mut env: Vec<String> = env
                .into_iter()
                .filter(|e| !e.starts_with("BOOTCLASSPATH="))
                .collect();
            env.push(format!("BOOTCLASSPATH={fbcp}"));
            env.push(format!(
                "CLASSPATH={}",
                layout.guest_classpath(classpath)?.join(":")
            ));
            Ok(Plan {
                exe: art.bin().join("andruna_app_process"),
                argv,
                env,
                search,
            })
        }
        Action::Run {
            classpath,
            class,
            args,
        } => {
            let mut argv = vec![format!("{ART_APEX}/bin/dalvikvm")];
            argv.push(format!("-Xbootclasspath:{bcp}"));
            argv.push(format!("-Xbootclasspath-locations:{bcp}"));
            let image = !opts.no_boot_image && art.boot_image().is_file();
            if opts.mode == Mode::Aot && !image {
                return Err(format!(
                    "--mode aot needs the boot image ({}); run andruna-app --compile-boot",
                    art.boot_image().display()
                ));
            }
            if image {
                argv.push(format!("-Ximage:{BOOT_IMAGE}"));
            } else {
                // A boot image path that does not exist: ART starts
                // without one.
                argv.push(format!("-Ximage:{JAVALIB}/none.art"));
            }
            argv.push("-Xnoimage-dex2oat".into());
            argv.push(
                match opts.mode {
                    Mode::Int => "-Xint",
                    Mode::Jit => "-Xusejit:true",
                    Mode::Aot => "-Xusejit:false",
                }
                .into(),
            );
            argv.extend(opts.art_options.iter().cloned());
            argv.push("-cp".into());
            argv.push(layout.guest_classpath(classpath)?.join(":"));
            argv.push(class.clone());
            argv.extend(args.iter().cloned());
            Ok(Plan {
                exe: art.bin().join("dalvikvm"),
                argv,
                env,
                search,
            })
        }
        Action::Exec { exe, args } => {
            let mut argv = layout.guest_classpath(std::slice::from_ref(exe))?;
            argv.extend(args.iter().cloned());
            if let Some(d) = std::path::absolute(exe)
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
            {
                search.push(d);
            }
            Ok(Plan {
                exe: exe.clone(),
                argv,
                env,
                search,
            })
        }
        Action::CompileBoot if opts.framework => {
            // The boot image extension: the framework's jars compiled on
            // top of the primary boot image (dex2oat with --boot-image and
            // no --base); the runtime's boot class path is the full one,
            // which must end with the compiled jars.
            art.validate_framework()?;
            if !art.boot_image().is_file() {
                return Err(format!(
                    "--framework --compile-boot needs the boot image ({}); run andruna-app --compile-boot",
                    art.boot_image().display()
                ));
            }
            let fbcp = framework_boot_classpath();
            let out = format!("{SYSTEM_FRAMEWORK}/{ISA}");
            let mut argv = vec![format!("{ART_APEX}/bin/dex2oat")];
            // The heap's region space is reserved below 4 GB at twice the
            // heap size, so the heap stays at the primary image's 512 MB.
            argv.extend(runtime(&["-Xms64m", "-Xmx512m"]));
            argv.push(format!("-j{}", dex2oat_threads()));
            for j in FRAMEWORK_JARS {
                argv.push(format!("--dex-file={SYSTEM_FRAMEWORK}/{j}"));
                argv.push(format!("--dex-location={SYSTEM_FRAMEWORK}/{j}"));
            }
            argv.extend([
                format!("--boot-image={BOOT_IMAGE}"),
                // Multi-image names each file boot-<jar>: boot-framework.art,
                // boot-framework-location.art, boot-framework-telecom.art.
                format!("--image={out}/boot.art"),
                format!("--oat-file={out}/boot.oat"),
                format!("--oat-location={out}/boot.oat"),
                format!("--instruction-set={ISA}"),
                format!("--compiler-filter={FRAMEWORK_BOOT_FILTER}"),
                "--image-format=uncompressed".into(),
                "--android-root=/system".into(),
                "--strip".into(),
                "--avoid-storing-invocation".into(),
                "--abort-on-hard-verifier-error".into(),
                "--no-abort-on-soft-verifier-error".into(),
                "--compilation-reason=andruna".into(),
            ]);
            argv.extend(runtime(&[
                &format!("-Xbootclasspath:{fbcp}"),
                &format!("-Xbootclasspath-locations:{fbcp}"),
            ]));
            Ok(Plan {
                exe: art.bin().join("dex2oat"),
                argv,
                env,
                search,
            })
        }
        Action::CompileBoot => {
            let out = format!("{JAVALIB}/{ISA}");
            let mut argv = vec![format!("{ART_APEX}/bin/dex2oat")];
            argv.extend(runtime(&["-Xms64m", "-Xmx512m"]));
            argv.push(format!("-j{}", dex2oat_threads()));
            for j in BOOT_JARS {
                argv.push(format!("--dex-file={JAVALIB}/{j}"));
                argv.push(format!("--dex-location={JAVALIB}/{j}"));
            }
            argv.extend([
                format!("--image={out}/boot.art"),
                format!("--oat-file={out}/boot.oat"),
                format!("--oat-location={out}/boot.oat"),
                format!("--base={BOOT_IMAGE_BASE}"),
                format!("--instruction-set={ISA}"),
                "--compiler-filter=speed".into(),
                "--image-format=uncompressed".into(),
                "--android-root=/system".into(),
                "--strip".into(),
                "--avoid-storing-invocation".into(),
                "--abort-on-hard-verifier-error".into(),
                "--no-abort-on-soft-verifier-error".into(),
                "--compilation-reason=andruna".into(),
            ]);
            argv.extend(runtime(&[
                &format!("-Xbootclasspath:{bcp}"),
                &format!("-Xbootclasspath-locations:{bcp}"),
            ]));
            Ok(Plan {
                exe: art.bin().join("dex2oat"),
                argv,
                env,
                search,
            })
        }
        Action::Compile {
            classpath,
            class_loader_context,
        } => {
            if !art.boot_image().is_file() {
                return Err(format!(
                    "--compile needs the boot image ({}); run andruna-app --compile-boot",
                    art.boot_image().display()
                ));
            }
            if classpath.len() != 1 {
                return Err("--compile takes one dex or jar file".into());
            }
            let dex = layout.guest_classpath(classpath)?.remove(0);
            let (dir, file) = dex.rsplit_once('/').unwrap_or(("", &dex));
            let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
            // Where ART looks for the odex of a dex file outside the
            // dalvik-cache: <dir>/oat/<isa>/<name>.odex.
            layout.ensure_oat_dir(&classpath[0])?;
            // An app is compiled against the boot class path and boot image
            // it runs with (`--framework`: the framework's jars after ART's,
            // and the framework's boot image extension when it is
            // compiled), as Android compiles against the full
            // BOOTCLASSPATH. ART takes an odex whose boot class path is a
            // prefix of the runtime's, so code compiled against ART's jars
            // alone would run in an app whose classes resolve differently
            // (the framework's classes come first at run time).
            let (cbcp, image) = if opts.framework {
                art.validate_framework()?;
                let image = if art.framework_boot_image().is_file() {
                    format!("{BOOT_IMAGE}:{FRAMEWORK_BOOT_IMAGE}")
                } else {
                    BOOT_IMAGE.to_string()
                };
                (framework_boot_classpath(), image)
            } else {
                (bcp.clone(), BOOT_IMAGE.to_string())
            };
            let mut argv = vec![format!("{ART_APEX}/bin/dex2oat")];
            argv.extend(runtime(&["-Xms64m", "-Xmx256m"]));
            argv.push(format!("-j{}", dex2oat_threads()));
            argv.extend([
                format!("--dex-file={dex}"),
                format!("--dex-location={dex}"),
                format!("--oat-file={dir}/oat/{ISA}/{stem}.odex"),
                format!("--boot-image={image}"),
                format!("--class-loader-context={class_loader_context}"),
                format!("--instruction-set={ISA}"),
                "--compiler-filter=speed".into(),
                "--android-root=/system".into(),
                "--avoid-storing-invocation".into(),
                "--compilation-reason=andruna".into(),
            ]);
            argv.extend(runtime(&[
                &format!("-Xbootclasspath:{cbcp}"),
                &format!("-Xbootclasspath-locations:{cbcp}"),
            ]));
            Ok(Plan {
                exe: art.bin().join("dex2oat"),
                argv,
                env,
                search,
            })
        }
    }
}

/// Starts the plan on andruna-linker. Does not return: the guest ends the
/// process with its exit status.
pub fn execute(plan: Plan) -> Result<std::convert::Infallible, String> {
    use andruna_linker::process::{Program, run};
    if !plan.exe.is_file() {
        return Err(format!("{} not found", plan.exe.display()));
    }
    register_host_functions();
    // The name of the app's entry in the Windows volume mixer (sysd
    // passes it).
    if let Ok(name) = std::env::var("ANDRUNA_AUDIO_SESSION_NAME") {
        let icon = std::env::var("ANDRUNA_AUDIO_SESSION_ICON").ok();
        andruna_media::set_session_name(&name, icon.as_deref());
    }
    // The channels sysd captures over (ADR 0134).
    if let Some((control, data)) = host::capture_channels() {
        andruna_media::remote::set_channels(control, data);
    }
    // The camera channels (ADR 0151).
    if let Some((control, data)) = host::camera_channels() {
        andruna_media::camera_remote::set_channels(control, data);
    }
    let _ = andruna_lx::fs::set_cwd("/data/local/tmp");
    // A program the guest starts finds the same libraries (ADR 0225).
    andruna_lx::child::set_loader_search(&plan.search);
    let config = andruna_linker::Config {
        search: plan.search,
        ..Default::default()
    };
    run(Program {
        config,
        exe: plan.exe.display().to_string(),
        args: plan.argv,
        env: plan.env,
    })
    .map_err(|e| e.to_string())
}

/// Registers the host functions guest libraries import beyond the
/// loader's own, before the linker binds any guest library.
pub(crate) fn register_host_functions() {
    // `__andruna_gles_resolve` for the guest GLES stubs.
    andruna_gles::register();
    // `__andruna_vulkan_resolve` for libvulkan.so; the driver is loaded at
    // an app's first call.
    andruna_vulkan::register();
    // HostBridge's natives for libandruna_webview.so (ADR 0116).
    andruna_webview::register();
    // `__andruna_display_events_open` for the framework's
    // DisplayEventReceiver (ADR 0087).
    display::register();
    // `__andruna_child_surface` and the others for the view natives'
    // child surfaces (ADR 0120).
    surfaces::register();
    // The audio host functions (`andruna_audio_*`, ADR 0114).
    andruna_media::register();
}

/// How long the guest's `andruna_window_create` waits for the compositor
/// to hand over a surface.
const SURFACE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The process's window channel and, when the process owns its task window
/// (ADR 0172), that window. A process may have several one after the other:
/// its window closes while it goes on, and it gets another (ADR 0187, stage
/// 6).
#[derive(Default)]
struct TaskWindow {
    connection: Option<Arc<Connection>>,
    /// The task window when this process owns it.
    hwnd: Option<isize>,
    /// A window is on its way: who needs the connection waits for it.
    opening: bool,
}

static TASK_WINDOW: Mutex<TaskWindow> = Mutex::new(TaskWindow {
    connection: None,
    hwnd: None,
    opening: false,
});
static TASK_WINDOW_CHANGED: Condvar = Condvar::new();

fn task_window() -> MutexGuard<'static, TaskWindow> {
    TASK_WINDOW.lock().unwrap_or_else(|e| e.into_inner())
}

/// The window channel, while the process has one (`--compositor`, or its
/// own window's).
pub(crate) fn compositor_connection() -> Option<Arc<Connection>> {
    task_window().connection.clone()
}

/// The window channel to sysd's compositor, when that has the window.
pub(crate) fn sysd_compositor() -> Option<Arc<Connection>> {
    let w = task_window();
    w.connection.clone().filter(|_| w.hwnd.is_none())
}

/// The window channel; waits for the one that is opening.
fn awaited_connection(limit: std::time::Duration) -> Option<Arc<Connection>> {
    let (w, _) = TASK_WINDOW_CHANGED
        .wait_timeout_while(task_window(), limit, |w| {
            w.connection.is_none() && w.opening
        })
        .unwrap_or_else(|e| e.into_inner());
    w.connection.clone()
}

/// Opens the window channel given with `--compositor` (inherited handles)
/// and makes the compositor's surfaces the guest's windows.
pub fn connect_compositor(handles: &str) -> Result<(), String> {
    use andruna_compositor::channel::ChannelHandles;
    let h = ChannelHandles::parse(handles)
        .ok_or_else(|| format!("--compositor: bad handles '{handles}'"))?;
    // SAFETY: sysd (or the test host) started this process with these
    // handles inherited; nothing else in the process owns them.
    let c = unsafe { Connection::open(h) }.map_err(|e| format!("--compositor: {e}"))?;
    install_connection(Arc::new(c), None).map_err(|_| "--compositor given twice".to_string())
}

/// Makes `c` the process's window channel: the guest's windows are its
/// surfaces. Either the channel to sysd's compositor (`--compositor`) or
/// the one to the compositor this process runs for its own window `hwnd`
/// ([`window_host`]). An error when the process has one.
fn install_connection(c: Arc<Connection>, hwnd: Option<isize>) -> Result<(), ()> {
    {
        let mut w = task_window();
        if w.connection.is_some() {
            return Err(());
        }
        *w = TaskWindow {
            connection: Some(c),
            hwnd,
            opening: false,
        };
    }
    TASK_WINDOW_CHANGED.notify_all();
    static PROVIDERS: std::sync::Once = std::sync::Once::new();
    PROVIDERS.call_once(|| {
        andruna_gles::harness::set_window_provider(Some(Box::new(|_, _, _| {
            let c = awaited_connection(SURFACE_WAIT).ok_or("no compositor connection")?;
            let s = c
                .next_surface(SURFACE_WAIT)
                .ok_or("the compositor handed over no surface")?;
            Ok(s as Arc<dyn andruna_gles::window::WindowTarget>)
        })));
        // The window service's surfaces, by id (ADR 0085).
        andruna_gles::harness::set_surface_provider(Some(Box::new(|id, wait| {
            let c = awaited_connection(wait).ok_or("no compositor connection")?;
            let s = c
                .surface(id, wait)
                .ok_or_else(|| format!("the compositor attached no surface {id}"))?;
            Ok(s as Arc<dyn andruna_gles::window::WindowTarget>)
        })));
    });
    Ok(())
}

/// sysd gives the process another window: the connection of the one before
/// is not used any more, and what asks for a surface waits for the new one.
pub(crate) fn task_window_opening() {
    *task_window() = TaskWindow {
        opening: true,
        ..Default::default()
    };
}

/// The window that was announced ([`task_window_opening`]) does not come.
pub(crate) fn task_window_failed() {
    task_window().opening = false;
    TASK_WINDOW_CHANGED.notify_all();
}

/// Makes the window channel of the window this process runs itself
/// ([`window_host::WindowHost::open`]) the guest's: its windows are that
/// compositor's surfaces, and `hwnd`, the window, is the parent of the
/// app's WebViews ([`configure_webview`]). [`detach_guest_window`] follows
/// when the window closed.
pub fn attach_guest_window(c: Connection, hwnd: isize) -> Result<Arc<Connection>, String> {
    let c = Arc::new(c);
    install_connection(c.clone(), Some(hwnd))
        .map_err(|()| "the process has a window channel already".to_string())?;
    if andruna_webview::is_configured() {
        place_webviews();
    }
    Ok(c)
}

/// The window of `c` ([`attach_guest_window`]) is gone.
pub fn detach_guest_window(c: &Arc<Connection>) {
    let mut w = task_window();
    if w.connection.as_ref().is_some_and(|x| Arc::ptr_eq(x, c)) {
        *w = TaskWindow::default();
    }
}

/// Where the app's WebView windows go: into the task window this process
/// owns (`own_window`) as its children from the start, else adopted into
/// sysd's task window through `adopt` (the window channel to sysd's
/// compositor), else nowhere, hidden until the process gets a window.
fn webview_parent(
    own_window: Option<isize>,
    adopt: Option<andruna_webview::Adopter>,
) -> andruna_webview::Parent {
    match (own_window, adopt) {
        (Some(h), _) => andruna_webview::Parent::Window(h),
        (None, Some(a)) => andruna_webview::Parent::Adopted(a),
        (None, None) => andruna_webview::Parent::Hidden,
    }
}

/// The parent of the WebViews in the process's window as it is now; the
/// window's surfaces above the main one clip them.
fn current_webview_parent() -> andruna_webview::Parent {
    let (connection, own) = {
        let w = task_window();
        (w.connection.clone(), w.hwnd)
    };
    let adopter = connection.as_ref().filter(|_| own.is_none()).map(|c| {
        let c = c.clone();
        Arc::new(move |hwnd: isize| c.adopt_child(hwnd, std::time::Duration::from_secs(5)))
            as andruna_webview::Adopter
    });
    if let Some(c) = connection {
        c.set_occluder_handler(Box::new(|o| {
            andruna_webview::set_task_layout(o.area, o.scale, o.rects)
        }));
    }
    webview_parent(own, adopter)
}

/// Puts the WebViews into the process's window as it is now.
fn place_webviews() {
    andruna_webview::set_parent(current_webview_parent());
}

/// Takes the WebViews out of the process's own window, which is about to
/// be destroyed (and its child windows with it): they wait hidden for the
/// next one, as a view that an app keeps without an activity.
pub(crate) fn withdraw_webviews() {
    if andruna_webview::is_configured() {
        andruna_webview::set_task_layout([0; 4], 1.0, Vec::new());
        andruna_webview::set_parent(andruna_webview::Parent::Hidden);
    }
}

/// The app's WebViews (ADR 0116): their WebView2 profile in the folder
/// `profile` of the package's data directory, their windows children of the task window:
/// created in it when this process owns the window (`window_owner =
/// "app"`, ADR 0172), adopted into it through the compositor connection
/// when sysd does, hidden while there is none.
pub fn configure_webview(data_dir: &Path, profile: &str, proxy: andruna_webview::Proxy) {
    andruna_webview::configure(andruna_webview::Config {
        user_data: data_dir.join(profile),
        // sysd deletes the sign-in's, which stays in one place.
        suffixes: profile == andruna_ipc::host::WEBVIEW_PROFILE,
        parent: current_webview_parent(),
        proxy,
    });
}

/// The directory of the running executable.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn webviews_go_into_the_window_the_app_owns_without_adoption() {
        use andruna_webview::Parent;
        let adopt = || Some(Arc::new(|_: isize| true) as andruna_webview::Adopter);
        // The app's own task window (`window_owner = "app"`): created in it,
        // the adopter (sysd's compositor) is not used.
        assert!(matches!(
            webview_parent(Some(0x5150), adopt()),
            Parent::Window(0x5150)
        ));
        assert!(matches!(
            webview_parent(Some(0x5150), None),
            Parent::Window(0x5150)
        ));
        // sysd's task window: adopted, as before.
        assert!(matches!(webview_parent(None, adopt()), Parent::Adopted(_)));
        // No window: hidden until there is one.
        assert!(matches!(webview_parent(None, None), Parent::Hidden));
    }

    #[test]
    fn parses_a_run() {
        let o = parse(&s(&[
            "--mode",
            "int",
            "-Xmx64m",
            "--classpath",
            r"C:\a\hello.dex;C:\b\lib.jar",
            "Hello",
            "x",
            "--y",
        ]))
        .unwrap();
        assert_eq!(o.mode, Mode::Int);
        assert_eq!(o.art_options, s(&["-Xmx64m"]));
        assert_eq!(
            o.action,
            Action::Run {
                classpath: vec![r"C:\a\hello.dex".into(), r"C:\b\lib.jar".into()],
                class: "Hello".into(),
                args: s(&["x", "--y"]),
            }
        );
    }

    #[test]
    fn rejects_bad_command_lines() {
        assert!(parse(&[]).is_err());
        assert!(parse(&s(&["--mode", "fast", "--compile-boot"])).is_err());
        assert!(parse(&s(&["--classpath", "a.dex"])).is_err());
        assert!(parse(&s(&["--classpath", "a.dex", "-Xint"])).is_err());
        assert!(parse(&s(&["--compile-boot", "extra"])).is_err());
        assert!(parse(&s(&["--compile", ";"])).is_err());
        assert!(parse(&s(&["--bogus"])).is_err());
    }

    #[test]
    fn parses_compile_actions() {
        let o = parse(&s(&["--art-root", "r", "--compile-boot"])).unwrap();
        assert_eq!(o.action, Action::CompileBoot);
        assert_eq!(o.art_root, Some("r".into()));
        let o = parse(&s(&["--compile", "a.dex"])).unwrap();
        assert_eq!(
            o.action,
            Action::Compile {
                classpath: vec!["a.dex".into()],
                class_loader_context: "PCL[]".into(),
            }
        );
        let ctx = "PCL[]{PCL[/system/framework/org.apache.http.legacy.jar]}";
        let o = parse(&s(&["--class-loader-context", ctx, "--compile", "a.apk"])).unwrap();
        assert_eq!(
            o.action,
            Action::Compile {
                classpath: vec!["a.apk".into()],
                class_loader_context: ctx.into(),
            }
        );
    }

    #[test]
    fn adopt_handles_is_an_option_not_a_program_argument() {
        let o = parse(&s(&[
            "--adopt-handles",
            "--framework",
            "--classpath",
            "a.dex",
            "M",
        ]))
        .unwrap();
        assert!(o.adopt_handles && o.framework);
        let o = parse(&s(&["--classpath", "a.dex", "M", "--adopt-handles"])).unwrap();
        assert!(!o.adopt_handles);
        assert!(matches!(o.action, Action::Run { ref args, .. } if args == &["--adopt-handles"]));
    }

    #[test]
    fn parses_exec_and_the_compositor_channel() {
        let o = parse(&s(&[
            "--compositor",
            "1a4:10000:1b0:1b4",
            "--exec",
            r"C:\g\gles_window",
            "-x",
            "--y",
        ]))
        .unwrap();
        assert_eq!(o.compositor.as_deref(), Some("1a4:10000:1b0:1b4"));
        assert_eq!(
            o.action,
            Action::Exec {
                exe: r"C:\g\gles_window".into(),
                args: s(&["-x", "--y"]),
            }
        );
        assert_eq!(
            mounted_entries(&o.action),
            vec![PathBuf::from(r"C:\g\gles_window")]
        );
        assert!(parse(&s(&["--exec"])).is_err());
        assert!(parse(&s(&["--compositor"])).is_err());
        // Bad handles are reported when connecting, not here.
        assert!(connect_compositor("nope").is_err());
    }

    #[test]
    fn exec_runs_the_program_from_cp0_with_the_gles_libraries() {
        let d = std::env::temp_dir().join(format!("andruna-app-exec-{}", std::process::id()));
        std::fs::create_dir_all(d.join("gles")).unwrap();
        std::fs::write(d.join("gles").join("libEGL.so"), b"elf").unwrap();
        std::fs::write(d.join("prog"), b"elf").unwrap();
        // SAFETY: tests of this crate do not read this variable concurrently.
        unsafe { std::env::set_var(GLES_GUEST_VAR, d.join("gles")) };
        let o = parse(&s(&["--exec", d.join("prog").to_str().unwrap(), "a"])).unwrap();
        let l = Layout::new(ArtRoot { dir: d.join("art") }, Some(&d.join("data")));
        let p = plan(&o, &l).unwrap();
        assert_eq!(p.argv, s(&["/data/app/cp0/prog", "a"]));
        assert!(p.search.contains(&d.join("gles")), "{:?}", p.search);
        assert_eq!(gles_guest_dir(None), Some(d.join("gles")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn framework_boot_image_extension_is_compiled_and_used() {
        let d = std::env::temp_dir().join(format!("andruna-app-fwimage-{}", std::process::id()));
        let art = ArtRoot { dir: d.join("art") };
        for f in FRAMEWORK_JARS.iter().chain(["framework-res.apk"].iter()) {
            std::fs::create_dir_all(art.framework()).unwrap();
            std::fs::write(art.framework().join(f), b"x").unwrap();
        }
        std::fs::create_dir_all(art.bin()).unwrap();
        std::fs::write(art.bin().join("andruna_app_process"), b"elf").unwrap();
        std::fs::create_dir_all(art.lib()).unwrap();
        std::fs::write(art.lib().join("libandroid_runtime.so"), b"elf").unwrap();
        let l = Layout::new(art.clone(), Some(&d.join("data")));

        let o = parse(&s(&["--framework", "--compile-boot"])).unwrap();
        assert!(o.framework);
        assert_eq!(o.action, Action::CompileBoot);
        // The extension needs the primary boot image.
        assert!(plan(&o, &l).unwrap_err().contains("needs the boot image"));
        std::fs::create_dir_all(art.boot_image().parent().unwrap()).unwrap();
        std::fs::write(art.boot_image(), b"img").unwrap();
        let p = plan(&o, &l).unwrap();
        assert!(p.exe.ends_with("dex2oat"));
        let has = |x: &str| p.argv.iter().any(|a| a == x);
        assert!(has("--dex-file=/system/framework/framework.jar"));
        // The compiler threads are bounded (ADR 0221).
        assert!(has(&format!("-j{}", dex2oat_threads())));
        assert!((1..=DEX2OAT_MAX_THREADS).contains(&dex2oat_threads()));
        assert!(has("--dex-file=/system/framework/framework-telecom.jar"));
        assert!(has("--boot-image=/apex/com.android.art/javalib/boot.art"));
        assert!(has(&format!("--image=/system/framework/{ISA}/boot.art")));
        assert!(has(&format!(
            "-Xbootclasspath-locations:{}",
            framework_boot_classpath()
        )));
        assert!(!p.argv.iter().any(|a| a.starts_with("--base=")));

        // A run uses the extension once it exists.
        let run = parse(&s(&["--framework", "--classpath", "a.dex", "Main"])).unwrap();
        let image = |p: &Plan| p.argv.iter().find(|a| a.starts_with("-Ximage:")).cloned();
        assert_eq!(
            image(&plan(&run, &l).unwrap()).as_deref(),
            Some("-Ximage:/apex/com.android.art/javalib/boot.art")
        );
        std::fs::create_dir_all(art.framework_boot_image().parent().unwrap()).unwrap();
        std::fs::write(art.framework_boot_image(), b"img").unwrap();
        assert_eq!(FRAMEWORK_BOOT_IMAGE, "/system/framework/boot-framework.art");
        assert_eq!(
            image(&plan(&run, &l).unwrap()).as_deref(),
            Some(format!("-Ximage:{BOOT_IMAGE}:{FRAMEWORK_BOOT_IMAGE}").as_str())
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An app is compiled against the boot class path and boot image it
    /// runs with: ART takes an odex compiled against a prefix of the
    /// runtime's boot class path, and app classes that shadow framework
    /// classes (compatibility stubs R8 keeps) would resolve to the app's
    /// copies in its compiled code and to the framework's at run time.
    #[test]
    fn apps_are_compiled_against_the_boot_class_path_they_run_with() {
        let d = std::env::temp_dir().join(format!("andruna-app-appcompile-{}", std::process::id()));
        let art = ArtRoot { dir: d.join("art") };
        for f in FRAMEWORK_JARS.iter().chain(["framework-res.apk"].iter()) {
            std::fs::create_dir_all(art.framework()).unwrap();
            std::fs::write(art.framework().join(f), b"x").unwrap();
        }
        std::fs::create_dir_all(art.bin()).unwrap();
        std::fs::write(art.bin().join("andruna_app_process"), b"elf").unwrap();
        std::fs::create_dir_all(art.lib()).unwrap();
        std::fs::write(art.lib().join("libandroid_runtime.so"), b"elf").unwrap();
        std::fs::create_dir_all(art.boot_image().parent().unwrap()).unwrap();
        std::fs::write(art.boot_image(), b"img").unwrap();
        let data = d.join("data");
        let apk = data.join("app").join("base.apk");
        std::fs::create_dir_all(apk.parent().unwrap()).unwrap();
        std::fs::write(&apk, b"apk").unwrap();
        let l = Layout::new(art.clone(), Some(&data));
        let apk = apk.display().to_string();
        let arg = |p: &Plan, prefix: &str| {
            p.argv
                .iter()
                .find(|a| a.starts_with(prefix))
                .cloned()
                .unwrap_or_default()
        };

        // With the framework: its jars after ART's, as the app runs.
        let o = parse(&s(&["--framework", "--compile", &apk])).unwrap();
        assert!(o.framework);
        let p = plan(&o, &l).unwrap();
        assert_eq!(
            arg(&p, "-Xbootclasspath:"),
            format!("-Xbootclasspath:{}", framework_boot_classpath())
        );
        assert_eq!(
            arg(&p, "--boot-image="),
            format!("--boot-image={BOOT_IMAGE}")
        );
        // And the framework's boot image extension once it is compiled, as
        // the app's process maps it.
        std::fs::create_dir_all(art.framework_boot_image().parent().unwrap()).unwrap();
        std::fs::write(art.framework_boot_image(), b"img").unwrap();
        let p = plan(&o, &l).unwrap();
        assert_eq!(
            arg(&p, "--boot-image="),
            format!("--boot-image={BOOT_IMAGE}:{FRAMEWORK_BOOT_IMAGE}")
        );

        // Without: ART's jars only, as a plain dex runs.
        let o = parse(&s(&["--compile", &apk])).unwrap();
        assert!(!o.framework);
        let p = plan(&o, &l).unwrap();
        assert_eq!(
            arg(&p, "-Xbootclasspath:"),
            format!("-Xbootclasspath:{}", boot_classpath())
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn boot_classpath_is_the_art_module_jars() {
        assert_eq!(
            boot_classpath(),
            "/apex/com.android.art/javalib/core-oj.jar:\
             /apex/com.android.art/javalib/core-libart.jar:\
             /apex/com.android.art/javalib/core-icu4j.jar:\
             /apex/com.android.art/javalib/bouncycastle.jar:\
             /apex/com.android.art/javalib/conscrypt.jar:\
             /apex/com.android.art/javalib/okhttp.jar"
        );
    }
}
