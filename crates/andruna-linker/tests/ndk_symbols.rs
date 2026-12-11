//! The NDK's symbol lists: every function AOSP's `libmediandk.map.txt` names
//! is exported by the libmediandk.so Andruna ships (ADR 0198), so that an
//! app linked against the NDK's stub of any API level up to the pinned one
//! finds what it needs.
//!
//! Needs stages framework and framework-java (`cargo xtask fetch-guest`);
//! without them the test reports that and passes, unless
//! `ANDRUNA_REQUIRE_FRAMEWORK=1` makes that a failure.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use andruna_linker::elf::{Ehdr, Shdr, Sym, read_at};

const SHT_DYNSYM: u32 = 11;

fn out() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../out")
}

/// The file's bytes, or None (skipped) when it is missing.
fn read(path: &Path) -> Option<Vec<u8>> {
    if let Ok(b) = std::fs::read(path) {
        return Some(b);
    }
    if std::env::var_os("ANDRUNA_REQUIRE_FRAMEWORK").is_some() {
        panic!("{} is missing; run cargo xtask fetch-guest", path.display());
    }
    eprintln!("skipped: {} is missing", path.display());
    None
}

/// The names under `global:` in a symbol list.
fn wanted(map: &str) -> BTreeSet<String> {
    let mut global = false;
    let mut names = BTreeSet::new();
    for line in map.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        match line {
            "global:" => global = true,
            "local:" => global = false,
            _ if global => {
                names.extend(line.strip_suffix(';').map(|n| n.trim().to_string()));
            }
            _ => {}
        }
    }
    names
}

/// The names a shared object defines in its dynamic symbol table.
fn exported(so: &[u8]) -> BTreeSet<String> {
    let eh: Ehdr = read_at(so, 0).expect("an ELF header");
    let section = |i: u64| -> Shdr {
        read_at(so, eh.e_shoff + i * u64::from(eh.e_shentsize)).expect("a section header")
    };
    let dynsym = (0..u64::from(eh.e_shnum))
        .map(section)
        .find(|s| s.sh_type == SHT_DYNSYM)
        .expect("a dynamic symbol table");
    let strings = section(u64::from(dynsym.sh_link)).sh_offset as usize;
    let size = std::mem::size_of::<Sym>() as u64;
    (0..dynsym.sh_size / size)
        .filter_map(|i| read_at::<Sym>(so, dynsym.sh_offset + i * size))
        .filter(|s| s.is_defined())
        .map(|s| {
            let name = &so[strings + s.st_name as usize..];
            let end = name
                .iter()
                .position(|b| *b == 0)
                .expect("a terminated name");
            String::from_utf8_lossy(&name[..end]).into_owned()
        })
        .collect()
}

#[test]
fn libmediandk_exports_the_ndk_symbol_list() {
    let arch = if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "arm64"
    };
    let map = out().join("framework/deps/frameworks/av/media/ndk/libmediandk.map.txt");
    let so = out().join(format!("guest/{arch}/art-root/lib64/libmediandk.so"));
    let (Some(map), Some(so)) = (read(&map), read(&so)) else {
        return;
    };
    let want = wanted(&String::from_utf8(map).expect("UTF-8"));
    assert!(want.len() > 300, "only {} names in the list", want.len());
    let have = exported(&so);
    let missing: Vec<&String> = want.difference(&have).collect();
    assert!(
        missing.is_empty(),
        "{} of {} symbols missing: {missing:?}",
        missing.len(),
        want.len()
    );
}
