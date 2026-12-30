# Permissions and isolation

[עברית](../he/permissions-and-isolation.md) | [User guide](README.md)

## Each app in its own box

Every Android app you install gets its own Windows **AppContainer**: a
sandbox that Windows itself enforces, the same kind Windows uses for apps
from the Microsoft Store. The app's process runs inside it with low rights.
In plain terms:

- The app can read and write **only its own data folder**, and the folders
  with its name that Andruna makes inside `Andruna` in your Downloads,
  Pictures and similar folders ([Where your data lives](data.md)). It can
  read its own installed files and Andruna's runtime files, and nothing else
  on your disk.
- It **cannot see your other documents, pictures or folders**, and it cannot
  see the private data of other Android apps. It sees files they saved to
  shared storage only after you allow it.
- It cannot change Andruna or Windows.
- If something goes wrong when Andruna sets up the sandbox, the app does
  not start. Andruna never falls back to running an app without it.

When an app should open one of your files, Windows' own file dialog
opens, outside the app's box, and the app gets only the file you chose. A
file you drag onto an app's window reaches that app too, for reading only.

## Permissions

Android apps declare the permissions they want. Andruna shows them in the
install dialog and on the app's page.

- **Internet.** An app that declares the Internet permission may use the
  internet. An app without it has no network access at all. Details:
  [Privacy](privacy.md#what-network-access-apps-get).
- **Home network.** Printers, TVs, speakers and other computers near you.
  Apps made for Android 17 or later ask you the first time; older apps may
  use it, as on a phone. The app's page has a switch for both. When you turn
  it off, a running app is closed.
- **Proxy and network adapter.** The app's page lets you choose both for one
  app. An app follows a proxy only where it uses Android's own web
  functions: games, calls and other connections it opens by itself can pass
  it by, as on a phone. The proxy can be an HTTP or a SOCKS5 proxy. With **All
  connections through the proxy** the connections the app opens by itself go
  there too, and what a proxy cannot carry is refused: many calls and some
  games stop working, and nobody outside can connect to the app. Many HTTP
  proxies carry only secure connections (port 443), so others the app opens
  can fail; a SOCKS5 proxy usually does not have this limit. Devices on
  your home network are still reached directly, if you allowed that. When you
  change this, the app is closed. It does not make you anonymous: the app
  still knows what it knows about you, an app built to get around the proxy
  can, and links it opens in your browser, some push messages and checks
  Andruna makes for it do not go through it. The adapter applies to new connections. Neither is a
  lock against an app that wants to get around it. When the adapter you chose
  is not connected, the app has no network, unless you allowed it to use
  another. A proxy password is stored encrypted for your Windows user, and
  the app does not get it.
- **Microphone.** Andruna asks you in a dialog the first time an app
  wants it, and Windows' own privacy settings for Andruna apply as well:
  both must allow it. Andruna's service opens the microphone for the app.
  An app that tries to open it by itself, without asking, is closed at
  once, and Andruna tells you.
- **Location.** Asked for the same way; you can allow only an approximate
  location (within about 2 km). Andruna's service asks Windows for the
  position, so Windows' location setting applies too. When Windows has
  no position, you can choose one by hand; apps can see that a chosen
  location was set by hand. An app that wants your location also when you
  are not using it asks separately ("Allow all the time"), and has a switch
  of its own on its page.
- **Nearby devices (Bluetooth).** Asked for the same way. Andruna's
  service uses the PC's Bluetooth for the app; apps cannot switch it on
  or off. An app may ask to pair a device; Windows then asks you in its own
  window, and you can remove the device in Windows' settings.
- **Wi-Fi networks.** An app sees the names of Wi-Fi networks only if you
  allowed it your location, as on Android; Windows' location setting applies
  too. An app that sets up a lamp or a vacuum robot may ask to connect the PC
  to the device's own network. Andruna always asks you first and names the
  app and the network. Meanwhile the PC has no internet over Wi-Fi; it goes
  back to your network when the app is done or closes. Apps never get your
  Wi-Fi passwords.
- **Camera.** Asked for the same way. Andruna's service opens the camera
  for the app, so Windows' camera privacy setting applies too.
- **Only while you use the app.** An app gets the camera, the microphone and
  your location while its window is open. When you close it, it hears
  silence, loses the camera and gets no location. A call or a recording goes
  on when the app started it while you were using it and shows a notification
  for it.
- **Contacts.** Asked for with "Allow" and "Don't allow". An app you
  allow reads the contacts Windows keeps for you (those that apps on your
  PC added to Windows' contacts; many PCs have few or none). It cannot
  change them. Andruna's service reads them for the app and keeps no copy
  on disk. Windows' contacts setting (Privacy & security, Contacts)
  applies too: when it is off, apps find no contacts, and Andruna says so.
  Apps installed before Andruna asked about contacts are asked the next
  time they want them.
- **Opening a window for a notification.** Alarm clocks and apps with calls
  may open their window at once when an alarm rings or a call comes in.
  Other apps may only after you allow it. The app's page has a switch for
  each app that asks for this.
- **Other sensitive permissions**, such as notifications, photos, music and
  other shared files, the calendar, the phone and body sensors, are asked for
  with "Allow" and "Don't allow". An app for Android 12 or earlier may show
  notifications until you turn them off on its page. An app for Android 5 or
  earlier cannot ask and gets most permissions when it is installed, as on a
  phone; Andruna still asks you before it uses the microphone or the camera.
- **Permissions that are not sensitive** are granted when the app is
  installed, as on a phone.

## An image from your PC in place of the camera

Apps that photograph a cheque, a document or a receipt need a sharp
picture, and a PC camera often cannot take one (or the PC has none). In
the Andruna app's **Settings**, under **Camera**, you can turn on
**Allow choosing an image from the PC instead of taking a photo**. It is
off by default. While it is on:

- When an app starts a camera, Andruna asks "<App> wants to use the
  camera." with **Use the camera**, **Choose an image** and **Cancel**.
  **Choose an image** opens Windows' file dialog, outside the app's box;
  the app then gets the image you chose as the camera's picture. Your
  answer holds until the app closes the camera. **Cancel** gives the app a
  camera error; if it keeps trying, Andruna does not ask again until it
  has stopped for a few seconds.
- After you choose an image, a window shows it in the camera's frame. Zoom
  in, drag it and turn it until the cheque or the page fills the frame,
  then **Use this picture**. The app gets what the frame shows.
- Apps also see one more camera, "Andruna image", even on a PC without a
  camera. Starting it goes straight to the file dialog.
- The app still needs the camera permission, asked for as before the
  setting.
- The app gets only the picture, never the file or where it is. Files
  larger than 32 MB, files that are not images, and files inside
  Andruna's own app data are refused.
- The app is not told that the picture comes from a file. Some apps check
  that a live camera is used (for example a moving face) and will still
  refuse.

## What isolation does not cover

- Andruna protects your PC from apps; it does not make a malicious app
  safe to use. Its own data inside its box, and what you type into it, is
  still the app's.
- Install apps only from sources you trust. Andruna checks that a package
  was not changed since the developer signed it, and that updates come from
  the same developer, but it cannot tell whether the developer is honest.

<!-- Sources: docs/spec/04-security.md "Isolation: one AppContainer per
package", "Honest limits, stated to users" (the first preview ships with
isolation on); crates/andruna-sysd/src/appcontainer/mod.rs (data directory
DACL, APK directory read-only, andrunaRuntime capability, "nothing falls back
to running outside the container", capabilities_for: INTERNET to
internetClient, with ACCESS_LOCAL_NETWORK also privateNetworkClientServer,
ADR 0100, 0247);
docs/plan/phase2/app-lifecycle.md (token SID checked); docs/plan/phase4/e2e.md
step 5; spike S7 docs/plan/spike-results/S7.md. File dialog:
docs/plan/phase4/clipboard-and-files.md. Permission dialog: ui/README.md
"System dialogs"; the rules: crates/andruna-pkg/src/permissions.rs `rule`, ADR
0134 (amendment of 2026-12-23). Camera, microphone, location: roadmap phase 6; camera
ADR 0151, an image in place of the camera ADR 0175. Package
trust: docs/plan/phase2/pkg.md "Signatures". -->
