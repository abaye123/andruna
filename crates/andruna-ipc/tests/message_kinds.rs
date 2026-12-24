//! No two messages of a channel have the same kind. Branches that each add
//! one take the same free number, and merging them shows no conflict.

use std::collections::HashMap;

/// The constants of the source's `mod kind`.
fn kinds(source: &str) -> Vec<(&str, u16)> {
    source
        .lines()
        .skip_while(|l| !l.contains("mod kind {"))
        .take_while(|l| !l.starts_with('}'))
        .filter_map(|l| {
            let (name, value) = l
                .trim()
                .strip_prefix("pub const ")?
                .split_once(": u16 = ")?;
            let value = value.split(';').next()?.trim_start_matches("0x");
            Some((name, u16::from_str_radix(value, 16).expect(name)))
        })
        .collect()
}

fn distinct(source: &str, at_least: usize) {
    let all = kinds(source);
    assert!(all.len() >= at_least, "{} kinds found", all.len());
    let mut seen = HashMap::new();
    for (name, value) in all {
        if let Some(other) = seen.insert(value, name) {
            panic!("{other} and {name} are both {value:#06x}");
        }
    }
}

#[test]
fn window_kinds_are_distinct() {
    distinct(include_str!("../src/window.rs"), 40);
}

#[test]
fn broker_kinds_are_distinct() {
    distinct(include_str!("../src/broker.rs"), 100);
}
