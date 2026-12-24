//! `andruna-lx`: the Linux layer.
//!
//! Provides the Linux system call and process semantics that AOSP code (ART,
//! libcore natives, bionic) expects, implemented on Windows. See
//! `docs/spec/03-components.md` (andruna-lx) for the design.
//!
//! # Layout
//!
//! - [`linux`]: the Linux/bionic ABI (constants, struct layouts with
//!   compile-time checks for x86_64 and aarch64, system call numbers).
//! - [`errno`]: per-thread `errno` and Windows error mapping.
//! - [`fd`]: the descriptor table and open file descriptions.
//! - [`fs`]: paths, the mount table, files and directories.
//! - [`mem`]: anonymous memory on Windows placeholders; [`image`]: the
//!   boot image region mapped by sysd.
//! - [`futex`], [`time`], [`process`], [`sched`]: synchronization,
//!   clocks, identity, `prctl`, scheduling policy and affinity.
//! - [`socket`]: Unix domain sockets; [`inet`]: internet sockets on
//!   Winsock and the resolver.
//! - [`signal`]: actions, masks, alternate stacks, Linux signal frames for
//!   Windows exceptions and queued signals.
//! - [`properties`]: the read-only system property area bionic maps.
//! - [`child`]: child processes, `vfork` followed by `execve`, `wait4`
//!   (ADR 0225).
//! - `ffi`: the C exports with bionic names, each catching panics and
//!   reporting errors through `errno`.
//! - `sys`: the wrappers around Windows APIs, where the `unsafe` calls
//!   into Windows live.
//!
//! The Rust API ([`fs::mount::mount`], [`process::set_ids`], ...) is for
//! the host process that sets lx up.

pub mod child;
pub mod cpuinfo;
pub mod errno;
pub mod eventfd;
pub mod fd;
pub mod fd_history;
mod ffi;
pub use ffi::syscall_without_delivery;
pub mod fs;
pub mod futex;
pub mod handles;
pub mod hostsock;
pub mod image;
pub mod inet;
pub mod inotify;
pub mod linux;
pub mod mem;
pub mod netlink;
pub mod passed;
pub mod pipe;
pub mod poll;
pub mod process;
pub mod properties;
pub mod rlimit;
pub mod sched;
pub mod shm;
pub mod sibling;
pub mod signal;
pub mod socket;
pub mod stack;
mod sys;
pub mod sysinfo;
pub mod time;
pub mod timer;
mod util;
pub mod waitq;

pub use sys::thread::terminate_process;

/// The user buffer type of [`fd::FileOps`], for file types defined
/// outside lx.
pub use util::UserBuf;
