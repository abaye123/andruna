//! Conversions between Android's NSD forms and DNS-SD names and records
//! (ADR 0212).
//!
//! - **Service types** as apps give them to `NsdManager`: `_http._tcp`,
//!   with an optional trailing dot or `.local`, and a subtype written
//!   `_printer._sub._http._tcp` or `_http._tcp,_printer`. Each label is
//!   checked as Android's NsdService checks it (`_` and 1 to 61 letters,
//!   digits, `-` or `_`, then a letter or digit); the protocol is `_tcp`
//!   or `_udp`.
//! - **Instance names** are one DNS label: in the full names Windows'
//!   DNS-SD API takes and gives, a dot or backslash in the name is escaped
//!   with a backslash (`Kitchen\.Printer._ipp._tcp.local`), and Windows
//!   may give other bytes as `\DDD`.
//! - **TXT attributes** are Android's: a key and a value, or a key without
//!   a value (`flag`, no `=`). Windows' API carries keys and values as
//!   text (UTF-16), so a value must be UTF-8 text to be advertised, and a
//!   resolved value that is not UTF-8 reaches the app as Windows decoded
//!   it.

/// The longest instance name, in UTF-8 bytes (one DNS label, RFC 6763 4.1.1).
pub const MAX_NAME_BYTES: usize = 63;

/// A DNS-SD service type, with at most one subtype.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceType {
    /// `_http`
    pub service: String,
    /// `_tcp` or `_udp`
    pub protocol: String,
    /// `_printer`
    pub subtype: Option<String>,
}

/// Whether `l` is a service or subtype label as Android accepts it:
/// `^_[a-zA-Z0-9-_]{1,61}[a-zA-Z0-9]$`.
fn label_ok(l: &str) -> bool {
    let b = l.as_bytes();
    b.len() >= 3
        && b.len() <= 63
        && b[0] == b'_'
        && b[1..b.len() - 1]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
        && b[b.len() - 1].is_ascii_alphanumeric()
}

impl ServiceType {
    /// Parses a type as an app gives it; `None` when Android would refuse
    /// it.
    pub fn parse(s: &str) -> Option<Self> {
        let mut s = s.trim();
        s = s.strip_suffix('.').unwrap_or(s);
        if s.len() > 6
            && s.is_char_boundary(s.len() - 6)
            && s[s.len() - 6..].eq_ignore_ascii_case(".local")
        {
            s = &s[..s.len() - 6];
        }
        let (base, comma_sub) = match s.split_once(',') {
            Some((b, sub)) => (b, Some(sub)),
            None => (s, None),
        };
        let labels: Vec<&str> = base.split('.').collect();
        let (service, protocol, dotted_sub) = match labels.as_slice() {
            [svc, proto] => (*svc, *proto, None),
            [sub, "_sub", svc, proto] => (*svc, *proto, Some(*sub)),
            _ => return None,
        };
        let subtype = match (comma_sub, dotted_sub) {
            (Some(_), Some(_)) => return None,
            (Some(x), None) | (None, Some(x)) => Some(x),
            (None, None) => None,
        };
        if !label_ok(service) || !(protocol == "_tcp" || protocol == "_udp") {
            return None;
        }
        if let Some(sub) = subtype
            && !label_ok(sub)
        {
            return None;
        }
        Some(Self {
            service: service.to_string(),
            protocol: protocol.to_string(),
            subtype: subtype.map(str::to_string),
        })
    }

    /// `_http._tcp`, as Android reports types (without the subtype).
    pub fn base(&self) -> String {
        format!("{}.{}", self.service, self.protocol)
    }

    /// The name of the browse's PTR query: `_http._tcp.local`, or
    /// `_printer._sub._http._tcp.local` for a subtype.
    pub fn query_name(&self) -> String {
        match &self.subtype {
            Some(sub) => format!("{sub}._sub.{}.local", self.base()),
            None => format!("{}.local", self.base()),
        }
    }

    /// The full name of instance `name` of this type (without the subtype):
    /// `My\.Printer._ipp._tcp.local`.
    pub fn instance_name(&self, name: &str) -> String {
        format!("{}.{}.local", escape_label(name), self.base())
    }
}

/// A label with its dots and backslashes escaped for a full name.
pub fn escape_label(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c == '.' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Splits a full name into its labels, undoing `\.`, `\\` and `\DDD`
/// escapes. `None` for an escape that is cut short or does not decode to
/// UTF-8.
pub fn split_labels(full: &str) -> Option<Vec<String>> {
    let mut labels = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let b = full.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => {
                let next = *b.get(i + 1)?;
                if next.is_ascii_digit() {
                    let d = b.get(i + 1..i + 4)?;
                    if !d.iter().all(u8::is_ascii_digit) {
                        return None;
                    }
                    let v = u32::from(d[0] - b'0') * 100
                        + u32::from(d[1] - b'0') * 10
                        + u32::from(d[2] - b'0');
                    cur.push(u8::try_from(v).ok()?);
                    i += 4;
                } else {
                    cur.push(next);
                    i += 2;
                }
            }
            b'.' => {
                labels.push(String::from_utf8(std::mem::take(&mut cur)).ok()?);
                i += 1;
            }
            c => {
                cur.push(c);
                i += 1;
            }
        }
    }
    if !cur.is_empty() {
        labels.push(String::from_utf8(cur).ok()?);
    }
    Some(labels)
}

/// The instance name of a full name `Name._http._tcp.local` of type `ty`
/// (compared without case, as DNS does); `None` for a name of another
/// type. Windows gives the name escaped in most answers, but its goodbye
/// for a name with a dot carries the dot unescaped (measured), so
/// everything before the type is the name either way.
pub fn instance_of(full: &str, ty: &ServiceType) -> Option<String> {
    let full = full.strip_suffix('.').unwrap_or(full);
    let suffix = format!(".{}.local", ty.base());
    if full.len() <= suffix.len() || !full.is_char_boundary(full.len() - suffix.len()) {
        return None;
    }
    let (prefix, tail) = full.split_at(full.len() - suffix.len());
    if !tail.eq_ignore_ascii_case(&suffix) || prefix.ends_with('\\') {
        return None;
    }
    let labels = split_labels(prefix)?;
    if labels.is_empty() || labels.iter().all(String::is_empty) {
        return None;
    }
    Some(labels.join("."))
}

/// `name` cut to [`MAX_NAME_BYTES`] at a character boundary, as Android's
/// NsdService truncates names it advertises.
pub fn truncate_name(name: &str) -> &str {
    if name.len() <= MAX_NAME_BYTES {
        return name;
    }
    let mut end = MAX_NAME_BYTES;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// TXT attributes: a key and its value, or `None` for a key without `=`.
pub type Txt = Vec<(String, Option<Vec<u8>>)>;

/// The attributes of TXT strings (`key=value`, `flag`). Empty strings and
/// keys seen before are skipped (RFC 6763 6.4: the first one counts).
pub fn txt_from_strings(strings: &[String]) -> Txt {
    let mut out: Txt = Vec::new();
    for s in strings {
        let (k, v) = match s.split_once('=') {
            Some((k, v)) => (k, Some(v.as_bytes().to_vec())),
            None => (s.as_str(), None),
        };
        if k.is_empty() || out.iter().any(|(o, _)| o.eq_ignore_ascii_case(k)) {
            continue;
        }
        out.push((k.to_string(), v));
    }
    out
}

/// The attributes of Windows' resolved key and value pairs. Windows gives
/// an empty value both for `key=` and for `key`; it is a key without a
/// value here, which is how Windows itself advertises an empty value.
pub fn txt_from_pairs(pairs: &[(String, String)]) -> Txt {
    let mut out: Txt = Vec::new();
    for (k, v) in pairs {
        if k.is_empty() || out.iter().any(|(o, _)| o.eq_ignore_ascii_case(k)) {
            continue;
        }
        out.push((k.clone(), (!v.is_empty()).then(|| v.as_bytes().to_vec())));
    }
    out
}

/// Why attributes cannot be advertised through Windows' API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TxtError {
    /// A key that is empty, has `=` or is not printable ASCII.
    BadKey(String),
    /// A value that is not UTF-8 text (Windows takes text only).
    BinaryValue(String),
    /// A key and value longer than 255 bytes.
    TooLong(String),
}

/// The keys and values Windows' `DnsServiceConstructInstance` takes for
/// `txt`: a value is text, `None` for a key without a value.
pub fn txt_for_windows(txt: &Txt) -> Result<Vec<(String, Option<String>)>, TxtError> {
    let mut out = Vec::with_capacity(txt.len());
    for (k, v) in txt {
        if k.is_empty() || k.contains('=') || !k.bytes().all(|c| (0x20..0x7f).contains(&c)) {
            return Err(TxtError::BadKey(k.clone()));
        }
        if k.len() + v.as_ref().map_or(0, |v| v.len() + 1) > 255 {
            return Err(TxtError::TooLong(k.clone()));
        }
        let v = match v {
            Some(v) => {
                Some(String::from_utf8(v.clone()).map_err(|_| TxtError::BinaryValue(k.clone()))?)
            }
            None => None,
        };
        out.push((k.clone(), v));
    }
    Ok(out)
}

/// An address of a resolved host: 4 or 16 bytes, and for an IPv6
/// link-local address the interface index as its scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub bytes: Vec<u8>,
    pub scope: u32,
}

impl Address {
    pub fn v4(b: [u8; 4]) -> Self {
        Self {
            bytes: b.to_vec(),
            scope: 0,
        }
    }

    /// An IPv6 address; a link-local one (`fe80::/10`) gets `iface` as its
    /// scope, since it is reachable only through that interface.
    pub fn v6(b: [u8; 16], iface: u32) -> Self {
        let link_local = b[0] == 0xfe && (b[1] & 0xc0) == 0x80;
        Self {
            bytes: b.to_vec(),
            scope: if link_local { iface } else { 0 },
        }
    }
}

/// A resolved service.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ServiceInfo {
    /// The instance name, unescaped.
    pub name: String,
    /// `_http._tcp`
    pub service_type: String,
    /// The target host (`printer.local`), without the final dot.
    pub host: String,
    pub port: u16,
    /// IPv4 addresses first.
    pub addresses: Vec<Address>,
    pub txt: Txt,
    /// Windows' interface index it was found on (0: unknown); andruna-lx
    /// gives apps the same indices (ADR 0185).
    pub iface: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ty(s: &str) -> Option<(String, Option<String>)> {
        ServiceType::parse(s).map(|t| (t.base(), t.subtype))
    }

    #[test]
    fn types_as_android_accepts_them() {
        let http = Some(("_http._tcp".to_string(), None));
        assert_eq!(ty("_http._tcp"), http);
        assert_eq!(ty("_http._tcp."), http);
        assert_eq!(ty("_http._tcp.local"), http);
        assert_eq!(ty("_http._tcp.local."), http);
        assert_eq!(ty(" _http._tcp "), http);
        assert_eq!(ty("_googlecast._tcp").unwrap().0, "_googlecast._tcp");
        assert_eq!(ty("_my-svc_1._udp").unwrap().0, "_my-svc_1._udp");
        let printer = Some(("_http._tcp".to_string(), Some("_printer".to_string())));
        assert_eq!(ty("_printer._sub._http._tcp"), printer);
        assert_eq!(ty("_http._tcp,_printer"), printer);
        for bad in [
            "",
            "http._tcp",
            "_http",
            "_http._sctp",
            "_http._TCP",
            "_x._tcp",
            "_http-._tcp",
            "_ht.tp._tcp",
            "_a._b._http._tcp",
            "_printer._sub._http._tcp,_scanner",
            "_http._tcp,printer",
            "שלום._tcp.local",
            &format!("_{}._tcp", "a".repeat(63)),
        ] {
            assert_eq!(ty(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn query_and_instance_names() {
        let t = ServiceType::parse("_ipp._tcp").unwrap();
        assert_eq!(t.query_name(), "_ipp._tcp.local");
        assert_eq!(
            t.instance_name("Kitchen.Printer \\ 2"),
            "Kitchen\\.Printer \\\\ 2._ipp._tcp.local"
        );
        let s = ServiceType::parse("_ipp._tcp,_universal").unwrap();
        assert_eq!(s.query_name(), "_universal._sub._ipp._tcp.local");
        assert_eq!(s.instance_name("P"), "P._ipp._tcp.local");
    }

    #[test]
    fn instance_names_from_windows() {
        let t = ServiceType::parse("_ipp._tcp").unwrap();
        assert_eq!(
            instance_of("Kitchen\\.Printer._ipp._tcp.local", &t).as_deref(),
            Some("Kitchen.Printer")
        );
        // A goodbye names it with the dot unescaped.
        assert_eq!(
            instance_of("Kitchen.Printer._ipp._tcp.local", &t).as_deref(),
            Some("Kitchen.Printer")
        );
        assert_eq!(
            instance_of("Back\\\\slash._IPP._TCP.local.", &t).as_deref(),
            Some("Back\\slash")
        );
        // \DDD: "é" as its two UTF-8 bytes.
        assert_eq!(
            instance_of("Caf\\195\\169._ipp._tcp.local", &t).as_deref(),
            Some("Café")
        );
        assert_eq!(
            instance_of("מדפסת המטבח._ipp._tcp.local", &t).as_deref(),
            Some("מדפסת המטבח")
        );
        assert_eq!(instance_of("P._http._tcp.local", &t), None);
        assert_eq!(instance_of("._ipp._tcp.local", &t), None);
        assert_eq!(instance_of("P._ipp._tcp.example", &t), None);
        assert_eq!(instance_of("Bad\\9._ipp._tcp.local", &t), None);
        assert_eq!(instance_of("Bad\\", &t), None);
        // A name round-trips through its escaped form.
        for n in ["a.b", "a\\b", "plain", "x..y"] {
            assert_eq!(instance_of(&t.instance_name(n), &t).as_deref(), Some(n));
        }
    }

    #[test]
    fn names_are_cut_at_a_character() {
        assert_eq!(truncate_name("short"), "short");
        let long = "a".repeat(70);
        assert_eq!(truncate_name(&long).len(), 63);
        // 31 two-byte letters and one more: 64 bytes, cut to 62.
        let heb = "ש".repeat(32);
        assert_eq!(truncate_name(&heb), "ש".repeat(31));
    }

    #[test]
    fn txt_strings_and_pairs() {
        let s: Vec<String> = ["k1=v1", "flag", "empty=", "=bad", "", "K1=dup", "heb=שלום"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            txt_from_strings(&s),
            vec![
                ("k1".to_string(), Some(b"v1".to_vec())),
                ("flag".to_string(), None),
                ("empty".to_string(), Some(Vec::new())),
                ("heb".to_string(), Some("שלום".as_bytes().to_vec())),
            ]
        );
        let p = vec![
            ("k1".to_string(), "v=1".to_string()),
            ("flag".to_string(), String::new()),
            ("K1".to_string(), "dup".to_string()),
        ];
        assert_eq!(
            txt_from_pairs(&p),
            vec![
                ("k1".to_string(), Some(b"v=1".to_vec())),
                ("flag".to_string(), None),
            ]
        );
    }

    #[test]
    fn txt_for_windows_takes_text_only() {
        let ok: Txt = vec![
            ("path".into(), Some(b"/index.html".to_vec())),
            ("flag".into(), None),
            ("heb".into(), Some("שלום".as_bytes().to_vec())),
        ];
        assert_eq!(
            txt_for_windows(&ok).unwrap(),
            vec![
                ("path".to_string(), Some("/index.html".to_string())),
                ("flag".to_string(), None),
                ("heb".to_string(), Some("שלום".to_string())),
            ]
        );
        let bin: Txt = vec![("key".into(), Some(vec![0xff, 0x00]))];
        assert_eq!(
            txt_for_windows(&bin),
            Err(TxtError::BinaryValue("key".into()))
        );
        let eq: Txt = vec![("a=b".into(), None)];
        assert_eq!(txt_for_windows(&eq), Err(TxtError::BadKey("a=b".into())));
        let long: Txt = vec![("k".into(), Some(vec![b'x'; 254]))];
        assert_eq!(txt_for_windows(&long), Err(TxtError::TooLong("k".into())));
        let fits: Txt = vec![("k".into(), Some(vec![b'x'; 253]))];
        assert!(txt_for_windows(&fits).is_ok());
    }

    #[test]
    fn link_local_addresses_get_their_interface() {
        let mut ll = [0u8; 16];
        ll[0] = 0xfe;
        ll[1] = 0x80;
        ll[15] = 1;
        assert_eq!(Address::v6(ll, 7).scope, 7);
        let mut global = [0u8; 16];
        global[0] = 0x20;
        global[1] = 0x01;
        assert_eq!(Address::v6(global, 7).scope, 0);
        assert_eq!(Address::v4([192, 168, 1, 2]).bytes, vec![192, 168, 1, 2]);
    }
}
