//! `andruna-webview`: `android.webkit.WebView` on WebView2
//! ([ADR 0116](../../../docs/decisions/0116-webview-on-webview2.md)).
//!
//! The app's WebViews run in the app process, inside its AppContainer:
//! the WebView2 environment's user data folder is in the app's data
//! directory (one profile per package) and the browser processes inherit
//! the container's capabilities, so a page reaches the network only when
//! the app holds `INTERNET` (ADR 0100). Each view is a WebView2 controller
//! in a host window that is a child of the app's task window, where the
//! view's frame puts it; WebView2 then handles input, focus, IME,
//! scrolling and drawing itself. With sysd's task window (`window_owner =
//! "sysd"`) sysd's compositor adopts the host window; with the app's own
//! task window (`window_owner = "app"`, ADR 0172) the host window is
//! created as its child ([`Parent`]).
//!
//! The Java side is `org.andruna.webkit` (a `WebViewFactoryProvider`); it
//! talks to this crate through two natives of `HostBridge`, implemented
//! here with the guest convention ([`jni`]) and exported to guest code by
//! `libandruna_webview.so` (`guest/`), whose functions call
//! `__andruna_webview_call` and `__andruna_webview_next` from the
//! loader's host symbol table ([`register`]).
//!
//! - [`proto`]: the JSON messages.
//! - [`url`]: `file://` and JavaScript interface URLs, cookies.
//! - [`host`]: the queues and the process's [`host::Host`].
//! - [`body`]: response bodies streamed from the Java side.
//! - [`ui`]: the WebView2 thread.
//! - [`start_wait`]: browser processes that hang as they start.

/// An (unsafe) function pointer type with the guest convention.
#[cfg(target_arch = "x86_64")]
macro_rules! gty {
    ($($t:tt)*) => { unsafe extern "sysv64" $($t)* };
}
#[cfg(not(target_arch = "x86_64"))]
macro_rules! gty {
    ($($t:tt)*) => { unsafe extern "C" $($t)* };
}

/// Defines a host function that guest code calls, with the guest
/// convention (System V on x64, AAPCS64 on arm64).
#[cfg(target_arch = "x86_64")]
macro_rules! gfn {
    ($(#[$m:meta])* $v:vis unsafe fn $name:ident($($a:ident : $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])* $v unsafe extern "sysv64" fn $name($($a: $t),*) $(-> $r)? $body
    };
}
#[cfg(not(target_arch = "x86_64"))]
macro_rules! gfn {
    ($(#[$m:meta])* $v:vis unsafe fn $name:ident($($a:ident : $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $(#[$m])* $v unsafe extern "C" fn $name($($a: $t),*) $(-> $r)? $body
    };
}

pub mod body;
pub mod host;
pub mod jni;
mod loader;
mod pdf;
pub mod progress;
pub mod proto;
pub mod start_wait;
mod ui;
pub mod url;

pub use host::{
    Adopter, Config, ContentArea, Host, Parent, Proxy, configure, is_configured, set_task_layout,
    set_window_layout, window_closed, window_opened,
};

/// The browser version of the installed WebView2 runtime (Evergreen), for
/// the default user agent; `None` without a runtime.
pub fn browser_version() -> Option<String> {
    let mut p = windows::core::PWSTR::null();
    // SAFETY: an out pointer for a CoTaskMem string, freed below.
    unsafe {
        loader::browser_version_string(windows::core::PCWSTR::null(), &mut p).ok()?;
        if p.is_null() {
            return None;
        }
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// The host symbols `libandruna_webview.so` imports.
pub fn symbols() -> Vec<(&'static str, u64)> {
    vec![
        ("__andruna_webview_call", jni::native_call as usize as u64),
        ("__andruna_webview_next", jni::native_next as usize as u64),
    ]
}

/// Adds this crate's host symbols to andruna-linker's table (once).
pub fn register() {
    static R: std::sync::Once = std::sync::Once::new();
    R.call_once(|| andruna_linker::host::register(&symbols()));
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_runtime_reports_a_version() {
        // Windows 11 ships the Evergreen runtime (ADR 0002).
        let v = super::browser_version().expect("WebView2 runtime");
        assert!(v.split('.').count() >= 3, "{v}");
    }
}
