# Andruna

**Android apps on Windows 11, as ordinary Windows programs.** No emulator, no
virtual machine, no Android image to boot.

[Download](https://github.com/abaye123/andruna/releases) |
[Website](https://abaye123.github.io/andruna/) |
[User guide](docs/user/en/README.md) |
[מדריך בעברית](docs/user/he/README.md) |
[What works](docs/user/en/status.md) |
[Report a problem](https://github.com/abaye123/andruna/issues)

Each app runs in its own Windows process, with its own window, Start menu
entry, taskbar icon and Windows notifications, isolated in its own
AppContainer. Inside that process run Android's own runtime (ART) and
framework, built from the Android Open Source Project. Everything between them
and Windows is Andruna's own code, written in Rust.

> **Status: public alpha, 0.1.0-alpha.6 (2026-12-25).** Expect
> problems, and please report them. See
> [what works and what does not yet](docs/user/en/status.md).

## Download

| File | For |
| --- | --- |
| [`Andruna-0.1.0-alpha.6-setup-arm64-x64.exe`](https://github.com/abaye123/andruna/releases/download/v0.1.0-alpha.6/Andruna-0.1.0-alpha.6-setup-arm64-x64.exe) (438 MiB) | Windows 11, x64 and ARM64, one installer |

SHA-256: `65C3668E4C3A74A5CE46450F4A602F934B20D74656D79E8CEADA4CFC56E72FA5`

The installer is per user and needs no administrator rights. It is signed
with the project's own certificate, which Windows does not recognize, so
SmartScreen may warn: compare the SHA-256 first.

```powershell
(Get-FileHash .\Andruna-0.1.0-alpha.6-setup-arm64-x64.exe).Hash
```

Requirements: Windows 11 (build 22000 or later), x64 or ARM64, at least 8 GB
of RAM (16 GB for several apps), Direct3D 11 graphics, about 1 GB of disk.
Details: [system requirements](docs/user/en/requirements.md).

## What works in the alpha

- **Apps in windows.** Resize, snap and maximize; phone, tablet or large
  window sizes per app; dialogs, menus, `SurfaceView` and `TextureView`.
- **Input.** Mouse, touch, keyboard and text, including Hebrew.
- **Sound and media.** Android's audio APIs play through Windows, with a
  volume mixer entry per app; `MediaPlayer` and `MediaCodec` decode audio and
  video with the decoders in Windows; media keys work.
- **Microphone, camera, location, Bluetooth and Windows' contacts**, each
  after you allow it. The camera works through both of Android's camera APIs.
- **Sharing.** Apps share text, pictures and files with each other and, through
  Windows' own share sheet, with Windows programs.
- **Downloads** that apps hand to Android's download manager go on after the
  app closes.
- **Arrow keys as a touch joystick**, per app, for games that take touch only.
- **Vulkan** on PCs whose graphics driver has what it takes.
- **Printing, alarms, text to speech, screen readers and classic Bluetooth**
  through Windows.
- **Backup** of one app's data to an encrypted file, and its restore.
- **NFC cards** through a contactless smart card reader (first stage).
- **Web pages inside apps.** Android's WebView through Microsoft Edge
  WebView2.
- **Native code.** Apps' native libraries load and run; on x64 PCs, apps
  with 64-bit ARM code only run through Andruna's translator.
- **Installing apps.** `.apk`, `.apks`, `.xapk` and `.apkm`, from the
  Andruna app, by drag and drop or from File Explorer, with signature
  verification and ahead-of-time compilation. Stores and other apps can
  install apps too, after you confirm each install.
- **Privacy.** No telemetry. Andruna makes no network connections of its
  own (microG, which it runs by default, contacts Google; see below),
  except downloads that an app asks for, the update check, which you can
  turn off, and two you start yourself: the map you may open to choose a
  location by hand, and a problem report you review and choose to send
  ([ADR 0161](docs/decisions/0161-reports-sent-from-the-app.md),
  [ADR 0193](docs/decisions/0193-automatic-updates.md)).

In our tests on x64, all 49 open-source F-Droid apps without native code and
all 11 with native code that we tried open and keep running.

**Google services** through microG, on by default: push messages and
fused location without an account, and Google sign-in in apps and licence
checks after you sign in on the Google page (Play Integrity, SafetyNet and
Play Billing do not work). Without an account microG still registers the
PC with Google; you can turn it off on the Google page
([privacy](docs/user/en/privacy.md),
[ADR 0182](docs/decisions/0182-microg-on-by-default.md)).

**Not yet:** Google's own Play services and Play Store.
The full list is in [status](docs/user/en/status.md) and the
[release notes](docs/release/RELEASE_NOTES-0.1.0-alpha.6.md).

## Goals

- **Native speed and low overhead.** A shared boot image, a pool of pre-warmed
  processes, Binder over shared memory, zero-copy graphics and video.
- **Feels like Windows.** Real resizable windows, Mica, Snap Layouts, dark mode
  and accent color from Windows, Windows notifications, share and drag and drop.
- **Safe by default.** Every app runs in its own AppContainer.
- **x64 and ARM64 from day one.** On Windows on ARM, arm64 apps run natively.
- **Honest.** Applications get the operation they asked for, and never a
  result that did not happen.

## Reporting problems

In the Andruna app, open **Diagnostics** and choose **Send report**: it
shows you exactly what will be sent, with your user name, PC name, email
addresses, profile paths and network addresses removed, and after you
choose **Send** it becomes a public issue on GitHub, without a GitHub
account. **Report a problem** instead saves a report file and opens a
pre-filled issue in your browser. Nothing is sent unless you choose to. See
[reporting problems](docs/user/en/reporting-problems.md).

With an AI agent of your own you can also look for the cause yourself:
**Check with an AI agent** makes a folder with the redacted details and
instructions
([how](docs/user/en/reporting-problems.md#checking-a-problem-with-your-own-ai-agent),
[what the agent is told](docs/agents/start.md)).

## Documentation

| Document | Contents |
| --- | --- |
| [User guide](docs/user/en/README.md) ([עברית](docs/user/he/README.md)) | Installing, apps, permissions, data, privacy |
| [Overview](docs/spec/00-overview.md) | Vision, goals, non-goals, decisions |
| [Product](docs/spec/01-product.md) | Users, requirements, user flows |
| [Architecture](docs/spec/02-architecture.md) | Process model, layers, data on disk |
| [Components](docs/spec/03-components.md) | Every component and its interfaces |
| [Security](docs/spec/04-security.md) | Isolation, permissions, trust |
| [Performance](docs/spec/05-performance.md) | Targets and how they are measured |
| [Compatibility policy](docs/spec/06-compatibility-policy.md) | What "behave like Android" means here |
| [Google services](docs/spec/07-google-services.md) | The three tiers |
| [Build, test and CI](docs/spec/08-build-test-ci.md) | Toolchain, test layers, CI |
| [Roadmap](docs/plan/roadmap.md) | Phases and exit criteria |
| [Release checklist](docs/release/preview-checklist.md) | What must be true before a release, with evidence |
| [Decisions](docs/decisions/) | Architecture decision records |
| [Open questions](docs/open-questions.md) | What is still undecided |

## Contributing

Read [AGENTS.md](AGENTS.md) (rules for every contributor) and
[Build, test and CI](docs/spec/08-build-test-ci.md). Contributions are
accepted under the [Contributor License Agreement](CLA.md).
Working with an agent: [docs/agents/contribute.md](docs/agents/contribute.md).

## License

Andruna is licensed under the GNU Affero General Public License, version 3
only (AGPL-3.0-only), with an additional permission for the Windows App SDK.
See [LICENSING.md](LICENSING.md) and
[ADR 0018](docs/decisions/0018-project-license-agpl.md). Third-party
dependencies stay permissively licensed
([ADR 0006](docs/decisions/0006-open-source-permissive-dependencies.md)).

Android is a trademark of Google LLC. Andruna is not affiliated with Google or
Microsoft.
