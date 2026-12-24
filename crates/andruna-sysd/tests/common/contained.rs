//! This executable in an AppContainer of its own, for tests of ADR 0241 and
//! `examples/drag_probe`.
#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::os::windows::io::AsHandle;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, ContainedProcess, Launch, Salt};

/// A process in the container and its output.
pub struct Child {
    pub process: ContainedProcess,
    pub lines: std::sync::mpsc::Receiver<String>,
}

/// An installed container with a copy of this executable.
pub struct Pkg {
    root: PathBuf,
    name: String,
    salt: Salt,
    sandbox: appcontainer::Sandbox,
    exe: PathBuf,
}

impl Pkg {
    pub fn new() -> Self {
        // A process may have several.
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let root = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("drag-probe-{id}"));
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let exe = install.join("drag_probe.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        appcontainer::grant_runtime(&install).unwrap();
        let name = format!("org.andruna.dragprobe.p{}", id.replace('-', "n"));
        let salt = Salt::generate().unwrap();
        let sandbox = appcontainer::install(&Layout::new(root.clone()), &name, &salt).unwrap();
        Self {
            root,
            name,
            salt,
            sandbox,
            exe,
        }
    }

    /// Runs the copy with `args`, and `vars` (`NAME=value`) in its
    /// environment.
    pub fn start(&self, args: &[String], vars: &[String]) -> Child {
        let data = appcontainer::data_dir(&Layout::new(self.root.clone()), &self.name);
        let temp = data.join("tmp");
        std::fs::create_dir_all(&temp).unwrap();
        let mut env = appcontainer::container_environment(&temp);
        env.extend_from_slice(vars);
        let (in_r, _in_w) = std::io::pipe().unwrap();
        let (out_r, out_w) = std::io::pipe().unwrap();
        let process = appcontainer::launch(&Launch {
            sandbox: &self.sandbox,
            capabilities: &[Capability::Runtime],
            exe: &self.exe,
            args,
            stdio: [
                Some(in_r.as_handle()),
                Some(out_w.as_handle()),
                Some(out_w.as_handle()),
            ],
            inherit: &[],
            job: None,
            environment: Some(&env),
            handle_env: None,
            current_dir: Some(&data),
            suspended: false,
            less_privileged: None,
        })
        .unwrap();
        drop(out_w);
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out_r).lines().map_while(Result::ok) {
                println!("    [contained] {l}");
                let _ = tx.send(l);
            }
        });
        Child { process, lines }
    }
}

impl Drop for Pkg {
    fn drop(&mut self) {
        let _ = appcontainer::uninstall(&Layout::new(self.root.clone()), &self.name, &self.salt);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
