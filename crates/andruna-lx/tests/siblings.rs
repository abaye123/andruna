//! The processes of one app reach each other (`andruna_lx::sibling`,
//! ADR 0262), on real processes: this test binary runs itself again as the
//! others. No AppContainer: the scope of each test keeps its processes
//! apart (crates/andruna-sysd/tests/appcontainer.rs has the container).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use andruna_lx::UserBuf;
use andruna_lx::errno::Errno;
use andruna_lx::linux::fcntl::{AT_FDCWD, O_RDONLY};
use andruna_lx::linux::signal::*;
use andruna_lx::signal::{ExitStatus, decode_exit_code};
use andruna_lx::{fs, process, sibling, signal};

const VAR: &str = "ANDRUNA_TEST_SIBLING";

static GOT: AtomicI32 = AtomicI32::new(0);
static FROM: AtomicI32 = AtomicI32::new(0);

fn note(sig: i32, info: *mut SigInfo) {
    // SAFETY: lx passes a live siginfo.
    FROM.store(unsafe { (*info).fields[0] } as i32, Ordering::SeqCst);
    GOT.store(sig, Ordering::SeqCst);
}

#[cfg(target_arch = "x86_64")]
extern "sysv64" fn on_signal(sig: i32, info: *mut SigInfo, _: *mut core::ffi::c_void) {
    note(sig, info)
}
#[cfg(target_arch = "aarch64")]
extern "C" fn on_signal(sig: i32, info: *mut SigInfo, _: *mut core::ffi::c_void) {
    note(sig, info)
}

/// What the other processes run: says that it joined, then does what the
/// lines of its input say.
#[test]
fn child() {
    let Ok(scope) = std::env::var(VAR) else {
        return;
    };
    signal::install_handler();
    process::set_program(
        std::path::Path::new("app_process64"),
        &["org.example:remote".to_string()],
    );
    sibling::join(&scope).unwrap();
    // As the runtime does: the name is written over the arguments, after
    // the last call that could tell the others.
    let args: &'static mut [u8] = Box::leak(b"<pre-initialized>\0\0\0".to_vec().into_boxed_slice());
    let start = args.as_ptr() as u64;
    let end = start + args.len() as u64;
    process::set_arg_area(process::ArgArea {
        start,
        arg_end: end,
        env_end: end,
    });
    args.fill(0);
    args[..18].copy_from_slice(b"org.example:remote");
    println!("\n#joined");
    let handler = KernelSigaction {
        handler: on_signal as *const () as u64,
        flags: SA_SIGINFO,
        restorer: 0,
        mask: 0,
    };
    for line in std::io::stdin().lines() {
        match line.unwrap().as_str() {
            "handle" => {
                signal::sigaction(SIGUSR1, Some(handler), 8).unwrap();
                println!("\n#ok");
            }
            "wait" => {
                let end = Instant::now() + Duration::from_secs(20);
                while GOT.load(Ordering::SeqCst) == 0 && Instant::now() < end {
                    signal::deliver_pending();
                    std::thread::sleep(Duration::from_millis(1));
                }
                println!(
                    "\n#got {} {}",
                    GOT.load(Ordering::SeqCst),
                    FROM.load(Ordering::SeqCst)
                );
            }
            // The default action is taken when a guest thread leaves a call.
            "sleep" => loop {
                signal::deliver_pending();
                std::thread::sleep(Duration::from_millis(1));
            },
            "exit" => std::process::exit(7),
            other => panic!("unknown line {other}"),
        }
    }
    std::process::exit(8);
}

struct Other {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Other {
    fn start(scope: &str) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child", "--nocapture", "--test-threads=1"])
            .env(VAR, scope)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut o = Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        };
        assert_eq!(o.line(), "joined");
        o
    }

    /// Its next answer (the lines of the test harness have no `#`).
    fn line(&mut self) -> String {
        loop {
            let mut l = String::new();
            let n = self.output.read_line(&mut l).unwrap();
            assert!(n > 0, "the other process ended: {:?}", self.child.wait());
            if let Some(l) = l.strip_prefix('#') {
                return l.trim_end().to_string();
            }
        }
    }

    fn say(&mut self, line: &str) {
        writeln!(self.input, "{line}").unwrap();
    }

    fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    fn end(mut self) -> u32 {
        self.child.wait().unwrap().code().unwrap() as u32
    }
}

fn scope() -> String {
    format!("org.example.siblings-{}", std::process::id())
}

fn read(path: &str) -> Result<Vec<u8>, Errno> {
    let fd = fs::openat(AT_FDCWD, path.as_bytes(), O_RDONLY, 0)?;
    let mut all = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = fs::read(fd, UserBuf::from_mut(&mut buf))?;
        if n == 0 {
            break;
        }
        all.extend_from_slice(&buf[..n]);
    }
    fs::close(fd)?;
    Ok(all)
}

/// One test, because the process joins one scope once.
#[test]
fn the_processes_of_an_app_reach_each_other() {
    let me = process::getpid();
    // Before it joined, and with nobody else there.
    assert_eq!(signal::kill(4, 0, None), Err(Errno::ESRCH));
    assert!(sibling::views().is_empty());
    let mut elsewhere = Other::start(&format!("{}-other", scope()));
    let start = Instant::now();
    sibling::join(&scope()).unwrap();
    eprintln!("join took {:?}", start.elapsed());
    sibling::join(&scope()).unwrap();
    assert!(sibling::views().is_empty(), "alone");

    let mut a = Other::start(&scope());
    let b = Other::start(&scope());
    let mut pids: Vec<i32> = sibling::views().iter().map(|v| v.pid as i32).collect();
    pids.sort_unstable();
    let mut want = vec![a.pid(), b.pid()];
    want.sort_unstable();
    assert_eq!(pids, want, "both, and nobody of another app");

    // /proc.
    let of = |pid: i32, f: &str| read(&format!("/proc/{pid}/{f}"));
    assert_eq!(of(a.pid(), "cmdline").unwrap(), b"org.example:remote\0\0");
    let status = String::from_utf8(of(a.pid(), "status").unwrap()).unwrap();
    assert!(
        status.contains(&format!("\nPid:\t{}\n", a.pid())),
        "{status}"
    );
    assert!(
        status.contains(&format!("\nUid:\t{}\t", process::uid())),
        "{status}"
    );
    assert_eq!(of(a.pid(), "maps"), Err(Errno::EACCES));
    assert_eq!(of(a.pid(), "nothing"), Err(Errno::ENOENT));
    assert_eq!(of(elsewhere.pid(), "cmdline"), Err(Errno::ENOENT));

    // Signals: only to the one that is meant, with the sender's pid.
    assert_eq!(signal::kill(a.pid(), 0, None), Ok(()));
    assert_eq!(signal::kill(elsewhere.pid(), 0, None), Err(Errno::ESRCH));
    assert_eq!(
        signal::kill(elsewhere.pid(), SIGKILL, None),
        Err(Errno::ESRCH)
    );
    a.say("handle");
    assert_eq!(a.line(), "ok");
    signal::kill(a.pid(), SIGUSR1, None).unwrap();
    a.say("wait");
    assert_eq!(a.line(), format!("got {SIGUSR1} {me}"));

    // The default action, and the end of one leaves the other.
    a.say("sleep");
    signal::kill(a.pid(), SIGTERM, None).unwrap();
    let a_pid = a.pid();
    let code = a.end();
    assert_eq!(
        decode_exit_code(code),
        ExitStatus::Signaled {
            sig: SIGTERM,
            core: false
        }
    );
    assert_eq!(signal::kill(a_pid, 0, None), Err(Errno::ESRCH));
    assert_eq!(of(a_pid, "cmdline"), Err(Errno::ENOENT));
    assert_eq!(signal::kill(b.pid(), 0, None), Ok(()));

    // SIGKILL ends one that does nothing at all.
    let b_pid = b.pid();
    signal::kill(b_pid, SIGKILL, None).unwrap();
    assert_eq!(
        decode_exit_code(b.end()),
        ExitStatus::Signaled {
            sig: SIGKILL,
            core: false
        }
    );
    assert_eq!(signal::kill(b_pid, SIGKILL, None), Err(Errno::ESRCH));
    assert!(sibling::views().is_empty(), "alone again");

    // Many, one after the other: slots of ended processes are used again.
    let mut last = Other::start(&scope());
    assert_eq!(sibling::views().len(), 1);
    last.say("exit");
    assert_eq!(last.end(), 7);
    elsewhere.say("exit");
    assert_eq!(elsewhere.end(), 7);
}
