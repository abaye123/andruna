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

#[path = "../../tests/common/contained.rs"]
mod contained;
#[path = "../../tests/common/ole.rs"]
mod sys;

use std::io::{BufRead, BufReader};
use std::time::Duration;

use contained::{Child, Pkg};

enum Any {
    Contained(Child),
    Medium(std::process::Child, std::sync::mpsc::Receiver<String>),
}

impl Any {
    fn start(pkg: &Pkg, contained: bool, args: &[&str]) -> Self {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        if contained {
            return Self::Contained(pkg.start(&args, &[]));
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
