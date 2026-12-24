//! The accessibility tree of an app's windows between the process that owns
//! them and the system server's `accessibility` service (ADR 0269).
//!
//! The app's process answers Windows' UI Automation. What it needs of the
//! app's views it asks as a [`Request`]: over the window channel to sysd
//! ([`crate::window::FromApp::Accessibility`]), which passes it to the
//! system server ([`crate::broker::Notice::Accessibility`]). The service
//! asks the app's windows as Android's accessibility manager does and
//! answers with [`Update`]s the other way
//! ([`crate::broker::Call::AccessibilityUpdate`],
//! [`crate::window::ToApp::Accessibility`]).
//!
//! ```text
//! u8 op
//! ... fields of the op
//! ```
//!
//! Integers are little-endian; strings a `u32` byte length and UTF-8; lists
//! a `u32` count and the items; options a `u8` flag and the value.
//!
//! | op | request | fields |
//! | --- | --- | --- |
//! | 1 | Listen | bool on |
//! | 2 | Windows | u32 seq |
//! | 3 | Nodes | u32 seq, i32 window, i64 node |
//! | 4 | Focus | u32 seq |
//! | 5 | Act | u32 seq, i32 window, i64 node, u8 action, its value |
//!
//! | op | update | fields |
//! | --- | --- | --- |
//! | 0x81 | Windows | u32 seq, list of windows, top first |
//! | 0x82 | Nodes | u32 seq, i32 window, list of nodes, the asked one first |
//! | 0x83 | Focus | u32 seq, i32 window, list of nodes, the focused one first |
//! | 0x84 | Acted | u32 seq, bool done |
//! | 0x85 | Event | u8 kind, i32 window, i64 node, str text |
//!
//! Both ends check what they decode: the requests come from an app's
//! process, and what the updates say of the views was written by the app.
//! What the views show is the app's: `Debug` of a node shows only the
//! lengths of its texts.

use std::fmt;

use crate::broker::DecodeError;

/// The most UTF-8 bytes in one text of a node or an event.
pub const MAX_TEXT: usize = 24 * 1024;
/// The most bytes in one text a client sets.
pub const MAX_SET_TEXT: usize = 64 * 1024;
/// The most children of a node that are told.
pub const MAX_CHILDREN: usize = 1000;
/// The most nodes in one update (Android prefetches 50 with the asked one).
pub const MAX_NODES: usize = 64;
/// The most windows of a process that are told.
pub const MAX_WINDOWS: usize = 64;
/// The longest encoded [`Request`].
pub const MAX_REQUEST: usize = MAX_SET_TEXT + 64;
/// The longest encoded [`Update`].
pub const MAX_UPDATE: usize = 512 * 1024;

/// [`Request::Nodes`]'s node for a window's root
/// (`AccessibilityNodeInfo.ROOT_NODE_ID`).
pub const ROOT_NODE: i64 = ((-1_i64) << 32) | 0x7FFF_FFFE;

/// [`Node::flags`].
pub mod flag {
    pub const CHECKABLE: u32 = 1;
    pub const FOCUSABLE: u32 = 1 << 1;
    pub const FOCUSED: u32 = 1 << 2;
    pub const SELECTED: u32 = 1 << 3;
    pub const CLICKABLE: u32 = 1 << 4;
    pub const LONG_CLICKABLE: u32 = 1 << 5;
    pub const ENABLED: u32 = 1 << 6;
    pub const PASSWORD: u32 = 1 << 7;
    pub const SCROLLABLE: u32 = 1 << 8;
    pub const VISIBLE: u32 = 1 << 9;
    pub const EDITABLE: u32 = 1 << 10;
    pub const OPENS_POPUP: u32 = 1 << 11;
    pub const MULTI_LINE: u32 = 1 << 12;
    pub const CONTENT_INVALID: u32 = 1 << 13;
    pub const SCREEN_READER_FOCUSABLE: u32 = 1 << 14;
    pub const SHOWING_HINT: u32 = 1 << 15;
    pub const HEADING: u32 = 1 << 16;
    pub const TEXT_SELECTABLE: u32 = 1 << 17;
    pub const REQUIRED: u32 = 1 << 18;
    pub const DISMISSABLE: u32 = 1 << 19;
    /// All of them; other bits are refused.
    pub const ALL: u32 = (1 << 20) - 1;
}

/// [`Node::actions`]: what the node says it does.
pub mod can {
    pub const CLICK: u32 = 1;
    pub const FOCUS: u32 = 1 << 1;
    pub const SCROLL_FORWARD: u32 = 1 << 2;
    pub const SCROLL_BACKWARD: u32 = 1 << 3;
    pub const SCROLL_UP: u32 = 1 << 4;
    pub const SCROLL_DOWN: u32 = 1 << 5;
    pub const SCROLL_LEFT: u32 = 1 << 6;
    pub const SCROLL_RIGHT: u32 = 1 << 7;
    pub const SET_TEXT: u32 = 1 << 8;
    pub const SET_SELECTION: u32 = 1 << 9;
    pub const EXPAND: u32 = 1 << 10;
    pub const COLLAPSE: u32 = 1 << 11;
    pub const SELECT: u32 = 1 << 12;
    pub const SHOW_ON_SCREEN: u32 = 1 << 13;
    pub const SET_PROGRESS: u32 = 1 << 14;
    pub const DISMISS: u32 = 1 << 15;
    pub const ALL: u32 = (1 << 16) - 1;
}

/// Something a client does to a node.
#[derive(Clone, PartialEq)]
pub enum Action {
    Click,
    Focus,
    ScrollForward,
    ScrollBackward,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
    Expand,
    Collapse,
    Select,
    ShowOnScreen,
    SetText(String),
    /// In UTF-16 units.
    SetSelection {
        start: i32,
        end: i32,
    },
    SetProgress(f32),
}

impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SetText(t) => write!(f, "SetText(<{} bytes>)", t.len()),
            Self::SetSelection { start, end } => write!(f, "SetSelection({start}..{end})"),
            Self::SetProgress(v) => write!(f, "SetProgress({v})"),
            _ => write!(f, "Action({})", self.code()),
        }
    }
}

impl Action {
    fn code(&self) -> u8 {
        match self {
            Self::Click => 1,
            Self::Focus => 2,
            Self::ScrollForward => 3,
            Self::ScrollBackward => 4,
            Self::ScrollUp => 5,
            Self::ScrollDown => 6,
            Self::ScrollLeft => 7,
            Self::ScrollRight => 8,
            Self::Expand => 9,
            Self::Collapse => 10,
            Self::Select => 11,
            Self::ShowOnScreen => 12,
            Self::SetText(_) => 13,
            Self::SetSelection { .. } => 14,
            Self::SetProgress(_) => 15,
        }
    }
}

/// From the process that owns the windows.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Whether a UI Automation client listens to this process's windows:
    /// accessibility is on for the app while one does.
    Listen { on: bool },
    /// The app's shown windows.
    Windows { seq: u32 },
    /// A node with some of what is below it.
    Nodes { seq: u32, window: i32, node: i64 },
    /// The focused window and its node with the input focus.
    Focus { seq: u32 },
    Act {
        seq: u32,
        window: i32,
        node: i64,
        action: Action,
    },
}

/// A rectangle in the app's pixels, relative to its task window's content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// One of the app's windows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Window {
    /// The accessibility window id.
    pub id: i32,
    pub title: String,
    pub bounds: Bounds,
    /// The activity's window, not a dialog or a popup over it.
    pub main: bool,
    /// Nothing below it can be reached while it shows.
    pub modal: bool,
    /// It has Android's window focus.
    pub focused: bool,
}

/// `AccessibilityNodeInfo.RangeInfo`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Range {
    pub min: f32,
    pub max: f32,
    pub current: f32,
}

/// `AccessibilityNodeInfo.CollectionItemInfo`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub row: i32,
    pub row_span: i32,
    pub column: i32,
    pub column_span: i32,
}

/// What an `AccessibilityNodeInfo` says.
#[derive(Clone, Default, PartialEq)]
pub struct Node {
    pub id: i64,
    pub parent: i64,
    pub children: Vec<i64>,
    pub bounds: Bounds,
    /// [`flag`].
    pub flags: u32,
    /// [`can`].
    pub actions: u32,
    /// `getChecked`: 0 no, 1 yes, 2 partly.
    pub checked: u8,
    /// `getExpandedState`: 0 not told, 1 collapsed, 2 partly, 3 full.
    pub expanded: u8,
    /// `getLiveRegion`: 0 none, 1 polite, 2 assertive.
    pub live: u8,
    pub class: String,
    pub text: String,
    pub description: String,
    pub state: String,
    pub hint: String,
    pub error: String,
    pub pane_title: String,
    pub tooltip: String,
    pub view_id: String,
    /// The app's own word for the node's role.
    pub role: String,
    /// The node that labels it, or 0.
    pub labeled_by: i64,
    /// The selection in the text, in UTF-16 units; -1 for none.
    pub selection_start: i32,
    pub selection_end: i32,
    pub range: Option<Range>,
    /// Rows and columns of a collection; -1 when the app does not know.
    pub collection: Option<(i32, i32)>,
    pub item: Option<Item>,
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("id", &format_args!("{:#x}", self.id))
            .field("class", &self.class)
            .field("children", &self.children.len())
            .field("bounds", &self.bounds)
            .field("flags", &format_args!("{:#x}", self.flags))
            .field("actions", &format_args!("{:#x}", self.actions))
            .field("text", &format_args!("<{} bytes>", self.text.len()))
            .field(
                "description",
                &format_args!("<{} bytes>", self.description.len()),
            )
            .finish_non_exhaustive()
    }
}

/// What an [`Update::Event`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// The node has the input focus now.
    Focused,
    /// The node, or what is below it, changed.
    Content,
    /// The node's text changed.
    Text,
    /// The selection or the cursor in the node's text moved.
    Selection,
    /// The node scrolled.
    Scrolled,
    /// The node was selected.
    Selected,
    /// Windows came, went or changed.
    Windows,
    /// The app asks to say `text`.
    Announcement,
    /// The node was clicked.
    Clicked,
}

impl EventKind {
    fn code(self) -> u8 {
        match self {
            Self::Focused => 1,
            Self::Content => 2,
            Self::Text => 3,
            Self::Selection => 4,
            Self::Scrolled => 5,
            Self::Selected => 6,
            Self::Windows => 7,
            Self::Announcement => 8,
            Self::Clicked => 9,
        }
    }

    fn from_code(c: u8) -> Result<Self, DecodeError> {
        Ok(match c {
            1 => Self::Focused,
            2 => Self::Content,
            3 => Self::Text,
            4 => Self::Selection,
            5 => Self::Scrolled,
            6 => Self::Selected,
            7 => Self::Windows,
            8 => Self::Announcement,
            9 => Self::Clicked,
            _ => return Err(DecodeError::UnknownKind(u16::from(c))),
        })
    }
}

/// From the `accessibility` service.
#[derive(Clone, PartialEq)]
pub enum Update {
    /// The answer to [`Request::Windows`], top first.
    Windows { seq: u32, windows: Vec<Window> },
    /// The answer to [`Request::Nodes`]: empty when the node is gone.
    Nodes {
        seq: u32,
        window: i32,
        nodes: Vec<Node>,
    },
    /// The answer to [`Request::Focus`]: `window` -1 when no window has the
    /// focus, no nodes when nothing in it has.
    Focus {
        seq: u32,
        window: i32,
        nodes: Vec<Node>,
    },
    /// The answer to [`Request::Act`].
    Acted { seq: u32, done: bool },
    Event {
        kind: EventKind,
        window: i32,
        node: i64,
        text: String,
    },
}

impl fmt::Debug for Update {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Windows { seq, windows } => write!(f, "Windows({seq}, {})", windows.len()),
            Self::Nodes { seq, window, nodes } => {
                write!(f, "Nodes({seq}, window {window}, {})", nodes.len())
            }
            Self::Focus { seq, window, nodes } => {
                write!(f, "Focus({seq}, window {window}, {})", nodes.len())
            }
            Self::Acted { seq, done } => write!(f, "Acted({seq}, {done})"),
            Self::Event {
                kind,
                window,
                node,
                text,
            } => write!(
                f,
                "Event({kind:?}, window {window}, node {node:#x}, <{} bytes>)",
                text.len()
            ),
        }
    }
}

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend(v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend(v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend(s.as_bytes());
    }
    fn bounds(&mut self, b: &Bounds) {
        for v in [b.left, b.top, b.right, b.bottom] {
            self.i32(v);
        }
    }
    fn node(&mut self, n: &Node) {
        self.i64(n.id);
        self.i64(n.parent);
        self.u32(n.children.len() as u32);
        for c in &n.children {
            self.i64(*c);
        }
        self.bounds(&n.bounds);
        self.u32(n.flags);
        self.u32(n.actions);
        self.u8(n.checked);
        self.u8(n.expanded);
        self.u8(n.live);
        for s in [
            &n.class,
            &n.text,
            &n.description,
            &n.state,
            &n.hint,
            &n.error,
            &n.pane_title,
            &n.tooltip,
            &n.view_id,
            &n.role,
        ] {
            self.str(s);
        }
        self.i64(n.labeled_by);
        self.i32(n.selection_start);
        self.i32(n.selection_end);
        match &n.range {
            Some(r) => {
                self.u8(1);
                self.f32(r.min);
                self.f32(r.max);
                self.f32(r.current);
            }
            None => self.u8(0),
        }
        match n.collection {
            Some((rows, columns)) => {
                self.u8(1);
                self.i32(rows);
                self.i32(columns);
            }
            None => self.u8(0),
        }
        match &n.item {
            Some(i) => {
                self.u8(1);
                for v in [i.row, i.row_span, i.column, i.column_span] {
                    self.i32(v);
                }
            }
            None => self.u8(0),
        }
    }
    fn nodes(&mut self, nodes: &[Node]) {
        self.u32(nodes.len() as u32);
        for n in nodes {
            self.node(n);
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
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(DecodeError::UnknownKind(u16::from(v))),
        }
    }
    fn u32(&mut self) -> Result<u32, DecodeError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> Result<i64, DecodeError> {
        let lo = u64::from(self.u32()?);
        Ok((lo | u64::from(self.u32()?) << 32) as i64)
    }
    /// A number; the app's infinities and NaN are 0.
    fn f32(&mut self) -> Result<f32, DecodeError> {
        let v = f32::from_bits(self.u32()?);
        Ok(if v.is_finite() { v } else { 0.0 })
    }
    fn str(&mut self, max: usize) -> Result<String, DecodeError> {
        let n = self.u32()? as usize;
        if n > max {
            return Err(DecodeError::Truncated);
        }
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| DecodeError::InvalidUtf8)
    }
    /// A list's count: at most `max`, and items of at least `item` bytes
    /// are there.
    fn count(&mut self, max: usize, item: usize) -> Result<usize, DecodeError> {
        let n = self.u32()? as usize;
        if n > max || n > self.0.len() / item {
            return Err(DecodeError::Truncated);
        }
        Ok(n)
    }
    fn bounds(&mut self) -> Result<Bounds, DecodeError> {
        Ok(Bounds {
            left: self.i32()?,
            top: self.i32()?,
            right: self.i32()?,
            bottom: self.i32()?,
        })
    }
    fn bits(&mut self, all: u32) -> Result<u32, DecodeError> {
        let v = self.u32()?;
        if v & !all != 0 {
            return Err(DecodeError::UnknownKind((v >> 16) as u16));
        }
        Ok(v)
    }
    fn node(&mut self) -> Result<Node, DecodeError> {
        let id = self.i64()?;
        let parent = self.i64()?;
        let n = self.count(MAX_CHILDREN, 8)?;
        let children = (0..n).map(|_| self.i64()).collect::<Result<_, _>>()?;
        Ok(Node {
            id,
            parent,
            children,
            bounds: self.bounds()?,
            flags: self.bits(flag::ALL)?,
            actions: self.bits(can::ALL)?,
            checked: self.u8()?,
            expanded: self.u8()?,
            live: self.u8()?,
            class: self.str(MAX_TEXT)?,
            text: self.str(MAX_TEXT)?,
            description: self.str(MAX_TEXT)?,
            state: self.str(MAX_TEXT)?,
            hint: self.str(MAX_TEXT)?,
            error: self.str(MAX_TEXT)?,
            pane_title: self.str(MAX_TEXT)?,
            tooltip: self.str(MAX_TEXT)?,
            view_id: self.str(MAX_TEXT)?,
            role: self.str(MAX_TEXT)?,
            labeled_by: self.i64()?,
            selection_start: self.i32()?,
            selection_end: self.i32()?,
            range: if self.bool()? {
                Some(Range {
                    min: self.f32()?,
                    max: self.f32()?,
                    current: self.f32()?,
                })
            } else {
                None
            },
            collection: if self.bool()? {
                Some((self.i32()?, self.i32()?))
            } else {
                None
            },
            item: if self.bool()? {
                Some(Item {
                    row: self.i32()?,
                    row_span: self.i32()?,
                    column: self.i32()?,
                    column_span: self.i32()?,
                })
            } else {
                None
            },
        })
    }
    fn nodes(&mut self) -> Result<Vec<Node>, DecodeError> {
        // A node without children and texts.
        let n = self.count(MAX_NODES, 100)?;
        (0..n).map(|_| self.node()).collect()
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
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match self {
            Self::Listen { on } => {
                w.u8(1);
                w.u8(u8::from(*on));
            }
            Self::Windows { seq } => {
                w.u8(2);
                w.u32(*seq);
            }
            Self::Nodes { seq, window, node } => {
                w.u8(3);
                w.u32(*seq);
                w.i32(*window);
                w.i64(*node);
            }
            Self::Focus { seq } => {
                w.u8(4);
                w.u32(*seq);
            }
            Self::Act {
                seq,
                window,
                node,
                action,
            } => {
                w.u8(5);
                w.u32(*seq);
                w.i32(*window);
                w.i64(*node);
                w.u8(action.code());
                match action {
                    Action::SetText(t) => w.str(t),
                    Action::SetSelection { start, end } => {
                        w.i32(*start);
                        w.i32(*end);
                    }
                    Action::SetProgress(v) => w.f32(*v),
                    _ => {}
                }
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            1 => Self::Listen { on: r.bool()? },
            2 => Self::Windows { seq: r.u32()? },
            3 => Self::Nodes {
                seq: r.u32()?,
                window: r.i32()?,
                node: r.i64()?,
            },
            4 => Self::Focus { seq: r.u32()? },
            5 => Self::Act {
                seq: r.u32()?,
                window: r.i32()?,
                node: r.i64()?,
                action: match r.u8()? {
                    1 => Action::Click,
                    2 => Action::Focus,
                    3 => Action::ScrollForward,
                    4 => Action::ScrollBackward,
                    5 => Action::ScrollUp,
                    6 => Action::ScrollDown,
                    7 => Action::ScrollLeft,
                    8 => Action::ScrollRight,
                    9 => Action::Expand,
                    10 => Action::Collapse,
                    11 => Action::Select,
                    12 => Action::ShowOnScreen,
                    13 => Action::SetText(r.str(MAX_SET_TEXT)?),
                    14 => Action::SetSelection {
                        start: r.i32()?,
                        end: r.i32()?,
                    },
                    15 => Action::SetProgress(r.f32()?),
                    k => return Err(DecodeError::UnknownKind(u16::from(k))),
                },
            },
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(v)
    }
}

impl Update {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match self {
            Self::Windows { seq, windows } => {
                w.u8(0x81);
                w.u32(*seq);
                w.u32(windows.len() as u32);
                for x in windows {
                    w.i32(x.id);
                    w.str(&x.title);
                    w.bounds(&x.bounds);
                    w.u8(u8::from(x.main));
                    w.u8(u8::from(x.modal));
                    w.u8(u8::from(x.focused));
                }
            }
            Self::Nodes { seq, window, nodes } => {
                w.u8(0x82);
                w.u32(*seq);
                w.i32(*window);
                w.nodes(nodes);
            }
            Self::Focus { seq, window, nodes } => {
                w.u8(0x83);
                w.u32(*seq);
                w.i32(*window);
                w.nodes(nodes);
            }
            Self::Acted { seq, done } => {
                w.u8(0x84);
                w.u32(*seq);
                w.u8(u8::from(*done));
            }
            Self::Event {
                kind,
                window,
                node,
                text,
            } => {
                w.u8(0x85);
                w.u8(kind.code());
                w.i32(*window);
                w.i64(*node);
                w.str(text);
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> Result<Self, DecodeError> {
        let mut r = R(b);
        let v = match r.u8()? {
            0x81 => {
                let seq = r.u32()?;
                let n = r.count(MAX_WINDOWS, 27)?;
                let windows = (0..n)
                    .map(|_| {
                        Ok(Window {
                            id: r.i32()?,
                            title: r.str(MAX_TEXT)?,
                            bounds: r.bounds()?,
                            main: r.bool()?,
                            modal: r.bool()?,
                            focused: r.bool()?,
                        })
                    })
                    .collect::<Result<_, DecodeError>>()?;
                Self::Windows { seq, windows }
            }
            0x82 => Self::Nodes {
                seq: r.u32()?,
                window: r.i32()?,
                nodes: r.nodes()?,
            },
            0x83 => Self::Focus {
                seq: r.u32()?,
                window: r.i32()?,
                nodes: r.nodes()?,
            },
            0x84 => Self::Acted {
                seq: r.u32()?,
                done: r.bool()?,
            },
            0x85 => Self::Event {
                kind: EventKind::from_code(r.u8()?)?,
                window: r.i32()?,
                node: r.i64()?,
                text: r.str(MAX_TEXT)?,
            },
            k => return Err(DecodeError::UnknownKind(u16::from(k))),
        };
        r.end()?;
        Ok(v)
    }

    /// The request this answers.
    pub fn seq(&self) -> Option<u32> {
        match self {
            Self::Windows { seq, .. }
            | Self::Nodes { seq, .. }
            | Self::Focus { seq, .. }
            | Self::Acted { seq, .. } => Some(*seq),
            Self::Event { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_views_show_never_shows_in_debug() {
        let n = Node {
            text: "made-up words".into(),
            description: "made-up words".into(),
            ..Node::default()
        };
        let shown = [
            format!("{n:?}"),
            format!(
                "{:?}",
                Update::Event {
                    kind: EventKind::Announcement,
                    window: 1,
                    node: 2,
                    text: "made-up words".into()
                }
            ),
            format!("{:?}", Action::SetText("made-up words".into())),
        ];
        for s in shown {
            assert!(!s.contains("made-up"), "{s}");
        }
    }

    #[test]
    fn bad_bytes_are_refused() {
        let u = Update::Nodes {
            seq: 1,
            window: 2,
            nodes: vec![
                Node {
                    children: vec![5, 6],
                    range: Some(Range::default()),
                    ..Node::default()
                },
                Node::default(),
            ],
        };
        let b = u.encode();
        assert_eq!(Update::decode(&b), Ok(u));
        for n in 0..b.len() {
            assert!(Update::decode(&b[..n]).is_err(), "{n} bytes");
        }
        let mut long = b.clone();
        long.push(0);
        assert_eq!(Update::decode(&long), Err(DecodeError::TrailingBytes));
        // A count nothing backs.
        let mut huge = b.clone();
        huge[9..13].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Update::decode(&huge), Err(DecodeError::Truncated));
        for bad in [&[][..], &[9], &[1, 2], &[5, 0, 0, 0, 0]] {
            assert!(Request::decode(bad).is_err(), "{bad:?}");
        }
        let too_long = Request::Act {
            seq: 1,
            window: 1,
            node: 1,
            action: Action::SetText("x".repeat(MAX_SET_TEXT + 1)),
        };
        assert!(Request::decode(&too_long.encode()).is_err());
    }

    #[test]
    fn numbers_that_are_none_become_zero() {
        let n = Node {
            range: Some(Range {
                min: f32::NAN,
                max: f32::INFINITY,
                current: 3.0,
            }),
            ..Node::default()
        };
        let u = Update::Nodes {
            seq: 1,
            window: 1,
            nodes: vec![n],
        };
        let Ok(Update::Nodes { nodes, .. }) = Update::decode(&u.encode()) else {
            panic!("not decoded");
        };
        assert_eq!(
            nodes[0].range,
            Some(Range {
                min: 0.0,
                max: 0.0,
                current: 3.0
            })
        );
    }
}
