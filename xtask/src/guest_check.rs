//! `cargo xtask guest-check`: compiles the translation units a change
//! touches in one guest stage, locally, against the farm's outputs, before
//! the change goes to the farm (ADR 0059).
//!
//! The stage is configured with `aosp/tools/build_guest.py` in configure-only
//! mode (ANDRUNA_GUEST_CHECK_DIR) into `out/guest/<arch>/check/<step>`,
//! exactly as the farm configures it, against the sysroot, libc++, ART root
//! and host tools fetched with `fetch-guest` and the stage's AOSP projects
//! in third_party/aosp. Then only the objects of the changed translation
//! units are built with Ninja (with the generated headers they wait for),
//! not the stage's libraries. The check directory is kept, so a later run
//! recompiles only what changed since, and `--target` can link a library
//! once its objects exist.
//!
//! Which translation units a change touches:
//! - a C, C++ or assembly source: itself;
//! - a header: the sources in its directory and those that include a file
//!   of that name;
//! - a patch in `patches/<project>/`: every file the patch changes, as above;
//! - a CMake file: every source of the targets it defines or whose sources,
//!   include directories, definitions or flags it sets (CMake file API).

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use serde_json::Value;

use crate::aosp;
use crate::farm::{self, Stage};
use crate::farm_runs;
use crate::util::{self, Context, Error, Result};

pub struct Options {
    pub stage: String,
    pub arch: String,
    /// Files to check (repository-relative or absolute); empty: the files
    /// changed since `base`.
    pub files: Vec<String>,
    /// Revision to diff against (default: the merge base with origin/main).
    pub base: Option<String>,
    /// Ninja targets to build as well (for example a library, to link it).
    pub targets: Vec<String>,
    pub jobs: u32,
    /// Most translation units compiled without `--files` or a higher `--max`.
    pub max: usize,
    pub no_fetch: bool,
    pub reset_patches: bool,
}

const SOURCE_EXT: &[&str] = &["c", "cc", "cpp", "cxx", "c++", "s", "S"];
const HEADER_EXT: &[&str] = &["h", "hh", "hpp", "hxx", "inc", "def", "ipp", "inl"];

/// The build_guest.py steps that configure a stage, in order; the last one
/// is the stage itself, earlier ones provide generated headers.
fn steps(s: &Stage) -> Result<&'static [&'static str]> {
    Ok(match s.name {
        "tests" => &["aosp", "tests"],
        "art" => &["art"],
        "binder" => &["binder"],
        "input" => &["input"],
        "hwui" => &["hwui"],
        // As the farm (farm::build): the input step (stage binder with
        // libinput) for libbinder's and libinput's generated headers, which
        // the input natives, libandroid and RenderScript need.
        "framework" => &["input", "framework"],
        other => {
            return Err(Error::msg(format!(
                "guest-check covers the CMake guest stages (tests, art, binder, input, hwui, \
                 framework), not `{other}`"
            )));
        }
    })
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").to_ascii_lowercase()
}

fn ext(p: &str) -> &str {
    let name = p.rsplit('/').next().unwrap_or(p);
    name.rsplit_once('.').map_or("", |(_, e)| e)
}

fn host_arch() -> &'static str {
    if util::host_is_arm64() {
        "arm64"
    } else {
        "x64"
    }
}

/// Files the configure step needs from earlier stages (repository-relative).
fn prerequisites(s: &Stage, arch: &str) -> Vec<String> {
    let g = format!("out/guest/{arch}");
    let mut need = vec![
        format!("{g}/sysroot/usr/lib/crtbegin_so.o"),
        format!("{g}/libcxx-install/include/c++/v1/__config_site"),
    ];
    if arch == "arm64" {
        need.push(format!("{g}/builtins/libclang_rt.builtins.a"));
    }
    if matches!(s.name, "binder" | "input" | "hwui" | "framework") {
        need.push(format!("out/host/{}/bin/aidl.exe", host_arch()));
    }
    if s.name == "framework" {
        // RenderScript's API sources (aosp/guest/renderscript.cmake).
        need.push(format!("out/host/{}/bin/rsg-generator.exe", host_arch()));
        need.push(format!("{g}/art-root/lib64/libnativehelper.so"));
        need.push(format!("{g}/art-root/lib64/libbinder.so"));
        need.push(
            "out/framework/deps/packages/modules/Connectivity/framework-t/jni/android_net_TrafficStats.cpp"
                .into(),
        );
    }
    need
}

fn git(args: &[&str]) -> Result<String> {
    util::output_raw(
        Command::new("git")
            .arg("-C")
            .arg(util::repo_root())
            .args(args),
    )
}

/// Repository-relative files changed since `base` (committed or not) and
/// untracked files.
fn changed_files(base: Option<&str>) -> Result<(String, Vec<String>)> {
    let base = match base {
        Some(b) => b.to_string(),
        None => git(&["merge-base", "HEAD", "origin/main"])?
            .trim()
            .to_string(),
    };
    let mut files: BTreeSet<String> = git(&["diff", "--name-only", "--diff-filter=d", &base])?
        .lines()
        .map(str::to_string)
        .collect();
    files.extend(
        git(&["ls-files", "--others", "--exclude-standard"])?
            .lines()
            .map(str::to_string),
    );
    Ok((base, files.into_iter().collect()))
}

/// The files a patch changes, as repository-relative paths below
/// third_party/aosp/<project>.
fn patch_targets(root: &Path, patch: &str) -> Result<Vec<String>> {
    let project = patch
        .strip_prefix("patches/")
        .and_then(|p| p.rsplit_once('/'))
        .map(|(proj, _)| proj)
        .ok_or_else(|| Error::msg(format!("{patch} is not below patches/<project>/")))?;
    let text = fs::read_to_string(root.join(patch)).context(|| format!("reading {patch}"))?;
    Ok(text
        .lines()
        .filter_map(|l| l.strip_prefix("+++ b/"))
        .map(|f| format!("third_party/aosp/{project}/{}", f.trim()))
        .collect())
}

/// One entry of compile_commands.json.
struct Unit {
    /// Normalized absolute source path.
    file: String,
    /// The source path as written.
    source: String,
    /// The object, relative to the build directory.
    output: String,
}

fn compile_db(dir: &Path) -> Result<Vec<Unit>> {
    let path = dir.join("compile_commands.json");
    let text = fs::read_to_string(&path).context(|| format!("reading {}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| Error::msg(e.to_string()))?;
    let mut units = Vec::new();
    for e in v.as_array().into_iter().flatten() {
        let (Some(file), Some(output)) = (e["file"].as_str(), e["output"].as_str()) else {
            continue;
        };
        units.push(Unit {
            file: norm(file),
            source: file.to_string(),
            output: ninja_output(e["directory"].as_str().unwrap_or(""), output),
        });
    }
    Ok(units)
}

/// The object as Ninja names it: relative to the build directory. Newer
/// CMake writes `output` as an absolute path, which Ninja does not know as
/// a target.
fn ninja_output(directory: &str, output: &str) -> String {
    let dir = directory.replace('\\', "/");
    let out = output.replace('\\', "/");
    let prefix = format!("{}/", dir.trim_end_matches('/'));
    if !dir.is_empty()
        && out.len() > prefix.len()
        && out[..prefix.len()].eq_ignore_ascii_case(&prefix)
    {
        out[prefix.len()..].to_string()
    } else {
        output.to_string()
    }
}

/// Per target of a configured build directory (CMake file API, codemodel
/// v2): the CMake files that define it or set its sources, include
/// directories, definitions or flags, and its compiled sources (normalized
/// absolute paths). Also returns the utility targets.
struct Codemodel {
    targets: Vec<(String, BTreeSet<String>, Vec<String>)>,
    utilities: Vec<String>,
}

fn codemodel(dir: &Path) -> Result<Codemodel> {
    let reply = dir.join(".cmake/api/v1/reply");
    let index = fs::read_dir(&reply)
        .context(|| format!("reading {}", reply.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("index-"))
        })
        .max()
        .ok_or_else(|| Error::msg(format!("no CMake file API reply in {}", reply.display())))?;
    let read = |p: &Path| -> Result<Value> {
        let t = fs::read_to_string(p).context(|| format!("reading {}", p.display()))?;
        serde_json::from_str(&t).map_err(|e| Error::msg(format!("{}: {e}", p.display())))
    };
    let index = read(&index)?;
    let cm_file = index["reply"]["codemodel-v2"]["jsonFile"]
        .as_str()
        .ok_or_else(|| Error::msg("the CMake file API reply has no codemodel"))?;
    let cm = read(&reply.join(cm_file))?;
    let source_dir = cm["paths"]["source"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let mut out = Codemodel {
        targets: Vec::new(),
        utilities: Vec::new(),
    };
    for t in cm["configurations"][0]["targets"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(jf) = t["jsonFile"].as_str() else {
            continue;
        };
        let tv = read(&reply.join(jf))?;
        let name = tv["name"].as_str().unwrap_or_default().to_string();
        if tv["type"].as_str() == Some("UTILITY") {
            out.utilities.push(name);
            continue;
        }
        let graph = &tv["backtraceGraph"];
        let files: Vec<&str> = graph["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let leaf = |bt: &Value| -> Option<String> {
            let node = &graph["nodes"][bt.as_u64()? as usize];
            let f = files.get(node["file"].as_u64()? as usize)?;
            let abs = if Path::new(f).is_absolute() {
                f.to_string()
            } else {
                format!("{source_dir}/{f}")
            };
            Some(norm(&abs))
        };
        let mut defining = BTreeSet::new();
        defining.extend(leaf(&tv["backtrace"]));
        let mut sources = Vec::new();
        for src in tv["sources"].as_array().into_iter().flatten() {
            defining.extend(leaf(&src["backtrace"]));
            if src.get("compileGroupIndex").is_some()
                && let Some(p) = src["path"].as_str()
            {
                let abs = if Path::new(p).is_absolute() {
                    p.to_string()
                } else {
                    format!("{source_dir}/{p}")
                };
                sources.push(norm(&abs));
            }
        }
        for g in tv["compileGroups"].as_array().into_iter().flatten() {
            for key in [
                "includes",
                "defines",
                "compileCommandFragments",
                "precompileHeaders",
            ] {
                for item in g[key].as_array().into_iter().flatten() {
                    defining.extend(leaf(&item["backtrace"]));
                }
            }
        }
        out.targets.push((name, defining, sources));
    }
    Ok(out)
}

/// Whether a source file mentions `name` in an `#include` line.
fn includes_name(source: &str, name: &str) -> bool {
    let Ok(bytes) = fs::read(source) else {
        return false;
    };
    // `name` is lower case (normalized paths); so is the line compared.
    String::from_utf8_lossy(&bytes).lines().any(|l| {
        let l = l.trim_start().to_ascii_lowercase();
        (l.starts_with("#include") || l.starts_with("# include") || l.starts_with("#import"))
            && (l.contains(&format!("/{name}"))
                || l.contains(&format!("\"{name}\""))
                || l.contains(&format!("<{name}>")))
    })
}

/// The outputs under gen/ of the custom commands of the build in `dir`
/// (`ninja -t targets all`), relative to it.
fn generated_outputs(dir: &Path) -> Result<Vec<String>> {
    let ninja = std::env::var("ANDRUNA_NINJA").unwrap_or_else(|_| "ninja".into());
    let out = util::output(
        Command::new(&ninja)
            .arg("-C")
            .arg(dir)
            .args(["-t", "targets", "all"]),
    )?;
    Ok(parse_generated_outputs(&out))
}

fn parse_generated_outputs(targets: &str) -> Vec<String> {
    targets
        .lines()
        .filter_map(|l| l.rsplit_once(": "))
        .filter(|(path, rule)| rule.trim() == "CUSTOM_COMMAND" && path.starts_with("gen/"))
        .map(|(path, _)| path.to_string())
        .collect()
}

/// Runs Ninja over `targets` in chunks (the command line has a limit),
/// echoing its output; returns the failed edges (`FAILED:` lines).
fn ninja_build(dir: &Path, targets: &[String], jobs: u32) -> Result<Vec<String>> {
    let ninja = std::env::var("ANDRUNA_NINJA").unwrap_or_else(|_| "ninja".into());
    let mut failed = Vec::new();
    for chunk in targets.chunks(60) {
        let mut child = Command::new(&ninja)
            .arg("-C")
            .arg(dir)
            .args(["-k", "0", "-j", &jobs.to_string()])
            .args(chunk)
            .stdout(Stdio::piped())
            .spawn()
            .context(|| format!("starting {ninja}"))?;
        let stdout = child.stdout.take().expect("stdout is piped");
        for line in BufReader::new(stdout).lines() {
            let line = line?;
            println!("{line}");
            if let Some(f) = line.strip_prefix("FAILED: ") {
                failed.push(f.trim().to_string());
            }
        }
        let status = child.wait()?;
        if !status.success() && failed.is_empty() {
            failed.push(format!("ninja exited with {status} in {}", dir.display()));
        }
    }
    Ok(failed)
}

pub fn run(o: &Options) -> Result<()> {
    let started = Instant::now();
    let s = farm::stage(&o.stage)?;
    let steps = steps(s)?;
    let arch = farm::stage_arch(s, &o.arch);
    let root = util::repo_root();

    // 1. Outputs of the stages this one is configured against.
    let missing = |s: &Stage| -> Vec<String> {
        prerequisites(s, arch)
            .into_iter()
            .filter(|p| !root.join(p).exists())
            .collect()
    };
    let mut need = missing(s);
    if !need.is_empty() && !o.no_fetch {
        println!(
            "guest-check: fetching the farm outputs the {} stage is configured against",
            s.name
        );
        farm_runs::fetch(&farm_runs::FetchOptions {
            stages: vec![s.name.to_string()],
            arch: arch.to_string(),
            source: farm_runs::Source::Default,
            dry_run: false,
        })?;
        need = missing(s);
    }
    if !need.is_empty() {
        return Err(Error::msg(format!(
            "missing farm outputs: {}; run `cargo xtask fetch-guest --stage {} --arch {arch}` \
             (or with --branch <branch> or --run <id>)",
            need.join(", "),
            s.name
        )));
    }
    if s.name == "hwui"
        && !root
            .join(format!("out/gles/{arch}/guest/libEGL.so"))
            .exists()
    {
        util::run(
            Command::new(std::env::var("PYTHON").unwrap_or_else(|_| "python".into()))
                .arg(root.join("crates/andruna-gles/tools/build_guest.py"))
                .args(["--arch", arch])
                .current_dir(&root),
        )?;
    }

    // 2. The stage's AOSP projects, fetched and patched.
    if !o.no_fetch {
        let sel = aosp::Selection::only(s.projects.iter().map(|p| p.to_string()).collect());
        aosp::fetch(&sel)?;
        aosp::patch(&sel, &root.join("patches"), o.reset_patches, false)?;
    }

    // 3. Configure, as the farm does.
    let check = root.join("out").join("guest").join(arch).join("check");
    let t = Instant::now();
    let mut py = Command::new(std::env::var("PYTHON").unwrap_or_else(|_| "python".into()));
    py.arg(root.join("aosp/tools/build_guest.py"))
        .args(["--arch", arch])
        .args(steps)
        .env("ANDRUNA_GUEST_CHECK_DIR", &check)
        .current_dir(&root);
    util::run(&mut py)?;
    let dirs: Vec<PathBuf> = steps.iter().map(|st| check.join(st)).collect();

    // Generated files of earlier steps: their aconfig headers (`*_gen`
    // targets) and the outputs of their other custom commands under gen/
    // (libbinder's and libinput's AIDL code, whose headers the framework
    // stage includes).
    let mut failed = Vec::new();
    for d in &dirs[..dirs.len() - 1] {
        let cm = codemodel(d)?;
        let mut gens: Vec<String> = cm
            .utilities
            .into_iter()
            .filter(|n| n.ends_with("_gen"))
            .collect();
        gens.extend(generated_outputs(d)?);
        if !gens.is_empty() {
            failed.extend(ninja_build(d, &gens, o.jobs)?);
        }
    }
    if dirs.len() > 1 {
        // The last step checks at configure time for what the earlier ones
        // generate (framework.cmake: libinput's headers for the input
        // natives, libandroid and RenderScript), as on the farm, where the
        // earlier steps are built before it is configured: configure again.
        util::run(&mut py)?;
    }
    let configure_secs = t.elapsed().as_secs();

    // 4. The translation units to compile.
    let (what, files) = if o.files.is_empty() {
        let (base, files) = changed_files(o.base.as_deref())?;
        (
            format!("changed since {}", &base[..base.len().min(12)]),
            files,
        )
    } else {
        ("given".to_string(), o.files.clone())
    };
    let mut wanted_sources = BTreeSet::new();
    let mut headers = BTreeSet::new();
    let mut cmake_files = BTreeSet::new();
    let mut ignored = Vec::new();
    let add = |rel_or_abs: &str,
               wanted: &mut BTreeSet<String>,
               headers: &mut BTreeSet<String>,
               cmake: &mut BTreeSet<String>,
               ignored: &mut Vec<String>| {
        let p = Path::new(rel_or_abs);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else if root.join(p).exists() || !root.join("third_party/aosp").join(p).exists() {
            root.join(p)
        } else {
            root.join("third_party/aosp").join(p)
        };
        let abs_s = abs.to_string_lossy().to_string();
        let name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let e = ext(&abs_s).to_string();
        if SOURCE_EXT.contains(&e.as_str()) {
            wanted.insert(norm(&abs_s));
        } else if HEADER_EXT.contains(&e.as_str()) {
            headers.insert(norm(&abs_s));
        } else if e == "cmake" || name == "CMakeLists.txt" {
            cmake.insert(norm(&abs_s));
        } else {
            ignored.push(rel_or_abs.to_string());
        }
    };
    for f in &files {
        let f = f.replace('\\', "/");
        if f.starts_with("patches/") && f.ends_with(".patch") {
            if root.join(&f).is_file() {
                for t in patch_targets(&root, &f)? {
                    add(
                        &t,
                        &mut wanted_sources,
                        &mut headers,
                        &mut cmake_files,
                        &mut ignored,
                    );
                }
            }
        } else {
            add(
                &f,
                &mut wanted_sources,
                &mut headers,
                &mut cmake_files,
                &mut ignored,
            );
        }
    }

    // Per build directory: the objects to build.
    let mut plan: Vec<(PathBuf, Vec<String>, Vec<String>)> = Vec::new();
    let mut total = 0;
    for d in &dirs {
        let units = compile_db(d)?;
        let mut pick: BTreeSet<String> = BTreeSet::new();
        for u in &units {
            if wanted_sources.contains(&u.file) {
                pick.insert(u.file.clone());
            }
        }
        for h in &headers {
            let (dir, name) = h.rsplit_once('/').unwrap_or(("", h));
            for u in &units {
                let same_dir = u.file.rsplit_once('/').map(|(d, _)| d) == Some(dir);
                if same_dir || includes_name(&u.source, name) {
                    pick.insert(u.file.clone());
                }
            }
        }
        if !cmake_files.is_empty() {
            for (_, defining, sources) in codemodel(d)?.targets {
                if defining.iter().any(|f| cmake_files.contains(f)) {
                    pick.extend(sources);
                }
            }
        }
        let mut objs: Vec<String> = units
            .iter()
            .filter(|u| pick.contains(&u.file))
            .map(|u| u.output.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut srcs: Vec<String> = units
            .iter()
            .filter(|u| pick.contains(&u.file))
            .map(|u| u.source.clone())
            .collect();
        srcs.sort();
        srcs.dedup();
        total += objs.len();
        if d == dirs.last().expect("a stage has a step") {
            objs.extend(o.targets.iter().cloned());
        }
        plan.push((d.clone(), objs, srcs));
    }

    println!(
        "guest-check {} ({arch}): {} files {what}, {total} translation units to compile",
        s.name,
        files.len()
    );
    if !ignored.is_empty() {
        println!(
            "  not compiled (no C, C++, header, patch or CMake file): {}",
            ignored.len()
        );
    }
    if total > o.max && o.files.is_empty() {
        return Err(Error::msg(format!(
            "{total} translation units are affected (a CMake file or header shared widely?); \
             pass --max {total} to compile them all, or --files to choose"
        )));
    }

    // 5. Build.
    let t = Instant::now();
    for (d, objs, srcs) in &plan {
        if objs.is_empty() {
            continue;
        }
        for src in srcs {
            println!("  compile {src}");
        }
        failed.extend(ninja_build(d, objs, o.jobs)?);
    }
    let build_secs = t.elapsed().as_secs();

    // 6. What the build read, against the stage's key.
    let mut uncovered = BTreeSet::new();
    for d in &dirs {
        let reads = farm::reads_of(d, true)?;
        uncovered.extend(farm::uncovered(s, &reads));
    }

    println!(
        "guest-check {}: configure {configure_secs} s, compile {build_secs} s, total {} s",
        s.name,
        started.elapsed().as_secs()
    );
    let mut problems = Vec::new();
    if !failed.is_empty() {
        problems.push(format!(
            "{} build step(s) failed:\n  {}",
            failed.len(),
            failed.join("\n  ")
        ));
    }
    if !uncovered.is_empty() {
        problems.push(format!(
            "the stage reads repository files its farm key does not cover, so the farm \
             would fail it; add them to its `glue` or `inputs` in xtask/src/farm.rs:\n  {}",
            uncovered.into_iter().collect::<Vec<_>>().join("\n  ")
        ));
    }
    if problems.is_empty() {
        println!("guest-check {}: OK ({total} translation units)", s.name);
        Ok(())
    } else {
        Err(Error::msg(problems.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions() {
        assert_eq!(ext("a/b/c.cpp"), "cpp");
        assert_eq!(ext("a/b.d/CMakeLists.txt"), "txt");
        assert_eq!(ext("a/b/noext"), "");
    }

    #[test]
    fn patch_files_are_read() {
        let dir = util::repo_root().join("scratch").join("guest-check-test");
        fs::create_dir_all(dir.join("patches/external/icu")).unwrap();
        fs::write(
            dir.join("patches/external/icu/0001-x.patch"),
            "--- a/android_icu4c/include/uconfig_local.h\n+++ b/android_icu4c/include/uconfig_local.h\n@@ -1 +1 @@\n",
        )
        .unwrap();
        let t = patch_targets(&dir, "patches/external/icu/0001-x.patch").unwrap();
        assert_eq!(
            t,
            ["third_party/aosp/external/icu/android_icu4c/include/uconfig_local.h"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_cmake_guest_stage_has_steps() {
        for n in ["tests", "art", "binder", "input", "hwui", "framework"] {
            assert!(steps(farm::stage(n).unwrap()).is_ok());
        }
        assert!(steps(farm::stage("java").unwrap()).is_err());
    }

    #[test]
    fn generated_outputs_are_custom_commands_under_gen() {
        let targets = "gen/input/src/android/os/InputChannelCore.cpp: CUSTOM_COMMAND\n\
                       gen/binder_flags/binder_flags.stamp: CUSTOM_COMMAND\n\
                       CMakeFiles/input_flags_gen: CUSTOM_COMMAND\n\
                       libinput.so: CXX_SHARED_LIBRARY_LINKER__input_so_\n\
                       gen/x.o: CXX_COMPILER__x_\n";
        assert_eq!(
            parse_generated_outputs(targets),
            [
                "gen/input/src/android/os/InputChannelCore.cpp",
                "gen/binder_flags/binder_flags.stamp"
            ]
        );
    }

    #[test]
    fn ninja_output_is_relative_to_the_build_directory() {
        assert_eq!(
            ninja_output(
                "C:/w/out/check/fw",
                "C:/w/out/check/fw/aosp/CMakeFiles/x.dir/a.cpp.o"
            ),
            "aosp/CMakeFiles/x.dir/a.cpp.o"
        );
        assert_eq!(
            ninja_output("C:/w/out/check/fw", "aosp/CMakeFiles/x.dir/a.cpp.o"),
            "aosp/CMakeFiles/x.dir/a.cpp.o"
        );
        assert_eq!(
            ninja_output(r"C:\w\fw", "c:/w/fw/CMakeFiles/y.dir/b.c.o"),
            "CMakeFiles/y.dir/b.c.o"
        );
    }
}
