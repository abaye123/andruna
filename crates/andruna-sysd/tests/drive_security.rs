//! The background driver's pipe (ADR 0164) is a development tool, not a
//! product interface:
//!
//! - sysd started as the product starts it has no driver pipe; only
//!   `--drive` (or `ANDRUNA_DRIVE=1`) creates it;
//! - the pipe's DACL allows the user alone and denies every AppContainer;
//! - a process in an app's AppContainer cannot open it, and is not an
//!   allowed peer even if it had a handle.

use std::fs;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::Duration;

use andruna_ipc::drive::{self, Client as DriveClient};
use andruna_ipc::{Client, Endpoint, Error};
use andruna_sysd::Layout;
use andruna_sysd::appcontainer::{self, Launch, Salt};

const SYSD: &str = env!("CARGO_BIN_EXE_andruna-sysd");

struct Sysd {
    name: String,
    root: PathBuf,
    child: Child,
}

impl Sysd {
    fn start(test: &str, extra: &[&str], env: Option<&str>) -> Sysd {
        let name = format!("p{}-{test}", std::process::id());
        let root = std::env::temp_dir().join(format!("andruna-sysd-{name}"));
        let _ = fs::remove_dir_all(&root);
        let mut c = Command::new(SYSD);
        c.args(["--instance", &name, "--idle-timeout-ms", "60000", "--root"])
            .arg(&root)
            .args(extra);
        match env {
            Some(v) => c.env(drive::ENV, v),
            None => c.env_remove(drive::ENV),
        };
        let child = c.spawn().unwrap();
        let s = Sysd { name, root, child };
        // The main pipe answers once sysd started.
        Client::connect(&s.endpoint(), Duration::from_secs(20)).expect("sysd's pipe");
        s
    }

    fn endpoint(&self) -> Endpoint {
        Endpoint::for_current_user(&self.name).unwrap()
    }
}

impl Drop for Sysd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn no_driver(s: &Sysd) {
    match DriveClient::connect(&s.endpoint(), Duration::from_millis(500)) {
        Err(Error::NotRunning) => {}
        Ok(_) => panic!("a driver pipe without --drive"),
        Err(e) => panic!("unexpected {e}"),
    }
}

#[test]
fn off_by_default() {
    // As the product starts it, and with the variable at another value.
    no_driver(&Sysd::start("drive-off", &[], None));
    no_driver(&Sysd::start("drive-off0", &[], Some("0")));
    // Asked for: the flag or the variable.
    for (test, extra, env) in [
        ("drive-flag", &["--drive"][..], None),
        ("drive-env", &[][..], Some("1")),
    ] {
        let s = Sysd::start(test, extra, env);
        let mut c = DriveClient::connect(&s.endpoint(), Duration::from_secs(5)).expect("driver");
        let r = c.call(&["list"]).unwrap();
        assert!(r.ok, "{r:?}");
        let r = c.call(&["tap", "org.example.none", "1", "1"]).unwrap();
        assert!(!r.ok && r.text.contains("no task window"), "{r:?}");
    }
}

#[test]
fn only_the_user_and_no_app_container() {
    let s = Sysd::start("drive-acl", &["--drive"], None);
    let e = s.endpoint();
    let sid = e.user().to_string_sid();
    // SDDL writes some well-known accounts by alias: the built-in
    // Administrator (RID 500, the CI runner's account) is "LA".
    let user = if sid.starts_with("S-1-5-21-") && sid.ends_with("-500") {
        "LA".to_string()
    } else {
        sid
    };
    // sysd's main pipe answers before the driver's exists: wait for it.
    drop(DriveClient::connect(&e, Duration::from_secs(10)).expect("driver"));

    // The DACL as Windows has it: owner the user, deny ACEs for all
    // AppContainers first, then the user's own allow ACE and nothing else.
    // The pipe is busy for a moment after the connection above ended.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let sddl = loop {
        match drive::pipe_sddl(&e) {
            Err(x) if x.raw_os_error() == Some(231) && std::time::Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            r => break r.unwrap(),
        }
    };
    println!("driver pipe: {sddl}");
    assert!(sddl.starts_with(&format!("O:{user}D:P")), "{sddl}");
    let aces: Vec<&str> = sddl
        .split_once("D:P")
        .unwrap()
        .1
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(")(")
        .collect();
    assert!(aces.len() >= 3, "{sddl}");
    assert!(
        aces[0].starts_with("D;;") && aces[0].ends_with(";;;AC"),
        "{sddl}"
    );
    assert!(
        aces[1].starts_with("D;;") && aces[1].ends_with(";;;S-1-15-2-2"),
        "{sddl}"
    );
    let allows: Vec<&&str> = aces.iter().filter(|a| a.starts_with("A;")).collect();
    assert_eq!(allows.len(), 1, "{sddl}");
    assert!(allows[0].ends_with(&format!(";;;{user}")), "{sddl}");

    // A process of this user outside any container opens it ...
    let pipe = drive::pipe_name(&e);
    let open = |out: &str| format!("echo started && (echo x>{pipe}) && echo {out}");
    let o = Command::new("cmd.exe")
        .args(["/d", "/c", &open("opened")])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("opened"),
        "{o:?}"
    );

    // ... a process in an app's AppContainer (normal and less privileged)
    // does not.
    let root = s.root.join("pkg");
    fs::create_dir_all(&root).unwrap();
    let name = format!("org.andruna.test.drive.p{}", std::process::id());
    let salt = Salt::generate().unwrap();
    let layout = Layout::new(root.clone());
    let sb = appcontainer::install(&layout, &name, &salt).unwrap();
    let cmd = PathBuf::from(std::env::var("SystemRoot").unwrap())
        .join("System32")
        .join("cmd.exe");
    let temp = root.join("tmp");
    fs::create_dir_all(&temp).unwrap();
    appcontainer::grant_runtime(&temp).unwrap();
    let env = appcontainer::container_environment(&temp);
    for lpac in [false, true] {
        let (mut r, w) = std::io::pipe().unwrap();
        let args = vec!["/d".to_string(), "/c".to_string(), open("opened")];
        let p = appcontainer::launch(&Launch {
            sandbox: &sb,
            capabilities: &[],
            exe: &cmd,
            args: &args,
            stdio: [
                None,
                Some(std::os::windows::io::AsHandle::as_handle(&w)),
                Some(std::os::windows::io::AsHandle::as_handle(&w)),
            ],
            inherit: &[],
            job: None,
            environment: Some(&env),
            handle_env: None,
            current_dir: None,
            suspended: true,
            less_privileged: Some(lpac),
        })
        .unwrap();
        drop(w);
        // Even with a handle it would not be served: not an allowed peer.
        let pid = process_id(&p);
        assert!(!drive::peer_allowed(&e, pid), "contained pid {pid} allowed");
        p.resume().unwrap();
        let code = p.wait(Duration::from_secs(20)).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(&mut r, &mut out).unwrap();
        println!("contained (lpac {lpac}): exit {code:?}: {out}");
        assert!(code.is_some(), "cmd in the container did not end");
        assert!(
            out.contains("started"),
            "cmd did not run in the container: {out}"
        );
        assert!(
            !out.contains("opened"),
            "a contained process opened the driver: {out}"
        );
    }
    let _ = appcontainer::uninstall(&layout, &name, &salt);
}

fn process_id(p: &appcontainer::ContainedProcess) -> u32 {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::GetProcessId;
    // SAFETY: a valid process handle borrowed for the call.
    unsafe { GetProcessId(HANDLE(p.process().as_raw_handle())) }
}
