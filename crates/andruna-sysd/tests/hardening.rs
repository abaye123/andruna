//! The job of a package (task T10 of the app-owned window plan, ADR
//! 0172) on real processes: a process started through
//! `hardening::job::launch`, the launch `apps::start_host` uses when
//! package jobs are on, runs in a job of its package with exactly the UI
//! limits of `hardening::job::limits`, nested in the supervisor's
//! kill-on-close job; two packages get two jobs; the package's processes
//! end with the supervisor's job.
//!
//! The processes are `cmd.exe` in each package's AppContainer, kept
//! waiting on a standard input pipe this test holds.

use std::os::windows::io::AsHandle;
use std::path::PathBuf;
use std::time::Duration;

use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, ContainedProcess, Launch, Salt, Sandbox};
use andruna_sysd::hardening::job::{self, OuterJob, PackageJob};

/// A test package with its own profile, removed on drop.
struct Pkg {
    layout: Layout,
    name: String,
    salt: Salt,
    sb: Sandbox,
}

impl Pkg {
    fn install(test: &str) -> Pkg {
        let name = format!("org.andruna.test.{test}.p{}", std::process::id());
        let root = appcontainer::ledger::test_data_dir(&format!("hj-{test}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let layout = Layout::new(root);
        let salt = Salt::generate().unwrap();
        let sb = appcontainer::install(&layout, &name, &salt).unwrap();
        Pkg {
            layout,
            name,
            salt,
            sb,
        }
    }
}

impl Drop for Pkg {
    fn drop(&mut self) {
        let _ = appcontainer::uninstall(&self.layout, &self.name, &self.salt);
        let _ = std::fs::remove_dir_all(&self.layout.root);
    }
}

/// The input the process waits on and its output (kept, never read: cmd
/// writes little).
type Pipes = (std::io::PipeWriter, std::io::PipeReader);

fn cmd_exe() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe")
}

/// A waiting `cmd.exe` of `pkg`, started as `start_host` starts an app
/// with package jobs on, in `outer`. It waits until the returned writer
/// closes.
fn start(pkg: &Pkg, outer: &OuterJob) -> (ContainedProcess, PackageJob, Pipes) {
    let (stdin_r, stdin_w) = std::io::pipe().unwrap();
    let (out_r, out_w) = std::io::pipe().unwrap();
    let data = appcontainer::data_dir(&pkg.layout, &pkg.name);
    let temp = data.join("tmp");
    std::fs::create_dir_all(&temp).unwrap();
    let env = appcontainer::container_environment(&temp);
    let exe = cmd_exe();
    let args = vec!["/k".to_string()];
    let (p, j) = job::launch(&Launch {
        sandbox: &pkg.sb,
        capabilities: &[],
        exe: &exe,
        args: &args,
        stdio: [
            Some(stdin_r.as_handle()),
            Some(out_w.as_handle()),
            Some(out_w.as_handle()),
        ],
        inherit: &[],
        job: Some(outer.handle()),
        environment: Some(&env),
        handle_env: None,
        current_dir: Some(&data),
        // As start_host: suspended, resumed by the caller.
        suspended: true,
        less_privileged: None,
    })
    .unwrap();
    p.resume().unwrap();
    (p, j, (stdin_w, out_r))
}

#[test]
fn a_launched_process_is_in_its_package_job_with_exactly_the_limits() {
    let pkg = Pkg::install("limits");
    let outer = OuterJob::new().unwrap();
    let (p, j, stdin) = start(&pkg, &outer);
    assert_eq!(j.ui_limits().unwrap(), job::limits());
    assert!(j.contains(p.process()).unwrap());
    assert!(j.pids().unwrap().contains(&p.pid));
    // Nested in the supervisor's job.
    assert!(job::process_in_job(outer.handle(), p.process()).unwrap());
    // Still running: it waits for its input.
    assert_eq!(p.wait(Duration::from_millis(200)).unwrap(), None);
    drop(stdin);
    p.kill();
}

#[test]
fn two_packages_get_two_jobs() {
    let a = Pkg::install("joba");
    let b = Pkg::install("jobb");
    let outer = OuterJob::new().unwrap();
    let (pa, ja, sa) = start(&a, &outer);
    let (pb, jb, sb) = start(&b, &outer);
    assert!(ja.contains(pa.process()).unwrap());
    assert!(jb.contains(pb.process()).unwrap());
    assert!(!ja.contains(pb.process()).unwrap());
    assert!(!jb.contains(pa.process()).unwrap());
    assert!(ja.pids().unwrap().contains(&pa.pid));
    assert!(!ja.pids().unwrap().contains(&pb.pid));
    assert!(jb.pids().unwrap().contains(&pb.pid));
    drop((sa, sb));
    pa.kill();
    pb.kill();
}

#[test]
fn the_package_job_ends_with_the_supervisor_job() {
    let pkg = Pkg::install("ends");
    let outer = OuterJob::new().unwrap();
    let (p, j, _stdin) = start(&pkg, &outer);
    assert_eq!(p.wait(Duration::from_millis(200)).unwrap(), None);
    // sysd's handle of its kill-on-close job closes (sysd exits).
    drop(outer);
    let code = p.wait(Duration::from_secs(30)).unwrap();
    assert!(
        code.is_some(),
        "the app process outlived the supervisor's job"
    );
    assert!(j.pids().unwrap().is_empty());
}

#[test]
fn a_process_without_package_jobs_stays_in_the_supervisor_job_only() {
    let pkg = Pkg::install("plain");
    let outer = OuterJob::new().unwrap();
    let other = PackageJob::new().unwrap();
    let data = appcontainer::data_dir(&pkg.layout, &pkg.name);
    let (stdin_r, stdin_w) = std::io::pipe().unwrap();
    let exe = cmd_exe();
    let args = vec!["/k".to_string()];
    let p = appcontainer::launch(&Launch {
        sandbox: &pkg.sb,
        capabilities: &[],
        exe: &exe,
        args: &args,
        stdio: [Some(stdin_r.as_handle()), None, None],
        inherit: &[],
        job: Some(outer.handle()),
        environment: None,
        handle_env: None,
        current_dir: Some(&data),
        suspended: false,
        less_privileged: None,
    })
    .unwrap();
    assert!(job::process_in_job(outer.handle(), p.process()).unwrap());
    assert!(!other.contains(p.process()).unwrap());
    drop(stdin_w);
    p.kill();
}

/// The window watcher's thread starts, hooks window events and sweeps;
/// a window handle that is not the app's is refused as its task window.
/// Needs a desktop:
/// `cargo test -p andruna-sysd --test hardening -- --ignored the_watcher_runs`
#[test]
#[ignore = "needs an interactive desktop"]
fn the_watcher_runs() {
    use andruna_sysd::hardening::Hardening;
    use andruna_sysd::hardening::watcher::Watcher;
    let w = Watcher::start(Some(Duration::from_millis(20))).unwrap();
    w.watch("org.andruna.test.watcher", std::process::id(), None);
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while w.sweeps() < 3 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(w.sweeps() >= 3);
    drop(w);

    let h = Hardening::start(std::sync::Arc::new(|_: &str| {})).unwrap();
    h.app_started(
        "org.andruna.test.watcher",
        std::process::id(),
        None,
        Default::default(),
    );
    // Not a window at all.
    let me = std::process::id();
    assert!(h.window_created(me, 1, 0x1234).is_err());
    // Not started.
    assert!(h.window_created(me ^ 0x4000_0000, 1, 0x1234).is_err());
    assert_eq!(h.indicator("org.andruna.test.watcher"), None);
    h.app_exited(me);
}
