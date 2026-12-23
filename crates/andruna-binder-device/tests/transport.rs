//! The broker's server and the `/dev/binder` device end to end, across
//! processes: this test binary starts itself twice as guest-like
//! processes (a context manager and a client) that use the device
//! through andruna-lx exactly as bionic's system calls do (`openat`,
//! `mmap`, `ioctl`), with the binder protocol written by hand.
//!
//! Measures round trips and checks caller identity, file descriptor
//! passing and death notification.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Instant;

use andruna_binder::host::Server;
use std::os::windows::io::AsRawHandle;

use andruna_binder::transport::{HANDLE_ENV, PIPE_ENV};
use andruna_binder::uapi::*;
use andruna_lx::UserBuf;
use andruna_lx::fd::FDS;
use andruna_lx::linux::fcntl::*;
use andruna_lx::linux::mman::*;

const ROLE: &str = "ANDRUNA_BINDER_TEST_ROLE";
const CLIENT_UID: u32 = 10_123;
const SM_UID: u32 = 1000;

fn ioctl(fd: i32, cmd: u32, arg: usize) -> i64 {
    let f = FDS.get(fd).unwrap();
    f.ops().ioctl(&f, cmd, arg).map_err(|e| e.0).unwrap()
}

struct Dev {
    fd: i32,
}

impl Dev {
    fn open() -> Self {
        andruna_binder_device::register();
        let fd = andruna_lx::fs::openat(AT_FDCWD, b"/dev/binder", O_RDWR | O_CLOEXEC, 0).unwrap();
        let mut v = 0i32;
        ioctl(fd, BINDER_VERSION, &mut v as *mut i32 as usize);
        assert_eq!(v, BINDER_CURRENT_PROTOCOL_VERSION);
        andruna_lx::mem::mmap(
            0,
            (1 << 20) - 8192,
            PROT_READ,
            MAP_PRIVATE | MAP_NORESERVE,
            fd,
            0,
        )
        .unwrap();
        Self { fd }
    }

    /// One BINDER_WRITE_READ; the read stream.
    fn wr(&self, w: &[u8], read: bool) -> Vec<u8> {
        let mut rb = vec![0u8; 256];
        let mut bwr = binder_write_read {
            write_size: w.len() as u64,
            write_buffer: w.as_ptr() as u64,
            read_size: if read { 256 } else { 0 },
            read_buffer: rb.as_mut_ptr() as u64,
            ..Default::default()
        };
        ioctl(self.fd, BINDER_WRITE_READ, &mut bwr as *mut _ as usize);
        assert_eq!(bwr.write_consumed, w.len() as u64);
        rb.truncate(bwr.read_consumed as usize);
        rb
    }
}

fn cmd(out: &mut Vec<u8>, c: u32) {
    out.extend_from_slice(&c.to_ne_bytes());
}

fn tx(out: &mut Vec<u8>, c: u32, handle: u32, code: u32, flags: u32, data: &[u8], offs: &[u64]) {
    cmd(out, c);
    let tr = binder_transaction_data {
        target: u64::from(handle),
        code,
        flags,
        data_size: data.len() as u64,
        offsets_size: (offs.len() * 8) as u64,
        buffer: data.as_ptr() as u64,
        offsets: offs.as_ptr() as u64,
        ..Default::default()
    };
    push(out, &tr);
}

/// The return commands of a read stream (transactions decoded).
fn parse(r: &[u8]) -> Vec<(u32, Option<binder_transaction_data>, u64)> {
    let mut v = Vec::new();
    let mut pos = 0;
    while pos < r.len() {
        let c: u32 = read_at(r, pos).unwrap();
        let a = pos + 4;
        pos = a + ioc_size(c);
        let tr = matches!(c, BR_TRANSACTION | BR_TRANSACTION_SEC_CTX | BR_REPLY)
            .then(|| read_at::<binder_transaction_data>(r, a).unwrap());
        let arg = if ioc_size(c) >= 8 {
            read_at::<u64>(r, a).unwrap()
        } else {
            0
        };
        v.push((c, tr, arg));
    }
    v
}

fn data_of(tr: &binder_transaction_data) -> &'static [u8] {
    // SAFETY: the receive buffer, valid until freed.
    unsafe { std::slice::from_raw_parts(tr.buffer as *const u8, tr.data_size as usize) }
}

/// Context manager: echoes every call; code 2 reads the passed file and
/// replies with its contents; code 3 replies with the caller's pid and
/// uid; code 99 exits the process.
fn run_context_manager() {
    let d = Dev::open();
    let obj = flat_binder_object {
        flags: FLAT_BINDER_FLAG_ACCEPTS_FDS,
        ..Default::default()
    };
    ioctl(d.fd, BINDER_SET_CONTEXT_MGR_EXT, &obj as *const _ as usize);
    let mut w = Vec::new();
    cmd(&mut w, BC_ENTER_LOOPER);
    let mut pending = w;
    loop {
        let r = d.wr(&pending, true);
        pending = Vec::new();
        for (c, tr, _) in parse(&r) {
            let Some(tr) = tr else { continue };
            if c == BR_REPLY {
                continue;
            }
            let data = data_of(&tr).to_vec();
            let reply: Vec<u8> = match tr.code {
                2 => {
                    // SAFETY: offsets inside the delivered buffer.
                    let off = unsafe { (tr.offsets as *const u64).read_unaligned() } as usize;
                    let obj: flat_binder_object = read_at(&data, off).unwrap();
                    assert_eq!(obj.hdr_type, BINDER_TYPE_FD);
                    let fd = obj.binder as u32 as i32;
                    let mut buf = [0u8; 64];
                    andruna_lx::fs::lseek(fd, 0, SEEK_SET).unwrap();
                    let n = andruna_lx::fs::read(fd, UserBuf::from_mut(&mut buf)).unwrap();
                    andruna_lx::fs::close(fd).unwrap();
                    buf[..n].to_vec()
                }
                4 => {
                    // Shared memory: map the passed descriptor, reply with
                    // what it holds, then write into it.
                    // SAFETY: offsets inside the delivered buffer.
                    let off = unsafe { (tr.offsets as *const u64).read_unaligned() } as usize;
                    let obj: flat_binder_object = read_at(&data, off).unwrap();
                    let fd = obj.binder as u32 as i32;
                    let m =
                        andruna_lx::mem::mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0)
                            .unwrap();
                    // SAFETY: the mapping just made, 4096 bytes.
                    let got = unsafe { std::slice::from_raw_parts(m as *const u8, 32) }.to_vec();
                    let msg = b"written by the server";
                    // SAFETY: as above, writable.
                    unsafe {
                        core::ptr::copy_nonoverlapping(msg.as_ptr(), (m + 64) as *mut u8, msg.len())
                    };
                    andruna_lx::mem::munmap(m, 4096).unwrap();
                    andruna_lx::fs::close(fd).unwrap();
                    got
                }
                5 => {
                    // A pipe's read end and a socket: what the pipe gives
                    // until its end goes back over the socket, after the
                    // call has returned.
                    // SAFETY: offsets inside the delivered buffer.
                    let offs =
                        unsafe { std::slice::from_raw_parts(tr.offsets as *const u64, 2) }.to_vec();
                    let fd = |i: usize| {
                        let obj: flat_binder_object = read_at(&data, offs[i] as usize).unwrap();
                        obj.binder as u32 as i32
                    };
                    let (pipe, sock) = (fd(0), fd(1));
                    std::thread::spawn(move || {
                        let mut sum = (0u64, 0u64);
                        let mut buf = vec![0u8; 8192];
                        loop {
                            let n =
                                andruna_lx::fs::read(pipe, UserBuf::from_mut(&mut buf)).unwrap();
                            if n == 0 {
                                break;
                            }
                            sum.0 += n as u64;
                            sum.1 += buf[..n].iter().map(|&b| u64::from(b)).sum::<u64>();
                        }
                        let m = [sum.0.to_ne_bytes(), sum.1.to_ne_bytes()].concat();
                        andruna_lx::fs::write(sock, UserBuf::from_ref(&m)).unwrap();
                        andruna_lx::fs::close(sock).unwrap();
                        andruna_lx::fs::close(pipe).unwrap();
                    });
                    Vec::new()
                }
                3 => {
                    let mut v = tr.sender_pid.to_ne_bytes().to_vec();
                    v.extend_from_slice(&tr.sender_euid.to_ne_bytes());
                    v
                }
                99 => std::process::exit(0),
                _ => data,
            };
            cmd(&mut pending, BC_FREE_BUFFER);
            pending.extend_from_slice(&tr.buffer.to_ne_bytes());
            if tr.flags & TF_ONE_WAY == 0 {
                tx(&mut pending, BC_REPLY, 0, 0, 0, &reply, &[]);
            }
            // The reply buffer must outlive the ioctl that sends it.
            std::mem::forget(reply);
        }
    }
}

/// Calls handle 0 and waits for the reply; its data.
fn call(d: &Dev, code: u32, flags: u32, data: &[u8], offs: &[u64]) -> Vec<u8> {
    let mut w = Vec::new();
    tx(&mut w, BC_TRANSACTION, 0, code, flags, data, offs);
    let mut first = true;
    loop {
        let r = d.wr(if first { &w } else { &[] }, true);
        first = false;
        for (c, tr, _) in parse(&r) {
            if c == BR_DEAD_REPLY || c == BR_FAILED_REPLY {
                panic!("call failed: {c:#x}");
            }
            if c == BR_REPLY {
                let tr = tr.unwrap();
                let v = data_of(&tr).to_vec();
                let mut f = Vec::new();
                cmd(&mut f, BC_FREE_BUFFER);
                f.extend_from_slice(&tr.buffer.to_ne_bytes());
                d.wr(&f, false);
                return v;
            }
        }
    }
}

/// Reads the client's output; at its `WINDOW start` and `WINDOW end`
/// markers, the CPU time of the three processes (the test process holds
/// the broker's threads). Prints, per window, the CPU time per call and
/// how much of the wall time the processes were busy.
fn cpu_windows(client: &mut std::process::Child, sm: &std::process::Child) -> String {
    use std::io::BufRead;
    use windows::Win32::Foundation::HANDLE;
    let cpu = |h: HANDLE| andruna_binder::sys::process_cpu_us(h);
    let procs = [
        HANDLE(client.as_raw_handle()),
        HANDLE(sm.as_raw_handle()),
        andruna_binder::sys::current_process(),
    ];
    let sample = || procs.map(cpu);
    let mut text = String::new();
    let mut start = [0u64; 3];
    for line in std::io::BufReader::new(client.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        if let Some(w) = line.strip_prefix("WINDOW ") {
            let f: Vec<&str> = w.split(' ').collect();
            match f[0] {
                "start" => start = sample(),
                "end" => {
                    let end = sample();
                    let d: Vec<u64> = (0..3).map(|i| end[i] - start[i]).collect();
                    let total: u64 = d.iter().sum();
                    let calls: u64 = f[2].parse().unwrap();
                    let wall: u64 = f[3].parse().unwrap();
                    let per = if calls > 0 {
                        format!(" per_call_us={:.1}", total as f64 / calls as f64)
                    } else {
                        String::new()
                    };
                    text.push_str(&format!(
                        "CPU {}{per} busy={:.2}_cpus client_ms={:.1} server_ms={:.1} broker_ms={:.1}\n",
                        f[1],
                        total as f64 / wall as f64,
                        d[0] as f64 / 1e3,
                        d[1] as f64 / 1e3,
                        d[2] as f64 / 1e3,
                    ));
                }
                _ => {}
            }
            continue;
        }
        text.push_str(&line);
        text.push('\n');
    }
    text
}

fn percentile(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).round() as usize]
}

fn run_client() {
    let d = Dev::open();
    // Identity comes from the broker, not from the caller.
    let r = call(&d, 3, 0, b"", &[]);
    let pid = i32::from_ne_bytes(r[..4].try_into().unwrap());
    let uid = u32::from_ne_bytes(r[4..8].try_into().unwrap());
    assert_eq!(pid as u32, std::process::id());
    assert_eq!(uid, CLIENT_UID);

    // Round trips with 100 bytes.
    let iters: usize = std::env::var("BINDER_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);
    // Each timed loop is a window: the test process measures the CPU time
    // of all three processes between the markers (see `cpu_windows`).
    let window = |what: &str| {
        use std::io::Write;
        println!("WINDOW {what}");
        let _ = std::io::stdout().flush();
        // Lets the test process read the marker before the window starts.
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    for size in [100usize, 4096] {
        let payload = vec![0x5au8; size];
        for _ in 0..500 {
            call(&d, 1, 0, &payload, &[]);
        }
        let mut t = Vec::with_capacity(iters);
        window(&format!("start {size}"));
        let wall = Instant::now();
        for _ in 0..iters {
            let s = Instant::now();
            let r = call(&d, 1, 0, &payload, &[]);
            t.push(s.elapsed().as_secs_f64() * 1e6);
            assert_eq!(r.len(), size);
        }
        let wall = wall.elapsed();
        window(&format!("end {size} {iters} {}", wall.as_micros()));
        let p50 = percentile(&mut t, 0.5);
        let p99 = percentile(&mut t, 0.99);
        println!("ROUNDTRIP bytes={size} iters={iters} p50_us={p50:.1} p99_us={p99:.1}");
    }
    // Sparse calls, about 1 ms apart (an app calling now and then): what
    // waiting costs when the peer is not about to answer.
    {
        let payload = vec![0x5au8; 100];
        let n = 2000;
        let mut t = Vec::with_capacity(n);
        window("start sparse");
        let wall = Instant::now();
        for _ in 0..n {
            std::thread::sleep(std::time::Duration::from_millis(1));
            let s = Instant::now();
            call(&d, 1, 0, &payload, &[]);
            t.push(s.elapsed().as_secs_f64() * 1e6);
        }
        window(&format!("end sparse {n} {}", wall.elapsed().as_micros()));
        let p50 = percentile(&mut t, 0.5);
        let p99 = percentile(&mut t, 0.99);
        println!("SPARSE bytes=100 iters={n} p50_us={p50:.1} p99_us={p99:.1}");
    }
    // Idle: both sides wait in BINDER_WRITE_READ (the server's looper) or
    // not at all (the client); nothing may spin.
    window("start idle");
    std::thread::sleep(std::time::Duration::from_secs(2));
    window("end idle 0 2000000");

    // A file descriptor: the server reads the file through the passed
    // descriptor.
    let root = std::env::temp_dir().join(format!("andruna-binder-test-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("hello.txt"), b"passed through binder").unwrap();
    andruna_lx::fs::mount::mount("/", &root).unwrap();
    let fd = andruna_lx::fs::openat(AT_FDCWD, b"/hello.txt", O_RDONLY, 0).unwrap();
    let obj = flat_binder_object {
        hdr_type: BINDER_TYPE_FD,
        flags: 0,
        binder: u64::from(fd as u32),
        cookie: 0,
    };
    let mut data = Vec::new();
    push(&mut data, &obj);
    let r = call(&d, 2, TF_ACCEPT_FDS, &data, &[0]);
    assert_eq!(r, b"passed through binder");
    println!("FD_PASSING ok");

    // Shared memory: a memfd and an ashmem region, mapped here and in the
    // server; each side sees what the other wrote.
    let memfd = andruna_lx::shm::memfd_create(b"binder-test", 0).unwrap();
    andruna_lx::fs::ftruncate(memfd, 4096).unwrap();
    let ashmem = andruna_lx::fs::openat(AT_FDCWD, b"/dev/ashmem", O_RDWR, 0).unwrap();
    let f = FDS.get(ashmem).unwrap();
    f.ops()
        .ioctl(&f, andruna_lx::shm::ASHMEM_SET_SIZE, 4096)
        .unwrap();
    for (fd, what) in [(memfd, "memfd"), (ashmem, "ashmem")] {
        let m = andruna_lx::mem::mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0).unwrap();
        let mut hello = [0u8; 32];
        hello[..what.len()].copy_from_slice(what.as_bytes());
        // SAFETY: the mapping just made, 4096 bytes, writable.
        unsafe { core::ptr::copy_nonoverlapping(hello.as_ptr(), m as *mut u8, 32) };
        let obj = flat_binder_object {
            hdr_type: BINDER_TYPE_FD,
            flags: 0,
            binder: u64::from(fd as u32),
            cookie: 0,
        };
        let mut data = Vec::new();
        push(&mut data, &obj);
        let r = call(&d, 4, TF_ACCEPT_FDS, &data, &[0]);
        assert_eq!(r, hello, "{what}: the server read the client's bytes");
        // SAFETY: as above.
        let back = unsafe { std::slice::from_raw_parts((m + 64) as *const u8, 21) };
        assert_eq!(
            back, b"written by the server",
            "{what}: the client sees the server's write"
        );
        andruna_lx::mem::munmap(m, 4096).unwrap();
        andruna_lx::fs::close(fd).unwrap();
    }
    println!("SHARED_MEMORY ok");

    // A pipe and one end of a socket pair: the server reads what is
    // written here before and after the call, and answers on the socket.
    let [r, w] = andruna_lx::pipe::pipe2(O_CLOEXEC).unwrap();
    let [mine, theirs] = andruna_lx::socket::socketpair(
        andruna_lx::socket::AF_UNIX,
        andruna_lx::socket::SOCK_SEQPACKET,
        0,
    )
    .unwrap();
    let part: Vec<u8> = (0..60_000u32).map(|i| (i % 251) as u8).collect();
    andruna_lx::fs::write(w, UserBuf::from_ref(&part)).unwrap();
    let mut data = Vec::new();
    for fd in [r, theirs] {
        let obj = flat_binder_object {
            hdr_type: BINDER_TYPE_FD,
            flags: 0,
            binder: u64::from(fd as u32),
            cookie: 0,
        };
        push(&mut data, &obj);
    }
    let second = (data.len() / 2) as u64;
    call(&d, 5, TF_ACCEPT_FDS, &data, &[0, second]);
    andruna_lx::fs::close(r).unwrap();
    andruna_lx::fs::close(theirs).unwrap();
    for _ in 0..9 {
        andruna_lx::fs::write(w, UserBuf::from_ref(&part)).unwrap();
    }
    andruna_lx::fs::close(w).unwrap();
    let mut b = [0u8; 32];
    assert_eq!(
        andruna_lx::fs::read(mine, UserBuf::from_mut(&mut b)),
        Ok(16)
    );
    let sum: u64 = part.iter().map(|&b| u64::from(b)).sum();
    assert_eq!(b[..8], 600_000u64.to_ne_bytes());
    assert_eq!(b[8..16], (sum * 10).to_ne_bytes());
    assert_eq!(andruna_lx::fs::read(mine, UserBuf::from_mut(&mut b)), Ok(0));
    andruna_lx::fs::close(mine).unwrap();
    println!("PIPE_PASSING ok");

    // Death notification of the context manager.
    let mut w = Vec::new();
    cmd(&mut w, BC_ACQUIRE);
    w.extend_from_slice(&0u32.to_ne_bytes());
    cmd(&mut w, BC_REQUEST_DEATH_NOTIFICATION);
    w.extend_from_slice(&0u32.to_ne_bytes());
    w.extend_from_slice(&0xfeedu64.to_ne_bytes());
    cmd(&mut w, BC_ENTER_LOOPER);
    tx(&mut w, BC_TRANSACTION, 0, 99, TF_ONE_WAY, b"", &[]);
    let start = Instant::now();
    // Write only, then wait with poll (as Looper does with epoll) until
    // the death notice is readable.
    d.wr(&w, false);
    let f = FDS.get(d.fd).unwrap();
    while f.ops().poll() & andruna_lx::linux::poll::POLLIN == 0 {
        assert!(start.elapsed().as_secs() < 10, "poll never reported work");
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    println!("POLL ok");
    loop {
        let r = d.wr(&[], true);
        if parse(&r)
            .iter()
            .any(|(c, _, a)| *c == BR_DEAD_BINDER && *a == 0xfeed)
        {
            break;
        }
    }
    println!(
        "DEATH ok after {:.2} ms",
        start.elapsed().as_secs_f64() * 1e3
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn child_role() {
    match std::env::var(ROLE).as_deref() {
        Ok("sm") => run_context_manager(),
        Ok("client") => run_client(),
        _ => {}
    }
}

#[test]
fn two_processes_through_the_broker() {
    let name = format!(r"\\.\pipe\andruna-binder-test-{}", std::process::id());
    let roles: Arc<std::sync::Mutex<Vec<(u32, u32)>>> = Arc::default();
    let r2 = roles.clone();
    let server = Server::start(
        &name,
        Box::new(move |pid| {
            // A child may connect before its pid is recorded.
            for _ in 0..200 {
                if let Some(&(_, u)) = r2.lock().unwrap().iter().find(|(p, _)| *p == pid) {
                    return Some(u);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            None
        }),
    )
    .unwrap();
    let exe = std::env::current_exe().unwrap();
    let spawn = |role: &str| {
        Command::new(&exe)
            .args(["child_role", "--exact", "--nocapture", "--test-threads=1"])
            .env(ROLE, role)
            .env(PIPE_ENV, &name)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let sm = spawn("sm");
    roles.lock().unwrap().push((sm.id(), SM_UID));
    // The context manager must be registered before the client calls.
    let t = Instant::now();
    while server.broker().stats().nodes == 0 {
        assert!(t.elapsed().as_secs() < 20, "context manager did not start");
        std::thread::yield_now();
    }
    // Spawned processes are only accepted once their pid is known; the
    // client connects only after it starts, which is after this push.
    // The client gets a private channel as an inherited handle (the way
    // AppContainer processes connect, ADR 0036), not the named pipe.
    let (server_end, client_end) = andruna_binder::sys::create_channel().unwrap();
    let client = Command::new(&exe)
        .args(["child_role", "--exact", "--nocapture", "--test-threads=1"])
        .env(ROLE, "client")
        .env(
            HANDLE_ENV,
            (client_end.as_raw_handle() as usize).to_string(),
        )
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(client_end);
    server.attach(server_end, client.id(), CLIENT_UID).unwrap();
    let mut client = client;
    let text = cpu_windows(&mut client, &sm);
    println!("{text}");
    assert!(client.wait().unwrap().success(), "client failed");
    assert!(text.contains("FD_PASSING ok"));
    assert!(text.contains("SHARED_MEMORY ok"));
    assert!(text.contains("PIPE_PASSING ok"));
    assert!(text.contains("DEATH ok"));
    assert!(text.contains("POLL ok"));
    let sm_out = sm.wait_with_output().unwrap();
    assert!(sm_out.status.success());
    let t = Instant::now();
    while server.broker().stats().procs != 0 {
        assert!(t.elapsed().as_secs() < 10, "processes not cleaned up");
        std::thread::yield_now();
    }
    assert_eq!(server.broker().stats().nodes, 0);
}
