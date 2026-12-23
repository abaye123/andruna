//! An event an app asks the calendar to add (`ACTION_INSERT` of
//! `CalendarContract.Events`, ADR 0160): sysd writes it as an iCalendar
//! file (RFC 5545) and Windows' program for `.ics` files opens it, where
//! the user keeps the event or not. Andruna has no calendar of its own and
//! learns nothing back.
//!
//! The system server gives the event as fields of one URI
//! ([`SCHEME`], CalendarEvents.java). The file has those fields only, each
//! checked or escaped, so an app cannot add properties of its own (an
//! alarm that runs a program, an attachment, an organizer).

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The scheme of the system server's event URIs.
pub const SCHEME: &str = "android.event";
/// What Windows names the program for the files by.
pub const EXTENSION: &str = ".ics";
/// How long a file is kept: calendars read it after they started.
const KEEP: Duration = Duration::from_secs(24 * 3600);

/// An event, its times as iCalendar writes them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    start: String,
    end: String,
    rule: String,
    title: String,
    location: String,
    description: String,
}

/// `20261224` (a day), `20261224T090000` (the user's local time) or
/// `20261224T090000Z` (UTC).
fn is_time(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: &[u8]| r.iter().all(u8::is_ascii_digit);
    match b.len() {
        8 => digits(b),
        15 | 16 => {
            digits(&b[..8]) && b[8] == b'T' && digits(&b[9..15]) && (b.len() == 15 || b[15] == b'Z')
        }
        _ => false,
    }
}

/// A recurrence rule (`FREQ=WEEKLY;BYDAY=MO,WE`): only its characters,
/// checked no further, as the calendar reads it.
fn is_rule(s: &str) -> bool {
    s.starts_with("FREQ=")
        && s.len() <= 500
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b"=;,:+-".contains(&b))
}

fn percent_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut b = s.bytes();
    while let Some(c) = b.next() {
        if c != b'%' {
            out.push(c);
            continue;
        }
        let hex = [b.next()?, b.next()?];
        if !hex.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
    }
    String::from_utf8(out).ok()
}

impl Event {
    /// The event of a URI of the system server; `None` for anything else.
    pub fn parse(uri: &str) -> Option<Event> {
        let fields = uri.strip_prefix(SCHEME)?.strip_prefix(':')?;
        let mut e = Event::default();
        for f in fields.split('&') {
            let (k, v) = f.split_once('=')?;
            let v = percent_decode(v)?;
            match k {
                "start" => e.start = v,
                "end" => e.end = v,
                "rule" => e.rule = v.trim().trim_start_matches("RRULE:").to_string(),
                "title" => e.title = v,
                "location" => e.location = v,
                "description" => e.description = v,
                _ => return None,
            }
        }
        if !is_time(&e.start) || !is_time(&e.end) || e.start.len() != e.end.len() {
            return None;
        }
        if !is_rule(&e.rule) {
            // An event without its repetition would say something else, and
            // the calendar shows what it adds: one event is honest there.
            e.rule.clear();
        }
        Some(e)
    }

    /// The calendar file: `uid` names the event, `stamp` is now in UTC.
    fn ics(&self, uid: &str, stamp: &str) -> String {
        let mut out = String::new();
        let day = if self.start.len() == 8 {
            ";VALUE=DATE"
        } else {
            ""
        };
        for l in [
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//Andruna//Andruna//EN",
            "BEGIN:VEVENT",
        ] {
            line(&mut out, l);
        }
        line(&mut out, &format!("UID:{uid}"));
        line(&mut out, &format!("DTSTAMP:{stamp}"));
        line(&mut out, &format!("DTSTART{day}:{}", self.start));
        line(&mut out, &format!("DTEND{day}:{}", self.end));
        if !self.rule.is_empty() {
            line(&mut out, &format!("RRULE:{}", self.rule));
        }
        for (name, text) in [
            ("SUMMARY", &self.title),
            ("LOCATION", &self.location),
            ("DESCRIPTION", &self.description),
        ] {
            if !text.is_empty() {
                line(&mut out, &format!("{name}:{}", escape(text)));
            }
        }
        line(&mut out, "END:VEVENT");
        line(&mut out, "END:VCALENDAR");
        out
    }

    /// Writes the event's file into `dir` and removes old ones there.
    pub fn write(&self, dir: &Path) -> io::Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        clean(dir, SystemTime::now());
        let id: String = crate::appcontainer::random_bytes(16)?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let path = dir.join(format!("event-{id}{EXTENSION}"));
        let ics = self.ics(&format!("{id}@andruna"), &stamp(SystemTime::now()));
        std::fs::write(&path, ics)?;
        Ok(path)
    }
}

/// Removes the event files in `dir` older than [`KEEP`].
fn clean(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).is_ok_and(|d| d > KEEP));
        if old && name.starts_with("event-") && name.ends_with(EXTENSION) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// `t` as `20261223T081000Z`.
fn stamp(t: SystemTime) -> String {
    let s = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, s) = ((s / 86400) as i64, s % 86400);
    // Days to a civil date, by eras of 400 years from March 1st, 0000.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// A text value: line breaks as `\n`, the separators escaped, other
/// control characters left out.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\\' | ';' | ',' => {
                out.push('\\');
                out.push(c);
            }
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Adds a content line, folded at 75 bytes between characters.
fn line(out: &mut String, l: &str) {
    let mut n = 0;
    for c in l.chars() {
        if n + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            n = 1;
        }
        out.push(c);
        n += c.len_utf8();
    }
    out.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn stamps() {
        assert_eq!(stamp(at(0)), "19700101T000000Z");
        assert_eq!(stamp(at(951_782_400)), "20000229T000000Z");
        assert_eq!(stamp(at(1_798_013_405)), "20261223T081005Z");
    }

    #[test]
    fn an_event_is_a_calendar_file() {
        let e = Event::parse(
            "android.event:start=20261224T090000&end=20261224T100000&rule=FREQ%3DWEEKLY\
             &title=a%3B%20b&location=%D7%90&description=x%0Ay%2C%5Cz",
        )
        .unwrap();
        assert_eq!(
            e.ics("id", "20261223T081000Z"),
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Andruna//Andruna//EN\r\n\
             BEGIN:VEVENT\r\nUID:id\r\nDTSTAMP:20261223T081000Z\r\n\
             DTSTART:20261224T090000\r\nDTEND:20261224T100000\r\nRRULE:FREQ=WEEKLY\r\n\
             SUMMARY:a\\; b\r\nLOCATION:\u{5d0}\r\nDESCRIPTION:x\\ny\\,\\\\z\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let e = Event::parse("android.event:start=20261224&end=20261225").unwrap();
        let ics = e.ics("id", "s");
        assert!(ics.contains("DTSTART;VALUE=DATE:20261224\r\nDTEND;VALUE=DATE:20261225\r\nEND"));
    }

    #[test]
    fn an_app_adds_no_lines_of_its_own() {
        let e = Event::parse(
            "android.event:start=20261224&end=20261225&title=a%0D%0AATTACH:x%0DBEGIN:VALARM\
             &rule=FREQ%3DDAILY%0D%0AATTACH:x",
        )
        .unwrap();
        let ics = e.ics("id", "s");
        assert!(!ics.contains("RRULE"), "{ics}");
        let own = |l: &str| l.starts_with("ATTACH") || l.starts_with("BEGIN:VALARM");
        assert!(!ics.split(['\r', '\n']).any(own), "{ics}");
        for bad in [
            "android.event:",
            "android.event:start=20261224",
            "android.event:start=20261224&end=20261224T100000",
            "android.event:start=2026%0A24&end=20261225",
            "android.event:start=20261224&end=20261225&attach=x",
            "android.event:start=20261224&end=20261225&title=%zz",
            "android.event:start=20261224&end=20261225&title=%ff",
            "https://x/",
        ] {
            assert_eq!(Event::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn long_lines_are_folded_between_characters() {
        let e = Event {
            title: "\u{5d0}".repeat(100),
            ..Event::parse("android.event:start=20261224&end=20261225").unwrap()
        };
        let ics = e.ics("id", "s");
        assert!(ics.split("\r\n").all(|l| l.len() <= 75), "{ics}");
        assert!(ics.replace("\r\n ", "").contains(&e.title));
    }

    #[test]
    fn files_are_kept_a_day() {
        let dir = std::env::temp_dir().join(format!("andruna-events-{}", std::process::id()));
        let e = Event::parse("android.event:start=20261224&end=20261225").unwrap();
        let a = e.write(&dir).unwrap();
        let b = e.write(&dir).unwrap();
        assert!(a.is_file() && b.is_file() && a != b);
        let other = dir.join("other.txt");
        std::fs::write(&other, "x").unwrap();
        clean(&dir, SystemTime::now() + KEEP + Duration::from_secs(60));
        assert!(!a.exists() && !b.exists() && other.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
