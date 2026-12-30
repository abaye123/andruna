# What works and what does not yet

[עברית](../he/status.md) | [User guide](README.md)

State of version 0.1.0-alpha.6; what is new in it is in the
[release notes](../../release/RELEASE_NOTES-0.1.0-alpha.6.md). This
page is derived from the project's plan documents; each line names its
source in a hidden comment. When a plan document changes, this page is
updated with it.

## In one sentence

You can install Andruna, install Android apps into it and open them: each
app runs in its own window on your desktop, isolated from your files and
from other apps, with sound, web pages inside the app and native code. Many
open-source apps work, and apps can use your PC's location, Bluetooth
and camera after you allow it, and the sensors your PC has (such as the
accelerometer and the light sensor). microG runs by default, so apps find
Google Play services: push messages and fused location without an
account, and Google sign-in and licence checks once you sign in on the
Google page (you can turn microG off there); Play Integrity, SafetyNet
and Play Billing do not work. Stores and other apps can install apps
after you confirm, and Andruna updates itself after asking you. This is
an alpha: expect problems.

<!-- Installed product: docs/plan/phase4/e2e.md "The framework in the
installer"; release candidate checks: docs/release/preview-checklist.md.
Windows: ADR 0085, 0086. Sound: ADR 0114, 0115. WebView: ADR 0116, 0117.
Native code: ADR 0112, 0113, 0118. -->

## Apps we tested

We test Andruna with 49 open-source apps from F-Droid that have no native
code, and 11 that have native code. In the latest runs (x64):

- **49 apps without native code:** all install, open their window and
  keep running while text is typed into them. 17 of them
  were also used end to end, each for one task, checked by what the app
  shows:
  - **writing:** a note written in Notally and Notes, a file created and
    saved in Markor and in Editor, an entry edited in Diary (which shows
    it in a web view);
  - **lists:** a task added in Todo List, a habit created in Loop Habit
    Tracker, an app's activities listed in Activity Launcher;
  - **tools:** a sum computed in ArityCalc, two euros converted in
    Currency, a counter created in Simple Counter, the stopwatch started in
    Clock and Giant Stopwatch, Coffee switched on;
  - **drawing and games:** a stroke drawn in Pocket Paint, a picture
    opened in AnDraw, tiles moved in 2048.

  Flowit opens and responds to taps; its first level was not reached in
  our test.
- **5 apps with native code for x64:** all five open their window and keep
  running (among them RetroArch and GLXY, which run their native code).
- **6 apps with native code only for 64-bit ARM, on an x64 PC:** all six
  open and keep running through Andruna's ARM translation (Compose,
  Flutter and Python apps among them), TIC-80 with its OpenGL ES 1 code
  too.
- **Two more apps:** DirGo (a map app) and Mailtice open their window
  and keep running.

"Keeps running" does not mean every feature of these apps was tried; see
the known issues below.

<!-- docs/plan/phase3/app-sweep.md "Wide sweep: 49 apps" (49 install, 42
first frames, 41 survive typed input; median 1.7 s to the first frame;
the release candidate of 9909fbd: 49 of 49 to their first frame and
through typed input, preview-checklist.md R5),
"Usable end to end", "Currency and FOSDEM", "Hebrew layout keys and
Diary", "Usable apps of the wide sweep" (AnDraw, Simple Counter, Todo
List, Clock, Notes), "Alpha use run" (17 of 20 scripted apps usable on
main 87da1e8); docs/plan/phase5/native-libraries.md "The native
sweep after the blockers" (5 of 5) and "arm64-only F-Droid apps on x64"
(6 alive, TIC-80's library not loaded: glBlendFuncSeparateOES missing).
App lists: tests/app-sweep/apps.toml, native-apps.toml. DirGo and
Mailtice: the maintainer's run on main c88952d (first frame, stay up);
DirGo also in ADR 0140. -->

## What works

| Area | What you can do |
| --- | --- |
| Installing Andruna | One installer for x64 and ARM64 PCs, per user, without administrator rights. It picks the build for your processor and prepares Android's runtime and framework for your PC while it installs. |
| Installing apps | `.apk` files and the bundle formats `.apks`, `.xapk`, `.apkm` and `.zip` (not encrypted). Andruna checks the developer's signature, shows the app's name, icon, version, certificate and requested permissions before installing, and compiles the app for your PC. While it installs, the dialog shows each step (copying, checking the signature, native libraries, preparing the app for your PC, finishing) with how far it is; preparing the app shows a moving bar, because that step cannot tell how far it is. Cancel stops the install and removes what it wrote. Stores and other apps can install, update and uninstall apps too: Andruna asks once whether to allow the app to install apps, and then confirms every install with you. **Where to get apps** in the library names places to get apps, and can download and install Aurora Store, a store app made by others. |
| Opening apps | From the Start menu or the Andruna library. Each app opens in its own window with a title bar. A window in the app's colors, with its icon, shows at once while the app starts. |
| App windows | Every app window can be resized, snapped and maximized. Apps that support it adapt to the new size; apps that do not keep their layout, centered or scaled down. A new window opens by default in the shape of a phone's screen (412 x 893, with its bars; smaller when the screen has less room); you can choose another size (phone or tablet, portrait or landscape, or large) for all apps or per app, and Andruna remembers where you last left each app's window. The title bar takes the app's color, with text and buttons chosen for contrast; a setting brings back the Windows look for all apps. In right-to-left languages the title bar is mirrored. |
| Several windows of an app | An app that opens another document or task shows it in a window of its own beside the first, up to 8 windows; a switch on the app's page keeps everything in one window. This is new, and only our automatic tests have tried it. |
| Screen readers | Narrator and other Windows screen readers can read an app's window and use it: buttons, text fields, lists, check boxes, sliders and web pages, as far as the app describes them for Android's own screen readers. This is new, and we have not yet tested it by ear. |
| Dialogs and menus | An app's dialogs, pop-up menus and drop-down lists open in its window and take input. |
| Graphics | Apps that draw through `SurfaceView`, `GLSurfaceView` or `TextureView`, or with OpenGL ES from native code, show their content in the window. Games and other apps can also draw with Vulkan where the PC's graphics driver has what it takes; a switch in Settings turns it off. |
| Input | Mouse, touch, keyboard and text typing, including Hebrew with the Windows keyboard layout. On a tablet without a keyboard, tapping a text field opens Windows' touch keyboard, and the app makes room for it. On a precision touchpad, pinching zooms and two fingers scroll. For games that take only touch, the arrow keys can steer the game's on-screen stick (off by default, on the app's page). |
| Drag and drop | You can drag files (up to 500) and text from Windows onto an app's window, when the app takes them; it can read only what you dropped. Apps that let you drag things inside their own window work too. |
| Sound | Apps play sound through Windows: music and media players, game sounds and tones, and audio files (WAV, MP3, AAC, FLAC, Ogg Vorbis and Opus). Each app has its own entry, under its name, in the Windows volume mixer. When an app changes its media volume it changes your PC's volume, as on a phone; media apps pause or lower their sound for each other as on a phone. Apps that offer another playback speed play sound and video at it. |
| Video and media | `MediaPlayer`, `MediaCodec` and `MediaExtractor` decode audio and video with the decoders Windows has (H.264 and the common sound formats; HEVC when its Windows extension is installed) and with Andruna's own for VP8, VP9 and AV1, on every PC, from files and from the internet; video plays in the app's window. Apps can also make video and sound files (H.264 and AAC in MP4), for example to shorten a video before sending it. |
| Reading aloud | Apps that read text aloud use the voices installed in Windows, on your PC. Hebrew needs a Hebrew voice in Windows. |
| Voice input | An app that listens to speech uses a speech recogniser that you installed as an app, in the languages it has. Andruna has none of its own. The microphone needs your permission in both apps. Tried with a test recogniser only so far. |
| PDF documents | Apps that show PDF documents in their own viewer (with Android's `PdfRenderer`: invoices, tickets, manuals, statements) show the pages inside the app, rendered on your PC as on a phone. |
| Printing | An app's print button opens Windows' print dialog, where you choose the printer, the paper, the copies and the pages. |
| Camera | Apps see your PC's cameras (front and back) after you allow the camera, through Android's older camera interface and the newer one (Camera2, CameraX): preview, analysing frames, taking pictures and recording video. Andruna asks with the same dialog as for the microphone. An app that asks the phone's camera app for a picture gets it from a camera window of Andruna. Cameras with a focus motor focus for apps; this was not tried with a real one yet. Windows' camera privacy setting for desktop apps applies. |
| Camera: an image from your PC | When you turn on **Allow choosing an image from the PC instead of taking a photo** (Settings, Camera; off by default), apps that take photos, for example of a cheque or a document, can get an image file you choose instead. Andruna asks when an app starts a camera ("Use the camera", "Choose an image"), and offers one more camera, "Andruna image", also on a PC without a camera. You can zoom, move and turn the image before the app gets it. The app gets only the picture, never the file. Some apps check that a live camera is used and will still refuse. |
| Permissions | As on Android, an app has to ask before it uses something sensitive: the microphone, the camera, your location, nearby devices, contacts, notifications, photos and other shared files, and more. You can take each back on the app's page. The camera, the microphone and the location work only while you use the app. Apps made for Android 17 or later also ask before they reach devices on your home network. **Special access** in Settings shows which apps may reach all files, draw over other apps, install apps and the like. |
| Shared storage | What apps save is in your Windows folders, in a folder per app. After you allow it, a gallery, music player or file manager also sees the files of your other Android apps; before it changes or deletes one of them, Andruna asks you. Your files outside the `Andruna` folders are not shown ([Where your data lives](data.md)). |
| Microphone | Apps can record from your PC's microphone after you allow it: Andruna asks with an Android-style dialog ("While using the app", "Only this time", "Don't allow") the first time an app asks. When an app mutes the microphone, for example in a call, no Android app hears it until it is turned on again or that app is closed; other Windows programs are not affected. |
| Location | Apps can ask for your location: Andruna asks with the same kind of dialog, where you can also allow only an approximate location. An app that wants your location also while you do not use it asks for that separately. The position comes from Windows' location service. When Windows has none, you can choose a location by hand, from an offline list of cities or on a map, for one app or for all apps. Apps that ask Google Play services for the location get it from Andruna in their own name, with the same permission and chosen place. The `gps` provider exists on every PC; without a GPS receiver it gives Windows' position with its true accuracy. |
| Contacts | Apps can read the contacts Windows keeps for you after you allow it: names, phone numbers, e-mail and postal addresses, organizations and pictures, as far as Windows has them. Many PCs have few contacts in Windows or none. Windows' contacts privacy setting applies. |
| NFC cards | With a contactless smart card reader connected by USB before Andruna starts, the app in front can read cards and exchange commands with them. Without a reader, apps see a phone without NFC. |
| Bluetooth | Apps can use your PC's Bluetooth after you allow "nearby devices": they see the paired devices and which headphones or speakers are connected, scan for Bluetooth Low Energy devices and talk to them. They can also find classic Bluetooth devices such as scales, printers and car adapters, ask Windows to pair with one (Windows asks you), and exchange data with it. This part was not tried with real devices yet. Apps cannot switch Bluetooth on or off; Windows' settings do that. |
| Media controls | A playing app shows in Windows' media controls with its title, artist and artwork; the media keys and Windows' buttons control it. |
| Web pages inside apps | Apps that show web pages (Android's WebView) show them through Microsoft Edge WebView2, with scripts, links, cookies, typing (also Hebrew), file choosing and downloads. |
| Links | A link to a website that an app opens goes to the Android app the website names as its own, if you have it. A web link, an e-mail address, a phone number or a store link that no Android app handles opens in the Windows program registered for it (your default browser, your mail program). Only the app you are using can open one, and link types that could run a script or open a file on your PC are refused. |
| Language | Apps use the preferred languages you set in Windows, in the same order, with right-to-left layout for Hebrew. An app's own language choice is kept. Windows' 12 or 24 hour clock, first day of the week and digits apply too. |
| Confirming it is you | An app that asks for a fingerprint, a face or the screen lock shows Windows Hello's dialog over its window, and can keep keys that work only after it. This needs a Windows Hello PIN set up in Windows. |
| Accounts of apps | Apps can keep an account in Andruna and use it for several apps of the same maker; another app sees it only after you or the account's app allowed it. Accounts sync in the background while Andruna runs. **Accounts** in Settings lists them, which apps see them, and removes them. |
| Native code | Apps with native libraries for x64 run them on x64 PCs. Apps whose native code is only for 64-bit ARM run on x64 PCs through Andruna's translation, which is slower than native code (see below). On ARM64 PCs, 64-bit ARM code runs directly. |
| Notifications | An app's notifications appear as Windows notifications; clicking one opens the app. Short messages ("toasts") appear as a bubble at the bottom of the app's window. Alarm clocks and apps with calls can open their window at once when an alarm rings or a call comes in; other apps only after you allow it. |
| Alarms and scheduled work | Apps can set alarms and schedule work. An alarm or reminder also goes off after you closed the app and Andruna stopped, while you are signed in to Windows; less urgent ones may come up to an hour late. Scheduled work runs while Andruna runs. |
| Internet and Wi-Fi | Apps with Android's Internet permission can reach the network, including HTTPS, using the certificates Windows trusts; certificates you or your organization added to Windows (for example a filtering service's) also count as certificates you added on the phone, and certificates Windows blocks are blocked. Apps use the proxy set in Windows, including a proxy that runs on this PC and automatic proxy configuration; on an app's page you can give it a proxy of its own (HTTP or SOCKS5, with a user name and password if needed; also for all of its connections), none, or one of the PC's network adapters. Apps that ask about Wi-Fi see whether your PC is connected and its address, and with the location permission also the names of the networks in range. An app that sets up a smart device can connect the PC to the device's own Wi-Fi network for a while, after you agree; this is not tested with real devices yet. Apps can find services on your local network, such as printers and TVs, and announce their own, through Windows' discovery service. |
| Staying awake | An app that keeps the screen or the PC awake (a wake lock) keeps Windows awake while it holds it. Battery saver in Windows is power save mode for apps. |
| App keys | Apps can keep keys with Android's key store; Andruna protects them with your PC's TPM when it has one. |
| Clipboard and files | Apps use the Windows clipboard, and can ask you to pick a file with the Windows file dialog. |
| Downloads | Downloads that apps hand to Android's download manager go on after the app closes, with a notification that shows the progress. A download that breaks off is tried again, and goes on from where it stopped when the website allows it. A downloaded app can be installed after your confirmation. |
| Sharing | An app's share opens a list of the Android apps that can take it, with Windows' own share window as the last choice. |
| Start menu | Each installed app gets its own Start menu entry with its icon, and an entry in Windows "Installed apps". The app's own shortcuts are in the menu of its taskbar button (right click). A shortcut on the desktop is made only when you ask for it, while installing or on the app's page. |
| Backing up an app | On an app's page you can save its data to a file, encrypted with a password you choose, and restore it, also on another PC where the app is installed. Apps that forbid backup, as many banks do, are refused. Nobody can recover a lost password. A restore on a second PC was not tried yet. |
| Removing apps | From the app's page in Andruna, or from Windows "Installed apps". You can keep the app's data. Clearing an app's cache or data is on its page too. Clearing an app's data or removing it also removes its notifications, alarms, scheduled work and shortcuts. |
| Installed from Google Play | On an app's page you can set the app as installed from Google Play, for apps that refuse to start otherwise. It cannot change checks made on Google's servers (Play Integrity, licence checks), so most banking and payment apps will still refuse. Changing it sends an anonymous report ([Terms](terms.md), [Privacy](privacy.md)). |
| The Andruna app | Library with search, app page, Diagnostics (including how app keys are protected on this PC) and Settings, in English and Hebrew, light and dark. |
| Isolation | Every app process runs in its own Windows AppContainer, separate from your files and from other apps. Network access follows the app's Android Internet permission; the microphone is opened by Andruna's service for apps you allowed ([Privacy](privacy.md)). |
| Problems | A crash dialog that explains what happened, and **Report a problem**, from the window of any app or from the Andruna app, with pictures and logs, which shows you what will be shared and then sends it for you as a public GitHub issue, or prepares one for you to file yourself ([Reporting a problem](reporting-problems.md)). **Check with an AI agent** makes a folder with the details of the problem for an AI agent you already have; Andruna itself sends nothing for this. |
| Report center | The public reports about Andruna, your own and those you follow, with a sign when someone answers. Replies you send from there are public and carry no name ([Reporting a problem](reporting-problems.md#the-report-center)). |
| Background use | An app that plays music, navigates or downloads goes on after its window is closed, and Andruna shows it with a Stop button. Other closed apps are kept for up to ten minutes, four at most, so that they open faster; they are ended earlier when the PC is short of memory. With "Closing a window with X ends the app" in the settings (off at first), such an app ends as soon as its last window is closed; alarms and messages can still start it. Andruna's service starts with the first app and stops by itself 45 seconds after the last app and the Andruna app were closed, also when closed apps are still kept. |
| Updating Andruna | From 0.1.0-alpha.4 on, Andruna looks for a newer version and [updates itself](install.md#update-to-a-newer-version) after asking you. From 0.1.0-alpha.3 or earlier, install the newer version over it by hand once; your apps and data stay. |
| Removing Andruna | A clean uninstall that asks whether to keep your apps and their data. |

<!-- Installer and runtime: installer/README.md; e2e.md "The framework in
the installer". Formats and checks: docs/plan/phase2/pkg.md; ui/README.md
"Install dialog". Windows and sizes: ADR 0085, 0086, 0109, 0110.
Phone shape and small screens: ADR 0264, 0284. Several windows: ADR 0270.
Dialogs: ADR 0108. Graphics: ADR 0120, 0121; GLUtils merge f06f524;
Vulkan: ADR 0265. Drag and drop: ADR 0241, 0274. Printing: ADR 0242.
Reading aloud: ADR 0239. Voice input: ADR 0285. Playback speed: ADR 0114 "Speed and pitch", ADR
0150 amendment of 2026-12-23.
Input: merge fe077da; app-sweep.md "Hebrew layout keys and Diary".
Sound: ADR 0114, 0115, 0126 (Ogg Vorbis and Opus decoders, ducking);
crates/andruna-sysd/tests/audio_app.rs. Microphone: ADR 0134 (runtime
permission RECORD_AUDIO, capture brokered by sysd, loopback never), 0273.
Media controls: ADR 0133. WebView: ADR 0116, 0117,
docs/plan/phase6/webview.md (Diary in app-sweep.md). Native code: ADR
0112, 0113, 0118, 0119, docs/plan/phase5/native-libraries.md.
Notifications and toasts: ADR 0096; windows opened at once: ADR 0237. Alarms: ADR 0104, 0105, 0234. Internet:
ADR 0095, 0100, 0101, 0111, 0127 (Windows trusted roots as the CA store).
Wi-Fi: ADR 0124, ADR 0267. Power: ADR 0123.
Keys: ADR 0091. Clipboard and file picker: ADR 0073, 0074, 0090. Clear
data: merges 7a60ac4, 4bfa0b8. Isolation: ADR 0100, 0101, 0134.
Problem reports: ui/README.md "Diagnostics", merge ca1182a. Idle stop:
ADR 0132. Video and media: ADR 0150, 0257, 0258, 0259. PDF documents: ADR 0168
(crates/andruna-sysd/tests/pdf_app.rs). Camera: ADR 0151; media store:
ADR 0128 amendment; Camera2: ADR 0156
(crates/andruna-sysd/tests/camera2_app.rs); the camera window: ADR 0240;
focus: ADR 0253. An image in place of a camera: ADR 0175, 0252.
Permissions: ADR 0134 (amendment of 2026-12-23), 0203, 0247, 0248;
crates/andruna-pkg/src/permissions.rs `rule`. Starting window: ADR 0165.
App window below the title bar and its color: ADR 0163, 0166. Links: ADR
0160. Language: ADR 0139 amendments of 2026-12-03 and 2026-12-04. Windows
Hello: ADR 0169 (crates/andruna-sysd/tests/hello.rs). Sending a report:
ADR 0161. Shared storage and all files access: ADR 0146 and its
amendment, 0236, 0255, 0256 (crates/andruna-sysd/tests/shared_media_app.rs). Proxy and CA stores: ADR 0148. Installed from Google Play: ADR
0174. Installs by apps: ADR 0211. Touchpad: ADR 0217. Touch keyboard: ADR 0271. Location through
Google services and the gps provider: ADR 0209, 0210. Network service
discovery: ADR 0212. Updates: ADR 0193. Site links: ADR 0249. Where to get
apps: ADR 0244. Accounts and sync: ADR 0238, 0245, 0246. Downloads: ADR 0220
(amendment of 2026-12-23). Shortcuts: ADR 0243, 0251. Backup: ADR 0263.
Reports, report center, AI agent: ADR 0261, 0266, 0280. -->

## What does not work yet

| Area | State in this version | Planned |
| --- | --- | --- |
| **Google services: gaps** | Through microG, on by default: push messages and fused location, and with a Google account Google sign-in and licence checks. Without an account microG still registers the PC with Google ([Privacy](privacy.md)). Google's own Play services and Play Store are not offered; Play Integrity, SafetyNet, Play Billing and Widevine do not work, so most banking and payment apps that rely on them refuse. | Later |
| Camera: gaps | Choosing a point to focus on, flash, zoom and time-lapse video are not there yet. A camera without a focus motor, like most built-in ones, has a fixed focus. | Phase 6 |
| Links: gaps | Links from Windows open an Android app only through the app's own link scheme (for example the return from a sign-in in the browser), after the browser asks. Web addresses (https) in the browser stay in the browser; when an app opens one, the app its website names opens. | Later |
| Downloads: gaps | When a website does not allow going on, a download that broke off fails, and the app has to start it again. There is no Downloads app. | Later |
| Sharing: gaps | Windows programs cannot share to Android apps yet. | Later |
| Drag and drop: gaps | Nothing can be dragged out of an app, to Windows or to another app. Folders are not taken, nor are attachments dragged out of a message in a mail program. | Later |
| Printing: gaps | There is no preview. Pages are printed as pictures, so text in a PDF file made this way cannot be selected or searched. | Later |
| NFC: gaps | No NDEF tags, no card emulation, and a card does not open an app by itself. | Later |
| Windows Hello: gaps | Windows' dialog always offers the PIN, so an app that asks for a fingerprint or a face only may get a PIN. Apps that insist on a "strong" biometric are told this PC has none. | Later |
| Sensors: gaps | Apps get only the sensors Windows reports on your PC (accelerometer, gyroscope, compass, light, orientation, hinge angle, step counter); most PCs have few or none. Sensors Android computes in software (gravity, linear acceleration) and the device posture are not offered. | Later |
| Bluetooth: gaps | Advertising and acting as a Bluetooth LE device are not there yet; headphones and speakers work through Windows itself. | Later |
| Location: gaps | No address lookup (geocoder), geofences or satellite details. | Later |
| Contacts: gaps | Apps cannot add, change or delete contacts. Contact groups and your own profile are empty. | Later |
| Permissions: gaps | You cannot allow only some photos: an app gets all those your other Android apps saved, or none. An app's kinds of notifications cannot be turned off one by one, only all together. | Later |
| Native code: gaps | Apps that need the NDK's neural network library do not load their native code, and apps that use the camera only from native code find none. Vulkan was tried on one Intel graphics processor only. Translated 64-bit ARM code on x64 is several times slower than native code in compute-heavy work (about 4 to 6 times in our measurements); app start is not noticeably slower. | Phase 5 |
| Alarms while the PC sleeps | An alarm wakes a sleeping PC only when you turn that on in the settings; it is off by default. Otherwise one that came due while the PC slept, was off or you were signed out goes off when you use the PC again. | Later |
| Graphics processor choice | The app page shows "Not available yet". | Later |
| Reinstalling over kept data | If you uninstall Andruna, keep your apps, and install Andruna again, the apps' Start menu entries are not recreated. | Later |
| Developer tools (`adb`) | Not available. | Later |

<!-- Google services: docs/spec/07-google-services.md; roadmap phase 7
(microG deferred, maintainer decision 5fbf1f6). Camera: ADR 0151, 0156
(no flash or zoom), 0253 (no focus areas), 0259 (no time lapse). Links: ADR
0160, 0249 (web links in the browser stay there). Windows Hello: ADR 0169
"Consequences". Sensors: ADR 0167 (only the sensors Windows reports;
"Consequences"). Bluetooth:
ADR 0135 "Not yet", ADR 0268. Location: ADR 0136 "Consequences" (not done:
geocoder, geofences, GNSS status). Permissions: ADR 0255 (selected photos),
quality-debt.md "No screen for an app's notification channels". Drag and
drop, printing: ADR 0241, 0274, 0242 "Consequences". Native gaps: native-libraries.md "Not
done"; ADR 0265 (Vulkan); translation speed: ADR 0118
amendment (merge 650747d: compute 5.5x to 3.8x native),
native-libraries.md (first frames within the run-to-run spread). Alarms: ADR 0105, 0234. GPU choice:
ui/README.md "App page". Updates: ADR
0193. Reinstall: e2e.md "Not done / not verified". adb: 01-product.md P-40.
Links from Windows: ADR 0199.
Downloads: ADR 0220 (amendment of 2026-12-23: ERROR_CANNOT_RESUME). Sharing: ADR 0229. NFC: ADR 0230. Joystick: ADR 0228.
Contacts: ADR 0231.
NDK media and camera libraries: ADR 0198; quality-debt.md "Missing public
libraries". -->

## Known issues

- **Some apps start slowly the first time.** Opening the first app after
  Android's services started takes several seconds; later apps open in
  about one to two seconds. After Andruna's service stopped (45 seconds
  after the last app), the next app is a "first app" again.
- **Some apps crash or stop working.** In our latest runs a few apps of
  the 49 end at start or do nothing on some actions. For example, Track
  Work Time stops answering after it restarts its own screen, and FOSDEM
  does not load its schedule. Please report what you find
  ([Reporting a problem](reporting-problems.md)).
- **Pango does not start.** Its protection component ends it when it starts
  ([issue 149](https://github.com/abaye123/andruna/issues/149)). Andruna
  does not get around the protections of apps.
- **Not every feature of the tested apps was tried.** Our tests open each
  app, type, and for some apps do one task; they do not go through every
  screen.
- **Installing Andruna can be slow with an antivirus.** The installer may
  take up to a minute while the antivirus scans the new files. Installing
  an app usually takes a second or two.
- **"Unknown publisher" warning.** Andruna is signed with the project's own
  certificate, which Windows does not know. Windows SmartScreen may warn
  before the installer runs. See [Installing Andruna](install.md).
- **Signatures.** APK signature schemes v1, v2, v3 and v3.1 are checked.
  Scheme v4 is not supported yet. RSA, EC and DSA keys are verified.
- **Tested machines.** x64 was tested on a development PC and on CI
  machines; ARM64 only on CI machines, not on a physical ARM64 PC. The
  app tests above ran on x64.
- No `media_metrics` service.
- This guide has no screenshots yet.

<!-- Start times: app-sweep.md "Wide sweep: 49 apps" (median 1.7 s, 1.0 to
5.1 s to the first frame, the first including the system server's start).
Idle stop: ADR 0132. Crashes and blockers: app-sweep.md "Wide sweep"
"Blockers left" and "Alpha use run" (Track Work Time's main thread does
not answer after its relaunch; FOSDEM's update does not start; Teyin has
no shared storage); Pango: issue 149, ADR 0283 "Context"; Flowit's crash after its first frame was fixed by
merge f7ba054 (ANGLE context check) and it takes taps in the alpha use
run. Slow installs: e2e.md
"Times". Certificate: installer/README.md "Signing". Signatures: pkg.md.
Tested machines: e2e.md "In CI on x64 and ARM64"; app-sweep.md "Not done /
next" (arm64 not run). -->
