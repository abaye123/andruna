//! Algorithmic darkening and the pages' preferred color scheme (ADR 0227).
//!
//! The Java side decides from the app's theme, its target SDK and its
//! settings what a view's pages get ([`Settings::dark_scheme`],
//! [`Settings::auto_dark`]); here that reaches Chromium through DevTools,
//! per view: `Emulation.setEmulatedMedia` gives the pages
//! `prefers-color-scheme: dark`, and `Emulation.setAutoDarkModeOverride`
//! turns on Chromium's algorithmic darkening, the one Android's WebView
//! uses, which leaves a page that declares a dark color scheme in its own
//! dark style and darkens the others. The profile's scheme is light, as
//! Android's is for an app with a light theme, whatever Windows' theme.
//!
//! A DevTools call while a navigation is in progress can cancel a pending
//! HTTP authentication request (see [`super::NAVIGATING`]): a change made
//! then waits for the navigation's completion. A view whose pages stay
//! light never gets a DevTools call from here.

use super::*;

/// The profile's preferred color scheme: light (WebView2's default follows
/// Windows' theme). Shared by the app's views; a dark view gets its own
/// through [`update`].
pub(super) fn light_profile(wv: &ICoreWebView2) {
    // SAFETY: COM calls on this thread on the live WebView's profile.
    let r = unsafe {
        wv.cast::<ICoreWebView2_13>()
            .and_then(|w| w.Profile())
            .and_then(|p| p.SetPreferredColorScheme(COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT))
    };
    if let Err(e) = r {
        log(format_args!("preferred color scheme: {e}"));
    }
}

/// The DevTools parameters of `Emulation.setEmulatedMedia` for a view whose
/// pages prefer a dark scheme or not (an empty list removes the override).
pub(crate) fn media_params(dark: bool) -> &'static str {
    if dark {
        r#"{"features":[{"name":"prefers-color-scheme","value":"dark"}]}"#
    } else {
        r#"{"features":[]}"#
    }
}

/// The DevTools parameters of `Emulation.setAutoDarkModeOverride` (none
/// removes the override: Chromium's own setting, off).
pub(crate) fn auto_dark_params(on: bool) -> &'static str {
    if on { r#"{"enabled":true}"# } else { "{}" }
}

/// Brings view `id`'s pages to its settings' darkening, unless a
/// navigation is in progress (`navigation_completed` calls this again).
pub(super) fn update(id: u32, wv: &ICoreWebView2) {
    if NAVIGATING.with(|n| n.borrow().contains(&id)) {
        return;
    }
    let Some((was, want)) = with_ui(|ui| {
        let v = ui.views.get_mut(&id)?;
        let want = (v.settings.dark_scheme, v.settings.auto_dark);
        (want != v.dark).then(|| (std::mem::replace(&mut v.dark, want), want))
    })
    .flatten() else {
        return;
    };
    if was.0 != want.0 {
        call(wv, w!("Emulation.setEmulatedMedia"), media_params(want.0));
    }
    if was.1 != want.1 {
        call(
            wv,
            w!("Emulation.setAutoDarkModeOverride"),
            auto_dark_params(want.1),
        );
    }
}

fn call(wv: &ICoreWebView2, method: PCWSTR, params: &'static str) {
    // SAFETY: a DevTools call on this thread; the handler is a COM object
    // WebView2 keeps until it completes.
    let r = unsafe {
        wv.CallDevToolsProtocolMethod(
            method,
            &hs(params),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, _| {
                if let Err(e) = hr {
                    log(format_args!("darkening ({params}): {e}"));
                }
                Ok(())
            })),
        )
    };
    if let Err(e) = r {
        log(format_args!("darkening: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn darkening_parameters_are_devtools_json() {
        for on in [true, false] {
            let m: Value = serde_json::from_str(media_params(on)).unwrap();
            let a: Value = serde_json::from_str(auto_dark_params(on)).unwrap();
            assert_eq!(m["features"].as_array().unwrap().is_empty(), !on, "{m}");
            assert_eq!(a.get("enabled").is_some(), on, "{a}");
        }
        let m: Value = serde_json::from_str(media_params(true)).unwrap();
        assert_eq!(m["features"][0]["name"], "prefers-color-scheme");
        assert_eq!(m["features"][0]["value"], "dark");
    }
}
