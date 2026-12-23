//! The processes of one app reach each other from inside their AppContainer
//! (`andruna_lx::sibling`, ADR 0262), and those of another app do not. This
//! executable runs itself in the containers; no guest is needed.

#![cfg(windows)]

use std::time::{Duration, Instant};

use andruna_lx::errno::Errno;
use andruna_lx::linux::signal::{SIGCONT, SIGKILL, SIGTERM};
use andruna_lx::signal::{self, ExitStatus, decode_exit_code};
use andruna_lx::{process, sibling};

#[path = "common/contained.rs"]
mod contained;

const VAR: &str = "ANDRUNA_TEST_SIBLING_ROLE";
const WAIT: Duration = Duration::from_secs(30);
/// The same in both containers: the names are the container's own.
const SCOPE: &str = "org.example.same";

fn say(line: &str) {
    println!("\n#{line}");
}

/// What runs in a container.
#[test]
fn contained_role() {
    let Ok(role) = std::env::var(VAR) else {
        return;
    };
    signal::install_handler();
    sibling::join(SCOPE).unwrap();
    say(&format!("joined {}", process::getpid()));
    match role.split_once(' ') {
        // Waits for its end, leaving system calls all the time.
        None => {
            let end = Instant::now() + WAIT;
            while Instant::now() < end {
                signal::deliver_pending();
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Some(("ends", pids)) => {
            let pids: Vec<i32> = pids.split(' ').map(|p| p.parse().unwrap()).collect();
            let mut seen: Vec<i32> = sibling::views().iter().map(|v| v.pid as i32).collect();
            seen.sort_unstable();
            say(&format!("sees {seen:?}"));
            // Resumes a stopped process: Windows must let it.
            say(&format!("cont {:?}", signal::kill(pids[0], SIGCONT, None)));
            say(&format!("term {:?}", signal::kill(pids[0], SIGTERM, None)));
            say(&format!("kill {:?}", signal::kill(pids[1], SIGKILL, None)));
            say(&format!("other {:?}", signal::kill(pids[2], SIGKILL, None)));
        }
        Some(other) => panic!("unknown role {other:?}"),
    }
}

fn start(p: &contained::Pkg, role: &str) -> (contained::Child, i32) {
    let args = ["--exact", "contained_role", "--nocapture"].map(str::to_string);
    let c = p.start(&args, &[format!("{VAR}={role}")]);
    let pid = line(&c, "joined ").parse().unwrap();
    (c, pid)
}

/// The rest of its next line that starts with `what`.
fn line(c: &contained::Child, what: &str) -> String {
    let mut all = Vec::new();
    loop {
        match c.lines.recv_timeout(WAIT) {
            Ok(l) => {
                if let Some(r) = l
                    .trim_end()
                    .strip_prefix('#')
                    .and_then(|l| l.strip_prefix(what))
                {
                    return r.to_string();
                }
                all.push(l);
            }
            Err(e) => panic!("no `{what}`: {e}; it said {all:#?}"),
        }
    }
}

#[test]
fn siblings_in_a_container_reach_each_other_and_nobody_else() {
    let (ours, others) = (contained::Pkg::new(), contained::Pkg::new());
    let (a, a_pid) = start(&ours, "waits");
    let (b, b_pid) = start(&ours, "waits");
    let (c, c_pid) = start(&others, "waits");
    let (d, _) = start(&ours, &format!("ends {a_pid} {b_pid} {c_pid}"));
    let mut want = [a_pid, b_pid];
    want.sort_unstable();
    assert_eq!(line(&d, "sees "), format!("{want:?}"));
    assert_eq!(line(&d, "cont "), "Ok(())");
    assert_eq!(line(&d, "term "), "Ok(())");
    assert_eq!(line(&d, "kill "), "Ok(())");
    let refused: Result<(), Errno> = Err(Errno::ESRCH);
    assert_eq!(line(&d, "other "), format!("{refused:?}"));
    for (p, sig) in [(&a, SIGTERM), (&b, SIGKILL)] {
        let code = p.process.wait(WAIT).unwrap().expect("it ended");
        assert_eq!(
            decode_exit_code(code),
            ExitStatus::Signaled { sig, core: false }
        );
    }
    assert_eq!(c.process.wait(Duration::ZERO).unwrap(), None, "it goes on");
    c.process.kill();
}
