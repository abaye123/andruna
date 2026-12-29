# Security

## Threat model

An installed app may be malicious or compromised. It runs our code and its
own native code in its process. Andruna must keep it from:

- reading or changing the user's files outside what the user granted,
- reading another app's data or Andruna's account tokens,
- using camera, microphone or location without both Android and Windows
  consent,
- impersonating another package to sysd or to Google services.

Not in scope: a malicious user, kernel exploits, side channels.

### Windows an app owns

With `window_owner = "app"` ([ADR 0172](../decisions/0172-app-owned-window.md))
the app process creates its task window and draws its chrome. An app
process could already create visible top-level windows of its own (every
app runs native code on the user's desktop); what changes is that the
task window's title bar, back buttons and bottom bar are drawn by the app.

| Threat | With the app-owned window | Mitigation |
| --- | --- | --- |
| Spoofing another window (a fake prompt, another app's frame) | Possible with any window, and the task window's chrome is the app's | sysd watcher of the app's top-level windows (planned); the title, icon and AUMID are accepted as the app's |
| Covering the screen (topmost, full screen) | Possible, as before | The watcher drops topmost from app windows (planned); Task Manager and the manager's stop button |
| Keylogging other apps through shared input queues | Removed: no app thread is a child of sysd's compositor thread any more | None needed |
| Messages to other apps' windows (`PostMessage`, `SendMessage`, `SetWindowPos`) | Possible between two apps (both low integrity) | Per-package job with `JOB_OBJECT_UILIMIT_HANDLES` if the security probe allows it; the window ignores posted input messages |
| Clipboard read while focused, bypassing the broker | Possible (spike S9 part D) | `UILIMIT_READCLIPBOARD`/`WRITECLIPBOARD` in the per-package job if WebView2 copy and paste can go through the broker |
| Hiding the location indicator | Possible if the app draws it | sysd draws the indicator in a window of its own above the app's window |
| IME text or a keyboard layout for another app | Possible to ask for | sysd forwards IME text only from the focused task window, andruna_inputd delivers only to an editor of the sender's uid; sysd accepts only layouts Windows has and builds the key map itself |
| Malformed window channel messages | Possible | Strict decoding and field checks in `andruna_ipc::window`, message order per window; a violation ends the channel |
| Foreground stealing | Within Windows' foreground rules, once focused | Windows' foreground lock; `UILIMIT_HANDLES` limits it to the job's windows |

### At rest

- **App secrets.** Keys apps keep in the Android Keystore are in the TPM,
  or encrypted with DPAPI where there is none
  ([ADR 0091](../decisions/0091-android-keystore-backed-by-the-tpm.md)).
  A copy of the disk or profile does not give them away.
- **App files are not encrypted**
  ([ADR 0092](../decisions/0092-app-data-at-rest-no-directory-encryption.md)):
  users must never lose their data, and directory encryption can make it
  unreadable after a password or TPM reset. Andruna never encrypts
  existing user data. App files are readable by programs running as the
  same Windows user and by administrators, and a copy of the disk or
  profile contains them.

Honest limits: Windows binds DPAPI, the TPM provider and file ACLs to
the user, not to a program. A program running as the same user can read
app files as the user can and can ask Windows to use the user's keys; a
program running as administrator can do anything. The keystore stops
theft of keys from a copy; it does not stop malware that runs as the
user or as administrator.

## Isolation: one AppContainer per package

- Every package gets an AppContainer profile at install (SID derived from the
  package name and a per-install salt). The app process runs in it with a
  low-integrity, restricted token.
- Capabilities follow the package's granted Android permissions:

| Android permission | AppContainer capability / mechanism |
| --- | --- |
| `INTERNET` | `internetClient`; see [Network access](#network-access) |
| `ACCESS_LOCAL_NETWORK` with `INTERNET` | `privateNetworkClientServer`, and lx checks every local address ([ADR 0247](../decisions/0247-the-home-network-is-asked-for.md)) |
| `CAMERA` | Brokered by sysd: the app never opens the camera device itself, and has it only while it is in use ([ADR 0248](../decisions/0248-permissions-for-an-app-in-use.md)) |
| `RECORD_AUDIO` | Brokered by sysd: sysd captures the default microphone after the permission check and passes the frames, silence while the app is not in use (ADR 0248); never loopback (see [Audio capture](#audio-capture)) |
| `ACCESS_*_LOCATION` | Brokered by sysd; runtime permissions (ADR 0134), only while the app is in use unless the user allowed it all the time (ADR 0248); needed for Bluetooth scanning before API 31 |
| `READ_CONTACTS`, `WRITE_CONTACTS` | Brokered by sysd, which reads Windows' contacts after the permission check (runtime permissions, ADR 0134); nothing is kept on disk or logged but counts, and nothing is written ([ADR 0231](../decisions/0231-contacts-from-windows.md)) |
| `ACCESS_WIFI_STATE`, `CHANGE_WIFI_STATE`, `CHANGE_NETWORK_STATE` | Brokered by sysd: names and scans also need location (runtime permission, while in use) and Windows' own consent; a network is joined only after a dialog, with a profile Windows does not store, and the user's profiles and passwords are never read ([ADR 0267](../decisions/0267-wifi-networks-for-apps.md)) |
| `BLUETOOTH_SCAN`, `BLUETOOTH_CONNECT` | Brokered by sysd: the system server checks them (runtime permissions, group NEARBY_DEVICES) and sysd uses the PC's radio; the app process never opens it ([ADR 0135](../decisions/0135-bluetooth-on-the-pcs-radio.md)). Pairing always asks the user in Windows' own dialog; an app's socket is a pipe to sysd, and a connection it accepts can be fetched only by a process of that app ([ADR 0268](../decisions/0268-classic-bluetooth-for-apps.md)) |
| (none) Text to speech | Brokered by sysd, as Android asks no permission for it: Windows synthesizes the text into memory, in a process apart from sysd, and the app gets the sound over a pipe; the text is not kept or logged ([ADR 0239](../decisions/0239-text-to-speech.md), [ADR 0287](../decisions/0287-voices-in-processes-of-their-own.md)) |
| Storage / media | Brokered: Storage Access Framework and MediaStore are served by sysd, which runs a Windows file picker outside the container |
| `READ_MEDIA_*`, `READ_EXTERNAL_STORAGE`, `MANAGE_EXTERNAL_STORAGE` | Brokered by sysd: other apps' files in the `Andruna` folders, opened by sysd after it checked the user's answer and the file Windows opened; never the user's other files; the content is parsed only by sysd's bounded parsers ([ADR 0255](../decisions/0255-shared-storage-between-apps.md), [ADR 0256](../decisions/0256-the-media-index.md)) |

- Brokered access also checks Windows privacy settings for Andruna, so both
  consents apply.
- The app's data directory, its APK directory and the runtime files are the
  only file system locations the container can reach (ACLs set at install).
  While microG is on, its code (not its data) is readable too
  ([ADR 0192](../decisions/0192-microgs-code-is-readable-to-every-app.md)).
  Before each start sysd reads the descriptors of the data directory and
  of the guest directories in it, and puts back the install-time access
  where it was changed (a restored backup, `icacls`): never more than
  that, nothing deleted, reparse points left alone.
  The user keeps access to them: Windows admits an AppContainer process
  only where both the user and the package are granted, so no ACL can
  admit the container and exclude the user's other processes (verified,
  ADR 0092).
- GPU access: AppContainer processes can use D3D11; verify ANGLE and DComp
  under the container in spike S7.

### Runtime permissions

[ADR 0134](../decisions/0134-runtime-permissions-and-brokered-capture.md):
the dangerous permissions in `andruna_pkg::permissions::RUNTIME`
(`RECORD_AUDIO` now; location next) are held by an app targeting API 23
or later only after the user allows them. `requestPermissions` reaches
sysd through the system server; sysd shows one dialog per permission
group in the manager ("Allow", "Only this time", "Don't allow"; denied
twice: not asked again), stores the answer in the package record and
announces it to the system server. "Only this time" ends with the app's
process. An app below API 23 holds them from install, as on Android, and
sysd asks the user before its first brokered use.

Special app accesses (all files, drawing over other apps, changing system
settings) are never granted at install: the app opens a page, sysd asks the
user, and the answer is the app op's mode. The manager's page of an app turns
these and the runtime permissions on and off; app processes cannot send that
request ([ADR 0203](../decisions/0203-permissions-the-user-allows-and-takes-back.md)).

### Permissions and addresses between apps

[ADR 0196](../decisions/0196-signature-permissions-and-uri-grants.md):

- A permission another package declares as `signature` is held only by
  packages with that package's certificate (Android's rotation and
  `knownSigner` rules). The platform's signature permissions are held by no
  package; `SCHEDULE_EXACT_ALARM` is the only exception.
- An app reaches another app's provider that is not exported, or exported
  under a permission it does not hold, only at the addresses and in the
  modes it was granted, until the activity or service start that received
  them ends or they are revoked (`UriGrants` in the system server). The
  granter must have the access itself and the provider must allow it.
- A process can publish only the providers its own package declares.

### Audio capture

Measured (ADR 0114): neither an AppContainer nor a less privileged
AppContainer (LPAC) keeps a process from capturing; Windows' audio
service checks the `microphone` capability only for processes with a
package identity. So capture is brokered
([ADR 0134](../decisions/0134-runtime-permissions-and-brokered-capture.md)):

- An app process asks sysd over its private capture channels; sysd
  checks `RECORD_AUDIO` (asking the user when that is due), opens the
  default microphone itself and sends the frames back. Without the
  permission the open fails as Android's does.
- Loopback capture (what other programs play) is never given to apps.
- Windows' consent applies to sysd, a desktop program ("Let desktop apps
  access your microphone"), so both consents apply.
- Honest limit: an app's own native code can call WASAPI in its process
  and capture without asking; a package identity per app would close
  this (quality debt).

### Network access

Verified on real container processes by
`crates/andruna-sysd/tests/appcontainer_network.rs` (the probes go
through lx's system call dispatch, the path guest code takes);
[ADR 0100](../decisions/0100-network-access-follows-the-internet-permission.md),
[ADR 0101](../decisions/0101-loopback-stays-within-the-package.md).

- **`INTERNET`** gives `internetClient`. `ACCESS_LOCAL_NETWORK` alone gives
  nothing.
  Name resolution (lx's resolver, ADR 0065), TCP, UDP and TLS work.
- **Without `INTERNET`** lx gives Android's answers from the token: an
  internet socket fails with `EACCES` at creation, and so does a
  connection to `/dev/socket/dnsproxyd`; bionic's fallback resolves only
  `localhost`, and Java reports `UnknownHostException` for other names.
  Windows alone would drop UDP silently, so a receive would wait for its
  timeout.
- **The local network** needs the user's permission, by Android 17's rules
  ([ADR 0247](../decisions/0247-the-home-network-is-asked-for.md)). A
  refusal has two layers. Windows blocks a token without
  `privateNetworkClientServer` on the networks the user marked Private (or
  Domain). lx, NSD, downloads and WebView refuse local addresses on every
  network. On a network marked Public only the second layer stands, and it
  runs in the app's process: native code that calls Windows directly gets
  past it there. Devices of a Public network cannot connect to an app's
  servers.
- **An app's own proxy and adapter**
  ([ADR 0250](../decisions/0250-an-app-s-own-proxy-and-adapter.md)) are the
  user's settings, not a boundary: native code that calls Windows directly
  passes both by. sysd carries the connections to the proxy and adds its
  login, which the app never has. It connects only for a process whose token
  has the internet, checks the local network's permission at the address it
  reached, never connects to this PC for an app beyond the proxy the user
  named, and refuses while the choice cannot be read.
- **Loopback** works within a package: a process reaches its own
  listening sockets and those of the package's other processes on
  `127.0.0.1`, `::1` and the wildcard addresses. Loopback to or from
  another package or a program outside any container is blocked by
  Windows (the guest sees `ETIMEDOUT` after about a second). No package
  gets a loopback exemption: it would open every local server on the PC
  to every app.
- **Named local sockets** (`AF_UNIX`, abstract or by path) connect the
  processes of one package only. Behind a name is a Windows pipe in the
  AppContainer's own directory, so another app neither finds it nor can
  take the name; who the peer is, Windows says
  ([ADR 0272](../decisions/0272-named-local-sockets-of-an-app.md)).
- **Listening sockets** need no firewall rule: an app listening on
  `0.0.0.0` or `::` brings up no Windows Defender Firewall prompt;
  inbound connections are decided by the container's capabilities.
- Not verified yet: a network with the Private profile, and inbound
  connections from another device.
- **WebView** content runs in the app's own container: the WebView2
  browser processes are started by the app process and inherit its token
  and capabilities, so a page reaches the network exactly when the app
  holds `INTERNET`, and the WebView2 profile (cookies, storage, cache) is
  in the package's data directory
  ([ADR 0116](../decisions/0116-webview-on-webview2.md), verified by
  `crates/andruna-webview/tests/appcontainer.rs`).

### Warm processes and AppContainer

A process cannot change its AppContainer after it starts. A generic warm pool
would therefore run outside any container, which is not acceptable. Options,
decided in spike S7:

1. Warm one host process in the container of the package most likely to be
   opened next (recently used).
2. Create the process suspended in the right container at launch, and map
   the already-built boot image section into it, so the cost is process
   creation plus runtime init, without boot image load.

S7 measured both ([results](../plan/spike-results/S7.md)); option 2 is
proposed in [ADR 0035](../decisions/0035-warm-process-strategy.md), file
access and the channel to sysd in
[ADR 0036](../decisions/0036-appcontainer-file-access-and-sysd-channel.md).

## Identity

- sysd identifies every Binder peer by its process token (AppContainer SID),
  never by what the process says. `getCallingUid` is derived from that.
- Each package has a stable Android uid assigned at install.

## Secrets

- Google account master tokens and other credentials live only in sysd,
  encrypted with DPAPI. Apps receive scoped tokens through `AccountManager`.
- **Accounts of apps** ([ADR 0245](../decisions/0245-accounts-of-apps.md))
  are kept the same way in a file of their own. The app that owns the type
  and apps signed with the same certificate manage them; another app sees
  one, or gets a token of it, only when the authenticator or the user
  allowed it.
- **Saved passwords** ([ADR 0208](../decisions/0208-saved-passwords.md)) are
  in one file of sysd, encrypted with DPAPI, each bound to a package and
  its signing certificates. The app gets one after the user's choice in a
  list the manager draws and, where it is set up, Windows Hello. Windows
  Hello is a question here and not the key of the file: a program running
  as the same user can decrypt it.
- No secret is passed on a command line or in an environment variable.
- **Android Keystore** ([ADR 0091](../decisions/0091-android-keystore-backed-by-the-tpm.md)):
  served by sysd (`andruna-keystore`) behind the system server's
  keystore2 service. RSA-2048, P-256 and P-384 private keys are created
  non-exportable in the TPM (Microsoft Platform Crypto Provider) when the
  TPM can serve every use the key allows, and report
  `TRUSTED_ENVIRONMENT`; other private keys are in the Microsoft Software
  Key Storage Provider (DPAPI) and report `SOFTWARE`. AES and HMAC keys
  are kept in per-package files encrypted under a store key that only the
  TPM (or DPAPI without a TPM) unwraps. Namespaces are per package, from
  the caller's identity. There is no key attestation: requests for it
  fail with `ATTESTATION_KEYS_NOT_PROVISIONED`, and no Google-rooted chain
  is produced. Diagnostics shows which protection is in use.
- **A backup of an app's data**
  ([ADR 0263](../decisions/0263-backup-of-an-apps-data.md)) is always
  encrypted with the user's password (Argon2id, AES-256-GCM). It holds
  sign-in tokens and never a keystore key. Its parser is fuzzed
  (`crates/andruna-backup/src/tests.rs`), and an app process cannot ask for
  a backup or a restore.
- **App data at rest** ([ADR 0092](../decisions/0092-app-data-at-rest-no-directory-encryption.md)):
  app files are not encrypted, and Andruna never encrypts existing user
  data. The keystore is the protection for secrets.

## Package trust

- APK signature verification (v1 to v4) before install and before every
  update; an update must match the installed signer lineage.
- Packages that claim to be Google's (Play services, Play Store, Services
  Framework) are installed only if signed by Google's certificate.
- The microG package may be presented with Google's public signing
  certificate only if it is signed by microG's own key
  ([Google services](07-google-services.md)).

## Attack surface in Rust

Every parser of untrusted input is Rust with fuzzing in CI: Binder
transaction parsing, ELF parsing, APK/zip/manifest/resources parsing (where
not done by AOSP code), the adbd protocol, IPC messages to the manager.

## Supply chain and updates

- All shipped binaries are code-signed and timestamped.
- Self-update (ADR 0193) downloads only from the project's releases, and
  only after the user agreed. Before the installer runs it must have the
  published size and SHA-256, an intact signature by a certificate pinned
  in the manager, and the offered version in its version resource; it is
  held open from that check until it runs, in a folder no AppContainer can
  reach. ADR 0193 says how the certificate can be changed.
- Extra components (ADR 0286) come from a list signed with the same
  certificate, which names every file by size and SHA-256. The manager
  unpacks a zip only after its hash matched, and sysd checks and installs
  the APKs as any other.
- Dependencies pinned by version and checksum; `cargo deny` for licenses and
  advisories in CI.

## Honest limits, stated to users

Until AppContainer isolation is complete and verified, the product states
plainly that apps run with the user's rights. The
first public preview ships with isolation on.
