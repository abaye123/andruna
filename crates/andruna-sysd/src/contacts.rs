//! Windows' contacts for the system server's contacts provider (ADR 0231).
//!
//! The address book is the one Windows keeps for the user
//! (`Windows.ApplicationModel.Contacts`, every contact list that lets
//! other apps read it). App processes and the system server run in
//! AppContainers and never read it themselves: the provider forwards each
//! query with the calling app (`Call::Contacts`), the supervisor checks the
//! app's permission, and [`ContactsService::answer`] reads Windows' store.
//!
//! sysd keeps no contact: between queries it holds only the version of
//! what it last gave (a keyed hash), so a provider that still has that
//! version is told so and nothing is sent. Windows is read again when it
//! reports a change, and after [`FRESH`] in any case, since not every
//! change is reported. Nothing is written to disk, and the log gets counts
//! and error codes only.
//!
//! Windows' own privacy settings ("Contacts access", and the policy for
//! it) are honored: turned off there, the answer is `Off`, whatever the
//! app's permission.
//!
//! Reading only: nothing here writes to Windows' contacts.

use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use andruna_ipc::contacts::{Contact, Request, Response};

use crate::{info, warn};

/// How long what was read is taken to be current without asking Windows.
const FRESH: Duration = Duration::from_secs(30);

/// Why there are no contacts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoContacts {
    /// Windows refuses them to sysd.
    Off,
    /// Windows failed, with this error code.
    Failed(i32),
}

/// Told that the contacts changed.
pub type Changed = Arc<dyn Fn() + Send + Sync>;

/// Where contacts come from: Windows in the product, made-up ones in
/// tests.
pub trait Source: Send + Sync {
    /// Whether Windows' privacy settings let sysd read contacts.
    fn enabled(&self) -> bool;
    /// Every contact. `changed` is called from now on when they change,
    /// as far as the source can tell.
    fn read(&self, changed: &Changed) -> Result<Vec<Contact>, NoContacts>;
    /// The picture of a contact (an image file's bytes), small or full.
    fn photo(&self, id: &str, full: bool) -> Option<Vec<u8>>;
}

#[derive(Default)]
struct State {
    /// The version last read; 0 when there is none.
    version: u64,
    read_at: Option<Instant>,
    /// Windows was off at the last query.
    off: bool,
}

struct Shared {
    /// Set by the source's change callback.
    stale: AtomicBool,
    sink: Mutex<Option<Changed>>,
}

impl Shared {
    fn tell(&self) {
        let sink = self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(f) = sink {
            f();
        }
    }
}

/// The contacts service's state in sysd.
pub struct ContactsService {
    source: Mutex<Arc<dyn Source>>,
    state: Mutex<State>,
    shared: Arc<Shared>,
    hasher: RandomState,
}

impl ContactsService {
    /// Windows' contacts.
    pub fn windows() -> Self {
        Self::with_source(Arc::new(win::WindowsSource::default()))
    }

    pub fn with_source(source: Arc<dyn Source>) -> Self {
        Self {
            source: Mutex::new(source),
            state: Mutex::default(),
            shared: Arc::new(Shared {
                stale: AtomicBool::new(false),
                sink: Mutex::new(None),
            }),
            hasher: RandomState::new(),
        }
    }

    /// Where the contacts come from from now on, in place of Windows
    /// (tests give made-up contacts, so they never read the user's).
    pub fn set_source(&self, source: Arc<dyn Source>) {
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = source;
        self.shared.stale.store(true, Ordering::Release);
    }

    /// Sets where changes are told (the system server's broker channel; a
    /// new channel replaces the old one).
    pub fn set_change_sink(&self, f: Changed) {
        *self.shared.sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    fn source(&self) -> Arc<dyn Source> {
        self.source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether Windows' privacy settings let apps have the contacts.
    pub fn enabled(&self) -> bool {
        self.source().enabled()
    }

    /// Answers a request of an app that may read the contacts (the caller
    /// checked its permission).
    pub fn answer(&self, request: &Request) -> Response {
        match request {
            Request::List { known } => self.list(*known),
            Request::Photo { id, full } => {
                let source = self.source();
                if !source.enabled() {
                    return Response::NoPhoto;
                }
                source
                    .photo(id, *full)
                    .filter(|b| !b.is_empty())
                    .map_or(Response::NoPhoto, Response::Photo)
            }
        }
    }

    /// Nothing is had from Windows now; what there was before.
    fn lose(state: &mut State, off: bool) -> State {
        let none = State {
            off,
            ..State::default()
        };
        std::mem::replace(state, none)
    }

    fn list(&self, known: u64) -> Response {
        let source = self.source();
        // One read at a time: a second query gets what the first read.
        let mut state = self.state();
        if !source.enabled() {
            let was = Self::lose(&mut state, true);
            drop(state);
            if !was.off {
                info!("contacts_off_in_windows");
            }
            if was.version != 0 {
                self.shared.tell();
            }
            return Response::Off;
        }
        let fresh = state.read_at.is_some_and(|t| t.elapsed() < FRESH)
            && !self.shared.stale.load(Ordering::Acquire);
        if fresh && known != 0 && known == state.version {
            return Response::Unchanged;
        }
        // Cleared before the read: a change during it is read next time.
        self.shared.stale.store(false, Ordering::Release);
        let shared = Arc::downgrade(&self.shared);
        let changed: Changed = Arc::new(move || {
            if let Some(shared) = shared.upgrade() {
                shared.stale.store(true, Ordering::Release);
                shared.tell();
            }
        });
        let mut contacts = match source.read(&changed) {
            Ok(c) => c,
            Err(NoContacts::Off) => {
                Self::lose(&mut state, true);
                info!("contacts_refused_by_windows");
                return Response::Off;
            }
            Err(NoContacts::Failed(code)) => {
                Self::lose(&mut state, false);
                warn!("contacts_not_read", error = format!("{code:#010x}"));
                return Response::Unavailable;
            }
        };
        contacts.sort_by(|a, b| a.id.cmp(&b.id));
        contacts.dedup_by(|a, b| a.id == b.id);
        let count = contacts.len();
        let whole = Response::Contacts {
            version: 0,
            contacts,
        };
        let version = self.hasher.hash_one(whole.encode().expose()).max(1);
        let now = State {
            version,
            read_at: Some(Instant::now()),
            off: false,
        };
        let before = std::mem::replace(&mut *state, now);
        drop(state);
        if before.version != version {
            info!("contacts_read", count = count);
            // A change nobody reported, seen by this read.
            if before.version != 0 || before.off {
                self.shared.tell();
            }
        }
        match whole {
            Response::Contacts { contacts, .. } if known != version => {
                Response::Contacts { version, contacts }
            }
            _ => Response::Unchanged,
        }
    }
}

/// Windows' contact store (the only Windows calls of this module).
mod win {
    use std::sync::Mutex;
    use std::time::Duration;

    use andruna_ipc::contacts::{Address, Contact, Entry, Name, Organization};
    use windows::ApplicationModel::Contacts::{
        self as wc, ContactAddressKind, ContactEmailKind, ContactManager, ContactPhoneKind,
        ContactStore, ContactStoreAccessType,
    };
    use windows::Foundation::TypedEventHandler;
    use windows::Security::Authorization::AppCapabilityAccess::{
        AppCapability, AppCapabilityAccessStatus,
    };
    use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
    use windows::core::{HSTRING, Result, h};

    use super::{Changed, NoContacts, Source};
    use crate::winrt::{apartment, join_within};

    /// How long one call of the store may take.
    const CALL_LIMIT: Duration = Duration::from_secs(10);

    /// The most contacts given to apps.
    const MAX_CONTACTS: usize = 20_000;
    /// The longest text of a field, in characters.
    const MAX_TEXT: usize = 4_000;
    /// The largest picture, bytes.
    const MAX_PHOTO: u64 = 8 * 1024 * 1024;

    const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;

    #[derive(Default)]
    pub struct WindowsSource {
        /// The store, kept open for its change event.
        store: Mutex<Option<ContactStore>>,
    }

    fn text(s: Result<HSTRING>) -> String {
        let s = s.map(|s| s.to_string_lossy()).unwrap_or_default();
        let s: String = s.chars().filter(|c| *c != '\0').take(MAX_TEXT).collect();
        s.trim().to_string()
    }

    /// `ContactsContract.CommonDataKinds.Phone.TYPE_*`; 0 is a type with
    /// its own label.
    pub(super) fn phone_type(kind: ContactPhoneKind, label: &str) -> u8 {
        match kind {
            ContactPhoneKind::Home => 1,
            ContactPhoneKind::Mobile => 2,
            ContactPhoneKind::Work => 3,
            ContactPhoneKind::BusinessFax => 4,
            ContactPhoneKind::HomeFax => 5,
            ContactPhoneKind::Pager => 6,
            ContactPhoneKind::Company => 10,
            ContactPhoneKind::Radio => 14,
            ContactPhoneKind::Assistant => 19,
            _ if !label.is_empty() => 0,
            _ => 7,
        }
    }

    fn phones(c: &wc::Contact) -> Result<Vec<Entry>> {
        Ok(c.Phones()?
            .into_iter()
            .map(|p| {
                let label = text(p.Description());
                Entry {
                    kind: p.Kind().map_or(7, |k| phone_type(k, &label)),
                    label,
                    value: text(p.Number()),
                }
            })
            .filter(|e| !e.value.is_empty())
            .collect())
    }

    fn emails(c: &wc::Contact) -> Result<Vec<Entry>> {
        Ok(c.Emails()?
            .into_iter()
            .map(|e| {
                let label = text(e.Description());
                Entry {
                    // Email.TYPE_*.
                    kind: match e.Kind() {
                        Ok(ContactEmailKind::Personal) => 1,
                        Ok(ContactEmailKind::Work) => 2,
                        _ if !label.is_empty() => 0,
                        _ => 3,
                    },
                    label,
                    value: text(e.Address()),
                }
            })
            .filter(|e| !e.value.is_empty())
            .collect())
    }

    fn addresses(c: &wc::Contact) -> Result<Vec<Address>> {
        Ok(c.Addresses()?
            .into_iter()
            .map(|a| {
                let label = text(a.Description());
                Address {
                    // StructuredPostal.TYPE_*.
                    kind: match a.Kind() {
                        Ok(ContactAddressKind::Home) => 1,
                        Ok(ContactAddressKind::Work) => 2,
                        _ if !label.is_empty() => 0,
                        _ => 3,
                    },
                    label,
                    street: text(a.StreetAddress()),
                    city: text(a.Locality()),
                    region: text(a.Region()),
                    postcode: text(a.PostalCode()),
                    country: text(a.Country()),
                }
            })
            .filter(|a| {
                [&a.street, &a.city, &a.region, &a.postcode, &a.country]
                    .iter()
                    .any(|s| !s.is_empty())
            })
            .collect())
    }

    fn organizations(c: &wc::Contact) -> Result<Vec<Organization>> {
        Ok(c.JobInfo()?
            .into_iter()
            .map(|j| Organization {
                company: text(j.CompanyName()),
                title: text(j.Title()),
                department: text(j.Department()),
                office: text(j.Office()),
            })
            .filter(|o| *o != Organization::default())
            .collect())
    }

    fn contact(c: &wc::Contact) -> Result<Contact> {
        let mut display = text(c.DisplayName());
        if display.is_empty() {
            display = text(c.FullName());
        }
        Ok(Contact {
            id: text(c.Id()),
            photo: c.Thumbnail().is_ok() || c.SourceDisplayPicture().is_ok(),
            name: Name {
                display,
                given: text(c.FirstName()),
                middle: text(c.MiddleName()),
                family: text(c.LastName()),
                prefix: text(c.HonorificNamePrefix()),
                suffix: text(c.HonorificNameSuffix()),
                phonetic_given: text(c.YomiGivenName()),
                phonetic_family: text(c.YomiFamilyName()),
            },
            phones: phones(c)?,
            emails: emails(c)?,
            organizations: organizations(c)?,
            addresses: addresses(c)?,
        })
    }

    fn bytes(r: &IRandomAccessStreamReference) -> Result<Vec<u8>> {
        let stream = join_within(r.OpenReadAsync()?, CALL_LIMIT)?;
        let size = stream.Size()?;
        if size == 0 || size > MAX_PHOTO {
            return Ok(Vec::new());
        }
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
        let n = reader.LoadAsync(size as u32)?.join()?;
        let mut out = vec![0; n as usize];
        reader.ReadBytes(&mut out)?;
        Ok(out)
    }

    impl WindowsSource {
        /// The store of every contact list other apps may read. Kept open
        /// once `changed` is told its changes.
        fn open(&self, changed: Option<&Changed>) -> Result<ContactStore> {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = &*store {
                return Ok(s.clone());
            }
            let s = join_within(
                ContactManager::RequestStoreAsyncWithAccessType(
                    ContactStoreAccessType::AllContactsReadOnly,
                )?,
                CALL_LIMIT,
            )?;
            if let Some(changed) = changed {
                let changed = changed.clone();
                s.ContactChanged(&TypedEventHandler::new(move |_, _| {
                    changed();
                    Ok(())
                }))?;
                *store = Some(s.clone());
            }
            Ok(s)
        }

        fn forget(&self) {
            *self.store.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }

    impl Source for WindowsSource {
        fn enabled(&self) -> bool {
            if !andruna_media::privacy::contacts().allowed() {
                return false;
            }
            apartment();
            // Windows' own answer, for what its settings page does not
            // show (a policy). One that does not answer is asked by
            // reading.
            let access = AppCapability::Create(h!("contacts")).and_then(|c| c.CheckAccess());
            !matches!(
                access,
                Ok(AppCapabilityAccessStatus::DeniedByUser
                    | AppCapabilityAccessStatus::DeniedBySystem)
            )
        }

        fn read(&self, changed: &Changed) -> std::result::Result<Vec<Contact>, NoContacts> {
            apartment();
            let read = || -> Result<Vec<Contact>> {
                let all = join_within(self.open(Some(changed))?.FindContactsAsync()?, CALL_LIMIT)?;
                all.into_iter()
                    // The user's own card is Android's profile, not a contact.
                    .filter(|c| !c.IsMe().unwrap_or(false))
                    .take(MAX_CONTACTS)
                    .map(|c| contact(&c))
                    .collect()
            };
            read().map_err(|e| {
                self.forget();
                // No store object (an empty error) is Windows' refusal too.
                if e.code().0 == E_ACCESSDENIED || e.code().is_ok() {
                    NoContacts::Off
                } else {
                    NoContacts::Failed(e.code().0)
                }
            })
        }

        fn photo(&self, id: &str, full: bool) -> Option<Vec<u8>> {
            apartment();
            let read = || -> Result<Vec<u8>> {
                let c = join_within(
                    self.open(None)?.GetContactAsync(&HSTRING::from(id))?,
                    CALL_LIMIT,
                )?;
                let picture = if full {
                    c.SourceDisplayPicture().or_else(|_| c.Thumbnail())
                } else {
                    c.Thumbnail().or_else(|_| c.SourceDisplayPicture())
                };
                bytes(&picture?)
            };
            read().ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[derive(Default)]
    struct Fake {
        off: AtomicBool,
        fails: AtomicBool,
        reads: AtomicUsize,
        contacts: Mutex<Vec<Contact>>,
        changed: Mutex<Option<Changed>>,
    }

    impl Fake {
        fn report_a_change(&self) {
            let f = self.changed.lock().unwrap().clone().unwrap();
            f();
        }
    }

    impl Source for Fake {
        fn enabled(&self) -> bool {
            !self.off.load(Ordering::SeqCst)
        }
        fn read(&self, changed: &Changed) -> Result<Vec<Contact>, NoContacts> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            *self.changed.lock().unwrap() = Some(changed.clone());
            if self.fails.load(Ordering::SeqCst) {
                return Err(NoContacts::Failed(-1));
            }
            Ok(self.contacts.lock().unwrap().clone())
        }
        fn photo(&self, id: &str, full: bool) -> Option<Vec<u8>> {
            (id == "a").then(|| vec![1, u8::from(full)])
        }
    }

    fn service(fake: &Arc<Fake>, ids: &[&str]) -> (ContactsService, Arc<AtomicUsize>) {
        set(fake, ids);
        let s = ContactsService::with_source(fake.clone());
        let told = Arc::new(AtomicUsize::new(0));
        let t = told.clone();
        s.set_change_sink(Arc::new(move || {
            t.fetch_add(1, Ordering::SeqCst);
        }));
        (s, told)
    }

    fn set(fake: &Fake, ids: &[&str]) {
        *fake.contacts.lock().unwrap() = ids
            .iter()
            .map(|id| Contact {
                id: id.to_string(),
                ..Contact::default()
            })
            .collect();
    }

    fn version(r: &Response) -> u64 {
        let Response::Contacts { version, .. } = r else {
            panic!("{r:?}");
        };
        *version
    }

    #[test]
    fn contacts_are_sent_once_and_read_again_after_a_change() {
        let fake = Arc::new(Fake::default());
        let (s, told) = service(&fake, &["b", "a", "a"]);
        let first = s.answer(&Request::List { known: 0 });
        let v = version(&first);
        let Response::Contacts { contacts, .. } = first else {
            unreachable!()
        };
        // In the order of their ids, each once.
        let ids: Vec<_> = contacts.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(s.answer(&Request::List { known: v }), Response::Unchanged);
        assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
        assert_eq!(told.load(Ordering::SeqCst), 0);
        // A provider that has none gets them although nothing changed.
        assert_eq!(version(&s.answer(&Request::List { known: 0 })), v);

        // Windows reports a change that left the contacts as they were.
        fake.report_a_change();
        assert_eq!(told.load(Ordering::SeqCst), 1);
        assert_eq!(s.answer(&Request::List { known: v }), Response::Unchanged);
        assert_eq!(fake.reads.load(Ordering::SeqCst), 3);

        // And one that changed them.
        set(&fake, &["a"]);
        fake.report_a_change();
        assert_ne!(version(&s.answer(&Request::List { known: v })), v);
    }

    #[test]
    fn off_in_windows_and_failures_give_no_contacts() {
        let fake = Arc::new(Fake::default());
        let (s, told) = service(&fake, &["a"]);
        let photo = |id: &str| {
            s.answer(&Request::Photo {
                id: id.into(),
                full: true,
            })
        };
        let v = version(&s.answer(&Request::List { known: 0 }));
        assert_eq!(photo("a"), Response::Photo(vec![1, 1]));
        assert_eq!(photo("b"), Response::NoPhoto);
        fake.off.store(true, Ordering::SeqCst);
        assert!(!s.enabled());
        assert_eq!(s.answer(&Request::List { known: v }), Response::Off);
        assert_eq!(s.answer(&Request::List { known: v }), Response::Off);
        assert_eq!(photo("a"), Response::NoPhoto);
        assert_eq!(told.load(Ordering::SeqCst), 1);
        fake.off.store(false, Ordering::SeqCst);
        assert_eq!(version(&s.answer(&Request::List { known: 0 })), v);
        assert_eq!(told.load(Ordering::SeqCst), 2);
        fake.fails.store(true, Ordering::SeqCst);
        fake.report_a_change();
        let r = s.answer(&Request::List { known: v });
        assert_eq!(r, Response::Unavailable);
    }

    #[test]
    fn phone_kinds_are_androids_types() {
        use windows::ApplicationModel::Contacts::ContactPhoneKind as K;
        let types = [K::Home, K::Mobile, K::Work, K::Other].map(|k| win::phone_type(k, ""));
        assert_eq!(types, [1, 2, 3, 7]);
        assert_eq!(win::phone_type(K::Other, "Boat"), 0);
    }

    /// Windows' store on this PC, with the user's own contacts: only
    /// whether it answers and how many there are is printed.
    #[test]
    #[ignore = "reads the user's contacts (prints counts only)"]
    fn windows_contacts_count() {
        let s = ContactsService::windows();
        let t = Instant::now();
        let on = s.enabled();
        let contacts = match s.answer(&Request::List { known: 0 }) {
            Response::Contacts { contacts, .. } => contacts,
            r => {
                eprintln!("windows contacts: on={on} {r:?}");
                return;
            }
        };
        let ms = t.elapsed().as_millis();
        let n = |f: fn(&Contact) -> bool| contacts.iter().filter(|c| f(c)).count();
        let photo = contacts.iter().find(|c| c.photo).map(|c| {
            let p = s.answer(&Request::Photo {
                id: c.id.clone(),
                full: false,
            });
            matches!(p, Response::Photo(_))
        });
        eprintln!(
            "windows contacts: on={on} count={} names={} phones={} emails={} organizations={} \
             addresses={} photos={} first_photo_read={photo:?} in {ms} ms",
            contacts.len(),
            n(|c| !c.name.display.is_empty()),
            n(|c| !c.phones.is_empty()),
            n(|c| !c.emails.is_empty()),
            n(|c| !c.organizations.is_empty()),
            n(|c| !c.addresses.is_empty()),
            n(|c| c.photo),
        );
    }
}
