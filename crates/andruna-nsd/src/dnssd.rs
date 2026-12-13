//! Windows' DNS-SD API (`dnsapi.dll`, Windows 10 1809 and later): browse,
//! resolve, register and deregister through Windows' own mDNS responder,
//! the DNS Client service (ADR 0212).
//!
//! Every call is asynchronous: Windows calls back on a thread of its own
//! with the context pointer the request gave. The context here is a
//! number, never a pointer, looked up in a table: a callback that comes
//! after its owner is gone (a browse's last callback comes after its
//! cancel) finds nothing and does nothing.
//!
//! What Windows keeps a pointer to (a request, its strings and the cancel
//! handle, which "must remain valid until the query is canceled") lives on
//! the heap at a fixed address. When the call has ended or been cancelled
//! it goes to a list that frees it 30 s later, so a late write or read by
//! Windows' threads never meets freed memory.
//!
//! Registrations belong to the DNS Client service, not to the process
//! that made them: they stay after the process ends until they are
//! deregistered by name (measured on Windows 11 26300). The caller keeps
//! a list to clean up after a crash (`service.rs`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::NetworkManagement::Dns::{
    DNS_RECORDW, DNS_SERVICE_BROWSE_REQUEST, DNS_SERVICE_BROWSE_REQUEST_0, DNS_SERVICE_CANCEL,
    DNS_SERVICE_INSTANCE, DNS_SERVICE_REGISTER_REQUEST, DNS_SERVICE_RESOLVE_REQUEST, DNS_TYPE_PTR,
    DnsFree, DnsFreeRecordList, DnsServiceBrowse, DnsServiceBrowseCancel,
    DnsServiceConstructInstance, DnsServiceDeRegister, DnsServiceFreeInstance, DnsServiceRegister,
    DnsServiceResolve, DnsServiceResolveCancel,
};
use windows::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows::core::{HSTRING, PCWSTR, PWSTR};

/// `DNS_REQUEST_PENDING`: the call started; its callback follows.
const DNS_REQUEST_PENDING: i32 = 9506;
/// `ERROR_CANCELLED`: the last callback of a cancelled call.
pub const ERROR_CANCELLED: u32 = 1223;
const QUERY_REQUEST_VERSION1: u32 = 1;

/// A PTR answer of a browse: an instance's full name and its time to live
/// in seconds (0: the instance said goodbye).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ptr {
    pub instance: String,
    pub ttl: u32,
}

/// A resolved or registered instance as Windows gives it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Instance {
    /// The full name (`Name._http._tcp.local`), escaped.
    pub full_name: String,
    pub host: String,
    pub port: u16,
    pub ip4: Option<[u8; 4]>,
    pub ip6: Option<[u8; 16]>,
    pub properties: Vec<(String, String)>,
    pub iface: u32,
}

type BrowseFn = Arc<dyn Fn(u32, Vec<Ptr>) + Send + Sync>;

#[derive(Default)]
struct Table {
    browses: HashMap<usize, BrowseFn>,
    waiters: HashMap<usize, Sender<(u32, Option<Instance>)>>,
    /// Running resolves' requests and cancel handles.
    resolves: HashMap<usize, Box<ResolveState>>,
}

/// Memory Windows had a pointer to, kept a while after its call ended.
struct Grave(#[allow(dead_code)] Box<dyn std::any::Any>);

// SAFETY: the box only holds requests, handles and strings that no thread
// of ours reads again; it is moved between threads only to be dropped.
unsafe impl Send for Grave {}

/// Keeps `b` for 30 s, then frees it (on a later call).
fn bury(b: Box<dyn std::any::Any>) {
    static GRAVES: Mutex<Vec<(Instant, Grave)>> = Mutex::new(Vec::new());
    let mut g = GRAVES.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    g.retain(|(t, _)| now.duration_since(*t) < Duration::from_secs(30));
    g.push((now, Grave(b)));
}

fn table() -> &'static Mutex<Table> {
    static T: OnceLock<Mutex<Table>> = OnceLock::new();
    T.get_or_init(Mutex::default)
}

fn lock() -> std::sync::MutexGuard<'static, Table> {
    table().lock().unwrap_or_else(|e| e.into_inner())
}

fn next_context() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: Windows gives a NUL-terminated UTF-16 string that lives for
    // the callback.
    unsafe { p.to_string() }.unwrap_or_default()
}

/// An owned copy of what `p` points to.
///
/// # Safety
/// `p` is null or a `DNS_SERVICE_INSTANCE` Windows gave a callback.
unsafe fn copy_instance(p: *const DNS_SERVICE_INSTANCE) -> Option<Instance> {
    // SAFETY: the caller's contract.
    let i = unsafe { p.as_ref() }?;
    let mut properties = Vec::with_capacity(i.dwPropertyCount as usize);
    for k in 0..i.dwPropertyCount as usize {
        // SAFETY: `keys` and `values` hold `dwPropertyCount` entries.
        let (key, value) = unsafe { (*i.keys.add(k), *i.values.add(k)) };
        properties.push((string(key), string(value)));
    }
    Some(Instance {
        full_name: string(i.pszInstanceName),
        host: string(i.pszHostName),
        port: i.wPort,
        // SAFETY: when set, the address fields point to an address of the
        // instance.
        ip4: unsafe { i.ip4Address.as_ref() }.map(|a| a.to_ne_bytes()),
        // SAFETY: as above; every view of the union is its 16 bytes.
        ip6: unsafe { i.ip6Address.as_ref() }.map(|a| unsafe { a.IP6Byte }),
        properties,
        iface: i.dwInterfaceIndex,
    })
}

unsafe extern "system" fn browse_callback(
    status: u32,
    context: *const c_void,
    records: *const DNS_RECORDW,
) {
    let mut ptrs = Vec::new();
    let mut r = records;
    // SAFETY: Windows gives a list of records (or null), each `pNext`
    // the next or null; the PTR view of the data is valid for PTR records.
    while let Some(rec) = unsafe { r.as_ref() } {
        if rec.wType == DNS_TYPE_PTR.0 {
            // SAFETY: as above.
            let host = unsafe { rec.Data.PTR.pNameHost };
            ptrs.push(Ptr {
                instance: string(host),
                ttl: rec.dwTtl,
            });
        }
        r = rec.pNext;
    }
    if !records.is_null() {
        // SAFETY: the list is ours to free (DnsRecordListFree).
        unsafe { DnsFree(Some(records as *const c_void), DnsFreeRecordList) };
    }
    let ctx = context as usize;
    let f = {
        let mut t = lock();
        if status == ERROR_CANCELLED {
            t.browses.remove(&ctx)
        } else {
            t.browses.get(&ctx).cloned()
        }
    };
    if let Some(f) = f
        && status != ERROR_CANCELLED
    {
        f(status, ptrs);
    }
}

unsafe extern "system" fn instance_callback(
    status: u32,
    context: *const c_void,
    instance: *const DNS_SERVICE_INSTANCE,
) {
    // SAFETY: Windows gives null or an instance it made for us.
    let copy = unsafe { copy_instance(instance) };
    if !instance.is_null() {
        // SAFETY: the instance is ours to free.
        unsafe { DnsServiceFreeInstance(instance) };
    }
    let (tx, state) = {
        let mut t = lock();
        let ctx = context as usize;
        (t.waiters.remove(&ctx), t.resolves.remove(&ctx))
    };
    if let Some(state) = state {
        bury(state);
    }
    if let Some(tx) = tx {
        let _ = tx.send((status, copy));
    }
}

/// A browse's request, query and cancel handle, at a fixed address.
struct BrowseState {
    request: DNS_SERVICE_BROWSE_REQUEST,
    cancel: DNS_SERVICE_CANCEL,
    _query: HSTRING,
}

/// A running browse; dropping it cancels it.
pub struct Browse {
    context: usize,
    state: Option<Box<BrowseState>>,
}

// SAFETY: the state holds pointers only Windows uses (to the boxed query);
// the cancel handle is an opaque value Windows accepts from any thread.
unsafe impl Send for Browse {}

impl Drop for Browse {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            // SAFETY: the handle came from DnsServiceBrowse, at the address
            // Windows was given, and is cancelled once.
            unsafe { DnsServiceBrowseCancel(&state.cancel) };
            bury(state);
        }
        // Later callbacks (the cancel's own) find nothing.
        lock().browses.remove(&self.context);
    }
}

/// Browses PTR records of `query` (`_http._tcp.local`) on `iface` (0: all);
/// `on_answer` gets each callback's status and PTR answers until the
/// browse is dropped. Err: Windows' error.
pub fn browse(
    query: &str,
    iface: u32,
    on_answer: impl Fn(u32, Vec<Ptr>) + Send + Sync + 'static,
) -> Result<Browse, i32> {
    let context = next_context();
    lock().browses.insert(context, Arc::new(on_answer));
    let query = HSTRING::from(query);
    let mut state = Box::new(BrowseState {
        request: DNS_SERVICE_BROWSE_REQUEST {
            Version: QUERY_REQUEST_VERSION1,
            InterfaceIndex: iface,
            QueryName: PCWSTR(query.as_ptr()),
            Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 {
                pBrowseCallback: Some(browse_callback),
            },
            pQueryContext: context as *mut c_void,
        },
        cancel: DNS_SERVICE_CANCEL::default(),
        _query: query,
    });
    let st = &mut *state;
    // SAFETY: the request, its query (on the heap, owned by the box) and
    // the cancel handle stay at their addresses until the browse is
    // cancelled and 30 s after (Drop, bury).
    let r = unsafe { DnsServiceBrowse(&st.request, &mut st.cancel) };
    if r != DNS_REQUEST_PENDING {
        lock().browses.remove(&context);
        return Err(r);
    }
    Ok(Browse {
        context,
        state: Some(state),
    })
}

/// A running resolve; [`Resolve::cancel`] ends it with
/// [`ERROR_CANCELLED`].
pub struct Resolve {
    rx: Receiver<(u32, Option<Instance>)>,
}

/// A resolve's request, name and cancel handle, at a fixed address; in
/// the table while the resolve runs.
struct ResolveState {
    request: DNS_SERVICE_RESOLVE_REQUEST,
    cancel: DNS_SERVICE_CANCEL,
    _name: HSTRING,
}

// SAFETY: the state holds pointers only Windows uses (to the boxed name);
// the cancel handle is an opaque value Windows accepts from any thread.
unsafe impl Send for ResolveState {}

/// What can stop a running resolve from another thread.
#[derive(Clone)]
pub struct ResolveCancel(usize);

impl ResolveCancel {
    /// Cancels the resolve if it still runs (its callback has not come).
    pub fn cancel(&self) {
        let state = lock().resolves.remove(&self.0);
        if let Some(state) = state {
            // SAFETY: the handle came from DnsServiceResolve, at the address
            // Windows was given; the resolve's callback has not come (it
            // takes the state first), and the state is kept 30 s more.
            unsafe { DnsServiceResolveCancel(&state.cancel) };
            bury(state);
        }
    }
}

impl Resolve {
    /// Starts resolving `full_name` (`Name._http._tcp.local`) on `iface`.
    pub fn start(full_name: &str, iface: u32) -> Result<(Self, ResolveCancel), i32> {
        let context = next_context();
        let (tx, rx) = mpsc::channel();
        lock().waiters.insert(context, tx);
        let name = HSTRING::from(full_name);
        let mut state = Box::new(ResolveState {
            request: DNS_SERVICE_RESOLVE_REQUEST {
                Version: QUERY_REQUEST_VERSION1,
                InterfaceIndex: iface,
                QueryName: PWSTR(name.as_ptr() as *mut u16),
                pResolveCompletionCallback: Some(instance_callback),
                pQueryContext: context as *mut c_void,
            },
            cancel: DNS_SERVICE_CANCEL::default(),
            _name: name,
        });
        let request: *const DNS_SERVICE_RESOLVE_REQUEST = &state.request;
        let cancel: *mut DNS_SERVICE_CANCEL = &mut state.cancel;
        // In the table before the call: the callback, which may come at
        // once, takes the state from there.
        lock().resolves.insert(context, state);
        // SAFETY: the boxed request, name and cancel handle keep their
        // addresses (moving the box does not move what it holds) while
        // the resolve runs and 30 s after its callback or cancel took the
        // state (bury), so they are valid whenever Windows uses them.
        let r = unsafe { DnsServiceResolve(request, cancel) };
        if r != DNS_REQUEST_PENDING {
            let state = {
                let mut t = lock();
                t.waiters.remove(&context);
                t.resolves.remove(&context)
            };
            if let Some(state) = state {
                bury(state);
            }
            return Err(r);
        }
        Ok((Self { rx }, ResolveCancel(context)))
    }

    /// Waits up to `timeout` for the answer: Windows' status and the
    /// instance. On timeout the resolve is cancelled and `None` returned.
    pub fn wait(self, timeout: Duration, c: &ResolveCancel) -> Option<(u32, Option<Instance>)> {
        match self.rx.recv_timeout(timeout) {
            Ok(r) => Some(r),
            Err(_) => {
                c.cancel();
                // The cancel's callback (or a late answer) is not awaited.
                None
            }
        }
    }
}

/// The PC's host name in the `.local` domain, as Windows' responder
/// answers it (`DESKTOP-1.local`).
pub fn local_host_name() -> String {
    let mut buf = [0u16; 256];
    let mut n = buf.len() as u32;
    // SAFETY: the buffer and its size are valid.
    let ok = unsafe {
        GetComputerNameExW(
            ComputerNameDnsHostname,
            Some(PWSTR(buf.as_mut_ptr())),
            &mut n,
        )
    };
    let name = if ok.is_ok() {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".into())
    };
    format!("{name}.local")
}

/// Calls one of the register calls with a constructed instance and waits
/// for its callback.
fn register_call(
    full_name: &str,
    host: &str,
    port: u16,
    properties: &[(String, Option<String>)],
    deregister: bool,
    timeout: Duration,
) -> Result<Instance, i32> {
    let keys: Vec<HSTRING> = properties.iter().map(|(k, _)| HSTRING::from(k)).collect();
    let values: Vec<Option<HSTRING>> = properties
        .iter()
        .map(|(_, v)| v.as_deref().map(HSTRING::from))
        .collect();
    let key_ptrs: Vec<PCWSTR> = keys.iter().map(|k| PCWSTR(k.as_ptr())).collect();
    let value_ptrs: Vec<PCWSTR> = values
        .iter()
        .map(|v| v.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())))
        .collect();
    // SAFETY: the strings and the arrays of `properties.len()` entries live
    // across the call; Windows copies them into the instance.
    let instance = unsafe {
        DnsServiceConstructInstance(
            &HSTRING::from(full_name),
            &HSTRING::from(host),
            None,
            None,
            port,
            0,
            0,
            properties.len() as u32,
            if key_ptrs.is_empty() {
                std::ptr::null()
            } else {
                key_ptrs.as_ptr()
            },
            if value_ptrs.is_empty() {
                std::ptr::null()
            } else {
                value_ptrs.as_ptr()
            },
        )
    };
    if instance.is_null() {
        return Err(-1);
    }
    let context = next_context();
    let (tx, rx) = mpsc::channel();
    lock().waiters.insert(context, tx);
    let request = Box::new(RegisterState(DNS_SERVICE_REGISTER_REQUEST {
        Version: QUERY_REQUEST_VERSION1,
        InterfaceIndex: 0,
        pServiceInstance: instance,
        pRegisterCompletionCallback: Some(instance_callback),
        pQueryContext: context as *mut c_void,
        hCredentials: Default::default(),
        unicastEnabled: false.into(),
    }));
    // SAFETY: the boxed request and its instance stay at their addresses
    // until the callback came and 30 s after (bury), or forever when the
    // wait gives up (leaked, never freed while Windows may read them).
    let r = unsafe {
        if deregister {
            DnsServiceDeRegister(&request.0, None)
        } else {
            DnsServiceRegister(&request.0, None)
        }
    } as i32;
    if r != DNS_REQUEST_PENDING {
        lock().waiters.remove(&context);
        // Windows did not take the request: its drop frees the instance.
        drop(request);
        return Err(r);
    }
    match rx.recv_timeout(timeout) {
        Ok((status, copy)) => {
            // The call ended; Windows' thread may still be returning from
            // the callback, so the request and instance are kept a while.
            bury(request);
            if status != 0 {
                return Err(status as i32);
            }
            Ok(copy.unwrap_or_else(|| Instance {
                full_name: full_name.to_string(),
                ..Default::default()
            }))
        }
        Err(_) => {
            lock().waiters.remove(&context);
            std::mem::forget(request);
            Err(-2)
        }
    }
}

/// A register or deregister request; dropping it frees its instance.
struct RegisterState(DNS_SERVICE_REGISTER_REQUEST);

impl Drop for RegisterState {
    fn drop(&mut self) {
        // SAFETY: the instance came from DnsServiceConstructInstance and
        // its call ended (30 s before, see bury).
        unsafe { DnsServiceFreeInstance(self.0.pServiceInstance) };
    }
}

/// Advertises `full_name` (`Name._http._tcp.local`, escaped) at `host`
/// and `port` with TXT `properties` on every interface. Ok: the full name
/// Windows registered (it renames a name in use: `Name(1)`).
pub fn register(
    full_name: &str,
    host: &str,
    port: u16,
    properties: &[(String, Option<String>)],
    timeout: Duration,
) -> Result<String, i32> {
    register_call(full_name, host, port, properties, false, timeout).map(|i| i.full_name)
}

/// Withdraws the registration of `full_name` (the name Windows gave it):
/// Windows sends its goodbye.
pub fn deregister(full_name: &str, host: &str, timeout: Duration) -> Result<(), i32> {
    register_call(full_name, host, 1, &[], true, timeout).map(|_| ())
}
