# 0116 - WebView on WebView2: the controller in the app process, its window in the task window

**Status:** proposed, 2026-12-02

Amended by [ADR 0172](0172-app-owned-window.md) (2026-12-04): with `window_owner = "app"` the
WebView host is created as a child of the app's own window, in the
same process and AppContainer; `AdoptChild` and the cross-process
`SetParent` go away and occluders are computed in process. This is
what makes a real mouse press reach the page (spike S9 part A).

## Context
`android.webkit.WebView` is backed by WebView2 (spec 03, ADR 0002: the
Evergreen runtime is on every Windows 11). Three questions decide the
shape: where the WebView2 controller lives, how its pixels reach the task
window that sysd's compositor draws with DirectComposition, and how the
Java WebView API talks to it.

Measured on this machine (`crates/andruna-webview/tests/appcontainer.rs`):

- WebView2 runs inside a package's AppContainer (an unpackaged
  AppContainer profile as sysd creates them): the environment, the
  controller, navigation and script work; the runtime's files are readable
  by `ALL APPLICATION PACKAGES`. The browser processes inherit the
  container's capabilities: without `internetClient` a page fails with
  `HOST_NAME_NOT_RESOLVED`, with it the same page loads.
- An AppContainer process may not create a child window of a window of a
  higher integrity level (`CreateWindowEx` fails with access denied), but
  the higher-integrity process may make the contained process's top-level
  window its child (`SetParent`); WebView2 then draws in it and
  `PrintWindow` with full content shows the page inside the parent.
- A DirectComposition visual cannot be shared with another process, so a
  composition controller in the app process cannot put its visual into
  sysd's tree; a controller in sysd would run every app's web content with
  sysd's token (all files, all network), outside the app's sandbox.

## Decision
- **The controller lives in the app process**, in its AppContainer
  (`crates/andruna-webview`, linked into andruna-app). One WebView2
  environment per process; its user data folder is
  `<package data>\webview2`, so each package has its own profile (cookies,
  storage, cache), removed with the package's data. Network access follows
  the app's `INTERNET` permission through the container's capabilities
  (ADR 0100), with no WebView-specific rule.
- **Windowed hosting, adopted by the compositor.** Each WebView is a
  controller in a host window of its own, created by the app as a hidden
  popup. The app asks the compositor over its window channel to adopt it
  (`AdoptChild`, answered by `ChildAdopted`); the compositor checks that
  the window is a top-level window of the app's process and that its
  thread answers, then makes it a child of the task window
  (`andruna_compositor::sys::win::adopt_child`). The app positions it at
  the View's frame (its location in its window, its size and visible
  part, as a window region). The task window's DirectComposition target is
  no longer topmost, so child windows show above the composed content.
  WebView2 then handles input, keyboard focus, IME, scrolling and drawing
  in its own window, and a resize moves it with the View.
- **Focus.** Keys typed into a WebView go to its window; the compositor
  does not tell the app that its window lost focus when the focus moves to
  a child of the task window, and takes the focus back when the user
  clicks the task window's own content.
- **The Java side** is `org.andruna.webkit` in
  `/system/framework/andruna-webkit.jar` (`java/webkit`), a
  `WebViewFactoryProvider`. `WebViewFactory.getProviderClass` loads it when
  that jar exists (`patches/frameworks/base/0008`), with a class loader
  whose library directory is `/system/lib64/andruna` (andruna-app mounts
  the guest GLES library directory there). `android.software.webview` is
  declared. The provider talks to the host through two natives of
  `HostBridge` in `libandruna_webview.so`, built with andruna-gles's guest
  stubs, which forward to host functions of andruna-webview: JSON commands
  in, JSON events out (`crates/andruna-webview/src/proto.rs`).
- **No thread waits for an app thread.** The WebView2 thread never waits
  for Java: `shouldOverrideUrlLoading` is a cancelled navigation that the
  app continues (`navigate`) when it does not override it; resources and
  JavaScript interface calls are deferred WebView2 requests completed by
  the app's answer. JavaScript interface calls are synchronous requests
  from the page to a reserved origin, answered on the app's `JavaBridge`
  thread, as Android runs them. App files: `file://` URLs load as
  `https://file.andruna.invalid/<path>` and are served from the APK's
  assets or, with `setAllowFileAccess`, the app's files; the app sees its
  `file://` URLs in every callback.
- The WebView2 SDK is used through `webview2-com` (MIT), which links
  Microsoft's WebView2 loader from the WebView2 SDK (BSD-3-Clause,
  `THIRD_PARTY_NOTICES`). The runtime itself is the system's.

## Consequences
- A page runs with exactly the app's rights: its container, its
  capabilities, its profile. Other packages and sysd are not reachable
  through it.
- The app's WebView window and sysd's task window share an input queue
  (cross-process parent and child): a WebView thread that stops pumping
  messages can delay input of that task window. The host thread never
  blocks on the app, and adoption is refused when the app's window does
  not answer within a second; sysd's thread does not wait for app threads
  otherwise.
- A WebView is above all of its window's composed content and outside
  the z model of surfaces and child surfaces (ADR 0120): those live in the
  task window's DirectComposition tree, a WebView's window is a Windows
  child window above that tree. **Mitigation (amended 2026-12-02):** the
  compositor sends an app with WebView windows the rectangles of the
  task's surfaces drawn above its main surface (further windows such as
  dialogs and popups, child surfaces on top of their parent), as
  `Occluders` on the window channel whenever they change; the host cuts
  them out of every WebView window of the activity's main window
  (`SetWindowRgn`), so a dialog over a WebView shows. The cut is the
  surface's whole rectangle, including a dialog's transparent shadow
  margin, where the window's background shows instead of the page; a
  WebView in a dialog or popup is not cut (quality debt). Joining the z
  model fully needs the WebView's pixels in the composition tree, which a
  DirectComposition visual of another process cannot give.
  **Amended 2026-12-30:** the rectangles come with their surfaces' ids, in
  the order on screen, and a view tells the host the surface of its own
  window; only those above it cut the view. An activity opened above
  another one has a surface of its own (ADR 0108), which had cut the
  activity's own page away whole.
- **Placement (amended 2026-12-06).** A view's frame comes from
  `View.getLocationInWindow`, in the pixels of the app's window, which
  since ADR 0163 starts below the title bar. The `Occluders` message also
  carries the app's area (its rectangle in client pixels, empty before the
  first layout) and its scale; the host places each WebView window by it
  and cuts it to it, so a WebView never covers the title bar, its caption
  buttons and drag area, or the bottom bar. Until the area arrives a view
  in a task window stays hidden. Before this, a WebView at the top of its
  activity covered the whole title bar.
- **Text input.** Keys typed into WebView2's own window go to it
  directly. Keys and IME text that reach the focused WebView through
  Android's input path (the task window holds the keyboard focus) go to
  the page through the DevTools `Input` domain: keys as key events, the
  WebView's `InputConnection` (commitText, setComposingText,
  finishComposingText) as inserted text and the page's IME composition, so
  the page gets proper composition and input events (Hebrew and other
  layouts through Android's key character map, committed text from IMEs).- Pages see an `https` origin for app files, so `file://` links written
  in a page are blocked by WebView2; relative links work.
- New dependency `webview2-com` (and `webview2-com-sys`,
  `webview2-com-macros`, `thiserror`); the gles farm stage builds
  `libandruna_webview.so`; framework.jar carries patch 0008.
