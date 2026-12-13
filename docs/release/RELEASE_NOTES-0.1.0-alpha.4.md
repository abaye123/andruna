# Andruna 0.1.0-alpha.4: release notes

Released on 2026-12-13. Contents are from main at `COMMIT_PLACEHOLDER`; the
installer was built and signed from that commit.

**Coming from 0.1.0-alpha.3 or earlier:** those versions cannot update
themselves. Download this installer and run it once; your apps and their
data stay. From this version on, Andruna updates itself after asking you
(see below).

## What's new

- **Location per app, also through Google services.** Most apps ask Google
  Play services for the location. Those requests are now answered by
  Andruna in the app's own name instead of by microG: each app gets the
  place you chose for it, only an approximate location if that is what you
  allowed, and its own location indicator, and the position comes from
  Windows also on a PC without a GPS receiver. microG's own permission
  screen no longer appears for them. Geofences, activity recognition and
  updates an app asks for while it is not running still go to microG
  ([ADR 0209](../decisions/0209-fused-location-answered-per-app.md)).
- **The `gps` location provider on every PC.** Apps written for phones
  expect it. Without a GPS receiver it gives what Windows' location service
  gives, with Windows' true accuracy (for example 60 m from Wi-Fi): no
  made-up precision and no invented satellites. A location you chose by
  hand reaches it too, also on a PC that has a receiver. Web pages inside
  apps can ask for the location as well; they ask the app, as on Android
  ([ADR 0210](../decisions/0210-gps-provider-on-every-pc.md)).
- **Stores and other apps can install apps.** App stores and apps that
  update themselves can install, update and ask to uninstall apps. Every
  install first shows Andruna's confirmation window: which app asks, the
  new app's name, icon and version, and the permissions it requests, new
  ones marked. The first time an app asks, Andruna asks whether to allow it
  to install apps; the switch stays on that app's page. Andruna checks such
  an install as one you start yourself (signature, the same developer for
  an update, no downgrade). When an install an app started fails, a
  message says so and why, instead of nothing happening
  ([ADR 0211](../decisions/0211-apps-that-install-apps.md)).
- **Saved passwords.** After you sign in to an app, Andruna offers to save
  the user name and password, and offers them the next time under the
  sign-in field, after Windows Hello when it is set up. A saved password
  is offered only to
  the app it was saved in. The new **Passwords** page lists them
  ([ADR 0208](../decisions/0208-saved-passwords.md)).
- **Web pages inside apps: downloads, sign-in prompts and certificates.** A
  link that starts a download reaches the app as a download, not as a
  "no connection" error. A site that asks for a user name and password,
  a certificate error and a request for a client certificate now go to
  the app, as on Android, instead of WebView2's own windows
  ([ADR 0214](../decisions/0214-webview-downloads-credentials-and-certificates.md)).
- **Finding devices on your home network.** Apps that look for printers,
  TVs, cameras or game hosts on the local network (Android's
  `NsdManager`) find them through Windows' own discovery service, and can
  announce a service of their own. Before, these apps found nothing or
  closed ([ADR 0212](../decisions/0212-network-service-discovery-on-windows-mdns.md)).
- **Google Maps inside apps.** Apps that show a Google map show one now,
  drawn by microG while it runs. The map and its tiles are microG's, not
  Google's, and parts of the maps interface that microG does not provide
  do nothing
  ([ADR 0192](../decisions/0192-microgs-code-is-readable-to-every-app.md)).
- **Touchpad pinch and two-finger scrolling.** On a precision touchpad a
  pinch zooms in apps as a two-finger pinch does on a phone, instead of
  arriving as the mouse wheel with the Ctrl key, and a two-finger scroll
  moves with your fingers
  ([ADR 0217](../decisions/0217-touchpad-gestures-through-directmanipulation.md)).
- **Automatic updates.** Andruna looks for a newer version when it starts
  and about once a day, and asks before it downloads anything. The
  download runs in the background and is checked (size, SHA-256 and the
  project's signature) before it is installed, now or when Andruna closes
  ([Installing Andruna](../user/en/install.md#update-to-a-newer-version),
  [ADR 0193](../decisions/0193-automatic-updates.md)).
- **Sign-in through the browser returns to the app.** The browser asks
  before it opens the app
  ([ADR 0199](../decisions/0199-links-from-windows-open-the-app.md)).
- **Apps keep working after their window is closed** when they play music,
  navigate or download, shown in Andruna with a **Stop** button. Back,
  closing and choosing between apps that can open the same thing behave as
  on a phone
  ([ADR 0187](../decisions/0187-one-activity-service-and-process-model.md)).
- **Notifications** show their buttons, a reply box where the app offers
  one, pictures and progress
  ([ADR 0200](../decisions/0200-notification-icons-state-and-toasts.md),
  [ADR 0207](../decisions/0207-notification-actions.md)).
- **Permissions you can take back.** An app's page has a switch for each
  permission and special access it requests. Drawing over other apps and
  changing system settings are asked for, not granted at install
  ([ADR 0203](../decisions/0203-permissions-the-user-allows-and-takes-back.md)).

## Fixed

- **Causes of crashes you reported.** Each cause below was reproduced and
  is now checked by a test app of our own. The reported apps themselves
  were not run again, so some may still stop at a later step:
  - **WhatsApp**: its start crash is fixed (its library loader looked for
    the system's libraries in `/system/lib64`, which apps did not have).
    WhatsApp itself was not tried.
  - **Microsoft Word**: apps got no device ID (`ANDROID_ID`) and no
    signing certificates.
  - **AliExpress**: listing the network interfaces failed, and a screen
    that closes itself at once could end the app.
  - **Aptoide**: Android's package installer was missing.
  - **EarFun**: opening Android's Bluetooth settings ended the app; such
    requests now open the matching page of Windows Settings.
  - **Anker**: system calls made directly from an app's own x64 code
    reached Windows instead of Andruna
    ([ADR 0213](../decisions/0213-raw-syscall-instructions-in-x86-64-app-code.md)).
  - **A trip tracking app** closed 30 seconds after start on PCs without
    GPS (see the `gps` provider above).
  - **microG** could end in the background a few minutes after an app
    stopped using its location
    ([ADR 0218](../decisions/0218-background-starts-of-allowlisted-system-packages.md)).
- **arm64 apps that make code at run time** (JIT compilers, game engines'
  scripts, libraries that unpack themselves) run on x64 PCs, and so does
  code that uses newer ARM atomic instructions
  ([ADR 0216](../decisions/0216-arm64-code-made-at-run-time.md)).
- **Uninstalling cleans up without PowerShell.** On PCs where a policy
  blocks PowerShell scripts, uninstalling left the Start menu entries,
  Installed apps entries and link registrations of Android apps behind.
  Andruna's own service removes them now.
- **An app that does not open says so**, instead of an empty window that
  stays open.
- **A Google sign-in that cannot get through** (for example behind a
  filtering service) ends after a while with a message that says what
  failed, instead of "connecting" for ever
  ([ADR 0191](../decisions/0191-a-sign-in-that-does-not-get-on-ends.md)).
- **An app that ends itself is not reported as a crash**, and crash
  reports carry the details we need to find a cause
  ([ADR 0190](../decisions/0190-what-is-a-crash-and-what-a-report-says.md)).
- Apps that ask to become the default browser, dialer or SMS app, or a
  device administrator, hear "no" instead of closing
  ([ADR 0215](../decisions/0215-role-and-device-admin-requests-declined.md)).
- Apps follow Windows' network as it changes (cable, Wi-Fi, offline)
  ([ADR 0188](../decisions/0188-live-connectivity.md)).
- Apps whose native code uses the NDK's media library load it
  ([ADR 0198](../decisions/0198-the-ndks-remaining-public-libraries.md)).
- Apps' external cache directories exist, and a timed wait no longer ends
  early, which could show as a false timeout in apps built from web pages
  ([ADR 0197](../decisions/0197-what-kernel-files-groups-and-attributes-answer.md)).
- Windows' media controls and the media keys work with the windows apps
  now draw themselves.
- **Reliability.** A slow disk or an antivirus scan no longer holds up app
  starts and window changes for seconds
  ([ADR 0204](../decisions/0204-one-writer-for-the-services-files.md),
  [ADR 0206](../decisions/0206-who-waits-for-the-disk-in-sysd.md)). Deep
  recursion on x64 PCs ends in the app's own error instead of ending the
  process
  ([ADR 0205](../decisions/0205-x86-64-stack-overflow-gap.md)). On a PC
  whose processor cannot run Android's runtime, the app says so.

## Good to know

- **Android's download manager does not download yet.** A download an app
  hands to it fails at once. A store that downloads apps that way cannot
  install them; Andruna now shows a message that the install failed.
- **Play Integrity, SafetyNet, Play Billing and Widevine** still do not
  work, so most banking and payment apps that rely on them refuse, as in
  0.1.0-alpha.3.
- **Touchpad gestures were not tested on a real touchpad** by our
  automatic tests, which have none. Scroll speed and the pinch may need
  tuning: please report what you see.
- **Installs by apps, first stage.** Every install and update needs your
  confirmation; an update of only part of an app (a split without its
  base) fails; there is no "Installed, Open" step yet.
- **Updates** download the whole installer (about 410 MB) and need about
  1.3 times Andruna's installed size free for a moment.
- **Home network:** announcing a subtype, a custom host name or binary
  attributes fails, and a found service gives one IPv4 and one IPv6
  address.
- **Web pages inside apps:** a client certificate the app holds itself
  cannot be used, and Windows' own sign-in to company sites is not
  offered.
- **Saved passwords** are not filled into sign-in pages shown as web pages.
- **Location:** apps that use geofences or activity recognition get no
  events.
- **Closed apps are kept** for up to ten minutes, four at most, so that
  they open faster; they use memory meanwhile and are ended earlier when
  the PC is short of it.
- Camera and Windows Hello limits are as in 0.1.0-alpha.3.

## Privacy

Compared with 0.1.0-alpha.3:

- **Update checks (new).** The Andruna app asks GitHub for the public list
  of Andruna's releases when it starts and about once a day. The request
  says only that it comes from Andruna's updater: no version, no
  identifier, nothing about you, your PC or your apps. GitHub sees your
  internet address. An installer is downloaded only after you agree to
  that version. Turn the checks off in Settings, Updates.
- **Location through Google services is answered by Andruna.** microG no
  longer receives these requests or the positions for them; the app's own
  permission and the place you chose for it apply
  ([ADR 0209](../decisions/0209-fused-location-answered-per-app.md)).
  What still goes to microG is listed above.
- **Devices on your home network (new).** An app with Android's Internet
  permission can see the services that devices on your local network
  announce (names, types, addresses, ports and their details), including
  the ones programs on this PC announce, as a phone on the same network
  sees them. An app can announce a service of its own on your network; it
  is withdrawn when the app ends. Andruna sends nothing itself: Windows'
  own discovery service does the work
  ([ADR 0212](../decisions/0212-network-service-discovery-on-windows-mdns.md)).
- **Saved passwords stay on this PC**, encrypted by Windows with your
  sign-in. They are not sent anywhere, not synchronized and not written
  to logs or problem reports.
- **Google Maps inside apps** load their map from the servers microG uses,
  from the app itself, which needs the Internet permission for it.
- **Problem reports carry more detail** (the app's version, the whole
  error, native stacks). They are still sent only when you choose, after
  you see what will be sent.
- **Unchanged:** microG runs by default and contacts Google even without
  an account, as described for 0.1.0-alpha.3; **No Google services** on
  the Google page stops it. No telemetry.
- Details: [Privacy](../user/en/privacy.md).
