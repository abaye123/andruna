# Andruna 0.1.0-alpha.6: release notes

Released on 2026-12-25. Contents are from main at `64484c97`; the installer was
built and signed from the same sources.

This is the last alpha before the beta.

**Coming from 0.1.0-alpha.4 or alpha.5:** Andruna offers this version itself
and installs it after you agree. **From 0.1.0-alpha.3 or earlier:** download
this installer and run it once. Your apps and their data stay either way.

## What's new

- **Reporting a problem is one flow**, from an icon in the app's title bar, the window's menu, the app's page or the side menu: also for an app that did not crash. Add pictures, black out what is private, and send the logs of the app and of Andruna. Pictures are public, in the GitHub issue (ADR 0261).
- **Encrypted backup of an app's data**, to a file with your own password, and back again, also on another PC. Apps that forbid backup are refused (ADR 0263).
- **What apps save is in your own folders**: Pictures, Downloads and the like (ADR 0236). Apps reach each other's files there as you allow, and galleries see them (ADRs 0255, 0256).
- **Drag files and text from Windows** onto an app's window (ADR 0241).
- **Printing** through Windows' print dialog.
- **Reading text aloud** with the voices installed in Windows. Hebrew needs a Hebrew voice in Windows.
- **Alarms** also when Andruna is closed; waking a sleeping PC is a setting, off by default (ADR 0234). Alarms and calls open their window at once (ADR 0237).
- **Camera**: apps that ask the camera app for a picture get one, and without a camera you choose an image. Focus for cameras that have it. Apps record video and make MP4 files (ADRs 0252, 0253, 0258, 0259).
- **VP8, VP9 and AV1** video plays on every PC (ADR 0257).
- **Playback at another speed** in apps that offer it, for video and speech.
- **Pictures from the camera and players straight to the graphics card**, for apps that ask for them this way (ADR 0278).
- **More installs work**: apps that install or update other apps, in parts or several at once (ADR 0211). A page says where to get apps, with a button for Aurora Store.
- **Accounts of apps** and their background sync, while Andruna runs (ADRs 0245, 0246). You choose which account an app gets.
- **Links of a site open its app** (ADR 0249).
- **A proxy and a network adapter per app** (ADR 0250).
- **Shortcuts**: an app's own shortcuts on the taskbar (ADR 0251), and a desktop shortcut when you ask for it.
- **A report center**: public reports, your own and those you follow, a sign when there is news, and anonymous replies from the program. A report can include the app's installation files, with progress in percent, where the service offers it (ADR 0266).
- **Vulkan** for apps on PCs whose graphics driver has what it takes, with a switch in Settings, Graphics; elsewhere apps use OpenGL ES as before (ADR 0265).
- **Wi-Fi for smart home devices**: with your consent each time an app joins a device's own network, and the PC returns to yours afterwards (ADR 0267).
- **Calls**: muting the microphone in an app really silences it, for all apps while that app runs (ADR 0273).
- **Apps drag things inside their own window** (ADR 0274).
- **Classic Bluetooth**: apps find, pair and talk with scales, printers and serial devices (ADR 0268).
- **Apps with several processes** run as on Android, with less work in the main one (ADR 0262), and their processes talk over local sockets (ADR 0272).
- **Screen readers**: Narrator reads and operates apps (ADR 0269).
- **Windows' touch keyboard** opens when a finger or pen taps a text field (ADR 0271).
- **Several windows of one app**, where the app opens documents or tasks of its own: up to 8 for a process (ADR 0270).
- **Check with an AI agent**: the crash window and the report page can make a folder with the redacted details of a problem and instructions, for an AI agent you already have. Andruna sends nothing itself (ADR 0280).
- **Right-to-left title bar**, and Windows' clock, week start and digits in apps.

## Your permission is asked for more

- Dangerous permissions that apps got at install are now asked for, as on Android. One page in the settings has every special access.
- The camera, the microphone and the location are for an app in use (ADR 0248). The home network is asked for (ADR 0247).
- An app that opens the microphone past Andruna is closed, and you are told (ADR 0254).

## Fixed

- **Sign in with Google in apps that use Android's Credential Manager** is answered by the built-in microG, after you choose the account in its window (ADR 0282). They said that no credential provider was found.
- **Voice input** through a speech recogniser that you install as an app, in the languages it has. The microphone needs your permission in both apps (ADR 0285). Andruna has no recogniser of its own.
- **A press that cannot open Andruna's window** says so, instead of doing nothing.
- **Search in Waze** finds places: apps that ask for internet addresses themselves get answers (ADR 0065).
- **Buttons out of reach or that did not react**: an app is told the place and size of its own window everywhere. Leumi's terms can be accepted (#145), and Tadiran's first page fits its window (#57, #111) (ADR 0279).
- **Popups and drops** go by the window's size after it changed, and apps start in touch mode as on a phone.
- **Clear cache** also clears what apps keep in shared storage.
- **Phone windows on small or scaled screens** are at least as wide as a small phone (360 dp), where the screen has room. They were as narrow as 265, narrower than any phone (ADR 0264).
- **The shape of a phone window**: with its bars it now has the shape of a phone's screen (412 x 893). It was taller and slimmer than any phone. A size you chose yourself stays (ADR 0284).
- **Google's services**: a copy the user installed kept ours out without a word. Andruna now says so, and installs its own once the other is removed.
- **Crash reports** say much more: faults below an app's code, the memory and registers, and where in an arm64 app the call came from.
- **Apps with libraries made with Go** no longer end when they start (tried with Feeder).
- **arm64 apps** that handle faults themselves go on instead of ending.
- **Large arm64 apps take less memory**: Waze about 2.7 GB after its start instead of 4.9.
- An app opened at the very moment it closes opens; the start could be lost.
- A new window of a running app could hang for 10 seconds and restart the app.
- Music goes on when its window is closed while Windows is slow to show its media controls.
- While a window is resized, an app no longer gets the new size together with the settings of the one before.
- **arm64 apps that unpack or check their own code** no longer crash at start (for example Mercantile Business, #132).
- **Apps with packed code on x64 PCs** start (Anker soundcore 5, #51, #64, #108, #143): system calls in code they unpack, copy or write themselves reach Andruna, and ART has the separate libraries Android has (ADR 0281). Checked up to its terms of use.
- **Apps without a window of their own yet** are told that the PC has a touchscreen, where it has one.
- **Players** get titles, covers and durations of media files (ADR 0277).
- **Symbolic links** (ADR 0275) and **system commands** from toybox (ADR 0276) work for apps on every PC.
- **Keys typed while the screen changes** reach the new screen.
- **Closing one window** leaves the others that close time to save.
- **Clear data and uninstall** end the app's browser first, so no files stay behind.
- **An app you stopped** does not come back for a request from before the stop, and a service started in the background always gets its work.
- Missing parts that ended apps: text direction natives, raw system calls in copied or generated code, a camera preview without a surface.
- Passwords, tokens, cookies, keys and positions on the map are removed from a report before it is sent.
- Andruna's own log lines no longer hold what an app plays (titles, artists, pictures), the names of its shortcuts and windows, the sites it opens in Windows, or the names of files. Earlier versions wrote some of these, and a report carries the log. What an app itself prints is still in the log.

## Good to know

- **Pango does not work yet** (#149): its protection component ends it at start. We do not get around apps' protections.
- Google's own Play services and Services Framework cannot run as apps in Andruna. It says so when you install them and leads to its own replacement.
- Vulkan was tried on one Intel graphics card only. Turn it off in Settings if an app draws wrongly.
- Wi-Fi joining and classic Bluetooth were tested against simulated adapters, not yet against devices. Please report what happens with yours.
- Narrator, the touch keyboard and several windows were tested by programs, not yet by people, and not on several monitors.
- Sign in with Google through Credential Manager was tested with test apps and microG, not yet with a real account in a real app.
- Voice input was tested with a test recogniser only, not yet with a real one.
- A backup was not tried on an exFAT stick or a second PC.
- Behind a filter that replaces certificates, Aurora Store's anonymous sign-in does not work: Aurora accepts only its own server's certificate.
- Aurora Store may say that an app has no version to download. Google decides this by the device model, and Andruna tells apps the real model of your PC, which Google does not know. In Aurora Store, open the spoof manager, choose a phone (Google Pixel 9a worked in our test) and sign in again. This changes only what Aurora Store tells Google; other apps still see your PC's real model.

## Thanks

- @dudua99, for 25 contributions to this version.
