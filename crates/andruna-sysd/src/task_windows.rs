//! Which of a process's task windows is meant (ADR 0270).
//!
//! A process has its first window from sysd, with its start or while it
//! runs. The system server gives further ones to the tasks of the app, and
//! numbers them: [`FIRST_WINDOW`] is the first one, a further one has a
//! number that this run of the process never had before.
//!
//! The control lines name a window by [`WindowRun`]'s words: a run's words
//! with `/<number>` after the process id for a further window. The surfaces
//! the system server and the app hear of carry the window in their ids, so
//! that they are different in all of a process's windows
//! ([`WindowRun::surface_id`]).

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::ops::Deref;
use std::sync::{Mutex, MutexGuard};

pub use andruna_ipc::window::{
    FIRST_WINDOW, MAX_FURTHER_WINDOWS, SURFACE_BITS, split_surface_id, surface_id,
};

use crate::processes::{ProcessKey, Run};

/// The largest number: surface ids stay in 31 bits, as Android's layer ids
/// are.
pub const MAX_NUMBER: u32 = (1 << (31 - SURFACE_BITS)) - 1;

/// A window of an app process, over all its runs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WindowKey {
    pub key: ProcessKey,
    pub number: u32,
}

impl WindowKey {
    pub fn first(key: ProcessKey) -> Self {
        Self {
            key,
            number: FIRST_WINDOW,
        }
    }
}

impl Deref for WindowKey {
    type Target = ProcessKey;
    fn deref(&self) -> &ProcessKey {
        &self.key
    }
}

impl WindowKey {
    /// The surface of the window that `id` names; `None` for one of another
    /// window. 0, no surface, stays 0.
    pub fn local_surface(&self, id: u64) -> Option<u64> {
        if id == 0 {
            return Some(0);
        }
        let (number, local) = split_surface_id(id);
        (number == self.number && local != 0).then_some(local)
    }
}

impl fmt::Display for WindowKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.key.fmt(f)?;
        if self.number == FIRST_WINDOW {
            Ok(())
        } else {
            write!(f, " window {}", self.number)
        }
    }
}

/// A window of one run of an app process.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WindowRun {
    pub run: Run,
    pub number: u32,
}

impl WindowRun {
    pub fn first(run: Run) -> Self {
        Self {
            run,
            number: FIRST_WINDOW,
        }
    }

    pub fn is_first(&self) -> bool {
        self.number == FIRST_WINDOW
    }

    pub fn window(&self) -> WindowKey {
        WindowKey {
            key: self.run.key.clone(),
            number: self.number,
        }
    }

    /// Its words in a line: `<package> <process> <pid>[/<number>]`.
    pub fn words(&self) -> String {
        if self.is_first() {
            self.run.words()
        } else {
            format!("{}/{}", self.run.words(), self.number)
        }
    }

    /// The id under which the system server and the app know the surface
    /// `local` of the window's compositor.
    pub fn surface_id(&self, local: u64) -> Option<u64> {
        surface_id(self.number, local)
    }

    /// The surface of the window that `id` names; `None` for one of another
    /// window. 0, no surface, stays 0.
    pub fn local_surface(&self, id: u64) -> Option<u64> {
        self.window().local_surface(id)
    }
}

impl Deref for WindowRun {
    type Target = Run;
    fn deref(&self) -> &Run {
        &self.run
    }
}

/// `<pid>[/<number>]`; the number of the first window is not written.
pub fn parse_pid(word: &str) -> Option<(u32, u32)> {
    let (pid, number) = match word.split_once('/') {
        None => (word, FIRST_WINDOW),
        Some((pid, n)) => {
            let n = n.parse().ok()?;
            if !(FIRST_WINDOW + 1..=MAX_NUMBER).contains(&n) {
                return None;
            }
            (pid, n)
        }
    };
    let pid = pid.parse().ok().filter(|p| *p != 0)?;
    Some((pid, number))
}

/// The most text a window's label takes in its title.
const MAX_LABEL: usize = 200;

/// The title of a task's window: what the task says of itself and the app's
/// name, or the name alone.
pub fn title(app: &str, label: Option<&str>) -> String {
    let label: String = label
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_LABEL)
        .collect();
    let label = label.trim();
    if label.is_empty() || label == app {
        app.to_string()
    } else {
        format!("{label} - {app}")
    }
}

/// An `.ico` file with the one picture `png`; `None` when it is no PNG of a
/// size an icon has.
pub fn icon_of_png(png: &[u8]) -> Option<Vec<u8>> {
    // The signature, then the IHDR chunk with the width and the height.
    let ihdr = png.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    if ihdr.get(4..8)? != b"IHDR" {
        return None;
    }
    let side = |at: usize| Some(u32::from_be_bytes(ihdr.get(at..at + 4)?.try_into().ok()?));
    let (width, height) = (side(8)?, side(12)?);
    if !(1..=256).contains(&width) || !(1..=256).contains(&height) {
        return None;
    }
    // 256 is written as 0.
    let byte = |v: u32| (v & 0xff) as u8;
    let mut ico = Vec::with_capacity(22 + png.len());
    ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    ico.extend_from_slice(&[byte(width), byte(height), 0, 0, 1, 0, 32, 0]);
    ico.extend_from_slice(&u32::try_from(png.len()).ok()?.to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(png);
    Some(ico)
}

/// The last value of each key, for threads that apply the values of lines
/// that came in order: an older one never lands after a newer one.
#[derive(Debug)]
pub struct Latest<K, V>(Mutex<HashMap<K, Pending<V>>>);

#[derive(Debug)]
struct Pending<V> {
    value: Option<V>,
    /// A thread applies the key's values.
    busy: bool,
}

impl<K, V> Default for Latest<K, V> {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

impl<K: Clone + Eq + Hash, V> Latest<K, V> {
    fn lock(&self) -> MutexGuard<'_, HashMap<K, Pending<V>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `value` replaces what is not applied yet. [`Latest::apply`] follows.
    pub fn put(&self, key: K, value: V) {
        self.lock()
            .entry(key)
            .or_insert(Pending {
                value: None,
                busy: false,
            })
            .value = Some(value);
    }

    /// Applies what [`Latest::put`] left for `key`, without a lock held; a
    /// thread that already does so for the key takes this one's value too.
    pub fn apply(&self, key: &K, mut f: impl FnMut(V)) {
        let mut g = self.lock();
        if g.get(key).is_none_or(|p| p.busy) {
            return;
        }
        while let Some(p) = g.get_mut(key) {
            let Some(v) = p.value.take() else {
                g.remove(key);
                return;
            };
            p.busy = true;
            drop(g);
            f(v);
            g = self.lock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(number: u32) -> WindowRun {
        WindowRun {
            run: Run::new("a.b", "a.b:c", 42),
            number,
        }
    }

    #[test]
    fn only_a_further_window_is_numbered_in_a_line() {
        assert_eq!(window(1).words(), "a.b a.b:c 42");
        assert_eq!(window(7).words(), "a.b a.b:c 42/7");
        assert_eq!(parse_pid("42"), Some((42, 1)));
        assert_eq!(parse_pid("42/7"), Some((42, 7)));
        assert_eq!(parse_pid("42/2047"), Some((42, MAX_NUMBER)));
        for bad in [
            "", "0", "0/2", "42/", "42/0", "42/1", "42/2048", "42/x", "/2",
        ] {
            assert_eq!(parse_pid(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_surface_id_names_its_window() {
        assert_eq!(window(1).surface_id(1), Some(1));
        assert_eq!(window(1).surface_id(1 << SURFACE_BITS), None);
        assert_eq!(surface_id(0, 1), None);
        let id = window(3).surface_id(9).unwrap();
        assert_eq!(split_surface_id(id), (3, 9));
        assert_eq!(window(3).local_surface(id), Some(9));
        assert_eq!(window(2).local_surface(id), None);
        assert_eq!(window(1).local_surface(id), None);
        assert_eq!(window(3).local_surface(0), Some(0));
        // The window without a surface is no surface of it.
        assert_eq!(window(3).local_surface(2 << SURFACE_BITS), None);
        let last = surface_id(MAX_NUMBER, (1 << SURFACE_BITS) - 1).unwrap();
        assert!(i32::try_from(last).is_ok());
    }

    #[test]
    fn a_title_has_the_tasks_label_and_the_apps_name() {
        assert_eq!(title("Notes", None), "Notes");
        assert_eq!(title("Notes", Some(" ")), "Notes");
        assert_eq!(title("Notes", Some("Notes")), "Notes");
        assert_eq!(title("Notes", Some("Shopping")), "Shopping - Notes");
        assert_eq!(title("Notes", Some("a\nb")), "a b - Notes");
        let long = title("N", Some(&"x".repeat(1000)));
        assert_eq!(long.chars().count(), MAX_LABEL + 4);
    }

    #[test]
    fn a_png_becomes_an_icon() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&48u32.to_be_bytes());
        png.extend_from_slice(&256u32.to_be_bytes());
        png.extend_from_slice(b"rest");
        let ico = icon_of_png(&png).unwrap();
        assert_eq!(&ico[..8], &[0, 0, 1, 0, 1, 0, 48, 0]);
        assert_eq!(&ico[14..18], &(png.len() as u32).to_le_bytes());
        assert_eq!(&ico[22..], &png[..]);
        png[16..20].copy_from_slice(&257u32.to_be_bytes());
        assert_eq!(icon_of_png(&png), None);
        assert_eq!(icon_of_png(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(icon_of_png(b"GIF89a"), None);
    }

    /// A value that comes while an older one is applied is applied after
    /// it, by the same thread; without one nothing happens.
    #[test]
    fn the_last_value_stays() {
        let l = Latest::default();
        let mut seen = Vec::new();
        l.apply(&1, |v: u32| seen.push(v));
        assert!(seen.is_empty());
        l.put(1, 10);
        l.put(1, 11);
        l.put(2, 20);
        l.apply(&1, |v| {
            seen.push(v);
            if v == 11 {
                l.put(1, 12);
                // Another thread's turn: this one goes on with the value.
                l.apply(&1, |_| panic!("applied twice"));
            }
        });
        assert_eq!(seen, [11, 12]);
        l.apply(&1, |_| panic!("applied again"));
        l.apply(&2, |v| seen.push(v));
        assert_eq!(seen, [11, 12, 20]);
    }
}
