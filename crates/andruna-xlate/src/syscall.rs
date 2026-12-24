//! System calls made by guest arm64 code directly: the `syscall()`
//! function and the `svc #0` instruction. Numbers are mapped from the
//! arm64 table to the x86_64 one and the call goes to the host's
//! `syscall()` (andruna-linker's system call entry and andruna-lx).
//!
//! The table holds every call of lx's arm64 numbering
//! (`andruna_lx::linux::syscall_nr::AARCH64`, checked by a test) and the
//! ones the loader answers itself (exit, identity, `getrandom`). Calls
//! whose data differ between the architectures are converted: `struct
//! stat` (`fstat`, `newfstatat`), `struct epoll_event` (`epoll_ctl`,
//! `epoll_pwait`, `epoll_pwait2`), the open flags (`openat`, `fcntl`,
//! `pipe2`) and `rt_sigaction` (guest handlers, `signal.rs`). `mmap`,
//! `mprotect`, `munmap`, `mremap` and `madvise` keep the guest code
//! registry in step (`memory.rs`). Any other number fails with ENOSYS, as
//! on a kernel without the call; `rt_sigreturn` too, since guest signal
//! frames return through the translator.

use crate::asm;
use crate::cpu::{self, Cpu};
use crate::ffi::XlCallRegs;
use crate::intrinsics::ret;
use crate::memory;
use crate::overrides::{convert_stat, flags_to_guest, flags_to_host};
use crate::signal::{self, SigAction};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
const ENOSYS: i64 = 38;

/// (arm64 number, x86_64 number).
const MAP: &[(u32, u32)] = &[
    (5, 188),   // setxattr
    (6, 189),   // lsetxattr
    (7, 190),   // fsetxattr
    (8, 191),   // getxattr
    (9, 192),   // lgetxattr
    (10, 193),  // fgetxattr
    (11, 194),  // listxattr
    (12, 195),  // llistxattr
    (13, 196),  // flistxattr
    (14, 197),  // removexattr
    (15, 198),  // lremovexattr
    (16, 199),  // fremovexattr
    (17, 79),   // getcwd
    (19, 290),  // eventfd2
    (20, 291),  // epoll_create1
    (21, 233),  // epoll_ctl
    (22, 281),  // epoll_pwait
    (23, 32),   // dup
    (24, 292),  // dup3
    (25, 72),   // fcntl
    (26, 294),  // inotify_init1
    (27, 254),  // inotify_add_watch
    (28, 255),  // inotify_rm_watch
    (29, 16),   // ioctl
    (32, 73),   // flock
    (33, 259),  // mknodat
    (34, 258),  // mkdirat
    (35, 263),  // unlinkat
    (36, 266),  // symlinkat
    (38, 264),  // renameat
    (43, 137),  // statfs
    (44, 138),  // fstatfs
    (45, 76),   // truncate
    (46, 77),   // ftruncate
    (47, 285),  // fallocate
    (48, 269),  // faccessat
    (49, 80),   // chdir
    (50, 81),   // fchdir
    (52, 91),   // fchmod
    (53, 268),  // fchmodat
    (54, 260),  // fchownat
    (55, 93),   // fchown
    (56, 257),  // openat
    (57, 3),    // close
    (59, 293),  // pipe2
    (61, 217),  // getdents64
    (62, 8),    // lseek
    (63, 0),    // read
    (64, 1),    // write
    (65, 19),   // readv
    (66, 20),   // writev
    (67, 17),   // pread64
    (68, 18),   // pwrite64
    (69, 295),  // preadv
    (70, 296),  // pwritev
    (71, 40),   // sendfile
    (72, 270),  // pselect6
    (73, 271),  // ppoll
    (76, 275),  // splice
    (78, 267),  // readlinkat
    (79, 262),  // newfstatat
    (80, 5),    // fstat
    (81, 162),  // sync
    (82, 74),   // fsync
    (83, 75),   // fdatasync
    (84, 277),  // sync_file_range
    (85, 283),  // timerfd_create
    (86, 286),  // timerfd_settime
    (87, 287),  // timerfd_gettime
    (88, 280),  // utimensat
    (93, 60),   // exit
    (94, 231),  // exit_group
    (95, 247),  // waitid
    (96, 218),  // set_tid_address
    (98, 202),  // futex
    (99, 273),  // set_robust_list
    (101, 35),  // nanosleep
    (102, 36),  // getitimer
    (103, 38),  // setitimer
    (107, 222), // timer_create
    (108, 224), // timer_gettime
    (109, 225), // timer_getoverrun
    (110, 223), // timer_settime
    (111, 226), // timer_delete
    (112, 227), // clock_settime
    (113, 228), // clock_gettime
    (114, 229), // clock_getres
    (115, 230), // clock_nanosleep
    (118, 142), // sched_setparam
    (119, 144), // sched_setscheduler
    (120, 145), // sched_getscheduler
    (121, 143), // sched_getparam
    (122, 203), // sched_setaffinity
    (123, 204), // sched_getaffinity
    (124, 24),  // sched_yield
    (125, 146), // sched_get_priority_max
    (126, 147), // sched_get_priority_min
    (129, 62),  // kill
    (130, 200), // tkill
    (131, 234), // tgkill
    (132, 131), // sigaltstack
    (133, 130), // rt_sigsuspend
    (134, 13),  // rt_sigaction
    (135, 14),  // rt_sigprocmask
    (136, 127), // rt_sigpending
    (137, 128), // rt_sigtimedwait
    (138, 129), // rt_sigqueueinfo
    (140, 141), // setpriority
    (141, 140), // getpriority
    (154, 109), // setpgid
    (155, 121), // getpgid
    (156, 124), // getsid
    (157, 112), // setsid
    (158, 115), // getgroups
    (160, 63),  // uname
    (161, 170), // sethostname
    (162, 171), // setdomainname
    (163, 97),  // getrlimit
    (164, 160), // setrlimit
    (165, 98),  // getrusage
    (166, 95),  // umask
    (167, 157), // prctl
    (168, 309), // getcpu
    (169, 96),  // gettimeofday
    (170, 164), // settimeofday
    (172, 39),  // getpid
    (173, 110), // getppid
    (174, 102), // getuid
    (175, 107), // geteuid
    (176, 104), // getgid
    (177, 108), // getegid
    (178, 186), // gettid
    (179, 99),  // sysinfo
    (198, 41),  // socket
    (199, 53),  // socketpair
    (200, 49),  // bind
    (201, 50),  // listen
    (202, 43),  // accept
    (203, 42),  // connect
    (204, 51),  // getsockname
    (205, 52),  // getpeername
    (206, 44),  // sendto
    (207, 45),  // recvfrom
    (208, 54),  // setsockopt
    (209, 55),  // getsockopt
    (210, 48),  // shutdown
    (211, 46),  // sendmsg
    (212, 47),  // recvmsg
    (213, 187), // readahead
    (214, 12),  // brk
    (215, 11),  // munmap
    (216, 25),  // mremap
    (222, 9),   // mmap
    (223, 221), // fadvise64
    (226, 10),  // mprotect
    (227, 26),  // msync
    (232, 27),  // mincore
    (233, 28),  // madvise
    (240, 297), // rt_tgsigqueueinfo
    (241, 298), // perf_event_open
    (242, 288), // accept4
    (260, 61),  // wait4
    (261, 302), // prlimit64
    (267, 306), // syncfs
    (270, 310), // process_vm_readv
    (276, 316), // renameat2
    (278, 318), // getrandom
    (279, 319), // memfd_create
    (283, 324), // membarrier
    (285, 326), // copy_file_range
    (286, 327), // preadv2
    (287, 328), // pwritev2
    (436, 436), // close_range
    (439, 439), // faccessat2
    (441, 441), // epoll_pwait2
    (452, 452), // fchmodat2
];

/// arm64 numbers handled with conversions.
mod nr {
    pub const EPOLL_CTL: u64 = 21;
    pub const EPOLL_PWAIT: u64 = 22;
    pub const FCNTL: u64 = 25;
    pub const OPENAT: u64 = 56;
    pub const PIPE2: u64 = 59;
    pub const NEWFSTATAT: u64 = 79;
    pub const FSTAT: u64 = 80;
    pub const RT_SIGACTION: u64 = 134;
    pub const MUNMAP: u64 = 215;
    pub const MREMAP: u64 = 216;
    pub const MMAP: u64 = 222;
    pub const MPROTECT: u64 = 226;
    pub const MADVISE: u64 = 233;
    pub const EPOLL_PWAIT2: u64 = 441;
}

pub fn to_host(nr: u64) -> Option<u64> {
    let nr = u32::try_from(nr).ok()?;
    MAP.binary_search_by_key(&nr, |e| e.0)
        .ok()
        .map(|i| u64::from(MAP[i].1))
}

fn set_errno(e: i64) {
    if let Some(f) = crate::registry::host_symbol("__errno") {
        let p = cpu::call_host_ints(f, &[]) as *mut i32;
        // SAFETY: bionic's __errno() returns the thread's errno slot.
        unsafe { *p = e as i32 };
    }
}

fn errno() -> i64 {
    match crate::registry::host_symbol("__errno") {
        // SAFETY: as in set_errno.
        Some(f) => i64::from(unsafe { *(cpu::call_host_ints(f, &[]) as *const i32) }),
        None => ENOSYS,
    }
}

/// True for a raw result that is not `-errno`.
fn ok(r: i64) -> bool {
    !(-4095..0).contains(&r)
}

/// Host system call `h` through the host's `syscall()`: the raw result
/// (`-errno` on failure).
fn host_raw(h: u64, args: &[u64; 6]) -> i64 {
    let Some(f) = crate::registry::host_symbol("syscall") else {
        return -ENOSYS;
    };
    let mut a = vec![h];
    a.extend_from_slice(args);
    let r = cpu::call_host_ints(f, &a) as i64;
    if r == -1 { -errno() } else { r }
}

/// Which system call numbers this process was refused already.
struct Refused([AtomicU64; 8]);

impl Refused {
    const fn new() -> Refused {
        Refused([const { AtomicU64::new(0) }; 8])
    }

    /// True the first time `nr` comes. Numbers beyond the table (Linux has
    /// none there) share its last one.
    fn first(&self, nr: u64) -> bool {
        let nr = nr.min(self.0.len() as u64 * 64 - 1);
        let bit = 1 << (nr % 64);
        self.0[(nr / 64) as usize].fetch_or(bit, Relaxed) & bit == 0
    }
}

static REFUSED: Refused = Refused::new();

/// Guest system call `nr` (arm64 numbering) with `args`: the raw result.
/// A call Andruna does not provide is logged once per number: an app that
/// goes on without looking at the result fails later, somewhere else.
fn run(nr: u64, args: [u64; 6]) -> i64 {
    let r = provided(nr, args);
    if r == -ENOSYS && REFUSED.first(nr) {
        eprintln!(
            "[andruna-xlate] system call {nr} (arm64) is not provided: {:#x} {:#x} {:#x} {:#x}",
            args[0], args[1], args[2], args[3]
        );
    }
    r
}

/// [`run`] without the log.
fn provided(nr: u64, mut args: [u64; 6]) -> i64 {
    match nr {
        nr::RT_SIGACTION => return rt_sigaction(&args),
        nr::FSTAT => return with_stat(nr, args, 1),
        nr::NEWFSTATAT => return with_stat(nr, args, 2),
        nr::EPOLL_CTL => return epoll_ctl(args),
        nr::EPOLL_PWAIT | nr::EPOLL_PWAIT2 => return epoll_pwait(nr, args),
        _ => {}
    }
    let Some(h) = to_host(nr) else {
        return -ENOSYS;
    };
    let guest_prot = args[2];
    if nr == nr::MPROTECT {
        // One host call per run of pages that hold x64 code or not, as the
        // `mprotect` override does.
        let pieces = memory::protect_pieces(args[0], args[1]);
        let mut r = 0;
        let mut done = 0;
        for p in &pieces {
            let mut a = args;
            a[0] = p.addr;
            a[1] = p.len;
            a[2] = p.host_prot(guest_prot);
            r = host_raw(h, &a);
            if !ok(r) {
                break;
            }
            done += 1;
        }
        memory::protected_pieces(&pieces[..done], guest_prot);
        return r;
    }
    let code = nr == nr::MREMAP && memory::was_code(args[0], args[1]);
    match nr {
        nr::OPENAT => args[2] = flags_to_host(args[2] & 0xffff_ffff),
        nr::PIPE2 => args[1] = flags_to_host(args[1] & 0xffff_ffff),
        nr::FCNTL if args[1] & 0xffff_ffff == F_SETFL => args[2] = flags_to_host(args[2]),
        nr::MMAP => args[2] = memory::host_prot(args[2]),
        _ => {}
    }
    let r = host_raw(h, &args);
    if !ok(r) {
        return r;
    }
    match nr {
        nr::FCNTL if args[1] & 0xffff_ffff == F_GETFL => {
            return flags_to_guest(r as u64 & 0xffff_ffff) as i64;
        }
        nr::MMAP => memory::mapped(r as u64, args[1], guest_prot, args[3]),
        nr::MUNMAP => memory::unmapped(args[0], args[1]),
        nr::MREMAP => memory::remapped(args[0], args[1], r as u64, args[2], code),
        nr::MADVISE => memory::advised(args[0], args[1], args[2]),
        _ => {}
    }
    r
}

const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;

/// Copies `bytes` to guest memory at `addr`; false when it faults.
fn put(addr: u64, bytes: &[u8]) -> bool {
    bytes
        .chunks(8)
        .enumerate()
        .all(|(i, c)| asm::store(addr + 8 * i as u64, c))
}

/// Reads `out.len()` (a multiple of 8) bytes of guest memory at `addr`;
/// false when it faults.
fn get(addr: u64, out: &mut [u8]) -> bool {
    out.chunks_mut(8)
        .enumerate()
        .all(|(i, c)| asm::load(addr + 8 * i as u64, c))
}

/// `fstat` / `newfstatat`: `struct stat` at argument `arg` is 144 bytes
/// on x86_64, 128 on arm64.
fn with_stat(nr: u64, mut args: [u64; 6], arg: usize) -> i64 {
    let Some(h) = to_host(nr) else {
        return -ENOSYS;
    };
    let guest = args[arg];
    let mut host = [0u8; 144];
    args[arg] = host.as_mut_ptr() as u64;
    let r = host_raw(h, &args);
    if ok(r) {
        let mut a = [0u8; 128];
        convert_stat(&host, &mut a);
        if !put(guest, &a) {
            return -EFAULT;
        }
    }
    r
}

/// `epoll_ctl(epfd, op, fd, event)`: the event is 16 bytes on arm64,
/// 12 (packed) on x86_64.
fn epoll_ctl(mut args: [u64; 6]) -> i64 {
    let mut packed = [0u8; 12];
    if args[3] != 0 {
        let mut g = [0u8; 16];
        if !get(args[3], &mut g) {
            return -EFAULT;
        }
        packed[..4].copy_from_slice(&g[..4]);
        packed[4..].copy_from_slice(&g[8..16]);
        args[3] = packed.as_ptr() as u64;
    }
    match to_host(nr::EPOLL_CTL) {
        Some(h) => host_raw(h, &args),
        None => -ENOSYS,
    }
}

/// `epoll_pwait` / `epoll_pwait2`: the events written back in the arm64
/// layout.
fn epoll_pwait(nr: u64, mut args: [u64; 6]) -> i64 {
    let Some(h) = to_host(nr) else {
        return -ENOSYS;
    };
    let max = (args[2] as i32).clamp(0, 1 << 16) as usize;
    let mut host = vec![0u8; max * 12 + 12];
    let guest = args[1];
    args[1] = host.as_mut_ptr() as u64;
    let r = host_raw(h, &args);
    for i in 0..(r.max(0) as usize).min(max) {
        let mut g = [0u8; 16];
        g[..4].copy_from_slice(&host[i * 12..i * 12 + 4]);
        g[8..16].copy_from_slice(&host[i * 12 + 4..i * 12 + 12]);
        if !put(guest + i as u64 * 16, &g) {
            return -EFAULT;
        }
    }
    r
}

/// The kernel's `struct sigaction` on arm64: handler, flags (a long),
/// restorer, mask.
const SA_RESTORER: u64 = 0x0400_0000;

/// `rt_sigaction(sig, act, oact, sigsetsize)`: guest handlers go through
/// the translator's relay as with libc's `sigaction`. A restorer the
/// guest names is not used: handlers return through the translator.
fn rt_sigaction(args: &[u64; 6]) -> i64 {
    let (sig, act, oact) = (args[0] as i32, args[1], args[2]);
    if args[3] != 8 {
        return -EINVAL;
    }
    let mut new = SigAction::default();
    if act != 0 {
        let mut k = [0u8; 32];
        if !get(act, &mut k) {
            return -EFAULT;
        }
        let w = |i: usize| u64::from_ne_bytes(k[i * 8..i * 8 + 8].try_into().expect("8"));
        new = SigAction {
            flags: (w(1) & !SA_RESTORER) as u32,
            pad: 0,
            handler: w(0),
            mask: w(3),
            restorer: 0,
        };
    }
    let mut old = SigAction::default();
    let r = signal::sigaction_impl(
        sig,
        if act != 0 {
            &new as *const SigAction as u64
        } else {
            0
        },
        &mut old as *mut SigAction as u64,
    );
    if r != 0 {
        return -errno();
    }
    if oact != 0 {
        let mut k = [0u8; 32];
        k[..8].copy_from_slice(&old.handler.to_ne_bytes());
        k[8..16].copy_from_slice(&(u64::from(old.flags) & !SA_RESTORER).to_ne_bytes());
        k[24..32].copy_from_slice(&old.mask.to_ne_bytes());
        if !put(oact, &k) {
            return -EFAULT;
        }
    }
    0
}

/// `syscall(nr, ...)` from guest code.
pub fn syscall_override(cpu: &mut Cpu, c: &XlCallRegs) {
    let args = [c.x[1], c.x[2], c.x[3], c.x[4], c.x[5], c.x[6]];
    let r = run(c.x[0], args);
    if ok(r) {
        ret(cpu, c, r as u64);
    } else {
        set_errno(-r);
        ret(cpu, c, u64::MAX);
    }
}

/// `svc #imm` in guest code: x8 is the number, x0-x5 the arguments, the
/// result (or -errno) goes to x0.
pub fn raw_svc(cpu: &mut Cpu, imm: u32) {
    let nr = cpu.reg(8);
    let mut args = [0u64; 6];
    for (i, a) in args.iter_mut().enumerate() {
        *a = cpu.reg(i as u32);
    }
    // Linux on arm64 takes the number from x8 whatever the immediate.
    let _ = imm;
    let r = run(nr, args);
    cpu.set_reg(0, r as u64);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_call_is_new_once_per_number() {
        let r = Refused::new();
        assert!(r.first(220));
        assert!(!r.first(220));
        assert!(r.first(117), "another number in the same word or not");
        assert!(r.first(0) && r.first(63) && r.first(64));
        assert!(!r.first(64));
        assert!(r.first(u64::MAX), "no such number");
        assert!(!r.first(100_000));
    }

    #[test]
    fn table_is_sorted_and_maps() {
        assert!(MAP.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(to_host(178), Some(186));
        assert_eq!(to_host(98), Some(202));
        assert_eq!(to_host(61), Some(217), "getdents64");
        assert_eq!(to_host(79), Some(262), "newfstatat");
        assert_eq!(to_host(139), None, "rt_sigreturn");
        assert_eq!(to_host(220), None, "clone");
        assert_eq!(to_host(221), None, "execve");
    }

    /// Every call lx implements in its arm64 numbering is in the table,
    /// with the x86_64 number of the same call.
    #[test]
    fn table_covers_lx() {
        use andruna_lx::linux::syscall_nr::{AARCH64, X86_64};
        for &(arm, call) in AARCH64.0 {
            // rt_sigreturn is the translator's own. execve and execveat
            // are valid only in a vfork child, which raw calls from
            // translated code cannot be (ADR 0225): they stay out.
            if arm == 139 || arm == 221 || arm == 281 {
                continue;
            }
            let want = X86_64.number(call).map(|n| n as u64);
            assert_eq!(to_host(arm as u64), want, "{call:?} ({arm})");
        }
    }

    #[test]
    fn raw_results() {
        assert!(ok(0) && ok(5) && ok(-4096) && ok(0x7fff_0000_0000));
        assert!(!ok(-1) && !ok(-4095));
    }
}
