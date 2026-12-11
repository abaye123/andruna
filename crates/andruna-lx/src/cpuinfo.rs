//! `/proc/cpuinfo`: the PC's processor, from the processor itself (CPUID
//! on x86_64) or from what Windows says about it (arm64).
//!
//! # Deviations from Linux
//!
//! - x86_64: only the fields the processor states are given; the topology
//!   (`physical id`, `cpu cores`), the cache size, the microcode revision
//!   and `bogomips` are left out rather than guessed. `cpu MHz` is the base
//!   frequency, when the processor states one. `flags` has the flags of the
//!   standard feature leaves.
//! - arm64: `Features` only. Windows does not give programs the identification
//!   register, so `CPU implementer` and the fields after it are left out.

/// `/proc/cpuinfo`.
pub fn proc_cpuinfo() -> Vec<u8> {
    let fields = fields();
    let mut s = String::new();
    for n in 0..crate::sys::thread::processor_count() {
        s.push_str(&format!("processor\t: {n}\n{fields}\n"));
    }
    s.into_bytes()
}

#[cfg(target_arch = "x86_64")]
fn fields() -> String {
    use core::arch::x86_64::__cpuid_count;
    use std::fmt::Write as _;

    // CPUID is always available on x86_64, and leaves past the highest one
    // are not asked for.
    let leaf = |n: u32| {
        #[allow(unused_unsafe)]
        // SAFETY: as above.
        let r = unsafe { __cpuid_count(n, 0) };
        [r.eax, r.ebx, r.ecx, r.edx]
    };
    let max = leaf(0)[0];
    let max_ext = leaf(0x8000_0000)[0];
    let text = |words: &[u32]| {
        let b: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let b = b.split(|&c| c == 0).next().unwrap_or_default();
        String::from_utf8_lossy(b).trim().to_owned()
    };
    let l0 = leaf(0);
    let l1 = leaf(1);
    let l7 = if max >= 7 { leaf(7) } else { [0; 4] };
    let e1 = if max_ext >= 0x8000_0001 {
        leaf(0x8000_0001)
    } else {
        [0; 4]
    };
    let (family, model, stepping) = signature(l1[0]);

    let mut s = String::new();
    let _ = writeln!(s, "vendor_id\t: {}", text(&[l0[1], l0[3], l0[2]]));
    let _ = writeln!(s, "cpu family\t: {family}\nmodel\t\t: {model}");
    if max_ext >= 0x8000_0004 {
        let brand: Vec<u32> = (0x8000_0002..=0x8000_0004).flat_map(leaf).collect();
        let _ = writeln!(s, "model name\t: {}", text(&brand));
    }
    let _ = writeln!(s, "stepping\t: {stepping}");
    if max >= 0x16 {
        let mhz = leaf(0x16)[0] & 0xffff;
        if mhz != 0 {
            let _ = writeln!(s, "cpu MHz\t\t: {mhz}.000");
        }
    }
    let _ = writeln!(s, "fpu\t\t: yes\ncpuid level\t: {max}\nwp\t\t: yes");
    let mut flags = Vec::new();
    names(l1[3], LEAF1_EDX, &mut flags);
    names(e1[3], EXT1_EDX, &mut flags);
    names(l1[2], LEAF1_ECX, &mut flags);
    names(e1[2], EXT1_ECX, &mut flags);
    names(l7[1], LEAF7_EBX, &mut flags);
    names(l7[2], LEAF7_ECX, &mut flags);
    let _ = writeln!(s, "flags\t\t: {}", flags.join(" "));
    let _ = writeln!(s, "clflush size\t: {}", ((l1[1] >> 8) & 0xff) * 8);
    if max_ext >= 0x8000_0008 {
        let a = leaf(0x8000_0008)[0];
        let _ = writeln!(
            s,
            "address sizes\t: {} bits physical, {} bits virtual",
            a & 0xff,
            (a >> 8) & 0xff
        );
    }
    s
}

/// Family, model and stepping of CPUID leaf 1's signature.
#[cfg(target_arch = "x86_64")]
fn signature(eax: u32) -> (u32, u32, u32) {
    let (mut family, mut model) = ((eax >> 8) & 0xf, (eax >> 4) & 0xf);
    if family == 6 || family == 15 {
        model |= ((eax >> 16) & 0xf) << 4;
    }
    if family == 15 {
        family += (eax >> 20) & 0xff;
    }
    (family, model, eax & 0xf)
}

#[cfg(target_arch = "x86_64")]
fn names(bits: u32, table: &[(u32, &'static str)], out: &mut Vec<&'static str>) {
    out.extend(
        table
            .iter()
            .filter(|(b, _)| bits & (1 << b) != 0)
            .map(|(_, n)| *n),
    );
}

// Bit numbers and the names Linux gives them (cpufeatures.h).
#[cfg(target_arch = "x86_64")]
const LEAF1_EDX: &[(u32, &str)] = &[
    (0, "fpu"),
    (1, "vme"),
    (2, "de"),
    (3, "pse"),
    (4, "tsc"),
    (5, "msr"),
    (6, "pae"),
    (7, "mce"),
    (8, "cx8"),
    (9, "apic"),
    (11, "sep"),
    (12, "mtrr"),
    (13, "pge"),
    (14, "mca"),
    (15, "cmov"),
    (16, "pat"),
    (17, "pse36"),
    (19, "clflush"),
    (23, "mmx"),
    (24, "fxsr"),
    (25, "sse"),
    (26, "sse2"),
    (28, "ht"),
];
#[cfg(target_arch = "x86_64")]
const LEAF1_ECX: &[(u32, &str)] = &[
    (0, "pni"),
    (1, "pclmulqdq"),
    (9, "ssse3"),
    (12, "fma"),
    (13, "cx16"),
    (19, "sse4_1"),
    (20, "sse4_2"),
    (21, "x2apic"),
    (22, "movbe"),
    (23, "popcnt"),
    (25, "aes"),
    (26, "xsave"),
    (28, "avx"),
    (29, "f16c"),
    (30, "rdrand"),
    (31, "hypervisor"),
];
#[cfg(target_arch = "x86_64")]
const EXT1_EDX: &[(u32, &str)] = &[
    (11, "syscall"),
    (20, "nx"),
    (26, "pdpe1gb"),
    (27, "rdtscp"),
    (29, "lm"),
];
#[cfg(target_arch = "x86_64")]
const EXT1_ECX: &[(u32, &str)] = &[
    (0, "lahf_lm"),
    (5, "abm"),
    (6, "sse4a"),
    (8, "3dnowprefetch"),
];
#[cfg(target_arch = "x86_64")]
const LEAF7_EBX: &[(u32, &str)] = &[
    (0, "fsgsbase"),
    (3, "bmi1"),
    (5, "avx2"),
    (7, "smep"),
    (8, "bmi2"),
    (9, "erms"),
    (16, "avx512f"),
    (17, "avx512dq"),
    (18, "rdseed"),
    (19, "adx"),
    (20, "smap"),
    (21, "avx512ifma"),
    (23, "clflushopt"),
    (24, "clwb"),
    (28, "avx512cd"),
    (29, "sha_ni"),
    (30, "avx512bw"),
    (31, "avx512vl"),
];
#[cfg(target_arch = "x86_64")]
const LEAF7_ECX: &[(u32, &str)] = &[
    (1, "avx512vbmi"),
    (2, "umip"),
    (8, "gfni"),
    (9, "vaes"),
    (10, "vpclmulqdq"),
    (22, "rdpid"),
];

#[cfg(target_arch = "aarch64")]
fn fields() -> String {
    use windows::Win32::System::Threading::{
        IsProcessorFeaturePresent, PF_ARM_V8_CRC32_INSTRUCTIONS_AVAILABLE,
        PF_ARM_V8_CRYPTO_INSTRUCTIONS_AVAILABLE, PF_ARM_V81_ATOMIC_INSTRUCTIONS_AVAILABLE,
        PF_ARM_V82_DP_INSTRUCTIONS_AVAILABLE,
    };
    // SAFETY: feature queries without pointers.
    let has = |f| unsafe { IsProcessorFeaturePresent(f) }.as_bool();
    // The features AT_HWCAP names (andruna-linker). FP and ASIMD are
    // mandatory on Windows on arm64.
    let mut f = vec!["fp", "asimd"];
    if has(PF_ARM_V8_CRYPTO_INSTRUCTIONS_AVAILABLE) {
        f.extend(["aes", "pmull", "sha1", "sha2"]);
    }
    if has(PF_ARM_V8_CRC32_INSTRUCTIONS_AVAILABLE) {
        f.push("crc32");
    }
    if has(PF_ARM_V81_ATOMIC_INSTRUCTIONS_AVAILABLE) {
        f.push("atomics");
    }
    if has(PF_ARM_V82_DP_INSTRUCTIONS_AVAILABLE) {
        f.push("asimddp");
    }
    format!("Features\t: {}\n", f.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_block_for_each_processor() {
        let s = String::from_utf8(proc_cpuinfo()).unwrap();
        let blocks: Vec<&str> = s.split_terminator("\n\n").collect();
        assert_eq!(blocks.len(), crate::sys::thread::processor_count(), "{s}");
        for (n, b) in blocks.iter().enumerate() {
            assert!(b.starts_with(&format!("processor\t: {n}\n")), "{b}");
            assert!(b.lines().all(|l| l.contains("\t: ")), "{b}");
        }
        #[cfg(target_arch = "x86_64")]
        {
            let flags = blocks[0]
                .lines()
                .find_map(|l| l.strip_prefix("flags\t\t: "))
                .unwrap();
            // The base set of x86_64.
            for f in ["fpu", "cx8", "cmov", "mmx", "fxsr", "sse", "sse2", "lm"] {
                assert!(flags.split(' ').any(|x| x == f), "{f}: {flags}");
            }
            assert_eq!(
                flags.split(' ').any(|x| x == "avx2"),
                std::arch::is_x86_feature_detected!("avx2")
            );
        }
        #[cfg(target_arch = "aarch64")]
        assert!(blocks[0].contains("Features\t: fp asimd"), "{s}");
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn signatures() {
        // Documented examples: Ice Lake client and Zen 3.
        assert_eq!(signature(0x706e5), (6, 0x7e, 5));
        assert_eq!(signature(0xa20f10), (25, 0x21, 0));
    }
}
