//! Symbol archives and symbolized crash reports
//! (docs/plan/phase4/symbols.md, ADR 0043).
//!
//! - `symbols add` splits the DWARF of shipped guest ELF files off with
//!   `llvm-objcopy --only-keep-debug` into `<dir>/.build-id/xx/yyyy.debug`
//!   (the GNU build id layout), keeps a copy of PE images that carry DWARF
//!   under `<dir>/pe/<name>/<CodeView id>/<name>`, and with `--strip`
//!   strips the debug sections of the shipped files (`llvm-strip
//!   --strip-debug`; `.symtab` stays). Every file gets a row in
//!   `<dir>/manifest.tsv`.
//! - `symbols pack` writes the directory as a zip archive.
//! - `symbolize` reads a crash report (andruna-linker's frames, as written
//!   on standard error, in sysd's log or in a problem report .zip) and
//!   prints function, file and line for every frame it can resolve with
//!   llvm-symbolizer, and why for every frame it cannot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::util::{self, Context, Error, Result};

pub const MANIFEST: &str = "manifest.tsv";
const MANIFEST_HEADER: &str = "# Andruna symbol archive. Columns: kind (elf, pe, pdb), id (GNU build id, CodeView id, or none), shipped size in bytes, debug file size in bytes, installed path, archive path (- when nothing is archived)";

/// llvm-mingw's tools.
struct Tools {
    objcopy: PathBuf,
    strip: PathBuf,
    symbolizer: PathBuf,
}

fn tools() -> Result<Tools> {
    let bin = crate::toolchain::llvm_mingw_dir(None).join("bin");
    let t = Tools {
        objcopy: bin.join(crate::aosp_build::exe("llvm-objcopy")),
        strip: bin.join(crate::aosp_build::exe("llvm-strip")),
        symbolizer: bin.join(crate::aosp_build::exe("llvm-symbolizer")),
    };
    for p in [&t.objcopy, &t.strip, &t.symbolizer] {
        if !p.is_file() {
            return Err(Error::msg(format!(
                "{} not found; run `cargo xtask toolchain` or set {}",
                p.display(),
                crate::toolchain::ENV_VAR
            )));
        }
    }
    Ok(t)
}

/// The tar.exe that ships with Windows (bsdtar, which reads and writes zip
/// archives), by full path so a GNU tar on PATH is not used.
fn tar() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32")
        .join("tar.exe")
}

// ---------------------------------------------------------------------------
// Object files
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Elf,
    Pe,
    Pdb,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Elf => "elf",
            Kind::Pe => "pe",
            Kind::Pdb => "pdb",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ObjInfo {
    pub kind: Kind,
    /// GNU build id (lowercase hex) or CodeView id (uppercase, symbol
    /// store style).
    pub id: Option<String>,
    pub has_dwarf: bool,
    /// The preferred image base of a PE image (0 for ELF).
    pub image_base: u64,
}

fn read_at(f: &mut File, off: u64, len: usize) -> Option<Vec<u8>> {
    if len > 64 << 20 {
        return None;
    }
    let mut v = vec![0u8; len];
    f.seek(SeekFrom::Start(off)).ok()?;
    f.read_exact(&mut v).ok()?;
    Some(v)
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

fn cstr(b: &[u8], off: usize) -> &[u8] {
    let s = b.get(off..).unwrap_or_default();
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

/// What kind of file `path` is, its build id and whether it has DWARF.
pub fn inspect(path: &Path) -> Result<ObjInfo> {
    let mut f = File::open(path).context(|| format!("cannot open {}", path.display()))?;
    let head = read_at(&mut f, 0, 64).unwrap_or_default();
    let bad = |what: &str| Error::msg(format!("{}: {what}", path.display()));
    if head.starts_with(b"\x7fELF") {
        return elf_info(&mut f, &head)
            .ok_or_else(|| bad("not a valid 64-bit little-endian ELF file"));
    }
    if head.starts_with(b"MZ") {
        return pe_info(&mut f, &head).ok_or_else(|| bad("not a valid PE32+ image"));
    }
    if head.starts_with(b"BSJB")
        || path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pdb"))
    {
        return Ok(ObjInfo {
            kind: Kind::Pdb,
            id: None,
            has_dwarf: false,
            image_base: 0,
        });
    }
    Err(bad("neither an ELF file, a PE image nor a PDB"))
}

fn elf_info(f: &mut File, eh: &[u8]) -> Option<ObjInfo> {
    // ELFCLASS64, ELFDATA2LSB.
    if eh.get(4) != Some(&2) || eh.get(5) != Some(&1) {
        return None;
    }
    let phoff = u64_at(eh, 32)?;
    let shoff = u64_at(eh, 40)?;
    let (phentsize, phnum) = (u16_at(eh, 54)? as usize, u16_at(eh, 56)? as usize);
    let (shentsize, shnum, shstrndx) = (
        u16_at(eh, 58)? as usize,
        u16_at(eh, 60)? as usize,
        u16_at(eh, 62)? as usize,
    );
    let mut id = None;
    if phoff != 0 && phentsize == 56 {
        let ph = read_at(f, phoff, phnum * 56)?;
        for p in ph.chunks_exact(56) {
            // PT_NOTE
            if u32_at(p, 0)? != 4 {
                continue;
            }
            let notes = read_at(f, u64_at(p, 8)?, u64_at(p, 32)? as usize)?;
            if let Some(b) = gnu_build_id(&notes) {
                id = Some(util::hex(b));
                break;
            }
        }
    }
    let mut has_dwarf = false;
    if shoff != 0 && shentsize == 64 && shstrndx < shnum {
        let sh = read_at(f, shoff, shnum * 64)?;
        let strs = &sh[shstrndx * 64..shstrndx * 64 + 64];
        let names = read_at(f, u64_at(strs, 24)?, u64_at(strs, 32)? as usize)?;
        has_dwarf = sh.chunks_exact(64).any(|s| {
            // SHT_NOBITS sections of a debug file carry no data.
            u32_at(s, 4) != Some(8)
                && u32_at(s, 0).is_some_and(|n| cstr(&names, n as usize) == b".debug_info")
        });
    }
    Some(ObjInfo {
        kind: Kind::Elf,
        id,
        has_dwarf,
        image_base: 0,
    })
}

/// The descriptor of the `NT_GNU_BUILD_ID` note in a note segment.
pub fn gnu_build_id(mut notes: &[u8]) -> Option<&[u8]> {
    let pad = |n: usize| n.checked_add(3).map(|n| n & !3);
    while notes.len() >= 12 {
        let namesz = u32_at(notes, 0)? as usize;
        let descsz = u32_at(notes, 4)? as usize;
        let ty = u32_at(notes, 8)?;
        let name_end = 12usize.checked_add(pad(namesz)?)?;
        let desc_end = name_end.checked_add(descsz)?;
        if desc_end > notes.len() {
            return None;
        }
        if ty == 3 && notes[12..12 + namesz] == *b"GNU\0" && descsz > 0 {
            return Some(&notes[name_end..desc_end]);
        }
        notes = notes.get(name_end.checked_add(pad(descsz)?)?..)?;
    }
    None
}

fn pe_info(f: &mut File, dos: &[u8]) -> Option<ObjInfo> {
    let pe = u32_at(dos, 0x3c)? as u64;
    let h = read_at(f, pe, 24 + 240)?;
    if &h[..4] != b"PE\0\0" {
        return None;
    }
    let nsections = u16_at(&h, 6)? as usize;
    let symtab = u32_at(&h, 12)? as u64;
    let nsyms = u32_at(&h, 16)? as u64;
    let opt_size = u16_at(&h, 20)? as u64;
    let opt = 24;
    if u16_at(&h, opt)? != 0x20b {
        return None;
    }
    let image_base = u64_at(&h, opt + 24)?;
    let mut id = None;
    if u32_at(&h, opt + 108)? > 6 {
        let dir_rva = u32_at(&h, opt + 112 + 48)?;
        let dir_size = u32_at(&h, opt + 112 + 52)? as usize;
        if dir_rva != 0 && dir_size <= 28 * 64 {
            // The debug directory's file offset, from the section table.
            let sec = read_at(f, pe + 24 + opt_size, nsections * 40)?;
            let off = sec.chunks_exact(40).find_map(|s| {
                let (va, vsize, raw) = (u32_at(s, 12)?, u32_at(s, 8)?, u32_at(s, 20)?);
                (dir_rva >= va && dir_rva < va + vsize).then(|| (dir_rva - va + raw) as u64)
            });
            if let Some(off) = off {
                let entries = read_at(f, off, dir_size)?;
                for e in entries.chunks_exact(28) {
                    let (ty, len, ptr) = (u32_at(e, 12)?, u32_at(e, 16)?, u32_at(e, 24)?);
                    if ty != 2 || len < 24 {
                        continue;
                    }
                    let cv = read_at(f, ptr as u64, 24)?;
                    if &cv[..4] == b"RSDS" {
                        id = Some(format_codeview_id(
                            cv[4..20].try_into().ok()?,
                            u32_at(&cv, 20)?,
                        ));
                        break;
                    }
                }
            }
        }
    }
    // Section names longer than 8 bytes (`.debug_info`) are `/<offset>`
    // into the string table after the COFF symbol table.
    let sec = read_at(f, pe + 24 + opt_size, nsections * 40)?;
    let strtab = if symtab != 0 {
        let at = symtab + nsyms * 18;
        read_at(f, at, 4)
            .and_then(|n| u32_at(&n, 0))
            .and_then(|n| read_at(f, at, n as usize))
            .unwrap_or_default()
    } else {
        vec![]
    };
    let has_dwarf = sec.chunks_exact(40).any(|s| {
        let raw = cstr(&s[..8], 0);
        let name = match raw.strip_prefix(b"/") {
            Some(n) => std::str::from_utf8(n)
                .ok()
                .and_then(|n| n.parse::<usize>().ok())
                .map(|o| cstr(&strtab, o))
                .unwrap_or_default(),
            None => raw,
        };
        name == b".debug_info"
    });
    Some(ObjInfo {
        kind: Kind::Pe,
        id,
        has_dwarf,
        image_base,
    })
}

/// A `GUID` and age as the Windows symbol store names them (and as
/// andruna-linker prints them as `pdb-id=`).
pub fn format_codeview_id(g: [u8; 16], age: u32) -> String {
    let mut s = format!(
        "{:08X}{:04X}{:04X}",
        u32::from_le_bytes([g[0], g[1], g[2], g[3]]),
        u16::from_le_bytes([g[4], g[5]]),
        u16::from_le_bytes([g[6], g[7]])
    );
    for b in &g[8..] {
        s.push_str(&format!("{b:02X}"));
    }
    s.push_str(&format!("{age:X}"));
    s
}

// ---------------------------------------------------------------------------
// Archive
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: String,
    pub id: String,
    pub size: u64,
    pub debug_size: u64,
    /// Path relative to the install folder, with `\`.
    pub installed: String,
    /// Path relative to the archive root, with `/`, or `-`.
    pub archived: String,
}

impl Entry {
    fn line(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            self.kind, self.id, self.size, self.debug_size, self.installed, self.archived
        )
    }

    fn parse(line: &str) -> Option<Self> {
        let c: Vec<&str> = line.split('\t').collect();
        if c.len() != 6 {
            return None;
        }
        Some(Self {
            kind: c[0].into(),
            id: c[1].into(),
            size: c[2].parse().ok()?,
            debug_size: c[3].parse().ok()?,
            installed: c[4].into(),
            archived: c[5].into(),
        })
    }
}

pub fn read_manifest(dir: &Path) -> Result<Vec<Entry>> {
    let p = dir.join(MANIFEST);
    let text = fs::read_to_string(&p).context(|| format!("cannot read {}", p.display()))?;
    Ok(text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(Entry::parse)
        .collect())
}

/// Adds `files` (below `root`, the install folder as staged) to the
/// symbol directory `dir`; with `strip`, strips their debug sections
/// afterwards.
pub fn add(dir: &Path, root: &Path, strip: bool, files: &[PathBuf]) -> Result<Vec<Entry>> {
    let t = tools()?;
    fs::create_dir_all(dir)?;
    let mut existing = if dir.join(MANIFEST).is_file() {
        read_manifest(dir)?
    } else {
        vec![]
    };
    let archived: HashSet<String> = existing.iter().map(|e| e.archived.clone()).collect();
    let root = std::path::absolute(root)?;
    let mut added = vec![];
    let mut to_strip = vec![];
    for file in files {
        let file = std::path::absolute(file)?;
        let installed = file
            .strip_prefix(&root)
            .map_err(|_| {
                Error::msg(format!(
                    "{} is not below {}",
                    file.display(),
                    root.display()
                ))
            })?
            .to_string_lossy()
            .replace('/', "\\");
        let info = inspect(&file)?;
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = info.id.clone().unwrap_or_else(|| "none".into());
        let rel = match (info.kind, &info.id) {
            (Kind::Elf, _) if !info.has_dwarf => None,
            (Kind::Elf, Some(id)) if id.len() > 2 => {
                Some(format!(".build-id/{}/{}.debug", &id[..2], &id[2..]))
            }
            (Kind::Elf, _) => {
                // Linked without --build-id: kept by path, and a report can
                // only be matched to it by file name.
                eprintln!(
                    "warning: {} has no GNU build id (link with -Wl,--build-id=sha1)",
                    file.display()
                );
                Some(format!("elf/{}.debug", installed.replace('\\', "/")))
            }
            (Kind::Pe, _) if !info.has_dwarf => None,
            (Kind::Pe, _) => Some(format!("pe/{name}/{id}/{name}")),
            (Kind::Pdb, _) => Some(format!("dotnet/{}", installed.replace('\\', "/"))),
        };
        if let Some(rel) = &rel
            && !archived.contains(rel)
            && !added.iter().any(|e: &Entry| &e.archived == rel)
        {
            let dst = dir.join(rel);
            fs::create_dir_all(dst.parent().expect("archive paths have a directory"))?;
            match info.kind {
                Kind::Elf => util::run(
                    Command::new(&t.objcopy)
                        .arg("--only-keep-debug")
                        .arg(&file)
                        .arg(&dst),
                )?,
                Kind::Pe | Kind::Pdb => {
                    fs::copy(&file, &dst).context(|| format!("cannot copy {}", file.display()))?;
                }
            }
        }
        let shipped_by_strip = strip && info.has_dwarf && info.kind != Kind::Pdb;
        if shipped_by_strip {
            to_strip.push(file.clone());
        }
        added.push(Entry {
            kind: info.kind.name().into(),
            id,
            size: 0,
            debug_size: rel
                .as_ref()
                .and_then(|r| fs::metadata(dir.join(r)).ok())
                .map_or(0, |m| m.len()),
            installed,
            archived: rel.unwrap_or_else(|| "-".into()),
        });
    }
    for batch in to_strip.chunks(50) {
        util::run(Command::new(&t.strip).arg("--strip-debug").args(batch))?;
    }
    for (e, file) in added.iter_mut().zip(files) {
        e.size = fs::metadata(file).map_or(0, |m| m.len());
    }
    // Stripping keeps the build id: check it, since the archive is useless
    // otherwise.
    for (e, file) in added.iter().zip(files) {
        if e.kind != "pdb" && e.id != "none" {
            let after = inspect(file)?;
            if after.id.as_deref() != Some(e.id.as_str()) {
                return Err(Error::msg(format!(
                    "{}: the id changed from {} to {:?} when stripped",
                    file.display(),
                    e.id,
                    after.id
                )));
            }
        }
    }
    existing.extend(added.iter().cloned());
    let mut text = String::from(MANIFEST_HEADER);
    text.push('\n');
    for e in &existing {
        text.push_str(&e.line());
        text.push('\n');
    }
    fs::write(dir.join(MANIFEST), text)?;
    Ok(added)
}

/// Writes the symbol directory `dir` as the zip archive `out`.
pub fn pack(dir: &Path, out: &Path) -> Result<u64> {
    let entries = read_manifest(dir)?;
    if let Some(p) = out.parent() {
        fs::create_dir_all(p)?;
    }
    if out.exists() {
        fs::remove_file(out)?;
    }
    util::run(
        Command::new(tar())
            .arg("--format")
            .arg("zip")
            .arg("-cf")
            .arg(out)
            .arg("-C")
            .arg(dir)
            .arg("."),
    )?;
    let size = fs::metadata(out)?.len();
    let without_id = entries
        .iter()
        .filter(|e| e.id == "none" && e.kind != "pdb")
        .count();
    println!(
        "{}: {} files ({} archived, {} without a build id), {:.1} MiB",
        out.display(),
        entries.len(),
        entries.iter().filter(|e| e.archived != "-").count(),
        without_id,
        size as f64 / (1024.0 * 1024.0)
    );
    Ok(size)
}

// ---------------------------------------------------------------------------
// Crash reports
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Module {
    /// A guest ELF object: name, offset (ELF virtual address).
    Elf { name: String, offset: u64 },
    /// A host PE image: file name, offset from the image base.
    Host { name: String, offset: u64 },
    /// An address in no known module.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub index: u32,
    pub addr: String,
    pub module: Module,
    /// `build-id=` or `pdb-id=`, `None` for `none` or a report without it.
    pub id: Option<String>,
    pub path: Option<String>,
    /// The nearest `.symtab` symbol the report gave.
    pub symbol: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Crash {
    pub header: Option<String>,
    pub frames: Vec<Frame>,
}

/// The values of a logfmt line (`k=v k="quoted \"value\""`).
pub fn logfmt_values(line: &str) -> Vec<String> {
    let mut out = vec![];
    let b: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < b.len() {
        // key
        while i < b.len() && b[i] != '=' && b[i] != ' ' {
            i += 1;
        }
        if i >= b.len() || b[i] == ' ' {
            i += 1;
            continue;
        }
        i += 1;
        let mut v = String::new();
        if i < b.len() && b[i] == '"' {
            i += 1;
            while i < b.len() && b[i] != '"' {
                if b[i] == '\\' && i + 1 < b.len() {
                    i += 1;
                    match b[i] {
                        'n' => v.push('\n'),
                        'r' => v.push('\r'),
                        't' => v.push('\t'),
                        'u' if b.get(i + 1) == Some(&'{') => {
                            let end = b[i..].iter().position(|&c| c == '}').map(|p| i + p);
                            if let Some(end) = end {
                                let hex: String = b[i + 2..end].iter().collect();
                                if let Some(c) =
                                    u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                                {
                                    v.push(c);
                                }
                                i = end;
                            }
                        }
                        c => v.push(c),
                    }
                } else {
                    v.push(b[i]);
                }
                i += 1;
            }
            i += 1;
        } else {
            while i < b.len() && b[i] != ' ' {
                v.push(b[i]);
                i += 1;
            }
        }
        out.push(v);
    }
    out
}

/// The report lines in a text: plain lines, and the values of logfmt lines
/// (sysd's log), split at newlines and at ` | ` (how sysd joins a crash
/// summary into one log field).
fn report_lines(text: &str) -> Vec<String> {
    let mut out = vec![];
    for line in text.lines() {
        if line.starts_with("ts=") {
            // Only the report's own lines: the other fields of a log line
            // (time, level, event) would end a crash in the middle.
            for v in logfmt_values(line) {
                for l in v.split('\n').flat_map(|l| l.split(" | ")) {
                    if is_report_line(l) {
                        out.push(l.to_string());
                    }
                }
            }
        } else {
            out.push(line.to_string());
        }
    }
    out
}

/// A header, access or frame line of an andruna-linker crash report.
fn is_report_line(line: &str) -> bool {
    let l = strip_prefix(line);
    [
        "guest fault ",
        "host fault ",
        "guest abort ",
        "host abort ",
        "read from address",
        "write to address",
        "#",
    ]
    .iter()
    .any(|p| l.starts_with(p))
}

fn strip_prefix(line: &str) -> &str {
    let l = line.trim();
    l.strip_prefix("[andruna-linker]").map_or(l, str::trim)
}

fn parse_hex(s: &str) -> Option<u64> {
    u64::from_str_radix(s.strip_prefix("0x")?, 16).ok()
}

/// One frame line: `#<n> <addr> <module>+<off> [(sym+off)] [build-id=<id>]
/// [path=<file>]`, `#<n> <addr> host <image>+<off> pdb-id=<id> path=<file>`
/// or `#<n> <addr> (host)`.
pub fn parse_frame(line: &str) -> Option<Frame> {
    let l = strip_prefix(line);
    let rest = l.strip_prefix('#')?;
    let (index, rest) = rest.split_once(' ')?;
    let index: u32 = index.parse().ok()?;
    let (addr, rest) = rest.split_once(' ').unwrap_or((rest, ""));
    parse_hex(addr)?;
    // `path=` runs to the end of the line (a path may contain spaces).
    let (rest, path) = match rest.find(" path=") {
        Some(p) => (&rest[..p], Some(rest[p + 6..].to_string())),
        None => (rest, None),
    };
    let mut id = None;
    let mut words = vec![];
    for w in rest.split(' ').filter(|w| !w.is_empty()) {
        if let Some(v) = w
            .strip_prefix("build-id=")
            .or_else(|| w.strip_prefix("pdb-id="))
        {
            id = (v != "none").then(|| v.to_string());
        } else {
            words.push(w);
        }
    }
    let split_module = |w: &str| -> Option<(String, u64)> {
        let (n, o) = w.rsplit_once('+')?;
        Some((n.to_string(), parse_hex(o)?))
    };
    let (module, symbol) = match words.as_slice() {
        ["(host)", ..] | [] => (Module::Unknown, None),
        ["host", m, ..] => {
            let (name, offset) = split_module(m)?;
            (Module::Host { name, offset }, None)
        }
        [m, sym @ ..] => {
            let (name, offset) = split_module(m)?;
            let symbol = sym
                .first()
                .map(|s| s.trim_start_matches('(').trim_end_matches(')').to_string());
            (Module::Elf { name, offset }, symbol)
        }
    };
    Some(Frame {
        index,
        addr: addr.to_string(),
        module,
        id,
        path,
        symbol,
    })
}

/// The crashes in a text, each once (a crash is in a problem report
/// several times: the app's output in the log, the crash summary).
pub fn parse_report(text: &str) -> Vec<Crash> {
    let mut crashes: Vec<Crash> = vec![];
    let mut cur: Option<Crash> = None;
    for line in report_lines(text) {
        let l = strip_prefix(&line);
        if ["guest fault ", "host fault ", "guest abort ", "host abort "]
            .iter()
            .any(|p| l.starts_with(p))
        {
            crashes.extend(cur.take());
            cur = Some(Crash {
                header: Some(l.to_string()),
                frames: vec![],
            });
        } else if let Some(f) = parse_frame(&line) {
            let c = cur.get_or_insert_with(Crash::default);
            if f.index == 0 && !c.frames.is_empty() {
                // A new walk without a header line.
                crashes.push(std::mem::take(c));
            }
            c.frames.push(f);
        } else if l.starts_with("read from address") || l.starts_with("write to address") {
        } else if cur.as_ref().is_some_and(|c| !c.frames.is_empty()) {
            crashes.extend(cur.take());
        }
    }
    crashes.extend(cur);
    // The same crash appears in several places, sometimes with fewer frames
    // (the crash summary keeps the first ones): keep the longest of each.
    let key = |c: &Crash| (c.header.clone(), c.frames.first().map(|f| f.addr.clone()));
    let mut best: Vec<Crash> = vec![];
    for c in crashes
        .into_iter()
        .filter(|c| !c.frames.is_empty() || c.header.is_some())
    {
        match best.iter_mut().find(|b| key(b) == key(&c)) {
            Some(b) if b.frames.len() < c.frames.len() => *b = c,
            Some(_) => {}
            None => best.push(c),
        }
    }
    best
}

// ---------------------------------------------------------------------------
// Symbolizing
// ---------------------------------------------------------------------------

/// A function and its location, as llvm-symbolizer prints them (inlined
/// frames first, the outermost function last).
pub type Location = Vec<(String, String)>;

/// llvm-symbolizer's output for `n` addresses: a block per address,
/// function and `file:line:column` lines, blocks separated by blank lines.
pub fn parse_symbolizer_output(out: &str, n: usize) -> Vec<Location> {
    let mut blocks = vec![];
    let mut cur: Vec<&str> = vec![];
    for line in out.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            if !cur.is_empty() {
                blocks.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(line);
        }
    }
    if !cur.is_empty() {
        blocks.push(cur);
    }
    let mut v: Vec<Location> = blocks
        .into_iter()
        .map(|b| {
            b.chunks(2)
                .map(|p| {
                    (
                        p[0].to_string(),
                        p.get(1).copied().unwrap_or("??:0:0").to_string(),
                    )
                })
                .filter(|(f, l)| !(f == "??" && l.starts_with("??")))
                .collect()
        })
        .collect();
    v.resize(n, vec![]);
    v
}

/// A symbol source: an extracted archive directory and its manifest.
struct Source {
    dir: PathBuf,
    entries: Vec<Entry>,
}

/// Where a zip archive is extracted: `out/symbols/extracted/<stem>-<key>`,
/// the key naming its full path (two archives may share a file name).
fn extracted_dir(p: &Path) -> Result<PathBuf> {
    use std::hash::{Hash, Hasher};
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".into());
    let mut h = std::hash::DefaultHasher::new();
    std::path::absolute(p)?.hash(&mut h);
    Ok(util::repo_root()
        .join("out")
        .join("symbols")
        .join("extracted")
        .join(format!("{stem}-{:016x}", h.finish())))
}

/// Extracts a zip archive once (into [`extracted_dir`]).
fn open_source(p: &Path) -> Result<Source> {
    let dir = if p.is_dir() {
        p.to_path_buf()
    } else {
        let meta = fs::metadata(p).context(|| format!("cannot open {}", p.display()))?;
        let stamp = format!(
            "{}-{}",
            meta.len(),
            meta.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs())
        );
        let d = extracted_dir(p)?;
        if fs::read_to_string(d.join(".extracted")).ok().as_deref() != Some(stamp.as_str()) {
            util::remove_dir_all_if_exists(&d)?;
            fs::create_dir_all(&d)?;
            util::run(Command::new(tar()).arg("-xf").arg(p).arg("-C").arg(&d))?;
            fs::write(d.join(".extracted"), &stamp)?;
        }
        d
    };
    let entries = read_manifest(&dir)?;
    Ok(Source { dir, entries })
}

/// The text of a report: a file, or every text file in a .zip (a problem
/// report).
fn read_report(p: &Path) -> Result<String> {
    let is_zip = {
        let mut f = File::open(p).context(|| format!("cannot open {}", p.display()))?;
        let mut m = [0u8; 4];
        f.read_exact(&mut m).is_ok() && &m == b"PK\x03\x04"
    };
    if !is_zip {
        let b = fs::read(p)?;
        return Ok(String::from_utf8_lossy(&b).into_owned());
    }
    let d = util::repo_root()
        .join("out")
        .join("symbolize")
        .join(format!("report-{}", std::process::id()));
    util::remove_dir_all_if_exists(&d)?;
    fs::create_dir_all(&d)?;
    util::run(Command::new(tar()).arg("-xf").arg(p).arg("-C").arg(&d))?;
    let mut text = String::new();
    let mut stack = vec![d.clone()];
    let mut files = vec![];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                stack.push(e.path());
            } else {
                files.push(e.path());
            }
        }
    }
    files.sort();
    for f in files {
        let b = fs::read(&f)?;
        text.push_str(&String::from_utf8_lossy(&b));
        text.push('\n');
    }
    util::remove_dir_all_if_exists(&d)?;
    Ok(text)
}

/// What a frame resolves against.
#[derive(Clone, Debug)]
struct Target {
    obj: PathBuf,
    /// Added to the frame's offset (the image base of a PE image).
    base: u64,
    note: Option<String>,
}

fn file_name(p: &str) -> &str {
    p.rsplit(['\\', '/']).next().unwrap_or(p)
}

fn find_target(f: &Frame, sources: &[Source]) -> std::result::Result<Target, String> {
    let (name, is_elf) = match &f.module {
        Module::Elf { name, .. } => (name.as_str(), true),
        Module::Host { name, .. } => (name.as_str(), false),
        Module::Unknown => return Err("the address is in no module the report names".into()),
    };
    let kind = if is_elf { "elf" } else { "pe" };
    let archived = |s: &Source, e: &Entry| -> Option<Target> {
        let obj = s.dir.join(&e.archived);
        let base = if is_elf {
            0
        } else {
            inspect(&obj).ok()?.image_base
        };
        Some(Target {
            obj,
            base,
            note: None,
        })
    };
    if let Some(id) = &f.id {
        for s in sources {
            for e in &s.entries {
                if e.kind == kind && e.id.eq_ignore_ascii_case(id) {
                    if e.archived == "-" {
                        return Err(format!(
                            "{} ({id}) is in the archive without debug information",
                            e.installed
                        ));
                    }
                    if let Some(t) = archived(s, e) {
                        return Ok(t);
                    }
                }
            }
        }
        // The file named in the report, on this machine, when it is that
        // build and has debug information (a developer's own build).
        if let Some(p) = &f.path {
            let p = PathBuf::from(p);
            if let Ok(info) = inspect(&p)
                && info
                    .id
                    .as_deref()
                    .is_some_and(|i| i.eq_ignore_ascii_case(id))
                && info.has_dwarf
            {
                return Ok(Target {
                    obj: p,
                    base: info.image_base,
                    note: Some("from the file named in the report".into()),
                });
            }
        }
        let what = if is_elf { "build id" } else { "pdb id" };
        return Err(if sources.is_empty() {
            format!(
                "no symbol archive given, and no local file with {what} {id} and debug information"
            )
        } else {
            format!("{what} {id} is not in the symbol archives")
        });
    }
    // An older report without ids: by file name, when that is unambiguous.
    let matches: Vec<(&Source, &Entry)> = sources
        .iter()
        .flat_map(|s| s.entries.iter().map(move |e| (s, e)))
        .filter(|(_, e)| e.kind == kind && file_name(&e.installed).eq_ignore_ascii_case(name))
        .collect();
    match matches.as_slice() {
        [(s, e)] if e.archived != "-" => archived(s, e)
            .map(|mut t| {
                t.note = Some("matched by file name only: the report has no build id".into());
                t
            })
            .ok_or_else(|| format!("{} cannot be read", e.archived)),
        [] => Err("the report has no build id, and no archived file has this name".into()),
        _ => Err("the report has no build id, and several archived files have this name".into()),
    }
}

/// Resolves every frame of the crashes in `report` and prints them.
pub fn symbolize(report: &Path, symbols: &[PathBuf]) -> Result<String> {
    let t = tools()?;
    let text = read_report(report)?;
    let crashes = parse_report(&text);
    let mut sources = vec![];
    for s in symbols {
        sources.push(open_source(s)?);
    }
    let mut out = String::new();
    if crashes.is_empty() {
        out.push_str(&format!(
            "{}: no andruna-linker crash report found\n",
            report.display()
        ));
        return Ok(out);
    }
    // Every frame's target, then one llvm-symbolizer run per object.
    let mut targets: Vec<Vec<std::result::Result<Target, String>>> = vec![];
    let mut queries: BTreeMap<PathBuf, Vec<u64>> = BTreeMap::new();
    for c in &crashes {
        let mut v = vec![];
        for f in &c.frames {
            let t = find_target(f, &sources);
            if let Ok(t) = &t {
                queries
                    .entry(t.obj.clone())
                    .or_default()
                    .push(query_addr(f, t));
            }
            v.push(t);
        }
        targets.push(v);
    }
    let mut results: HashMap<(PathBuf, u64), Location> = HashMap::new();
    for (obj, addrs) in &queries {
        let mut cmd = Command::new(&t.symbolizer);
        cmd.arg(format!("--obj={}", obj.display()))
            .arg("--inlining")
            .arg("--functions=linkage")
            .arg("--demangle")
            .arg("--no-debuginfod");
        for a in addrs {
            cmd.arg(format!("{a:#x}"));
        }
        let o = util::output_raw(&mut cmd)?;
        for (a, loc) in addrs.iter().zip(parse_symbolizer_output(&o, addrs.len())) {
            results.insert((obj.clone(), *a), loc);
        }
    }
    for (c, ts) in crashes.iter().zip(&targets) {
        out.push_str(c.header.as_deref().unwrap_or("frames"));
        out.push('\n');
        for (f, t) in c.frames.iter().zip(ts) {
            let module = match &f.module {
                Module::Elf { name, offset } => format!("{name}+{offset:#x}"),
                Module::Host { name, offset } => format!("host {name}+{offset:#x}"),
                Module::Unknown => format!("{} (host)", f.addr),
            };
            out.push_str(&format!("  #{} {module}", f.index));
            if let Some(s) = &f.symbol {
                out.push_str(&format!(" ({s})"));
            }
            out.push('\n');
            match t {
                Err(why) => out.push_str(&format!("      not resolved: {why}\n")),
                Ok(t) => {
                    let loc = results
                        .get(&(t.obj.clone(), query_addr(f, t)))
                        .cloned()
                        .unwrap_or_default();
                    if loc.is_empty() {
                        out.push_str(&format!(
                            "      not resolved: llvm-symbolizer found no function at this address in {}\n",
                            t.obj.display()
                        ));
                    }
                    for (i, (func, at)) in loc.iter().enumerate() {
                        let prefix = if i == 0 { "" } else { "inlined into " };
                        let at = if at.starts_with("??") {
                            "(no line information)"
                        } else {
                            at
                        };
                        out.push_str(&format!("      {prefix}{func} at {at}\n"));
                    }
                    if let Some(n) = &t.note {
                        out.push_str(&format!("      ({n})\n"));
                    }
                }
            }
        }
        out.push('\n');
    }
    Ok(out)
}

/// The address llvm-symbolizer is asked for: the offset (plus the image
/// base of a PE image); for a return address (every frame but #0), the
/// byte before it, which is in the call instruction.
fn query_addr(f: &Frame, t: &Target) -> u64 {
    let off = match &f.module {
        Module::Elf { offset, .. } | Module::Host { offset, .. } => *offset,
        Module::Unknown => 0,
    };
    let a = t.base + off;
    if f.index > 0 { a.saturating_sub(1) } else { a }
}

/// The default symbol archives: every `out/symbols/*.zip`.
pub fn default_archives() -> Vec<PathBuf> {
    let d = util::repo_root().join("out").join("symbols");
    let mut v: Vec<PathBuf> = fs::read_dir(&d)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")))
        .collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_in_the_current_format() {
        let f = parse_frame(
            "[andruna-linker]   #1 0x1ea4fd303e9 libfoo.so+0x3e9 (main+0x9) build-id=877e08 path=C:\\Users\\A B\\libfoo.so",
        )
        .unwrap();
        assert_eq!(f.index, 1);
        assert_eq!(
            f.module,
            Module::Elf {
                name: "libfoo.so".into(),
                offset: 0x3e9
            }
        );
        assert_eq!(f.symbol.as_deref(), Some("main+0x9"));
        assert_eq!(f.id.as_deref(), Some("877e08"));
        assert_eq!(f.path.as_deref(), Some("C:\\Users\\A B\\libfoo.so"));

        let f = parse_frame(
            "#2 0x7ff71f4d6d81 host andruna-app.exe+0x6d81 pdb-id=441CAB1874B5EDE94C4C44205044422E1 path=C:\\a\\andruna-app.exe",
        )
        .unwrap();
        assert_eq!(
            f.module,
            Module::Host {
                name: "andruna-app.exe".into(),
                offset: 0x6d81
            }
        );
        assert_eq!(f.id.as_deref(), Some("441CAB1874B5EDE94C4C44205044422E1"));

        let f = parse_frame("#0 0x10 lib.so+0x10 build-id=none path=x").unwrap();
        assert_eq!(f.id, None);
        let f = parse_frame("[andruna-linker]   #3 0x7ff71f4d6d81 (host)").unwrap();
        assert_eq!(f.module, Module::Unknown);
        assert_eq!(parse_frame("#x 0x1 a+0x1"), None);
        assert_eq!(parse_frame("not a frame"), None);
    }

    #[test]
    fn frames_in_the_older_format() {
        let f = parse_frame("[andruna-linker]   #1 0x99 libart.so+0x10").unwrap();
        assert_eq!(
            f.module,
            Module::Elf {
                name: "libart.so".into(),
                offset: 0x10
            }
        );
        assert_eq!((f.id, f.path, f.symbol), (None, None, None));
    }

    #[test]
    fn logfmt_values_unescape() {
        let v = logfmt_values(
            r#"ts=2026-11-27T10:00:00.123Z level=info event=app_output line="[andruna-linker]   #0 0x1 a.so+0x1 build-id=ab path=C:\\x y\\a.so" n=3 u="\u{41}\"""#,
        );
        assert_eq!(v[0], "2026-11-27T10:00:00.123Z");
        assert_eq!(
            v[3],
            r"[andruna-linker]   #0 0x1 a.so+0x1 build-id=ab path=C:\x y\a.so"
        );
        assert_eq!(v[4], "3");
        assert_eq!(v[5], "A\"");
    }

    #[test]
    fn crashes_from_a_problem_report_are_found_once() {
        let stderr = "\
[andruna-linker] guest fault 0xc0000005 at 0x1003b0 crash.elf+0x3b0 (crash_here+0x0)
[andruna-linker]   read from address 0x0
[andruna-linker]   #0 0x1003b0 crash.elf+0x3b0 (crash_here+0x0) build-id=ab path=C:\\a\\crash.elf
[andruna-linker]   #1 0x1003e9 crash.elf+0x3e9 (main+0x9) build-id=ab path=C:\\a\\crash.elf
[andruna-linker]   #2 0x7ff71f4d6d81 host andruna-elf.exe+0x6d81 pdb-id=AB1 path=C:\\a\\andruna-elf.exe
[andruna-lx] process terminated by signal 11
";
        let mut log = String::new();
        for l in stderr.lines() {
            log.push_str(&format!(
                "ts=x level=info pid=1 event=app_output package=p pid=2 stream=stderr line=\"{}\"\n",
                l.replace('\\', "\\\\")
            ));
        }
        // sysd's crash summary: the first lines, joined with ` | `.
        let summary: Vec<&str> = stderr
            .lines()
            .take(4)
            .map(|l| l.trim_start_matches("[andruna-linker] ").trim())
            .collect();
        log.push_str(&format!(
            "ts=x level=warn pid=1 event=app_crashed summary=\"{}\"\n",
            summary.join(" | ").replace('\\', "\\\\")
        ));
        let crashes = parse_report(&log);
        assert_eq!(crashes.len(), 1, "{crashes:#?}");
        let c = &crashes[0];
        assert!(
            c.header
                .as_deref()
                .unwrap()
                .starts_with("guest fault 0xc0000005")
        );
        assert_eq!(c.frames.len(), 3);
        assert_eq!(c.frames[2].path.as_deref(), Some("C:\\a\\andruna-elf.exe"));
        assert_eq!(parse_report(stderr), crashes);
    }

    /// An abort's report, as a problem report carries it: the memory and
    /// descriptor lines are no frames.
    #[test]
    fn aborts_are_crashes_too() {
        let c = parse_report(
            "guest abort (signal 6) on thread 7 (main)\n\
             #0 0x1 libc.so+0x1 (abort+0x1) build-id=ab path=C:\\a\\libc.so\n\
             #1 0x2 liba.so+0x2 build-id=cd path=C:\\a\\liba.so\n\
             memory: private 3 MB\n\
             descriptor 0: closed 1.000 s before by thread 9 (file)\n  \
             at 0x2 libb.so+0x2 build-id=ef path=C:\\a\\libb.so\n",
        );
        assert_eq!(c.len(), 1, "{c:#?}");
        assert_eq!(c[0].frames.len(), 2);
        assert!(c[0].header.as_deref().unwrap().starts_with("guest abort "));
    }

    #[test]
    fn symbolizer_output_blocks() {
        let out = "inl\nC:/a/x.c:4:12\nouter\nC:/a/x.c:8:3\n\n??\n??:0:0\n\nmain\nx.c:12:5\n\n";
        let v = parse_symbolizer_output(out, 3);
        assert_eq!(
            v[0],
            vec![
                ("inl".to_string(), "C:/a/x.c:4:12".to_string()),
                ("outer".to_string(), "C:/a/x.c:8:3".to_string())
            ]
        );
        assert!(v[1].is_empty());
        assert_eq!(v[2], vec![("main".to_string(), "x.c:12:5".to_string())]);
    }

    #[test]
    fn manifest_rows_round_trip() {
        let e = Entry {
            kind: "elf".into(),
            id: "ab".into(),
            size: 10,
            debug_size: 20,
            installed: "art\\lib64\\libart.so".into(),
            archived: ".build-id/ab/cd.debug".into(),
        };
        assert_eq!(Entry::parse(&e.line()), Some(e));
        assert_eq!(Entry::parse("# comment"), None);
    }

    #[test]
    fn build_id_note() {
        let mut notes = Vec::new();
        notes.extend_from_slice(&4u32.to_le_bytes());
        notes.extend_from_slice(&3u32.to_le_bytes());
        notes.extend_from_slice(&3u32.to_le_bytes());
        notes.extend_from_slice(b"GNU\0\xab\xcd\xef");
        assert_eq!(gnu_build_id(&notes), Some(&[0xab, 0xcd, 0xef][..]));
        assert_eq!(
            format_codeview_id(
                [
                    0x18, 0xAB, 0x1C, 0x44, 0xB5, 0x74, 0xE9, 0xED, 0x4C, 0x4C, 0x44, 0x20, 0x50,
                    0x44, 0x42, 0x2E
                ],
                1
            ),
            "441CAB1874B5EDE94C4C44205044422E1"
        );
    }

    /// The archive end to end with a real ELF object: compiled with DWARF,
    /// split and stripped by `add`, packed, and resolved from a report in
    /// the format andruna-linker writes. `a_real_guest_crash_is_symbolized`
    /// does the same with a real crash. Needs llvm-mingw (skipped without it, unless
    /// ANDRUNA_REQUIRE_LLVM_MINGW is set).
    #[test]
    fn archive_and_symbolize_a_guest_object() {
        let bin = crate::toolchain::llvm_mingw_dir(None).join("bin");
        let clang = bin.join(crate::aosp_build::exe("clang"));
        if !clang.is_file() {
            assert!(
                std::env::var_os("ANDRUNA_REQUIRE_LLVM_MINGW").is_none(),
                "{} is missing",
                clang.display()
            );
            eprintln!("skipped: {} not found", clang.display());
            return;
        }
        let work = util::repo_root()
            .join("target")
            .join("tmp")
            .join(format!("xtask-symbols-{}", std::process::id()));
        util::remove_dir_all_if_exists(&work).unwrap();
        let stage = work.join("stage").join("art").join("lib64");
        fs::create_dir_all(&stage).unwrap();
        let src = work.join("lib.c");
        fs::write(
            &src,
            "int value(int *p) {\n    return *p + 1;\n}\n\nint twice(int *p) {\n    return value(p) * 2;\n}\n",
        )
        .unwrap();
        let so = stage.join("libsym.so");
        util::run(
            Command::new(&clang)
                .arg("--target=x86_64-linux-android26")
                .args(["-g", "-O0", "-fPIC", "-shared", "-nostdlib", "-fuse-ld=lld"])
                .arg("-Wl,--build-id=sha1")
                .arg("-o")
                .arg(&so)
                .arg(&src),
        )
        .unwrap();
        let before = inspect(&so).unwrap();
        assert_eq!(before.kind, Kind::Elf);
        assert!(before.has_dwarf);
        let id = before.id.clone().unwrap();
        assert_eq!(id.len(), 40);

        let sym = work.join("sym");
        let added = add(&sym, &work.join("stage"), true, std::slice::from_ref(&so)).unwrap();
        assert_eq!(added[0].installed, "art\\lib64\\libsym.so");
        assert_eq!(
            added[0].archived,
            format!(".build-id/{}/{}.debug", &id[..2], &id[2..])
        );
        let after = inspect(&so).unwrap();
        assert!(!after.has_dwarf, "the shipped file keeps no DWARF");
        assert_eq!(after.id.as_deref(), Some(id.as_str()));
        assert!(inspect(&sym.join(&added[0].archived)).unwrap().has_dwarf);
        // Adding the same file again (another architecture's stage, or a
        // second run) adds a row, not a second copy.
        let zip = work.join("symbols.zip");
        pack(&sym, &zip).unwrap();

        // `value` starts at the symbol's address; line 1 is its first line.
        let nm = util::output(
            Command::new(bin.join(crate::aosp_build::exe("llvm-nm")))
                .arg("--defined-only")
                .arg(&so),
        )
        .unwrap();
        let addr_of = |name: &str| {
            nm.lines()
                .find_map(|l| {
                    let mut w = l.split_whitespace();
                    let a = w.next()?;
                    let _ = w.next()?;
                    (w.next()? == name).then(|| u64::from_str_radix(a, 16).unwrap())
                })
                .unwrap()
        };
        let (value, twice) = (addr_of("value"), addr_of("twice"));
        let report = work.join("report.txt");
        fs::write(
            &report,
            format!(
                "[andruna-linker] guest fault 0xc0000005 at 0x1 libsym.so+{value:#x} (value+0x0)\n\
                 [andruna-linker]   #0 0x1 libsym.so+{value:#x} (value+0x0) build-id={id} path=C:\\nowhere\\libsym.so\n\
                 [andruna-linker]   #1 0x2 libsym.so+{:#x} (twice+0x10) build-id={id} path=C:\\nowhere\\libsym.so\n\
                 [andruna-linker]   #2 0x3 libother.so+0x10 (f+0x0) build-id=00ff path=C:\\nowhere\\libother.so\n\
                 [andruna-linker]   #3 0x4 (host)\n",
                twice + 0x10
            ),
        )
        .unwrap();
        let out = symbolize(&report, std::slice::from_ref(&zip)).unwrap();
        util::remove_dir_all_if_exists(&extracted_dir(&zip).unwrap()).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        let after_frame = |n: &str| {
            let i = lines
                .iter()
                .position(|l| l.trim_start().starts_with(n))
                .unwrap();
            lines[i + 1].trim()
        };
        assert!(
            after_frame("#0 ").starts_with("value at ")
                && after_frame("#0 ").ends_with("lib.c:1:0"),
            "{out}"
        );
        assert!(after_frame("#1 ").starts_with("twice at "), "{out}");
        assert!(after_frame("#1 ").contains("lib.c:6:"), "{out}");
        assert_eq!(
            after_frame("#2 "),
            "not resolved: build id 00ff is not in the symbol archives",
            "{out}"
        );
        assert!(after_frame("#3 ").starts_with("not resolved: "), "{out}");
        util::remove_dir_all_if_exists(&work).unwrap();
    }
    /// A real crash: a small guest program built with DWARF is archived and
    /// stripped by `add`, run with andruna-elf until it faults, and its
    /// crash report (andruna-linker's standard error) is resolved from the
    /// archive to the functions and lines of the source. Needs llvm-mingw
    /// and andruna-elf.exe in this test's target directory (built by
    /// `cargo test --workspace --target <arch>-pc-windows-gnullvm`; skipped
    /// without them, unless ANDRUNA_REQUIRE_LLVM_MINGW is set).
    #[test]
    fn a_real_guest_crash_is_symbolized() {
        let require = std::env::var_os("ANDRUNA_REQUIRE_LLVM_MINGW").is_some();
        let bin = crate::toolchain::llvm_mingw_dir(None).join("bin");
        let clang = bin.join(crate::aosp_build::exe("clang"));
        // target/<triple>/debug/deps/xtask-<hash>.exe
        let elf_runner = std::env::current_exe()
            .ok()
            .and_then(|p| Some(p.parent()?.parent()?.join("andruna-elf.exe")));
        let runner = match elf_runner {
            Some(r) if r.is_file() && clang.is_file() => r,
            r => {
                assert!(
                    !require,
                    "clang {} or andruna-elf {r:?} is missing",
                    clang.display()
                );
                eprintln!("skipped: clang or andruna-elf.exe not found");
                return;
            }
        };
        let triple = if cfg!(target_arch = "aarch64") {
            "aarch64-linux-android26"
        } else {
            "x86_64-linux-android26"
        };
        let work = util::repo_root()
            .join("target")
            .join("tmp")
            .join(format!("xtask-crash-{}", std::process::id()));
        util::remove_dir_all_if_exists(&work).unwrap();
        let stage = work.join("stage").join("bin");
        fs::create_dir_all(&stage).unwrap();
        fs::create_dir_all(work.join("root")).unwrap();
        let src = work.join("crash.c");
        // Line numbers are checked below.
        fs::write(
            &src,
            "__attribute__((noinline)) int crash_here(volatile int *p) {\n\
             \x20   return *p + 1;\n\
             }\n\
             \n\
             __attribute__((noinline)) int outer(volatile int *p) {\n\
             \x20   return crash_here(p) * 2;\n\
             }\n\
             \n\
             __attribute__((visibility(\"default\"))) int main(int argc, char **argv) {\n\
             \x20   (void)argv;\n\
             \x20   return outer((volatile int *)(long)(argc - 1));\n\
             }\n",
        )
        .unwrap();
        let exe = stage.join("crash");
        util::run(
            Command::new(&clang)
                .arg(format!("--target={triple}"))
                // Leaf functions keep their frame record too, so the walk sees
                // every caller (guest code built by default omits it in leaves).
                .args([
                    "-g",
                    "-O0",
                    "-fno-omit-frame-pointer",
                    "-mno-omit-leaf-frame-pointer",
                ])
                .args(["-fPIE", "-pie"])
                .args(["-nostdlib", "-fuse-ld=lld", "-Wl,--build-id=sha1"])
                .args(["-Wl,--export-dynamic-symbol=main", "-Wl,--entry=main"])
                .arg("-o")
                .arg(&exe)
                .arg(&src),
        )
        .unwrap();
        let sym = work.join("sym");
        let added = add(&sym, &work.join("stage"), true, std::slice::from_ref(&exe)).unwrap();
        assert!(!inspect(&exe).unwrap().has_dwarf);
        let zip = work.join("symbols.zip");
        pack(&sym, &zip).unwrap();
        // The program as shipped: stripped, its DWARF only in the archive.
        let out = Command::new(&runner)
            .arg("run")
            .arg("--root")
            .arg(work.join("root"))
            .arg(&exe)
            .env_remove("ANDRUNA_NO_CRASH_REPORT")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success(), "{stderr}");
        assert!(
            stderr.contains(&format!("build-id={}", added[0].id)),
            "the report names the build id: {stderr}"
        );
        let report = work.join("stderr.txt");
        fs::write(&report, &stderr).unwrap();
        let text = symbolize(&report, std::slice::from_ref(&zip)).unwrap();
        util::remove_dir_all_if_exists(&extracted_dir(&zip).unwrap()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let after_frame = |n: &str| {
            let i = lines
                .iter()
                .position(|l| l.trim_start().starts_with(n))
                .unwrap_or_else(|| panic!("no frame {n}:\n{text}\n{stderr}"));
            lines[i + 1].trim()
        };
        let f0 = after_frame("#0 ");
        assert!(
            f0.starts_with("crash_here at ") && f0.contains("crash.c:2:"),
            "{text}\n{stderr}"
        );
        let f1 = after_frame("#1 ");
        assert!(
            f1.starts_with("outer at ") && f1.contains("crash.c:6:"),
            "{text}\n{stderr}"
        );
        let f2 = after_frame("#2 ");
        assert!(
            f2.starts_with("main at ") && f2.contains("crash.c:11:"),
            "{text}\n{stderr}"
        );
        util::remove_dir_all_if_exists(&work).unwrap();
    }
}
