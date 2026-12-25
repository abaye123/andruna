# Privacy

[עברית](../he/privacy.md) | [User guide](README.md)

- **No telemetry.** Andruna collects no usage data, no crash data and no
  identifiers.
- **One automatic report.** When you turn **Set as installed from Google
  Play** on or off for an app, or Andruna suggests it and you try it, the
  Andruna app sends a short report to Andruna's report service, without
  asking each time. It contains only the app's package name, its version
  code, the fingerprint (SHA-256) of its signing certificate, the Andruna
  version, how the setting was changed (from the suggestion or by hand),
  which signs of an install-source check Andruna saw, and whether the app
  then got past the check. It contains no name, account, device
  identifier, log or content from the app. The report service publishes
  the reports, grouped per app and version, as a **public** issue on
  GitHub. It sees your internet address and uses it only to limit how
  many reports one network sends; it does not store it with the report.
  These reports cannot be turned off; if you do not want them, do not use
  this setting. If a report cannot be sent, the Andruna app tries again
  the next time it starts, at most three times. This is part of the
  [terms](terms.md) the installer shows.
- **microG talks to Google, by default, even without an account.**
  Andruna runs microG, free software that stands in for Google's
  services, so that apps find Google Play services. It is on unless you
  choose **No Google services** on the **Google** page; that choice
  takes effect at once and stops all of the following. Without a Google
  account, microG sends:
  - **A device check-in** to Google
    (`android.clients.google.com/checkin`), when microG runs and its last
    check-in is old, and again from time to time while it runs. It
    registers this PC with Google and gets an Android ID back. It
    contains: your PC's manufacturer and model (as Windows reads them
    from the firmware), Andruna's own device and build names and version,
    a description of the device (screen size and density, Android
    features and graphics extensions), your language and time zone, a
    random number and a random Wi-Fi address microG makes up, Andruna's
    own random device serial (made once per installation, never a
    hardware serial), and after the first check-in the Android ID Google
    issued. No account, no app list, no location.
  - **Push messages, only when an app asks for them**: microG registers
    that app with Google (`android.clients.google.com/c2dm/register3`:
    the app's package name, its certificate fingerprint and the Android
    ID) and then keeps one connection to Google
    (`mtalk.google.com:5228`) open to receive the messages, while at
    least one app is registered.

  Google sees your internet address with each of these. microG's other
  features that would contact a server (SafetyNet, exposure
  notifications, online location services) are off unless you turn them
  on in microG's own settings (**Open microG settings** on the Google
  page). Andruna itself (the Andruna app and the Andruna service) sends
  nothing to Google.
- **Update checks, which you can turn off.** Versions after 0.1.0-alpha.3
  look for a newer version when the Andruna app starts and about once a
  day while it runs. The Andruna app asks GitHub for the public list of
  Andruna's releases. The request says only that it comes from Andruna's
  updater: no version, no identifier, nothing about you, your PC or your
  apps. GitHub sees your internet address, as for any visitor. The
  installer itself is downloaded from GitHub only after you agreed to that
  version. To stop the checks, turn off **Check for updates automatically**
  in Settings; then Andruna asks GitHub only when you choose **Check now**,
  or to finish a download you agreed to.
- **No other connections of its own**, except the ones you start yourself:
  no advertising. The exceptions:
  - When you choose a location by hand and open the map, the Andruna app
    loads the map's pictures from OpenStreetMap while you look at it, so
    OpenStreetMap sees your internet address and the area you look at.
    The list of cities works without the internet.
  - When you choose **Download and install** for Aurora Store on the page
    **Where to get apps**, the Andruna app reads the project's list of
    versions at GitLab and downloads the newest one from there. The requests
    carry nothing about you or your PC; GitLab sees your internet address.
  - When you open the page **Extra components**, the Andruna app gets the list
    of packages from the server Andruna's developer keeps them on, and
    downloads a package only when you choose it. The requests carry nothing
    about you, your PC or what is installed; the server sees your internet
    address and which package you download. No packages are offered yet, and
    until there are, the page connects to nothing.
  - When you report a problem and choose **Send**, the Andruna app
    sends that one report to Andruna's report service, which publishes it
    as a **public** issue on GitHub, with its pictures. Before that,
    Andruna shows you exactly what will be sent, and you can leave out the
    logs and every picture. Andruna takes a picture only when you choose
    **Report a problem** in an app's window, only of that window, and
    keeps it on your PC until you send. The report service deletes the
    pictures after 180 days. The report
    service sees your internet address (it uses it only to limit how much
    one network sends, for up to a day). For 7 days it remembers a random
    number of the report, so that trying again does not publish it twice. See
    [Reporting a problem](reporting-problems.md).
  - When you also tick **Include the app's installation files**, the files
    the app was installed from are sent too, never the app's data. They are
    not public: only the developer of Andruna can get them, and they are
    deleted after 30 days. They are kept at Cloudflare, which runs the
    report service. When you choose an app on the report page, Andruna asks
    the service whether it takes such files; that request does not name the
    app.
  - The **report center** reads the public reports through the report
    service, which sees your internet address and which reports you open. A
    reply you send there is public and carries no name. Which reports are
    yours and which you follow is kept only on your PC.
  - While you follow a report, Andruna asks the report service every few
    hours, while it is open, for the reports that changed last. The request
    is the same for everybody and does not say what you follow. Sending a
    report follows it. To stop this, turn off **Tell me about answers to
    reports I follow** in Settings.
  - When you choose **Sign in** on the **Google** page, Google's own
    sign-in page opens and receives what you type into it, as on any
    Google sign-in; Andruna never sees your password. Andruna keeps the
    account's sign-in on this PC only, protected by Windows. After that,
    microG also uses the account for the apps that use Google's services,
    as Google Play services would on a phone. Signing in when you had
    chosen **No Google services** turns microG on. **Sign out** removes
    the account, its sign-in and microG's check-in from this PC; microG
    keeps running without an account.
  - When an app asks you to create or use a **passkey** for a website or
    service, the Andruna service asks that service's server, once, whether
    it names the app as its own (it reads the file
    `https://<the service's domain>/.well-known/assetlinks.json`, as
    Android does on a phone). The request carries no information about
    you, your PC or the app; the server sees your internet address and
    learns that a device is about to use a passkey with it. The answer is
    kept in memory for an hour, never written to disk. Nothing else of the
    passkey (its keys, the challenge, your choices) leaves your PC through
    Andruna.
  - When you install or update an app that opens **links to its own
    websites**, the Andruna service reads from each website the app names
    (at most 200) the file that says whether the app is really theirs:
    `https://<the website>/.well-known/assetlinks.json`, as Android does on
    a phone. It does so again only when you choose **Check again** on the
    app's page. The request carries nothing about you, your PC or the app;
    the website sees your internet address.
- **Saved passwords stay on this PC.** When you agree to save what you
  sign in with, Andruna keeps the app, the user name and the password in
  one file, encrypted by Windows with your Windows sign-in (DPAPI). They
  are not sent anywhere, not synchronized, and not written to logs or
  problem reports. Nothing is kept before you agree. An app is not told
  which passwords are saved, and gets one only after you choose it. You can
  see and delete them, or switch all of this off, on the **Passwords** page
  ([The Andruna app](manager.md#passwords)).
- **Your contacts** are read from Windows only for an app you allowed, when
  it asks for them. Andruna keeps no copy on disk and writes nothing about
  them to its logs except how many there are. What an app does with the
  contacts you gave it is up to the app
  ([Permissions and isolation](permissions-and-isolation.md)).
- **Apps you install** may use the network if they declare Android's
  Internet permission. What they send is up to them and their developer's
  privacy policy. Andruna's isolation keeps them away from your files and
  from other apps ([Permissions and isolation](permissions-and-isolation.md)).
- **Problem reports** are sent only when you choose to: either a file you
  save and attach yourself, or a report you review and send from the app
  ([Reporting a problem](reporting-problems.md)). They are never sent
  automatically, not even after a crash.
- **A folder for your own AI agent** is made only when you choose **Check
  with an AI agent** and then **Create the folder**. It stays on your PC, and
  Andruna sends nothing and starts no agent. An agent you open in it sends
  what it reads to the company that runs it, under that company's terms. The
  personal data Andruna recognizes is replaced in the texts, not in pictures,
  and you can read all of it before the folder is made
  ([Reporting a problem](reporting-problems.md#checking-a-problem-with-your-own-ai-agent)).
- **Your data stays on your PC**, in your user profile
  ([Where your data lives](data.md)).

Earlier versions promised that nothing is sent automatically and that
anything that sends data would be off until you turn it on. There are
two exceptions: the report above, decided so that Andruna can learn
which apps need the setting and add them to its list for everyone; and
microG, on by default since 0.1.0-alpha.3 so that apps that need
Google's services work without any setting (ADR 0182). The update check
sends no data about you, but it is a connection that earlier versions did
not make.
If a later version adds anything else that sends data, this page will say
exactly what is sent.

## What network access apps get

Andruna gives each app the network access its Android permissions give
on a phone:

- **Apps with Android's Internet permission** can reach the internet.
  Windows enforces it.
- **Devices on your home network** (a printer, a TV, a home server) are a
  permission of their own: apps made for Android 17 or later ask you, older
  ones have it, and the app's page has a switch. On a network you marked as
  **Private** in Windows, Windows itself blocks an app that may not use it.
  On a **Public** network Windows does not tell those devices from the
  internet, and only Andruna's own checks stop the app; an app written to get
  around Andruna could pass them there. Devices of a Public network cannot
  connect to an app.
- **Apps without the Internet permission** have no network at all: they
  cannot connect anywhere or look up any address, exactly as on a phone.
- **Apps cannot reach programs on your PC through the network**, such as
  a local web server or another program's local interface, and those
  programs cannot reach the apps. Apps cannot reach each other this way
  either; an app's own parts can talk to each other.
- **No firewall pop-ups.** An app that runs a small server of its own
  does not make Windows Defender Firewall ask you anything; Windows
  decides from the app's permissions.

## App keys and app data on your disk

Andruna protects the keys apps keep on your PC by itself; there is
nothing to set up.

- **App keys.** Many apps keep keys in Android's keystore, for sign-ins
  and to encrypt their own data. Andruna keeps those keys in your PC's
  security chip (TPM) when it has one, so they cannot be copied off the
  PC. Without a TPM, Windows protects them with your Windows sign-in
  (DPAPI). The Diagnostics page shows which one your PC uses.
- **App files are not encrypted.** Each app's data folder is protected
  from other apps, but not from programs that run under your own Windows
  account: they can read app files as you can, and can ask Windows to use
  your keys. Programs with administrator rights can read everything, and
  a copy of your disk or user profile contains the app files. Andruna
  does not encrypt app files, so that you never lose them; secrets an app
  keeps with its keystore keys stay protected. Only install programs you
  trust.
- **Saved passwords** are encrypted in the same way as keys without a TPM:
  a copy of your disk does not give them away, but a program that runs
  under your own Windows account can ask Windows to decrypt them, also
  without Windows Hello. If an administrator resets your Windows password,
  or you move your profile to another PC, Andruna cannot read them any
  more: it sets the file aside and you save them again.
- **If the security chip is reset**, or you move your user profile to
  another PC, the apps' keys are gone: apps ask you to sign in again,
  and data an app encrypted with such a key cannot be read any more. App
  files themselves are not affected.

<!-- Sources: no HTTP or socket client in crates/andruna-sysd/src (the
only network code is crates/andruna-lx/src/inet, the sockets of guest
apps); the manager's HTTP clients are
ui/src/Andruna.Manager.Core/Updates/UpdateHttp.cs (ADR 0193; what a request
carries: UpdateServiceTests.Requests_CarryNothingAboutTheUser) and
ui/src/Andruna.Manager.Core/Diagnostics/ReportSender.cs ReportClient, used
by the Send button of the review dialog (Aurora Store: ADR 0244; extra components: ADR 0286, ComponentTests.TheList_ShowsEveryPackage; ADR 0161; the worker:
services/report-worker, rate limit keys in src/report.js rateLimits); the
automatic installer report: ADR 0174 and docs/spec/06-compatibility-policy.md
"Installer of record set by the user" (worker POST /installer, the
manager's queue of at most 3 attempts); docs/spec/01-product.md M-5 (telemetry off by default); Google services: roadmap phase 7, docs/spec/07-google-services.md
(microG on by default and what it sends without an account: ADR 0182, crates/andruna-sysd/src/checkin.rs,
not yet captured on the wire, docs/plan/quality-debt.md;
sign-in page: ADR 0180; the account store in sysd, encrypted with DPAPI: ADR 0181;
the manager's Google page: ui/src/Andruna.Manager/Pages/GooglePage.xaml); INTERNET capability:
crates/andruna-sysd/src/appcontainer/mod.rs capabilities_for. The promise
in the last paragraph follows 01-product.md M-5 (off by default); the
maintainer should confirm it (preview checklist, open questions).
App keys and app files: ADR 0091 (crates/andruna-keystore, keys in the
TPM or the software key storage provider), ADR 0092 (no directory
encryption; what the user's own processes can read:
crates/andruna-sysd/tests/appcontainer.rs
data_at_rest_and_what_the_user_can_still_read); Diagnostics:
crates/andruna-sysd/src/protection.rs.
Saved passwords: ADR 0208, crates/andruna-sysd/src/passwords (the store and
who gets one), crates/andruna-sysd/tests/passwords.rs (no password in any file).
Network access: docs/spec/04-security.md "Network access", ADR 0100
(INTERNET gives internetClient) and ADR 0247 (the home network; without INTERNET
EACCES / UnknownHostException), ADR 0101 (loopback within the package, no
exemption, no firewall prompt); verified by
crates/andruna-sysd/tests/appcontainer_network.rs. -->
