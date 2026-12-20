# Andruna 0.1.0-alpha.5: release notes

Not released yet. Contents are from main at `COMMIT_PLACEHOLDER`; the installer was
built and signed from that commit.

**Coming from 0.1.0-alpha.4:** Andruna offers this version itself and
installs it after you agree. **From 0.1.0-alpha.3 or earlier:** download
this installer and run it once. Your apps and their data stay either way.

## What's new

- **Downloads through Android's download manager.** Apps and stores that
  hand a download to Android now get it: it goes on after the app closes,
  shows its progress as a notification, and a downloaded app can be
  installed after your confirmation
  ([ADR 0220](../decisions/0220-download-manager-through-sysd.md)).
- **Sharing to Windows.** When an app shares a text, a picture or a file,
  the list of apps now ends with **Share with Windows...**, which opens
  Windows' own share window: mail, nearby sharing and the Windows apps
  that accept shares
  ([ADR 0229](../decisions/0229-windows-share-in-the-chooser.md)).
- **Contacts from Windows.** An app that asks for your contacts can read
  the ones Windows has, after you allow it. Apps cannot change them
  ([ADR 0231](../decisions/0231-contacts-from-windows.md)).
- **NFC with a card reader.** With a contactless smart card reader
  connected by USB, apps that read cards can use it while their window is
  in front. Connect the reader before you start Andruna
  ([ADR 0230](../decisions/0230-nfc-through-a-pcsc-reader.md)).
- **Arrow keys as a touch joystick.** For games that only take touch: turn
  it on in the app's page, then choose **Set stick position** in the
  window's menu (Alt+Space) and click on the game's stick. The W, A, S and
  D keys can steer too, and the mouse works at the same time. Off unless
  you turn it on
  ([ADR 0228](../decisions/0228-arrow-keys-as-touch-joystick.md)).
- **Dark web pages inside apps** when the app is dark and asks for it, as
  on Android. Windows' own theme no longer changes these pages
  ([ADR 0227](../decisions/0227-webview-algorithmic-darkening.md)).
- **Apps can run small programs of their own** and Android's `sh` and
  `getprop`, as many apps do when they start
  ([ADR 0225](../decisions/0225-child-processes.md),
  [ADR 0226](../decisions/0226-mksh-as-the-guest-shell.md)).
- **RenderScript**, an older Android library many apps still use to blur
  and process pictures
  ([ADR 0222](../decisions/0222-renderscript-on-the-cpu-reference-driver.md)).

## Fixed

- **Causes of problems you reported.** Each cause below was found and is
  now checked by a test of our own. The reported apps themselves were not
  run again, so some may still stop at a later step:
  - **WhatsApp** (the arm64 version on x64 PCs): it hung at start and then
    closed. The crash of its x64 version is not found yet; its reports now
    carry the detail that was missing.
  - **Tadiran** and other apps built with React Native that have only an
    arm64 version: their libraries were not found. Apps already installed
    are repaired when Andruna is updated.
  - **Dreame**: an app protection library stopped Android's own code from
    running.
  - **Web pages inside apps**: going through the page history or asking
    for a dark page could close the app.
  - Parts of an app that start before the app itself now start in the
    order the app asks for.
  - An app no longer sees Android's system folders as writable, which
    looked like a rooted device. Other checks may still refuse.
- **An app whose native code uses up its stack** gets Android's signal and
  can handle or report it. Before, its process ended without a word
  ([ADR 0232](../decisions/0232-native-stack-overflow.md)).
- **Passkeys:** an app that cancels its request gets an answer. Before, it
  could wait for ever.
- **The installer checks for free space first** and says how much is
  missing. Preparing Android's runtime is now limited in disk space,
  memory and time, and the installer keeps a log that is added to problem
  reports
  ([ADR 0221](../decisions/0221-bounded-boot-image-compilation.md)).
- **An app that closes at start without an error** now says so.
- **Uninstalling an app** works while another program holds its files.
- **Cameras and Bluetooth:** a camera list that failed once is asked for
  again, older apps get a new picture at each shot, and a Bluetooth LE
  device that does not answer is tried with the other kind of address.
- **Installing over the previous version is now tested automatically**,
  with the real installers: apps, their data and your permission choices
  stay.

## Good to know

- **The share list now appears also when only one Android app can take the
  share**, since Windows is offered too. Before, that app opened at once.
- **Not tried with the real thing yet:** Windows' share window and NFC were
  tested with stand-ins. Please report what you see.
- **NFC, first stage:** no NDEF tags, no card emulation, and a card does
  not open an app by itself.
- **Contacts:** many PCs have few contacts in Windows, or names without
  numbers. An app you installed before this version is asked for this
  permission again.
- **Downloads:** a download that breaks off starts again from the
  beginning or fails; it is not resumed. There is no Downloads app.
- **Passkeys:** on some Windows versions Windows' passkey window stays open
  after the app cancelled. Close it yourself; until then no other passkey
  request can start.
- **Android's `sh`** has no pipes and no background commands, and the other
  usual commands (`ls`, `cat`) are missing.
- **RenderScript** scripts an app brings itself do not run; the built-in
  effects do.
- **Play Integrity, SafetyNet, Play Billing and Widevine** still do not
  work, so most banking and payment apps that rely on them refuse, as in
  0.1.0-alpha.4.
- The other limits of 0.1.0-alpha.4 apply, except the one on Android's
  download manager.

## Privacy

Compared with 0.1.0-alpha.4:

- **Contacts (new).** Only an app you allowed can read them, and you can
  take that back on its page. Andruna reads them from Windows when such an
  app asks, keeps them in memory only, and writes only counts to its logs.
  What an app does with them is up to the app. Apps installed before had
  this permission without a question, but found an empty list.
- **Sharing to Windows (new).** What you share is copied for Windows and
  goes to the app you choose there. The copies are deleted at once if you
  close the window, else at the next share after 24 hours or when Andruna
  starts again.
- **NFC (new).** Card data goes only between the reader and the app in
  front. It is never written to logs.
- **Downloads** go from your PC to the address the app gave, with nothing
  added about you.
- **Problem reports** can also carry the installer's log and more detail on
  a crash in native code. They are still sent only when you choose, after
  you see what will be sent.
- **Unchanged:** microG runs by default and contacts Google even without
  an account; **No Google services** on the Google page stops it. Andruna
  asks GitHub for new versions about once a day; turn that off in
  Settings, Updates. No telemetry.
- Details: [Privacy](../user/en/privacy.md).
