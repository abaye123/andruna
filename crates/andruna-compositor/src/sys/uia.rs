//! UI Automation for the window chrome's buttons (ADR 0145): the back
//! buttons of the title bar and the bottom bar and the location indicator
//! are UI Automation buttons with a name, a help text (their tooltip) and
//! the Invoke pattern, children of the task window's element, as Windows'
//! own caption buttons are. Screen readers, voice access and test tools
//! find and press them.
//!
//! The window answers `WM_GETOBJECT` for `UiaRootObjectId` with a root
//! provider over its own window element (`UiaHostProviderFromHwnd`): the
//! window's name, its child windows (an app's WebViews) and the rest come
//! from Windows; the root adds the buttons as fragments. An Invoke is
//! posted to the window ([`WM_APP_INVOKE`], the button's
//! [`Button::index`]), so it runs on the compositor thread as a click does.

#![allow(non_upper_case_globals)] // Windows' UI Automation constants in patterns.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{BSTR, HRESULT, IUnknown, Interface, Result};
use windows_core::{IUnknownImpl as _, implement};

use super::uia_app;
use super::win::{Hwnd, Msg};
use crate::chrome::{Button, ChromeText};
use crate::geom::Rect;

/// Posted to a task window when UI Automation invokes a button; `wparam`
/// is the button's [`Button::index`].
pub const WM_APP_INVOKE: u32 = 0x8000 + 7;

/// `UIA_E_ELEMENTNOTAVAILABLE`: the element is gone.
const UIA_E_ELEMENT_NOT_AVAILABLE: i32 = 0x8004_0201_u32 as i32;

/// What UI Automation sees of a window's chrome.
#[derive(Clone, Debug, Default)]
struct Chrome {
    /// In client coordinates.
    buttons: Vec<(Button, Rect)>,
    text: ChromeText,
}

type Shared = Arc<Mutex<Chrome>>;

fn registry() -> &'static Mutex<HashMap<isize, Shared>> {
    static R: std::sync::OnceLock<Mutex<HashMap<isize, Shared>>> = std::sync::OnceLock::new();
    R.get_or_init(Default::default)
}

fn shared(hwnd: isize) -> Shared {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(hwnd)
        .or_default()
        .clone()
}

/// Updates what UI Automation sees of `hwnd`'s chrome.
pub fn set(hwnd: Hwnd, buttons: &[(Button, Rect)], text: &ChromeText) {
    let s = shared(hwnd.0);
    let mut c = s.lock().unwrap_or_else(|e| e.into_inner());
    if c.buttons != buttons || c.text != *text {
        c.buttons = buttons.to_vec();
        c.text = text.clone();
    }
}

/// Forgets a destroyed window's chrome.
pub fn remove(hwnd: Hwnd) {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&hwnd.0);
    uia_app::remove(hwnd.0);
}

/// The button with a [`Button::index`].
pub fn button_of_index(i: usize) -> Option<Button> {
    [
        Button::CaptionBack,
        Button::BarBack,
        Button::Location,
        Button::Report,
        Button::Fit,
    ]
    .into_iter()
    .find(|b| b.index() as usize == i)
}

/// Answers `WM_GETOBJECT` for UI Automation's root object.
pub fn get_object(m: Msg) -> Option<isize> {
    if m.lparam as i32 != UiaRootObjectId {
        return None;
    }
    let root: IRawElementProviderSimple = Root { hwnd: m.hwnd.0 }.into();
    // SAFETY: the window's own message with its arguments and a live
    // provider.
    let r = unsafe {
        UiaReturnRawElementProvider(
            HWND(m.hwnd.0 as *mut c_void),
            WPARAM(m.wparam),
            LPARAM(m.lparam),
            &root,
        )
    };
    Some(r.0)
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

fn not_found() -> windows::core::Error {
    windows::core::Error::empty()
}

/// The buttons of a window now.
fn buttons(h: isize) -> Vec<(Button, Rect)> {
    shared(h)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .buttons
        .clone()
}

fn button_provider(h: isize, b: Button) -> IRawElementProviderFragment {
    ButtonElement { hwnd: h, button: b }.into()
}

pub(super) fn root(h: isize) -> IRawElementProviderFragmentRoot {
    Root { hwnd: h }.into()
}

pub(super) fn root_simple(h: isize) -> IRawElementProviderSimple {
    Root { hwnd: h }.into()
}

/// The last of the chrome's buttons, the element before the app's.
pub(super) fn last_button(h: isize) -> Option<IRawElementProviderFragment> {
    buttons(h).last().map(|(b, _)| button_provider(h, *b))
}

pub(super) fn root_fragment(h: isize) -> IRawElementProviderFragment {
    Root { hwnd: h }.into()
}

/// The window's element: Windows' own, with the chrome's buttons and the
/// app's windows ([`uia_app`]) as children. UI Automation calls it on its
/// own threads, never on the compositor's: a look at the app's views waits
/// for the app.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IRawElementProviderAdviseEvents
)]
struct Root {
    hwnd: isize,
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, _id: UIA_PATTERN_ID) -> Result<IUnknown> {
        Err(not_found())
    }

    fn GetPropertyValue(&self, _id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        // Everything from the window's own element.
        Ok(VARIANT::default())
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        // SAFETY: a lookup by window handle; a gone window fails.
        unsafe { UiaHostProviderFromHwnd(hwnd(self.hwnd)) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let b = buttons(self.hwnd);
        let button = |b: &(Button, Rect)| button_provider(self.hwnd, b.0);
        match direction {
            NavigateDirection_FirstChild => b
                .first()
                .map(button)
                .or_else(|| uia_app::first_window(self.hwnd)),
            NavigateDirection_LastChild => {
                uia_app::last_window(self.hwnd).or_else(|| b.last().map(button))
            }
            _ => None,
        }
        .ok_or_else(not_found)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        // A hosted root: UI Automation uses the window's.
        Ok(std::ptr::null_mut())
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        // The window's own.
        Ok(UiaRect::default())
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let mut p = POINT {
            x: x as i32,
            y: y as i32,
        };
        // SAFETY: a valid point; a gone window fails.
        let ok = unsafe { ScreenToClient(hwnd(self.hwnd), &mut p) }.as_bool();
        let hit = ok
            .then(|| {
                buttons(self.hwnd)
                    .into_iter()
                    .find(|(_, r)| r.contains(p.x, p.y))
            })
            .flatten();
        Ok(match hit {
            Some((b, _)) => button_provider(self.hwnd, b),
            None => ok
                .then(|| uia_app::at_point(self.hwnd, p.x, p.y))
                .flatten()
                .unwrap_or_else(|| self.to_interface()),
        })
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        // The buttons never take the keyboard focus (ADR 0145).
        uia_app::focused(self.hwnd).ok_or_else(not_found)
    }
}

impl IRawElementProviderAdviseEvents_Impl for Root_Impl {
    fn AdviseEventAdded(&self, event: UIA_EVENT_ID, _properties: *const SAFEARRAY) -> Result<()> {
        uia_app::advise(self.hwnd, event, true);
        Ok(())
    }

    fn AdviseEventRemoved(&self, event: UIA_EVENT_ID, _properties: *const SAFEARRAY) -> Result<()> {
        uia_app::advise(self.hwnd, event, false);
        Ok(())
    }
}

/// One of the chrome's buttons.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IInvokeProvider
)]
struct ButtonElement {
    hwnd: isize,
    button: Button,
}

impl ButtonElement_Impl {
    fn rect(&self) -> Option<Rect> {
        buttons(self.hwnd)
            .into_iter()
            .find(|(b, _)| *b == self.button)
            .map(|(_, r)| r)
    }
}

impl IRawElementProviderSimple_Impl for ButtonElement_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> Result<IUnknown> {
        if id == UIA_InvokePatternId {
            let i: IInvokeProvider = self.to_interface();
            return i.cast();
        }
        Err(not_found())
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let text = shared(self.hwnd)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .text
            .clone();
        let s = |v: &str| VARIANT::from(BSTR::from(v));
        Ok(match id {
            UIA_ControlTypePropertyId => VARIANT::from(UIA_ButtonControlTypeId.0),
            UIA_NamePropertyId => s(text.name(self.button)),
            UIA_HelpTextPropertyId => s(text.tip(self.button)),
            UIA_AutomationIdPropertyId => s(self.button.automation_id()),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(false),
            UIA_IsEnabledPropertyId => VARIANT::from(true),
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        Err(not_found())
    }
}

impl IRawElementProviderFragment_Impl for ButtonElement_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        if direction == NavigateDirection_Parent {
            return Ok(root_fragment(self.hwnd));
        }
        let b = buttons(self.hwnd);
        let i = b
            .iter()
            .position(|(x, _)| *x == self.button)
            .ok_or_else(not_found)?;
        let j = match direction {
            NavigateDirection_NextSibling => i.checked_add(1),
            NavigateDirection_PreviousSibling => i.checked_sub(1),
            _ => None,
        };
        j.and_then(|j| b.get(j))
            .map(|(x, _)| button_provider(self.hwnd, *x))
            .or_else(|| {
                (direction == NavigateDirection_NextSibling)
                    .then(|| uia_app::first_window(self.hwnd))
                    .flatten()
            })
            .ok_or_else(not_found)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let ids = [UiaAppendRuntimeId as i32, self.button.index()];
        // SAFETY: a new vector of two VT_I4 elements, filled in bounds;
        // UI Automation takes ownership.
        unsafe {
            let a = SafeArrayCreateVector(VT_I4, 0, ids.len() as u32);
            if a.is_null() {
                return Err(not_found());
            }
            for (i, v) in ids.iter().enumerate() {
                let index = i as i32;
                SafeArrayPutElement(a, &index, v as *const i32 as *const c_void)?;
            }
            Ok(a)
        }
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let Some(r) = self.rect() else {
            return Ok(UiaRect::default());
        };
        let mut p = POINT {
            x: r.left,
            y: r.top,
        };
        // SAFETY: a valid point; a gone window fails.
        if !unsafe { ClientToScreen(hwnd(self.hwnd), &mut p) }.as_bool() {
            return Ok(UiaRect::default());
        }
        Ok(UiaRect {
            left: p.x as f64,
            top: p.y as f64,
            width: r.width() as f64,
            height: r.height() as f64,
        })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(Root { hwnd: self.hwnd }.into())
    }
}

/// A chrome button as a UI Automation client finds it (tests, and what a
/// screen reader reads).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundButton {
    pub name: String,
    pub help: String,
    pub control_type: i32,
    pub focusable: bool,
    /// Screen coordinates.
    pub rect: Rect,
}

/// Runs `f` with a UI Automation client and the element of `hwnd`'s child
/// whose `AutomationId` is `id`, through UI Automation's client API (as a
/// screen reader would find it).
fn with_child<T>(
    hwnd: Hwnd,
    id: &str,
    f: impl FnOnce(&IUIAutomationElement) -> Result<T>,
) -> Option<T> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    };
    // SAFETY: COM calls with valid arguments; a second initialization of
    // the thread only counts again.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let a: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let root = a.ElementFromHandle(self::hwnd(hwnd.0)).ok()?;
        let cond = a
            .CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(BSTR::from(id)))
            .ok()?;
        let e = root.FindFirst(TreeScope_Children, &cond).ok()?;
        f(&e).ok()
    }
}

/// The chrome button `id` (an [`Button::automation_id`]) of `hwnd`, if UI
/// Automation finds it.
pub fn find(hwnd: Hwnd, id: &str) -> Option<FoundButton> {
    with_child(hwnd, id, |e| {
        // SAFETY: property reads of a live element.
        unsafe {
            let r = e.CurrentBoundingRectangle()?;
            Ok(FoundButton {
                name: e.CurrentName()?.to_string(),
                help: e.CurrentHelpText()?.to_string(),
                control_type: e.CurrentControlType()?.0,
                focusable: e.CurrentIsKeyboardFocusable()?.as_bool(),
                rect: Rect::new(r.left, r.top, r.right, r.bottom),
            })
        }
    })
}

/// Invokes the chrome button `id` of `hwnd` through UI Automation's
/// Invoke pattern; false when it is not found.
pub fn invoke(hwnd: Hwnd, id: &str) -> bool {
    with_child(hwnd, id, |e| {
        // SAFETY: a pattern query and call on a live element.
        unsafe {
            let p: IUIAutomationInvokePattern = e.GetCurrentPatternAs(UIA_InvokePatternId)?;
            p.Invoke()
        }
    })
    .is_some()
}

impl IInvokeProvider_Impl for ButtonElement_Impl {
    fn Invoke(&self) -> Result<()> {
        if self.rect().is_none() {
            return Err(HRESULT(UIA_E_ELEMENT_NOT_AVAILABLE).into());
        }
        // SAFETY: posting to a window by handle; a gone window fails.
        unsafe {
            PostMessageW(
                Some(hwnd(self.hwnd)),
                WM_APP_INVOKE,
                WPARAM(self.button.index() as usize),
                LPARAM(0),
            )
        }
    }
}
