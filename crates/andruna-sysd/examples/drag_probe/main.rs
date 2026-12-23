//! What Windows' drag and drop does between processes, measured for
//! ADR 0241 (files and text dragged onto an Android app's window).
//!
//! ```text
//! cargo run -p andruna-sysd --example drag_probe
//! ```
//!
//! The launcher starts a drop target (a window under the mouse pointer) and
//! a drag source, each at medium integrity or in an AppContainer, and
//! prints what the target sees: the formats, a file's name, and the
//! security token of the process that drags (`CoImpersonateClient` during
//! `DragEnter`). It also prints the window events of the drag. Nothing
//! moves the mouse or presses a button: the source is an `IDropSource` that
//! drops by itself after a moment, on a desktop of its own.

#[path = "../../tests/common/ole.rs"]
mod sys;

use std::io::{BufRead, BufReader};
use std::os::windows::io::AsHandle;
use std::path::PathBuf;
use std::time::Duration;

use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Capability, ContainedProcess, Launch, Salt};

struct Child {
    process: ContainedProcess,
    lines: std::sync::mpsc::Receiver<String>,
}

struct Pkg {
    root: PathBuf,
    name: String,
    salt: Salt,
    sandbox: appcontainer::Sandbox,
    exe: PathBuf,
}

impl Pkg {
    fn new() -> Self {
        let root = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("drag-probe-{}", std::process::id()));
        let install = root.join("install");
        std::fs::create_dir_all(&install).unwrap();
        let exe = install.join("drag_probe.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        appcontainer::grant_runtime(&install).unwrap();
        let name = format!("org.andruna.dragprobe.p{}", std::process::id());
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

    fn start(&self, args: &[String]) -> Child {
        let data = appcontainer::data_dir(&Layout::new(self.root.clone()), &self.name);
        let temp = data.join("tmp");
        std::fs::create_dir_all(&temp).unwrap();
        let env = appcontainer::container_environment(&temp);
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

enum Any {
    Contained(Child),
    Medium(std::process::Child, std::sync::mpsc::Receiver<String>),
}

impl Any {
    fn start(pkg: &Pkg, contained: bool, args: &[&str]) -> Self {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        if contained {
            return Self::Contained(pkg.start(&args));
        }
        let mut c = std::process::Command::new(std::env::current_exe().unwrap())
            .args(&args)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = c.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                println!("    [medium] {l}");
                let _ = tx.send(l);
            }
        });
        Self::Medium(c, rx)
    }

    fn wait_line(&self, what: &str) -> bool {
        let rx = match self {
            Self::Contained(c) => &c.lines,
            Self::Medium(_, r) => r,
        };
        while let Ok(l) = rx.recv_timeout(Duration::from_secs(10)) {
            if l.contains(what) {
                return true;
            }
        }
        false
    }

    fn end(self) {
        match self {
            Self::Contained(c) => c.process.kill(),
            Self::Medium(mut c, _) => {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("target") => return sys::target(),
        Some("source") => return sys::source(sys::Data::files(&[&args[1]])),
        _ => {}
    }
    sys::make_desktop();
    let pkg = Pkg::new();
    // A file the contained source may not read.
    let file = std::env::current_exe().unwrap();
    let file = file.to_str().unwrap();
    for (source, target) in [(false, false), (true, false), (false, true)] {
        let word = |c| if c { "AppContainer" } else { "medium" };
        println!("== {} source, {} target", word(source), word(target));
        let t = Any::start(&pkg, target, &["target"]);
        if !t.wait_line("ready") {
            println!("  the target did not start");
            continue;
        }
        let events = sys::Events::start();
        let s = Any::start(&pkg, source, &["source", file]);
        s.wait_line("done");
        std::thread::sleep(Duration::from_millis(300));
        for e in events.finish() {
            println!("  event {e}");
        }
        s.end();
        t.end();
    }
}
