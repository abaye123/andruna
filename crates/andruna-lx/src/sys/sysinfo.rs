//! Windows calls behind `uname`, `sysinfo`, `getrusage`, priorities,
//! `getcpu`, `membarrier` and `mincore` ([`crate::sysinfo`]).

use core::ffi::c_void;

use windows::Wdk::System::SystemServices::VM_COUNTERS;
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessVmCounters};
use windows::Win32::System::Kernel::PROCESSOR_NUMBER;
use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows::Win32::System::ProcessStatus::{PSAPI_WORKING_SET_EX_INFORMATION, QueryWorkingSetEx};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    FlushProcessWriteBuffers, GetCurrentProcess, GetCurrentProcessorNumberEx, OpenThread,
    SetThreadPriority, THREAD_PRIORITY, THREAD_SET_LIMITED_INFORMATION,
};

use super::OwnedHandle;
use crate::errno::{Errno, SysResult};

/// Physical memory and commit (page file) totals, bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryStatus {
    pub total_phys: u64,
    pub avail_phys: u64,
    pub total_commit: u64,
    pub avail_commit: u64,
}

pub fn memory_status() -> MemoryStatus {
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: a correctly sized structure with its length set.
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_err() {
        return MemoryStatus::default();
    }
    MemoryStatus {
        total_phys: m.ullTotalPhys,
        avail_phys: m.ullAvailPhys,
        total_commit: m.ullTotalPageFile,
        avail_commit: m.ullAvailPageFile,
    }
}

/// The idle time of all processors since boot (the idle process's time,
/// 100 ns units) and the number of active processors in all groups.
/// `SystemPerformanceInformation` costs microseconds; the per-processor
/// queries (`GetSystemTimes`, `SystemProcessorPerformanceInformation`)
/// took 4 to 25 ms on a loaded desktop.
pub fn idle_time() -> Option<(u64, u32)> {
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS,
    };
    use windows::Win32::System::Threading::GetActiveProcessorCount;
    // SYSTEM_PERFORMANCE_INFORMATION starts with IdleProcessTime; the
    // structure is 376 bytes on 64-bit Windows 11.
    let mut buf = [0u64; 64];
    let mut len = 0u32;
    // SAFETY: `buf` is writable for the size passed and 8-byte aligned.
    let st = unsafe {
        NtQuerySystemInformation(
            SYSTEM_INFORMATION_CLASS(2), // SystemPerformanceInformation
            buf.as_mut_ptr().cast::<c_void>(),
            size_of_val(&buf) as u32,
            &mut len,
        )
    };
    if st.is_err() || len < 8 {
        return None;
    }
    // SAFETY: no pointer arguments; ALL_PROCESSOR_GROUPS.
    let cpus = unsafe { GetActiveProcessorCount(0xffff) }.max(1);
    Some((buf[0], cpus))
}

/// The time Windows booted (FILETIME units), from
/// `SystemTimeOfDayInformation`: the same value in every process until
/// the next boot (Windows moves it only when the system time is set).
pub fn boot_time() -> Option<i64> {
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemTimeOfDayInformation,
    };
    // SYSTEM_TIMEOFDAY_INFORMATION: BootTime, CurrentTime, TimeZoneBias,
    // TimeZoneId, Reserved, BootTimeBias, SleepTimeBias (48 bytes).
    let mut buf = [0i64; 6];
    let mut len = 0u32;
    // SAFETY: `buf` is writable for the size passed and 8-byte aligned.
    let st = unsafe {
        NtQuerySystemInformation(
            SystemTimeOfDayInformation,
            buf.as_mut_ptr().cast::<c_void>(),
            size_of_val(&buf) as u32,
            &mut len,
        )
    };
    (st.is_ok() && len >= 8 && buf[0] > 0).then_some(buf[0])
}

/// The process's peak working set and page fault count.
pub fn process_counters() -> (u64, u64) {
    let mut c = VM_COUNTERS::default();
    let mut len = 0u32;
    // SAFETY: `c` is a writable VM_COUNTERS of the size passed; the pseudo
    // handle of the process is always valid.
    let st = unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            ProcessVmCounters,
            (&mut c as *mut VM_COUNTERS).cast::<c_void>(),
            size_of::<VM_COUNTERS>() as u32,
            &mut len,
        )
    };
    if st.is_err() {
        return (0, 0);
    }
    (c.PeakWorkingSetSize as u64, u64::from(c.PageFaultCount))
}

/// The processor the calling thread runs on, numbered across groups of 64.
pub fn current_processor() -> u32 {
    // SAFETY: no arguments.
    let p: PROCESSOR_NUMBER = unsafe { GetCurrentProcessorNumberEx() };
    u32::from(p.Group) * 64 + u32::from(p.Number)
}

/// An inter-processor interrupt to every processor running a thread of the
/// process, with a memory barrier on each.
pub fn flush_process_write_buffers() {
    // SAFETY: no arguments.
    unsafe { FlushProcessWriteBuffers() }
}

/// Sets the Windows priority of thread `tid` (a Windows id).
pub fn set_thread_priority(tid: u32, priority: i32) -> SysResult<()> {
    // SAFETY: opens a new handle that `h` owns.
    let h = unsafe { OpenThread(THREAD_SET_LIMITED_INFORMATION, false, tid) }
        .map(OwnedHandle::from_raw)
        .map_err(|_| Errno::ESRCH)?;
    // SAFETY: a live thread handle with set access.
    unsafe { SetThreadPriority(h.raw(), THREAD_PRIORITY(priority)) }.map_err(Errno::from)
}

/// Whether each page starting at `addr` is resident (in the working set).
pub fn resident(addr: usize, pages: usize) -> SysResult<Vec<bool>> {
    let mut out = Vec::with_capacity(pages);
    working_set(addr, pages, |flags| out.push(flags & 1 != 0))?;
    Ok(out)
}

/// The memory of a range that is resident, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Pages of this process alone, that nothing else can share.
    pub private: u64,
    /// Pages that can be shared and that no other process has now.
    pub single: u64,
    /// Pages other processes have too (or this one a second time).
    pub shared: u64,
    /// This process's part of `shared`: each page divided by how many have
    /// it. Windows counts up to seven.
    pub shared_part: u64,
}

impl Usage {
    pub fn add(&mut self, o: &Usage) {
        self.private += o.private;
        self.single += o.single;
        self.shared += o.shared;
        self.shared_part += o.shared_part;
    }

    /// Counts a page by its `PSAPI_WORKING_SET_EX_BLOCK`: `Valid` is bit 0,
    /// `ShareCount` bits 1 to 3, `Shared` bit 15.
    fn count(&mut self, flags: usize) {
        const PAGE: u64 = 4096;
        if flags & 1 == 0 {
            return;
        }
        let sharers = (flags >> 1 & 7) as u64;
        if flags >> 15 & 1 == 0 {
            self.private += PAGE;
        } else if sharers <= 1 {
            self.single += PAGE;
        } else {
            self.shared += PAGE;
            self.shared_part += PAGE / sharers;
        }
    }
}

/// What of `[start, end)` is resident. Only committed memory is asked
/// about: reservations can be large. A range that changes meanwhile counts
/// as far as it could be asked.
pub fn usage(start: usize, end: usize) -> Usage {
    let mut u = Usage::default();
    let mut at = start;
    while at < end {
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `m` is a writable structure of the size passed; the call
        // only queries the address space.
        let n = unsafe {
            VirtualQuery(
                Some(at as *const c_void),
                &mut m,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if n == 0 || next <= at {
            break;
        }
        let stop = next.min(end);
        if m.State == MEM_COMMIT {
            let _ = working_set(at, (stop - at).div_ceil(4096), |f| u.count(f));
        }
        at = stop;
    }
    u
}

/// Calls `page` with the attributes Windows gives of each page starting at
/// `addr`, asked in chunks of 4096 pages.
fn working_set(addr: usize, pages: usize, mut page: impl FnMut(usize)) -> SysResult<()> {
    const CHUNK: usize = 4096;
    let mut v: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = Vec::with_capacity(CHUNK.min(pages));
    let mut done = 0;
    while done < pages {
        let n = (pages - done).min(CHUNK);
        v.clear();
        v.extend((0..n).map(|i| PSAPI_WORKING_SET_EX_INFORMATION {
            VirtualAddress: (addr + (done + i) * 4096) as *mut c_void,
            ..Default::default()
        }));
        // SAFETY: `v` is a writable array of the size passed; the call only
        // queries the address space.
        unsafe {
            QueryWorkingSetEx(
                GetCurrentProcess(),
                v.as_mut_ptr().cast::<c_void>(),
                (v.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        }
        .map_err(|_| Errno::ENOMEM)?;
        for e in &v {
            // SAFETY: the Flags view of the attribute union, which is always
            // initialized.
            page(unsafe { e.VirtualAttributes.Flags });
        }
        done += n;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page's attributes: valid, `sharers` of it, shareable or not.
    fn page(sharers: usize, shareable: bool) -> usize {
        1 | sharers << 1 | usize::from(shareable) << 15
    }

    #[test]
    fn pages_count_by_who_has_them() {
        let mut u = Usage::default();
        u.count(0);
        u.count(page(3, true) & !1);
        assert_eq!(u, Usage::default(), "not resident");
        u.count(page(0, false));
        u.count(page(1, true));
        u.count(page(2, true));
        u.count(page(4, true));
        assert_eq!(
            u,
            Usage {
                private: 4096,
                single: 4096,
                shared: 2 * 4096,
                shared_part: 2048 + 1024,
            }
        );
        let mut two = u;
        two.add(&u);
        assert_eq!((two.private, two.shared_part), (8192, 6144));
    }
}
