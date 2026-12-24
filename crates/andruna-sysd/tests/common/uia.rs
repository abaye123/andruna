//! A UI Automation client for tests: asks a real window as a screen reader
//! does.
#![allow(non_upper_case_globals)] // Windows' names of events, in patterns.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, SAFEARRAY,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::core::{BSTR, ComObjectInner, Interface, Ref, implement};

pub struct Client {
    pub automation: IUIAutomation2,
}

pub type Element = IUIAutomationElement;

impl Client {
    pub fn new() -> Client {
        // SAFETY: COM calls with valid arguments; the thread keeps its
        // apartment to its end.
        let automation: IUIAutomation2 = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).expect("UI Automation")
        };
        Client { automation }
    }

    pub fn window(&self, hwnd: isize) -> Element {
        // SAFETY: a lookup by window handle.
        unsafe { self.automation.ElementFromHandle(HWND(hwnd as _)) }.expect("the window's element")
    }

    fn all(&self, of: &Element, scope: TreeScope) -> windows::core::Result<Vec<Element>> {
        // SAFETY: calls on live elements.
        unsafe {
            let c = self.automation.CreateTrueCondition()?;
            let a = of.FindAll(scope, &c)?;
            (0..a.Length()?).map(|i| a.GetElement(i)).collect()
        }
    }

    pub fn below(&self, of: &Element) -> windows::core::Result<Vec<Element>> {
        self.all(of, TreeScope_Descendants)
    }

    pub fn children(&self, of: &Element) -> windows::core::Result<Vec<Element>> {
        self.all(of, TreeScope_Children)
    }

    pub fn try_find(&self, of: &Element, name: &str) -> windows::core::Result<Element> {
        // SAFETY: calls on live elements with a string value.
        unsafe {
            let c = self
                .automation
                .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(BSTR::from(name)))?;
            of.FindFirst(TreeScope_Descendants, &c)
        }
    }

    /// The element named `name`, waiting for it.
    pub fn find(&self, of: &Element, name: &str) -> Element {
        let end = Instant::now() + LIMIT;
        loop {
            match self.try_find(of, name) {
                Ok(e) => return e,
                Err(e) if Instant::now() >= end => {
                    panic!("no {name} within {LIMIT:?} ({e}):\n{}", self.dump(of))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// The names below an element, for a failed test.
    pub fn dump(&self, of: &Element) -> String {
        match self.below(of) {
            Ok(v) => v
                .iter()
                .take(80)
                .map(|e| {
                    let n: String = name(e).chars().take(40).collect();
                    format!("  {} `{n}`\n", kind(e).0)
                })
                .collect(),
            Err(e) => format!("  {e}"),
        }
    }
}

/// How long a test waits for the app to show something.
const LIMIT: Duration = Duration::from_secs(30);

/// Waits up to [`LIMIT`] for `f`.
pub fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + LIMIT;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "no {what} within {LIMIT:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn name(e: &Element) -> String {
    // SAFETY: a property read, as those below.
    unsafe { e.CurrentName() }
        .map(|s| s.to_string())
        .unwrap_or_default()
}

pub fn kind(e: &Element) -> UIA_CONTROLTYPE_ID {
    // SAFETY: as `name`.
    unsafe { e.CurrentControlType() }.unwrap_or_default()
}

pub fn pattern<T: Interface>(e: &Element, id: UIA_PATTERN_ID) -> T {
    // SAFETY: as `name`.
    unsafe { e.GetCurrentPatternAs(id) }.unwrap_or_else(|x| panic!("{} has it: {x}", name(e)))
}

pub fn has(e: &Element, id: UIA_PATTERN_ID) -> bool {
    // SAFETY: as `name`.
    unsafe { e.GetCurrentPattern(id) }.is_ok()
}

pub fn invoke(e: &Element) -> windows::core::Result<()> {
    let p: IUIAutomationInvokePattern = pattern(e, UIA_InvokePatternId);
    // SAFETY: a call on a live element.
    unsafe { p.Invoke() }
}

/// What UI Automation told a listener, in words.
#[derive(Clone, Default)]
pub struct Heard(Arc<Mutex<Vec<String>>>);

impl Heard {
    fn add(&self, s: String) {
        self.0.lock().unwrap().push(s);
    }

    pub fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    /// Waits until something heard starts with `what`.
    pub fn wait(&self, what: &str) {
        let end = Instant::now() + LIMIT;
        while !self.all().iter().any(|s| s.starts_with(what)) {
            assert!(Instant::now() < end, "no `{what}` heard: {:#?}", self.all());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[implement(
    IUIAutomationEventHandler,
    IUIAutomationPropertyChangedEventHandler,
    IUIAutomationStructureChangedEventHandler,
    IUIAutomationNotificationEventHandler,
    IUIAutomationFocusChangedEventHandler
)]
struct Listener(Heard);

impl IUIAutomationEventHandler_Impl for Listener_Impl {
    fn HandleAutomationEvent(
        &self,
        e: Ref<Element>,
        id: UIA_EVENT_ID,
    ) -> windows::core::Result<()> {
        let what = match id {
            UIA_LiveRegionChangedEventId => "live",
            UIA_Text_TextChangedEventId => "text",
            UIA_Text_TextSelectionChangedEventId => "selection",
            _ => "event",
        };
        self.0.add(format!("{what} {}", name(e.ok()?)));
        Ok(())
    }
}

impl IUIAutomationPropertyChangedEventHandler_Impl for Listener_Impl {
    fn HandlePropertyChangedEvent(
        &self,
        e: Ref<Element>,
        id: UIA_PROPERTY_ID,
        new: &VARIANT,
    ) -> windows::core::Result<()> {
        let what = match id {
            UIA_NamePropertyId => "name",
            UIA_ValueValuePropertyId => "value",
            UIA_ToggleToggleStatePropertyId => "toggle",
            _ => "property",
        };
        let new = BSTR::try_from(new).unwrap_or_default();
        self.0.add(format!("{what} {} = {new}", name(e.ok()?)));
        Ok(())
    }
}

impl IUIAutomationStructureChangedEventHandler_Impl for Listener_Impl {
    fn HandleStructureChangedEvent(
        &self,
        _: Ref<Element>,
        _: StructureChangeType,
        _: *const SAFEARRAY,
    ) -> windows::core::Result<()> {
        self.0.add("structure".into());
        Ok(())
    }
}

impl IUIAutomationFocusChangedEventHandler_Impl for Listener_Impl {
    fn HandleFocusChangedEvent(&self, _: Ref<Element>) -> windows::core::Result<()> {
        // Of any window of the desktop: nothing of it is kept.
        Ok(())
    }
}

impl IUIAutomationNotificationEventHandler_Impl for Listener_Impl {
    fn HandleNotificationEvent(
        &self,
        _: Ref<Element>,
        _: NotificationKind,
        _: NotificationProcessing,
        text: &BSTR,
        _: &BSTR,
    ) -> windows::core::Result<()> {
        self.0.add(format!("said {text}"));
        Ok(())
    }
}

impl Client {
    /// Follows the focus of the whole desktop, as many programs do.
    pub fn follow_focus(&self) {
        let l = Listener(Heard::default()).into_object();
        let h: IUIAutomationFocusChangedEventHandler = l.to_interface();
        // SAFETY: a handler UI Automation keeps a reference to.
        unsafe { self.automation.AddFocusChangedEventHandler(None, &h) }.expect("a focus handler");
    }

    /// Listens to the window's events.
    pub fn listen(&self, window: &Element) -> Heard {
        let heard = Heard::default();
        let l = Listener(heard.clone()).into_object();
        // SAFETY: calls with a live element and handlers UI Automation
        // keeps references to.
        unsafe {
            let a = &self.automation;
            for id in [
                UIA_LiveRegionChangedEventId,
                UIA_Text_TextChangedEventId,
                UIA_Text_TextSelectionChangedEventId,
            ] {
                let h: IUIAutomationEventHandler = l.to_interface();
                a.AddAutomationEventHandler(id, window, TreeScope_Subtree, None, &h)
                    .expect("an event handler");
            }
            let h: IUIAutomationPropertyChangedEventHandler = l.to_interface();
            a.AddPropertyChangedEventHandlerNativeArray(
                window,
                TreeScope_Subtree,
                None,
                &h,
                &[
                    UIA_NamePropertyId,
                    UIA_ValueValuePropertyId,
                    UIA_ToggleToggleStatePropertyId,
                ],
            )
            .expect("a property handler");
            let h: IUIAutomationStructureChangedEventHandler = l.to_interface();
            a.AddStructureChangedEventHandler(window, TreeScope_Subtree, None, &h)
                .expect("a structure handler");
            let h: IUIAutomationNotificationEventHandler = l.to_interface();
            a.cast::<IUIAutomation5>()
                .unwrap()
                .AddNotificationEventHandler(window, TreeScope_Subtree, None, &h)
                .expect("a notification handler");
        }
        heard
    }

    pub fn stop_listening(&self) {
        // SAFETY: no arguments.
        unsafe { self.automation.RemoveAllEventHandlers() }.expect("handlers removed");
    }
}
