# The Andruna app

[עברית](../he/manager.md) | [User guide](README.md)

The Andruna app (in Start: "Andruna") is where you install and manage
Android apps. Its pages are on the left: **Library**, **Google**,
**Passwords**, **Extra components**, **Report a problem**, **Report center**,
**Diagnostics** and **Settings**.

Andruna's work is done by a background service, the Andruna service. It
starts when you open the Andruna app or an Android app, and stops by itself
45 seconds after the last of them was closed and none works in the
background. If the service is not running or
does not answer, the pages say so instead of showing an empty list.

## Library

- Your installed apps, with icon, name, version and size, sorted by name.
- **Search apps** filters the list.
- **Install APK**, or drag a package file onto the page, opens the install
  dialog ([Installing an Android app](installing-apps.md)).
- **Where to get apps** names places others run, and can download and install
  Aurora Store. Andruna does not check what they offer.
- An app that goes on working without a window, for example one that plays
  music, says "Running in the background".
- Choose an app to open its page.
- **More actions** (the button with three dots, or a right click on the app)
  opens a menu with **Open**, **Report a problem** and
  **Uninstall**.

## App page

- **Open** starts the app in its own window.
- **Running in the background**, with a **Stop** button, shows while the app
  works without a window. Stop ends it until you open it again.
- **Window size**: the size this app's window opens at ("Use default", or
  a phone or tablet size, portrait or landscape, or large), and **Reset
  saved size** to forget where you last left it.
- **Open documents in separate windows**: an app that opens another document
  or task shows it in a second window beside the first (on by default). Turn
  it off to keep everything in one window.
- **Pin to Start** makes sure the app's Start menu entry exists and tells
  you how to pin it: Windows lets only you pin apps.
- **Add to desktop** puts a shortcut to the app on the desktop, or removes it.
- **Permissions**: what the app asks for, with switches to allow it or take it
  back.
- **Network**: a proxy and a network adapter for this app
  ([Permissions and isolation](permissions-and-isolation.md)).
- **Websites**: whether links to the app's own websites open it, and which
  websites confirmed that the app is theirs.
- **Storage**: the size of the app and of its data, and when it was
  installed. **Clear cache** deletes the app's temporary files.
  **Clear data** closes the app and deletes all of its data: files,
  settings, accounts and saved keys. It then starts as if newly installed.
  **Back up data...** and **Restore data...** save the data to an encrypted
  file and bring it back ([Where your data lives](data.md)).
- **Window size**: the size the app's window opens at, and "Reset saved
  size" when Andruna remembered where you left it.
- **Diagnostics** opens the Diagnostics page for this app.
- **Uninstall**, with "Keep the app's data". The app's saved passwords
  stay for a reinstall; tick "Delete the passwords saved for this app too"
  to remove them.
- **Graphics processor** shows "Not available yet".

## Google

- **What runs now**: **microG** (the default, with or without a Google
  account: apps can receive push messages and use fused location, and
  with an account sign in with Google and check their licence) or **No
  Google services** (apps see no Google services, as on a phone without
  them). microG is free software that stands in for Google's services.
  Your choice takes effect at once and is kept; choosing **No Google
  services** stops microG. Even without an account microG contacts
  Google, and the page says what it sends (see [Privacy](privacy.md)).
- **Sign in** opens Google's own sign-in page in a window. Your password
  goes only to Google; Andruna never sees it. While the page is open you
  can **Cancel sign-in**. Once you are signed in, the page shows the
  account's address, **Open microG settings** and **Sign out**, which
  removes the account from this PC; microG keeps running without it.
  Signing in while **No Google services** is chosen turns microG on.
- **Google's own services** (Google Play services and the Play Store) are
  shown as "Later, experimental" and cannot be turned on in this version.
- **Not available with any choice**: Play Integrity and SafetyNet, Play
  Protect certification, Play Billing and Widevine do not work in
  Andruna, with or without an account, and the page says why. Apps that
  rely on them, most banking and payment apps among them, will refuse to
  run or will offer less.

## Passwords

After you sign in to an app, Andruna asks whether to save the user name and
the password. The next time, when you are in the app's sign-in field, a
small list headed "Passwords saved in Andruna" shows the saved user names
under it. Choose one, confirm with Windows Hello, and both fields are
filled. For the same app Andruna does not ask for Windows Hello again
within five minutes. If Windows Hello is not set up, choosing is enough.

- A saved password is offered only to the app it was saved in. An app of
  the same name from another developer is not offered it.
- **Save and offer passwords** switches all of this on (as it is at first)
  or off. Switching it off deletes nothing.
- **Show** and **Copy** always ask for Windows Hello, and need it set up. A
  copied password stays out of the clipboard history and is removed from
  the clipboard after a minute.
- **Edit** changes what Andruna saved, not your account in the app.
- **Delete** cannot be undone.
- **Never asked about** lists the apps you answered "Never for this app";
  **Ask again** takes one off the list.
- One-time codes, payment cards and the fields for a new password are not
  filled. An app can keep its fields out of this, as some banks do: then
  there is no list and no question to save.
- Sign-in pages that an app shows as a web page are not filled yet.

## Extra components

Packages of apps that Andruna offers as an addition, for example for speech
recognition. No packages are offered yet; the page says so, and then connects
to nothing.

- Each package shows what is in it, its size, its licence and where its
  source code is. **Download and install** gets it and checks that it is
  exactly what Andruna's developer signed. If anything differs, nothing is
  installed.
- Each app in it is installed like any other: you see its permissions and
  confirm. If you decline one, the apps this installation had added are
  removed again.
- **Cancel**, or leaving the page, stops a download. **Continue** goes on from
  there, also after a restart; **Delete the download** frees the space.
- **Update** appears when there is a newer version. **Remove** uninstalls the
  apps the package brought, with their data, and names them first. Apps you
  had before stay.
- Apps that turn speech into text use the recogniser that was installed
  first. There is no setting yet to choose another.
- Google does not let others give out its apps, so they are not here; the
  page leads to **Where to get apps**.

## Report center

The public reports about Andruna and the answers to them, your own reports
and the ones you follow, and a place to reply
([Reporting a problem](reporting-problems.md#the-report-center)).

## Diagnostics

- Whether the Andruna service runs.
- **App keys**: whether the apps' keys are kept in the PC's security
  chip (TPM) or protected by Windows ([Privacy](privacy.md#app-keys-and-app-data-on-your-disk)).
- **Recent app crashes**, explained in plain language.
- **Missing functions**: parts of Android that Andruna does not provide yet
  and that an app called, most-called first. This helps us decide what to
  build next.
- **Logs**: the last 200 lines of the service log and the apps log, and
  **Open logs folder**.
- **Report a problem** opens the report page
  ([Reporting a problem](reporting-problems.md)).

## Settings

- **Language**: as Windows, Hebrew or English. A change asks you to restart
  Andruna; in Hebrew the whole window is laid out from right to left.
- **Theme**: as Windows, light or dark.
- **Vulkan for apps**: on. Turn it off if games show a wrong picture, freeze
  or close; it applies the next time an app starts.
- **Alarms wake the PC from sleep**: off. Turn it on if an app's alarm clock
  should also ring while the PC sleeps.
- **Special access**: which apps may draw over other apps, reach all files,
  install apps and the like, with a switch for each.
- **Accounts**: your Google account and the accounts of your apps, and which
  apps see them.
- **About**: the version, the processor architecture, the service state,
  and **Third-party notices** (the licenses of the components Andruna
  includes).

## Windows Andruna shows for apps

- **Crash dialog.** When an app stops unexpectedly, a small window says
  which app stopped and why, with **Open again**, **Send report** and
  **Check with an AI agent** (see
  [Reporting a problem](reporting-problems.md)) and **Close**.
- **Permission requests.** When an app asks to use the microphone, the camera
  or your location, Andruna asks you in its own window: "While using the app",
  "Only this time" or "Don't allow" (for location also approximate or
  precise); for nearby devices, your contacts, notifications, files and other
  sensitive permissions "Allow" or "Don't allow". When Windows does not know where the PC is, the
  location window offers **Choose a location**: a city from an offline
  list, or a point on a detailed map (downloaded from OpenStreetMap while
  it is open), for that app only or for all apps. A place for one app
  reaches what it asks for, also through microG, except location updates
  that microG delivers to it on its own (for example in the background);
  those, like microG itself, may get a place for all apps only after
  microG starts again. The window says so for apps that Andruna saw
  getting such updates.
- **Notifications** of Android apps appear as Windows notifications from
  "Andruna", with the app's name.

The Andruna app may keep running without a window while the service runs,
to show these windows and notifications. It exits when the service stops.

<!-- Sources: ui/README.md "Pages", "Command line and instances" (background
manager exits when sysd is gone), "System dialogs", "Notifications";
ui/src/Andruna.Manager/MainWindow.xaml (navigation items);
ui/src/Andruna.Manager/Pages/GooglePage.xaml and docs/spec/07-google-services.md (Google page;
sign-in and sign-out through sysd, ADR 0180 and ADR 0181);
extra components: ADR 0286 and ADR 0285, ui/tests/Andruna.Manager.Tests/ComponentTests.cs;
ui/src/Andruna.Manager/Pages/AppPage.xaml (not available yet: GPU); strings in ui/src/Andruna.Manager/Strings/en-US/Resources.resw.
Service idle stop: crates/andruna-sysd/src/lib.rs DEFAULT_IDLE_TIMEOUT,
crates/andruna-sysd/src/activity.rs. Apps do not run yet:
docs/plan/phase4/e2e.md step 5; no notification producer:
crates/andruna-sysd/src/events.rs. -->
