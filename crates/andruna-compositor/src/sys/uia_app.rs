//! UI Automation providers for the app's views (ADR 0269): an element for
//! each node of the window's [`Tree`], below the window's own element
//! (`uia.rs`). They are free-threaded (`ProviderOptions_ServerSideProvider`
//! without `UseComThreading`): UI Automation calls them on its own threads,
//! so a call that waits for the app holds up neither the compositor nor the
//! app. Events are raised on a thread of their own, which lives while a
//! client listens.

#![allow(non_upper_case_globals)] // Windows' UI Automation constants in patterns.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use andruna_ipc::accessibility::{
    Action, EventKind, MAX_SET_TEXT, Node, ROOT_NODE, Request, Update, can, flag,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, E_INVALIDARG, HWND, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_R8, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{BOOL, BSTR, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result};
use windows_core::{IUnknownImpl as _, implement};

use super::uia;
use crate::a11y::describe::{self, Kind};
use crate::a11y::model::Key;
use crate::a11y::text::{self, Unit};
use crate::a11y::{Change, Event, Fault, Tree, Within, changes};
use crate::geom::Rect;

const ELEMENT_NOT_AVAILABLE: HRESULT = HRESULT(0x8004_0201_u32 as i32);
const ELEMENT_NOT_ENABLED: HRESULT = HRESULT(0x8004_0200_u32 as i32);
const TIMED_OUT: HRESULT = HRESULT(0x8013_1505_u32 as i32);
const INVALID_OPERATION: HRESULT = HRESULT(0x8013_1509_u32 as i32);

/// Marks the runtime ids of the app's elements among the window's.
const RUNTIME_ID: i32 = 0x414e;
/// How often the events' thread looks whether anybody still listens.
const LOOK: Duration = Duration::from_secs(5);
/// Up to this many elements above are looked at for a list or a live region.
const ABOVE: usize = 12;

fn registry() -> &'static Mutex<HashMap<isize, Arc<Tree>>> {
    static R: OnceLock<Mutex<HashMap<isize, Arc<Tree>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

fn tree(h: isize) -> Option<Arc<Tree>> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&h)
        .cloned()
}

/// From now on the window `h` answers UI Automation with the app's views;
/// `send` asks the app, whose answers come to [`update`].
pub fn attach(h: isize, send: impl Fn(Request) + Send + 'static) {
    // SAFETY: a lookup by window handle; a gone window gives 0, no thread.
    let owner = unsafe { GetWindowThreadProcessId(hwnd(h), None) };
    let t = Tree::new(send, move || {
        // SAFETY: no preconditions.
        owner != unsafe { GetCurrentThreadId() }
    });
    // Held until the tree is there to be told of the next place.
    let places = contents().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((content, scale)) = places.get(&h) {
        t.set_content(*content, *scale);
    }
    let old = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(h, Arc::new(t));
    drop(places);
    if let Some(old) = old {
        old.close();
    }
}

/// What the app said.
pub fn update(h: isize, u: Update) {
    if let Some(t) = tree(h) {
        t.update(u);
    }
}

fn contents() -> &'static Mutex<HashMap<isize, (Rect, f32)>> {
    static C: OnceLock<Mutex<HashMap<isize, (Rect, f32)>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Where the app's content is in the window's client area.
pub fn set_content(h: isize, content: Rect, scale: f32) {
    contents()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(h, (content, scale));
    if let Some(t) = tree(h) {
        t.set_content(content, scale);
    }
}

/// The window is destroyed.
pub fn remove(h: isize) {
    contents()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&h);
    let t = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&h);
    if let Some(t) = t {
        t.close();
    }
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

fn nothing() -> windows::core::Error {
    windows::core::Error::empty()
}

fn fault(f: Fault) -> windows::core::Error {
    match f {
        Fault::Gone => ELEMENT_NOT_AVAILABLE,
        Fault::Timeout => TIMED_OUT,
    }
    .into()
}

/// The window's tree, for a client that looks at it: the app hears that
/// one listens, and events are raised.
fn looked(h: isize) -> Option<Arc<Tree>> {
    let t = tree(h)?;
    if let Some(events) = t.wake() {
        let raised = t.clone();
        let spawned = std::thread::Builder::new()
            .name("accessibility-events".into())
            .spawn(move || raise_events(h, &raised, &events));
        if let Err(e) = spawned {
            eprintln!("andruna-compositor: no accessibility events: {e}");
            t.sleep();
        }
    }
    Some(t)
}

// What the window's element asks (uia.rs).

/// A client added or removed a handler of `event` on the window.
pub fn advise(h: isize, event: UIA_EVENT_ID, added: bool) {
    // Focus handlers alone are no sign of a reader: programs that follow
    // the focus of the whole desktop have them on every window.
    if event == UIA_AutomationFocusChangedEventId {
        return;
    }
    let t = if added { looked(h) } else { tree(h) };
    if let Some(t) = t {
        t.handler(added);
    }
}

fn element(h: isize, t: &Arc<Tree>, key: Key) -> Element {
    Element {
        hwnd: h,
        tree: t.clone(),
        key,
    }
}

/// The app's windows, the activity's first.
fn windows_of(t: &Tree) -> std::result::Result<Vec<Key>, Fault> {
    Ok(t.windows()?
        .iter()
        .rev()
        .map(|w| (w.id, ROOT_NODE))
        .collect())
}

pub fn first_window(h: isize) -> Option<IRawElementProviderFragment> {
    let t = looked(h)?;
    let k = *windows_of(&t).ok()?.first()?;
    Some(element(h, &t, k).into())
}

pub fn last_window(h: isize) -> Option<IRawElementProviderFragment> {
    let t = looked(h)?;
    let k = *windows_of(&t).ok()?.last()?;
    Some(element(h, &t, k).into())
}

/// The element at a point of the client area.
pub fn at_point(h: isize, x: i32, y: i32) -> Option<IRawElementProviderFragment> {
    let t = looked(h)?;
    let k = t.hit(x, y).ok()??;
    Some(element(h, &t, k).into())
}

/// The element with the app's input focus. Programs that follow the focus
/// of the whole desktop ask every window for it: alone it is no sign of a
/// reader, and until one looks the answer is the window.
pub fn focused(h: isize) -> Option<IRawElementProviderFragment> {
    let t = tree(h).filter(|t| t.awake())?;
    let k = t.focus().ok()??;
    Some(element(h, &t, k).into())
}

/// Fills an element; an array that cannot be filled is freed.
///
/// # Safety
///
/// `a` is an array this caller owns, and `x` what `SafeArrayPutElement`
/// takes for its element type. After an error `a` is gone.
unsafe fn put(a: *mut SAFEARRAY, index: i32, x: *const c_void) -> Result<()> {
    // SAFETY: the caller's contract.
    unsafe {
        SafeArrayPutElement(a, &index, x).inspect_err(|_| {
            let _ = SafeArrayDestroy(a);
        })
    }
}

fn i4_array(v: &[i32]) -> Result<*mut SAFEARRAY> {
    // SAFETY: a new vector of `v.len()` VT_I4 elements, filled in bounds;
    // the caller, UI Automation, takes ownership.
    unsafe {
        let a = SafeArrayCreateVector(VT_I4, 0, v.len() as u32);
        if a.is_null() {
            return Err(nothing());
        }
        for (i, x) in v.iter().enumerate() {
            let index = i as i32;
            put(a, index, (x as *const i32).cast())?;
        }
        Ok(a)
    }
}

fn r8_array(v: &[f64]) -> Result<*mut SAFEARRAY> {
    // SAFETY: as `i4_array`, of VT_R8 elements.
    unsafe {
        let a = SafeArrayCreateVector(VT_R8, 0, v.len() as u32);
        if a.is_null() {
            return Err(nothing());
        }
        for (i, x) in v.iter().enumerate() {
            let index = i as i32;
            put(a, index, (x as *const f64).cast())?;
        }
        Ok(a)
    }
}

fn unknown_array(v: &[IUnknown]) -> Result<*mut SAFEARRAY> {
    // SAFETY: as `i4_array`, of VT_UNKNOWN elements: for those the element
    // is passed as the interface pointer itself, and the array adds a
    // reference of its own.
    unsafe {
        let a = SafeArrayCreateVector(VT_UNKNOWN, 0, v.len() as u32);
        if a.is_null() {
            return Err(nothing());
        }
        for (i, x) in v.iter().enumerate() {
            let index = i as i32;
            put(a, index, x.as_raw())?;
        }
        Ok(a)
    }
}

/// A view of the app.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IInvokeProvider,
    IToggleProvider,
    ISelectionItemProvider,
    IExpandCollapseProvider,
    IValueProvider,
    IRangeValueProvider,
    IScrollProvider,
    IScrollItemProvider,
    ITextProvider
)]
struct Element {
    hwnd: isize,
    tree: Arc<Tree>,
    key: Key,
}

impl Element {
    fn node(&self) -> Result<Arc<Node>> {
        looked(self.hwnd);
        self.tree.node(self.key).map_err(fault)
    }

    fn act(&self, a: Action) -> Result<()> {
        looked(self.hwnd);
        match self.tree.act(self.key, a).map_err(fault)? {
            true => Ok(()),
            false => Err(INVALID_OPERATION.into()),
        }
    }

    /// For what the user does to it: a disabled one refuses.
    fn enabled(&self) -> Result<Arc<Node>> {
        let n = self.node()?;
        if n.flags & flag::ENABLED == 0 {
            return Err(ELEMENT_NOT_ENABLED.into());
        }
        Ok(n)
    }

    fn root(&self) -> bool {
        self.key.1 == ROOT_NODE
    }

    /// Whether its window is a dialog or a popup over the activity's.
    fn over(&self) -> bool {
        self.root()
            && self
                .tree
                .windows()
                .is_ok_and(|w| w.iter().any(|w| w.id == self.key.0 && !w.main))
    }

    /// The first above it that is `f`.
    fn above(&self, f: impl Fn(&Node) -> bool) -> Option<(Key, Arc<Node>)> {
        let _within = Within::call();
        let mut at = self.key;
        for _ in 0..ABOVE {
            at = self.tree.parent(at).ok()??;
            let n = self.tree.node(at).ok()?;
            if f(&n) {
                return Some((at, n));
            }
        }
        None
    }

    /// Its place in its list and the list's length, from 1.
    fn place(&self, n: &Node) -> Option<(i32, i32)> {
        let i = n.item?;
        let (rows, columns) = self.above(|n| n.collection.is_some())?.1.collection?;
        let (at, of) = if columns <= 1 {
            (i.row, rows)
        } else if rows <= 1 {
            (i.column, columns)
        } else {
            return None;
        };
        (at >= 0 && at < of).then_some((at + 1, of))
    }

    fn text(&self) -> Result<Vec<u16>> {
        Ok(describe::value(&*self.node()?).encode_utf16().collect())
    }

    fn range(&self, text: Vec<u16>, start: usize, end: usize) -> ITextRangeProvider {
        TextRange {
            element: element(self.hwnd, &self.tree, self.key),
            text: text.into(),
            at: Mutex::new((start, end)),
        }
        .into()
    }

    fn property(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let _within = Within::call();
        let n = self.node()?;
        let k = describe::kind(&n);
        let has = |f: u32| n.flags & f != 0;
        let s = |v: &str| VARIANT::from(BSTR::from(v));
        let some = |v: &str| {
            if v.is_empty() {
                VARIANT::default()
            } else {
                s(v)
            }
        };
        Ok(match id {
            UIA_ControlTypePropertyId => {
                VARIANT::from(control_type(if self.root() { Kind::Pane } else { k }))
            }
            UIA_LocalizedControlTypePropertyId => some(&n.role),
            UIA_NamePropertyId => s(&self.tree.name(self.key, &n)),
            UIA_HelpTextPropertyId => some(&describe::help(&n, &self.tree.name(self.key, &n))),
            UIA_AutomationIdPropertyId => some(&n.view_id),
            UIA_ClassNamePropertyId => some(&n.class),
            UIA_FrameworkIdPropertyId => s("Android"),
            UIA_ItemStatusPropertyId => some(&n.state),
            UIA_IsEnabledPropertyId => VARIANT::from(has(flag::ENABLED)),
            UIA_IsPasswordPropertyId => VARIANT::from(describe::password(&n)),
            UIA_IsOffscreenPropertyId => VARIANT::from(!has(flag::VISIBLE)),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(describe::focusable(&n)),
            UIA_HasKeyboardFocusPropertyId => {
                VARIANT::from(has(flag::FOCUSED) && in_front(self.hwnd))
            }
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => {
                VARIANT::from(if self.root() {
                    self.over()
                } else {
                    describe::stops(&n)
                })
            }
            UIA_IsDialogPropertyId => VARIANT::from(self.over()),
            UIA_HeadingLevelPropertyId if has(flag::HEADING) => VARIANT::from(HeadingLevel1.0),
            UIA_LiveSettingPropertyId => VARIANT::from(i32::from(n.live)),
            UIA_IsRequiredForFormPropertyId => VARIANT::from(has(flag::REQUIRED)),
            UIA_IsDataValidForFormPropertyId => {
                VARIANT::from(!has(flag::CONTENT_INVALID) && n.error.is_empty())
            }
            UIA_PositionInSetPropertyId => self
                .place(&n)
                .map_or_else(VARIANT::default, |(at, _)| VARIANT::from(at)),
            UIA_SizeOfSetPropertyId => self
                .place(&n)
                .map_or_else(VARIANT::default, |(_, of)| VARIANT::from(of)),
            _ => VARIANT::default(),
        })
    }

    fn bounds(&self) -> Result<UiaRect> {
        let n = self.node()?;
        Ok(on_screen(self.hwnd, self.tree.to_client(n.bounds)))
    }

    /// The scroll action of an amount along one axis; `None` for none.
    fn scroll(
        n: &Node,
        amount: ScrollAmount,
        back: [(u32, Action); 2],
        on: [(u32, Action); 2],
    ) -> Result<Option<Action>> {
        let ways = match amount {
            ScrollAmount_NoAmount => return Ok(None),
            ScrollAmount_LargeDecrement | ScrollAmount_SmallDecrement => back,
            _ => on,
        };
        ways.into_iter()
            .find(|(a, _)| describe::does(n, *a))
            .map(|(_, a)| Some(a))
            .ok_or_else(|| INVALID_OPERATION.into())
    }
}

fn in_front(h: isize) -> bool {
    // SAFETY: no preconditions.
    unsafe { GetForegroundWindow() == hwnd(h) }
}

fn on_screen(h: isize, r: Rect) -> UiaRect {
    let mut p = POINT {
        x: r.left,
        y: r.top,
    };
    // SAFETY: a valid point; a gone window fails.
    if r.width() <= 0 || r.height() <= 0 || !unsafe { ClientToScreen(hwnd(h), &mut p) }.as_bool() {
        return UiaRect::default();
    }
    UiaRect {
        left: f64::from(p.x),
        top: f64::from(p.y),
        width: f64::from(r.width()),
        height: f64::from(r.height()),
    }
}

fn control_type(k: Kind) -> i32 {
    match k {
        Kind::Button => UIA_ButtonControlTypeId,
        Kind::CheckBox => UIA_CheckBoxControlTypeId,
        Kind::ComboBox => UIA_ComboBoxControlTypeId,
        Kind::Document => UIA_DocumentControlTypeId,
        Kind::Edit => UIA_EditControlTypeId,
        Kind::Group => UIA_GroupControlTypeId,
        Kind::Image => UIA_ImageControlTypeId,
        Kind::List => UIA_ListControlTypeId,
        Kind::ListItem => UIA_ListItemControlTypeId,
        Kind::Pane => UIA_PaneControlTypeId,
        Kind::ProgressBar => UIA_ProgressBarControlTypeId,
        Kind::RadioButton => UIA_RadioButtonControlTypeId,
        Kind::Slider => UIA_SliderControlTypeId,
        Kind::Tab => UIA_TabControlTypeId,
        Kind::Text => UIA_TextControlTypeId,
    }
    .0
}

impl IRawElementProviderSimple_Impl for Element_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> Result<IUnknown> {
        let n = self.node()?;
        let k = describe::kind(&n);
        let has = match id {
            UIA_InvokePatternId => describe::invokes(&n),
            UIA_TogglePatternId => describe::toggles(&n),
            UIA_SelectionItemPatternId => describe::selectable(&n),
            UIA_ExpandCollapsePatternId => describe::expands(&n),
            UIA_ValuePatternId => k == Kind::Edit,
            UIA_TextPatternId => k == Kind::Edit && !describe::password(&n),
            UIA_RangeValuePatternId => n.range.is_some(),
            UIA_ScrollPatternId => describe::scrolls(&n),
            UIA_ScrollItemPatternId => describe::does(&n, can::SHOW_ON_SCREEN),
            _ => false,
        };
        if !has {
            return Err(nothing());
        }
        // The object's one identity: UI Automation asks it for the
        // pattern's interface.
        let e: IRawElementProviderSimple = self.to_interface();
        e.cast()
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        self.property(id)
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        Err(nothing())
    }
}

impl IRawElementProviderFragment_Impl for Element_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let _within = Within::call();
        looked(self.hwnd);
        let make = |k: Key| element(self.hwnd, &self.tree, k).into();
        let next = match direction {
            NavigateDirection_Parent => {
                return match self.tree.parent(self.key).map_err(fault)? {
                    Some(p) => Ok(make(p)),
                    None => Ok(uia::root_fragment(self.hwnd)),
                };
            }
            NavigateDirection_FirstChild | NavigateDirection_LastChild => {
                let c = self.tree.children(self.key).map_err(fault)?;
                return if direction == NavigateDirection_FirstChild {
                    self.first_there(c.into_iter())
                } else {
                    self.first_there(c.into_iter().rev())
                };
            }
            NavigateDirection_NextSibling => true,
            NavigateDirection_PreviousSibling => false,
            _ => return Err(nothing()),
        };
        let row = match self.tree.parent(self.key).map_err(fault)? {
            Some(p) => self.tree.children(p),
            None => windows_of(&self.tree),
        }
        .map_err(fault)?;
        let Some(i) = row.iter().position(|k| *k == self.key) else {
            return Err(ELEMENT_NOT_AVAILABLE.into());
        };
        if self.root() && !next && i == 0 {
            // The chrome's buttons come before the app's windows.
            return uia::last_button(self.hwnd).ok_or_else(nothing);
        }
        if next {
            self.first_there(row[i + 1..].iter().copied())
        } else {
            self.first_there(row[..i].iter().rev().copied())
        }
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        i4_array(&[
            UiaAppendRuntimeId as i32,
            RUNTIME_ID,
            self.key.0,
            self.key.1 as i32,
            (self.key.1 >> 32) as i32,
        ])
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        self.bounds()
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        let n = self.enabled()?;
        if n.flags & flag::FOCUSED != 0 {
            return Ok(());
        }
        self.act(Action::Focus)
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(uia::root(self.hwnd))
    }
}

impl Element_Impl {
    /// The first of `keys` whose view is there.
    fn first_there(&self, keys: impl Iterator<Item = Key>) -> Result<IRawElementProviderFragment> {
        for k in keys {
            match self.tree.node(k) {
                Ok(_) => return Ok(element(self.hwnd, &self.tree, k).into()),
                Err(Fault::Gone) => {}
                Err(e) => return Err(fault(e)),
            }
        }
        Err(nothing())
    }
}

impl IInvokeProvider_Impl for Element_Impl {
    fn Invoke(&self) -> Result<()> {
        self.enabled()?;
        self.act(Action::Click)
    }
}

fn toggle_state(n: &Node) -> ToggleState {
    match n.checked {
        1 => ToggleState_On,
        2 => ToggleState_Indeterminate,
        _ => ToggleState_Off,
    }
}

impl IToggleProvider_Impl for Element_Impl {
    fn Toggle(&self) -> Result<()> {
        self.enabled()?;
        self.act(Action::Click)
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        Ok(toggle_state(&*self.node()?))
    }
}

impl ISelectionItemProvider_Impl for Element_Impl {
    fn Select(&self) -> Result<()> {
        let n = self.enabled()?;
        if describe::selected(&n) {
            return Ok(());
        }
        // A tap chooses, for a radio button as for a tab; the select action
        // of a View only draws it as selected.
        let taps = describe::does(&n, can::CLICK) || !describe::does(&n, can::SELECT);
        self.act(if taps { Action::Click } else { Action::Select })
    }

    fn AddToSelection(&self) -> Result<()> {
        self.Select()
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        // Android has no action for it that views share.
        Err(INVALID_OPERATION.into())
    }

    fn IsSelected(&self) -> Result<BOOL> {
        Ok(describe::selected(&*self.node()?).into())
    }

    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        let (k, _) = self
            .above(|n| {
                matches!(describe::kind(n), Kind::List | Kind::Tab)
                    || n.class.ends_with("RadioGroup")
            })
            .ok_or_else(nothing)?;
        Ok(element(self.hwnd, &self.tree, k).into())
    }
}

fn expand_state(n: &Node) -> ExpandCollapseState {
    match describe::expanded(n) {
        1 => ExpandCollapseState_Expanded,
        2 => ExpandCollapseState_PartiallyExpanded,
        _ => ExpandCollapseState_Collapsed,
    }
}

impl IExpandCollapseProvider_Impl for Element_Impl {
    fn Expand(&self) -> Result<()> {
        let n = self.enabled()?;
        if describe::does(&n, can::EXPAND) {
            self.act(Action::Expand)
        } else if describe::expanded(&n) == 1 {
            Ok(())
        } else {
            // A drop-down or a menu opens with a click.
            self.act(Action::Click)
        }
    }

    fn Collapse(&self) -> Result<()> {
        let n = self.enabled()?;
        if describe::does(&n, can::COLLAPSE) {
            self.act(Action::Collapse)
        } else if describe::expanded(&n) == 0 {
            Ok(())
        } else {
            self.act(Action::Click)
        }
    }

    fn ExpandCollapseState(&self) -> Result<ExpandCollapseState> {
        Ok(expand_state(&*self.node()?))
    }
}

impl IValueProvider_Impl for Element_Impl {
    fn SetValue(&self, val: &PCWSTR) -> Result<()> {
        let n = self.enabled()?;
        if !describe::does(&n, can::SET_TEXT) {
            return Err(INVALID_OPERATION.into());
        }
        let text = if val.is_null() {
            String::new()
        } else {
            // SAFETY: UI Automation passes a string that ends with a zero.
            String::from_utf16_lossy(unsafe { val.as_wide() })
        };
        if text.len() > MAX_SET_TEXT {
            return Err(E_INVALIDARG.into());
        }
        self.act(Action::SetText(text))
    }

    fn Value(&self) -> Result<BSTR> {
        let n = self.node()?;
        if describe::password(&n) {
            return Err(E_ACCESSDENIED.into());
        }
        Ok(BSTR::from(describe::value(&n)))
    }

    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok((!describe::does(&*self.node()?, can::SET_TEXT)).into())
    }
}

impl Element {
    fn range_info(&self) -> Result<andruna_ipc::accessibility::Range> {
        self.node()?.range.ok_or_else(|| INVALID_OPERATION.into())
    }
}

impl IRangeValueProvider_Impl for Element_Impl {
    fn SetValue(&self, val: f64) -> Result<()> {
        let n = self.enabled()?;
        if !describe::does(&n, can::SET_PROGRESS) {
            return Err(INVALID_OPERATION.into());
        }
        let r = self.range_info()?;
        if !(f64::from(r.min)..=f64::from(r.max)).contains(&val) {
            return Err(E_INVALIDARG.into());
        }
        self.act(Action::SetProgress(val as f32))
    }

    fn Value(&self) -> Result<f64> {
        Ok(f64::from(self.range_info()?.current))
    }

    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok((!describe::does(&*self.node()?, can::SET_PROGRESS)).into())
    }

    fn Maximum(&self) -> Result<f64> {
        Ok(f64::from(self.range_info()?.max))
    }

    fn Minimum(&self) -> Result<f64> {
        Ok(f64::from(self.range_info()?.min))
    }

    fn LargeChange(&self) -> Result<f64> {
        let r = self.range_info()?;
        // What Android's seek bar moves by for its scroll actions.
        Ok(f64::from(r.max - r.min) / 20.0)
    }

    fn SmallChange(&self) -> Result<f64> {
        self.LargeChange()
    }
}

/// How far along it is: Android does not say, only whether there is more.
fn scrolled(n: &Node, back: u32, on: u32) -> f64 {
    match (describe::does(n, back), describe::does(n, on)) {
        (true, true) => 50.0,
        (true, false) => 100.0,
        _ => 0.0,
    }
}

impl IScrollProvider_Impl for Element_Impl {
    fn Scroll(&self, horizontal: ScrollAmount, vertical: ScrollAmount) -> Result<()> {
        let n = self.enabled()?;
        let sideways = describe::scrolls_sideways(&n);
        // The two that name no side belong to the axis it scrolls along.
        let along = |mine: bool, a: Action| {
            if mine {
                (
                    if a == Action::ScrollForward {
                        can::SCROLL_FORWARD
                    } else {
                        can::SCROLL_BACKWARD
                    },
                    a,
                )
            } else {
                (0, a)
            }
        };
        let h = Element::scroll(
            &n,
            horizontal,
            [
                (can::SCROLL_LEFT, Action::ScrollLeft),
                along(sideways, Action::ScrollBackward),
            ],
            [
                (can::SCROLL_RIGHT, Action::ScrollRight),
                along(sideways, Action::ScrollForward),
            ],
        )?;
        let v = Element::scroll(
            &n,
            vertical,
            [
                (can::SCROLL_UP, Action::ScrollUp),
                along(!sideways, Action::ScrollBackward),
            ],
            [
                (can::SCROLL_DOWN, Action::ScrollDown),
                along(!sideways, Action::ScrollForward),
            ],
        )?;
        for a in [h, v].into_iter().flatten() {
            self.act(a)?;
        }
        Ok(())
    }

    fn SetScrollPercent(&self, _horizontal: f64, _vertical: f64) -> Result<()> {
        Err(INVALID_OPERATION.into())
    }

    fn HorizontalScrollPercent(&self) -> Result<f64> {
        let n = self.node()?;
        Ok(if describe::scrolls_sideways(&n) {
            scrolled(
                &n,
                can::SCROLL_LEFT | can::SCROLL_BACKWARD,
                can::SCROLL_RIGHT | can::SCROLL_FORWARD,
            )
        } else {
            UIA_ScrollPatternNoScroll
        })
    }

    fn VerticalScrollPercent(&self) -> Result<f64> {
        let n = self.node()?;
        Ok(if describe::scrolls_sideways(&n) {
            UIA_ScrollPatternNoScroll
        } else {
            scrolled(
                &n,
                can::SCROLL_UP | can::SCROLL_BACKWARD,
                can::SCROLL_DOWN | can::SCROLL_FORWARD,
            )
        })
    }

    fn HorizontalViewSize(&self) -> Result<f64> {
        Ok(100.0)
    }

    fn VerticalViewSize(&self) -> Result<f64> {
        Ok(100.0)
    }

    fn HorizontallyScrollable(&self) -> Result<BOOL> {
        Ok(describe::scrolls_sideways(&*self.node()?).into())
    }

    fn VerticallyScrollable(&self) -> Result<BOOL> {
        let n = self.node()?;
        Ok((describe::scrolls(&n) && !describe::scrolls_sideways(&n)).into())
    }
}

impl IScrollItemProvider_Impl for Element_Impl {
    fn ScrollIntoView(&self) -> Result<()> {
        // The view answers false when it was in view already.
        looked(self.hwnd);
        self.tree
            .act(self.key, Action::ShowOnScreen)
            .map(|_| ())
            .map_err(fault)
    }
}

impl ITextProvider_Impl for Element_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let n = self.node()?;
        let t = self.text()?;
        let at = |v: i32| usize::try_from(v).unwrap_or(0).min(t.len());
        let (a, b) = (at(n.selection_start), at(n.selection_end));
        let r = self.range(t.clone(), a.min(b), a.max(b));
        unknown_array(&[r.cast()?])
    }

    fn GetVisibleRanges(&self) -> Result<*mut SAFEARRAY> {
        unknown_array(&[self.DocumentRange()?.cast()?])
    }

    fn RangeFromChild(&self, _child: Ref<IRawElementProviderSimple>) -> Result<ITextRangeProvider> {
        // The text holds no elements.
        Err(E_INVALIDARG.into())
    }

    fn RangeFromPoint(&self, _point: &UiaPoint) -> Result<ITextRangeProvider> {
        // Where each character is drawn is not known here.
        Ok(self.range(self.text()?, 0, 0))
    }

    fn DocumentRange(&self) -> Result<ITextRangeProvider> {
        let t = self.text()?;
        let end = t.len();
        Ok(self.range(t, 0, end))
    }

    fn SupportedTextSelection(&self) -> Result<SupportedTextSelection> {
        Ok(SupportedTextSelection_Single)
    }
}

/// Part of an editor's text, as it was when the range was made.
#[implement(ITextRangeProvider)]
struct TextRange {
    element: Element,
    text: Arc<[u16]>,
    at: Mutex<(usize, usize)>,
}

fn unit(u: TextUnit) -> Unit {
    match u {
        TextUnit_Character => Unit::Character,
        TextUnit_Word => Unit::Word,
        TextUnit_Line | TextUnit_Paragraph => Unit::Line,
        _ => Unit::Document,
    }
}

fn other_range(r: &Ref<ITextRangeProvider>) -> Result<(Key, (usize, usize))> {
    let r = r.ok()?.cast_object::<TextRange>()?;
    Ok((r.element.key, r.ends()))
}

impl TextRange {
    fn ends(&self) -> (usize, usize) {
        *self.at.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, at: (usize, usize)) {
        *self.at.lock().unwrap_or_else(|e| e.into_inner()) = at;
    }

    fn with(&self, at: (usize, usize)) -> ITextRangeProvider {
        TextRange {
            element: element(self.element.hwnd, &self.element.tree, self.element.key),
            text: self.text.clone(),
            at: Mutex::new(at),
        }
        .into()
    }

    /// Moves one end; the other goes with it when they cross.
    fn put(&self, end: TextPatternRangeEndpoint, i: usize) {
        let (a, b) = self.ends();
        let i = i.min(self.text.len());
        self.set(if end == TextPatternRangeEndpoint_Start {
            (i, b.max(i))
        } else {
            (a.min(i), i)
        });
    }
}

fn end_of(at: (usize, usize), e: TextPatternRangeEndpoint) -> usize {
    if e == TextPatternRangeEndpoint_Start {
        at.0
    } else {
        at.1
    }
}

impl ITextRangeProvider_Impl for TextRange_Impl {
    fn Clone(&self) -> Result<ITextRangeProvider> {
        Ok(self.with(self.ends()))
    }

    fn Compare(&self, range: Ref<ITextRangeProvider>) -> Result<BOOL> {
        let (k, at) = other_range(&range)?;
        Ok((k == self.element.key && at == self.ends()).into())
    }

    fn CompareEndpoints(
        &self,
        endpoint: TextPatternRangeEndpoint,
        target: Ref<ITextRangeProvider>,
        target_endpoint: TextPatternRangeEndpoint,
    ) -> Result<i32> {
        let (_, at) = other_range(&target)?;
        let d = end_of(self.ends(), endpoint) as i64 - end_of(at, target_endpoint) as i64;
        Ok(d.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
    }

    fn ExpandToEnclosingUnit(&self, u: TextUnit) -> Result<()> {
        let u = unit(u);
        let start = text::start_of(&self.text, self.ends().0, u);
        self.set((start, text::next(&self.text, start, u)));
        Ok(())
    }

    fn FindAttribute(
        &self,
        _attribute: UIA_TEXTATTRIBUTE_ID,
        _val: &VARIANT,
        _backward: BOOL,
    ) -> Result<ITextRangeProvider> {
        Err(nothing())
    }

    fn FindText(
        &self,
        find: &BSTR,
        backward: BOOL,
        ignore_case: BOOL,
    ) -> Result<ITextRangeProvider> {
        let (a, b) = self.ends();
        let fold = |c: u16| {
            if !ignore_case.as_bool() {
                return c;
            }
            let mut l = char::from_u32(u32::from(c))
                .unwrap_or('\0')
                .to_lowercase()
                .map(|c| c as u32);
            match (l.next(), l.next()) {
                (Some(x @ 1..=0xFFFF), None) => x as u16,
                _ => c,
            }
        };
        let find: Vec<u16> = find.iter().map(|c| fold(*c)).collect();
        if find.is_empty() {
            return Err(E_INVALIDARG.into());
        }
        let hay: Vec<u16> = self.text[a..b].iter().map(|c| fold(*c)).collect();
        let mut hits = hay.windows(find.len());
        let same = |w: &[u16]| *w == find[..];
        let i = if backward.as_bool() {
            hits.rposition(same)
        } else {
            hits.position(same)
        }
        .ok_or_else(nothing)?;
        Ok(self.with((a + i, a + i + find.len())))
    }

    fn GetAttributeValue(&self, _attribute: UIA_TEXTATTRIBUTE_ID) -> Result<VARIANT> {
        // SAFETY: gives a reference to UI Automation's own object.
        Ok(VARIANT::from(unsafe { UiaGetReservedNotSupportedValue()? }))
    }

    fn GetBoundingRectangles(&self) -> Result<*mut SAFEARRAY> {
        let (a, b) = self.ends();
        if a == b {
            return r8_array(&[]);
        }
        // The editor's: where each character is drawn is not known here.
        let r = self.element.bounds()?;
        r8_array(&[r.left, r.top, r.width, r.height])
    }

    fn GetEnclosingElement(&self) -> Result<IRawElementProviderSimple> {
        Ok(element(self.element.hwnd, &self.element.tree, self.element.key).into())
    }

    fn GetText(&self, max: i32) -> Result<BSTR> {
        let (a, b) = self.ends();
        let b = usize::try_from(max).map_or(b, |m| b.min(a + m));
        Ok(BSTR::from_wide(&self.text[a..b]))
    }

    fn Move(&self, u: TextUnit, count: i32) -> Result<i32> {
        let (at, moved) = text::move_range(&self.text, self.ends(), unit(u), count);
        self.set(at);
        Ok(moved)
    }

    fn MoveEndpointByUnit(
        &self,
        endpoint: TextPatternRangeEndpoint,
        u: TextUnit,
        count: i32,
    ) -> Result<i32> {
        let (i, moved) = text::walk(&self.text, end_of(self.ends(), endpoint), unit(u), count);
        self.put(endpoint, i);
        Ok(moved)
    }

    fn MoveEndpointByRange(
        &self,
        endpoint: TextPatternRangeEndpoint,
        target: Ref<ITextRangeProvider>,
        target_endpoint: TextPatternRangeEndpoint,
    ) -> Result<()> {
        let (_, at) = other_range(&target)?;
        self.put(endpoint, end_of(at, target_endpoint));
        Ok(())
    }

    fn Select(&self) -> Result<()> {
        let (a, b) = self.ends();
        self.element.act(Action::SetSelection {
            start: a as i32,
            end: b as i32,
        })
    }

    fn AddToSelection(&self) -> Result<()> {
        Err(INVALID_OPERATION.into())
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        Err(INVALID_OPERATION.into())
    }

    fn ScrollIntoView(&self, _align_to_top: BOOL) -> Result<()> {
        self.element
            .tree
            .act(self.element.key, Action::ShowOnScreen)
            .map(|_| ())
            .map_err(fault)
    }

    fn GetChildren(&self) -> Result<*mut SAFEARRAY> {
        unknown_array(&[])
    }
}

// ---------------------------------------------------------------------------
// Events.

fn clients_listen() -> bool {
    // SAFETY: no preconditions.
    unsafe { UiaClientsAreListening() }.as_bool()
}

/// The events' thread of a window: raises what the app says happened, until
/// nobody listened for a while or the window is gone.
fn raise_events(h: isize, t: &Arc<Tree>, events: &Receiver<Event>) {
    // Who asked for the focus before was told the window.
    if in_front(h)
        && let Ok(Some(k)) = t.focus()
    {
        tell(&simple(h, t, k), UIA_AutomationFocusChangedEventId);
    }
    loop {
        match events.recv_timeout(LOOK) {
            Ok(e) if clients_listen() => raise(h, t, e),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if t.rest(clients_listen()) {
            return;
        }
    }
}

fn simple(h: isize, t: &Arc<Tree>, k: Key) -> IRawElementProviderSimple {
    element(h, t, k).into()
}

fn tell(p: &IRawElementProviderSimple, event: UIA_EVENT_ID) {
    // SAFETY: a live provider; nobody to tell is no error of ours.
    let _ = unsafe { UiaRaiseAutomationEvent(p, event) };
}

fn structure(p: &IRawElementProviderSimple) {
    // SAFETY: a live provider; this kind of change names no child.
    let _ = unsafe {
        UiaRaiseStructureChangedEvent(
            p,
            StructureChangeType_ChildrenInvalidated,
            std::ptr::null_mut(),
            0,
        )
    };
}

fn raise(h: isize, t: &Arc<Tree>, e: Event) {
    match e.kind {
        EventKind::Announcement => {
            if e.text.trim().is_empty() {
                return;
            }
            let root = uia::root_simple(h);
            // SAFETY: a live provider and two strings.
            let _ = unsafe {
                UiaRaiseNotificationEvent(
                    &root,
                    NotificationKind_Other,
                    NotificationProcessing_All,
                    &BSTR::from(&e.text[..]),
                    &BSTR::from("AndrunaAnnouncement"),
                )
            };
        }
        EventKind::Windows => {
            structure(&uia::root_simple(h));
            // A dialog that opened has the focus, or gave it back.
            if in_front(h)
                && let Ok(Some(k)) = t.focus()
            {
                tell(&simple(h, t, k), UIA_AutomationFocusChangedEventId);
            }
        }
        EventKind::Focused => {
            if let Some(k) = e.key.filter(|_| in_front(h)) {
                tell(&simple(h, t, k), UIA_AutomationFocusChangedEventId);
            }
        }
        EventKind::Text => {
            // Unless it was told with the value that changed.
            if !compare(h, t, &e)
                && let Some(k) = e.key
            {
                tell(&simple(h, t, k), UIA_Text_TextChangedEventId);
            }
        }
        EventKind::Selection => {
            if let Some(k) = e.key {
                tell(&simple(h, t, k), UIA_Text_TextSelectionChangedEventId);
            }
        }
        EventKind::Selected => {
            compare(h, t, &e);
            if let Some(k) = e.key {
                tell(&simple(h, t, k), UIA_SelectionItem_ElementSelectedEventId);
            }
        }
        EventKind::Clicked | EventKind::Content | EventKind::Scrolled => {
            compare(h, t, &e);
        }
    }
}

/// Raises what differs from what clients were told before; whether the
/// text of the event's own node was among it.
fn compare(h: isize, t: &Arc<Tree>, e: &Event) -> bool {
    let mut text = false;
    let before = e.key.map_or_else(Vec::new, |k| t.told_below(k));
    if before.is_empty() {
        // Nobody read that part: only that something is there now.
        if let Some(k) = e.key {
            structure(&simple(h, t, (k.0, ROOT_NODE)));
        }
        return false;
    }
    let mut live: Vec<Key> = Vec::new();
    for (i, (k, old)) in before.iter().enumerate() {
        // Asking for the first one brings those below it too.
        let new = if i == 0 { t.node(*k).ok() } else { t.known(*k) };
        let Some(new) = new else { continue };
        let changed = changes(old, &new);
        if changed.is_empty() {
            continue;
        }
        t.set_told(*k, new.clone());
        let p = simple(h, t, *k);
        for c in &changed {
            property_changed(&p, t, *k, *c, old, &new);
        }
        // Android tells of a text that changed only in the field that has
        // the focus; of the others it says that something changed.
        if changed.contains(&Change::Value) {
            tell(&p, UIA_Text_TextChangedEventId);
            text |= e.key == Some(*k);
        }
        if changed
            .iter()
            .any(|c| matches!(c, Change::Name | Change::Children | Change::Status))
        {
            let mut at = Some(*k);
            for _ in 0..ABOVE {
                let Some(k) = at else { break };
                if t.known(k).is_some_and(|n| n.live != 0) {
                    if !live.contains(&k) {
                        live.push(k);
                    }
                    break;
                }
                at = t.parent(k).ok().flatten();
            }
        }
    }
    for k in live {
        tell(&simple(h, t, k), UIA_LiveRegionChangedEventId);
    }
    text
}

fn property_changed(
    p: &IRawElementProviderSimple,
    t: &Tree,
    k: Key,
    c: Change,
    old: &Node,
    new: &Node,
) {
    let s = |v: &str| VARIANT::from(BSTR::from(v));
    let enabled = |n: &Node| VARIANT::from(n.flags & flag::ENABLED != 0);
    let current = |n: &Node| VARIANT::from(f64::from(n.range.map_or(0.0, |r| r.current)));
    let (id, a, b) = match c {
        Change::Children => return structure(p),
        // A password's text is told to nobody.
        Change::Value if describe::password(new) => return,
        Change::Name => (
            UIA_NamePropertyId,
            s(describe::own_name(old)),
            s(&t.name(k, new)),
        ),
        Change::Value => (
            UIA_ValueValuePropertyId,
            s(describe::value(old)),
            s(describe::value(new)),
        ),
        Change::Toggle => (
            UIA_ToggleToggleStatePropertyId,
            VARIANT::from(toggle_state(old).0),
            VARIANT::from(toggle_state(new).0),
        ),
        Change::Selected => (
            UIA_SelectionItemIsSelectedPropertyId,
            VARIANT::from(describe::selected(old)),
            VARIANT::from(describe::selected(new)),
        ),
        Change::Expanded => (
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
            VARIANT::from(expand_state(old).0),
            VARIANT::from(expand_state(new).0),
        ),
        Change::Range => (UIA_RangeValueValuePropertyId, current(old), current(new)),
        Change::Enabled => (UIA_IsEnabledPropertyId, enabled(old), enabled(new)),
        Change::Status => (UIA_ItemStatusPropertyId, s(&old.state), s(&new.state)),
    };
    // SAFETY: a live provider and two values that live through the call.
    let _ = unsafe { UiaRaiseAutomationPropertyChangedEvent(p, id, &a, &b) };
}
