//! Moving in a text by UI Automation's units, in UTF-16 units as both
//! Android's selections and Windows count. A line is a paragraph: where
//! the app wraps its lines is not known here.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Character,
    Word,
    /// To the end of the paragraph.
    Line,
    Document,
}

/// Part of the character before it: the second half of a pair, a joined
/// mark (Hebrew points, combining accents, variation selectors).
fn joins(t: &[u16], i: usize) -> bool {
    match t[i] {
        0xDC00..=0xDFFF => i > 0 && (0xD800..0xDC00).contains(&t[i - 1]),
        0x0300..=0x036F
        | 0x0591..=0x05BD
        | 0x05BF
        | 0x05C1
        | 0x05C2
        | 0x05C4
        | 0x05C5
        | 0x05C7
        | 0x064B..=0x065F
        | 0x200D
        | 0xFE00..=0xFE0F => i > 0,
        _ => i > 0 && t[i - 1] == 0x200D,
    }
}

fn space(c: u16) -> bool {
    char::from_u32(u32::from(c)).is_some_and(char::is_whitespace)
}

/// Whether a unit starts at `i`; one starts at 0 and one ends at the end.
fn starts(t: &[u16], i: usize, unit: Unit) -> bool {
    if i == 0 || i >= t.len() {
        return true;
    }
    match unit {
        Unit::Character => !joins(t, i),
        Unit::Word => (space(t[i - 1]) && !space(t[i])) || t[i - 1] == 0x0A,
        Unit::Line => t[i - 1] == 0x0A,
        Unit::Document => false,
    }
}

/// The start of the unit at `i`.
pub fn start_of(t: &[u16], i: usize, unit: Unit) -> usize {
    let mut i = i.min(t.len());
    if i == t.len() && i > 0 {
        // The end of the text belongs to its last unit, unless that one
        // ended with a new line.
        if unit != Unit::Document && t[i - 1] == 0x0A {
            return i;
        }
        i -= 1;
    }
    while !starts(t, i, unit) {
        i -= 1;
    }
    i
}

/// The next place after `i` where a unit starts, or the end.
pub fn next(t: &[u16], i: usize, unit: Unit) -> usize {
    let mut i = (i + 1).min(t.len());
    while !starts(t, i, unit) {
        i += 1;
    }
    i
}

/// The last place before `i` where a unit starts.
pub fn previous(t: &[u16], i: usize, unit: Unit) -> usize {
    let mut i = i.min(t.len()).saturating_sub(1);
    while !starts(t, i, unit) {
        i -= 1;
    }
    i
}

/// Moves `i` by `count` units: where it is then, and how many it moved.
pub fn walk(t: &[u16], mut i: usize, unit: Unit, count: i32) -> (usize, i32) {
    let mut moved = 0;
    while moved != count {
        let j = if count > 0 {
            next(t, i, unit)
        } else {
            previous(t, i, unit)
        };
        if j == i {
            break;
        }
        i = j;
        moved += count.signum();
    }
    (i, moved)
}

/// Moves a range as `ITextRangeProvider::Move` does: a range becomes the
/// unit it lands on, an insertion point stays one.
pub fn move_range(
    t: &[u16],
    range: (usize, usize),
    unit: Unit,
    count: i32,
) -> ((usize, usize), i32) {
    if range.0 == range.1 {
        let (i, moved) = walk(t, range.0, unit, count);
        return ((i, i), moved);
    }
    let start = start_of(t, range.0, unit);
    let (mut i, mut moved) = walk(t, start, unit, count);
    if i == t.len() && i > 0 && moved > 0 {
        // No unit starts at the end: the last one is the farthest.
        let last = start_of(t, i, unit);
        if last < i {
            i = last;
            moved -= 1;
        }
    }
    ((i, next(t, i, unit)), moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn units(s: &str, unit: Unit) -> Vec<String> {
        let t = t(s);
        let mut out = Vec::new();
        let mut i = 0;
        while i < t.len() {
            let j = next(&t, i, unit);
            out.push(String::from_utf16(&t[i..j]).unwrap());
            i = j;
        }
        out
    }

    #[test]
    fn a_text_is_cut_into_units() {
        assert_eq!(
            units("a\u{1F600}b", Unit::Character),
            ["a", "\u{1F600}", "b"]
        );
        assert_eq!(
            units("\u{5E9}\u{5B8}\u{5DC}", Unit::Character),
            ["\u{5E9}\u{5B8}", "\u{5DC}"]
        );
        assert_eq!(
            units("one  two\nsix", Unit::Word),
            ["one  ", "two\n", "six"]
        );
        assert_eq!(
            units("one two\n\nsix", Unit::Line),
            ["one two\n", "\n", "six"]
        );
        assert_eq!(units("one two\nsix", Unit::Document), ["one two\nsix"]);
        assert_eq!(units("", Unit::Word), Vec::<String>::new());
    }

    #[test]
    fn a_place_belongs_to_a_unit() {
        let x = t("one two\nsix");
        assert_eq!(start_of(&x, 5, Unit::Word), 4);
        assert_eq!(start_of(&x, 11, Unit::Word), 8);
        assert_eq!(start_of(&x, 99, Unit::Line), 8);
        assert_eq!(start_of(&x, 11, Unit::Document), 0);
        let y = t("one\n");
        assert_eq!(start_of(&y, 4, Unit::Line), 4, "an empty last line");
        assert_eq!(start_of(&[], 3, Unit::Word), 0);
    }

    #[test]
    fn ranges_move_and_stop_at_the_ends() {
        let x = t("one two six");
        assert_eq!(move_range(&x, (0, 3), Unit::Word, 1), ((4, 8), 1));
        assert_eq!(move_range(&x, (0, 3), Unit::Word, 9), ((8, 11), 2));
        assert_eq!(move_range(&x, (8, 11), Unit::Word, -9), ((0, 4), -2));
        assert_eq!(move_range(&x, (5, 5), Unit::Character, -2), ((3, 3), -2));
        assert_eq!(move_range(&x, (0, 11), Unit::Document, 1), ((0, 11), 0));
        assert_eq!(move_range(&[], (0, 0), Unit::Word, 5), ((0, 0), 0));
        assert_eq!(walk(&x, 0, Unit::Character, 3), (3, 3));
        assert_eq!(walk(&x, 2, Unit::Character, -5), (0, -2));
    }
}
