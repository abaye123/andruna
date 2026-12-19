//! The contacts requests of the broker channel (ADR 0231).
//!
//! The system server's contacts provider keeps no address book: Windows
//! has it, and only sysd reads it. The provider forwards an app's query as
//! a [`crate::broker::Call::Contacts`] whose `request` is a [`Request`]
//! encoded here, with the identity of the app; sysd checks the app's
//! permission, reads Windows' contacts and answers with a
//! [`crate::broker::Reply::Contacts`] carrying a [`Response`].
//!
//! ```text
//! u8 op
//! ... fields of the op
//! ```
//!
//! Integers are little-endian; strings and byte strings a `u32` byte
//! length and the bytes; lists a `u32` count and the items; booleans a
//! `u8`.
//!
//! | op | request | fields |
//! | --- | --- | --- |
//! | 1 | List | u64 known version |
//! | 2 | Photo | str id, u8 full size |
//!
//! Responses: `0x81` Contacts (u64 version, list of contacts), `0x82`
//! Unchanged, `0x83` Off, `0x84` Unavailable, `0x85` Photo (bytes), `0x86`
//! NoPhoto.
//!
//! A contact: str id, u8 whether it has a photo, the [`Name`]'s eight
//! strings, then the lists of phones and e-mail addresses (u8 type, str
//! label, str value each), organizations (str company, title, department,
//! office) and postal addresses (u8 type, str label, street, city, region,
//! postcode, country). Types are `ContactsContract.CommonDataKinds`'
//! (`TYPE_HOME` and so on); 0 (`TYPE_CUSTOM`) has the label.
//!
//! `Debug` of a contact, and of what carries one, shows no content: what is
//! in the address book is never logged.

use std::fmt;

use crate::account::Secret;
use crate::broker::DecodeError;

mod op {
    pub const LIST: u8 = 1;
    pub const PHOTO: u8 = 2;

    pub const CONTACTS: u8 = 0x81;
    pub const UNCHANGED: u8 = 0x82;
    pub const OFF: u8 = 0x83;
    pub const UNAVAILABLE: u8 = 0x84;
    pub const PHOTO_BYTES: u8 = 0x85;
    pub const NO_PHOTO: u8 = 0x86;
}

/// A contact's name (`StructuredName`); empty where Windows has none.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Name {
    pub display: String,
    pub given: String,
    pub middle: String,
    pub family: String,
    pub prefix: String,
    pub suffix: String,
    pub phonetic_given: String,
    pub phonetic_family: String,
}

/// A phone number or an e-mail address.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// `Phone.TYPE_*` or `Email.TYPE_*`.
    pub kind: u8,
    /// For `TYPE_CUSTOM` (0).
    pub label: String,
    pub value: String,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Organization {
    pub company: String,
    pub title: String,
    pub department: String,
    pub office: String,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Address {
    /// `StructuredPostal.TYPE_*`.
    pub kind: u8,
    pub label: String,
    pub street: String,
    pub city: String,
    pub region: String,
    pub postcode: String,
    pub country: String,
}

/// One contact as Windows has it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Contact {
    /// Windows' id of the contact, the same from one read to the next.
    pub id: String,
    /// Whether [`Request::Photo`] has a picture of it.
    pub photo: bool,
    pub name: Name,
    pub phones: Vec<Entry>,
    pub emails: Vec<Entry>,
    pub organizations: Vec<Organization>,
    pub addresses: Vec<Address>,
}

impl fmt::Debug for Contact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Contact(<redacted>)")
    }
}

/// What the contacts provider asks for the app that made the Binder call.
#[derive(Clone, PartialEq, Eq)]
pub enum Request {
    /// The contacts, unless they are still those of version `known` (0:
    /// the provider has none): [`Response::Contacts`],
    /// [`Response::Unchanged`], [`Response::Off`] or
    /// [`Response::Unavailable`].
    List { known: u64 },
    /// The picture of contact `id`, small or as large as Windows has it:
    /// [`Response::Photo`] or [`Response::NoPhoto`].
    Photo { id: String, full: bool },
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::List { .. } => f.write_str("List"),
            Self::Photo { full, .. } => f
                .debug_struct("Photo")
                .field("full", full)
                .finish_non_exhaustive(),
        }
    }
}

/// sysd's answer to a [`Request`].
#[derive(Clone, PartialEq, Eq)]
pub enum Response {
    Contacts {
        /// Names these contacts: the same while they do not change, never 0.
        version: u64,
        contacts: Vec<Contact>,
    },
    /// Still the version the provider has.
    Unchanged,
    /// Contacts are turned off in Windows' privacy settings.
    Off,
    /// Windows did not give its contacts.
    Unavailable,
    /// The bytes of an image file.
    Photo(Vec<u8>),
    NoPhoto,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Contacts { .. } => "Contacts(<redacted>)",
            Self::Unchanged => "Unchanged",
            Self::Off => "Off",
            Self::Unavailable => "Unavailable",
            Self::Photo(_) => "Photo(<redacted>)",
            Self::NoPhoto => "NoPhoto",
        })
    }
}

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn count(&mut self, n: usize) {
        self.0.extend_from_slice(&(n as u32).to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.count(b.len());
        self.0.extend_from_slice(b);
    }
    fn strs(&mut self, list: &[&String]) {
        for s in list {
            self.bytes(s.as_bytes());
        }
    }
    fn entries(&mut self, list: &[Entry]) {
        self.count(list.len());
        for e in list {
            self.u8(e.kind);
            self.strs(&[&e.label, &e.value]);
        }
    }
    fn contact(&mut self, c: &Contact) {
        self.strs(&[&c.id]);
        self.u8(u8::from(c.photo));
        let n = &c.name;
        self.strs(&[
            &n.display,
            &n.given,
            &n.middle,
            &n.family,
            &n.prefix,
            &n.suffix,
            &n.phonetic_given,
            &n.phonetic_family,
        ]);
        self.entries(&c.phones);
        self.entries(&c.emails);
        self.count(c.organizations.len());
        for o in &c.organizations {
            self.strs(&[&o.company, &o.title, &o.department, &o.office]);
        }
        self.count(c.addresses.len());
        for a in &c.addresses {
            self.u8(a.kind);
            self.strs(&[
                &a.label,
                &a.street,
                &a.city,
                &a.region,
                &a.postcode,
                &a.country,
            ]);
        }
    }
}

struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, DecodeError> {
        Ok(self.u8()? != 0)
    }
    fn u32(&mut self) -> Result<usize, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    }
    fn u64(&mut self) -> Result<u64, DecodeError> {
        let lo = self.u32()? as u64;
        Ok(lo | (self.u32()? as u64) << 32)
    }
    /// A list's count, each item at least `min` bytes.
    fn count(&mut self, min: usize) -> Result<usize, DecodeError> {
        let n = self.u32()?;
        if n > self.0.len() / min {
            return Err(DecodeError::Truncated);
        }
        Ok(n)
    }
    fn bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let n = self.u32()?;
        self.take(n)
    }
    fn str(&mut self) -> Result<String, DecodeError> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }
    fn entries(&mut self) -> Result<Vec<Entry>, DecodeError> {
        (0..self.count(9)?)
            .map(|_| {
                Ok(Entry {
                    kind: self.u8()?,
                    label: self.str()?,
                    value: self.str()?,
                })
            })
            .collect()
    }
    fn contact(&mut self) -> Result<Contact, DecodeError> {
        Ok(Contact {
            id: self.str()?,
            photo: self.bool()?,
            name: Name {
                display: self.str()?,
                given: self.str()?,
                middle: self.str()?,
                family: self.str()?,
                prefix: self.str()?,
                suffix: self.str()?,
                phonetic_given: self.str()?,
                phonetic_family: self.str()?,
            },
            phones: self.entries()?,
            emails: self.entries()?,
            organizations: (0..self.count(16)?)
                .map(|_| {
                    Ok(Organization {
                        company: self.str()?,
                        title: self.str()?,
                        department: self.str()?,
                        office: self.str()?,
                    })
                })
                .collect::<Result<_, DecodeError>>()?,
            addresses: (0..self.count(25)?)
                .map(|_| {
                    Ok(Address {
                        kind: self.u8()?,
                        label: self.str()?,
                        street: self.str()?,
                        city: self.str()?,
                        region: self.str()?,
                        postcode: self.str()?,
                        country: self.str()?,
                    })
                })
                .collect::<Result<_, DecodeError>>()?,
        })
    }
    fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }
}

impl Request {
    pub fn encode(&self) -> Secret {
        let mut w = W(Vec::new());
        match self {
            Self::List { known } => {
                w.u8(op::LIST);
                w.u64(*known);
            }
            Self::Photo { id, full } => {
                w.u8(op::PHOTO);
                w.strs(&[id]);
                w.u8(u8::from(*full));
            }
        }
        Secret::new(w.0)
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let req = match r.u8()? {
            op::LIST => Self::List { known: r.u64()? },
            op::PHOTO => Self::Photo {
                id: r.str()?,
                full: r.bool()?,
            },
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(req)
    }
}

impl Response {
    pub fn encode(&self) -> Secret {
        let mut w = W(Vec::new());
        match self {
            Self::Contacts { version, contacts } => {
                w.u8(op::CONTACTS);
                w.u64(*version);
                w.count(contacts.len());
                for c in contacts {
                    w.contact(c);
                }
            }
            Self::Unchanged => w.u8(op::UNCHANGED),
            Self::Off => w.u8(op::OFF),
            Self::Unavailable => w.u8(op::UNAVAILABLE),
            Self::Photo(b) => {
                w.u8(op::PHOTO_BYTES);
                w.bytes(b);
            }
            Self::NoPhoto => w.u8(op::NO_PHOTO),
        }
        Secret::new(w.0)
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let resp = match r.u8()? {
            op::CONTACTS => Self::Contacts {
                version: r.u64()?,
                contacts: (0..r.count(53)?)
                    .map(|_| r.contact())
                    .collect::<Result<_, _>>()?,
            },
            op::UNCHANGED => Self::Unchanged,
            op::OFF => Self::Off,
            op::UNAVAILABLE => Self::Unavailable,
            op::PHOTO_BYTES => Self::Photo(r.bytes()?.to_vec()),
            op::NO_PHOTO => Self::NoPhoto,
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contacts_never_show_in_debug() {
        let c = Contact {
            id: "made-up-id".into(),
            name: Name {
                display: "made-up-name".into(),
                ..Name::default()
            },
            ..Contact::default()
        };
        let r = Response::Contacts {
            version: 1,
            contacts: vec![c.clone()],
        };
        let photo = Request::Photo {
            id: "made-up-id".into(),
            full: true,
        };
        for shown in [
            format!("{c:?}"),
            format!("{r:?}"),
            format!("{:?}", r.encode()),
            format!("{photo:?}"),
        ] {
            assert!(!shown.contains("made-up"), "{shown}");
        }
    }

    #[test]
    fn bad_bytes_are_refused() {
        let r = Response::Contacts {
            version: 3,
            contacts: vec![Contact::default()],
        }
        .encode();
        let b = r.expose();
        // The shortest contact has the length the count is checked with.
        assert_eq!(b.len(), 1 + 8 + 4 + 53);
        assert!(Response::decode(b).is_ok());
        for n in 0..b.len() {
            assert!(Response::decode(&b[..n]).is_err(), "{n} bytes");
        }
        let mut more = b.to_vec();
        more.push(0);
        assert_eq!(Response::decode(&more), Err(DecodeError::TrailingBytes));
        assert!(Request::decode(&[9]).is_err());
        // A count the message cannot hold.
        let mut huge = b.to_vec();
        huge[9..13].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Response::decode(&huge).is_err());
    }
}
