//! The C interface of the JIT library (`cpp/xlate_jit.cpp`).

use core::ffi::c_void;

/// Halt reasons (`Dynarmic::HaltReason` bits).
pub const HALT_FAULT: u32 = 0x0000_0004;
pub const HALT_SVC: u32 = 0x0100_0000;
pub const HALT_EXCEPTION: u32 = 0x0400_0000;

/// The `svc` immediate that marks a call to a host function.
pub const SVC_HOST_CALL: u32 = 0xA64E;

/// `Dynarmic::A64::Exception` values the run loop distinguishes.
pub const EXC_BREAKPOINT: u32 = 8;

#[repr(C)]
pub struct XlCallbacks {
    pub ctx: *mut c_void,
    pub is_code: unsafe extern "C" fn(*mut c_void, u64) -> bool,
    pub read: unsafe extern "C" fn(*mut c_void, u64, *mut c_void, u32) -> bool,
    pub write: unsafe extern "C" fn(*mut c_void, u64, *const c_void, u32) -> bool,
    pub cmpxchg: unsafe extern "C" fn(*mut c_void, u64, *const c_void, *const c_void, u32) -> i32,
    pub icache_invalidate: unsafe extern "C" fn(*mut c_void, u64),
    pub counter: unsafe extern "C" fn(*mut c_void) -> u64,
    pub block_translated: unsafe extern "C" fn(*mut c_void, u64),
    pub host_call: unsafe extern "C" fn(*mut c_void, u64) -> bool,
    pub interpret: unsafe extern "C" fn(*mut c_void, u64, u32, *mut u64) -> i32,
}

#[repr(C)]
pub struct XlConfig {
    pub processor_id: u64,
    pub cntfrq: u32,
    pub code_cache_mb: u32,
    pub tpidr_el0: *mut u64,
    pub tpidrro_el0: *const u64,
    pub precise_faults: u32,
    pub inexact_nans: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub struct XlEvent {
    pub fault_addr: u64,
    /// 0: none, 1: write, 2: read, 3: misaligned atomic access (SIGBUS).
    pub fault_write: u32,
    pub svc: u32,
    pub exception_pc: u64,
    pub exception: u32,
    pub pad: u32,
}

/// The guest register file.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XlState {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u32,
    pub fpcr: u32,
    pub fpsr: u32,
    pub pad: u32,
    pub v: [u64; 64],
}

impl Default for XlState {
    fn default() -> Self {
        XlState {
            x: [0; 31],
            sp: 0,
            pc: 0,
            pstate: 0,
            fpcr: 0,
            fpsr: 0,
            pad: 0,
            v: [0; 64],
        }
    }
}

/// The registers of a call.
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub struct XlCallRegs {
    pub x: [u64; 8],
    pub sp: u64,
    pub lr: u64,
    pub x8: u64,
    pub pad: u64,
    pub v: [u64; 16],
}

const _: () = {
    assert!(core::mem::size_of::<XlConfig>() == 40);
    assert!(core::mem::size_of::<XlEvent>() == 32);
    assert!(core::mem::size_of::<XlState>() == 31 * 8 + 16 + 16 + 64 * 8);
    assert!(core::mem::size_of::<XlCallRegs>() == 12 * 8 + 16 * 8);
};

unsafe extern "C" {
    pub fn xl_set_no_memory_hook(hook: unsafe extern "C" fn(u64));
    pub fn xl_monitor_init(processors: u64);
    pub fn xl_jit_new(cfg: *const XlConfig, cb: *const XlCallbacks) -> *mut c_void;
    pub fn xl_jit_free(j: *mut c_void);
    pub fn xl_jit_run(j: *mut c_void, ev: *mut XlEvent) -> u32;
    pub fn xl_jit_invalidate(j: *mut c_void, start: u64, len: u64);
    pub fn xl_jit_clear_cache(j: *mut c_void);
    pub fn xl_jit_get_state(j: *mut c_void, s: *mut XlState);
    pub fn xl_jit_set_state(j: *mut c_void, s: *const XlState);
    pub fn xl_jit_get_call(j: *mut c_void, c: *mut XlCallRegs);
    pub fn xl_jit_set_return(
        j: *mut c_void,
        x0: u64,
        x1: u64,
        v0: *const u64,
        v1: *const u64,
        pc: u64,
    );
    pub fn xl_jit_get_reg(j: *mut c_void, i: u32) -> u64;
    pub fn xl_jit_set_reg(j: *mut c_void, i: u32, v: u64);
    pub fn xl_jit_dump_all(j: *mut c_void);
    pub fn xl_jit_precompile(j: *mut c_void, pc: u64);
    pub fn xl_jit_code_range(j: *mut c_void, start: *mut u64, size: *mut u64);
    pub fn xl_jit_get_pc(j: *mut c_void) -> u64;
    pub fn xl_jit_set_pc(j: *mut c_void, pc: u64);
}
