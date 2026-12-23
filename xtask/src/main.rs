//! Build orchestration for Andruna. Run as `cargo xtask <command>`.

mod angle;
mod aosp;
mod aosp_build;
mod app_scripts;
mod app_sweep;
mod app_views;
mod boot_image_writes;
mod build_cmd;
mod clean_profiles;
mod compat_scan;
mod drive;
mod farm;
mod farm_runs;
mod guest_check;
mod guest_dev;
mod mem_regions;
mod microg;
mod nasm;
mod sign;
mod symbols;
mod toolchain;
mod util;

use std::path::PathBuf;
use std::process::ExitCode;

use util::{Error, Result};

const USAGE: &str = "\
Usage: cargo xtask <command> [options]

Commands:
  fetch-microg [--out <dir>]
        Download microG's release files pinned in microg.json (version,
        file names, sizes, SHA-256; ADR 0178) once into .cache/microg and
        copy them into <dir> (default out/microg), which the installer
        stages as microg. A file whose digest differs is refused.
  fetch-nasm
        Fetch the pinned NASM into .cache (ADR 0257). `build --release`
        does it itself.
  angle-build [--arch x64|arm64] [--debug]
        Build ANGLE (third_party/aosp/external/angle, D3D11 back end only)
        as libEGL.dll and libGLESv2.dll with CMake, Ninja and llvm-mingw
        (aosp/angle) into out/angle/<arch>/build, and copy the DLLs to
        out/angle/<arch>/bin. Needs `fetch --project external/angle
        --project external/zlib`. Uses $CMAKE_BUILD_PARALLEL_LEVEL jobs
        (default 4). Sign the DLLs with `sign <file>...`.
  mem-regions --pid <pid> [--guest-maps <file>] [--out <csv>]
        Where a process's memory goes: every committed region with its
        working set, private, shareable and shared pages (QueryWorkingSetEx),
        mapped file, and, with --guest-maps (lx's /proc/self/maps, written
        by andruna-app with ANDRUNA_MEMORY_MAPS set), the guest mapping and
        a category (boot image, Java heap, .so text, scudo, stacks...).
        Writes <csv> and <csv>.summary.csv (default: prints both).
  boot-image-writes --pid <pid> [--art-root <dir>] [--out <file>] [--pages <csv>]
        Which ART structures a process wrote in the shared boot image view:
        reads every private (copy-on-write) page of the .art images, compares
        it with the file and attributes each changed word to its image
        section and, in the objects and ArtMethods sections, to the object
        field (lock word, class status, static fields, String hash...).
        --art-root defaults to out/guest/x64/art-root; --pages writes one
        line per private page with a hash of its contents, to compare
        processes.
  app-sweep [--app <package>]... [--stage install|start|resume|window|interact]
            [--arch x64|arm64] [--out <dir>] [--cache <dir>] [--runtime <dir>]
            [--bin-dir <dir>] [--art-root <dir>] [--survive <s>] [--timeout <s>]
            [--keep-installed] [--require install|start|resume|window|interact] [--native]
            [--locale <tag>[,<tag>]...|system]
        Fetch the apps of tests/app-sweep/apps.toml (pinned SHA-256, mirrors
        in order; cache default .cache/app-sweep), install each through a
        sysd of its own (instance app-sweep, data root <out>/root), start it
        and record how far it gets: installed, compiled, process started,
        Application.onCreate, onResume, first frame, alive after --survive
        seconds (default 10), missing functions, the first failure
        (symbolized for a native crash). --stage (default start) is the last
        stage attempted. The runtime is staged into <out>/runtime from
        --bin-dir (default target/<triple>/release) and --art-root (default
        out/guest/<arch>/art-root) unless --runtime names an install folder.
        Writes <out>/results.json and results.md (default out/app-sweep).
        --require fails the command when an app misses a step of that stage.
        --locale fixes the apps' locales (sysd's ANDRUNA_TEST_LOCALES);
        `system` follows the PC's languages. Default: en-US for --stage use
        (the scripts read English text, left to right), system otherwise.
        With the framework in the ART root, the system root, the hwui and gles
        outputs are staged too and apps start through the system server;
        onCreate and onResume are read from the app's event log (ADR 0094),
        the first failure from its uncaught exception report.
        --native runs the native section instead (tests/app-sweep/native-apps.toml,
        default out out/app-sweep-native): apps run with
        ANDRUNA_LOG_PRIORITY=I and the report lists, per app, the selected
        ABI and the native libraries its class loader opened or failed to
        open (ADR 0112).
  aosp-build [--arch x64|arm64] [--runtime] [--keep-going] [--target <name>]...
        Configure and build the AOSP modules in aosp/ with CMake and Ninja
        (llvm-mingw) into out/aosp/<arch>, after applying patches/ to the
        fetched projects. Needs `fetch` first. --runtime also compiles
        libart. --target builds only the named Ninja targets.
  build [--arch x64|arm64] [--release]
        Build the Rust workspace for <arch>-pc-windows-gnullvm with llvm-mingw.
        The default arch is the host's.
  drive [--instance <name>] <command> [arguments]
        The background driver (ADR 0164): screenshots of an app's task
        window and input for it while it stays in the background.
        `cargo xtask drive` alone lists the commands.
  farm-key [--stage <name>]... [--arch x64|arm64]... [--commit <rev>] [--material]
        Print the input key of guest farm stages at a commit (default HEAD;
        ADR 0059). --material prints what the key is the hash of.
  farm-plan [--stages a,b|all] [--arches x64,arm64] [--no-reuse] [--github-output]
        CI: the legs of a farm run (the stages asked for and what they are
        built from) and, per leg, an earlier run with the same key to reuse.
  farm-prepare --stage <name>
        CI: keep only the stage's AOSP projects in third_party/aosp, fetch
        and patch them.
  farm-build --stage <name> [--arch x64|arm64]
        CI: build one farm stage from sources.
  farm-pack --stage <name> [--arch x64|arm64] --dir <dir> --marker <dir> [--key <key>]
        CI: copy a stage's outputs and manifest into an artifact directory.
  farm-summary --dir <dir>
        CI: print the manifests in <dir> as a table (and to the step summary).
  fetch-guest [--stage <name>|all]... [--arch x64|arm64] [--run <id> | --branch <name> | --commit <rev>] [--dry-run]
        Download guest stages built by the farm (default: art, with the
        sysroot and java stages it is built from) into out/, where
        aosp/tools/build_guest.py puts them, and verify them against their
        manifests. Default source: a farm run with the same input key as
        HEAD, else as the merge base with origin/main. Needs `gh`.
  guest-check --stage <tests|art|binder|input|hwui|framework> [--arch x64|arm64]
              [--files <file>[,<file>]...]... [--base <rev>] [--target <ninja target>]...
              [--jobs <n>] [--max <n>] [--no-fetch] [--reset-patches]
        Compile only the translation units a change touches in one guest
        stage, configured as the farm configures it (build_guest.py,
        configure-only) in out/guest/<arch>/check, against the farm's
        outputs. Default files: those changed since the merge base with
        origin/main (sources; headers: the sources that include them;
        patches: the files they change; CMake files: the sources of the
        targets they define or configure). Fetches missing farm outputs and
        the stage's AOSP projects first. Fails on compile errors and when
        the build reads a repository file the stage's farm key does not
        list. Run it before triggering the farm.
  guest-dev <framework|hwui|binder|input|art|tests> [--arch x64|arm64] [--jobs <n>]
            [--fetch] [--no-install]
  guest-dev framework-java [--files <file>[,<file>]...] [--fetch]
  guest-dev services
        The local inner loop (ADR 0103). A CMake stage is built in a
        persistent tree shared by all worktrees (out/guest-dev/<arch> of the
        main checkout, or $ANDRUNA_GUEST_DEV_DIR), against the farm outputs
        it is built from and one shared AOSP checkout patched with this
        worktree's patches; only what changed is rebuilt (--jobs, default
        2), and the outputs are installed into out/ as local overrides
        (out/farm/local). framework-java compiles only the changed Java
        sources (default: those the changed patches touch) against the
        farm's classes and replaces their classes in the farm's jars.
        services rebuilds andruna-services.jar when its inputs changed.
        Run the farm before merging.
  stage-dev [--arch x64|arm64] [--no-fetch] [--drop-local] [--no-services] [--boot-ext]
        Bring out/ to a consistent state for the headless, window and
        app-sweep tests: farm outputs (art, boot-image, input, framework,
        hwui, gles), then the guest-dev local overrides on top, then
        andruna-services.jar; a framework boot image extension older than
        the jars is removed (--boot-ext compiles it with andruna-app).
        Prints which parts are local.
  fetch [--project <path>]... [--lock <file>] [--aosp-dir <dir>]
        Shallow-clone the AOSP projects in aosp/aosp.lock at the pinned tag
        into third_party/aosp/<path>, and verify each commit. Projects that
        are already present at the locked commit are skipped.
  libcore-tests [--no-build] [<run.py options>...]
        Build the selected libcore tests (tests/libcore/build.py) and run
        them on ART (tests/libcore/run.py, e.g. --mode int|jit). Needs
        `fetch`, the boot class path and the ART guest build; see
        tests/libcore/README.md.
  patch [--project <path>]... [--reset] [--lock <file>] [--aosp-dir <dir>] [--patches-dir <dir>]
        Apply patches/<path>/*.patch in file-name order with `git apply`.
        Patches already applied (recorded with their SHA-256) are skipped.
        --reset first restores each checkout to the locked commit, which is
        needed after a patch changed or was removed.
  sign [--arch x64|arm64] [--release] [<file>...]
        Sign files with signtool (SHA-256 digest, RFC 3161 timestamp from
        timestamp.digicert.com), selecting the certificate by the thumbprint
        in $ANDRUNA_SIGN_THUMBPRINT. Without files, signs the shipped
        executables of `build` for that arch and profile. signtool is
        $ANDRUNA_SIGNTOOL, else the newest Windows SDK's.
  clean-profiles [--apply] [--root <dir>]... [--recent-minutes <n>] [--list]
        Find the AppContainer profiles that Andruna's tests leaked before the
        profile ledger existed (ADR 0162) and, only with --apply, delete
        them. Protects every profile of a package of a data directory that
        exists (the installed one, --root, running processes' --root, data
        directories in the repository, its worktrees and %TEMP%, those the
        profile ledger names) and profiles written within --recent-minutes
        (default 30) or in use; never touches a profile not named
        Andruna.<32 hex digits> (or the spike profile andruna.s7.test).
        Dry run by default: prints the counts per class.
  compat-scan [--sweep [--fetch]] [--arch x64|arm64] [--out <dir>] [--sdk-jar <android.jar>]
              [--baseline [<file>]] [--write-baseline [<file>]] [<apk or dir>]...
        Scan APKs statically before they run (crates/andruna-compat): the
        framework types, methods and fields their dex code references,
        resolved against the staged boot class path and judged against the
        SDK's public API (platforms/android-36/android.jar, pinned); their
        native libraries (x86_64, else arm64-v8a) against the guest's
        libraries; manifest features and libraries; system services asked
        for by name. --sweep scans the pinned sweep apps (apps.toml,
        native-apps.toml) from the app-sweep cache. Writes
        <out>/compat-scan.md and .json (default out/compat-scan): the gaps
        ranked by how many apps hit them, then each app. --baseline (default
        tests/app-sweep/compat-baseline.json) fails when an app gained a
        gap; --write-baseline records the current gaps.
  symbolize <report> [--symbols <zip-or-dir>]...
        Print function, file and line for every frame of the andruna-linker
        crash reports in <report> (standard error, sysd.log, or a problem
        report .zip), with llvm-symbolizer and the symbol archives of the
        build (default: every out/symbols/*.zip). Frames it cannot resolve
        say why.
  symbols add --dir <dir> --root <dir> [--strip] <file>...
        Split the DWARF of guest ELF files (llvm-objcopy --only-keep-debug,
        stored by GNU build id), keep PE images that carry DWARF by
        CodeView id and .NET PDBs, and list every file in
        <dir>/manifest.tsv (paths relative to --root, the staged install
        folder). --strip then strips the files' debug sections
        (llvm-strip --strip-debug; .symtab stays).
  symbols pack --dir <dir> --out <zip>
        Write a symbol directory as a zip archive.
  toolchain [--dir <dir>] [--force]
        Download and install the pinned llvm-mingw release, verified by
        SHA-256, into <dir> (default: $ANDRUNA_LLVM_MINGW, else
        C:\\tools\\llvm-mingw). Skipped when the same release is installed.
  help  Show this text.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<()> {
    let Some((command, rest)) = args.split_first() else {
        print!("{USAGE}");
        return Ok(());
    };
    if command == "drive" {
        return drive::command(rest);
    }
    if command == "compat-scan" {
        return compat_scan::command(rest);
    }
    if command == "sign" {
        // `sign` takes file names, which the option parser does not.
        let (mut flags, mut files) = (Vec::new(), Vec::new());
        let mut it = rest.iter();
        while let Some(a) = it.next() {
            if a == "--arch" {
                flags.push(a.clone());
                flags.extend(it.next().cloned());
            } else if a.starts_with("--") {
                flags.push(a.clone());
            } else {
                files.push(a.clone());
            }
        }
        let mut opts = Options::parse(&flags)?;
        let arch = match opts.value("--arch")? {
            Some(a) => build_cmd::Arch::parse(&a)?,
            None => build_cmd::Arch::host(),
        };
        let release = opts.flag("--release");
        opts.finish()?;
        let files: Vec<PathBuf> = if files.is_empty() {
            sign::default_files(arch, release)
        } else {
            files.into_iter().map(PathBuf::from).collect()
        };
        return sign::sign(&files);
    }
    if command == "guest-dev" {
        // `guest-dev <stage> [options]`.
        let (stage, rest) = match rest.split_first() {
            Some((s, r)) if !s.starts_with("--") => (s.clone(), r),
            _ => {
                return Err(Error::msg(
                    "`guest-dev` needs a stage: framework, hwui, binder, input, art, tests,                      framework-java or services",
                ));
            }
        };
        let mut opts = Options::parse(rest)?;
        let o = guest_dev::Options {
            stage,
            arch: match opts.value("--arch")? {
                Some(a) => build_cmd::Arch::parse(&a)?.name().to_string(),
                None => build_cmd::Arch::host().name().to_string(),
            },
            jobs: match opts.value("--jobs")? {
                Some(j) => j
                    .parse()
                    .map_err(|_| Error::msg(format!("--jobs `{j}` is not a number")))?,
                None => 2,
            },
            files: opts
                .values("--files")?
                .iter()
                .flat_map(|v| v.split(','))
                .filter(|f| !f.is_empty())
                .map(String::from)
                .collect(),
            fetch: opts.flag("--fetch"),
            no_install: opts.flag("--no-install"),
        };
        opts.finish()?;
        return guest_dev::run(&o);
    }
    if command == "symbols" || command == "symbolize" {
        return symbols_command(command, rest);
    }
    if command == "libcore-tests" {
        // The options belong to tests/libcore/run.py.
        let root = util::repo_root();
        let (build, run_args) = match rest.split_first() {
            Some((first, tail)) if first == "--no-build" => (false, tail),
            _ => (true, rest),
        };
        let python = std::env::var("PYTHON").unwrap_or_else(|_| "python".into());
        if build {
            util::run(
                std::process::Command::new(&python)
                    .arg(root.join("tests/libcore/build.py"))
                    .current_dir(&root),
            )?;
        }
        return util::run(
            std::process::Command::new(&python)
                .arg(root.join("tests/libcore/run.py"))
                .args(run_args)
                .current_dir(&root),
        );
    }
    let mut opts = Options::parse(rest)?;
    match command.as_str() {
        "build" => {
            let arch = match opts.value("--arch")? {
                Some(a) => build_cmd::Arch::parse(&a)?,
                None => build_cmd::Arch::host(),
            };
            let release = opts.flag("--release");
            opts.finish()?;
            build_cmd::build(arch, release)
        }
        "aosp-build" => {
            let arch = match opts.value("--arch")? {
                Some(a) => build_cmd::Arch::parse(&a)?,
                None => build_cmd::Arch::host(),
            };
            let o = aosp_build::Options {
                arch,
                runtime: opts.flag("--runtime"),
                keep_going: opts.flag("--keep-going"),
                targets: opts.values("--target")?,
            };
            opts.finish()?;
            aosp_build::build(&o)
        }
        "angle-build" => {
            let arch = match opts.value("--arch")? {
                Some(a) => build_cmd::Arch::parse(&a)?,
                None => build_cmd::Arch::host(),
            };
            let o = angle::Options {
                arch,
                debug: opts.flag("--debug"),
            };
            opts.finish()?;
            angle::build(&o)
        }
        "fetch" => {
            let sel = aosp::Selection::from_options(&mut opts)?;
            opts.finish()?;
            aosp::fetch(&sel)
        }
        "patch" => {
            let sel = aosp::Selection::from_options(&mut opts)?;
            let patches_dir = opts
                .value("--patches-dir")?
                .map(PathBuf::from)
                .unwrap_or_else(|| util::repo_root().join("patches"));
            let reset = opts.flag("--reset");
            opts.finish()?;
            aosp::patch(&sel, &patches_dir, reset, false)
        }
        "farm-key" => {
            let stages = opts.values("--stage")?;
            let mut arches = opts.values("--arch")?;
            let commit = opts.value("--commit")?.unwrap_or_else(|| "HEAD".into());
            let material = opts.flag("--material");
            opts.finish()?;
            if arches.is_empty() {
                arches = vec!["x64".into(), "arm64".into()];
            }
            let tree = farm::Tree::at(&commit)?;
            let mut memo = std::collections::BTreeMap::new();
            for (s, a) in farm_runs::closure(&stages, &arches)? {
                if material {
                    print!("{}", farm::key_material(&tree, s, a, &mut memo)?);
                } else {
                    println!(
                        "{:<14} {:<6} {}",
                        s.name,
                        a,
                        farm::key(&tree, s, a, &mut memo)?
                    );
                }
            }
            Ok(())
        }
        "farm-plan" => {
            let list = |v: Option<String>, d: &str| -> Vec<String> {
                v.unwrap_or_else(|| d.into())
                    .split([',', ' '])
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            };
            let o = farm_runs::PlanOptions {
                stages: list(opts.value("--stages")?, "all"),
                arches: list(opts.value("--arches")?, "x64,arm64"),
                reuse: !opts.flag("--no-reuse"),
                github_output: opts.flag("--github-output"),
            };
            opts.finish()?;
            farm_runs::plan(&o)
        }
        "farm-prepare" => {
            let s = farm::stage(&required(opts.value("--stage")?, "--stage")?)?;
            opts.finish()?;
            farm::prepare(s)
        }
        "farm-build" => {
            let s = farm::stage(&required(opts.value("--stage")?, "--stage")?)?;
            let arch = opts.value("--arch")?.unwrap_or_else(|| "x64".into());
            opts.finish()?;
            farm::build(s, &arch)?;
            farm::check_reads(s, &arch)
        }
        "guest-check" => {
            let o = guest_check::Options {
                stage: required(opts.value("--stage")?, "--stage")?,
                arch: match opts.value("--arch")? {
                    Some(a) => build_cmd::Arch::parse(&a)?.name().to_string(),
                    None => build_cmd::Arch::host().name().to_string(),
                },
                files: opts
                    .values("--files")?
                    .iter()
                    .flat_map(|v| v.split(','))
                    .filter(|f| !f.is_empty())
                    .map(String::from)
                    .collect(),
                base: opts.value("--base")?,
                targets: opts.values("--target")?,
                jobs: match opts.value("--jobs")? {
                    Some(j) => j
                        .parse()
                        .map_err(|_| Error::msg(format!("--jobs `{j}` is not a number")))?,
                    None => 4,
                },
                max: match opts.value("--max")? {
                    Some(m) => m
                        .parse()
                        .map_err(|_| Error::msg(format!("--max `{m}` is not a number")))?,
                    None => 200,
                },
                no_fetch: opts.flag("--no-fetch"),
                reset_patches: opts.flag("--reset-patches"),
            };
            opts.finish()?;
            guest_check::run(&o)
        }
        "stage-dev" => {
            let o = guest_dev::StageOptions {
                arch: match opts.value("--arch")? {
                    Some(a) => build_cmd::Arch::parse(&a)?.name().to_string(),
                    None => build_cmd::Arch::host().name().to_string(),
                },
                no_fetch: opts.flag("--no-fetch"),
                drop_local: opts.flag("--drop-local"),
                services: !opts.flag("--no-services"),
                boot_ext: opts.flag("--boot-ext"),
            };
            opts.finish()?;
            guest_dev::stage_dev(&o)
        }
        "farm-pack" => {
            let s = farm::stage(&required(opts.value("--stage")?, "--stage")?)?;
            let arch = opts.value("--arch")?.unwrap_or_else(|| "x64".into());
            let dir = PathBuf::from(required(opts.value("--dir")?, "--dir")?);
            let marker = PathBuf::from(required(opts.value("--marker")?, "--marker")?);
            let want = opts.value("--key")?;
            opts.finish()?;
            let tree = farm::Tree::at("HEAD")?;
            let key = farm::key(&tree, s, &arch, &mut Default::default())?;
            if let Some(w) = want
                && w != key
            {
                return Err(Error::msg(format!(
                    "the key of {} is {key} here, but the plan computed {w}",
                    s.name
                )));
            }
            farm::pack(s, &arch, &key, &dir, &marker).map(|_| ())
        }
        "farm-summary" => {
            let dir = PathBuf::from(required(opts.value("--dir")?, "--dir")?);
            opts.finish()?;
            farm_runs::summary(&dir)
        }
        "fetch-guest" => {
            let stages = opts.values("--stage")?;
            let arch = match opts.value("--arch")? {
                Some(a) => build_cmd::Arch::parse(&a)?,
                None => build_cmd::Arch::host(),
            };
            let run = opts.value("--run")?;
            let branch = opts.value("--branch")?;
            let commit = opts.value("--commit")?;
            let dry_run = opts.flag("--dry-run");
            opts.finish()?;
            let source = match (run, branch, commit) {
                (None, None, None) => farm_runs::Source::Default,
                (Some(r), None, None) => farm_runs::Source::Run(
                    r.parse()
                        .map_err(|_| Error::msg(format!("--run `{r}` is not a run id")))?,
                ),
                (None, Some(b), None) => farm_runs::Source::Branch(b),
                (None, None, Some(c)) => farm_runs::Source::Commit(c),
                _ => {
                    return Err(Error::msg(
                        "give at most one of --run, --branch and --commit",
                    ));
                }
            };
            farm_runs::fetch(&farm_runs::FetchOptions {
                stages,
                arch: arch.name().into(),
                source,
                dry_run,
            })
        }
        "mem-regions" => {
            let pid = required(opts.value("--pid")?, "--pid")?;
            let o = mem_regions::Options {
                pid: pid
                    .parse()
                    .map_err(|_| Error::msg(format!("`--pid` `{pid}` is not a process id")))?,
                guest_maps: opts.value("--guest-maps")?.map(PathBuf::from),
                out: opts.value("--out")?.map(PathBuf::from),
            };
            opts.finish()?;
            mem_regions::run(&o)
        }
        "boot-image-writes" => {
            let pid = required(opts.value("--pid")?, "--pid")?;
            let o = boot_image_writes::Options {
                pid: pid
                    .parse()
                    .map_err(|_| Error::msg(format!("`--pid` `{pid}` is not a process id")))?,
                art_root: opts
                    .value("--art-root")?
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        util::repo_root()
                            .join("out")
                            .join("guest")
                            .join("x64")
                            .join("art-root")
                    }),
                out: opts.value("--out")?.map(PathBuf::from),
                pages: opts.value("--pages")?.map(PathBuf::from),
            };
            opts.finish()?;
            boot_image_writes::run(&o)
        }
        "app-sweep" => {
            let arch = match opts.value("--arch")? {
                Some(a) => build_cmd::Arch::parse(&a)?,
                None => build_cmd::Arch::host(),
            };
            let root = util::repo_root();
            let native = opts.flag("--native");
            let secs = |v: Option<String>, name: &str, d: u64| -> Result<std::time::Duration> {
                match v {
                    None => Ok(std::time::Duration::from_secs(d)),
                    Some(v) => v.parse().map(std::time::Duration::from_secs).map_err(|_| {
                        Error::msg(format!("`{name}` `{v}` is not a number of seconds"))
                    }),
                }
            };
            let stage = match opts.value("--stage")? {
                Some(s) => app_sweep::Stage::parse(&s)?,
                None => app_sweep::Stage::Start,
            };
            let o = app_sweep::Options {
                apps: opts.values("--app")?,
                stage,
                arch,
                out: opts.value("--out")?.map(PathBuf::from).unwrap_or_else(|| {
                    root.join("out").join(if native {
                        "app-sweep-native"
                    } else {
                        "app-sweep"
                    })
                }),
                cache: opts
                    .value("--cache")?
                    .map(PathBuf::from)
                    .unwrap_or_else(|| root.join(".cache").join("app-sweep")),
                runtime: opts.value("--runtime")?.map(PathBuf::from),
                bin_dir: opts.value("--bin-dir")?.map(PathBuf::from),
                art_root: opts.value("--art-root")?.map(PathBuf::from),
                survive: secs(opts.value("--survive")?, "--survive", 10)?,
                timeout: secs(opts.value("--timeout")?, "--timeout", 60)?,
                keep_installed: opts.flag("--keep-installed"),
                locales: match opts.value("--locale")? {
                    Some(v) => app_sweep::parse_locales(&v)?,
                    None => app_sweep::default_locales(stage),
                },
                require: match opts.value("--require")? {
                    Some(s) => Some(app_sweep::Stage::parse(&s)?),
                    None => None,
                },
                native,
            };
            opts.finish()?;
            app_sweep::run(&o)
        }
        "clean-profiles" => {
            let o = clean_profiles::Options {
                apply: opts.flag("--apply"),
                list: opts.flag("--list"),
                roots: opts
                    .values("--root")?
                    .into_iter()
                    .map(PathBuf::from)
                    .collect(),
                recent_minutes: match opts.value("--recent-minutes")? {
                    Some(v) => v.parse().map_err(|_| {
                        Error::msg(format!("`--recent-minutes` `{v}` is not a number"))
                    })?,
                    None => 30,
                },
            };
            opts.finish()?;
            clean_profiles::run(&o)
        }
        "toolchain" => {
            let dir = opts.value("--dir")?.map(PathBuf::from);
            let force = opts.flag("--force");
            opts.finish()?;
            toolchain::install(dir, force)
        }
        "fetch-microg" => {
            let out = opts.value("--out")?.map(PathBuf::from);
            opts.finish()?;
            microg::fetch(out)
        }
        "fetch-nasm" => {
            opts.finish()?;
            nasm::fetch()
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(Error::msg(format!(
            "unknown command `{other}`; run `cargo xtask help`"
        ))),
    }
}

/// `symbols add|pack` and `symbolize`, which take file names as well as
/// options.
fn symbols_command(command: &str, rest: &[String]) -> Result<()> {
    let (sub, rest) = if command == "symbols" {
        match rest.split_first() {
            Some((s, r)) => (s.as_str(), r),
            None => return Err(Error::msg("`symbols` needs `add` or `pack`")),
        }
    } else {
        ("symbolize", rest)
    };
    let (mut flags, mut files) = (Vec::new(), Vec::new());
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        if a == "--strip" {
            flags.push(a.clone());
        } else if a.starts_with("--") {
            flags.push(a.clone());
            if !a.contains('=') {
                flags.extend(it.next().cloned());
            }
        } else {
            files.push(PathBuf::from(a));
        }
    }
    let mut opts = Options::parse(&flags)?;
    let need = |v: Option<String>, name: &str| {
        v.map(PathBuf::from)
            .ok_or_else(|| Error::msg(format!("`{name}` is required")))
    };
    match sub {
        "add" => {
            let dir = need(opts.value("--dir")?, "--dir")?;
            let root = need(opts.value("--root")?, "--root")?;
            let strip = opts.flag("--strip");
            opts.finish()?;
            let added = symbols::add(&dir, &root, strip, &files)?;
            for e in added {
                println!("  {} {} {} -> {}", e.kind, e.id, e.installed, e.archived);
            }
            Ok(())
        }
        "pack" => {
            let dir = need(opts.value("--dir")?, "--dir")?;
            let out = need(opts.value("--out")?, "--out")?;
            opts.finish()?;
            if !files.is_empty() {
                return Err(Error::msg("`symbols pack` takes no file names"));
            }
            symbols::pack(&dir, &out).map(|_| ())
        }
        "symbolize" => {
            let mut sources: Vec<PathBuf> = opts
                .values("--symbols")?
                .into_iter()
                .map(PathBuf::from)
                .collect();
            opts.finish()?;
            let [report] = files.as_slice() else {
                return Err(Error::msg("`symbolize` takes one report file"));
            };
            if sources.is_empty() {
                sources = symbols::default_archives();
            }
            print!("{}", symbols::symbolize(report, &sources)?);
            Ok(())
        }
        other => Err(Error::msg(format!(
            "unknown command `symbols {other}`; run `cargo xtask help`"
        ))),
    }
}

fn required(v: Option<String>, name: &str) -> Result<String> {
    v.ok_or_else(|| Error::msg(format!("`{name}` is required")))
}

/// A minimal option parser: `--name value`, `--name=value` and `--flag`.
pub struct Options {
    items: Vec<(String, Option<String>)>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self> {
        let mut items = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if !a.starts_with("--") {
                return Err(Error::msg(format!("unexpected argument `{a}`")));
            }
            if let Some((k, v)) = a.split_once('=') {
                items.push((k.to_string(), Some(v.to_string())));
            } else if args.get(i + 1).is_some_and(|n| !n.starts_with("--")) {
                items.push((a.clone(), Some(args[i + 1].clone())));
                i += 1;
            } else {
                items.push((a.clone(), None));
            }
            i += 1;
        }
        Ok(Self { items })
    }

    /// Removes and returns every value given for `name`.
    pub fn values(&mut self, name: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let mut err = None;
        self.items.retain(|(k, v)| {
            if k != name {
                return true;
            }
            match v {
                Some(v) => out.push(v.clone()),
                None => err = Some(Error::msg(format!("`{name}` needs a value"))),
            }
            false
        });
        match err {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// Removes and returns the single value given for `name`, if any.
    pub fn value(&mut self, name: &str) -> Result<Option<String>> {
        let mut v = self.values(name)?;
        if v.len() > 1 {
            return Err(Error::msg(format!("`{name}` given more than once")));
        }
        Ok(v.pop())
    }

    /// Removes a flag without a value; true when it was present.
    ///
    /// A flag directly followed by a non-option word would have been parsed
    /// as `--flag value`; that word is reported as unexpected by `finish`.
    pub fn flag(&mut self, name: &str) -> bool {
        let mut found = false;
        let mut stray = Vec::new();
        self.items.retain(|(k, v)| {
            if k != name {
                return true;
            }
            found = true;
            if let Some(v) = v {
                stray.push(v.clone());
            }
            false
        });
        for s in stray {
            self.items.push((s, None));
        }
        found
    }

    /// Fails if any option was not consumed.
    fn finish(self) -> Result<()> {
        match self.items.first() {
            None => Ok(()),
            Some((k, _)) => Err(Error::msg(format!("unexpected argument `{k}`"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(a: &[&str]) -> Options {
        Options::parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn parses_values_and_flags() {
        let mut o = opts(&["--arch", "arm64", "--release", "--project=art"]);
        assert_eq!(o.value("--arch").unwrap().as_deref(), Some("arm64"));
        assert!(o.flag("--release"));
        assert_eq!(o.values("--project").unwrap(), vec!["art"]);
        o.finish().unwrap();
    }

    #[test]
    fn repeated_values() {
        let mut o = opts(&["--project", "art", "--project", "bionic"]);
        assert_eq!(o.values("--project").unwrap(), vec!["art", "bionic"]);
    }

    #[test]
    fn rejects_unknown_and_positional() {
        assert!(Options::parse(&["art".to_string()]).is_err());
        let o = opts(&["--bogus"]);
        assert!(o.finish().is_err());
        let mut o = opts(&["--release", "stray"]);
        assert!(o.flag("--release"));
        assert!(o.finish().is_err());
    }

    #[test]
    fn value_needs_argument() {
        let mut o = opts(&["--arch"]);
        assert!(o.value("--arch").is_err());
    }
}
