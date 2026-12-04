# Andruna 0.1.0-alpha.2: release notes (draft)

Not released yet. This draft collects the changes of the next version as
they are merged.

## What's new

- **Send a report without a GitHub account.** **Send report**
  (Diagnostics, and the crash dialog) shows exactly what will be sent,
  with personal data and network addresses replaced and the log optional,
  and after you choose **Send** files it as a public issue on GitHub. The
  manual way (save the report and open GitHub) stays. The button appears
  only when the report service is configured
  ([ADR 0161](../decisions/0161-reports-sent-from-the-app.md)).

- **A window appears as soon as you click.** Opening an app from the Start
  menu now shows a window at once, in the app's own colors and with its
  icon, while Andruna and the app start behind it; the app's first screen
  then takes its place without a jump. Before, nothing showed for about
  three seconds when Andruna was not running yet, and people clicked
  twice. Closing that window cancels the start
  ([ADR 0165](../decisions/0165-starting-window.md)).
- **The title bar takes the app's color.** The title bar above an app now
  has the color the app gives its status bar, or its main theme color, with
  black or white text and buttons chosen for contrast. Apps without such a
  color keep the Windows look. To get the Windows look for every app, turn
  off **Title bar in the app's color** in Settings
  ([ADR 0166](../decisions/0166-title-bar-in-the-app-color.md)).
- **Apps are no longer cut off under the title bar.** An app's window now
  starts below the title bar, as a Windows program's does. Apps that draw
  edge to edge used to put their top bar under the title bar, where part
  of it was hidden
  ([ADR 0163](../decisions/0163-app-window-below-the-title-bar.md)).
- **Minimize, maximize and close work in a maximized window.** In a
  maximized app window these three buttons did not react to the mouse;
  they do now, and the maximize button offers Snap Layouts there too.
- **Apps open in your language.** Android's languages now follow the
  preferred languages you set in Windows, in the same order, so an app
  that has Hebrew opens in Hebrew, right to left, on a PC whose first
  language is Hebrew. An app with a language choice of its own keeps what
  you chose in it. The Andruna app follows the same Windows setting
  ([ADR 0139](../decisions/0139-system-services-apps-ask-for-by-name.md)).
- **Links open in your browser.** A web link, an e-mail address, a phone
  number or a store link that no Android app handles now opens in the
  Windows program registered for it (your default browser, your mail
  program). Before, apps said that no browser is installed, or crashed.
  Only an app you are using can open a link, and Andruna refuses link
  types that could run a script or open a file on your PC
  ([ADR 0160](../decisions/0160-uri-handoff-between-android-and-windows.md)).
- **Windows Hello.** An app that asks you to confirm it is you (a
  fingerprint, a face or the screen lock) now shows Windows Hello's own
  dialog over its window, and apps can keep keys that work only after
  that confirmation. You need a Windows Hello PIN set up in Windows
  ([ADR 0169](../decisions/0169-windows-hello-for-biometrics-and-user-bound-keys.md)).
- **The camera in more apps.** Apps that use Android's newer camera
  interface (Camera2, and CameraX which builds on it) now see your PC's
  cameras: live preview, analysing frames and taking pictures, after you
  allow the camera as before
  ([ADR 0156](../decisions/0156-camera2-on-the-pcs-cameras.md)).
- **Installing an app shows what it is doing.** The install dialog names
  each step and how far it is, and **Cancel** stops the install and
  removes what it wrote.

## Fixed

- A web page inside an app could stay blank because a helper process of
  Microsoft Edge WebView2 stalled when it started.
- Removing Andruna now also removes the Windows sandbox profiles of its
  apps; profiles left behind by an earlier failed install or removal are
  cleaned up the next time Andruna starts
  ([ADR 0162](../decisions/0162-appcontainer-profile-ledger.md)).

## Good to know

- **Signing in through the browser does not return to the app yet.** A
  sign-in that opens the browser and should come back to the app stays in
  the browser.
- **Windows Hello always offers the PIN.** An app that asks for a
  fingerprint or a face only may get a PIN instead, because Windows'
  dialog cannot leave the PIN out. Apps that insist on a "strong"
  biometric are told this PC has none.
- **Camera limits.** No video recording, autofocus control, flash or
  zoom; pictures carry no orientation information.
- **Starting window.** An animated start icon shows its first frame only,
  and the taskbar button may blink once when the app's first screen takes
  over.

## Privacy

- **Privacy.** No telemetry. Andruna makes no network connections of its
  own, except two you start yourself: the map you may open to choose a
  location by hand (its pictures come from OpenStreetMap), and a problem
  report you review and choose to send, which becomes a public GitHub
  issue. Nothing is sent automatically, not even after a crash.
