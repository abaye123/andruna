# Andruna 0.1.0-alpha.3: release notes

Released on 2026-12-09. Contents are from main at `aa028da`; the installer
was built and signed from that commit.

## What's new

- **Google services through microG, on by default.** microG (free
  software that stands in for Google's services) now comes with Andruna
  and runs for the apps that use Google's services, without any setting
  and without a Google account: push messages and fused location work,
  and apps find Google Play services. Without an account microG still
  contacts Google: it registers this PC with Google's device check-in and,
  when an app asks for push messages, registers that app and keeps a
  connection open for them (see Privacy below). On the new **Google** page
  of the Andruna app you can choose **No Google services** to turn microG
  off at once, or sign in with a Google account for Google sign-in in apps
  and licence checks. Google's own sign-in page opens in a window; your
  password goes only to Google, and Andruna never sees it. **Sign out**
  removes the account from this PC; microG keeps running without it.
  Play Integrity, SafetyNet, Play Billing and
  Widevine do not work, with or without an account, so most banking and
  payment apps that rely on them still refuse
  ([ADR 0178](../decisions/0178-microg-fetched-pinned-and-installed.md),
  [ADR 0180](../decisions/0180-google-sign-in-on-microgs-screen.md),
  [ADR 0181](../decisions/0181-google-account-store-in-sysd.md),
  [ADR 0182](../decisions/0182-microg-on-by-default.md)).
- **The microphone.** Apps you allow can record from your PC's
  microphone, including voice messages and recordings through Android's
  `MediaRecorder`. While an app uses the microphone, the Andruna app says
  which app it is. If the microphone is turned off for desktop apps in
  Windows' privacy settings, the app is told so honestly instead of
  getting silence
  ([ADR 0176](../decisions/0176-the-microphone-honest-refusals-and-use-shown.md)).
- **Passkeys.** Apps that sign in with a passkey can create and use one
  through Windows Hello, as on a phone. The passkey is kept by Windows. A
  website's passkey is offered only to that website's own app (see Privacy
  below, [ADR 0177](../decisions/0177-passkeys-through-credential-manager-on-windows-webauthn.md)).
- **Windows Hello, more complete.** Keys an app protects with Windows
  Hello stop working when you change your fingerprints or PIN, as on a
  phone, and apps can ask you to confirm an action
  ([ADR 0169](../decisions/0169-windows-hello-for-biometrics-and-user-bound-keys.md)).
- **Mouse clicks in web pages inside apps work.** Each app now draws its
  own window inside its sandbox. Before, a mouse click on a button in a web
  page inside an app (for example an update dialog) could do nothing, and
  only touch worked
  ([ADR 0172](../decisions/0172-app-owned-window.md)).

## Fixed

- **Dialogs dim what is behind them**, as on a phone, so white text and
  close buttons in dark dialogs are readable again.
- **A web page inside a dialog stays inside the dialog** (for example a
  bank's banner after sign-in), follows it when the window is resized or
  maximized, is transparent where the page is, and no longer covers the
  dialog's own close button.
- **A dialog no longer disappears when its size changes**, for example when
  a banner in it finishes loading.
- **The title bar of apps built from a web page is back.** In such apps the
  page covered the title bar, so the window could not be moved or closed
  with the mouse.
- **A file or image picker no longer comes back** after the app that opened
  it was closed.
- **An app started in the background no longer closes at once** when it
  sets up its screen timing at start (seen with a bank app).
- **Installing only the main file of an app that comes in several files**
  is refused with a clear message, instead of an app that closes at start.
  Install the whole `.apks` or `.xapk` file instead.
- An app could close without a message when it connected to the network
  through Andruna's local proxy.
- Closing an app could hang in rare cases.
- The Andruna app no longer removes lines it does not know from
  `window-settings.txt`.
- Every request to open an app is now written to Andruna's log, and the
  launcher's own log is included in problem reports, so a start that does
  nothing can be traced.
- On Arm PCs, an app could close when an error was handled inside one of
  its threads.

## Good to know

- **Memory.** Because each app now draws its own window, an app uses about
  6 to 9 MiB more memory than in 0.1.0-alpha.2 (about 79 to 85 MiB of
  private memory per app, measured on three apps).
- **The old window mode is still there.** If an app's window misbehaves,
  you can return to the way 0.1.0-alpha.2 drew windows by adding the line
  `window_owner=sysd` to `%LOCALAPPDATA%\Andruna\system\window-settings.txt`
  and restarting Andruna. Please report the problem too.
- **Google's own services are not offered.** Google Play services and the
  Play Store are shown on the Google page as "Later, experimental".
- **Signing in through the browser does not return to the app yet.**
- **Windows Hello always offers the PIN.** An app that asks for a
  fingerprint or a face only may get a PIN instead.
- **Camera limits.** No video recording, autofocus control, flash or zoom.

## Privacy

- **microG contacts Google by default, even without an account.** This
  is new: while microG runs (the default), it sends Google a device
  check-in (your PC's manufacturer and model, Andruna's version, a
  description of the device, your language and time zone, random numbers
  microG makes up and Andruna's own random device serial, never a
  hardware serial), when it runs and its last check-in is old and again
  from time to time; and only when an app asks for push messages, a
  registration of that app (its package name and certificate fingerprint)
  and a connection to Google kept open for the messages. Google sees your
  internet address. Choose **No Google services** on the Google page to
  stop all of it. The installer's terms say the same.
- **No telemetry.** Andruna's own network connections all follow something
  you do: the map you may open to choose a location, a problem report you
  review and send, the short report when you change the "installed from
  Google Play" setting, and two new ones:
  - **Google sign-in.** When you choose **Sign in**, Google's page receives
    what you type, and after that microG also uses the account for your
    apps. Andruna itself sends nothing to Google.
  - **Passkeys.** When an app asks to create or use a passkey for a
    website, Andruna asks that website's server once whether it names the
    app as its own, by reading its public `assetlinks.json` file, as
    Android does. The request carries nothing about you, your PC or the
    app; the answer is kept in memory for an hour.
- Details: [Privacy](../user/en/privacy.md).
