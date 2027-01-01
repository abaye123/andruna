//! sysd's end of the broker channel (`andruna_ipc::broker`, ADR 0073,
//! ADR 0074, ADR 0091, ADR 0136): the calls the system server's
//! `clipboard` service, Andruna's documents provider, the keystore
//! service, the `location` service and the sensor service (ADR 0167)
//! forward for apps.
//!
//! [`Broker::serve`] runs one channel: each call is answered on a thread
//! of its own (a file picker waits for the user while clipboard calls go
//! on), replies are sent whole (their parts one after another), and the
//! clipboard's change notices go out as `ClipChanged`. A file the caller
//! may open is opened here and its handle duplicated into the system
//! server's process ([`Peer`]); the reply carries the handle's value
//! there.
//!
//! The system server starts with the framework build (ADR 0051, branch
//! work); until then the channel is exercised by `tests/broker.rs`.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::{Arc, Mutex};
use std::thread;

use andruna_ipc::broker::{
    Assembler, Call, Caller, ChooseTarget, DecodeError, ErrorCode, LocationMode, Message, Notice,
    PickAction, Reply,
};
use andruna_seqpacket::{Error as PacketError, Send as How, SeqPacket};

use crate::clipboard::{ClipError, Clipboard};
use crate::dialogs::{self, RequestError};
use crate::documents::{self, DocError, Documents};
use crate::keystore::KeystoreService;
use crate::processes::ProcessKey;
use crate::task_windows::WindowKey;
use crate::{info, warn};

/// The process handles are duplicated into: the system server.
pub struct Peer {
    process: OwnedHandle,
}

impl Peer {
    /// A process handle with `PROCESS_DUP_HANDLE` access.
    pub fn new(process: OwnedHandle) -> Self {
        Self { process }
    }

    /// This process (tests: the client end is here too).
    pub fn current() -> io::Result<Self> {
        documents::open_process_for_handles(std::process::id()).map(Self::new)
    }

    fn give(&self, f: &File) -> io::Result<u64> {
        documents::duplicate_into(f.as_raw_handle(), self.process.as_raw_handle())
    }

    pub fn raw(&self) -> RawHandle {
        self.process.as_raw_handle()
    }
}

/// The services behind the channel.
pub struct Broker {
    clipboard: Arc<Clipboard>,
    documents: Arc<Documents>,
    keystore: Option<Arc<KeystoreService>>,
    permissions: Option<PermissionHandler>,
    /// Whether a package may use the local network now (ADR 0247).
    local_network: Option<LocalNetworkCheck>,
    chooser: Option<ChooserHandler>,
    location: Option<LocationHandler>,
    location_changes: Option<LocationWatch>,
    /// The Bluetooth service of the channel being served (ADR 0135).
    bluetooth: Mutex<Option<Arc<andruna_bluetooth::service::Service>>>,
    /// What it is made of (ADR 0268).
    bluetooth_parts: Option<andruna_bluetooth::service::Parts>,
    /// The sensor service of the channel being served (ADR 0167).
    sensors: Mutex<Option<Arc<andruna_sensors::service::Service>>>,
    /// The network service discovery of the channel being served (ADR
    /// 0212).
    nsd: Mutex<Option<Arc<andruna_nsd::service::Service>>>,
    /// The NFC service of the channel being served (ADR 0230), and the
    /// readers it uses.
    nfc: Mutex<Option<Arc<andruna_nfc::service::Service>>>,
    nfc_readers: Option<Arc<dyn andruna_nfc::pcsc::Readers>>,
    /// Where the NSD service keeps the names it registered.
    nsd_ledger: Option<std::path::PathBuf>,
    /// The PC's Wi-Fi (ADR 0267); stays when a channel ends.
    wifi: Option<Arc<andruna_wifi::service::Service>>,
    /// Where the files of a package's shared storage are.
    shared_storage: Option<SharedStorage>,
    /// Windows' handlers for intents no Android app handles (ADR 0160).
    uri: Option<Arc<crate::uri::UriHandoff>>,
    /// Windows Hello for the apps (ADR 0169).
    hello: Option<Arc<crate::hello::HelloService>>,
    /// Passkeys for the apps (ADR 0177).
    passkeys: Option<Arc<crate::passkey::PasskeyService>>,
    /// The account manager's accounts (ADR 0181, ADR 0245).
    accounts: Option<Arc<crate::accounts::Accounts>>,
    /// Saved passwords for the `autofill` service (ADR 0208).
    passwords: Option<Arc<crate::passwords::PasswordService>>,
    /// Installs and uninstalls apps ask for (ADR 0211).
    installs: Option<Arc<crate::app_installs::AppInstalls>>,
    /// Downloads apps ask DownloadManager for (ADR 0220).
    downloads: Option<Arc<crate::downloads::Downloads>>,
    /// Windows' contacts for the contacts provider (ADR 0231).
    contacts: Option<ContactsHandler>,
    contacts_changes: Option<ContactsWatch>,
    /// The shared storage of all apps (ADR 0255, ADR 0256).
    shared_media: Option<Arc<crate::shared_media::SharedMedia>>,
    media_changes: Option<MediaWatch>,
    /// Windows' voices for the text to speech service (ADR 0239).
    speech: Option<Arc<crate::speech::SpeechService>>,
    /// What apps share with Windows (ADR 0229).
    share: Option<Arc<crate::share::Share>>,
    /// What apps print (ADR 0242).
    print: Option<Arc<crate::print::Print>>,
    /// Pictures taken for apps (ADR 0240).
    pictures: Option<Arc<crate::pictures::Pictures>>,
    /// Drags over apps' windows: from Windows (ADR 0241) and the apps' own
    /// (ADR 0274).
    drags: Option<Arc<crate::drag::Drags>>,
    /// The apps' windows, for their accessibility trees (ADR 0269).
    windows: Option<Arc<crate::wm::WindowManager>>,
    /// The channel served now: the last one opened.
    current: Mutex<Option<Arc<SeqPacket>>>,
}

pub use crate::documents::shared::SharedStorage;

/// Answers a `Location` call for a caller (ADR 0136): (caller, mode,
/// satellite only, max age ms, timeout ms).
pub type LocationHandler =
    Box<dyn Fn(&Caller, LocationMode, bool, u32, u32) -> Reply + Send + Sync>;

/// Hands the channel's `LocationChanged` sender to the location service
/// (ADR 0153): the function sends the notice for a package (empty for
/// every app).
pub type LocationWatch = Box<dyn Fn(crate::location::ChangeSink) + Send + Sync>;

/// Hands the channel's `MediaChanged` sender to the shared storage's index.
pub type MediaWatch = Box<dyn Fn(Arc<dyn Fn() + Send + Sync>) + Send + Sync>;

/// Answers a `Contacts` call for a caller (ADR 0231).
pub type ContactsHandler =
    Box<dyn Fn(&Caller, &andruna_ipc::contacts::Request) -> Reply + Send + Sync>;

/// Hands the channel's `ContactsChanged` sender to the contacts service.
pub type ContactsWatch = Box<dyn Fn(crate::contacts::Changed) + Send + Sync>;

/// Answers `requestPermissions` for a package: whether each permission is
/// granted (ADR 0134).
pub type PermissionHandler = Box<dyn Fn(&str, &[String]) -> Vec<bool> + Send + Sync>;

/// Whether a package may use the local network; no question.
pub type LocalNetworkCheck = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// Answers `Choose` for a package, with the title, what "Always" is about
/// and the activities (ADR 0187): the one the user chose.
pub type ChooserHandler = Box<
    dyn Fn(&str, &str, &str, &[ChooseTarget]) -> Result<Option<usize>, RequestError> + Send + Sync,
>;

fn doc_error(e: DocError) -> Reply {
    let code = match &e {
        DocError::Denied => ErrorCode::Denied,
        DocError::NotFound => ErrorCode::NotFound,
        DocError::Invalid(_) => ErrorCode::Invalid,
        DocError::NoDialogHost => ErrorCode::NoDialogHost,
        DocError::Io(_) => ErrorCode::Io,
        DocError::Unsupported(_) => ErrorCode::Unsupported,
        DocError::Again => ErrorCode::Again,
    };
    Reply::error(code, e.to_string())
}

fn choose(
    handler: Option<&ChooserHandler>,
    caller: &Caller,
    title: &str,
    key: &str,
    targets: &[ChooseTarget],
) -> Reply {
    let Some(h) = handler else {
        return Reply::error(ErrorCode::Unsupported, "no chooser");
    };
    if targets.len() > crate::chooser::MAX_TARGETS {
        return Reply::error(ErrorCode::Invalid, "too many activities");
    }
    match h(&caller.package, title, key, targets) {
        Ok(i) => Reply::Chosen(i.map(|i| i as u32)),
        // The app is gone, or the user left the question alone: closed.
        Err(RequestError::Withdrawn | RequestError::TimedOut) => Reply::Chosen(None),
        Err(RequestError::NoHost) => {
            Reply::error(ErrorCode::NoDialogHost, "no manager showed the dialog")
        }
        Err(RequestError::Stopped) => Reply::error(ErrorCode::Io, "sysd is stopping"),
    }
}

fn clip_error(e: ClipError) -> Reply {
    let code = match &e {
        ClipError::Denied => ErrorCode::Denied,
        ClipError::NotFound => ErrorCode::NotFound,
        ClipError::Io(_) => ErrorCode::Io,
    };
    Reply::error(code, e.to_string())
}

fn package_ok(c: &Caller) -> Result<(), Reply> {
    if andruna_ipc::is_valid_package_name(&c.package) {
        Ok(())
    } else {
        Err(Reply::error(
            ErrorCode::Invalid,
            format!("`{}` is not a package name", c.package),
        ))
    }
}

impl Broker {
    pub fn new(clipboard: Arc<Clipboard>, documents: Arc<Documents>) -> Self {
        crate::winrt::keep();
        Self {
            clipboard,
            documents,
            keystore: None,
            permissions: None,
            local_network: None,
            chooser: None,
            location: None,
            location_changes: None,
            bluetooth: Mutex::new(None),
            bluetooth_parts: None,
            sensors: Mutex::new(None),
            nsd: Mutex::new(None),
            nfc: Mutex::new(None),
            nfc_readers: None,
            nsd_ledger: None,
            wifi: None,
            shared_storage: None,
            uri: None,
            hello: None,
            passkeys: None,
            accounts: None,
            passwords: None,
            installs: None,
            downloads: None,
            contacts: None,
            contacts_changes: None,
            shared_media: None,
            media_changes: None,
            speech: None,
            share: None,
            print: None,
            pictures: None,
            drags: None,
            windows: None,
            current: Mutex::new(None),
        }
    }

    /// Serves contactless cards on these readers (ADR 0230).
    pub fn with_nfc_readers(mut self, r: Arc<dyn andruna_nfc::pcsc::Readers>) -> Self {
        self.nfc_readers = Some(r);
        self
    }

    /// Keeps the names the NSD service registers in `ledger`, so a later
    /// run withdraws those a crash left (ADR 0212).
    pub fn with_nsd_ledger(mut self, ledger: std::path::PathBuf) -> Self {
        self.nsd_ledger = Some(ledger);
        self
    }

    /// Serves the PC's Bluetooth (ADR 0135, ADR 0268). `binder` passes the
    /// connections that a listening socket takes to the app; without it
    /// they are refused.
    pub fn with_bluetooth(
        mut self,
        classic: Arc<dyn andruna_bluetooth::classic::Classic>,
        binder: Option<Arc<andruna_binder::host::Server>>,
    ) -> Self {
        struct Kept(Arc<andruna_binder::host::Server>, u128);
        impl Drop for Kept {
            fn drop(&mut self) {
                self.0.forget(self.1);
            }
        }
        let keep: andruna_bluetooth::sockets::Keep = Arc::new(move |handle, uid| {
            let b = binder.as_ref().ok_or(std::io::ErrorKind::Unsupported)?;
            let number = b.keep(handle, uid, andruna_binder::host::STREAM)?;
            Ok((number, Box::new(Kept(b.clone(), number))))
        });
        let failed: andruna_bluetooth::sockets::Failed = Arc::new(|f| {
            crate::warn!(
                "bluetooth_connect_failed",
                uid = f.uid,
                target = match f.target {
                    andruna_bluetooth::classic::Target::Service(u) => format!("service {u:032x}"),
                    andruna_bluetooth::classic::Target::Channel(c) => format!("channel {c}"),
                },
                secure = f.secure,
                why = format!("{:?}", f.why),
                after_ms = f.after.as_millis()
            );
        });
        self.bluetooth_parts = Some(andruna_bluetooth::service::Parts {
            classic,
            keep,
            failed,
        });
        self
    }

    /// Serves the PC's Wi-Fi (ADR 0267).
    pub fn with_wifi(mut self, w: Arc<andruna_wifi::service::Service>) -> Self {
        self.wifi = Some(w);
        self
    }

    /// Serves installs and uninstalls apps ask for too (ADR 0211).
    pub fn with_installs(mut self, i: Arc<crate::app_installs::AppInstalls>) -> Self {
        self.installs = Some(i);
        self
    }

    /// Serves the downloads of the `downloads` provider too (ADR 0220).
    pub fn with_downloads(mut self, d: Arc<crate::downloads::Downloads>) -> Self {
        self.downloads = Some(d);
        self
    }

    /// Serves text to speech too (ADR 0239).
    pub fn with_speech(mut self, s: Arc<crate::speech::SpeechService>) -> Self {
        self.speech = Some(s);
        self
    }

    /// Serves Windows' contacts too, and tells the system server when they
    /// change (ADR 0231).
    pub fn with_contacts(mut self, h: ContactsHandler, w: ContactsWatch) -> Self {
        self.contacts = Some(h);
        self.contacts_changes = Some(w);
        self
    }

    /// Serves the shared storage of all apps too, and tells the system
    /// server when it changes (ADR 0255, ADR 0256).
    pub fn with_shared_media(
        mut self,
        m: Arc<crate::shared_media::SharedMedia>,
        w: MediaWatch,
    ) -> Self {
        self.shared_media = Some(m);
        self.media_changes = Some(w);
        self
    }

    /// Serves Windows' share sheet too (ADR 0229).
    pub fn with_share(mut self, s: Arc<crate::share::Share>) -> Self {
        self.share = Some(s);
        self
    }

    /// Serves saved passwords too (ADR 0208).
    pub fn with_passwords(mut self, p: Arc<crate::passwords::PasswordService>) -> Self {
        self.passwords = Some(p);
        self
    }

    /// Serves the account manager's calls too (ADR 0181).
    pub fn with_accounts(mut self, accounts: Arc<crate::accounts::Accounts>) -> Self {
        self.accounts = Some(accounts);
        self
    }

    /// Serves Windows Hello too (ADR 0169).
    pub fn with_hello(mut self, hello: Arc<crate::hello::HelloService>) -> Self {
        self.hello = Some(hello);
        self
    }

    /// Serves passkeys too (ADR 0177).
    pub fn with_passkeys(mut self, passkeys: Arc<crate::passkey::PasskeyService>) -> Self {
        self.passkeys = Some(passkeys);
        self
    }

    /// Serves the URI handoff to Windows' handlers too (ADR 0160).
    pub fn with_uri_handoff(mut self, uri: Arc<crate::uri::UriHandoff>) -> Self {
        self.uri = Some(uri);
        self
    }

    /// Serves Windows' printers too (ADR 0242).
    pub fn with_print(mut self, p: Arc<crate::print::Print>) -> Self {
        self.print = Some(p);
        self
    }

    /// Serves the camera window too (ADR 0240).
    pub fn with_pictures(mut self, p: Arc<crate::pictures::Pictures>) -> Self {
        self.pictures = Some(p);
        self
    }

    /// Serves the media store's files too (ADR 0128).
    pub fn with_shared_storage(mut self, s: SharedStorage) -> Self {
        self.shared_storage = Some(s);
        self
    }

    /// Serves the `location` service's calls too (ADR 0136).
    pub fn with_location(mut self, h: LocationHandler) -> Self {
        self.location = Some(h);
        self
    }

    /// Tells the system server when a manual location changes (ADR 0153).
    pub fn with_location_changes(mut self, w: LocationWatch) -> Self {
        self.location_changes = Some(w);
        self
    }

    /// Passes the accessibility trees of the apps' windows between them and
    /// the system server (ADR 0269).
    pub fn with_windows(mut self, windows: Arc<crate::wm::WindowManager>) -> Self {
        self.windows = Some(windows);
        self
    }

    /// Tells the system server of drags from Windows (ADR 0241) and starts
    /// the apps' own (ADR 0274).
    pub fn with_drags(mut self, drags: Arc<crate::drag::Drags>) -> Self {
        self.drags = Some(drags);
        self
    }

    /// Serves `Choose` too (ADR 0187).
    pub fn with_chooser(mut self, h: ChooserHandler) -> Self {
        self.chooser = Some(h);
        self
    }

    /// Serves `requestPermissions` too (ADR 0134).
    pub fn with_permissions(mut self, h: PermissionHandler) -> Self {
        self.permissions = Some(h);
        self
    }

    /// Finds and announces services of the local network only for packages
    /// `h` allows. Without it, none.
    pub fn with_local_network(mut self, h: LocalNetworkCheck) -> Self {
        self.local_network = Some(h);
        self
    }

    /// Serves the keystore calls too (ADR 0091).
    pub fn with_keystore(mut self, keystore: Arc<KeystoreService>) -> Self {
        self.keystore = Some(keystore);
        self
    }

    fn caller(call: &Call) -> &Caller {
        match call {
            Call::ClipSet { caller, .. }
            | Call::ClipGet { caller }
            | Call::ClipDescription { caller }
            | Call::ClipHas { caller }
            | Call::ClipClear { caller }
            | Call::ClipWatch { caller, .. }
            | Call::ClipOpen { caller, .. }
            | Call::DocPick { caller, .. }
            | Call::DocOpen { caller, .. }
            | Call::DocQuery { caller, .. }
            | Call::DocChildren { caller, .. }
            | Call::DocCreate { caller, .. }
            | Call::DocDelete { caller, .. }
            | Call::MediaOpen { caller, .. }
            | Call::MediaDelete { caller, .. }
            | Call::StorageMkdirs { caller, .. }
            | Call::DocPersist { caller, .. }
            | Call::DocPersisted { caller }
            | Call::Keystore { caller, .. }
            | Call::PermissionRequest { caller, .. }
            | Call::Choose { caller, .. }
            | Call::Location { caller, .. }
            | Call::Bluetooth { caller, .. }
            | Call::Sensor { caller, .. }
            | Call::Nsd { caller, .. }
            | Call::Nfc { caller, .. }
            | Call::UriHandoff { caller, .. }
            | Call::HelloStatus { caller }
            | Call::HelloVerify { caller, .. }
            | Call::HelloCancel { caller, .. }
            | Call::Passkey { caller, .. }
            | Call::PasskeyCancel { caller, .. } => caller,
            Call::Account { caller, .. }
            | Call::Passwords { caller, .. }
            | Call::Wifi { caller, .. }
            | Call::Contacts { caller, .. }
            | Call::Media { caller, .. }
            | Call::AccessibilityUpdate { caller, .. }
            | Call::Speech { caller, .. } => caller,
            Call::InstallWrite { caller, .. }
            | Call::InstallCopy { caller, .. }
            | Call::InstallSync { caller, .. }
            | Call::InstallCommit { caller, .. }
            | Call::InstallAbandon { caller, .. }
            | Call::Uninstall { caller, .. }
            | Call::InstallFailed { caller, .. } => caller,
            Call::DownloadStart { caller, .. }
            | Call::DownloadCancel { caller, .. }
            | Call::DownloadOpen { caller, .. }
            | Call::DownloadDelete { caller, .. } => caller,
            Call::ShareWrite { caller, .. }
            | Call::Share { caller, .. }
            | Call::ShareAbandon { caller, .. }
            | Call::TakePicture { caller }
            | Call::DragAccept { caller, .. }
            | Call::DragStart { caller, .. }
            | Call::DragFinish { caller, .. }
            | Call::PrintOpen { caller, .. }
            | Call::PrintPage { caller, .. }
            | Call::PrintDraw { caller, .. }
            | Call::PrintEnd { caller, .. } => caller,
        }
    }

    fn printing(&self, f: impl FnOnce(&crate::print::Print) -> Reply) -> Reply {
        match &self.print {
            Some(p) => f(p),
            None => Reply::error(ErrorCode::Unsupported, "no printing in this sysd"),
        }
    }

    /// Answers one call.
    pub fn call(&self, call: Call, peer: &Peer) -> Reply {
        let c = Self::caller(&call);
        let _asking = dialogs::asking_for(&c.package, c.pid);
        // The system server asks for the radio for itself too (the
        // adapter's state, one scan for all apps): its caller is `android`.
        // So do the account manager (its own account list, ADR 0181) and
        // the NFC service (the readers, ADR 0230) and the Wi-Fi service (the
        // radio's state and scans for all apps, ADR 0267). It also holds the files
        // dropped on apps' windows, and opens them for the apps it granted
        // them to (ADR 0241). The text to speech service asks for the list
        // of voices (ADR 0239), and the package installer says which sessions
        // it kept (ADR 0211).
        let system = matches!(&call, Call::Bluetooth { caller, .. } | Call::Sensor { caller, .. }
            | Call::Nfc { caller, .. }
            | Call::Wifi { caller, .. }
            | Call::DocOpen { caller, .. } | Call::DocQuery { caller, .. }
            | Call::Speech { caller, .. }
            | Call::InstallSync { caller, .. }
            | Call::Account { caller, .. } if caller.package == "android");
        if !system && let Err(r) = package_ok(Self::caller(&call)) {
            return r;
        }
        let handle = |r: Result<(File, u64), Reply>| match r {
            Ok((f, size)) => match peer.give(&f) {
                Ok(handle) => Reply::Handle { handle, size },
                Err(e) => Reply::error(ErrorCode::Io, format!("cannot pass the file: {e}")),
            },
            Err(r) => r,
        };
        match call {
            Call::ClipSet { caller, clip } => match self.clipboard.set(&caller, clip) {
                Ok(()) => Reply::Done,
                Err(e) => clip_error(e),
            },
            Call::ClipGet { caller } => self
                .clipboard
                .get(&caller)
                .map_or_else(clip_error, Reply::Clip),
            Call::ClipDescription { caller } => self
                .clipboard
                .description(&caller)
                .map_or_else(clip_error, Reply::Clip),
            Call::ClipHas { caller } => match self.clipboard.has(&caller) {
                Ok((has_clip, has_text)) => Reply::Has { has_clip, has_text },
                Err(e) => clip_error(e),
            },
            Call::ClipClear { caller } => match self.clipboard.clear(&caller) {
                Ok(()) => Reply::Done,
                Err(e) => clip_error(e),
            },
            Call::ClipWatch { caller, on } => match self.clipboard.watch(&caller, on) {
                Ok(()) => Reply::Done,
                Err(e) => clip_error(e),
            },
            Call::ClipOpen { caller, uri } => {
                handle(self.clipboard.open_image(&caller, &uri).map_err(clip_error))
            }
            Call::DocPick {
                caller,
                action,
                mime_types,
                multiple,
                suggested_name,
                initial_uri,
            } => {
                let picker = self.documents.picker_for(
                    &caller.package,
                    action,
                    &mime_types,
                    multiple,
                    &suggested_name,
                    &initial_uri,
                );
                let write = action != PickAction::Media;
                match self.documents.pick(&caller.package, picker, write) {
                    Ok((docs, _)) => Reply::Docs(docs),
                    Err(e) => doc_error(e),
                }
            }
            Call::DocOpen { caller, uri, mode } => handle(
                self.documents
                    .open(&caller.package, &uri, &mode)
                    .map_err(doc_error),
            ),
            Call::DocQuery { caller, uri } => match self.documents.query(&caller.package, &uri) {
                Ok(d) => Reply::Docs(vec![d]),
                Err(e) => doc_error(e),
            },
            Call::DocChildren { caller, uri } => self
                .documents
                .children(&caller.package, &uri)
                .map_or_else(doc_error, Reply::Docs),
            Call::DocCreate {
                caller,
                parent_uri,
                mime_type,
                display_name,
            } => {
                match self
                    .documents
                    .create(&caller.package, &parent_uri, &mime_type, &display_name)
                {
                    Ok(d) => Reply::Docs(vec![d]),
                    Err(e) => doc_error(e),
                }
            }
            Call::DocDelete { caller, uri } => match self.documents.delete(&caller.package, &uri) {
                Ok(()) => Reply::Done,
                Err(e) => doc_error(e),
            },
            // Another app's file, which the shared storage decides about.
            Call::MediaOpen {
                caller,
                path,
                mode,
                reader,
            } if crate::shared_media::in_tree(&path) => match &self.shared_media {
                Some(m) => handle(
                    m.open_mode(&caller.package, &reader, &path, &mode)
                        .map_err(doc_error),
                ),
                None => doc_error(DocError::NotFound),
            },
            Call::MediaDelete { caller, path } if crate::shared_media::in_tree(&path) => {
                match &self.shared_media {
                    Some(m) => match m.delete(&caller.package, &path) {
                        Ok(()) => Reply::Done,
                        Err(e) => doc_error(e),
                    },
                    None => doc_error(DocError::NotFound),
                }
            }
            Call::MediaOpen {
                caller,
                path,
                mode,
                reader,
            } => match (&self.shared_storage, &self.shared_media) {
                // Its own file, for an app it granted it to.
                (Some(_), None) if reader != caller.package => {
                    Reply::error(ErrorCode::Unsupported, "no shared media")
                }
                (Some(place), media) => handle(
                    place(&caller.package, &path)
                        .and_then(|p| p.open(&mode))
                        .and_then(|f| match media {
                            Some(m) if reader != caller.package => m.for_reader(&reader, &mode, f),
                            _ => Ok(f),
                        })
                        .map_err(doc_error),
                ),
                (None, _) => Reply::error(ErrorCode::Unsupported, "no shared storage"),
            },
            Call::MediaDelete { caller, path } => match &self.shared_storage {
                Some(place) => match place(&caller.package, &path).and_then(|p| p.delete()) {
                    Ok(()) => Reply::Done,
                    Err(e) => doc_error(e),
                },
                None => Reply::error(ErrorCode::Unsupported, "no shared storage"),
            },
            Call::StorageMkdirs { caller, path } => match &self.shared_storage {
                Some(place) => {
                    match place(&caller.package, &path)
                        .and_then(|p| documents::shared::mkdirs(&p.root, &caller.package, &p.path))
                    {
                        Ok(()) => Reply::Done,
                        Err(e) => doc_error(e),
                    }
                }
                None => Reply::error(ErrorCode::Unsupported, "no shared storage"),
            },
            Call::DocPersist { caller, uri, take } => {
                match self.documents.persist(&caller.package, &uri, take) {
                    Ok(()) => Reply::Done,
                    Err(e) => doc_error(e),
                }
            }
            Call::DocPersisted { caller } => {
                Reply::Grants(self.documents.persisted(&caller.package))
            }
            // The namespace is the caller's package, which the system server
            // took from the Binder caller (its uid, which sysd assigned from
            // the process's AppContainer SID).
            Call::Choose {
                caller,
                title,
                key,
                targets,
            } => choose(self.chooser.as_ref(), &caller, &title, &key, &targets),
            Call::PermissionRequest {
                caller,
                permissions,
            } => match &self.permissions {
                Some(h) => Reply::PermissionResults(h(&caller.package, &permissions)),
                None => Reply::error(ErrorCode::Unsupported, "no permission service"),
            },
            Call::Location {
                caller,
                mode,
                satellite,
                max_age_ms,
                timeout_ms,
            } => match &self.location {
                Some(h) => h(&caller, mode, satellite, max_age_ms, timeout_ms),
                None => Reply::error(ErrorCode::Unsupported, "no location service"),
            },
            Call::Bluetooth { caller, request } => {
                let bt = self
                    .bluetooth
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                match bt {
                    Some(bt) => Reply::Bluetooth(bt.handle(caller.uid, &request, &|p| {
                        // The app's end of a socket goes to the system
                        // server, which hands it to the app.
                        p.duplicate_into(peer.raw(), false).map(|h| h as u64)
                    })),
                    None => Reply::error(ErrorCode::Unsupported, "no Bluetooth service"),
                }
            }
            Call::Sensor { caller: _, request } => {
                let s = self
                    .sensors
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                match s {
                    // An event channel's app end goes to the system server,
                    // which hands it to the app (as Android's BitTube).
                    Some(s) => Reply::Sensor(s.handle(&request, &|p| {
                        p.duplicate_into(peer.raw(), false).map(|h| h as u64)
                    })),
                    None => Reply::error(ErrorCode::Unsupported, "no sensor service"),
                }
            }
            Call::Nsd { caller, request }
                if andruna_nsd::service::uses_network(&request)
                    && !self
                        .local_network
                        .as_ref()
                        .is_some_and(|f| f(&caller.package)) =>
            {
                info!("nsd_refused", package = caller.package);
                Reply::Nsd(andruna_nsd::service::refused())
            }
            Call::Nsd { caller: _, request } => {
                let s = self.nsd.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match s {
                    Some(s) => Reply::Nsd(s.handle(&request)),
                    None => Reply::error(ErrorCode::Unsupported, "no NSD service"),
                }
            }
            Call::Wifi { caller, request } => match &self.wifi {
                Some(w) => Reply::Wifi(andruna_ipc::broker::Secret::new(
                    w.handle(&caller.package, request.expose()),
                )),
                None => Reply::error(ErrorCode::Unsupported, "no Wi-Fi service"),
            },
            Call::Nfc { caller: _, request } => {
                let s = self.nfc.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match s {
                    Some(s) => Reply::Nfc(s.handle(&request)),
                    None => Reply::error(ErrorCode::Unsupported, "no NFC service"),
                }
            }
            Call::UriHandoff { caller, uri, open } => match &self.uri {
                Some(u) => u.call(&caller, &uri, open),
                None => Reply::error(ErrorCode::Unsupported, "no URI handoff in this sysd"),
            },
            Call::HelloStatus { .. } | Call::HelloVerify { .. } | Call::HelloCancel { .. } => {
                let Some(h) = &self.hello else {
                    return Reply::error(ErrorCode::Unsupported, "no Windows Hello in this sysd");
                };
                use crate::hello::HelloCall;
                match &call {
                    Call::HelloVerify {
                        caller,
                        request,
                        message,
                        challenge,
                    } => h.call(HelloCall::Verify {
                        caller,
                        request: *request,
                        message,
                        challenge: *challenge,
                    }),
                    Call::HelloCancel { caller, request } => h.call(HelloCall::Cancel {
                        caller,
                        request: *request,
                    }),
                    _ => h.call(HelloCall::Status),
                }
            }
            Call::Passkey {
                caller,
                request,
                create,
                json,
            } => match &self.passkeys {
                Some(p) => p.call(&caller, request, create, &json),
                None => Reply::error(ErrorCode::Unsupported, "no passkeys in this sysd"),
            },
            Call::PasskeyCancel { caller, request } => match &self.passkeys {
                Some(p) => {
                    p.cancel(&caller, request);
                    Reply::Done
                }
                None => Reply::error(ErrorCode::Unsupported, "no passkeys in this sysd"),
            },
            // The caller is identified again there: its uid must be the
            // package's, and only microG signed by its own key is the Google
            // account's authenticator.
            Call::Account { caller, request } => match &self.accounts {
                Some(a) => a.call(&caller, &request),
                None => Reply::error(ErrorCode::Unsupported, "no accounts in this sysd"),
            },
            // The caller is identified again there, by sysd's record.
            Call::Passwords { caller, request } => match &self.passwords {
                Some(p) => p.call(&caller, &request),
                None => Reply::error(ErrorCode::Unsupported, "no saved passwords in this sysd"),
            },
            // The caller is the app whose Binder call it is (the uid sysd
            // assigned); its staging directory is its own.
            Call::InstallWrite {
                caller,
                session,
                name,
                offset,
                length,
            } => match &self.installs {
                Some(i) => handle(i.write(&caller, session, &name, offset, length)),
                None => Reply::error(ErrorCode::Unsupported, "no installs in this sysd"),
            },
            Call::InstallCopy {
                caller,
                session,
                path,
            } => match &self.installs {
                Some(i) => i.copy(&caller, session, &path),
                None => Reply::error(ErrorCode::Unsupported, "no installs in this sysd"),
            },
            Call::InstallSync { caller, kept } => match &self.installs {
                Some(i) if caller.package == "android" => i.sync(&kept),
                Some(_) => Reply::error(ErrorCode::Denied, "only the system server keeps sessions"),
                None => Reply::error(ErrorCode::Unsupported, "no installs in this sysd"),
            },
            Call::InstallCommit {
                caller,
                session,
                intent,
                parts,
            } => match &self.installs {
                Some(i) => i.commit(&caller, session, intent, &parts),
                None => Reply::error(ErrorCode::Unsupported, "no installs in this sysd"),
            },
            Call::InstallAbandon { caller, session } => match &self.installs {
                Some(i) => i.abandon(&caller, session),
                None => Reply::error(ErrorCode::Unsupported, "no installs in this sysd"),
            },
            Call::Uninstall { caller, package } => match &self.installs {
                Some(i) => i.uninstall(&caller, &package),
                None => Reply::error(ErrorCode::Unsupported, "no installs in this sysd"),
            },
            Call::InstallFailed {
                caller,
                status,
                package,
            } => match &self.installs {
                Some(i) => i.failed(&caller, status, &package),
                None => Reply::error(ErrorCode::Unsupported, "no installs in this sysd"),
            },
            // The caller is the app whose download it is, checked by the
            // system server (its own rows); the files are in that app's
            // places only.
            Call::DownloadStart { caller, request } => match &self.downloads {
                Some(d) => d.start(&caller, request),
                None => Reply::error(ErrorCode::Unsupported, "no downloads in this sysd"),
            },
            Call::DownloadCancel { caller, id, pause } => match &self.downloads {
                Some(d) => d.cancel(&caller, id, pause),
                None => Reply::error(ErrorCode::Unsupported, "no downloads in this sysd"),
            },
            Call::DownloadOpen {
                caller,
                area,
                path,
                mode,
            } => match &self.downloads {
                Some(d) => handle(d.open(&caller, area, &path, &mode)),
                None => Reply::error(ErrorCode::Unsupported, "no downloads in this sysd"),
            },
            Call::DownloadDelete { caller, area, path } => match &self.downloads {
                Some(d) => d.delete(&caller, area, &path),
                None => Reply::error(ErrorCode::Unsupported, "no downloads in this sysd"),
            },
            Call::Media { caller, request } => match &self.shared_media {
                Some(m) => match andruna_ipc::media::Request::decode(&request) {
                    Ok(r) => match m.answer(&caller.package, r) {
                        Ok(r) => Reply::Media(r.encode()),
                        Err(e) => doc_error(e),
                    },
                    Err(e) => Reply::error(ErrorCode::Invalid, e.to_string()),
                },
                None => Reply::error(ErrorCode::Unsupported, "no shared storage in this sysd"),
            },
            Call::Contacts { caller, request } => match &self.contacts {
                Some(h) => match andruna_ipc::contacts::Request::decode(request.expose()) {
                    Ok(r) => h(&caller, &r),
                    Err(e) => Reply::error(ErrorCode::Invalid, e.to_string()),
                },
                None => Reply::error(ErrorCode::Unsupported, "no contacts in this sysd"),
            },
            Call::Speech { caller, request } => match &self.speech {
                Some(s) => match andruna_ipc::speech::Request::decode(request.expose()) {
                    Ok(r) => s.answer(&caller, r, peer.raw()),
                    Err(e) => Reply::error(ErrorCode::Invalid, e.to_string()),
                },
                None => Reply::error(ErrorCode::Unsupported, "no speech in this sysd"),
            },
            // The system server checked that the caller may read and pass on
            // what it writes here; the window is the caller's own.
            Call::ShareWrite {
                caller,
                share,
                name,
                mime_type,
            } => match &self.share {
                Some(s) => handle(s.write(&caller, share, &name, &mime_type)),
                None => Reply::error(ErrorCode::Unsupported, "no share in this sysd"),
            },
            Call::Share {
                caller,
                share,
                title,
                text,
            } => match &self.share {
                Some(s) => s.show(&caller, share, &title, &text),
                None => Reply::error(ErrorCode::Unsupported, "no share in this sysd"),
            },
            Call::ShareAbandon { caller, share } => match &self.share {
                Some(s) => s.abandon(&caller, share),
                None => Reply::error(ErrorCode::Unsupported, "no share in this sysd"),
            },
            Call::PrintOpen {
                caller,
                job,
                title,
                width,
                height,
                mono,
            } => self.printing(|p| {
                let request = crate::print::Request {
                    title,
                    width,
                    height,
                    mono,
                };
                p.open(&caller, job, request)
            }),
            Call::PrintPage { caller, job } => self.printing(|p| handle(p.page(&caller, job))),
            Call::PrintDraw { caller, job } => self.printing(|p| p.draw(&caller, job)),
            Call::PrintEnd {
                caller,
                job,
                outcome,
            } => self.printing(|p| p.end(&caller, job, outcome)),
            Call::TakePicture { caller } => match &self.pictures {
                Some(p) => match p.take(&caller.package) {
                    Ok(Some(picture)) => handle(Ok(picture)),
                    Ok(None) => Reply::Done,
                    Err(e) => Reply::error(e.code(), e.to_string()),
                },
                None => Reply::error(ErrorCode::Unsupported, "no camera window in this sysd"),
            },
            // Served by the channel's reader ([`Broker::serve`]).
            Call::AccessibilityUpdate { .. } => {
                Reply::error(ErrorCode::Unsupported, "an update is not a call")
            }
            Call::DragAccept { caller, drag, on } => match &self.drags {
                Some(d) => {
                    d.accept(&caller.package, drag, on);
                    Reply::Done
                }
                None => Reply::error(ErrorCode::Unsupported, "no drags in this sysd"),
            },
            Call::DragStart {
                caller,
                process,
                window,
                drag,
                device,
                pointer,
                shadow,
                hot,
                per_mille,
            } => match &self.drags {
                Some(d) => Reply::DragStarted(d.start(
                    &WindowKey {
                        key: ProcessKey::new(&caller.package, &process),
                        number: window,
                    },
                    drag,
                    &crate::drag::OwnDrag {
                        device,
                        pointer,
                        shadow,
                        hot,
                        per_mille: per_mille.min(1000) as u16,
                    },
                )),
                None => Reply::error(ErrorCode::Unsupported, "no drags in this sysd"),
            },
            Call::DragFinish { drag, .. } => match &self.drags {
                Some(d) => {
                    d.finish(drag);
                    Reply::Done
                }
                None => Reply::error(ErrorCode::Unsupported, "no drags in this sysd"),
            },
            Call::Keystore { caller, request } => match &self.keystore {
                Some(k) => Reply::Keystore(k.handle(&caller.package, &request)),
                None => Reply::error(ErrorCode::Unsupported, "no keystore in this sysd"),
            },
        }
    }

    /// Ends what the system server behind the last channel left open.
    fn end_channel(&self) {
        fn take<T>(m: &Mutex<Option<T>>) -> Option<T> {
            m.lock().unwrap_or_else(|e| e.into_inner()).take()
        }
        if let Some(s) = take(&self.bluetooth) {
            s.reset();
        }
        if let Some(s) = take(&self.sensors) {
            s.reset();
        }
        if let Some(s) = take(&self.nsd) {
            s.reset();
        }
        if let Some(s) = take(&self.nfc) {
            s.reset();
        }
        if let Some(w) = &self.wifi {
            w.set_sink(None);
            w.reset();
        }
        if let Some(d) = &self.drags {
            d.set_sink(None);
        }
        if let Some(w) = &self.windows {
            w.accessibility().set_sink(None);
        }
        if let Some(p) = &self.print {
            p.reset();
        }
        // The next system server starts again what did not end.
        if let Some(d) = &self.downloads {
            d.set_sink(None);
            d.reset();
        }
    }

    /// Serves `channel` until the peer closes it. Returns the thread. What
    /// an earlier channel left open ends first: its thread may see only
    /// later that its system server is gone.
    pub fn serve(
        self: &Arc<Self>,
        channel: SeqPacket,
        peer: Peer,
    ) -> io::Result<thread::JoinHandle<()>> {
        let channel = Arc::new(channel);
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if current.replace(channel.clone()).is_some() {
            self.end_channel();
        }
        let sender = Arc::new(Sender {
            channel: channel.clone(),
            lock: Mutex::new(()),
        });
        let s2 = sender.clone();
        self.clipboard.set_notice_sink(Box::new(move |callers| {
            s2.send(0, &Message::Notice(Notice::ClipChanged { callers }));
        }));
        // The radio for this system server; its scans and connections end
        // with the channel.
        let s3 = sender.clone();
        *self.bluetooth.lock().unwrap_or_else(|e| e.into_inner()) =
            self.bluetooth_parts.clone().map(|parts| {
                andruna_bluetooth::service::Service::new(parts, move |event| {
                    s3.send(0, &Message::Notice(Notice::Bluetooth(event)));
                })
            });
        // The PC's sensors for this system server; its connections end
        // with the channel.
        *self.sensors.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(andruna_sensors::service::Service::new());
        // Network service discovery for this system server; its browses
        // end and its registrations are withdrawn with the channel.
        let s7 = sender.clone();
        let nsd = andruna_nsd::service::Service::new(
            move |event| s7.send(0, &Message::Notice(Notice::Nsd(event))),
            self.nsd_ledger.clone(),
        );
        *self.nsd.lock().unwrap_or_else(|e| e.into_inner()) = Some(nsd);
        // The contactless readers for this system server; its cards are
        // let go with the channel.
        if let Some(readers) = &self.nfc_readers {
            let s9 = sender.clone();
            let nfc = andruna_nfc::service::Service::new(readers.clone(), move |event| {
                s9.send(0, &Message::Notice(Notice::Nfc(event)));
            });
            *self.nfc.lock().unwrap_or_else(|e| e.into_inner()) = Some(nfc);
        }
        if let Some(w) = &self.wifi {
            let s12 = sender.clone();
            w.set_sink(Some(Arc::new(move |event| {
                s12.send(0, &Message::Notice(Notice::Wifi(event)));
            })));
        }
        if let Some(accounts) = &self.accounts {
            let s5 = sender.clone();
            accounts.set_accounts_changed_sink(Box::new(move || {
                s5.send(0, &Message::Notice(Notice::AccountsChanged));
            }));
        }
        if let Some(passwords) = &self.passwords {
            let s6 = sender.clone();
            passwords.set_changed_sink(Box::new(move || {
                s6.send(0, &Message::Notice(Notice::PasswordsChanged));
            }));
        }
        if let Some(downloads) = &self.downloads {
            let s8 = sender.clone();
            downloads.set_sink(Some(Arc::new(move |event| {
                s8.send(0, &Message::Notice(Notice::Download(event)));
            })));
        }
        if let Some(drags) = &self.drags {
            let s10 = sender.clone();
            drags.set_sink(Some(Arc::new(move |notice| {
                s10.send(0, &Message::Notice(notice));
            })));
        }
        if let Some(windows) = &self.windows {
            let s12 = sender.clone();
            windows
                .accessibility()
                .set_sink(Some(Arc::new(move |notice| {
                    s12.send(0, &Message::Notice(notice));
                })));
        }
        if let Some(watch) = &self.contacts_changes {
            let s9 = sender.clone();
            watch(Arc::new(move || {
                s9.send(0, &Message::Notice(Notice::ContactsChanged));
            }));
        }
        if let Some(watch) = &self.media_changes {
            let s11 = sender.clone();
            watch(Arc::new(move || {
                s11.send(0, &Message::Notice(Notice::MediaChanged));
            }));
        }
        if let Some(watch) = &self.location_changes {
            let s4 = sender.clone();
            watch(Box::new(move |package: &str| {
                s4.send(
                    0,
                    &Message::Notice(Notice::LocationChanged {
                        package: package.to_string(),
                    }),
                );
            }));
        }
        let me = self.clone();
        let peer = Arc::new(peer);
        thread::Builder::new().name("broker".into()).spawn(move || {
            let mut asm = Assembler::default();
            loop {
                let part = match channel.recv(None) {
                    Ok(p) => p,
                    Err(PacketError::Closed) => break,
                    Err(e) => {
                        warn!("broker_read_failed", error = e);
                        break;
                    }
                };
                match asm.push(&part) {
                    Ok(None) => {}
                    // Here and not on a thread of its own: updates keep
                    // their order, and nothing in it waits.
                    Ok(Some((
                        _,
                        Message::Call(Call::AccessibilityUpdate {
                            caller,
                            window,
                            update,
                        }),
                    ))) => {
                        if let Some(w) = &me.windows {
                            w.accessibility_update(&caller.package, caller.pid, window, &update);
                        }
                    }
                    Ok(Some((seq, Message::Call(call)))) => {
                        let me = me.clone();
                        let peer = peer.clone();
                        let sender = sender.clone();
                        let spawned =
                            thread::Builder::new()
                                .name("broker-call".into())
                                .spawn(move || {
                                    let reply = me.call(call, &peer);
                                    sender.send(seq, &Message::Reply(reply));
                                });
                        if let Err(e) = spawned {
                            warn!("broker_call_failed", error = e);
                        }
                    }
                    Ok(Some((seq, m))) => {
                        warn!(
                            "broker_unexpected",
                            seq = seq,
                            message = andruna_ipc::variant(&m)
                        );
                    }
                    Err(e) => {
                        warn!("broker_bad_message", error = e);
                        if matches!(e, DecodeError::UnsupportedVersion(_)) {
                            break;
                        }
                    }
                }
            }
            let mut current = me.current.lock().unwrap_or_else(|e| e.into_inner());
            // A later channel that is open already ended this one.
            if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &channel)) {
                *current = None;
                me.end_channel();
            }
            drop(current);
            info!("broker_closed");
        })
    }
}

struct Sender {
    channel: Arc<SeqPacket>,
    lock: Mutex<()>,
}

impl Sender {
    fn send(&self, seq: u32, m: &Message) {
        let parts = m.encode(seq);
        if parts.iter().map(Vec::len).sum::<usize>() > andruna_ipc::broker::MAX_MESSAGE {
            let r = Message::Reply(Reply::error(ErrorCode::Io, "the reply is too large"));
            return self.send(seq, &r);
        }
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        for p in parts {
            if let Err(e) = self.channel.send(&p, How::Block) {
                warn!("broker_send_failed", error = e);
                return;
            }
        }
    }
}

/// Takes ownership of a handle value duplicated into this process (the
/// test client's side of [`Reply::Handle`]).
///
/// # Safety
/// `h` must be an open handle owned by nothing else in this process.
pub unsafe fn adopt(h: u64) -> File {
    // SAFETY: the caller guarantees ownership.
    unsafe { File::from_raw_handle(h as RawHandle) }
}
