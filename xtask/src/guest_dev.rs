//! `cargo xtask guest-dev` and `cargo xtask stage-dev`: the local inner loop
//! for guest changes (ADR 0103). The farm stays the source of truth
//! (ADR 0059); these commands make a one-file change testable in minutes.
//!
//! **guest-dev <stage>** (the CMake stages: framework, hwui, binder, input,
//! art, tests) builds the stage in a persistent development root shared by
//! every worktree: `<main checkout>/out/guest-dev/<arch>` (or
//! `$ANDRUNA_GUEST_DEV_DIR/<arch>`). The root looks like a repository:
//!
//! - `aosp/`, `crates/...`, `tests/...`: a copy of the stage's glue and
//!   inputs (its farm key's paths) from the calling worktree;
//! - `out/...`: the farm outputs of the stages it is built from (their
//!   manifests' files), from the worktree, which fetches them first;
//! - the stage's build directories, which persist between runs.
//!
//! The AOSP projects are one shared shallow checkout,
//! `<main checkout>/out/guest-dev/aosp`, patched with the worktree's
//! `patches/`. Every copy is by content: a file whose bytes did not change
//! keeps its time stamp, also when the patches are reapplied, so Ninja
//! rebuilds only what differs from the last build, whichever worktree ran
//! it. The steps run through `aosp/tools/guest_dev.py`, which skips CMake's
//! configure step when the command line did not change. The outputs (the
//! stage's farm outputs) are then copied into the worktree's `out/`, and
//! the files that differ from the farm's are recorded as local overrides in
//! `out/farm/local`.
//!
//! **guest-dev framework-java** compiles only the changed Java sources of
//! framework.jar against the farm's classes and replaces their classes in
//! the farm's jars (`aosp/tools/java_dev.py`); **guest-dev services**
//! rebuilds andruna-services.jar when its inputs changed.
//!
//! **stage-dev** brings `out/` to a consistent state for the headless,
//! window and app-sweep tests: farm outputs, then the local overrides on
//! top, the services jar, and the framework boot image extension removed
//! when it no longer matches the jars (or compiled with `--boot-ext`).
//!
//! One guest-dev runs at a time on a machine (a lock file in the shared
//! directory): the AOSP checkout and the build trees are shared.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::aosp;
use crate::farm::{self, Stage};
use crate::farm_runs;
use crate::util::{self, Context, Error, Result};

pub struct Options {
    pub stage: String,
    pub arch: String,
    pub jobs: u32,
    /// Java sources to compile (guest-dev framework-java).
    pub files: Vec<String>,
    /// Fetch the farm outputs the stage is built from even when present.
    pub fetch: bool,
    /// Build in the development root without installing into out/.
    pub no_install: bool,
}

pub struct StageOptions {
    pub arch: String,
    pub no_fetch: bool,
    pub drop_local: bool,
    pub services: bool,
    pub boot_ext: bool,
}

/// The CMake guest stages and the build_guest.py steps the farm runs for
/// each (farm::build).
fn steps(stage: &str) -> Option<&'static [&'static str]> {
    Some(match stage {
        "framework" => &["input", "framework"],
        "hwui" => &["hwui"],
        "binder" => &["binder"],
        "input" => &["input"],
        "art" => &["art"],
        "tests" => &["aosp", "tests"],
        _ => return None,
    })
}

fn host_arch() -> &'static str {
    if util::host_is_arm64() {
        "arm64"
    } else {
        "x64"
    }
}

fn python() -> Command {
    let mut c = Command::new(std::env::var("PYTHON").unwrap_or_else(|_| "python".into()));
    c.env("PYTHONDONTWRITEBYTECODE", "1");
    c
}

// ---------------------------------------------------------------------------
// Locations and the lock

/// The main checkout of the repository (the worktrees' common parent).
fn main_checkout() -> Result<PathBuf> {
    let common = util::output(Command::new("git").arg("-C").arg(util::repo_root()).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
    ]))?;
    // git prints `/` separators; absolute() gives the platform's.
    let common = std::path::absolute(common.trim())?;
    Ok(common
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(util::repo_root))
}

/// The shared development directory: `$ANDRUNA_GUEST_DEV_DIR`, else
/// `out/guest-dev` of the main checkout.
pub fn home() -> Result<PathBuf> {
    match std::env::var_os("ANDRUNA_GUEST_DEV_DIR") {
        Some(d) => Ok(PathBuf::from(d)),
        None => Ok(main_checkout()?.join("out").join("guest-dev")),
    }
}

/// Held while a guest-dev command uses the shared directory.
struct Lock {
    _file: fs::File,
    #[cfg(not(windows))]
    path: PathBuf,
}

#[cfg(not(windows))]
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn open_lock(path: &Path) -> std::io::Result<fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // No sharing: a second opener fails until this process ends,
        // also when it ends abnormally.
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    }
}

fn lock(home: &Path) -> Result<Lock> {
    fs::create_dir_all(home).context(|| format!("creating {}", home.display()))?;
    let path = home.join("lock");
    let owner = home.join("lock.owner");
    let started = Instant::now();
    let mut told = false;
    loop {
        match open_lock(&path) {
            Ok(f) => {
                let _ = fs::write(
                    &owner,
                    format!(
                        "pid {} from {}\n",
                        std::process::id(),
                        util::repo_root().display()
                    ),
                );
                return Ok(Lock {
                    _file: f,
                    #[cfg(not(windows))]
                    path,
                });
            }
            Err(e) => {
                if started.elapsed() > Duration::from_secs(3 * 3600) {
                    return Err(Error::msg(format!(
                        "{} is still locked after 3 hours: {e}",
                        path.display()
                    )));
                }
                if !told {
                    let who = fs::read_to_string(&owner).unwrap_or_default();
                    println!(
                        "guest-dev: waiting for another guest-dev ({}) to finish",
                        who.trim()
                    );
                    told = true;
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Copies by content

fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    let (ma, mb) = match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => (ma, mb),
        _ => return Ok(false),
    };
    if ma.len() != mb.len() || !mb.is_file() {
        return Ok(false);
    }
    let (mut fa, mut fb) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let n = read_full(&mut fa, &mut ba)?;
        let m = read_full(&mut fb, &mut bb)?;
        if n != m || ba[..n] != bb[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn read_full(f: &mut fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let r = f.read(&mut buf[n..])?;
        if r == 0 {
            break;
        }
        n += r;
    }
    Ok(n)
}

/// Copies `src` over `dst` when their contents differ; true when written.
/// An unchanged `dst` keeps its time stamp, so Ninja sees no change.
pub fn sync_file(src: &Path, dst: &Path) -> Result<bool> {
    if same_content(src, dst)? {
        return Ok(false);
    }
    if let Some(p) = dst.parent() {
        fs::create_dir_all(p).context(|| format!("creating {}", p.display()))?;
    }
    if dst.exists() {
        // Read-only files (git objects, some AOSP files) are replaced, not
        // written in place.
        fs::remove_file(dst).context(|| format!("removing {}", dst.display()))?;
    }
    fs::copy(src, dst).context(|| format!("copying {} to {}", src.display(), dst.display()))?;
    // The copy carries the source's time stamp; the build must see the new
    // contents as newer than its outputs.
    fs::OpenOptions::new()
        .write(true)
        .open(dst)
        .and_then(|f| f.set_modified(SystemTime::now()))
        .context(|| format!("touching {}", dst.display()))?;
    Ok(true)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::msg(format!("reading {}: {e}", dir.display()))),
    };
    for e in rd {
        let e = e?;
        let name = e.file_name();
        if name == "__pycache__" {
            continue;
        }
        let p = e.path();
        if e.file_type()?.is_dir() {
            walk(&p, out)?;
        } else {
            out.push(p);
        }
    }
    Ok(())
}

#[derive(Default, Debug, PartialEq)]
pub struct Synced {
    pub written: Vec<String>,
    pub removed: Vec<String>,
}

/// Makes `dst/rel` a copy of `src/rel` (a file or a directory), by content;
/// files below `dst/rel` that `src/rel` lacks are removed.
pub fn sync_path(src: &Path, dst: &Path, rel: &str, out: &mut Synced) -> Result<()> {
    let (s, d) = (src.join(rel), dst.join(rel));
    if s.is_file() {
        if sync_file(&s, &d)? {
            out.written.push(rel.to_string());
        }
        return Ok(());
    }
    if !s.is_dir() {
        if d.is_file() {
            fs::remove_file(&d)?;
            out.removed.push(rel.to_string());
        }
        return Ok(());
    }
    let mut files = Vec::new();
    walk(&s, &mut files)?;
    let mut keep = std::collections::BTreeSet::new();
    for f in &files {
        let r = f.strip_prefix(&s).expect("walked below s");
        keep.insert(r.to_path_buf());
        if sync_file(f, &d.join(r))? {
            out.written
                .push(format!("{rel}/{}", r.to_string_lossy().replace('\\', "/")));
        }
    }
    let mut have = Vec::new();
    walk(&d, &mut have)?;
    for f in have {
        let r = f.strip_prefix(&d).expect("walked below d").to_path_buf();
        if !keep.contains(&r) {
            fs::remove_file(&f)?;
            out.removed
                .push(format!("{rel}/{}", r.to_string_lossy().replace('\\', "/")));
        }
    }
    Ok(())
}

/// Size and modification time of each file, with the worktree's path: what
/// a seed copy was made from. The same list means the copy is current.
fn stat_list(root: &Path, rels: &[String]) -> String {
    let mut out = format!("{}\n", root.display());
    for r in rels {
        let (len, t) = fs::metadata(root.join(r))
            .map(|m| {
                let t = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                (m.len(), t)
            })
            .unwrap_or((0, 0));
        out.push_str(&format!("{r} {len} {t}\n"));
    }
    out
}

// ---------------------------------------------------------------------------
// The shared AOSP checkout

fn selection(aosp_dir: &Path, projects: &[&str]) -> Result<aosp::Selection> {
    let mut args = vec!["--aosp-dir".to_string(), aosp_dir.display().to_string()];
    for p in projects {
        args.push("--project".into());
        args.push(p.to_string());
    }
    let mut opts = crate::Options::parse(&args)?;
    aosp::Selection::from_options(&mut opts)
}

/// Files of a checkout that differ from its commit (modified or untracked),
/// with their SHA-256 and time stamp.
fn modified_files(dir: &Path) -> Result<Vec<(PathBuf, String, SystemTime)>> {
    let out = util::output_raw(Command::new("git").arg("-C").arg(dir).args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
    ]))?;
    let mut files = Vec::new();
    let mut it = out.split('\0');
    while let Some(entry) = it.next() {
        if entry.len() < 4 {
            continue;
        }
        let (xy, path) = entry.split_at(3);
        if xy.starts_with('R') || xy.starts_with('C') {
            // The original name follows a rename or copy.
            it.next();
        }
        let p = dir.join(path);
        if let Ok(md) = fs::metadata(&p)
            && md.is_file()
        {
            files.push((p.clone(), util::sha256_file(&p)?, md.modified()?));
        }
    }
    Ok(files)
}

/// Clones each missing project from a checkout of another worktree that is
/// at the locked commit (a local clone shares its objects, so this takes
/// seconds and no network), with the same sparse setup. `aosp::fetch`
/// verifies the result like a clone of the remote.
fn seed_aosp(aosp_dir: &Path, projects: &[&str]) -> Result<()> {
    let wt = util::repo_root();
    let lock = aosp::Lock::load(&wt.join("aosp/aosp.lock"))?;
    let list = util::output(Command::new("git").arg("-C").arg(&wt).args([
        "worktree",
        "list",
        "--porcelain",
    ]))?;
    let others: Vec<PathBuf> = list
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(|w| PathBuf::from(w).join("third_party").join("aosp"))
        .collect();
    for path in projects {
        let Some(p) = lock.projects.iter().find(|p| p.path == *path) else {
            continue;
        };
        let dest = aosp_dir.join(&p.path);
        if dest.exists() {
            continue;
        }
        let Some(src) = others
            .iter()
            .map(|o| o.join(&p.path))
            .find(|d| aosp::head_commit(d).ok().flatten().as_deref() == Some(&p.commit))
        else {
            continue;
        };
        let partial = PathBuf::from(format!("{}.partial", dest.display()));
        util::remove_dir_all_if_exists(&partial)?;
        fs::create_dir_all(partial.parent().expect("below the AOSP directory"))?;
        let t = Instant::now();
        let git = |dir: &Path, args: &[&str]| {
            util::run(Command::new("git").arg("-C").arg(dir).args(args))
        };
        let cloned = util::run(
            Command::new("git")
                .args(["clone", "--quiet", "--no-checkout", "--no-tags"])
                .args([
                    "--config",
                    "core.autocrlf=false",
                    "--config",
                    "core.longpaths=true",
                ])
                .args(["--config", "core.symlinks=true"])
                .arg(&src)
                .arg(&partial),
        )
        .and_then(|()| {
            let url = format!("{}/{}", lock.remote.trim_end_matches('/'), p.name);
            git(&partial, &["remote", "set-url", "origin", &url])?;
            let sparse = src.join(".git/info/sparse-checkout");
            if sparse.is_file() {
                for key in [
                    "core.sparseCheckout",
                    "core.sparseCheckoutCone",
                    "index.sparse",
                ] {
                    if let Ok(v) = util::output(
                        Command::new("git")
                            .arg("-C")
                            .arg(&src)
                            .args(["config", key]),
                    ) {
                        git(&partial, &["config", key, v.trim()])?;
                    }
                }
                fs::create_dir_all(partial.join(".git/info"))?;
                fs::copy(&sparse, partial.join(".git/info/sparse-checkout"))?;
            }
            git(&partial, &["reset", "--quiet", "--hard", &p.commit])
        });
        match cloned {
            Ok(()) => {
                util::rename_with_retry(&partial, &dest)?;
                println!(
                    "{}: cloned from {} in {}",
                    p.path,
                    src.display(),
                    secs(t.elapsed())
                );
            }
            Err(e) => {
                println!("{}: no local clone ({e}); fetching from the remote", p.path);
                util::remove_dir_all_if_exists(&partial)?;
            }
        }
    }
    Ok(())
}

/// Fetches the projects into the shared checkout and applies the
/// worktree's patches. When the patches changed since the last run (another
/// worktree, or an edited patch), the project is reset and patched again,
/// and every file whose contents end up as before gets its old time stamp
/// back: only the files the patch difference touches are rebuilt.
fn sync_aosp(aosp_dir: &Path, projects: &[&str]) -> Result<()> {
    let patches = util::repo_root().join("patches");
    seed_aosp(aosp_dir, projects)?;
    let lock = aosp::Lock::load(&util::repo_root().join("aosp/aosp.lock"))?;
    let missing: Vec<&str> = projects
        .iter()
        .copied()
        .filter(|p| {
            let want = lock
                .projects
                .iter()
                .find(|l| l.path == *p)
                .map(|l| &l.commit);
            aosp::head_commit(&aosp_dir.join(p)).ok().flatten().as_ref() != want
        })
        .collect();
    if !missing.is_empty() {
        aosp::fetch(&selection(aosp_dir, &missing)?)?;
    }
    for p in projects {
        let sel = selection(aosp_dir, &[p])?;
        match aosp::patch(&sel, &patches, false, false) {
            Ok(()) => {}
            Err(e) if e.to_string().contains("the patches changed") => {
                let dir = aosp_dir.join(p);
                let before = modified_files(&dir)?;
                aosp::patch(&sel, &patches, true, false)?;
                let mut kept = 0;
                for (path, sha, time) in &before {
                    if path.is_file() && util::sha256_file(path)? == *sha {
                        fs::OpenOptions::new()
                            .write(true)
                            .open(path)
                            .and_then(|f| f.set_modified(*time))
                            .context(|| format!("restoring the time of {}", path.display()))?;
                        kept += 1;
                    }
                }
                println!(
                    "{p}: patches reapplied; {kept} of {} patched files unchanged",
                    before.len()
                );
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// guest-dev for the CMake stages

/// The worktree's manifest of a farm stage.
fn manifest(root: &Path, stage: &str, arch: &str) -> Option<farm::Manifest> {
    farm_runs::read_manifest(&root.join(farm::manifest_path(stage, arch))).ok()
}

/// The stages a stage is built from (without itself).
/// For hwui also the gles stage: the farm builds andruna-gles' guest
/// libraries in the hwui job (crates/andruna-gles/tools/build_guest.py, an
/// input of both stages); here they come from the gles stage's outputs.
fn dep_legs(s: &Stage, arch: &str) -> Result<Vec<(&'static Stage, &'static str)>> {
    let mut names = vec![s.name.to_string()];
    if s.name == "hwui" {
        names.push("gles".into());
    }
    Ok(farm_runs::closure(&names, &[arch.to_string()])?
        .into_iter()
        .filter(|(d, _)| d.name != s.name)
        .collect())
}

fn fetch_stages(stages: &[&str], arch: &str) -> Result<()> {
    farm_runs::fetch(&farm_runs::FetchOptions {
        stages: stages.iter().map(|s| s.to_string()).collect(),
        arch: arch.to_string(),
        source: farm_runs::Source::Default,
        dry_run: false,
    })
}

fn secs(d: Duration) -> String {
    format!("{:.1} s", d.as_secs_f64())
}

pub fn run(o: &Options) -> Result<()> {
    match o.stage.as_str() {
        "framework-java" => return java_framework(o),
        "services" => return services(&o.arch, true).map(|_| ()),
        _ => {}
    }
    let s = farm::stage(&o.stage)?;
    let Some(steps) = steps(s.name) else {
        return Err(Error::msg(format!(
            "guest-dev covers the CMake guest stages (framework, hwui, binder, input, art, \
             tests), framework-java and services, not `{}`",
            s.name
        )));
    };
    let arch = farm::stage_arch(s, &o.arch);
    let wt = util::repo_root();
    let started = Instant::now();
    let mut times: Vec<(&str, Duration)> = Vec::new();

    // 1. The farm outputs the stage is built from, in the worktree.
    let t = Instant::now();
    let deps = dep_legs(s, arch)?;
    let missing: Vec<&str> = deps
        .iter()
        .filter(|(d, a)| manifest(&wt, d.name, a).is_none())
        .map(|(d, _)| d.name)
        .collect();
    if o.fetch || !missing.is_empty() {
        println!(
            "guest-dev: fetching the farm outputs {} is built from",
            s.name
        );
        let names: Vec<&str> = deps.iter().map(|(d, _)| d.name).collect();
        fetch_stages(&names, arch)?;
    }
    times.push(("fetch", t.elapsed()));

    let home = home()?;
    let _lock = lock(&home)?;
    let dev = home.join(arch);
    let aosp_dir = home.join("aosp");
    println!(
        "guest-dev {} ({arch}): development root {}, AOSP {}",
        s.name,
        dev.display(),
        aosp_dir.display()
    );

    // 2. Seed: the dependencies' farm outputs, by content.
    let t = Instant::now();
    let mut seeded = Synced::default();
    for (d, a) in &deps {
        let m = manifest(&wt, d.name, a).ok_or_else(|| {
            Error::msg(format!(
                "{} {a} is not fetched; run `cargo xtask fetch-guest --stage {}`",
                d.name, s.name
            ))
        })?;
        let mut paths: Vec<String> = m.files.iter().map(|f| f.path.clone()).collect();
        paths.push(farm::manifest_path(d.name, a));
        let stamp = dev.join(format!("out/farm/seeded/{}-{a}.txt", d.name));
        let now = stat_list(&wt, &paths);
        if fs::read_to_string(&stamp).is_ok_and(|s| s == now) {
            continue;
        }
        for p in &paths {
            sync_path(&wt, &dev, p, &mut seeded)?;
        }
        fs::create_dir_all(stamp.parent().expect("below out"))?;
        fs::write(&stamp, now)?;
    }
    times.push(("seed", t.elapsed()));

    // 3. The stage's glue and inputs, by content.
    let t = Instant::now();
    let mut glue = Synced::default();
    for p in s.glue.iter().chain(s.inputs) {
        sync_path(&wt, &dev, p, &mut glue)?;
    }
    times.push(("glue", t.elapsed()));

    // 4. The AOSP projects, patched with the worktree's patches.
    let t = Instant::now();
    sync_aosp(&aosp_dir, s.projects)?;
    times.push(("aosp", t.elapsed()));
    println!(
        "guest-dev: {} farm output files and {} glue files changed ({} removed)",
        seeded.written.len(),
        glue.written.len(),
        glue.removed.len()
    );
    for f in glue.written.iter().take(20) {
        println!("  glue {f}");
    }

    // 5. Build, as the farm does.
    let t = Instant::now();
    let aidl = dev.join("out/host").join(host_arch()).join("bin/aidl.exe");
    let rsg = dev
        .join("out/host")
        .join(host_arch())
        .join("bin/rsg-generator.exe");
    util::run(
        python()
            .arg(wt.join("aosp/tools/guest_dev.py"))
            .arg(dev.join("aosp/tools/build_guest.py"))
            .args(["--arch", arch])
            .args(steps)
            .env("ANDRUNA_AOSP_DIR", &aosp_dir)
            .env("ANDRUNA_AIDL", &aidl)
            .env("ANDRUNA_RSG", &rsg)
            .env("ANDRUNA_JOBS", o.jobs.to_string())
            .current_dir(&dev),
    )?;
    times.push(("build", t.elapsed()));

    // 6. Install into the worktree.
    let t = Instant::now();
    if !o.no_install {
        let installed = install(&dev, &wt, s, arch)?;
        if installed.is_empty() {
            println!("guest-dev: the outputs equal the installed ones");
        }
    }
    times.push(("install", t.elapsed()));
    let parts: Vec<String> = times
        .iter()
        .map(|(n, d)| format!("{n} {}", secs(*d)))
        .collect();
    println!(
        "guest-dev {}: {} ({})",
        s.name,
        secs(started.elapsed()),
        parts.join(", ")
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Local overrides

/// `out/farm/local`: per stage, a record of the files a guest-dev build
/// installed that differ from the farm's, and a copy of each.
fn local_dir(root: &Path) -> PathBuf {
    root.join("out").join("farm").join("local")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn head(root: &Path) -> String {
    util::output(
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "--short=12", "HEAD"]),
    )
    .unwrap_or_default()
}

/// Copies the files of `rels` from `from` into the worktree, records those
/// that differ from the worktree's farm manifest of the stage as local
/// overrides (with a copy) and removes a framework boot image extension the
/// new jars no longer match. Returns the files written.
fn record_local(
    from: &Path,
    wt: &Path,
    stage: &str,
    arch: &str,
    rels: &[String],
) -> Result<Vec<String>> {
    let farm_files: BTreeMap<String, String> = manifest(wt, stage, arch)
        .map(|m| m.files.into_iter().map(|f| (f.path, f.sha256)).collect())
        .unwrap_or_default();
    let mut written = Vec::new();
    for r in rels {
        let mut s = Synced::default();
        sync_path(from, wt, r, &mut s)?;
        written.extend(s.written);
    }
    let name = format!("{stage}-{arch}");
    let saved = local_dir(wt).join(&name);
    util::remove_dir_all_if_exists(&saved)?;
    let mut files = Vec::new();
    for r in rels {
        let p = wt.join(r);
        if !p.is_file() {
            continue;
        }
        let sha = util::sha256_file(&p)?;
        if farm_files.get(r) == Some(&sha) {
            continue;
        }
        sync_file(&p, &saved.join(r))?;
        files.push(json!({"path": r, "sha256": sha}));
    }
    let marker = local_dir(wt).join(format!("{name}.json"));
    if files.is_empty() {
        let _ = fs::remove_file(&marker);
    } else {
        let v = json!({
            "stage": stage,
            "arch": arch,
            "built": now(),
            "head": head(wt),
            "files": files,
        });
        fs::create_dir_all(local_dir(wt))?;
        fs::write(
            &marker,
            serde_json::to_string_pretty(&v).unwrap_or_default(),
        )?;
    }
    if written.iter().any(|w| framework_jar(w)) {
        drop_boot_ext(wt, if arch == "any" { host_arch() } else { arch })?;
    }
    for w in &written {
        println!("  installed {w}");
    }
    println!(
        "guest-dev: {} files installed, {} differ from the farm's (local overrides in {})",
        written.len(),
        files.len(),
        marker.display()
    );
    Ok(written)
}

fn framework_jar(rel: &str) -> bool {
    rel.contains("art-root/framework/") && (rel.ends_with(".jar") || rel.ends_with(".apk"))
}

/// Removes the framework boot image extension of the ART root (compiled
/// from earlier jars, it no longer matches them).
fn drop_boot_ext(wt: &Path, arch: &str) -> Result<()> {
    let dir = art_root(wt, arch).join("framework").join(farm::isa(arch));
    let Ok(rd) = fs::read_dir(&dir) else {
        return Ok(());
    };
    let mut n = 0;
    for e in rd.flatten() {
        if e.file_name()
            .to_string_lossy()
            .starts_with("boot-framework")
        {
            fs::remove_file(e.path())?;
            n += 1;
        }
    }
    if n > 0 {
        println!(
            "guest-dev: removed the framework boot image extension ({n} files): the jars \
             changed; the framework runs from its jars with the JIT until \
             `cargo xtask stage-dev --boot-ext`"
        );
    }
    Ok(())
}

fn art_root(wt: &Path, arch: &str) -> PathBuf {
    wt.join("out").join("guest").join(arch).join("art-root")
}

fn install(dev: &Path, wt: &Path, s: &Stage, arch: &str) -> Result<Vec<String>> {
    let (files, _) = farm::collect_outputs_in(dev, s, arch)?;
    record_local(dev, wt, s.name, arch, &files)
}

/// Local override records of the worktree, oldest first.
fn local_records(wt: &Path) -> Vec<(PathBuf, Value)> {
    let mut v: Vec<(PathBuf, Value)> = fs::read_dir(local_dir(wt))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let v = serde_json::from_str(&fs::read_to_string(&p).ok()?).ok()?;
            Some((p, v))
        })
        .collect();
    v.sort_by_key(|(_, v)| v["built"].as_u64().unwrap_or(0));
    v
}

// ---------------------------------------------------------------------------
// Java

/// guest-dev framework-java: the changed sources compiled against the
/// farm's classes, their classes replaced in the farm's jars.
fn java_framework(o: &Options) -> Result<()> {
    let s = farm::stage("framework-java")?;
    let wt = util::repo_root();
    let started = Instant::now();
    let fw = wt.join("out/framework");
    if manifest(&wt, "framework-java", "any").is_none()
        || !fw.join("framework-classes.jar").is_file()
        || o.fetch
    {
        fetch_stages(&["framework-java"], &o.arch)?;
    }
    let m = manifest(&wt, "framework-java", "any")
        .ok_or_else(|| Error::msg("the framework-java farm outputs are missing"))?;
    let home = home()?;
    let _lock = lock(&home)?;
    let aosp_dir = home.join("aosp");
    let t = Instant::now();
    sync_aosp(&aosp_dir, s.projects)?;
    let aosp_secs = t.elapsed();

    // The sources: given, or every Java file the patches of the stage's
    // projects change, compared with the farm build's commit.
    let mut files: Vec<String> = Vec::new();
    if o.files.is_empty() {
        let mut args = vec![
            "diff".to_string(),
            "--name-only".into(),
            m.commit.clone(),
            "--".into(),
        ];
        args.extend(s.projects.iter().map(|p| format!("patches/{p}")));
        let changed = util::output_raw(Command::new("git").arg("-C").arg(&wt).args(&args))?;
        let untracked = util::output_raw(Command::new("git").arg("-C").arg(&wt).args([
            "ls-files",
            "--others",
            "--exclude-standard",
            "--",
            "patches",
        ]))?;
        for patch in changed.lines().chain(untracked.lines()) {
            let Some(project) = patch
                .strip_prefix("patches/")
                .and_then(|p| p.rsplit_once('/'))
                .map(|(p, _)| p)
            else {
                continue;
            };
            if !s.projects.contains(&project) {
                continue;
            }
            for f in java_targets(&wt, &m.commit, patch)? {
                files.push(aosp_dir.join(project).join(f).display().to_string());
            }
        }
        let other = util::output_raw(Command::new("git").arg("-C").arg(&wt).args([
            "diff",
            "--name-only",
            &m.commit,
            "--",
            "aosp/framework",
            "aosp/tools/blueprint.py",
        ]))?;
        if !other.trim().is_empty() {
            println!(
                "guest-dev: the framework build itself changed since the farm build ({}); \
                 those changes need the farm (or aosp/framework/build.py):\n  {}",
                &m.commit[..12.min(m.commit.len())],
                other.lines().collect::<Vec<_>>().join("\n  ")
            );
        }
    } else {
        for f in &o.files {
            let p = Path::new(f);
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else if wt.join(p).is_file() {
                wt.join(p)
            } else {
                aosp_dir.join(p)
            };
            files.push(abs.display().to_string());
        }
    }
    files.sort();
    files.dedup();
    if files.is_empty() {
        println!(
            "guest-dev framework-java: no Java source changed since the farm build {}; \
             give --files to compile others",
            &m.commit[..12.min(m.commit.len())]
        );
        return Ok(());
    }
    seed_build_tools(&wt)?;
    let work = home.join("java").join("framework");
    fs::create_dir_all(&work)?;
    // The farm's jars, unchanged, as the base: out/framework holds the
    // result of the last run, and every run starts from the farm again
    // (so a source that is no longer changed gets the farm's classes back).
    let base = work.join("farm");
    for f in &m.files {
        let Some(name) = f.path.strip_prefix("out/framework/") else {
            continue;
        };
        if name.contains('/') || !name.ends_with(".jar") {
            continue;
        }
        let dst = base.join(name);
        let fresh = |p: &Path| p.is_file() && util::sha256_file(p).is_ok_and(|h| h == f.sha256);
        if fresh(&dst) {
            continue;
        }
        let src = wt.join(&f.path);
        if !fresh(&src) {
            return Err(Error::msg(format!(
                "{} is not the farm's any more and no copy of it is kept; run `cargo xtask \
                 fetch-guest --stage framework-java`",
                f.path
            )));
        }
        fs::create_dir_all(&base)?;
        fs::copy(&src, &dst)?;
    }
    let list = work.join("files.txt");
    fs::write(&list, files.join("\n"))?;
    let t = Instant::now();
    util::run(
        python()
            .arg(wt.join("aosp/tools/java_dev.py"))
            .arg("--farm")
            .arg(&base)
            .arg("--boot-module")
            .arg(fw.join("boot-module"))
            .arg("--s1")
            .arg(wt.join("out/s1"))
            .arg("--work")
            .arg(&work)
            .arg("--files")
            .arg(&list)
            .env("ANDRUNA_AOSP_DIR", &aosp_dir)
            .current_dir(&wt),
    )?;
    let build_secs = t.elapsed();

    // The new jars over the farm's, in out/framework and the ART root.
    let t = Instant::now();
    let arch = farm::stage_arch(farm::stage("framework")?, &o.arch);
    let mut rels = Vec::new();
    for e in fs::read_dir(work.join("out"))? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        let dst = format!("out/framework/{name}");
        sync_file(&e.path(), &wt.join(&dst))?;
        rels.push(dst);
    }
    record_local(&wt, &wt, "framework-java", "any", &rels)?;
    let root = art_root(&wt, arch);
    if root.join("framework").is_dir() {
        for r in &rels {
            let name = r.rsplit('/').next().unwrap_or(r);
            if name.ends_with(".jar") && !name.ends_with("-classes.jar") {
                let dst = format!("out/guest/{arch}/art-root/framework/{name}");
                if sync_file(&wt.join(r), &wt.join(&dst))? {
                    println!("  installed {dst}");
                    drop_boot_ext(&wt, arch)?;
                }
            }
        }
    }
    println!(
        "guest-dev framework-java: {} ({} sources; aosp {}, compile and dex {}, install {})",
        secs(started.elapsed()),
        files.len(),
        secs(aosp_secs),
        secs(build_secs),
        secs(t.elapsed())
    );
    Ok(())
}

/// The SDK build-tools archive (d8) that spikes/s1/java/build_boot.py
/// downloads into out/s1/tools, copied from another worktree when this one
/// lacks it; build_boot.py checks its SHA-256 before extracting it.
fn seed_build_tools(wt: &Path) -> Result<()> {
    let tools = wt.join("out/s1/tools");
    let has = |d: &Path| -> Option<PathBuf> {
        fs::read_dir(d).ok()?.flatten().map(|e| e.path()).find(|p| {
            let n = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            n.starts_with("build-tools_") && n.ends_with(".zip")
        })
    };
    if tools
        .join("build-tools-37/android-37.0/lib/d8.jar")
        .is_file()
        || has(&tools).is_some()
    {
        return Ok(());
    }
    let list = util::output(Command::new("git").arg("-C").arg(wt).args([
        "worktree",
        "list",
        "--porcelain",
    ]))?;
    for other in list.lines().filter_map(|l| l.strip_prefix("worktree ")) {
        if let Some(zip) = has(&Path::new(other).join("out/s1/tools")) {
            fs::create_dir_all(&tools)?;
            let name = zip.file_name().expect("a file");
            let tmp = tools.join("partial.zip");
            fs::copy(&zip, &tmp)?;
            util::rename_with_retry(&tmp, &tools.join(name))?;
            println!("guest-dev: build-tools archive copied from {other} (its SHA-256 is checked)");
            return Ok(());
        }
    }
    Ok(())
}

/// The Java files a patch changes, also when it was deleted since `base`.
fn java_targets(wt: &Path, base: &str, patch: &str) -> Result<Vec<String>> {
    let text = match fs::read_to_string(wt.join(patch)) {
        Ok(t) => t,
        Err(_) => util::output_raw(
            Command::new("git")
                .arg("-C")
                .arg(wt)
                .args(["show", &format!("{base}:{patch}")]),
        )?,
    };
    Ok(text
        .lines()
        .filter_map(|l| {
            l.strip_prefix("+++ b/")
                .or_else(|| l.strip_prefix("--- a/"))
        })
        .map(|f| f.trim().to_string())
        .filter(|f| f.ends_with(".java"))
        .collect())
}

/// guest-dev services: andruna-services.jar, rebuilt only when its inputs
/// changed (its sources, tools and the framework's classes), staged into the
/// ART root. True when it was built.
fn services(arch: &str, verbose: bool) -> Result<bool> {
    let wt = util::repo_root();
    let arch = farm::stage_arch(farm::stage("framework")?, arch);
    let started = Instant::now();
    let fw = wt.join("out/framework/framework-classes.jar");
    if !fw.is_file() {
        return Err(Error::msg(
            "out/framework/framework-classes.jar is missing; run `cargo xtask fetch-guest \
             --stage framework-java` (or stage-dev)",
        ));
    }
    let mut inputs = Vec::new();
    walk(&wt.join("java/services/src"), &mut inputs)?;
    walk(&wt.join("java/services/tools"), &mut inputs)?;
    inputs.push(wt.join("java/services/build.py"));
    // The WebView provider (ADR 0116), built the same way.
    walk(&wt.join("java/webkit/src"), &mut inputs)?;
    inputs.push(wt.join("java/webkit/build.py"));
    inputs.extend(
        fs::read_dir(wt.join("out/framework"))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().ends_with("-classes.jar")),
    );
    inputs.sort();
    let mut h = String::new();
    for p in &inputs {
        h.push_str(&format!(
            "{} {}\n",
            p.strip_prefix(&wt).unwrap_or(p).display(),
            util::sha256_file(p)?
        ));
    }
    let digest = util::hex(&Sha256::digest(h.as_bytes()));
    let out = wt.join("out/services");
    let stamp = out.join("inputs.sha256");
    let jar = out.join("andruna-services.jar");
    let root = art_root(&wt, arch);
    let staged = root.join("framework/andruna-services.jar");
    if jar.is_file() && fs::read_to_string(&stamp).is_ok_and(|s| s.trim() == digest) {
        if root.join("framework").is_dir() {
            sync_file(&jar, &staged)?;
            let webkit = wt.join("out/webkit/andruna-webkit.jar");
            if webkit.is_file() {
                sync_file(&webkit, &root.join("framework/andruna-webkit.jar"))?;
            }
        }
        if verbose {
            println!(
                "guest-dev services: up to date ({} inputs hashed in {})",
                inputs.len(),
                secs(started.elapsed())
            );
        }
        return Ok(false);
    }
    let _ = fs::remove_file(&stamp);
    seed_build_tools(&wt)?;
    let mut c = python();
    c.arg(wt.join("java/services/build.py")).current_dir(&wt);
    if root.join("framework").is_dir() {
        c.arg("--stage").arg(&root);
    }
    util::run(&mut c)?;
    let mut c = python();
    c.arg(wt.join("java/webkit/build.py")).current_dir(&wt);
    if root.join("framework").is_dir() {
        c.arg("--stage").arg(&root);
    }
    util::run(&mut c)?;
    fs::write(&stamp, &digest)?;
    println!("guest-dev services: built in {}", secs(started.elapsed()));
    Ok(true)
}

// ---------------------------------------------------------------------------
// stage-dev

/// The farm stages the headless, window and app-sweep tests use (ANGLE:
/// with the guest GLES libraries staged, app processes need an EGL
/// display; the sysd tests copy it beside andruna-app).
const TEST_STAGES: &[&str] = &[
    "art",
    "boot-image",
    "input",
    "framework",
    "hwui",
    "gles",
    "angle",
];

pub fn stage_dev(o: &StageOptions) -> Result<()> {
    let wt = util::repo_root();
    let arch = if o.arch == "arm64" { "arm64" } else { "x64" };
    let started = Instant::now();
    let mut records = local_records(&wt);
    if o.drop_local {
        for (p, v) in &records {
            let name = format!(
                "{}-{}",
                v["stage"].as_str().unwrap_or(""),
                v["arch"].as_str().unwrap_or("")
            );
            util::remove_dir_all_if_exists(&local_dir(&wt).join(name))?;
            fs::remove_file(p)?;
        }
        println!(
            "stage-dev: dropped {} local override records",
            records.len()
        );
        records.clear();
    }
    let local: Vec<String> = records
        .iter()
        .filter_map(|(_, v)| v["stage"].as_str().map(str::to_string))
        .collect();

    // 1. Farm outputs, without the stages built locally (their
    //    dependencies still come from the farm).
    if !o.no_fetch {
        let wanted: Vec<&str> = TEST_STAGES
            .iter()
            .copied()
            .filter(|s| !local.iter().any(|l| l == s))
            .collect();
        let mut extra: Vec<String> = Vec::new();
        for l in &local {
            if let Ok(s) = farm::stage(l) {
                for (d, _) in dep_legs(s, arch)? {
                    if !wanted.contains(&d.name) && !local.iter().any(|l| l == d.name) {
                        extra.push(d.name.to_string());
                    }
                }
            }
        }
        let mut all: Vec<&str> = wanted;
        all.extend(extra.iter().map(String::as_str));
        all.sort();
        all.dedup();
        fetch_stages(&all, arch)?;
    }

    // 2. Local overrides on top, oldest first.
    for (_, v) in &records {
        let name = format!(
            "{}-{}",
            v["stage"].as_str().unwrap_or(""),
            v["arch"].as_str().unwrap_or("")
        );
        let saved = local_dir(&wt).join(&name);
        let mut restored = 0;
        for f in v["files"].as_array().into_iter().flatten() {
            let Some(rel) = f["path"].as_str() else {
                continue;
            };
            if sync_file(&saved.join(rel), &wt.join(rel))? {
                restored += 1;
            }
        }
        if restored > 0 {
            println!("stage-dev: {name}: {restored} local files put back over the farm's");
        }
    }
    // The framework-java jars into the ART root, always: the framework
    // stage stages the jars of the framework-java it was built with, which
    // are not this checkout's when that stage came from another key (the
    // merge base's outputs while HEAD's are not built yet, or a framework
    // stage built locally). When the framework stage itself is local, it
    // was not fetched, and a fetched art stage may have replaced the ART
    // root without its `framework` directory: the jars go back too.
    let root = art_root(&wt, arch);
    let framework_local = local.iter().any(|l| l == "framework");
    if framework_local {
        fs::create_dir_all(root.join("framework"))?;
    }
    if root.join("framework").is_dir() && wt.join("out/framework").is_dir() {
        for e in fs::read_dir(wt.join("out/framework"))?.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let staged = [
                "framework.jar",
                "framework-location.jar",
                "framework-telecom.jar",
                "framework-connectivity-t.jar",
                "framework-res.apk",
                "org.apache.http.legacy.jar",
            ];
            if staged.contains(&n.as_str()) {
                sync_file(&e.path(), &root.join("framework").join(&n))?;
            }
        }
    }

    // 3. andruna-services.jar.
    if o.services {
        services(arch, true)?;
    }

    // 4. The framework boot image extension.
    let ext_dir = root.join("framework").join(farm::isa(arch));
    let ext = ext_dir.join("boot-framework.art");
    // The extension's directory stays (the framework stage does not bring
    // it): andruna-app in an AppContainer cannot create it in the ART root.
    if root.join("framework").is_dir() {
        fs::create_dir_all(&ext_dir)?;
    }
    let newest_jar = fs::read_dir(root.join("framework"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("framework"))
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max();
    if let (Ok(md), Some(j)) = (fs::metadata(&ext), newest_jar)
        && md.modified().is_ok_and(|m| m < j)
    {
        drop_boot_ext(&wt, arch)?;
    }
    if o.boot_ext && !ext.is_file() {
        let app = app_exe(&wt).ok_or_else(|| {
            Error::msg(
                "--boot-ext needs andruna-app.exe (ANDRUNA_APP_EXE, or cargo build --release --target <arch>-pc-windows-gnullvm \
                 -p andruna-app)",
            )
        })?;
        let t = Instant::now();
        util::run(
            Command::new(&app)
                .arg("--art-root")
                .arg(&root)
                .args(["--framework", "--compile-boot"]),
        )?;
        println!(
            "stage-dev: framework boot image extension compiled in {}",
            secs(t.elapsed())
        );
    }

    // 5. What is where.
    println!("\nstage-dev ({arch}), {}:", secs(started.elapsed()));
    for s in TEST_STAGES.iter().chain(&["framework-java"]) {
        let st = farm::stage(s)?;
        let a = farm::stage_arch(st, arch);
        let farm_part = match manifest(&wt, s, a) {
            Some(m) => format!(
                "farm run {} (built at {})",
                m.run_id,
                &m.commit[..12.min(m.commit.len())]
            ),
            None => "missing".into(),
        };
        let local_part = records
            .iter()
            .find(|(_, v)| v["stage"].as_str() == Some(*s))
            .map(|(_, v)| {
                format!(
                    "; LOCAL: {} files from guest-dev at {}",
                    v["files"].as_array().map_or(0, Vec::len),
                    v["head"].as_str().unwrap_or("?")
                )
            })
            .unwrap_or_default();
        println!("  {s:<15} {farm_part}{local_part}");
    }
    let services = root.join("framework/andruna-services.jar");
    println!(
        "  {:<15} {}",
        "services",
        if services.is_file() {
            "LOCAL (java/services/build.py)"
        } else {
            "missing"
        }
    );
    println!(
        "  {:<15} {}",
        "boot-ext",
        if ext.is_file() {
            "compiled (framework AOT)"
        } else {
            "absent: the framework runs from its jars with the JIT"
        }
    );
    Ok(())
}

fn app_exe(wt: &Path) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ANDRUNA_APP_EXE") {
        return Some(PathBuf::from(p));
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| wt.join("target"));
    // The gnullvm build first (the product's toolchain), then the host
    // default target.
    let gnullvm = target.join(crate::build_cmd::Arch::host().rust_target());
    [
        gnullvm.join("release"),
        target.join("release"),
        gnullvm.join("debug"),
        target.join("debug"),
    ]
    .iter()
    .map(|p| p.join("andruna-app.exe"))
    .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = util::repo_root().join("scratch").join(name);
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_cmake_stage_has_farm_steps() {
        for n in ["framework", "hwui", "binder", "input", "art", "tests"] {
            assert!(farm::stage(n).is_ok());
            assert!(steps(n).is_some());
        }
        assert!(steps("java").is_none());
    }

    #[test]
    fn sync_keeps_unchanged_files_untouched() {
        let d = scratch("guest-dev-sync");
        let (src, dst) = (d.join("src"), d.join("dst"));
        fs::create_dir_all(src.join("g/sub")).unwrap();
        fs::write(src.join("g/a.cmake"), "a").unwrap();
        fs::write(src.join("g/sub/b.cpp"), "b").unwrap();
        let mut s = Synced::default();
        sync_path(&src, &dst, "g", &mut s).unwrap();
        assert_eq!(s.written.len(), 2);
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::OpenOptions::new()
            .write(true)
            .open(dst.join("g/a.cmake"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        // b changes, a does not, c is new, d goes away.
        fs::write(src.join("g/sub/b.cpp"), "b2").unwrap();
        fs::write(src.join("g/c.h"), "c").unwrap();
        fs::write(dst.join("g/d.h"), "d").unwrap();
        let mut s = Synced::default();
        sync_path(&src, &dst, "g", &mut s).unwrap();
        s.written.sort();
        assert_eq!(s.written, ["g/c.h", "g/sub/b.cpp"]);
        assert_eq!(s.removed, ["g/d.h"]);
        let t = fs::metadata(dst.join("g/a.cmake"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(t, old);
        let t = fs::metadata(dst.join("g/sub/b.cpp"))
            .unwrap()
            .modified()
            .unwrap();
        assert!(t > old);
        assert_eq!(fs::read_to_string(dst.join("g/sub/b.cpp")).unwrap(), "b2");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_missing_source_file_removes_the_copy() {
        let d = scratch("guest-dev-sync-file");
        fs::create_dir_all(d.join("dst/x")).unwrap();
        fs::write(d.join("dst/x/f.py"), "f").unwrap();
        let mut s = Synced::default();
        sync_path(&d.join("src"), &d.join("dst"), "x/f.py", &mut s).unwrap();
        assert_eq!(s.removed, ["x/f.py"]);
        assert!(!d.join("dst/x/f.py").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn framework_jars_are_recognized() {
        assert!(framework_jar(
            "out/guest/x64/art-root/framework/framework.jar"
        ));
        assert!(framework_jar(
            "out/guest/x64/art-root/framework/framework-res.apk"
        ));
        assert!(!framework_jar("out/guest/x64/art-root/lib64/libhwui.so"));
    }
}
