# 0227 - WebView algorithmic darkening and the pages' color scheme

**Status:** accepted, 2026-12-18, by the maintainer. Amends the darkening
part of [ADR 0117](0117-webview-defaults-visible-to-apps.md)'s coverage (until now
kept and reported back only).

## Context
`WebSettings.setAlgorithmicDarkeningAllowed` and androidx.webkit's
`ALGORITHMIC_DARKENING` were stored and reported back, but no page was ever
darkened, and every page saw the `prefers-color-scheme` of Windows' theme
(WebView2's default), not of the app. An app with a dark theme showed white
pages; an app with a light theme showed pages in their dark style when
Windows was dark.

On Android 13 and later (target SDK 33+) a WebView's pages see a dark
scheme when the app's theme is dark (`isLightTheme` false); a page that
declares a dark color scheme shows its own dark style, and the others are
darkened by Chromium only when the app allowed algorithmic darkening (off
by default). Below 33, `setForceDark` (`FORCE_DARK_ON`, `AUTO`, `OFF`) and
androidx's `setForceDarkStrategy` decide.

WebView2 has no darkening setting of its own, and its profile's
`PreferredColorScheme` is shared by every view of the app. Chromium's
DevTools protocol has both per view: `Emulation.setEmulatedMedia`
(`prefers-color-scheme`) and `Emulation.setAutoDarkModeOverride` (the
algorithmic darkening Android's WebView uses).

## Decision
- The Java provider decides per view and sends two settings, `darkScheme`
  and `autoDark`:
  - target 33+: both off with a light theme; with a dark theme
    `darkScheme`, and `autoDark` when darkening is allowed;
  - below 33: dark when `FORCE_DARK_ON`, or with `FORCE_DARK_AUTO` (the
    default) when the theme is dark or the system darkens the app's views
    (night mode, a light theme, `forceDarkAllowed`); then the strategy picks
    the web theme (`darkScheme`), darkening (`autoDark`) or both (the
    default, preferring the web theme). `setForceDark` and
    androidx's `FORCE_DARK` and `FORCE_DARK_BEHAVIOR` are supported;
    from target 33 they are ignored, as on Android.
  - The theme is read again on a configuration change.
- The host sets the profile's preferred scheme to light (Android's scheme
  for an app with a light theme, whatever Windows' theme), and for a view
  whose pages should be dark calls the two Emulation methods. A view that
  stays light gets no DevTools call.
- A DevTools call during a navigation can cancel a pending HTTP
  authentication (ADR 0214): a darkening change made while a navigation is
  in progress waits for its completion. A completion WebView2 reports for a
  navigation already replaced by the next one (a page loaded again with the
  app's credentials) no longer counts as the end of the navigation.

## Consequences
- Darkened pages compute their own (light) colors; only what is painted
  changes, as on Android. The host test checks pixels of the view's window.
- A page sees a dark `prefers-color-scheme` also when it is darkened, so a
  page with a scheme-dependent style but no `color-scheme` declaration
  takes its dark style and may then be darkened too; Chromium's darkening
  skips pages that declare a dark scheme.
- Windows' own theme no longer reaches the pages of an app's WebView.
