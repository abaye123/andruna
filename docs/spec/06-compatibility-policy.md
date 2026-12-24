# Compatibility policy

Andruna's job is to give the user the experience each application was built
to give. How we get there may differ from Android as much as Windows
requires: Windows APIs, the PC's real hardware, desktop windows and desktop
defaults are the expected way. Being different from AOSP internally is never
a defect by itself.

What must stay the same is what the user and the application actually do.

## The rules

1. **The operation itself.** When an application asks for an operation (take
   a photo, record audio, read the location, pick a file, sign in), the user
   performs that operation through the PC's real equivalent. We do not
   replace it with a different operation because the real one is hard.
2. **Honest results.** We never report that something happened when it did
   not: a capture, a payment, an autofocus, a permission the user did not
   grant. When something is unavailable, the application gets Android's own
   "unavailable" or "unsupported" behavior.
3. **Honest capabilities.** Features, hardware and characteristics describe
   what the PC and Andruna really provide. No sensor, camera facing, network
   or certification is invented.
4. **The user's protections.** Permissions, consent, security and the
   application lifecycle work as on Android.
5. **No app-specific code.** No package-name special cases in shipped code.
   Tests exercise production behavior.

### An image chosen by the user in place of a camera

Rules 1 to 3 have one decided exception. When the user turns on "Allow
choosing an image from the PC instead of taking a photo" in the management
app, which is off by default, Andruna offers one more back-facing camera
named "Andruna image", and asks, when an app starts any camera, whether to
use the camera or an image file the user chooses. The chosen image becomes
the camera's frames and pictures. The app is not told that it comes from a
file. Only the user chooses the image, through Windows' file picker, after
the app holds the camera permission. While the setting is off, cameras are
exactly the PC's.

## Desktop adaptations

Adaptations to a desktop are in scope when they are documented, named as
Andruna's where applications can see them, and give way to real hardware.
A default may describe the PC's real state (it stands still, its camera faces
the user); it never substitutes content.

Every adaptation that applications can see is a maintainer decision, recorded
as an ADR and listed here.

| Adaptation | Status |
| --- | --- |
| Freeform resizable windows with real configuration changes | Decided (spec) |
| Freeform window details: density from the monitor DPI, letterbox for non-resizable apps, input devices, positional key codes with the Windows layout as key character map, Back shortcuts | Accepted ([ADR 0031](../decisions/0031-freeform-window-configuration.md)) |
| The app's window is the client area below the title bar, with no caption, status or navigation bar insets | Accepted by the maintainer, 2026-12-04 ([ADR 0163](../decisions/0163-app-window-below-the-title-bar.md)) |
| A PC camera is offered both as a front-facing and as a rear-facing camera, so apps that ask for either one find it | Accepted by the maintainer, 2026-12-02 |
| Camera orientation relative to the display, since Windows delivers upright frames | Accepted by the maintainer, 2026-12-02 |
| Device identity: the PC's real manufacturer and model; Andruna's own brand, product, device and fingerprint | Accepted by the maintainer, 2026-12-02 |
| microG presented with Google's public signing certificate: `PackageManager` reports it for `com.google.android.gms` and `com.android.vending` only when the installed package has that name and microG's certificate is its only signer; any other package, one with those names signed by another key included, gets its own signature | Proposed for phase 7 ([ADR 0179](../decisions/0179-microg-signature-for-microg-only.md), [Google services](07-google-services.md)) |
| Windows accent color as Android's dynamic color source | Accepted by the maintainer, 2026-12-02 |
| System property defaults (SDK level, ABI, Andruna's brand, product and device) | Accepted ([ADR 0019](../decisions/0019-system-property-defaults.md)) |
| File modes stored by lx, initial umask 077, resource limits of the real process | Accepted ([ADR 0020](../decisions/0020-lx-file-modes-and-limits.md)) |
| Kernel identity (`Linux 6.19.0-andruna`, node `localhost`), estimated load average, Android's `RLIMIT_NICE` | Accepted ([ADR 0039](../decisions/0039-lx-kernel-identity.md)) |
| An app without `INTERNET` gets `EACCES` and `UnknownHostException` | Accepted ([ADR 0100](../decisions/0100-network-access-follows-the-internet-permission.md)) |
| The local network follows `ACCESS_LOCAL_NETWORK` by Android 17's rules, with a question of its own at the first use; a refused connection fails with `ETIMEDOUT` at once instead of after the time limit | Proposed ([ADR 0247](../decisions/0247-the-home-network-is-asked-for.md)) |
| Loopback reaches only the app's own package; other apps and Windows programs are not reachable on `127.0.0.1` (Windows AppContainer isolation, no exemption) | Accepted ([ADR 0101](../decisions/0101-loopback-stays-within-the-package.md)) |
| Network interfaces are the PC's connected adapters with their real addresses, under Android's names for their kind (`lo`, `wlan0`, `eth0`, `rmnet0`, `tun0`); hardware addresses are not given, as on Android | Accepted ([ADR 0185](../decisions/0185-network-interfaces-from-the-pcs-adapters.md)) |
| Settings intents (`android.settings.*`) open the page of Windows Settings with the same settings; "add an account" opens Andruna's Google sign-in; for access Andruna does not give the user reads why and the app gets `RESULT_CANCELED`; other actions without a page have no activity | Accepted ([ADR 0186](../decisions/0186-settings-intents-open-windows-settings.md)), proposed ([ADR 0202](../decisions/0202-settings-pages-andruna-answers-itself.md)) |
| Accounts apps define follow Android 8's visibility; a type belongs to the first installed app that declares it, `GET_ACCOUNTS` shows no account to older apps, and a token for an app of another signer is asked about in Andruna's window | Proposed ([ADR 0245](../decisions/0245-accounts-of-apps.md)) |
| Background sync (`SyncAdapter`) runs only while Andruna runs; one sync per adapter and 4 in all at a time, stopped after 30 minutes | Proposed ([ADR 0246](../decisions/0246-background-sync-of-accounts.md)) |
| An app installs, updates or uninstalls another app only after the user confirms each request in Andruna's window (`ACTION_INSTALL_PACKAGE`, `ACTION_VIEW` of an APK, `PackageInstaller` sessions, `ACTION_DELETE`); it must request `REQUEST_INSTALL_PACKAGES` (an app below API 26 need not) and be allowed to install apps (a special app access); an install by intent that fails, when the app did not ask for the result, is told to the user ("App not installed"); requests resolve to the system package `org.andruna.packageinstaller`; the app that installed a package is its installer of record unless it is reported as installed from Google Play | Proposed ([ADR 0211](../decisions/0211-apps-that-install-apps.md)) |
| In an app's process new descriptors never get the numbers 0 to 2, also after one was closed (Linux gives the lowest free number) | Proposed ([ADR 0201](../decisions/0201-apps-keep-the-standard-descriptors.md)) |
| Audio input is the PC's default microphone, captured by sysd after the `RECORD_AUDIO` check; never loopback of other programs. `RECORD_AUDIO` is a runtime permission asked in sysd's dialog (Android's answers, "only this time" ends with the process); an app targeting API 22 or lower holds it from install but is asked once at its first capture. Audio output is real (ADR 0114) | Proposed ([ADR 0134](../decisions/0134-runtime-permissions-and-brokered-capture.md), [ADR 0114](../decisions/0114-audio-on-wasapi-in-the-app-process.md)) |
| Notifications, calendar, files, photos, audio, phone, call log, SMS, body sensors and activity are runtime permissions asked in sysd's dialog by Android's groups; an app targeting API 32 or lower has its notifications on until the user turns them off; apps installed before keep theirs | Decided by the maintainer, 2026-12-22 ([ADR 0134](../decisions/0134-runtime-permissions-and-brokered-capture.md), amendment) |
| The media stream volume is the PC's output volume; the other stream volumes are kept but not applied; audio focus is granted at once, one stack across apps, without ducking | Proposed ([ADR 0115](../decisions/0115-stream-volume-and-audio-focus.md)) |
| Windows Hello is the device credential (its PIN) and a `BIOMETRIC_WEAK` biometric (its face or fingerprint), never `BIOMETRIC_STRONG`; BiometricPrompt shows Windows Hello's own dialog over the app's window; `isDeviceSecure` follows Windows Hello; keys bound to the user's authentication are usable after a real verification, keys for a strong biometric alone are not offered | Proposed ([ADR 0169](../decisions/0169-windows-hello-for-biometrics-and-user-bound-keys.md)) |
| Autofill has one built-in provider, the user's saved passwords: it fills user names and passwords only, after the user's choice in Andruna's own list; `hasEnabledAutofillServices` is false for every app and no installed autofill service can be chosen; passwords through Credential Manager have no provider | Accepted ([ADR 0208](../decisions/0208-saved-passwords.md)) |
| Passkeys of Credential Manager are created and used by Windows' WebAuthn API (Windows Hello, a phone or a security key) through Windows' own dialog over the app's window; the origin is the app's signing certificate hash; a relying party whose Digital Asset Links (read from its site by sysd) do not name the app gets `SecurityError`; other credential types have no provider | Proposed ([ADR 0177](../decisions/0177-passkeys-through-credential-manager-on-windows-webauthn.md)) |
| Keystore keys in the TPM report `TRUSTED_ENVIRONMENT`, all others `SOFTWARE`; no StrongBox; key attestation unavailable (`ATTESTATION_KEYS_NOT_PROVISIONED`) | Accepted ([ADR 0091](../decisions/0091-android-keystore-backed-by-the-tpm.md)) |
| The device is interactive while Andruna runs; power save mode is Windows' battery saver; wake locks keep the PC (and, for screen locks, the display) awake; no proximity wake locks | Proposed ([ADR 0123](../decisions/0123-power-service.md)) |
| `android.hardware.wifi` declared only with a Wi-Fi adapter; WifiManager exists without one too and says that Wi-Fi is disabled (Android's is null there); Wi-Fi state from the PC's radio; Wi-Fi locks tracked, the radio stays Windows' | Proposed ([ADR 0124](../decisions/0124-wifi-module-and-service.md)) |
| Names, access points, signal and scans of Wi-Fi networks by Android's location rule and Windows' own location consent, redacted as Android's without either; an app joins a network (WifiNetworkSpecifier, a suggestion, `enableNetwork` up to target API 28) only after a dialog each time, also where Android would connect again without one, and the PC goes back to its own network afterwards; enterprise, Passpoint and WEP networks fail | Proposed ([ADR 0267](../decisions/0267-wifi-networks-for-apps.md)) |
| Bluetooth is the PC's radio, through sysd: the adapter is present (and `android.hardware.bluetooth` / `bluetooth_le` declared) only when the PC has a radio supporting classic / LE, on or off as Windows' radio; its name is the PC's and its address `02:00:00:00:00:00` as Android gives apps; Windows' paired devices are the bonded ones; LE scanning and the GATT client work; apps cannot turn the radio on or off (`enable()` false); no classic discovery, sockets, advertising or GATT server yet. Without a radio the adapter is null (ADR 0131) | Proposed ([ADR 0135](../decisions/0135-bluetooth-on-the-pcs-radio.md), [ADR 0131](../decisions/0131-bluetooth-classes-without-an-adapter.md)) |
| NFC is a contactless PC/SC card reader connected to the PC, through sysd: `android.hardware.nfc` is declared and the adapter exists only when one is connected at the system server's start (never `.hce`); unplugged later, NFC is off. Cards go only to the app whose window has the focus, by reader mode or foreground dispatch; `IsoDep` commands up to 261 bytes work; the ATQA is empty and the SAK says only ISO 14443-4 or not, since PC/SC gives neither; no NDEF, no card emulation, no app started by a card | Accepted ([ADR 0230](../decisions/0230-nfc-through-a-pcsc-reader.md)) |
| `NsdManager` discovers, resolves and registers services on the local network through Windows' own mDNS responder (no second responder, no firewall change); `INTERNET` is required as on Android; registrations end with the app; what Windows' API cannot advertise (subtypes, custom hosts, binary attributes) fails with `FAILURE_INTERNAL_ERROR`; a `MulticastLock` is accepted and changes nothing, since a PC does not filter multicast | Proposed ([ADR 0212](../decisions/0212-network-service-discovery-on-windows-mdns.md)) |
| `DownloadManager` downloads through sysd (WinHTTP, the PC's proxy), outside the app, so a download goes on when the app ends: `INTERNET` is required, `VISIBILITY_HIDDEN` needs `DOWNLOAD_WITHOUT_NOTIFICATION`; destinations are the app's shared storage (its own app directories, the standard public directories, anywhere before Android 10 with `WRITE_EXTERNAL_STORAGE`) or the provider's cache; request headers, title, description, redirects (up to 5) and the metered and roaming limits against the PC's network are honored; progress and completion are Andruna's notifications as the visibility asks; `query`, `remove`, `openDownloadedFile`, `getUriForDownloadedFile` and `getMimeTypeForDownloadedFile` answer as Android's provider does, `ACTION_DOWNLOAD_COMPLETE` and `ACTION_NOTIFICATION_CLICKED` are sent, and `content://downloads` addresses open for the app and through grants (so an app installs the APK it downloaded); failures give `STATUS_FAILED` with the HTTP status or the `ERROR_*` reason; a lost connection, a 500 or a 503 is retried and resumed with Android's delays, limit and `STATUS_PAUSED` reasons, also after a restart of Andruna | Proposed ([ADR 0220](../decisions/0220-download-manager-through-sysd.md)) |
| The contacts provider (`com.android.contacts`) gives the contacts Windows has for the user, read by sysd for an app that holds `READ_CONTACTS`; `READ_CONTACTS` and `WRITE_CONTACTS` are runtime permissions, and Windows' own contacts setting turned off leaves every app without contacts. Contacts are read only: writes need `WRITE_CONTACTS` and change nothing (an insert returns null, so a batch with one fails with `OperationApplicationException`). Groups, the user's profile, vCards and the legacy `contacts` authority are empty; unknown addresses throw `IllegalArgumentException` | Decided by the maintainer, 2026-12-19 ([ADR 0231](../decisions/0231-contacts-from-windows.md)) |
| Text to speech uses the voices installed in Windows, through sysd: the system engine `org.andruna.speech` always exists and is the default; a language without an installed voice is `LANG_MISSING_DATA` when Windows offers one for it, else `LANG_NOT_SUPPORTED`, and is never spoken by another language's voice (`ERROR_NOT_INSTALLED_YET`). The engine runs in the app's process, so queues, events, files and audio attributes are Android's; word ranges come from Windows. `ACTION_CHECK_TTS_DATA` answers by the installed voices, `ACTION_INSTALL_TTS_DATA` and the text to speech settings open Windows' speech settings. Engines installed as Android apps can be asked for by name. Nothing is downloaded, and the text is never logged | Accepted ([ADR 0239](../decisions/0239-text-to-speech.md)) |
| What an app shares (`ACTION_SEND`, `ACTION_SEND_MULTIPLE`) can go to Windows' share sheet: a system activity that the chooser offers beside the Android apps and that opens alone when there is none; text, subject and `content:` files that the app may read and pass on, copied by the system server; another address throws `SecurityException` as a start with it does; the app hears of a choice only when the user made one in the sheet | Accepted ([ADR 0229](../decisions/0229-windows-share-in-the-chooser.md)) |
| The camera, the microphone and the location are for an app in use, by Android's rules (an activity in sight, or a foreground service of the type started while the app was in use; `ACCESS_BACKGROUND_LOCATION` for the location): else silence, no camera, no positions, with the permission still granted. "Allow all the time" is a dialog and a switch of its own instead of Android's settings page; "only this time" ends with the process | Proposed ([ADR 0248](../decisions/0248-permissions-for-an-app-in-use.md)) |
| Location is Windows' position, asked for by sysd after the `ACCESS_FINE_LOCATION` / `ACCESS_COARSE_LOCATION` check (runtime permissions, "only this time"; approximate location coarsened to about 2 km as Android does); providers `passive`, `gps`, `network`, `fused` on every PC: with a GNSS device `gps` serves its satellite fixes (or a chosen location, as every provider does), without one it serves Windows' position (or a chosen location) with its true accuracy, with the properties of what it is (coarse, no satellites) and no satellite status or NMEA, and `android.hardware.location.gps` stays undeclared (ADR 0210); enabled by Windows' location setting. When Windows has no position (or a rough one, or location is off) the user may choose a location by hand (a city from an offline list, or a point on an OpenStreetMap map), for one app or all apps; it is served with its accuracy and marked as a mock location. The fused location requests an app sends to the genuine microG (last and current location, updates to a listener or callback, availability, flush and removal) are answered in the app's process by Andruna's location service as the app's own requests, so permission, approximate location, a chosen place and the indicator are the app's (ADR 0209); every other call goes to microG unchanged. For updates microG delivers by `PendingIntent` the app shows the location indicator as one that asks itself (ADR 0145); a place chosen for that app alone does not reach those yet, and one chosen for all apps only when microG starts; the place picker says so. No background location grant | Proposed ([ADR 0136](../decisions/0136-location-from-windows-and-chosen-by-hand.md), [ADR 0209](../decisions/0209-fused-location-answered-per-app.md), [ADR 0210](../decisions/0210-gps-provider-on-every-pc.md)) |
| A PC without the hardware: no vibrator, no telephony (phone type none, SIM absent; `ro.vendor.api_level` 202604 so the declared features decide), no print services (apps print through Windows' print dialog, [ADR 0242](../decisions/0242-printing-through-windows.md)), no accessibility services, no remote media routes, no role holders, no usage statistics. A request for a role or to become a device administrator gets `RESULT_CANCELED` without a screen, as from a device that declines it (ADR 0215). With the PC's state: night mode follows Windows' app theme, the system locales are Windows' languages, the battery (and `ACTION_BATTERY_CHANGED`) is the PC's, a desktop reporting no battery on AC | Proposed ([ADR 0139](../decisions/0139-system-services-apps-ask-for-by-name.md), [ADR 0215](../decisions/0215-role-and-device-admin-requests-declined.md)) |
| The WebView provider is the system package `org.andruna.webkit` with the installed WebView2's Chromium version (the user agent's); without a WebView2 runtime there is no provider package and WebView creation fails as on Android | Proposed ([ADR 0144](../decisions/0144-webview-provider-package.md)) |
| Hardware features follow the PC: touchscreen and multitouch levels by its touch points, else `faketouch` (the mouse, as Android on PCs); `microphone` with an input endpoint; `location.gps` only with a GNSS device; `android.hardware.type.pc` always; `camera.any`, `camera` and `camera.front` when the PC has a camera (`camera.external` for a plugged-in one beside a built-in one, ADR 0151), `camera.autofocus` when one has a focus motor (ADR 0253); no gamepad feature until Andruna backs it; apps that require a missing feature install anyway | Proposed ([ADR 0138](../decisions/0138-hardware-features-of-the-pc.md)) |
| The PC's cameras through sysd after the `CAMERA` check (a runtime permission, "only this time"): built-in cameras keep their panel and the first one is also offered as the facing no camera has; on a PC without a built-in camera the first plugged-in one is back and front; orientation 0; the legacy API with autofocus where the camera has a focus motor, else fixed focus ([ADR 0253](../decisions/0253-autofocus-of-the-pcs-cameras.md)), no flash, zoom or face detection, typical webcam optics | Proposed ([ADR 0151](../decisions/0151-the-pcs-cameras-brokered-by-sysd.md)) |
| Camera2 lists the same cameras as LEGACY devices: Media Foundation's sizes and rates for PRIVATE, YUV_420_888 and JPEG streams, lens facing from the panel, automatic exposure and white balance that cannot be changed, autofocus where the camera has a focus motor (ADR 0253), else fixed focus, no flash, zoom, face detection, manual control, RAW or reprocessing, a typical webcam's optics, timestamp source unknown | Proposed ([ADR 0156](../decisions/0156-camera2-on-the-pcs-cameras.md)) |
| The user may choose an image file in place of a camera, when they turn this on | Decided by the maintainer, 2026-12-06 ([ADR 0175](../decisions/0175-an-image-chosen-in-place-of-a-camera.md)) |
| `ACTION_IMAGE_CAPTURE` resolves to the system's camera while the PC has one (or an image may stand in for it): a window of the manager takes the picture, and the app gets only the picture | Decided by the maintainer, 2026-12-22 ([ADR 0240](../decisions/0240-taking-a-picture-for-an-app.md)) |
| Files and text dragged from Windows onto an app's window arrive as a drag of another app (`DRAG_FLAG_GLOBAL`, `DRAG_FLAG_GLOBAL_URI_READ`): the types during the drag, the content at the drop, the files read-only after `requestDragAndDropPermissions`; a drag with a folder is not taken, and only the app under the drag hears of it | Decided by the maintainer, 2026-12-22 ([ADR 0241](../decisions/0241-files-and-text-dragged-from-windows.md)) |
| `startService` from the background is refused as on Android (an app idle for a minute, targeting API 26 or later, neither persistent nor on the power-save allowlist); Andruna's system config puts its system packages (microG) on that allowlist, as a device's does for the services it ships | Proposed ([ADR 0218](../decisions/0218-background-starts-of-allowlisted-system-packages.md)) |
| An app's process state (`getMyMemoryState`) is ranked from its activities and services as Android ranks them; exit reasons are the exits the system server saw since it started, `REASON_CRASH` after a reported crash, else `REASON_UNKNOWN` | Proposed ([ADR 0142](../decisions/0142-process-state-and-exit-reasons.md)) |
| The primary shared storage volume is mounted at `/sdcard` with Android's standard directories, in folders of the app in the user's Downloads, Pictures, Music, Videos and Documents, the rest in the app's own data ([ADR 0236](../decisions/0236-shared-storage-in-the-users-folders.md)); all files access is Android's: `MANAGE_EXTERNAL_STORAGE` is not granted at install, and the app op is `MODE_ALLOWED` only after the user allows it in sysd's dialog, opened by the app's settings intent and kept per package | Proposed ([ADR 0146](../decisions/0146-shared-storage-in-the-app-data.md)) |
| Other apps' files in shared storage are reached only with Android's permissions (`READ_MEDIA_*`, `READ_EXTERNAL_STORAGE`, `WRITE_EXTERNAL_STORAGE` for old targets, all files access), as items of the media store and at `/sdcard/Andruna/<app>/...`; changing one without write access asks the user; the user's own files outside the `Andruna` folders are not reached | Decided by the maintainer, 2026-12-22; the paths are proposed ([ADR 0255](../decisions/0255-shared-storage-between-apps.md)) |
| The media store lists the files that are in the apps' folders, also those the user put there, with details read from them by sysd | Decided by the maintainer, 2026-12-22 ([ADR 0256](../decisions/0256-the-media-index.md)) |
| The user may set any app as installed from Google Play; a curated list sets some apps for every user; changes are reported automatically as disclosed in the terms | Decided by the maintainer, 2026-12-05 ([ADR 0174](../decisions/0174-installer-of-record-set-by-the-user.md)) |
| An app's process has the supplementary groups Android gives it, `chown` to them and `user.` extended attributes are kept with the file; `/proc/meminfo` and `/proc/cpuinfo` describe the PC; the system statistics Android refuses apps (`/proc/stat` and others) are `EACCES` | Proposed ([ADR 0197](../decisions/0197-what-kernel-files-groups-and-attributes-answer.md)) |
| Drawing over other apps and changing system settings are not allowed at install and follow the user's answer in sysd's dialog, which the app's settings page opens; `Settings.System` keeps what apps with the access write, and writes to `Secure` and `Global` throw; the manager's app page turns runtime permissions and these accesses on and off, and taking one back ends the app where Android does | Proposed ([ADR 0203](../decisions/0203-permissions-the-user-allows-and-takes-back.md)) |
| Links of an app's own URI schemes in a Windows browser open the app after the user agrees (a box at install that is on, a switch per app); only exported `BROWSABLE` activities, the URI alone; never a scheme of Windows or another program; verified `https` links stay in the browser | Proposed ([ADR 0199](../decisions/0199-links-from-windows-open-the-app.md)) |
| A web link an app opens goes to another app only when the link's site named that app (`assetlinks.json`, Android's rules), and to Windows' browser otherwise; the site is asked at install, at an update and when the user wants it, and a site that could not be read confirms nothing; `DomainVerificationManager` answers with that state | Proposed ([ADR 0249](../decisions/0249-verified-site-links.md)) |
| An app whose user chose a proxy or a network adapter for it is told `127.83.0.1:3128` as its HTTP proxy, where Andruna's service passes the connection on and adds the login; an app tied to an adapter has only that network, and none while the adapter is gone unless the user allowed another; other adapters of the PC are networks an app gets when it asks for one | Proposed ([ADR 0250](../decisions/0250-an-app-s-own-proxy-and-adapter.md)) |

### Installer of record set by the user

Rule 2 has one decided exception. The user may set any app as installed
from Google Play in the app's settings in the management app; Andruna
then reports `com.android.vending` as the app's installing and initiating
package, with no initiating signing info and `PACKAGE_SOURCE_STORE`.
Andruna also ships a curated global list of apps set this way for every
user; the maintainer adds each entry by hand from the reports, and an
entry applies only to the signing certificate it names. The user can
turn the setting off for any app, including one on the list.

- The setting is offered for every app. Andruna does not exclude any
  category; the user decides and bears the outcome.
- The value stays on the PC. Andruna never sends it to Google and never
  presents it as a Play licence, a Play Integrity verdict or a purchase.
  Licence checks and Play Integrity keep their honest results, and the
  setting's text says so.
- Turning the setting on or off sends an automatic report, as disclosed
  in Andruna's terms: the package name, version code, signing certificate
  digest, Andruna version, how the setting was changed, the signals
  Andruna saw and whether the app got past its check. Reports carry no
  user or device identifier and are published, grouped per app and
  version, as public issues.

See [ADR 0174](../decisions/0174-installer-of-record-set-by-the-user.md).

## Review

A change that replaces an operation, reports a false result, invents a
capability or adds a package-specific exception is a merge blocker until it
is removed or redesigned. Reviewers check this before correctness.
