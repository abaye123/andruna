//! The dynamic linker: loading an object and its dependencies, symbol
//! binding, relocation, TLS registration, initializers and finalizers,
//! with bionic's linker semantics.
//!
//! - Dependencies are loaded breadth first (`DT_NEEDED` order), each name
//!   once: a name matches an object loaded under that name, its soname or
//!   its path. A name without `/` is searched in `LD_LIBRARY_PATH`, then
//!   the requesting object's `DT_RUNPATH` (`$ORIGIN` expanded), then the
//!   default library path.
//! - Symbols of a relocation in object X are looked up in X itself when it
//!   is `DT_SYMBOLIC`, then the global group (the executable's tree and
//!   `RTLD_GLOBAL` libraries, in load order), then X's local group (the
//!   tree of the `dlopen` that loaded it, breadth first; a library loaded
//!   for one of another namespace is the root of its own), then the host
//!   table. Definitions are matched by name and symbol version.
//! - Objects are relocated dependencies first; `IRELATIVE` runs after the
//!   rest of the object's relocations. Binding is eager (`-z now`), as on
//!   Android. Text relocations and copy relocations are rejected.
//! - Initializers run dependencies first (post-order over `DT_NEEDED`),
//!   the executable's `DT_PREINIT_ARRAY` before everything; finalizers run
//!   on unload in reverse.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::bridge::Bridge;
use crate::elf::*;
use crate::error::{Error, Result};
use crate::ext::{ExtInfo, Reserved};
use crate::image::{HostFile, Image, PAGE, SegmentSource};
use crate::namespace::{self, Link, Namespace, NsId};
use crate::object::*;
use crate::reloc::{decode_aps2, decode_relr};
use crate::tls::{self, BuiltinLayout};

/// How a library name resolved in a namespace.
enum Found {
    /// An object already loaded (in that namespace or a linked one).
    Loaded(ObjectId),
    /// A file to map into namespace `.0`.
    New(NsId, Origin),
}

/// An object's file, opened to be mapped.
struct Opened {
    path: String,
    origin: Origin,
    src: Box<dyn SegmentSource>,
    id: Option<FileId>,
}

impl Opened {
    fn new(path: String, origin: Origin, src: Box<dyn SegmentSource>) -> Self {
        let id = src.ident().map(|(d, i)| (d, i, src.file_offset()));
        Opened {
            path,
            origin,
            src,
            id,
        }
    }

    fn open(origin: Origin) -> Result<Self> {
        let (path, src) = match &origin {
            Origin::Host(p) => {
                let s = p.display().to_string();
                let f = open_source(&s, true)?;
                (s, f)
            }
            Origin::Guest(p) => (p.clone(), open_source(p, false)?),
            Origin::Memory => return Err(Error::new("memory objects use map_bytes")),
        };
        Ok(Self::new(path, origin, src))
    }
}

/// A guest function called with `(argc, argv, envp)`: initializers.
pub type InitFn = gty!(fn(i32, *const *const u8, *const *const u8));
/// A guest function without arguments: finalizers, x86_64 IFUNC resolvers.
pub type VoidFn = gty!(fn());
/// An IFUNC resolver: x86_64 resolvers take nothing; arm64 resolvers
/// receive `(AT_HWCAP | _IFUNC_ARG_HWCAP, &__ifunc_arg_t)`.
pub type ResolverFn = gty!(fn(u64, *const u64) -> u64);

/// `_IFUNC_ARG_HWCAP` (arm64).
const IFUNC_ARG_HWCAP: u64 = 1 << 62;

#[derive(Clone, Debug)]
pub struct Config {
    /// The default library path (Windows directories).
    pub search: Vec<PathBuf>,
    /// `LD_LIBRARY_PATH`, searched first.
    pub ld_library_path: Vec<PathBuf>,
    /// ELF machine of the objects. Another machine than the process's is
    /// "link-only": objects are mapped and relocated, never run.
    pub machine: u16,
    /// Translate `.eh_frame` into Windows unwind tables (x64).
    pub unwind_tables: bool,
    /// Read `.symtab` for crash reports.
    pub symtab: bool,
    /// Bind undefined non-weak symbols to a stub that reports the call
    /// and fails with `ENOSYS` instead of failing the load (diagnostics
    /// only; off by default, as bionic fails the load).
    pub unresolved_stubs: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            search: vec![],
            ld_library_path: vec![],
            machine: EM_NATIVE,
            unwind_tables: cfg!(target_arch = "x86_64"),
            symtab: true,
            unresolved_stubs: false,
        }
    }
}

#[derive(Default, Debug, Clone)]
pub struct Stats {
    pub objects: usize,
    pub map: Duration,
    pub relocate: Duration,
    pub init: Duration,
    pub relocations: usize,
    pub relr: usize,
    pub packed: usize,
    pub tlsdesc: usize,
    pub lookups: usize,
    pub host_bindings: usize,
    pub unresolved: Vec<String>,
    pub bytes_read: u64,
}

/// `RTLD_*` flags (bionic values).
pub mod rtld {
    pub const LAZY: i32 = 0x1;
    pub const NOW: i32 = 0x2;
    pub const NOLOAD: i32 = 0x4;
    pub const LOCAL: i32 = 0;
    pub const GLOBAL: i32 = 0x100;
    pub const NODELETE: i32 = 0x1000;
}

/// A symbol found for a relocation.
#[derive(Clone, Copy, Debug)]
struct Def {
    addr: u64,
    obj: Option<ObjectId>,
    sym: Sym,
}

pub struct Linker {
    pub config: Config,
    objects: Vec<Option<Object>>,
    /// The global group, in order.
    global: Vec<ObjectId>,
    host: HashMap<Vec<u8>, u64>,
    builtin_tls: BuiltinLayout,
    pub bridge: Option<Bridge>,
    /// Static TLS is final once the start-up set is loaded.
    static_tls_done: bool,
    /// TLSDESC arguments for dynamic TLS (`TlsDynamicResolverArg`), owned
    /// per object.
    // Boxed: the descriptors point at the arguments, which must not move.
    #[allow(clippy::vec_box)]
    tlsdesc_args: HashMap<ObjectId, Vec<Box<[u64; 3]>>>,
    pub stats: Stats,
    pub stack_guard: u64,
    /// The `AT_HWCAP` value for arm64 IFUNC resolvers.
    pub hwcap: u64,
    pub hwcap2: u64,
    /// The initial process stack block (argc, argv, envp, auxv) when the
    /// linker starts a program; the bridge reads it.
    pub startup: Option<crate::process::Startup>,
    /// Linker namespaces; [`namespace::DEFAULT`] first.
    namespaces: Vec<Namespace>,
}

/// What `load` produced: the root and the objects to initialize, in order.
pub struct Loaded {
    pub root: ObjectId,
    pub init_order: Vec<ObjectId>,
}

impl Linker {
    pub fn new(config: Config) -> Self {
        let mut guard = [0u8; 8];
        tls::random_bytes(&mut guard);
        Linker {
            config,
            objects: Vec::new(),
            global: Vec::new(),
            host: crate::host::table(),
            builtin_tls: BuiltinLayout::new(),
            bridge: None,
            static_tls_done: false,
            tlsdesc_args: HashMap::new(),
            stats: Stats::default(),
            // The low byte stays 0 so string overflows stop at it.
            stack_guard: u64::from_ne_bytes(guard) & !0xff,
            hwcap: 0,
            hwcap2: 0,
            startup: None,
            namespaces: vec![Namespace {
                name: "default".into(),
                ..Namespace::default()
            }],
        }
    }

    /// Runs guest code (the objects are of this process's architecture).
    pub fn runs_code(&self) -> bool {
        self.config.machine == EM_NATIVE
    }

    /// Objects of `machine` run through the arm64 translator (an arm64
    /// object in an x64 process, ADR 0118).
    pub fn is_translated(&self, machine: u16) -> bool {
        cfg!(target_arch = "x86_64")
            && machine == EM_AARCH64
            && self.runs_code()
            && andruna_xlate::available()
    }

    /// The machine an object with ELF header `head` must have: the
    /// process's, or arm64 where the translator runs arm64 objects.
    fn machine_of(&self, head: &[u8]) -> u16 {
        let m = head
            .get(18..20)
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        if self.is_translated(m) {
            m
        } else {
            self.config.machine
        }
    }

    pub fn get(&self, id: ObjectId) -> Option<&Object> {
        self.objects.get(id).and_then(|o| o.as_ref())
    }

    fn obj(&self, id: ObjectId) -> &Object {
        self.get(id).expect("live object id")
    }

    fn obj_mut(&mut self, id: ObjectId) -> &mut Object {
        self.objects[id].as_mut().expect("live object id")
    }

    /// Live objects in load order.
    pub fn objects(&self) -> impl Iterator<Item = &Object> {
        self.objects.iter().flatten()
    }

    pub fn builtin_tls(&self) -> &BuiltinLayout {
        &self.builtin_tls
    }

    /// The object whose image contains `addr`.
    pub fn object_at(&self, addr: u64) -> Option<&Object> {
        self.objects().find(|o| o.image.contains(addr))
    }

    pub fn find_by_name(&self, name: &str) -> Option<ObjectId> {
        self.objects()
            .find(|o| o.name == name || o.soname.as_deref() == Some(name) || o.path == name)
            .map(|o| o.id)
    }

    /// Adds or replaces a host symbol.
    pub fn define_host(&mut self, name: &str, addr: u64) {
        self.host.insert(name.as_bytes().to_vec(), addr);
    }

    // ---------------------------------------------------------------
    // Loading
    // ---------------------------------------------------------------

    // ---------------------------------------------------------------
    // Namespaces (see crate::namespace)
    // ---------------------------------------------------------------

    /// The namespace of a loaded object.
    pub fn ns_of(&self, id: ObjectId) -> NsId {
        self.get(id).map_or(namespace::DEFAULT, |o| o.ns)
    }

    pub fn namespace(&self, ns: NsId) -> Option<&Namespace> {
        self.namespaces.get(ns)
    }

    /// `android_create_namespace`: a namespace with its own library paths,
    /// child of `parent`.
    pub fn create_namespace(
        &mut self,
        name: &str,
        ld_library_path: &str,
        default_library_path: &str,
        ty: u64,
        permitted_paths: &str,
        parent: NsId,
    ) -> Result<NsId> {
        let p = self
            .namespaces
            .get(parent)
            .ok_or_else(|| Error::new("android_create_namespace: unknown parent namespace"))?
            .clone();
        let mut ns = Namespace {
            name: name.to_string(),
            isolated: ty & namespace::ty::ISOLATED != 0,
            exempt_list: ty & namespace::ty::EXEMPT_LIST_ENABLED != 0,
            ld_library_paths: namespace::split_paths(ld_library_path),
            default_library_paths: namespace::split_paths(default_library_path),
            permitted_paths: namespace::split_paths(permitted_paths),
            ..Namespace::default()
        };
        // The parent's shared group: the executable and its RTLD_GLOBAL
        // (or DF_1_GLOBAL) libraries.
        let shared_group: Vec<ObjectId> = self
            .objects()
            .filter(|o| self.visible_in(parent, o.id))
            .filter(|o| o.is_main || o.dlopen_global || o.dynamic.flags_1 & DF_1_GLOBAL != 0)
            .map(|o| o.id)
            .collect();
        if ty & namespace::ty::SHARED != 0 {
            // A shared namespace starts as a copy of its parent.
            ns.ld_library_paths
                .extend(p.ld_library_paths.iter().cloned());
            ns.default_library_paths
                .extend(p.default_library_paths.iter().cloned());
            ns.permitted_paths.extend(p.permitted_paths.iter().cloned());
            if parent == namespace::DEFAULT {
                let d = |v: &[PathBuf]| {
                    v.iter()
                        .map(|d| d.display().to_string())
                        .collect::<Vec<_>>()
                };
                ns.ld_library_paths.extend(d(&self.config.ld_library_path));
                ns.default_library_paths.extend(d(&self.config.search));
            }
            ns.links = p.links.clone();
            ns.shared = self
                .objects()
                .filter(|o| self.visible_in(parent, o.id))
                .map(|o| o.id)
                .collect();
        } else {
            ns.shared = shared_group.clone();
        }
        ns.global = shared_group;
        self.namespaces.push(ns);
        Ok(self.namespaces.len() - 1)
    }

    /// `android_link_namespaces` (`libs`: `None` shares every library).
    pub fn link_namespaces(&mut self, from: NsId, to: NsId, libs: Option<&str>) -> Result<()> {
        if from >= self.namespaces.len() || to >= self.namespaces.len() {
            return Err(Error::new("error linking namespaces: unknown namespace"));
        }
        let libs = match libs {
            None => None,
            Some(s) => {
                let set: std::collections::BTreeSet<String> = s
                    .split(':')
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect();
                if set.is_empty() {
                    return Err(Error::new(format!(
                        "error linking namespaces \"{}\"->\"{}\": the list of shared libraries is empty.",
                        self.namespaces[from].name, self.namespaces[to].name
                    )));
                }
                Some(set)
            }
        };
        self.namespaces[from].links.push(Link { target: to, libs });
        Ok(())
    }

    /// Whether object `id` is loaded in namespace `ns`.
    fn visible_in(&self, ns: NsId, id: ObjectId) -> bool {
        self.get(id).is_some_and(|o| o.ns == ns)
            || self
                .namespaces
                .get(ns)
                .is_some_and(|n| n.shared.contains(&id))
    }

    /// An object loaded in `ns` under `name` (a name, soname or path).
    pub fn find_loaded(&self, ns: NsId, name: &str) -> Option<ObjectId> {
        let by_name =
            |o: &&Object| o.name == name || o.soname.as_deref() == Some(name) || o.path == name;
        // Objects of the namespace first (an application's library shadows
        // a shared one of the same name), then the shared ones.
        self.objects()
            .filter(|o| o.ns == ns)
            .find(by_name)
            .or_else(|| {
                self.namespaces
                    .get(ns)?
                    .shared
                    .iter()
                    .filter_map(|&i| self.get(i))
                    .find(by_name)
            })
            .map(|o| o.id)
    }

    /// An object of `ns` (or of a namespace linked to it that shares it)
    /// loaded from the file `id`, under whatever name.
    fn find_loaded_file(&self, ns: NsId, id: Option<FileId>) -> Option<ObjectId> {
        id?;
        let mut here = self.objects().filter(|o| o.file_id == id);
        if let Some(o) = here.find(|o| self.visible_in(ns, o.id)) {
            return Some(o.id);
        }
        let links = &self.namespaces.get(ns)?.links;
        self.objects()
            .filter(|o| o.file_id == id)
            .find(|o| {
                links
                    .iter()
                    .any(|l| l.target == o.ns && l.allows(o.soname.as_deref().unwrap_or(&o.name)))
            })
            .map(|o| o.id)
    }

    /// The file the caller of `android_dlopen_ext` has open as `fd`, with
    /// the library at `off`.
    fn open_caller_file(
        &self,
        ns: NsId,
        name: &str,
        by: Option<ObjectId>,
        (fd, off): (i32, i64),
    ) -> Result<Opened> {
        let f = crate::guestfs::caller_file(fd).map_err(|e| {
            Error::new(format!(
                "unable to stat file for the library \"{name}\": errno {}",
                e.0
            ))
        })?;
        let size = f.file.size()?;
        let offset = crate::ext::check_offset(name, off, size)?;
        let path = f.path.unwrap_or_else(|| name.to_string());
        let n = &self.namespaces[ns];
        if !f.memory && !n.is_accessible(&path) {
            return Err(self.not_accessible(n, name, by));
        }
        let src = crate::archive::EntrySource {
            inner: Box::new(f.file),
            entry: crate::archive::Entry {
                offset,
                len: size - offset,
            },
        };
        Ok(Opened::new(
            path.clone(),
            Origin::Guest(path),
            Box::new(src),
        ))
    }

    fn not_accessible(&self, n: &Namespace, name: &str, by: Option<ObjectId>) -> Error {
        Error::new(format!(
            "library \"{name}\" needed or dlopened by \"{}\" is not accessible for the namespace \"{}\"",
            by.and_then(|b| self.get(b))
                .map_or("(unknown)", |o| o.path.as_str()),
            n.name
        ))
    }

    /// Resolves `name` in `ns` (see crate::namespace for the order).
    fn resolve_library(
        &self,
        ns: NsId,
        name: &str,
        by: Option<ObjectId>,
        links: bool,
    ) -> Result<Found> {
        if let Some(id) = self.find_loaded(ns, name) {
            return Ok(Found::Loaded(id));
        }
        self.resolve_file(ns, name, by, links)
    }

    /// [`Self::resolve_library`] for a name `ns` has not loaded.
    fn resolve_file(
        &self,
        ns: NsId,
        name: &str,
        by: Option<ObjectId>,
        links: bool,
    ) -> Result<Found> {
        let n = &self.namespaces[ns];
        let is_path = is_path(name);
        let inaccessible = is_path && !n.is_accessible(name);
        let mut err = if inaccessible {
            self.not_accessible(n, name, by)
        } else {
            match self.locate_in(ns, name, by) {
                Ok(origin) => return Ok(Found::New(ns, origin)),
                Err(e) => e,
            }
        };
        // A name is looked up in linked namespaces; a path only when this
        // namespace may not open it, by its file name (a public library
        // named by its system path).
        if links && (!is_path || inaccessible) {
            let key = namespace::base_name(name);
            for l in &n.links {
                if l.allows(name)
                    && let Ok(f) = self.resolve_library(l.target, key, None, false)
                {
                    return Ok(f);
                }
            }
            if n.exempt_list
                && namespace::EXEMPT_LIBS.contains(&key)
                && let Ok(f) = self.resolve_library(namespace::DEFAULT, key, None, false)
            {
                return Ok(f);
            }
        }
        if ns != namespace::DEFAULT && !inaccessible {
            err = Error::new(format!("{err} in namespace \"{}\"", n.name));
        }
        Err(err)
    }

    /// Finds the file for `name` in `ns`, requested by `by`.
    fn locate_in(&self, ns: NsId, name: &str, by: Option<ObjectId>) -> Result<Origin> {
        if ns == namespace::DEFAULT {
            return self.locate(name, by);
        }
        if name.contains('/') || Path::new(name).is_absolute() {
            return origin_of(name).ok_or_else(|| Error::not_found(name));
        }
        let n = &self.namespaces[ns];
        // DT_RUNPATH of the object that needs the library, when it is in
        // this namespace (not of a caller that names another namespace).
        let runpath: Vec<String> = by
            .map(|b| self.obj(b))
            .filter(|o| o.ns == ns)
            .map(|o| o.runpath.clone())
            .unwrap_or_default();
        for d in n
            .ld_library_paths
            .iter()
            .chain(runpath.iter())
            .chain(n.default_library_paths.iter())
        {
            let p = format!("{}/{name}", d.trim_end_matches(['/', '\\']));
            if let Some(o) = origin_of(&p) {
                return Ok(o);
            }
        }
        Err(Error::not_found(name))
    }

    /// Finds the file for `name` in the default namespace, requested by
    /// `by`.
    fn locate(&self, name: &str, by: Option<ObjectId>) -> Result<Origin> {
        if name.contains('/') || Path::new(name).is_absolute() {
            return origin_of(name).ok_or_else(|| Error::not_found(name));
        }
        let runpath: Vec<PathBuf> = by
            .map(|b| self.obj(b).runpath.iter().map(PathBuf::from).collect())
            .unwrap_or_default();
        for d in self
            .config
            .ld_library_path
            .iter()
            .chain(runpath.iter())
            .chain(self.config.search.iter())
        {
            let p = d.join(name);
            if p.is_file() {
                return Ok(Origin::Host(p));
            }
            if let Some(o) = p
                .to_str()
                .filter(|s| s.contains(crate::archive::SEPARATOR))
                .and_then(origin_of)
            {
                return Ok(o);
            }
        }
        Err(Error::not_found(name))
    }

    /// Maps one object; nothing is relocated yet.
    /// `room`: the address space reserved for it by the caller, if any.
    fn map_object(
        &mut self,
        name: &str,
        mut file: Opened,
        room: Option<&mut Reserved>,
    ) -> Result<ObjectId> {
        let head = read_head(&mut *file.src, name)?;
        let o = self.map_parsed(name, &file.path, file.origin, &head, &mut *file.src, room)?;
        self.obj_mut(o).file_id = file.id;
        if self.config.symtab
            && let Origin::Host(p) = &self.obj(o).origin
        {
            let syms = crate::debug::read_symtab(p);
            self.obj_mut(o).local_symbols = syms;
        }
        Ok(o)
    }

    /// Maps an object held in memory (tests).
    pub fn map_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<ObjectId> {
        let mut src = crate::image::Bytes(bytes);
        self.map_parsed(name, name, Origin::Memory, bytes, &mut src, None)
    }

    fn map_parsed(
        &mut self,
        name: &str,
        path: &str,
        origin: Origin,
        head: &[u8],
        src: &mut dyn SegmentSource,
        room: Option<&mut Reserved>,
    ) -> Result<ObjectId> {
        let eh = parse_ehdr(head, self.machine_of(head), name)?;
        let h = parse_phdrs(head, &eh, PAGE, name)?;
        let at = match room {
            Some(r) => r.take(h.span(), name)?,
            None => None,
        };
        let mut map = |h: &Headers| match at {
            Some(a) => Image::map_at(h, src, name, a),
            None => Image::map(h, src, name),
        };
        let image = if self.is_translated(eh.e_machine) {
            // Translated code is never executed by the host: its pages are
            // mapped without execute permission, so that x64 code calling
            // into it faults and is redirected into the translator.
            let mut hx = h.clone();
            for p in hx.phdrs.iter_mut().filter(|p| p.p_type == PT_LOAD) {
                p.p_flags &= !PF_X;
            }
            map(&hx)?
        } else {
            map(&h)?
        };
        self.stats.bytes_read += h.load_file_end;
        let id = self.objects.len();
        let r = self.finish_object(id, name, path, origin, h, image);
        match r {
            Ok(o) => {
                self.objects.push(Some(o));
                self.stats.objects += 1;
                Ok(id)
            }
            Err((e, mut image)) => {
                image.unmap();
                Err(e)
            }
        }
    }

    fn finish_object(
        &self,
        id: ObjectId,
        name: &str,
        path: &str,
        origin: Origin,
        headers: Headers,
        image: Image,
    ) -> core::result::Result<Object, (Error, Image)> {
        let dyn_ph = *headers.find(PT_DYNAMIC).expect("validated");
        let mut o = Object {
            id,
            name: name.to_string(),
            soname: None,
            path: path.to_string(),
            path_c: CString::new(path.replace('\0', "")).unwrap_or_default(),
            origin,
            machine: headers.ehdr.e_machine,
            phdr_addr: 0,
            dynamic: DynamicInfo::default(),
            dynamic_addr: image.bias.wrapping_add(dyn_ph.p_vaddr),
            image,
            headers,
            needed: vec![],
            runpath: vec![],
            deps: vec![],
            nsyms: 0,
            tls: None,
            is_main: false,
            global: false,
            dlopen_global: false,
            file_id: None,
            ns: namespace::DEFAULT,
            nodelete: false,
            refcount: 0,
            linked: false,
            initialized: false,
            group_root: id,
            local_symbols: Default::default(),
        };
        if let Err(e) = Self::parse_dynamic(&mut o, dyn_ph) {
            return Err((e, o.image));
        }
        Ok(o)
    }

    fn parse_dynamic(o: &mut Object, dyn_ph: Phdr) -> Result<()> {
        let n = dyn_ph.p_memsz / 16;
        let mut entries = Vec::with_capacity(n as usize);
        for i in 0..n {
            let e: Dyn = o.read(dyn_ph.p_vaddr + i * 16)?;
            entries.push(e);
            if e.d_tag == DT_NULL {
                break;
            }
        }
        o.dynamic = DynamicInfo::from_entries(&entries, &o.name)?;
        if o.dynamic.textrel {
            return Err(Error::invalid(
                &o.name,
                "has text relocations (not supported, as on Android since API 23)",
            ));
        }
        o.check(o.dynamic.strtab, o.dynamic.strsz)?;
        o.nsyms = symbol_count(o)?;
        o.check(o.dynamic.symtab, o.nsyms as u64 * 24)?;
        o.soname = o
            .dynamic
            .soname
            .map(|s| o.string_lossy(s))
            .filter(|s| !s.is_empty());
        o.needed = o
            .dynamic
            .needed
            .clone()
            .into_iter()
            .map(|s| o.string(s).map(|b| String::from_utf8_lossy(b).into_owned()))
            .collect::<Result<_>>()?;
        let origin_dir = match &o.origin {
            Origin::Host(p) => p
                .parent()
                .map(|d| d.display().to_string())
                .unwrap_or_default(),
            Origin::Guest(p) => p
                .rsplit_once('/')
                .map(|x| x.0.to_string())
                .unwrap_or_default(),
            Origin::Memory => String::new(),
        };
        if let Some(rp) = o.dynamic.runpath.or(o.dynamic.rpath) {
            o.runpath = o
                .string_lossy(rp)
                .split(':')
                .filter(|s| !s.is_empty())
                .map(|s| {
                    s.replace("${ORIGIN}", &origin_dir)
                        .replace("$ORIGIN", &origin_dir)
                })
                .collect();
        }
        if o.dynamic.flags_1 & DF_1_NODELETE != 0 {
            o.nodelete = true;
        }
        // The program headers in memory: PT_PHDR, else inside the first
        // segment that covers e_phoff.
        let ph_len = u64::from(o.headers.ehdr.e_phnum) * 56;
        o.phdr_addr = if let Some(p) = o.headers.find(PT_PHDR) {
            o.check(p.p_vaddr, ph_len)?
        } else {
            let off = o.headers.ehdr.e_phoff;
            let seg = o
                .headers
                .loads()
                .find(|p| off >= p.p_offset && off + ph_len <= p.p_offset + p.p_filesz)
                .copied()
                .ok_or_else(|| Error::invalid(&o.name, "program headers are not loaded"))?;
            o.check(seg.p_vaddr + (off - seg.p_offset), ph_len)?
        };
        if let Some(t) = o.headers.find(PT_TLS) {
            o.check(t.p_vaddr, t.p_filesz)?;
            o.tls = Some(TlsInfo {
                image: o.addr(t.p_vaddr),
                filesz: t.p_filesz,
                memsz: t.p_memsz,
                align: t.p_align.max(1),
                ..TlsInfo::default()
            });
        }
        Ok(())
    }

    /// Loads `name` (a path, or a library name to search) and its
    /// dependencies, registers TLS, relocates and protects them. Returns the
    /// root and the initializer order; the caller runs [`Self::init_fns`]
    /// without holding the linker lock.
    pub fn load(&mut self, name: &str, by: Option<ObjectId>, flags: i32) -> Result<Loaded> {
        let ns = by.map_or(namespace::DEFAULT, |b| self.ns_of(b));
        self.load_in(ns, name, by, flags)
    }

    /// [`Self::load`] in namespace `ns` (`android_dlopen_ext` with
    /// `ANDROID_DLEXT_USE_NAMESPACE`).
    pub fn load_in(
        &mut self,
        ns: NsId,
        name: &str,
        by: Option<ObjectId>,
        flags: i32,
    ) -> Result<Loaded> {
        self.load_ext(ns, name, by, flags, &ExtInfo::default())
    }

    /// [`Self::load_in`] with the other options of `android_dlopen_ext`.
    pub fn load_ext(
        &mut self,
        ns: NsId,
        name: &str,
        by: Option<ObjectId>,
        flags: i32,
        ext: &ExtInfo,
    ) -> Result<Loaded> {
        let t0 = Instant::now();
        if ns >= self.namespaces.len() {
            return Err(Error::new("unknown linker namespace"));
        }
        // Where the file is named by a descriptor, or is to be loaded
        // again, only a bare name can match a loaded object.
        let found = if is_path(name) && (ext.library.is_some() || ext.force_load) {
            None
        } else if ext.library.is_some() {
            self.find_loaded(ns, name).or_else(|| {
                let mut links = self.namespaces[ns].links.iter().filter(|l| l.allows(name));
                links.find_map(|l| self.find_loaded(l.target, name))
            })
        } else {
            None
        };
        let resolved = match (found, ext.library) {
            (Some(id), _) => Err(id),
            (None, Some(library)) => Ok((ns, self.open_caller_file(ns, name, by, library)?)),
            (None, None) => {
                let found = if is_path(name) && ext.force_load {
                    self.resolve_file(ns, name, by, true)?
                } else {
                    self.resolve_library(ns, name, by, true)?
                };
                match found {
                    Found::Loaded(id) => Err(id),
                    Found::New(tns, origin) => Ok((tns, Opened::open(origin)?)),
                }
            }
        };
        let resolved = resolved.and_then(|(tns, file)| {
            match self
                .find_loaded_file(tns, file.id)
                .filter(|_| !ext.force_load)
            {
                Some(id) => Err(id),
                None => Ok((tns, file)),
            }
        });
        let file = match resolved {
            Err(id) => {
                self.obj_mut(id).refcount += 1;
                if flags & rtld::GLOBAL != 0 {
                    self.make_global(id, ns, true);
                }
                if flags & rtld::NODELETE != 0 {
                    self.obj_mut(id).nodelete = true;
                }
                return Ok(Loaded {
                    root: id,
                    init_order: vec![],
                });
            }
            Ok(_) if flags & rtld::NOLOAD != 0 => {
                return Err(Error::not_found(name));
            }
            Ok(f) => f,
        };
        let first_new = self.objects.len();
        let is_main = self.objects().next().is_none();
        let r = self.load_tree(name, file, is_main, flags, ext);
        let new: Vec<ObjectId> = (first_new..self.objects.len())
            .filter(|&i| self.get(i).is_some())
            .collect();
        match r.and_then(|root| {
            self.stats.map += t0.elapsed();
            self.link_new(root, &new, ext)?;
            Ok(root)
        }) {
            Ok(root) => {
                let init_order = self.init_order(root);
                Ok(Loaded { root, init_order })
            }
            Err(e) => {
                // Undo: nothing of a failed load stays mapped.
                for id in new.into_iter().rev() {
                    self.drop_object(id);
                }
                Err(e)
            }
        }
    }

    /// Adds `root`'s local group to the global group of `ns` (`dlopen`:
    /// opened with `RTLD_GLOBAL`, shared with namespaces created later).
    fn make_global(&mut self, root: ObjectId, ns: NsId, dlopen: bool) {
        for id in self.local_group(root) {
            if dlopen {
                self.obj_mut(id).dlopen_global = true;
            }
            if ns == namespace::DEFAULT {
                if !self.obj(id).global {
                    self.obj_mut(id).global = true;
                    self.global.push(id);
                }
            } else if !self.namespaces[ns].global.contains(&id) {
                self.namespaces[ns].global.push(id);
            }
        }
    }

    /// Breadth-first mapping of `name` (the open `file`, for namespace
    /// `ns`) and its dependencies, each resolved in the namespace of the
    /// object that needs it.
    fn load_tree(
        &mut self,
        name: &str,
        (ns, file): (NsId, Opened),
        is_main: bool,
        flags: i32,
        ext: &ExtInfo,
    ) -> Result<ObjectId> {
        let mut room = ext.reserved;
        let short = Path::new(name)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.to_string());
        let root = self.map_object(&short, file, room.as_mut())?;
        {
            let o = self.obj_mut(root);
            o.is_main = is_main;
            o.refcount = 1;
            o.nodelete |= flags & rtld::NODELETE != 0;
            o.ns = ns;
        }
        let mut queue = VecDeque::from([root]);
        while let Some(id) = queue.pop_front() {
            let needed = self.obj(id).needed.clone();
            let dns = self.obj(id).ns;
            let group_root = self.obj(id).group_root;
            let mut deps = Vec::with_capacity(needed.len());
            for n in needed.iter().filter(|n| *n != crate::host::HOST_LIBRARY) {
                let found = self
                    .resolve_library(dns, n, Some(id), true)
                    .map_err(|e| Error::new(format!("{e} needed by \"{}\"", self.obj(id).name)))?;
                let dep = match found {
                    Found::Loaded(d) => d,
                    Found::New(tns, origin) => {
                        let file = Opened::open(origin)?;
                        if let Some(d) = self.find_loaded_file(tns, file.id) {
                            d
                        } else {
                            let room = room.as_mut().filter(|_| ext.recursive);
                            let d = self.map_object(n, file, room)?;
                            let o = self.obj_mut(d);
                            // A library of another namespace starts a local
                            // group of its own, as in bionic: a system
                            // library never binds to an application's.
                            o.group_root = if tns == dns { group_root } else { d };
                            o.ns = tns;
                            queue.push_back(d);
                            d
                        }
                    }
                };
                self.obj_mut(dep).refcount += 1;
                deps.push(dep);
            }
            self.obj_mut(id).deps = deps;
        }
        if is_main || flags & rtld::GLOBAL != 0 {
            self.make_global(root, ns, !is_main);
        }
        Ok(root)
    }

    /// TLS, relocation, protection and registration of newly mapped objects.
    fn link_new(&mut self, root: ObjectId, new: &[ObjectId], ext: &ExtInfo) -> Result<()> {
        let t = Instant::now();
        let mut relro_offset = 0;
        // The bridge (bionic's loader-side state) links first: it is
        // self-contained and places TLS for everything else.
        if let Some(s) = &self.startup
            && self.obj(root).is_main
        {
            s.set_executable(self.obj(root));
        }
        if self.bridge.is_none()
            && self.runs_code()
            && self.startup.is_some()
            && let Some(b) = new
                .iter()
                .copied()
                .find(|&i| crate::bridge::is_bridge(self.obj(i)))
        {
            self.relocate(b)?;
            self.protect_and_register(b)?;
            crate::debug::trace(format_args!("bridge: init"));
            self.bridge = Some(Bridge::new(self, b)?);
            crate::debug::trace(format_args!("bridge: ready"));
        }
        for &id in new {
            self.register_tls(id)?;
        }
        if !self.static_tls_done && self.obj(root).is_main {
            self.finish_static_tls()?;
        }
        // Dependencies first.
        for &id in new.iter().rev() {
            if !self.obj(id).linked {
                // Translated code is registered before relocation: IFUNC
                // resolvers run during it.
                if self.is_translated(self.obj(id).machine) {
                    self.register_translated(id);
                }
                self.relocate(id)?;
                self.protect_and_register(id)?;
                if let Some(r) = ext.relro.filter(|_| id == root || ext.recursive) {
                    let o = self.obj(id);
                    o.image
                        .share_relro(&o.headers, r.fd, &mut relro_offset, r.write)?;
                }
            }
        }
        self.stats.relocate += t.elapsed();
        Ok(())
    }

    fn protect_and_register(&mut self, id: ObjectId) -> Result<()> {
        let o = self.obj(id);
        o.image.protect(&o.headers)?;
        if self.config.unwind_tables && self.runs_code() && !self.is_translated(o.machine) {
            let _ = crate::unwind::register(o);
        }
        #[cfg(target_arch = "x86_64")]
        if self.runs_code() && !self.is_translated(o.machine) {
            // Raw `syscall` instructions of app code (ADR 0213), before any
            // of it runs; the initializers are entry points too.
            let mut roots = vec![];
            if let Some(f) = o.dynamic.init {
                roots.push(o.addr(f));
            }
            for (a, sz) in [
                o.dynamic.init_array,
                o.dynamic.fini_array,
                o.dynamic.preinit_array,
            ]
            .into_iter()
            .flatten()
            {
                roots.extend(read_fn_array(o, a, sz).unwrap_or_default());
            }
            if let Some(f) = o.dynamic.fini {
                roots.push(o.addr(f));
            }
            crate::rawsys::trap_object(o, &roots);
        }
        let syms = std::mem::take(&mut self.obj_mut(id).local_symbols);
        crate::debug::register(self.obj(id), syms);
        self.pass_library_symbols(id);
        self.obj_mut(id).linked = true;
        Ok(())
    }

    /// Tells the translator where a host library is, and passes the functions
    /// it overrides in one that is not in the global scope
    /// (`register_translated` passes the others).
    fn pass_library_symbols(&self, id: ObjectId) {
        let o = self.obj(id);
        let Some(soname) = o.soname.as_deref() else {
            return;
        };
        if self.is_translated(o.machine) {
            return;
        }
        andruna_xlate::host_library(soname, o.image.base, o.image.base + o.image.size);
        let syms: Vec<(&str, u64)> = andruna_xlate::library_symbol_names(soname)
            .into_iter()
            .filter_map(|n| self.dlsym_in(&[id], n, None, false).map(|a| (n, a)))
            .collect();
        if !syms.is_empty() {
            andruna_xlate::set_host_symbols(&syms);
        }
    }

    /// The executable ranges of a translated object.
    fn translated_code(&self, id: ObjectId) -> Vec<(u64, u64)> {
        let o = self.obj(id);
        o.headers
            .loads()
            .filter(|p| p.p_flags & PF_X != 0)
            .map(|p| (o.addr(p.p_vaddr), o.addr(p.p_vaddr) + p.p_memsz))
            .collect()
    }

    /// Hands a translated object to the translator, with the host symbols
    /// it calls or overrides (resolved here, under the linker's lock, so
    /// that the translator never calls back into the linker).
    fn register_translated(&self, id: ObjectId) {
        let scope = self.global_scope();
        let names = andruna_xlate::host_symbol_names();
        let syms: Vec<(&str, u64)> = names
            .iter()
            .filter_map(|n| self.dlsym_in(&scope, n, None, true).map(|a| (*n, a)))
            .collect();
        andruna_xlate::set_host_symbols(&syms);
        andruna_xlate::set_thread_pointer_fn(tls::current);
        andruna_xlate::set_host_describe_fn(crate::dl::try_describe);
        andruna_xlate::set_signal_host(andruna_xlate::SignalHost {
            alternate_stack: andruna_lx::signal::alternate_stack,
            is_lazy: |a| {
                let a = a as usize;
                andruna_lx::mem::lazy::is_lazy(a) && andruna_lx::mem::stack_region(a).is_some()
            },
            terminate: andruna_lx::signal::terminate,
        });
        andruna_lx::signal::set_guest_stack_pointer(andruna_xlate::guest_stack_pointer);
        let o = self.obj(id);
        let build_id = crate::debug::object_build_id(o).unwrap_or_default();
        let code = self.translated_code(id);
        let _ = andruna_xlate::register_module(
            &o.name,
            &build_id,
            o.image.base,
            o.image.base + o.image.size,
            &code,
        );
        andruna_xlate::register_functions(&function_starts(o));
    }

    fn register_tls(&mut self, id: ObjectId) -> Result<()> {
        let Some(t) = self.obj(id).tls else {
            if self.obj(id).is_main
                && let Some(b) = &self.bridge
            {
                b.tls_exe(None, &self.obj(id).name)?;
            }
            return Ok(());
        };
        if t.module != 0 {
            return Ok(());
        }
        let is_main = self.obj(id).is_main;
        let (module, tp_offset) = if let Some(b) = &self.bridge {
            if is_main {
                b.tls_exe(Some(&t), &self.obj(id).name)?
            } else {
                b.tls_register(&t, id)?
            }
        } else {
            let m = self
                .builtin_tls
                .reserve(t.image, t.filesz, t.memsz, t.align)?;
            (m.id, m.tp_offset)
        };
        let o = self.obj_mut(id);
        let tls = o.tls.as_mut().expect("has TLS");
        tls.module = module;
        tls.tp_offset = tp_offset;
        Ok(())
    }

    fn finish_static_tls(&mut self) -> Result<()> {
        self.static_tls_done = true;
        self.builtin_tls.freeze();
        if let Some(b) = &self.bridge {
            b.tls_finalize()?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------
    // Symbols
    // ---------------------------------------------------------------

    /// Breadth-first tree of `root` over `DT_NEEDED`.
    pub fn local_group(&self, root: ObjectId) -> Vec<ObjectId> {
        let mut seen = HashSet::from([root]);
        let mut out = vec![root];
        let mut i = 0;
        while i < out.len() {
            for &d in &self.obj(out[i]).deps {
                if seen.insert(d) {
                    out.push(d);
                }
            }
            i += 1;
        }
        out
    }

    /// The lookup scope of relocations in `id`.
    fn scope(&self, id: ObjectId) -> Vec<ObjectId> {
        let o = self.obj(id);
        let mut v = Vec::new();
        if o.dynamic.symbolic {
            v.push(id);
        }
        v.extend(self.global_scope_of(o.ns));
        for g in self.local_group(o.group_root) {
            if !v.contains(&g) {
                v.push(g);
            }
        }
        v
    }

    fn find_in(&self, scope: &[ObjectId], name: &[u8], req: Option<&VersionReq>) -> Option<Def> {
        for &i in scope {
            let o = self.obj(i);
            if let Some((_, sym)) = o.lookup(name, req) {
                return Some(Def {
                    addr: o.addr(sym.st_value),
                    obj: Some(i),
                    sym,
                });
            }
        }
        None
    }

    /// The runtime value of a definition (IFUNCs resolved).
    fn value(&self, d: &Def) -> u64 {
        if d.sym.kind() == STT_GNU_IFUNC
            && let Some(o) = d.obj
        {
            if !self.runs_code() {
                return d.addr;
            }
            return self.call_resolver(d.addr, self.obj(o).machine);
        }
        if d.sym.kind() == STT_TLS {
            return d.sym.st_value;
        }
        d.addr
    }

    fn call_resolver(&self, f: u64, machine: u16) -> u64 {
        // SAFETY: an IFUNC resolver of a loaded, relocated object, called
        // with the convention of its architecture (a translated resolver
        // through the translator's entry, with the System V arguments
        // mapped to AAPCS64).
        let r: ResolverFn = unsafe { core::mem::transmute(f) };
        let (hwcap, hwcap2) = if self.is_translated(machine) {
            (andruna_xlate::HWCAP, andruna_xlate::HWCAP2)
        } else {
            (self.hwcap, self.hwcap2)
        };
        let arg = [24u64, hwcap, hwcap2];
        r(hwcap | IFUNC_ARG_HWCAP, arg.as_ptr())
    }

    /// `dlsym` lookup in a scope; host symbols are not visible to dlsym
    /// except through `RTLD_DEFAULT`.
    pub fn dlsym_in(
        &self,
        scope: &[ObjectId],
        name: &str,
        version: Option<&str>,
        with_host: bool,
    ) -> Option<u64> {
        let req = version.map(|v| VersionReq {
            name: v.as_bytes().to_vec(),
            hash: elf_hash(v.as_bytes()),
        });
        if let Some(d) = self.find_in(scope, name.as_bytes(), req.as_ref()) {
            if d.sym.kind() == STT_TLS {
                return self.tls_address(&d);
            }
            return Some(self.value(&d));
        }
        if with_host {
            return self.host.get(name.as_bytes()).copied();
        }
        None
    }

    fn tls_address(&self, d: &Def) -> Option<u64> {
        let t = self.obj(d.obj?).tls?;
        let off = t.tp_offset?;
        Some(
            tls::current()
                .wrapping_add_signed(off)
                .wrapping_add(d.sym.st_value),
        )
    }

    pub fn global_scope(&self) -> Vec<ObjectId> {
        self.global.clone()
    }

    /// The global group of namespace `ns`.
    pub fn global_scope_of(&self, ns: NsId) -> Vec<ObjectId> {
        if ns == namespace::DEFAULT {
            return self.global.clone();
        }
        self.namespaces
            .get(ns)
            .map(|n| n.global.clone())
            .unwrap_or_default()
    }

    pub fn host_symbol(&self, name: &str) -> Option<u64> {
        self.host.get(name.as_bytes()).copied()
    }

    // ---------------------------------------------------------------
    // Relocation
    // ---------------------------------------------------------------

    fn relocate(&mut self, id: ObjectId) -> Result<()> {
        crate::debug::trace(format_args!("relocating {}", self.obj(id).name));
        let mut relas: Vec<Rela> = Vec::new();
        let (mut packed, mut relr) = (0usize, 0usize);
        let o = self.obj(id);
        let d = o.dynamic.clone();
        if let Some((a, sz)) = d.android_rela {
            let p = decode_aps2(o.bytes(a, sz)?, true)
                .map_err(|e| Error::invalid(&o.name, e.message()))?;
            packed += p.len();
            relas.extend(p);
        }
        if let Some((a, sz)) = d.android_rel {
            let p = decode_aps2(o.bytes(a, sz)?, false)
                .map_err(|e| Error::invalid(&o.name, e.message()))?;
            packed += p.len();
            relas.extend(
                p.into_iter()
                    .map(|r| self.rel_addend(id, r))
                    .collect::<Result<Vec<_>>>()?,
            );
        }
        if let Some((a, sz)) = d.rela {
            relas.extend(read_table::<Rela>(o, a, sz)?);
        }
        if let Some((a, sz)) = d.rel {
            for r in read_table::<Rel>(o, a, sz)? {
                let r = Rela {
                    r_offset: r.r_offset,
                    r_info: r.r_info,
                    r_addend: 0,
                };
                relas.push(self.rel_addend(id, r)?);
            }
        }
        if let Some((a, sz)) = d.relr {
            let words: Vec<u64> = read_table::<u64>(o, a, sz)?;
            let bias = o.image.bias;
            let mut targets = Vec::new();
            decode_relr(&words, |off| targets.push(off));
            for off in targets {
                let p = o.check(off, 8)?;
                // SAFETY: RELR targets are words in the object's writable
                // data, mapped read-write until protect (checked above).
                unsafe {
                    (p as *mut u64)
                        .write_unaligned((p as *const u64).read_unaligned().wrapping_add(bias))
                };
                relr += 1;
            }
        }
        if let Some((a, sz)) = d.jmprel {
            if d.pltrel_is_rela {
                relas.extend(read_table::<Rela>(o, a, sz)?);
            } else {
                for r in read_table::<Rel>(o, a, sz)? {
                    let r = Rela {
                        r_offset: r.r_offset,
                        r_info: r.r_info,
                        r_addend: 0,
                    };
                    relas.push(self.rel_addend(id, r)?);
                }
            }
        }
        self.stats.packed += packed;
        self.stats.relr += relr;
        self.stats.relocations += relr;
        let scope = self.scope(id);
        let mut cache: HashMap<u32, Option<Def>> = HashMap::new();
        let mut irelative = Vec::new();
        for r in &relas {
            self.apply(id, r, &scope, &mut cache, &mut irelative)?;
        }
        if self.runs_code() {
            let machine = self.obj(id).machine;
            for (w, f) in irelative {
                let v = self.call_resolver(f, machine);
                // SAFETY: an IRELATIVE target in the object's writable data.
                unsafe { (w as *mut u64).write_unaligned(v) };
            }
        }
        Ok(())
    }

    /// For REL entries, the addend is the word at the target.
    fn rel_addend(&self, id: ObjectId, mut r: Rela) -> Result<Rela> {
        r.r_addend = self.obj(id).read::<i64>(r.r_offset)?;
        Ok(r)
    }

    fn resolve(
        &mut self,
        id: ObjectId,
        si: u32,
        scope: &[ObjectId],
        cache: &mut HashMap<u32, Option<Def>>,
    ) -> Result<Option<Def>> {
        if let Some(d) = cache.get(&si) {
            return Ok(*d);
        }
        let o = self.obj(id);
        let sym = o.sym(si as usize)?;
        let def = if sym.is_defined() && sym.bind() == STB_LOCAL {
            Some(Def {
                addr: o.addr(sym.st_value),
                obj: Some(id),
                sym,
            })
        } else {
            let name = o.string(u64::from(sym.st_name))?.to_vec();
            let req = o.version_req(si as usize)?;
            self.stats.lookups += 1;
            match self.find_in(scope, &name, req.as_ref()) {
                Some(d) => Some(d),
                None => {
                    if let Some(&a) = self.host.get(&name) {
                        self.stats.host_bindings += 1;
                        Some(Def {
                            addr: a,
                            obj: None,
                            sym,
                        })
                    } else if sym.bind() == STB_WEAK {
                        None
                    } else {
                        let n = String::from_utf8_lossy(&name).into_owned();
                        if !self.config.unresolved_stubs {
                            return Err(Error::symbol(&n, &self.obj(id).name));
                        }
                        let stub = crate::host::unresolved_stub(&n)?;
                        self.stats.unresolved.push(n);
                        Some(Def {
                            addr: stub,
                            obj: None,
                            sym,
                        })
                    }
                }
            }
        };
        cache.insert(si, def);
        Ok(def)
    }

    fn apply(
        &mut self,
        id: ObjectId,
        r: &Rela,
        scope: &[ObjectId],
        cache: &mut HashMap<u32, Option<Def>>,
        irelative: &mut Vec<(u64, u64)>,
    ) -> Result<()> {
        let machine = self.obj(id).machine;
        let kind = RelKind::of(machine, r_type(r.r_info));
        let si = r_sym(r.r_info);
        let at = self.obj(id).check(r.r_offset, 8)?;
        let bias = self.obj(id).image.bias;
        let a = r.r_addend as u64;
        let def = if si != 0 && kind.needs_symbol() {
            self.resolve(id, si, scope, cache)?
        } else {
            None
        };
        let s = def.map(|d| self.value(&d)).unwrap_or(0);
        let write = |v: u64| {
            // SAFETY: the target lies in the object's image (checked) and is
            // writable until protect.
            unsafe { (at as *mut u64).write_unaligned(v) }
        };
        match kind {
            RelKind::None => {}
            RelKind::Relative => write(bias.wrapping_add(a)),
            RelKind::Abs64 | RelKind::GlobDat | RelKind::JumpSlot => write(s.wrapping_add(a)),
            RelKind::IRelative => irelative.push((at, bias.wrapping_add(a))),
            RelKind::DtpMod => {
                let m = match def {
                    Some(Def { obj: Some(o), .. }) => self.module_of(o)?,
                    None if si == 0 => self.module_of(id)?,
                    None => 0,
                    Some(_) => {
                        return Err(Error::invalid(
                            &self.obj(id).name,
                            "TLS symbol bound to the host",
                        ));
                    }
                };
                write(m as u64);
            }
            RelKind::DtpOff => write(s.wrapping_add(a)),
            RelKind::TpOff => {
                let (m, v) = self.tls_target(id, si, def)?;
                let off = self.static_offset(m)?;
                write((off as u64).wrapping_add(v).wrapping_add(a));
            }
            RelKind::TlsDesc => {
                self.stats.tlsdesc += 1;
                let (func, arg) = self.tlsdesc(id, si, def, a)?;
                write(func);
                // SAFETY: a TLSDESC slot is two words; the second lies in
                // the same writable data.
                unsafe { ((at + 8) as *mut u64).write_unaligned(arg) };
            }
            RelKind::Copy => {
                return Err(Error::invalid(
                    &self.obj(id).name,
                    "copy relocations are not supported",
                ));
            }
            RelKind::Unknown(t) => {
                return Err(Error::invalid(
                    &self.obj(id).name,
                    &format!("unknown relocation type {t} at {:#x}", r.r_offset),
                ));
            }
        }
        self.stats.relocations += 1;
        Ok(())
    }

    fn module_of(&self, id: ObjectId) -> Result<usize> {
        self.obj(id)
            .tls
            .map(|t| t.module)
            .filter(|&m| m != 0)
            .ok_or_else(|| Error::invalid(&self.obj(id).name, "TLS relocation without PT_TLS"))
    }

    /// The defining object and symbol offset of a TLS relocation.
    fn tls_target(&self, id: ObjectId, si: u32, def: Option<Def>) -> Result<(ObjectId, u64)> {
        match def {
            Some(Def {
                obj: Some(o), sym, ..
            }) => Ok((o, sym.st_value)),
            None if si == 0 => Ok((id, 0)),
            _ => Err(Error::invalid(
                &self.obj(id).name,
                "TLS relocation against an undefined or host symbol",
            )),
        }
    }

    fn static_offset(&self, id: ObjectId) -> Result<i64> {
        self.obj(id).tls.and_then(|t| t.tp_offset).ok_or_else(|| {
            Error::invalid(
                &self.obj(id).name,
                "static TLS relocation (initial-exec) against a dynamically loaded TLS module",
            )
        })
    }

    fn tlsdesc(&mut self, id: ObjectId, si: u32, def: Option<Def>, a: u64) -> Result<(u64, u64)> {
        let machine = self.obj(id).machine;
        if self.is_translated(machine) {
            return self.tlsdesc_translated(id, si, def, a);
        }
        let run = self.runs_code();
        if si != 0 && def.is_none() {
            let f = if run {
                tls::tlsdesc_undefined_weak(machine)?
            } else {
                0
            };
            return Ok((f, a));
        }
        let (m, v) = self.tls_target(id, si, def)?;
        let t = self.obj(m).tls.expect("TLS target");
        if let Some(off) = t.tp_offset {
            let f = if run {
                tls::tlsdesc_static(machine)?
            } else {
                0
            };
            return Ok((f, (off as u64).wrapping_add(v).wrapping_add(a)));
        }
        let b = self
            .bridge
            .as_ref()
            .ok_or_else(|| Error::new("dynamic TLS needs bionic"))?;
        let (f, generation) = (b.tlsdesc_dynamic(), b.tls_generation(t.module)?);
        let arg = Box::new([generation, t.module as u64, v.wrapping_add(a)]);
        let p = arg.as_ptr() as u64;
        self.tlsdesc_args.entry(id).or_default().push(arg);
        Ok((f, p))
    }

    /// TLSDESC of a translated object: the translator's resolvers. The
    /// guest's TPIDR_EL0 is the x64 thread pointer, so the offsets are the
    /// x64 layout's.
    fn tlsdesc_translated(
        &mut self,
        id: ObjectId,
        si: u32,
        def: Option<Def>,
        a: u64,
    ) -> Result<(u64, u64)> {
        let (fstatic, fdynamic, fweak) = andruna_xlate::tlsdesc_resolvers()
            .ok_or_else(|| Error::new("arm64 translation is not available"))?;
        if si != 0 && def.is_none() {
            return Ok((fweak, a));
        }
        let (m, v) = self.tls_target(id, si, def)?;
        let t = self.obj(m).tls.expect("TLS target");
        if let Some(off) = t.tp_offset {
            return Ok((fstatic, (off as u64).wrapping_add(v).wrapping_add(a)));
        }
        let b = self
            .bridge
            .as_ref()
            .ok_or_else(|| Error::new("dynamic TLS needs bionic"))?;
        let generation = b.tls_generation(t.module)?;
        let arg = Box::new([generation, t.module as u64, v.wrapping_add(a)]);
        let p = arg.as_ptr() as u64;
        self.tlsdesc_args.entry(id).or_default().push(arg);
        Ok((fdynamic, p))
    }

    // ---------------------------------------------------------------
    // Initializers, finalizers, unloading
    // ---------------------------------------------------------------

    /// Post-order over `DT_NEEDED` from `root`, objects not initialized yet.
    fn init_order(&self, root: ObjectId) -> Vec<ObjectId> {
        fn visit(l: &Linker, id: ObjectId, seen: &mut HashSet<ObjectId>, out: &mut Vec<ObjectId>) {
            if !seen.insert(id) || l.obj(id).initialized {
                return;
            }
            for &d in &l.obj(id).deps {
                visit(l, d, seen, out);
            }
            out.push(id);
        }
        let mut out = vec![];
        visit(self, root, &mut HashSet::new(), &mut out);
        out
    }

    /// The initializer functions of `order`, marking the objects
    /// initialized: the executable's preinit array first, then each
    /// object's `DT_INIT` and `DT_INIT_ARRAY`.
    pub fn init_fns(&mut self, order: &[ObjectId]) -> Result<Vec<u64>> {
        let mut fns = vec![];
        for &id in order {
            let o = self.obj(id);
            if o.is_main
                && let Some((a, sz)) = o.dynamic.preinit_array
            {
                fns.splice(0..0, read_fn_array(o, a, sz)?);
            }
        }
        for &id in order {
            let o = self.obj(id);
            if let Some(f) = o.dynamic.init {
                fns.push(o.addr(f));
            }
            if let Some((a, sz)) = o.dynamic.init_array {
                fns.extend(read_fn_array(o, a, sz)?);
            }
            self.obj_mut(id).initialized = true;
        }
        Ok(fns)
    }

    /// Drops a reference to `root`; returns the finalizers to run (in
    /// order) and the objects to unmap afterwards with [`Self::unmap`].
    pub fn release(&mut self, root: ObjectId) -> Result<(Vec<u64>, Vec<ObjectId>)> {
        let mut dead = vec![];
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let o = self.obj_mut(id);
            o.refcount = o.refcount.saturating_sub(1);
            if o.refcount == 0 && !o.nodelete && !o.is_main {
                dead.push(id);
                stack.extend(self.obj(id).deps.iter().copied());
            }
        }
        let mut fns = vec![];
        for &id in &dead {
            let o = self.obj(id);
            if o.initialized {
                if let Some((a, sz)) = o.dynamic.fini_array {
                    let mut v = read_fn_array(o, a, sz)?;
                    v.reverse();
                    fns.extend(v);
                }
                if let Some(f) = o.dynamic.fini {
                    fns.push(o.addr(f));
                }
            }
        }
        Ok((fns, dead))
    }

    /// Adds `delta` references to an object (thread-local destructors of
    /// a DSO keep it loaded).
    pub fn adjust_refcount(&mut self, id: ObjectId, delta: isize) {
        let o = self.obj_mut(id);
        o.refcount = o.refcount.saturating_add_signed(delta);
    }

    /// Unmaps objects released by [`Self::release`].
    pub fn unmap(&mut self, dead: &[ObjectId]) {
        for &id in dead {
            if let (Some(t), Some(b)) = (self.obj(id).tls, &self.bridge)
                && t.module != 0
            {
                let _ = b.tls_unregister(t.module);
            }
            crate::debug::unregister(self.obj(id));
            self.drop_object(id);
        }
    }

    fn drop_object(&mut self, id: ObjectId) {
        if self.get(id).is_some_and(|o| self.is_translated(o.machine)) {
            let code = self.translated_code(id);
            andruna_xlate::unregister_module(self.obj(id).image.base, &code);
        }
        if let Some(mut o) = self.objects[id].take() {
            self.global.retain(|&g| g != id);
            for n in &mut self.namespaces {
                n.global.retain(|&g| g != id);
                n.shared.retain(|&g| g != id);
            }
            self.tlsdesc_args.remove(&id);
            crate::unwind::unregister(&o);
            #[cfg(target_arch = "x86_64")]
            crate::rawsys::forget(o.image.base, o.image.base + o.image.size);
            o.image.unmap();
        }
    }
}

/// How a relocation type is applied, independent of the architecture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelKind {
    None,
    Relative,
    Abs64,
    GlobDat,
    JumpSlot,
    IRelative,
    DtpMod,
    DtpOff,
    TpOff,
    TlsDesc,
    Copy,
    Unknown(u32),
}

impl RelKind {
    pub fn of(machine: u16, ty: u32) -> RelKind {
        use RelKind::*;
        match machine {
            EM_X86_64 => match ty {
                x86_64::R_NONE => None,
                x86_64::R_RELATIVE => Relative,
                x86_64::R_64 => Abs64,
                x86_64::R_GLOB_DAT => GlobDat,
                x86_64::R_JUMP_SLOT => JumpSlot,
                x86_64::R_IRELATIVE => IRelative,
                x86_64::R_DTPMOD64 => DtpMod,
                x86_64::R_DTPOFF64 => DtpOff,
                x86_64::R_TPOFF64 => TpOff,
                x86_64::R_TLSDESC => TlsDesc,
                x86_64::R_COPY => Copy,
                t => Unknown(t),
            },
            EM_AARCH64 => match ty {
                aarch64::R_NONE => None,
                aarch64::R_RELATIVE => Relative,
                aarch64::R_ABS64 => Abs64,
                aarch64::R_GLOB_DAT => GlobDat,
                aarch64::R_JUMP_SLOT => JumpSlot,
                aarch64::R_IRELATIVE => IRelative,
                aarch64::R_TLS_DTPMOD64 => DtpMod,
                aarch64::R_TLS_DTPREL64 => DtpOff,
                aarch64::R_TLS_TPREL64 => TpOff,
                aarch64::R_TLSDESC => TlsDesc,
                aarch64::R_COPY => Copy,
                t => Unknown(t),
            },
            _ => Unknown(ty),
        }
    }

    fn needs_symbol(self) -> bool {
        !matches!(self, RelKind::None | RelKind::Relative | RelKind::IRelative)
    }
}

/// The function entry points of an object: its defined `STT_FUNC` dynamic
/// symbols and the starts of the functions in `.eh_frame_hdr`'s table (kept
/// in stripped libraries, which have no other record of static functions).
fn function_starts(o: &Object) -> Vec<u64> {
    let mut v = Vec::new();
    for i in 1..o.nsyms {
        if let Ok(s) = o.sym(i)
            && s.is_defined()
            && s.kind() == STT_FUNC
        {
            v.push(o.addr(s.st_value));
        }
    }
    if let Some(p) = o.headers.eh_frame_hdr()
        && let Ok(hdr) = o.bytes(p.p_vaddr, p.p_memsz)
    {
        let base = o.addr(p.p_vaddr);
        v.extend(eh_frame_hdr_starts(hdr, base));
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// The initial locations of `.eh_frame_hdr`'s binary search table, for
/// the encoding linkers write (`eh_frame_ptr` 4 bytes, `fde_count` udata4,
/// table datarel sdata4); other encodings give nothing.
fn eh_frame_hdr_starts(hdr: &[u8], base: u64) -> Vec<u64> {
    const UDATA4: u8 = 0x03;
    const DATAREL_SDATA4: u8 = 0x3b;
    if hdr.len() < 12 || hdr[0] != 1 || hdr[2] != UDATA4 || hdr[3] != DATAREL_SDATA4 {
        return Vec::new();
    }
    if !matches!(hdr[1] & 0x0f, 0x03 | 0x0b) {
        return Vec::new();
    }
    let count = u32::from_le_bytes(hdr[8..12].try_into().expect("4 bytes")) as usize;
    let table = &hdr[12..];
    (0..count.min(table.len() / 8))
        .map(|i| {
            let loc = i32::from_le_bytes(table[i * 8..i * 8 + 4].try_into().expect("4 bytes"));
            base.wrapping_add_signed(i64::from(loc))
        })
        .collect()
}

fn read_table<T: Copy>(o: &Object, a: u64, sz: u64) -> Result<Vec<T>> {
    let n = core::mem::size_of::<T>() as u64;
    if !sz.is_multiple_of(n) {
        return Err(Error::invalid(
            &o.name,
            "relocation table size is not a multiple of its entry",
        ));
    }
    o.check(a, sz)?;
    (0..sz / n).map(|i| o.read::<T>(a + i * n)).collect()
}

fn read_fn_array(o: &Object, a: u64, sz: u64) -> Result<Vec<u64>> {
    Ok(read_table::<u64>(o, a, sz)?
        .into_iter()
        .filter(|&f| f != 0 && f != u64::MAX)
        .collect())
}

/// Whether a library name is a path rather than a name to search.
fn is_path(name: &str) -> bool {
    name.contains('/') || Path::new(name).is_absolute()
}

/// Where the file at `path` is (a Windows path, a guest path, or an entry
/// of an archive on either, `archive!/entry`); `None` when there is no
/// such file. An archive entry that exists is returned even when it cannot
/// be mapped (compressed, not page aligned): mapping reports why.
fn origin_of(path: &str) -> Option<Origin> {
    if let Some((zip, entry)) = crate::archive::split(path) {
        let host = Path::new(zip).is_file();
        let guest = zip.starts_with('/') && crate::guestfs::exists(zip);
        if !host && !guest {
            return None;
        }
        let mut src = open_file(zip, host).ok()?;
        let size = src.size().ok()?;
        return match crate::archive::find(&mut *src, size, entry, path) {
            Ok(None) => None,
            _ if host => Some(Origin::Host(PathBuf::from(path))),
            _ => Some(Origin::Guest(path.to_string())),
        };
    }
    if Path::new(path).is_file() {
        return Some(Origin::Host(PathBuf::from(path)));
    }
    if path.starts_with('/') && crate::guestfs::exists(path) {
        return Some(Origin::Guest(path.to_string()));
    }
    None
}

/// A file to read objects from, with its size.
trait SizedSource: SegmentSource {
    fn size(&self) -> Result<u64>;
}

impl SizedSource for HostFile {
    fn size(&self) -> Result<u64> {
        self.file
            .metadata()
            .map(|m| m.len())
            .map_err(|e| Error::new(format!("cannot read the file size: {e}")))
    }
}

impl SizedSource for crate::guestfs::GuestFile {
    fn size(&self) -> Result<u64> {
        crate::guestfs::GuestFile::size(self)
    }
}

fn open_file(path: &str, host: bool) -> Result<Box<dyn SizedSource>> {
    if host {
        // Through lx where a mount holds the file: its segments are then
        // file mappings, shared between processes (crate::image).
        if let Some(g) = crate::guestfs::guest_path_of(Path::new(path))
            && let Ok(f) = crate::guestfs::GuestFile::open(&g)
        {
            return Ok(Box::new(f));
        }
        if let Ok(f) = crate::guestfs::GuestFile::from_host(Path::new(path)) {
            return Ok(Box::new(f));
        }
        let f = std::fs::File::open(path)
            .map_err(|e| Error::new(format!("cannot open \"{path}\": {e}")))?;
        Ok(Box::new(HostFile { file: f }))
    } else {
        Ok(Box::new(crate::guestfs::GuestFile::open(path)?))
    }
}

/// Opens an object's file: the file itself, or its entry in an archive.
fn open_source(path: &str, host: bool) -> Result<Box<dyn SegmentSource>> {
    let Some((zip, entry)) = crate::archive::split(path) else {
        let f = open_file(path, host)?;
        return Ok(Box::new(Unsized(f)));
    };
    let mut src = open_file(zip, host)?;
    let size = src.size()?;
    let e = crate::archive::find(&mut *src, size, entry, path)?
        .ok_or_else(|| Error::not_found(path))?;
    Ok(Box::new(crate::archive::EntrySource {
        inner: Box::new(Unsized(src)),
        entry: e,
    }))
}

/// A [`SizedSource`] used as a plain [`SegmentSource`].
struct Unsized(Box<dyn SizedSource>);

impl SegmentSource for Unsized {
    unsafe fn copy_to(&mut self, off: u64, len: u64, dst: *mut u8) -> Result<()> {
        // SAFETY: forwarded caller contract.
        unsafe { self.0.copy_to(off, len, dst) }
    }

    fn lx_fd(&self) -> Option<i32> {
        self.0.lx_fd()
    }

    fn file_offset(&self) -> u64 {
        self.0.file_offset()
    }

    fn ident(&self) -> Option<(u64, u64)> {
        self.0.ident()
    }
}

/// Reads the start of a file: at least the header and the program headers.
fn read_head(src: &mut dyn SegmentSource, name: &str) -> Result<Vec<u8>> {
    let mut head = vec![0u8; 64];
    // SAFETY: `head` is writable for 64 bytes.
    unsafe { src.copy_to(0, 64, head.as_mut_ptr()) }
        .map_err(|_| Error::invalid(name, "file too short for an ELF header"))?;
    let eh: Ehdr = read_at(&head, 0).expect("64 bytes");
    let end = eh
        .e_phoff
        .checked_add(u64::from(eh.e_phnum) * u64::from(eh.e_phentsize))
        .filter(|&e| e <= 1 << 20)
        .ok_or_else(|| Error::invalid(name, "bad program header table"))?
        .max(64);
    head.resize(end as usize, 0);
    // SAFETY: `head` is writable for `end` bytes.
    unsafe { src.copy_to(0, end, head.as_mut_ptr()) }
        .map_err(|_| Error::invalid(name, "program header table outside the file"))?;
    Ok(head)
}

/// Calls guest functions of the `(argc, argv, envp)` shape.
pub fn run_init_fns(fns: &[u64], argc: i32, argv: *const *const u8, envp: *const *const u8) {
    for &f in fns {
        // SAFETY: an initializer of a loaded, relocated object.
        let f: InitFn = unsafe { core::mem::transmute(f) };
        f(argc, argv, envp);
    }
}

/// Calls guest finalizers.
pub fn run_fini_fns(fns: &[u64]) {
    for &f in fns {
        // SAFETY: a finalizer of a loaded, relocated object.
        let f: VoidFn = unsafe { core::mem::transmute(f) };
        f();
    }
}
