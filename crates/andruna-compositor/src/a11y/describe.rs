//! What an Android node is to Windows' UI Automation: its control type,
//! its name and what can be done with it. Pure functions of what the node
//! says; class names are what Android asks views to give for their role
//! (`AccessibilityNodeInfo.setClassName`), Compose's roles included.

use andruna_ipc::accessibility::{Node, can, flag};

/// UI Automation's control types that are used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Button,
    CheckBox,
    ComboBox,
    Document,
    Edit,
    Group,
    Image,
    List,
    ListItem,
    Pane,
    ProgressBar,
    RadioButton,
    Slider,
    Tab,
    Text,
}

fn is(n: &Node, f: u32) -> bool {
    n.flags & f != 0
}

pub fn does(n: &Node, a: u32) -> bool {
    n.actions & a != 0
}

/// The class's own name, without its package.
fn class(n: &Node) -> &str {
    n.class.rsplit(['.', '$']).next().unwrap_or("")
}

pub fn kind(n: &Node) -> Kind {
    let c = class(n);
    if is(n, flag::EDITABLE) || c.ends_with("EditText") {
        return Kind::Edit;
    }
    match c {
        "CheckBox" | "CheckedTextView" => return Kind::CheckBox,
        "RadioButton" => return Kind::RadioButton,
        "Spinner" => return Kind::ComboBox,
        "SeekBar" | "RatingBar" => return Kind::Slider,
        "ProgressBar" => return Kind::ProgressBar,
        "WebView" => return Kind::Document,
        "TabWidget" => return Kind::Tab,
        "Button" | "ImageButton" | "Switch" | "ToggleButton" => return Kind::Button,
        _ => {}
    }
    if is(n, flag::CHECKABLE) {
        return Kind::CheckBox;
    }
    if n.range.is_some() {
        return if does(n, can::SET_PROGRESS) {
            Kind::Slider
        } else {
            Kind::ProgressBar
        };
    }
    if n.item.is_some() {
        return Kind::ListItem;
    }
    if n.collection.is_some()
        || matches!(
            c,
            "ListView" | "GridView" | "RecyclerView" | "ExpandableListView"
        )
    {
        return Kind::List;
    }
    if is(n, flag::CLICKABLE) || does(n, can::CLICK) {
        return Kind::Button;
    }
    match c {
        "ImageView" => Kind::Image,
        "TextView" => Kind::Text,
        _ if scrolls(n) => Kind::Pane,
        _ if !n.text.is_empty() => Kind::Text,
        _ => Kind::Group,
    }
}

const SCROLLS: u32 = can::SCROLL_FORWARD
    | can::SCROLL_BACKWARD
    | can::SCROLL_UP
    | can::SCROLL_DOWN
    | can::SCROLL_LEFT
    | can::SCROLL_RIGHT;

pub fn scrolls(n: &Node) -> bool {
    // A slider's forward and backward change its value.
    n.range.is_none() && (is(n, flag::SCROLLABLE) || does(n, SCROLLS))
}

/// Whether it scrolls sideways; the rest scroll up and down.
pub fn scrolls_sideways(n: &Node) -> bool {
    scrolls(n)
        && (does(n, can::SCROLL_LEFT | can::SCROLL_RIGHT)
            || class(n).starts_with("Horizontal")
            || class(n).ends_with("Pager"))
        && !does(n, can::SCROLL_UP | can::SCROLL_DOWN)
}

pub fn password(n: &Node) -> bool {
    is(n, flag::PASSWORD)
}

/// The text an editor holds: not its hint, which Android gives as the text
/// of an empty one.
pub fn value(n: &Node) -> &str {
    if is(n, flag::SHOWING_HINT) {
        ""
    } else {
        &n.text
    }
}

/// A switch, a check box or a toggle button; a radio button is selected.
pub fn toggles(n: &Node) -> bool {
    is(n, flag::CHECKABLE) && kind(n) != Kind::RadioButton
}

/// One of several to choose from. That it takes the select action says
/// nothing: every View does.
pub fn selectable(n: &Node) -> bool {
    kind(n) == Kind::RadioButton
        || is(n, flag::SELECTED)
        || (n.item.is_some() && !is(n, flag::CHECKABLE))
}

pub fn selected(n: &Node) -> bool {
    if kind(n) == Kind::RadioButton {
        n.checked == 1
    } else {
        is(n, flag::SELECTED)
    }
}

pub fn expands(n: &Node) -> bool {
    n.expanded != 0
        || does(n, can::EXPAND | can::COLLAPSE)
        || is(n, flag::OPENS_POPUP)
        || kind(n) == Kind::ComboBox
}

/// 0 collapsed, 1 expanded, 2 partly.
pub fn expanded(n: &Node) -> u8 {
    match n.expanded {
        1 => 0,
        2 => 2,
        3 => 1,
        // Without a state: what it can do says it.
        _ if does(n, can::COLLAPSE) && !does(n, can::EXPAND) => 1,
        _ => 0,
    }
}

pub fn invokes(n: &Node) -> bool {
    (does(n, can::CLICK) || is(n, flag::CLICKABLE)) && !toggles(n) && kind(n) != Kind::RadioButton
}

pub fn focusable(n: &Node) -> bool {
    is(n, flag::FOCUSABLE)
}

/// Whether a reader stops at it. The rest (layouts around other views) is
/// only in the raw view of the tree.
pub fn stops(n: &Node) -> bool {
    !matches!(kind(n), Kind::Group | Kind::Pane)
        || scrolls(n)
        || is(
            n,
            flag::SCREEN_READER_FOCUSABLE | flag::HEADING | flag::FOCUSABLE,
        )
        || expands(n)
        || !own_name(n).is_empty()
        || !n.text.is_empty()
}

/// Whether what is below it names it when it has no name of its own, as
/// Android's screen reader reads a row or a card in one piece.
pub fn named_by_children(n: &Node) -> bool {
    is(n, flag::SCREEN_READER_FOCUSABLE)
        || matches!(
            kind(n),
            Kind::Button | Kind::CheckBox | Kind::RadioButton | Kind::ListItem | Kind::ComboBox
        )
}

/// The name the node itself says; an editor's text is its value.
pub fn own_name(n: &Node) -> &str {
    let text = if kind(n) == Kind::Edit { "" } else { &n.text };
    [&n.description[..], text, &n.pane_title]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
}

/// The name when neither the node nor its label nor its children say one.
pub fn last_name(n: &Node) -> &str {
    [&n.hint[..], &n.tooltip]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
}

/// What else there is to say: an error, a hint or a tooltip that is not
/// the name already.
pub fn help(n: &Node, name: &str) -> String {
    let mut v: Vec<&str> = Vec::new();
    for s in [&n.error, &n.hint, &n.tooltip] {
        let s = s.trim();
        if !s.is_empty() && s != name && !v.contains(&s) {
            v.push(s);
        }
    }
    v.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(class: &str, flags: u32, actions: u32) -> Node {
        Node {
            class: class.into(),
            flags,
            actions,
            ..Node::default()
        }
    }

    #[test]
    fn a_class_is_a_role() {
        for (class, flags, actions, k) in [
            (
                "android.widget.Button",
                flag::CLICKABLE,
                can::CLICK,
                Kind::Button,
            ),
            (
                "android.widget.Switch",
                flag::CHECKABLE,
                can::CLICK,
                Kind::Button,
            ),
            (
                "android.widget.CheckBox",
                flag::CHECKABLE,
                can::CLICK,
                Kind::CheckBox,
            ),
            (
                "android.widget.RadioButton",
                flag::CHECKABLE,
                can::CLICK,
                Kind::RadioButton,
            ),
            ("android.widget.EditText", 0, 0, Kind::Edit),
            ("org.example.Field", flag::EDITABLE, 0, Kind::Edit),
            ("android.widget.TextView", 0, 0, Kind::Text),
            (
                "android.widget.TextView",
                flag::CLICKABLE,
                can::CLICK,
                Kind::Button,
            ),
            ("android.widget.ImageView", 0, 0, Kind::Image),
            ("android.view.View", 0, 0, Kind::Group),
            ("android.view.View", flag::CHECKABLE, 0, Kind::CheckBox),
            ("android.widget.ScrollView", flag::SCROLLABLE, 0, Kind::Pane),
            ("android.webkit.WebView", 0, 0, Kind::Document),
            (
                "androidx.recyclerview.widget.RecyclerView",
                0,
                0,
                Kind::List,
            ),
            ("", 0, 0, Kind::Group),
        ] {
            assert_eq!(kind(&node(class, flags, actions)), k, "{class}");
        }
    }

    #[test]
    fn what_can_be_done() {
        let switch = node(
            "android.widget.Switch",
            flag::CHECKABLE | flag::CLICKABLE,
            can::CLICK,
        );
        assert!(toggles(&switch) && !invokes(&switch) && !selectable(&switch));
        let mut radio = node("android.widget.RadioButton", flag::CHECKABLE, can::CLICK);
        assert!(selectable(&radio) && !toggles(&radio) && !invokes(&radio) && !selected(&radio));
        radio.checked = 1;
        assert!(selected(&radio));
        let button = node("android.widget.Button", flag::CLICKABLE, can::CLICK);
        assert!(invokes(&button) && !toggles(&button) && !expands(&button));
        let mut more = node("android.view.View", 0, can::EXPAND);
        assert!(expands(&more) && expanded(&more) == 0);
        more.actions = can::COLLAPSE;
        assert_eq!(expanded(&more), 1);
        let row = node("android.widget.HorizontalScrollView", flag::SCROLLABLE, 0);
        assert!(scrolls_sideways(&row));
        let mut slider = node("android.widget.SeekBar", 0, can::SCROLL_FORWARD);
        slider.range = Some(Default::default());
        assert!(!scrolls(&slider));
    }

    #[test]
    fn an_editor_is_named_by_its_hint_and_not_by_its_text() {
        let mut e = node(
            "android.widget.EditText",
            flag::EDITABLE | flag::SHOWING_HINT,
            0,
        );
        e.text = "Your name".into();
        e.hint = "Your name".into();
        assert_eq!(
            (own_name(&e), last_name(&e), value(&e)),
            ("", "Your name", "")
        );
        assert_eq!(help(&e, "Your name"), "");
        e.flags = flag::EDITABLE;
        e.text = "Dana".into();
        e.error = "Too short".into();
        assert_eq!((own_name(&e), value(&e)), ("", "Dana"));
        assert_eq!(help(&e, "Your name"), "Too short");
        assert_eq!(help(&e, ""), "Too short\nYour name");
    }

    #[test]
    fn a_reader_stops_at_what_says_or_does_something() {
        let layout = node("android.widget.FrameLayout", 0, 0);
        assert!(!stops(&layout));
        let mut titled = layout.clone();
        titled.pane_title = "Details".into();
        assert!(stops(&titled));
        assert!(stops(&node("android.view.View", flag::HEADING, 0)));
        assert!(stops(&node("android.widget.TextView", 0, 0)));
        assert!(named_by_children(&node(
            "x.Row",
            flag::CLICKABLE,
            can::CLICK
        )));
        assert!(!named_by_children(&layout));
    }
}
