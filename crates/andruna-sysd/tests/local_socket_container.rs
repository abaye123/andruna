//! Named local sockets in AppContainers (ADR 0272): the processes of one app
//! connect by name and pass descriptors, and another app with the same names
//! neither finds nor takes them, not even by the full name of the pipe
//! behind one. This executable runs itself in the containers; no guest is
//! needed.

#![cfg(windows)]

use std::time::Duration;

use andruna_lx::UserBuf;
use andruna_lx::errno::Errno;
use andruna_lx::fd::FDS;
use andruna_lx::fs;
use andruna_lx::linux::fcntl::O_CLOEXEC;
use andruna_lx::socket::{self, Addr, Name, SOCK_STREAM, SendAnc, Socket};
use andruna_seqpacket::named::{Instance, Opened};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_MESSAGE};
use windows::core::{Error, HSTRING, Owned};

#[path = "common/contained.rs"]
mod contained;

const VAR: &str = "ANDRUNA_TEST_LOCAL_SOCKET_ROLE";
const WAIT: Duration = Duration::from_secs(30);
/// The same in both containers, so that only Windows keeps them apart.
const SCOPE: &str = "org.example.same";
const PIPES: &str = r"\\.\pipe\";
const DOOR: &str = "andruna-socket-1-";

fn say(line: &str) {
    println!("\n#{line}");
}

fn same() -> Addr {
    Addr::Name(Name::Abstract(b"same".to_vec()))
}

fn with<T>(fd: i32, f: impl FnOnce(&andruna_lx::fd::OpenFile, &Socket) -> T) -> T {
    let file = socket::socket_of(fd).unwrap();
    f(&file, file.downcast::<Socket>().unwrap())
}

fn sock() -> i32 {
    socket::socket(socket::AF_UNIX, SOCK_STREAM, 0).unwrap()
}

fn code<T>(r: windows::core::Result<T>) -> String {
    match r {
        Ok(_) => "opened".into(),
        Err(e) => format!("{:#x}", e.code().0),
    }
}

/// Opens a pipe by its full name.
fn open(pipe: &str) -> String {
    // SAFETY: a NUL-terminated name; the handle is owned at once.
    code(unsafe {
        CreateFileW(
            &HSTRING::from(pipe),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .map(|h| Owned::new(h))
    })
}

/// Makes one more server end of a pipe by its full name.
fn squat(pipe: &str) -> String {
    // SAFETY: as above.
    let h: HANDLE = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(pipe),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_MESSAGE,
            255,
            0,
            0,
            0,
            None,
        )
    };
    if h.is_invalid() {
        return code::<()>(Err(Error::from_thread()));
    }
    // SAFETY: a new handle that nothing else owns.
    drop(unsafe { Owned::new(h) });
    "made".into()
}

/// What runs in a container.
#[test]
fn contained_role() {
    let Ok(role) = std::env::var(VAR) else {
        return;
    };
    socket::join(SCOPE);
    let (role, arg) = role.split_once(' ').unwrap_or((&role, ""));
    let s = sock();
    match role {
        // Answers one after the other with what the descriptor it got reads.
        "serves" => {
            with(s, |_, s| s.bind(same())).unwrap();
            with(s, |_, s| s.listen(4)).unwrap();
            say(&format!("serves {}", std::process::id()));
            loop {
                let (c, _) = socket::accept4(s, 0).unwrap();
                let r = with(c, |f, c| c.recv(f, 100, 0)).unwrap();
                let mut answer = r.data;
                for f in r.fds {
                    let fd = FDS.insert(f, true, 0).unwrap();
                    let mut b = [0u8; 100];
                    let n = fs::read(fd, UserBuf::from_mut(&mut b)).unwrap();
                    answer.extend_from_slice(&b[..n]);
                    fs::close(fd).unwrap();
                }
                with(c, |f, c| {
                    c.send(f, &answer, SendAnc::default(), None, 0).unwrap()
                });
                fs::close(c).unwrap();
            }
        }
        "calls" => {
            with(s, |f, s| s.connect(f, same())).unwrap();
            let cred = with(s, |_, s| {
                s.getsockopt(socket::SOL_SOCKET, socket::SO_PEERCRED)
            })
            .unwrap();
            say(&format!(
                "peer {}",
                u32::from_ne_bytes(cred[..4].try_into().unwrap())
            ));
            let [r, w] = andruna_lx::pipe::pipe2(O_CLOEXEC).unwrap();
            fs::write(w, UserBuf::from_ref(b"from a pipe")).unwrap();
            let anc = SendAnc {
                fds: vec![FDS.get(r).unwrap()],
            };
            with(s, |f, s| s.send(f, b"hello ", anc, None, 0)).unwrap();
            let got = with(s, |f, s| s.recv(f, 100, 0)).unwrap().data;
            say(&format!("got {}", String::from_utf8(got).unwrap()));
            say(&format!("taken {:?}", with(sock(), |_, s| s.bind(same()))));
            say(&format!("open {}", open(arg)));
        }
        "attacks" => {
            let r = with(s, |f, s| s.connect(f, same()));
            say(&format!("connect {r:?}"));
            say(&format!("open {}", open(arg)));
            say(&format!("squat {}", squat(arg)));
            // By the name inside its own container's directory.
            let name = arg.rsplit('\\').next().unwrap();
            let found = andruna_seqpacket::SeqPacket::open(name).unwrap();
            say(&format!("local {}", matches!(found, Opened::None)));
            // Taking it there changes nothing for the other app.
            let _mine = Instance::claim(name, 4096).unwrap();
            say(&format!("own {}", _mine.is_some()));
            drop(_mine);
            say(&format!("bind {:?}", with(s, |_, s| s.bind(same()))));
        }
        other => panic!("unknown role {other:?}"),
    }
}

fn start(p: &contained::Pkg, role: &str) -> contained::Child {
    let args = ["--exact", "contained_role", "--nocapture"].map(str::to_string);
    p.start(&args, &[format!("{VAR}={role}")])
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

/// The full names of the pipes behind sockets.
fn doors() -> Vec<String> {
    std::fs::read_dir(PIPES)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(DOOR))
        .collect()
}

#[test]
fn the_names_of_an_app_are_its_own() {
    let (ours, others) = (contained::Pkg::new(), contained::Pkg::new());
    let before = doors();
    let server = start(&ours, "serves");
    let pid = line(&server, "serves ");
    let new: Vec<String> = doors()
        .into_iter()
        .filter(|d| !before.contains(d))
        .collect();
    println!("{new:?}");
    let ours_door = new
        .iter()
        .find(|d| d.contains("AppContainerNamedObjects"))
        .unwrap_or_else(|| panic!("no pipe of a container in {new:?}"));
    let pipe = format!("{PIPES}{ours_door}");

    let attack = start(&others, &format!("attacks {pipe}"));
    let refused: Result<(), Errno> = Err(Errno::ECONNREFUSED);
    let denied = "0x80070005";
    assert_eq!(line(&attack, "connect "), format!("{refused:?}"));
    assert_eq!(line(&attack, "open "), denied);
    assert_eq!(line(&attack, "squat "), denied);
    assert_eq!(line(&attack, "local "), "true");
    assert_eq!(line(&attack, "own "), "true");
    assert_eq!(line(&attack, "bind "), "Ok(())");

    let client = start(&ours, &format!("calls {pipe}"));
    assert_eq!(line(&client, "peer "), pid);
    assert_eq!(line(&client, "got "), "hello from a pipe");
    let taken: Result<(), Errno> = Err(Errno::EADDRINUSE);
    assert_eq!(line(&client, "taken "), format!("{taken:?}"));
    // The name is the right one: the app itself reaches the pipe with it.
    assert_eq!(line(&client, "open "), "opened");
    server.process.kill();
}
