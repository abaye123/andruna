# First public alpha: release checklist

What must be true before Andruna 0.1.0-alpha.1 is published as the first
public alpha (roadmap phase 4, with what phases 5 and 6 brought). Each row
has its status on main as of 2026-12-03 (main at `9909fbd`, the alpha.1
candidate's commit) and a footnote with the evidence; R1, R4, R5 and R11
are updated for 0.1.0-alpha.2 (main at `9cb77b6`, 2026-12-06, the
third alpha.2 candidate). The
maintainer closes each phase and decides the release.

Status words: **Done** (evidence on main), **Partial** (some of the
criterion has evidence, the rest is named), **Not done**, **Decision**
(the maintainer decides).

## Summary

The maintainer's goal is now a first public **alpha**, 0.1.0-alpha.1, built
from the final main. What main has, beyond the windows, input and services
of the earlier summary (`2b48840`, `213432d`, `9f0040d`, `fe077da`,
`e749c17`, `a578efd`, ADR 0085 to 0111):

- **Sound** through WASAPI with per-app mixer entries, audio focus and
  ducking, Ogg Vorbis and Opus (`57b4f03`, `ee284bb`, `d5c36d6`; ADR 0114,
  0115, 0126); the **microphone** as a runtime permission with an
  Android-style dialog, captured by sysd (`bb58888`, ADR 0134); **Windows
  media controls** for an app's media session (`d581c79`, ADR 0133).
- **WebView** on WebView2 (`7558e74`, `7210bd1`, `a01687d`, `c3123db`; ADR
  0116, 0117).
- **App native libraries** (`530461c`, ADR 0112, 0113), NDK graphics
  (`aad7606`, `3d17c60`, ADR 0121), and **arm64 translation** on x64
  (`d5c83a6`, `3d60fed`, `650747d`, `9f4acb3`; ADR 0118, 0119): 5 of 5
  x64 native apps and 6 of 6 arm64-only apps open and keep running
  (TIC-80's GLES 1 library loads since `8b008c6`).
- **Device services:** power and wake locks (`48305de`, ADR 0123), Wi-Fi
  state (`51df11a`, ADR 0124), services for absent features (`c2cec64`,
  ADR 0125), **Bluetooth on the PC's radio** (`339a690`, ADR 0135) and
  **location** from Windows or chosen by hand (`5b7f5cf`, ADR 0136), both
  behind runtime permissions, a trust service without a lock screen (ADR
  0137), ordered key and text input (`c3dc1de`), stale app code
  recompiled at start (`cae5a47`), the status
  bar (ADR 0130), target-SDK compat changes, DNS and Windows' CA roots
  (`f40e628`, ADR 0127), media store and platform package info (`5f6b414`,
  ADR 0128, 0129).
- **Apps:** the sweep grew to 49 apps without native code: 49 install, 42
  draw, 41 survive typed input; ten apps are used end to end by scripts
  (`c2cec64`, `4431a05`, `ab1aae8`; docs/plan/phase3/app-sweep.md).
- **Product:** idle stop 45 s after the last app (`0103e12`, ADR 0132);
  problem reports and feature requests through a prefilled GitHub issue
  with personal data redacted, and issue forms in the repository
  (`ca1182a`); version 0.1.0-alpha.1 (R11).

- **Since `f9d6be7`:** background processes without console windows,
  app data directories prepared and re-secured by sysd, the framework's
  boot image extension inside the boot image view (`04a64c0`); the
  compatibility scanner (`5c14232`); system features from the PC (ADR
  0138); system services apps ask for by name, 17 of 18 answering
  (`media_metrics` absent; ADR 0139); every public SDK class on the boot
  class path except 197 documented absences, `org.apache.http.legacy`,
  honest PdfRenderer and RTP failures, managed heap 256m/192m (`c88952d`,
  ADR 0140).

- **Since `c88952d`:** DSA APK signatures (ADR 0141); the arm64
  translator's HWCAP; commit on first touch (ADR 0143: about 310 MB of
  commit per app process instead of 1.1 to 1.4 GB); system server calls
  real apps make and shared storage in each app's data (ADR 0142, 0146,
  all files access only with the user's consent); the WebView package
  (ADR 0144); `telephony.registry` (ADR 0147); the bottom bar, the
  location indicator and toasts that fit (ADR 0145); bundle installs
  (ADR 0149); the CA stores and proxy from Windows (ADR 0148);
  MediaCodec, MediaExtractor and MediaPlayer with video and streams (ADR
  0150); manual location reaching listeners (ADR 0153);
  `org.apache.http.legacy` in dex2oat's class loader context; the system
  server's input without andruna_inputd (ADR 0154); libsigchain in the
  global group, so crash handlers apps install no longer take ART's
  implicit null checks; netstats (ADR 0155); the PC's cameras through the
  legacy Camera API and a media store that keeps an app's own items (ADR
  0151, ADR 0128 amendment); system server calls Waze makes (`9909fbd`).

**The third alpha.2 release candidate** (0.1.0-alpha.2, 2026-12-06) is
built from main `9cb77b6` with the same guest stages as the second (farm
run 47671025566; the farm run of `9cb77b6` reused every stage): signed,
every binary checked (R1), its x64 payload tested with 56 apps installed
before a fresh sysd starts an app, and the manager's end-to-end test
with the Hebrew crash dialog's send step (R5). It fixes two crashes the
maintainer met with the second candidate: an app crash in d3dcompiler
because a guest thread's stack bounds were wrong, and the manager
closing on "Send report"; it also has the single report flow (the
report worker, or saving to a file). The second candidate is superseded.

**The second alpha.2 release candidate** (superseded) is
built from main `062f9d3` with the guest stages of its farm run
(47671025566; CI 47671025393 and the Installer workflow 47671025528
green): signed, every binary checked (R1), its x64 payload tested with a
private root, with 45 apps installed at once before a fresh sysd starts
an app (R5). It replaces the first candidate below, which is defective:
with many packages installed no app opened, because sysd's control pipe
to the system server deadlocked at its first start (fixed in `0134790`
and `8c0f4ec`, tested by `crates/andruna-sysd/tests/many_packages.rs`).
This main also has memory fix 3 (ADR 0173), the QA fixes and right to
left text in the manager and the installer.

**The first alpha.2 release candidate** (defective, see above) is built from
main `93dd2c8` with the guest stages of its farm run (47636285879; CI
47636285809 and the Installer workflow 47636285950 green, the Installer
workflow's end-to-end jobs on x64 and ARM64 included): signed, every
binary checked (R1), its x64 payload tested with a private root and
installed over the alpha.1 candidate's payload (R5). A first alpha.2
build of the same commit lacked the WebView provider and is withdrawn
(R1). What follows in this paragraph is about alpha.1.

**The alpha's release candidate** is built from the final main `9909fbd`
with the guest stages of its farm runs (47156818726 and the Installer
workflow's 47156818915, both green): signed, every binary checked (R1),
its x64 payload smoke-tested with a private root and installed over the
`bd9b7c6` candidate (R5), ARM64 smoke-tested only in CI, its numbers in
the release notes (R9). The `bd9b7c6` candidate is superseded. Known
issues removed for this main: the commit charge per app process (ADR
0143) and DSA-only apps (ADR 0141).

## Phase 2: headless framework and system server

| # | Exit criterion | Status | Evidence |
| --- | --- | --- | --- |
| 2.1 | sysd with servicemanager and Binder over shared memory | Done (x64 and ARM64) | [^p2-1] |
| 2.2 | A test APK is installed (parsed, verified, dex2oat) | Done (x64 and ARM64) | [^p2-2] |
| 2.3 | Its Activity reaches `onResume` headless | Done: from the installed product in CI on x64 and ARM64 (end-to-end test, run 46730768625), and in local runs on x64 | [^p2-3] |
| 2.4 | Binder round trip meets its target (under 20 us) | Done with the default (adaptive) spinning: p50 about 6 to 7 us. Spinning now stops when calls are sparse, and idle costs no CPU (ADR 0102). Not met without spinning: p50 about 21 us on a light load, 21 to 28 us on a loaded machine. Measured on a loaded x64 machine only | [^p2-4] |

## Phase 3: windows, graphics and input

| # | Exit criterion | Status | Evidence |
| --- | --- | --- | --- |
| 3.1 | HWUI draws through ANGLE into a DirectComposition window | Done: activities draw into real Windows windows through HWUI, ANGLE and the compositor; dialogs and popups get their own surfaces; `SurfaceView` and `TextureView` content shows | [^p3-1] |
| 3.2 | Freeform resize with configuration changes | Done: every window resizable; resizable apps get configuration changes at the new size, others keep their size (centered or scaled down); phone portrait default, presets, remembered placement | [^p3-2] |
| 3.3 | Mouse, touch, keyboard, IME (Hebrew) | Done: keyboard, Hebrew layout and committed text reach an EditText in a real window; taps and strokes through a synthetic touch screen reach apps in the sweep | [^p3-3] |
| 3.4 | Several pure-Java open-source apps usable end to end | Done on x64: of 49 apps, 42 draw and 41 run 8 s and survive typed input; ten used end to end by scripts (among them Diary in its WebView). Not run on ARM64 | [^p3-4] |

## Phase 4: desktop product preview

| # | Exit criterion | Status | Evidence |
| --- | --- | --- | --- |
| 4.1 | Installer | Done: per user, both architectures, runtime, system root and the Android framework included (the framework's boot image extension written at install), signed, end to end in CI on x64 and ARM64 | [^p4-1] |
| 4.2 | `andruna-launch` | Done: starts sysd and the app, uninstall entry; reports a refused start in a Windows dialog | [^p4-2] |
| 4.3 | Start menu | Done: shortcut per launcher activity with icon and AppUserModelID; removed with the app and with Andruna | [^p4-3] |
| 4.4 | Manager app (library, app page, settings) | Done, plus Diagnostics (now with the keystore's data protection status); clear cache and clear data through sysd, window size presets; checked end to end with a real app (Notally from F-Droid) on a private sysd: install dialog, library, app page, open, clear cache and data, window preset, uninstall of the running app. GPU preference says "not available yet" | [^p4-4] |
| 4.5 | Notifications | Done on x64 (local runs): an app's notification reaches the manager's bridge to Windows notifications, toasts show as bubbles over the app's window; the installed product carries the framework. The logo is drawn from the app's icons, else the app's own icon (ADR 0200) | [^p4-5] |
| 4.6 | Clipboard | Partial: done in development builds on x64: an app's activity (no window) copies and pastes Hebrew through the system server's `clipboard` service, sysd's broker and the real Windows clipboard (local run, not in CI). The installed product now carries the framework; not re-run in a windowed app | [^p4-6] |
| 4.7 | File pickers | Partial: done in development builds on x64: an app's activity asks for a document, the picker is answered through sysd's dialog queue, and the app reads it through the documents provider (local run, not in CI); the Windows file dialog itself is tested from sysd to the manager. The installed product now carries the framework; not re-run in a windowed app | [^p4-7] |
| 4.8 | AppContainer isolation on | Done: every app process in its own AppContainer, no fallback; capabilities from granted permissions; network access follows INTERNET (ADR 0100), loopback stays within the package (ADR 0101) | [^p4-8] |
| 4.9 | Crash dialog and diagnostics | Done | [^p4-9] |
| 4.10 | Spikes S6 and S7 done | Done (written results) | [^p4-10] |
| 4.11 | First public preview | This checklist | |
| 4.12 | Android keystore (not a roadmap criterion; data apps keep on the PC) | Done: apps use the AndroidKeyStore provider through the system server's keystore2 service and sysd (AES-GCM encrypt and decrypt, EC P-256 sign and verify, list, delete; another app cannot see the keys), keys in the TPM or the software provider, removal at uninstall with data, all tested; `FEATURE_HARDWARE_KEYSTORE` is not reported | [^p4-12] |

## Release items

| # | Item | Status | Evidence |
| --- | --- | --- | --- |
| R1 | Installer built from main at the release commit, both architectures, signed and timestamped; signer and timestamp verified | Done for alpha.2: the third candidate from `9cb77b6`, 287.9 MiB, SHA-256 `BAEEE54479AEC71B1A8E83F1773B97A9EA55A1FD70A7DA107CBC41830DBAAA3D`; 505 files checked, none unsigned. Superseded: the second candidate from `062f9d3` (SHA-256 `86B2175C...A9B05AAF`). The first candidate from `93dd2c8` (SHA-256 `5EE43929...FA198A8705`) is defective (no app opens with many packages installed). Alpha.1: `9909fbd`, 263.8 MiB, SHA-256 `427F2B8F1CE2E6BC172F5C59DBF1AEDB3415CFDD66E609D460B2BB477EA1D7DF` | [^r1] |
| R2 | Signing certificate Windows trusts (today a self-signed certificate: SmartScreen warns) | Decision | [^r2] |
| R3 | SHA-256 of the installer published with the release | Not done (the user docs ask users to compare it) | [^r3] |
| R4 | Symbol archives of the release build kept, not in the installer; from alpha.6 on both (x64, arm64) uploaded to the release beside it, names unchanged (ADR 0280) | Written for the third alpha.2 candidate (x64 150.8 MiB, ARM64 145.8 MiB; second and first candidate 150.4 and 145.8 MiB; alpha.1: 125.3 and 121.7 MiB); to be kept with the release | [^r4] |
| R5 | End-to-end test green on the release installer, x64 and ARM64 | Partial: third alpha.2 candidate on x64, its payload with a private root: with 56 apps installed, a fresh sysd starts Notally, Diary and TIC-80 to onResume and their window in 1.3 to 2.1 s; 11 of 11 native apps open; the manager's end-to-end test with the Hebrew crash dialog's send step. Not run for it: the window sweep of all apps, typed input, the upgrade over alpha.1. Second candidate on x64, its payload with a private root: 45 of 45 apps that could be downloaded to their first frame (4 not downloaded), 11 of 11 native apps open, and with the 45 installed a fresh sysd starts Notally and Diary to onResume and their window in under 2 s; the manager's end-to-end test; the Installer workflow's end-to-end test on x64 and ARM64 for `062f9d3`. Not run for it: typed input and scripted use, the upgrade over alpha.1. First candidate, on x64, its payload with a private root: 49 of 49 apps to their first frame and through typed input, 11 of 11 native apps open, 12 of 20 scripted apps usable (seven scripts expect English text or left-to-right positions, and apps now open in Hebrew on this PC), installed over the alpha.1 candidate's payload; the Installer workflow's end-to-end test (silent install, uninstall) on x64 and ARM64 for `93dd2c8`. ARM64 smoke-tested only. The NSIS installer itself was not run on this PC | [^r5] |
| R6 | Isolation stated honestly to users (04-security.md) | Done: user docs, Permissions and isolation, Privacy (network access and app keys) | [^r6] |
| R7 | User docs in English and Hebrew, matching the product | Done for main at `f9d6be7` (location, Bluetooth, the map's OpenStreetMap connection in Privacy), without screenshots | [^r7] |
| R8 | Screenshots in the user docs (01-product.md asks for them) | Not done | [^r8] |
| R9 | Release notes | Draft for `9909fbd`: [RELEASE_NOTES-0.1.0-alpha.1.md](RELEASE_NOTES-0.1.0-alpha.1.md) and [Hebrew](RELEASE_NOTES-0.1.0-alpha.1.he.md), numbers from the candidate; the SHA-256 line at release | |
| R10 | Third-party notices complete for everything in the installer (ART, ANGLE, ICU, the system root, .NET, Windows App SDK) | To verify against the staged files | [^r10] |
| R11 | Version 0.1.0-alpha.2 in the product (installer name, About page, sysd) | Done | [^r11] |
| R12 | Product name check (trademarks, domains) | Decision (open question 13) | [^r12] |
| R13 | An issue tracker for problem reports | Partial: the manager opens prefilled issues on the repository's GitHub issues, and the repository has issue forms for problems and feature requests; whether issues are open to the public is the maintainer's decision | [^r13] |
| R14 | Outside contributions: the CLA is a draft | Decision before accepting contributions (not needed for the release itself) | [^r14] |
| R15 | Phase 1 closed by the maintainer (evidence on x64 and ARM64; Linux comparison of the lx suite open) | Done: phases 1 and 2 closed by the maintainer on 2026-12-01 (docs/plan/roadmap.md) | [^r15] |
| R16 | Memory requirement measured (the RAM proposal is the maintainer's to confirm) | Done on x64 with apps in their windows: sysd (with the compositor), servicemanager and andruna_inputd about 49 MiB private working set, the system server 127 MiB, Notally 170 MiB and 2048 201 MiB with their windows; one app 345 to 377 MiB in all, commit about 0.9 GB. Two apps at once and ARM64 not measured. Proposed: minimum 8 GB, recommended 16 GB | [^r16] |
| R17 | Upgrade in place over the previous release: apps listed and starting, their data, permissions and choices kept, no read-only file in the program folder, a second update over the result (`tests/upgrade/run.ps1 -Mode Installer` on the release installer, in a profile without Andruna: a CI runner or Windows Sandbox) | Gate from 0.1.0-beta (maintainer, 2026-12-18). The installer mode runs in the Installer workflow (`upgrade` job, x64 and ARM64); the data root mode passed on x64 over alpha.4's program folder with the branch's sysd; the alpha.4 data root is read by `crates/andruna-sysd/tests/upgrade.rs` in every CI run | [^r17] |

At release time, update the four hand-maintained site pages to the new
version, installer link, file name, size, SHA-256 and date:
`site/download/index.html`, `site/en/download/index.html`,
`site/index.html` and `site/en/index.html`. The changelog pages are
generated by `site/tools/build_changelog.py`; these four are not.

## Open questions for the maintainer

1. Release the third alpha.2 candidate built from `9cb77b6` (R1)?
2. Signing certificate for the public installer (R2).
3. Issue tracker (R13): public issues on the repository, with the bug and
   enhancement labels the forms use.
4. The privacy page promises that anything that sends data in later
   versions will be off until the user turns it on (from 01-product.md
   M-5). Confirm.

Decided: sysd and the system server stay 45 s after the last app ends,
then stop on their own (maintainer, 2026-12-02;
[ADR 0132](../decisions/0132-sysd-stops-45-seconds-after-the-last-app.md),
branch `p4-idle-stop`).

## Evidence

[^p2-1]: [docs/plan/phase2/binder.md](../plan/phase2/binder.md) "What exists"
    (broker, sysd starts servicemanager); [ADR 0066](../decisions/0066-shared-memory-on-pagefile-sections.md);
    [docs/plan/phase4/e2e.md](../plan/phase4/e2e.md) step 2 (the installed sysd
    runs servicemanager and andruna_inputd) and "In CI on x64 and ARM64"
    (run 46259222311).
[^p2-2]: [docs/plan/phase2/pkg.md](../plan/phase2/pkg.md) "Goals and status";
    e2e.md step 3 (three packages installed with dex2oat, `oat\x86_64` and
    `oat\arm64`).
[^p2-3]: Merge `f43d40d`;
    [docs/plan/phase2/headless-activity.md](../plan/phase2/headless-activity.md)
    "Verified" and "Numbers" (`cargo test -p andruna-sysd --test headless`,
    `test_apk_activity_reaches_on_resume`: StartPackage to
    `activity_resumed` 1.4 to 2.9 s cold, 0.5 to 1.1 s with the system
    server running). Run again for this checklist on main `7327c0c` with
    the farm's stages of run 46710121175 (2026-12-01, x64: passed; StartPackage to `activity_resumed` 1.7 s cold, 0.73 s with the system server running; and twice more with the memory holds of R16). The test is not
    in a CI workflow, and the framework stages are not run on ARM64 with
    it. Not in the installed product: the installer's runtime stages do
    not include the framework (`.github/workflows/installer.yml`, stages
    art, angle, gles, input), so an installed sysd refuses the framework
    entry (e2e.md step 5).
[^p2-4]: binder.md, libbinder and raw protocol tables (p50 6.7 to 9.9 us
    with spinning, 26.6 to 38.4 us without; "Heavily loaded", before ADR
    0102). Also "Wake-ups, CPU and the spin default (ADR 0102)": four
    wake-ups per round trip, CPU per call for back-to-back and sparse
    calls, idle CPU. Target in
    [docs/spec/05-performance.md](../spec/05-performance.md).
[^p3-1]: Merges `2b48840` (ADR 0085, 0086), `213432d` (ADR 0108),
    `e561532` and `ad32351` (ADR 0120); app-sweep.md "Windowed sweep 1".
    Earlier: [docs/plan/phase3/hwui.md](../plan/phase3/hwui.md) "Part 3",
    "Verification" (`hwui_scene --window` in an app process; CI run
    46237004872 on x64 and arm64) and "What is not done";
    the graphics JNI in libhwui.so (ADR 0076) is what the headless activity
    uses in `bindApplication`; [docs/plan/phase2/headless-activity.md](../plan/phase2/headless-activity.md)
    "Next" (the decor view and the window natives).
[^p3-2]: Merges `213432d` (resize with configuration changes) and `9f0040d`
    (ADR 0109, 0110). Earlier: [docs/plan/phase3/display-config.md](../plan/phase3/display-config.md)
    "Verification" (`tests/display_events.rs`, `tests/activity.rs`,
    `framework_configuration_changes_decide_relaunch_or_on_configuration_changed`,
    `tests/choreographer.rs`; CI framework run 46538349934 on x64 and
    arm64) and "Not done" (delivery to a live activity);
    [docs/plan/phase3/compositor-in-sysd.md](../plan/phase3/compositor-in-sysd.md)
    "Tests"; ADR 0031, 0087, 0088.
[^p3-3]: Merge `fe077da` (keyboard, Hebrew layout and committed text reach an
    EditText in a real window); app-sweep.md "Interaction smoke run"
    (synthetic touch screen). Earlier: [docs/plan/phase3/input-framework.md](../plan/phase3/input-framework.md)
    "Verification" (`tests/input_framework.rs`, `input_services`: Hebrew
    layout, composition and commit), "The framework side" (`cargo test -p
    andruna-app --test run framework_input`: keys, touch, mouse through the
    framework's `InputEventReceiver`; CLICK and TEXT in widgets not
    checked) and "Not done in this round"; ADR 0053, 0054.
[^p3-4]: [docs/plan/phase3/app-sweep.md](../plan/phase3/app-sweep.md)
    "Wide sweep: 49 apps" (49 install, 42 first frames, 41 survive typed
    input), "Usable end to end", "Currency and FOSDEM", "Hebrew layout keys
    and Diary", "Usable apps of the wide sweep"; native apps:
    [docs/plan/phase5/native-libraries.md](../plan/phase5/native-libraries.md);
    arm64 not run. Earlier: "Interaction smoke run 2" (13 of 14).
[^p4-1]: The framework: [docs/plan/phase4/e2e.md](../plan/phase4/e2e.md)
    "The framework in the installer (2026-12-01)" (installer 239.8 MiB,
    installed 605.6 MiB on x64, install 26.3 s x64 and 35.7 s ARM64 in CI;
    the headless test APK reaches onResume from the installed product);
    ADR 0043's amendment.
    [installer/README.md](../../installer/README.md); e2e.md "Goals and
    status", "What works end to end" (38 steps, x64 signed) and "In CI on
    x64 and ARM64" (run 46259222311, unsigned). Stages:
    `.github/workflows/installer.yml` (`stages: art,angle,gles,input`).
[^p4-2]: crates/andruna-launch (`host_failed` in `res/strings.en.txt` and
    `res/strings.he.txt`); app-lifecycle.md "Tests" (`cargo test -p
    andruna-launch`); pkg.md "Uninstall entry"; e2e.md step 5.
[^p4-3]: pkg.md "Start menu shortcuts" (ADR 0034); e2e.md steps 3, 7 and 8.
[^p4-4]: [ui/README.md](../../ui/README.md) "Pages"; `dotnet test
    ui/tests/Andruna.Manager.Tests`; e2e.md step 6 (screenshots of library
    and app page against the installed sysd); branch `p4-manager-real-apps`
    (`crates/andruna-sysd/tests/app_data.rs`, `tests/packages.rs`
    `clear_cache_and_clear_data`, the manager driven through UI Automation
    against a private sysd instance); branch `p4-clear-data-followups`
    (`crates/andruna-sysd/tests/package_reset.rs`; `tests/manager-e2e`,
    also a CI step); data protection status:
    [docs/plan/phase4/keystore.md](../plan/phase4/keystore.md) "Done".
[^p4-5]: Merge `2a85b1e`; ui/README.md "Notifications" (ADR 0033);
    [ADR 0096](../decisions/0096-notification-service.md) (the service,
    toasts; `crates/andruna-sysd/tests/notification.rs`: the test APK
    creates a channel and posts a notification with a PNG icon and a
    content intent, every field of sysd's NotificationPosted checked;
    passed locally on 2026-12-01 with the framework of farm run
    46700613128, 1.4 s from start to the event), ADR 0097 (pending
    intents). Not run again for this checklist.
[^p4-6]: Merge `a55b96d`;
    [docs/plan/phase4/clipboard-and-files.md](../plan/phase4/clipboard-and-files.md)
    "The Java side" and "Verification" (`--test clipboard`, `--test
    broker`, `python java/services/build.py --test`, the system server with
    sysd in `--test clipboard_files`: `broker_connected`) and "Not done";
    ADR 0073, 0089, 0090. From an app: `cargo test -p andruna-sysd --test clipboard_files`
    (`copy_paste_and_open_a_document_from_an_app`) passed on main
    `7327c0c` (2026-12-01, x64, local, an unlocked desktop, the stages of
    R16): the activity reached `onResume` (8.2 s cold), copied Hebrew text
    with ClipboardManager and read it back through the Windows clipboard,
    asked for a document with ACTION_OPEN_DOCUMENT, got its content URI in
    `onActivityResult` (answered through sysd's dialog queue as the manager
    would) and read the document's Hebrew text through the ContentResolver.
    The app has no window, so the test gives it the clipboard focus (a
    stand-in for its window having the focus). Not in CI, not on ARM64,
    not in the installed product (no framework in the installer).
[^p4-7]: clipboard-and-files.md "Verification" (`--test documents`,
    `RealSysdPickerTests`, `WindowsFileDialogTests`, `uri_grants`) and
    "Not done" (document queries need the `CursorWindow` natives); ADR
    0074, 0090. From an app: as in [^p4-6].
[^p4-8]: crates/andruna-sysd/src/appcontainer/mod.rs (module docs: "nothing
    falls back to running outside the container"; `capabilities_for`);
    app-lifecycle.md "What runs" (token SID checked); e2e.md step 5 on x64
    and ARM64; [docs/spec/04-security.md](../spec/04-security.md);
    ADR 0007, 0035, 0036. Network: merge `7327c0c`, ADR 0100 and 0101,
    `crates/andruna-sysd/tests/appcontainer_network.rs` (probes through
    lx in real package containers). Brokered camera, microphone and
    location wait for phase 6.
[^p4-9]: ui/README.md "Crash dialog" and "Diagnostics" (ADR 0070);
    app-lifecycle.md (AppCrashed event); [docs/plan/phase4/symbols.md](../plan/phase4/symbols.md)
    (crash frames, `cargo xtask symbolize` reads a problem report).
[^p4-10]: [docs/plan/spike-results/S6.md](../plan/spike-results/S6.md)
    (ADR 0069, 0070); [docs/plan/spike-results/S7.md](../plan/spike-results/S7.md)
    (ADR 0035, 0036; arm64 not run in S7 itself, AppContainer start on
    ARM64 shown by e2e.md in CI).
[^p4-12]: Merges `a8ef498` and `a033238`;
    [docs/plan/phase4/keystore.md](../plan/phase4/keystore.md) "Done"
    (`crates/andruna-keystore` tests, `tests/tpm.rs` on Intel PTT,
    `crates/andruna-sysd/tests/keystore.rs`, `tests/remove.rs`,
    `crates/andruna-sysd/tests/keystore_app.rs` end to end from two apps)
    and "The system server's service" (branch `p4-keystore-java`); ADR
    0091, 0092.
[^r1]: Third alpha.2 release candidate, 2026-12-06: main `9cb77b6`,
    built in the same worktree as the second (the manager's informational
    version reads `0.1.0-alpha.2+9cb77b6a...`). The guest stages and the
    two jars are the second candidate's: `fetch-guest --dry-run` reports
    every stage with the same inputs as `062f9d3`, and no Java source
    changed. Rust built with `cargo xtask build --release` for x64 and
    arm64 (4.1 min together), then `installeruild.ps1 -SkipRustBuild`
    (signing included, 8.0 min), NSIS 3.11 from the repository's cache.
    `C:\dev\andruna\out\Andruna-0.1.0-alpha.2-setup-arm64-x64.exe`,
    301901640 bytes (287.9 MiB), SHA-256
    BAEEE54479AEC71B1A8E83F1773B97A9EA55A1FD70A7DA107CBC41830DBAAA3D;
    staged x64 507.9 MiB, arm64 497.3 MiB. Signatures: 505 files, 19
    signed with the thumbprint and timestamped (DigiCert), 486 signed by
    their vendor, 0 unsigned. The second candidate's installer and symbol
    archives are kept in `out\` with `.superseded` added to their names.

    Second alpha.2 release candidate (superseded), 2026-12-06: main `062f9d3`,
    built in a worktree of origin/main (no further commits, so the manager's
    informational version reads `0.1.0-alpha.2+062f9d35...`; the
    installer's ProductVersion is 0.1.0-alpha.2).
    Rust built with `cargo xtask build --release` for x64 (3.8 min) and
    arm64 (3.1 min, `CARGO_BUILD_JOBS=4`), then `installer\build.ps1
    -SkipRustBuild` (signing included, 7.1 min), NSIS 3.11 from the
    repository's cache (`ANDRUNA_NSIS`; its download returned HTTP 418
    that day), signing thumbprint
    EBAE118B2C6434273890DE749EC457C34FE1A882. Guest stages from farm run
    47671025566 with `cargo xtask fetch-guest --stage art --stage angle
    --stage gles --stage input --stage hwui --stage framework-java
    --stage framework --stage binder` for each architecture (all "same
    inputs as HEAD"); `andruna-services.jar` and `andruna-webkit.jar`
    built locally with `java/services/build.py` and `java/webkit/build.py`.
    `C:\dev\andruna\out\Andruna-0.1.0-alpha.2-setup-arm64-x64.exe`,
    301892208 bytes (287.9 MiB), SHA-256
    86B2175C6D5289E9E8B3719F45E41F2C3CEB1BC87549EAA422D6487BA9B05AAF;
    staged x64 507.9 MiB, arm64 497.3 MiB. Signatures
    (`Get-AuthenticodeSignature` over the installer and every .exe and
    .dll of both staged payloads): 505 files, 19 signed with the
    thumbprint and timestamped (DigiCert), 486 signed by their vendor, 0
    unsigned. The first candidate's installer and symbol archives are
    kept in `out\` with `.defective` added to their names.

    First alpha.2 release candidate (defective), 2026-12-06: main `93dd2c8` (the
    version commit `4ab534f` and a regenerated site changelog), built on
    branch `rc/alpha-2`, whose only further commit changes the release
    notes; the binaries' informational version therefore reads
    `0.1.0-alpha.2+80743dc7`. Rust built with `cargo xtask build
    --release` for x64 (11.1 min) and arm64 (9.3 min,
    `CARGO_BUILD_JOBS=4`), then `installer\build.ps1 -SkipRustBuild`
    (signing included, 7.0 min), NSIS 3.11, signing thumbprint
    EBAE118B2C6434273890DE749EC457C34FE1A882. Guest stages from farm run
    47636285879 with `cargo xtask fetch-guest --stage art --stage angle
    --stage gles --stage input --stage hwui --stage framework-java
    --stage framework` for each architecture (all "same inputs as HEAD");
    `andruna-services.jar` and `andruna-webkit.jar` built locally with
    `java/services/build.py` and `java/webkit/build.py`, as the Installer
    workflow does.
    `C:\dev\andruna\out\Andruna-0.1.0-alpha.2-setup-arm64-x64.exe`,
    301515240 bytes (287.5 MiB), SHA-256
    5EE439296CFC8EC04AD91A09294608801480DD3CEE84A983FD7B96FA198A8705;
    ProductVersion 0.1.0-alpha.2; staged x64 506.2 MiB, arm64 497.2 MiB.
    Signatures (`Get-AuthenticodeSignature` over the installer and every
    .exe and .dll of both staged payloads): 505 files, 19 signed with the
    thumbprint and timestamped (DigiCert), 486 signed by their vendor, 0
    unsigned; the uninstaller is signed by makensis (`!uninstfinalize`,
    which fails the build when signing fails) and was not checked
    separately. Withdrawn: the first build of the same commit (SHA-256
    A4A6CCC8...8B829BA459), made without `out\webkit\andruna-webkit.jar`:
    build.ps1 only warns when it is missing, and Diary and Metro then
    stopped with `MissingWebViewPackageException` in the window sweep.

    Alpha.1 release candidate, 2026-12-03: main `9909fbd`; Rust built with
    `cargo xtask build --release` for x64 (9.0 min) and arm64 (8.3 min),
    then `installer\build.ps1 -SkipRustBuild` (signing included), NSIS
    3.11, signing thumbprint EBAE118B2C6434273890DE749EC457C34FE1A882.
    Guest stages staged with `fetch-guest --stage binder` and then `cargo
    xtask stage-dev --arch x64|arm64 --drop-local`: framework from
    9909fbd (farm 47156818726, Installer workflow 47156818915), ART root
    with the libsigchain change (built at 3e49809), boot image of 7f0a289,
    the other stages unchanged and reused (input and hwui 5ee6f2e, gles
    c88952d, ANGLE c3dc842); services built locally, no boot image
    extension.
    `C:\dev\andruna\out\installer\Andruna-0.1.0-alpha.1-setup-arm64-x64.exe`,
    276562600 bytes (263.8 MiB), SHA-256
    427F2B8F1CE2E6BC172F5C59DBF1AEDB3415CFDD66E609D460B2BB477EA1D7DF;
    ProductVersion 0.1.0-alpha.1; staged x64 457.4 MiB, arm64 451.3 MiB.
    Signatures (`Get-AuthenticodeSignature` over the installer and every
    .exe and .dll of both staged payloads): 505 files, 19 signed with the
    thumbprint and timestamped (DigiCert), 486 signed by their vendor
    (.NET, Microsoft), 0 unsigned. Superseded: `bd9b7c6` (259.5 MiB,
    SHA-256 B3173E33...6888E16E), `f9d6be7`; withdrawn: `c334066`; first
    candidate `2498431`. installer/README.md "Signing".
[^r2]: installer/README.md "Signing" (a self-signed development certificate
    makes `Get-AuthenticodeSignature` report `UnknownError`);
    [docs/spec/08-build-test-ci.md](../spec/08-build-test-ci.md#code-signing).
[^r3]: docs/spec/04-security.md "Supply chain and updates" (a SHA-256
    published with the release); docs/user/en/install.md step 2.
[^r4]: installer/README.md "Symbol archive"; symbols.md (ADR 0063; CI
    artifact `symbols`). Third alpha.2 candidate:
    `C:\dev\andruna\out\Andruna-0.1.0-alpha.2-symbols-x64.zip` (150.8 MiB,
    SHA-256 B0529CBB...6D20E9F3) and `-arm64.zip`
    (145.8 MiB, SHA-256 E1BE85DD...173F3A50). Second alpha.2 candidate (now `.superseded`):
    `C:\dev\andruna\out\Andruna-0.1.0-alpha.2-symbols-x64.zip` (150.8 MiB,
    SHA-256 B3E3FABA...63E5E3FA) and `-arm64.zip` (145.8 MiB, SHA-256
    A5BECE49...49ABD3E), next to the installer; the first
    candidate's archives carry `.defective`.
    Alpha.1 candidate: `out\symbols\Andruna-0.1.0-alpha.1-symbols-x64.zip`
    (125.3 MiB) and `-arm64.zip` (121.7 MiB) in the build worktree.
[^r5]: Third alpha.2 candidate from `9cb77b6`, x64, this PC,
    2026-12-06: the installer's x64 stage copied to a scratch folder,
    `andruna-sysd --prepare-runtime --root <private root>` (19.5 s), then
    the 56 APKs of the app sweep's cache (the 45 window-sweep apps of the
    second candidate's run and the 11 native apps; no download) installed
    through a private sysd instance, all 56 without an error. Then, for
    each of Notally, Diary (WebView) and TIC-80 (native), a new sysd on
    that root and `StartPackage`: onResume and the window drawn after
    1.8 and 2.1 s, 1.5 and 1.5 s, 1.3 and 1.3 s, each with the system
    server's first start (ready in 892, 405 and 370 ms). The 56 apps were
    then uninstalled through sysd. `app-sweep --native --stage window
    --survive 10`: 11 of 11. `tests/manager-e2e/run.ps1` of `9cb77b6`
    (the manager's Debug build, private instance and root, UI Automation
    only, a local stand-in for the report worker): passed, the Hebrew
    crash dialog's Send report and the failed send included. CI for
    `9cb77b6` (CI and the Installer workflow) was still running when this
    was written. Not run for this candidate: the window sweep of all
    apps, `--stage use`, `tests/e2e/run.ps1` on this PC, the upgrade over
    alpha.1, anything on an ARM64 PC.

    Second alpha.2 candidate (superseded) from `062f9d3`, x64, this PC,
    2026-12-06: the installer's x64 stage copied to a scratch folder
    (installed size 744 MiB after `--prepare-runtime`), then `cargo xtask
    app-sweep --runtime <folder> --stage window --survive 10
    --keep-installed` with its private instance and data root: 45 of 45
    downloaded apps reach their first frame and run 10 s (0.4 to 2.4 s to
    onResume), Diary (WebView) and Open Camera included; Todo List, Loop
    Habit Tracker, Clock and Noice were not tested, because no F-Droid
    mirror served their files that day. Many packages: with those 45
    apps still installed in the root, a new `andruna-sysd --instance
    <private> --root <the same root>` from the payload, then
    `StartPackage` over its pipe: Notally reached onResume in 1.8 s and
    its window was drawn, the system server's first start included
    (ready in 379 ms); the same again for Diary (1.9 s, 684 ms). The 45
    apps were then uninstalled through that sysd. `--native --stage
    window --survive 10`: 11 of 11. `tests/manager-e2e/run.ps1` (the
    manager's Debug build of this commit with its private instance and
    root, UI Automation only): passed. CI: the Installer workflow for
    `062f9d3` (run 47671025528) runs `tests/e2e/run.ps1` on x64 and
    ARM64, green. Not run on this PC for this candidate:
    `tests/e2e/run.ps1` (it installs with the NSIS installer into the
    user's own profile and data root, next to the maintainer's installed
    product), `--stage use`, the upgrade over the alpha.1 payload, and
    anything on an ARM64 PC.

    First alpha.2 candidate (defective) from `93dd2c8`, x64, this PC (a loaded laptop),
    2026-12-06: the installer's x64 stage copied to a scratch folder,
    `andruna-sysd --prepare-runtime --root <private root>` (12.3 s;
    installed size 740.4 MiB), then `cargo xtask app-sweep --runtime
    <folder>` with its private instance and data root, one run at a time.
    `--stage window --survive 10`: 49 of 49 apps reach their first frame
    and run 10 s (install 0.3 to 3.0 s; first frame median 0.9 s, Editor
    1.7 s with the system server's start), Diary (WebView) and Open
    Camera included. `--stage use`: 49 of 49 through typed input; 12 of
    the 20 scripted apps usable. Of the eight others, seven fail the
    same way when run alone: their scripts look for English text
    (ArityCalc, Activity Launcher, Markor, Notes, Loop Habit Tracker,
    Clock) or tap fixed left-to-right positions (Simple Counter), and the
    apps now open in Hebrew, right to left, because Android's languages
    follow Windows' preferred languages, Hebrew first on this PC (ADR
    0139); the harness has no language override, so these runs say
    nothing about those apps' tasks. FOSDEM Companion's schedule did not
    load in 30 s, as for alpha.1. `--native --stage window --survive
    10`: 11 of 11. No "has a console window" line and no "Failed to load
    boot image extension" in these runs. Upgrade: the x64 payload of the
    alpha.1 candidate (`9909fbd`) with Notally, 2048 and Editor installed
    by it (`app-sweep --keep-installed`), overlaid by the new payload as
    the installer does (`art\` and `system\` removed, the rest copied
    over), `--prepare-runtime` with the same root (11.6 s), then
    `andruna-launch` for each app: sysd found the three apps' code stale,
    recompiled them (0.3 to 1.4 s) and each reached its first frame (0.5
    to 0.6 s); working set about 214 MB per app process; the three apps
    were then uninstalled through the same sysd (their AppContainer
    profiles deleted). CI: the Installer workflow for `93dd2c8` (run
    47636285950) builds the unsigned installer from the same farm stages
    and runs `tests/e2e/run.ps1` on `windows-latest` (x64) and
    `windows-11-arm` (ARM64), both green. Not run for alpha.2: the NSIS
    installer on this PC (it registers per-user entries next to the
    maintainer's installed product), anything on an ARM64 PC, the
    `system_services`, `input_services` and `camera_app` tests, location
    and Bluetooth on the payload.

    Alpha.1 candidate from `9909fbd`, x64, this PC (a loaded laptop),
    2026-12-03: the installer's x64 stage copied to a scratch folder,
    `andruna-sysd --prepare-runtime --root <private root>` (12.1 s: boot
    image 2.5 s, framework extension 7.8 s; installed size 691.4 MiB),
    then `cargo xtask app-sweep --runtime <folder>` with its private
    instance and data root, three runs in parallel. `--stage window
    --survive 10`: 49 of 49 apps reach their first frame and run 10 s
    (install 0.4 to 2.6 s; first frame 4.3 s for Editor with the system
    server's start, median 0.9 s), Open Camera included. `--stage use`:
    49 of 49 through typed input; 17 of the 20 scripted apps usable:
    Editor and Markor request `MANAGE_EXTERNAL_STORAGE` and now show the
    all files access consent first (ADR 0146 amendment), which their
    scripts do not answer (the same when run alone), and FOSDEM
    Companion's schedule did not load in 30 s. `--native --stage window
    --survive 10`: 11 of 11. No "has a console window" line and no
    "Failed to load boot image extension" in these runs. Tests on x64
    with the farm stages (development layout, release build,
    `ANDRUNA_REQUIRE_GUEST=1`, `ANDRUNA_REQUIRE_FRAMEWORK=1`):
    `system_services`, `input_services` and `camera_app` pass; the camera
    test got 26 frames from the back camera and 11 from the front (640x480
    NV21), took a 79936-byte JPEG and saved it through the media store
    (`DCIM/Camera`); the scene was dark, so the drawn preview was not
    checked. Upgrade: the x64 payload of the `bd9b7c6` candidate with
    Notally, 2048 and Editor installed by it, overlaid by the new payload
    as the installer does (`art\` and `system\` removed, the rest copied
    over), `--prepare-runtime` with the same root (16.0 s), then
    `andruna-launch` for each app: the three apps recompiled and reached
    their first frame (1.5, 1.0 and 0.9 s); commit 306 to 320 MB and
    working set about 253 MB per app process, system server 250 MB and
    163 MB. ARM64: the Installer workflow's end-to-end job on
    `windows-11-arm` for 9909fbd (run 47156818915: silent install, four
    APKs compiled, an activity reaching onResume, uninstall) is green; no
    app sweep on ARM64. Not run: the NSIS installer on this PC (it
    registers per-user entries next to the maintainer's installed
    product), anything on an ARM64 PC, location and Bluetooth on the
    payload. A data folder damaged after layout 2 is not repaired
    (quality debt "App data directories damaged after layout 2").
[^r6]: docs/spec/04-security.md "Honest limits, stated to users";
    [docs/user/en/permissions-and-isolation.md](../user/en/permissions-and-isolation.md);
    [docs/user/en/privacy.md](../user/en/privacy.md) "What network access
    apps get" and "App keys and app data on your disk" (merges `a8ef498`,
    `7327c0c`).
[^r7]: [docs/user/en/README.md](../user/en/README.md),
    [docs/user/he/README.md](../user/he/README.md); every page cites its
    sources in hidden comments.
[^r8]: docs/spec/01-product.md "User-facing text". Screenshots exist as
    test outputs (`ANDRUNA_SCREENSHOTS`, e2e artifacts) but are not
    committed.
[^r10]: [THIRD_PARTY_NOTICES](../../THIRD_PARTY_NOTICES); the installer
    stages the file next to the manager (ui/README.md "Third-party
    notices"). Not checked file by file for this checklist.
[^r11]: ui/Directory.Build.props (`VersionPrefix` 0.1.0, `VersionSuffix`
    alpha.2: the manager's informational version on the About page);
    Cargo.toml workspace version 0.1.0-alpha.2 (sysd's Status and log;
    commit `4ab534f`); the candidate's ProductVersion 0.1.0-alpha.2;
    installer/build.ps1 `Get-Version` (installer name
    `Andruna-0.1.0-alpha.2-setup-<arches>.exe`, stops when the two
    differ; numeric 0.1.0 in the version resource); installer/README.md.
[^r12]: [docs/open-questions.md](../open-questions.md) #13.
[^r13]: Merge `ca1182a`: ui/src/Andruna.Manager.Core/Diagnostics/IssueReport.cs
    (`https://github.com/abaye123/andruna/issues/new` with title, body and
    label), .github/ISSUE_TEMPLATE/bug_report.yml and feature_request.yml;
    docs/user/en/reporting-problems.md.
[^r14]: [CLA.md](../../CLA.md) ("Status: draft"); [LICENSING.md](../../LICENSING.md).
[^r15]: [docs/plan/phase1/README.md](../plan/phase1/README.md) "Status";
    [docs/plan/roadmap.md](../plan/roadmap.md) (phase 1 active).
[^r16]: [docs/plan/phase4/memory.md](../plan/phase4/memory.md) "Apps
    with a window" (2026-12-02: the release-candidate payload of `2498431`
    with a private root, `cargo xtask app-sweep --stage window --survive
    45` on Notally and 2048, sampled from outside; graphics memory is not
    in the private working set). Earlier: the headless test with
    `ANDRUNA_MEMORY_HOLD_SECS`;
    docs/user/en/requirements.md.


[^r17]: [tests/upgrade/README.md](../../tests/upgrade/README.md);
    `.github/workflows/installer.yml`, job `upgrade`.
