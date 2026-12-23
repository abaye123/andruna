# System requirements

[עברית](../he/requirements.md) | [User guide](README.md)

| | Requirement |
| --- | --- |
| Windows | Windows 11 (build 22000 or later). Windows 10 is not supported; the installer stops with a message on older Windows. |
| Processor | 64-bit: x64 (Intel or AMD) or ARM64. One installer contains both; it installs the build for your processor. An x64 processor needs the FSGSBASE instructions, which every processor Windows 11 supports has; on an older PC where Windows 11 was installed anyway, apps may not start. |
| Account | A normal user account. No administrator rights are needed; Andruna is installed for your user only. |
| Disk space | About 427 MB for the installer download, and about 785 MB once installed (x64: 785 MB; ARM64 similar, not measured), most of it Android's runtime and framework prepared for your PC during the install. Each app needs room for its package and its compiled code, often two to three times the size of the APK. The installer checks for about 2 GB free before it changes anything, part of it needed only while it prepares the runtime. |
| Memory | At least 8 GB of RAM; 16 GB recommended if you want to run several apps next to other programs. Measured on an x64 PC with apps in their windows: Andruna's service with Android's system services used about 180 MB of private memory, and each app with its window about 200 to 500 MB more. Each app process commits about 300 to 350 MB of virtual memory, counted against your RAM plus the page file. Graphics memory is not included. |
| Graphics | A graphics processor with Direct3D 11. Android apps draw through Direct3D 11 into their windows. |
| Web pages in apps | Microsoft Edge WebView2 Runtime, which is part of Windows 11. |
| Microphone | Optional. Apps record only after you allow it, in Andruna and in Windows' privacy settings. |
| Internet | Andruna itself does not need a connection. Apps you install may. |
| Languages | English and Hebrew. Andruna follows the Windows display language, or the language you choose in Settings. |

Nothing of Andruna runs until you open Andruna or an app. After you close
the last Android app and the Andruna app, and no app works in the background
(for example playing music), Andruna's service and Android's
system services keep running for 45 seconds, so an app you open again
starts fast, and then stop by themselves. For an app's alarm or reminder
Windows starts them again, for as long as the app needs.

<!-- Windows 11 check: installer/andruna.nsi (${AtLeastBuild} 22000,
NeedsWindows11). Processor: installer/README.md ("Refuses to run ... when it
has no build for the PC's processor"), docs/spec/00-overview.md non-goals (no
32-bit). Per user: installer/README.md (RequestExecutionLevel user).
Sizes: the signed installer of 0.1.0-alpha.5 from 7225f2b
(407.7 MiB = 427 MB; x64 installed with both images 748.5 MiB
= 785 MB, measured from the staged payload after andruna-sysd
--prepare-runtime; ARM64 not measured; preview-checklist.md R1, R5); app example: Binary Eye 7.2 MiB
APK, 12.6 MiB odex (e2e.md "Times"). 2 GB: the installer's check, STAGE_X64_MB 655 + RUNTIME_SPACE_MB 1344, not a
measurement.
Commit charge: ADR 0143 (commit on first touch; quality-debt.md "Commit
charge of the managed heap", resolved: Notes app 339 to 344 MB peak);
the release candidate of 9909fbd, apps after the upgrade test: Notally,
2048 and Editor 306 to 320 MB commit, about 253 MB working set each,
system server 250 MB and 163 MB.
Memory: docs/plan/phase4/memory.md "Apps with a window" (2026-12-02,
x64, the release-candidate payload of 2498431 with a private root,
app-sweep --stage window: sysd 30 MiB private working set with the
compositor, servicemanager 8.6, andruna_inputd 10.0, system server 127.4,
Notally 169.6, 2048 200.6; one app 345 to 377 MiB in all, commit about
0.86 to 0.9 GB). 8 GB minimum and 16 GB recommended are proposals from
that measurement, not tested minimums (preview checklist R16 and open
question 3, now decided).
Graphics: ADR 0029 (ANGLE on Direct3D 11), ADR 0085.
Internet: no network client in ui/src or crates/andruna-sysd; see privacy.md.
Background: ADR 0132 (sysd stops 45 s after the last app process and
client connection end; the system server does not count as activity and
stops with sysd), crates/andruna-sysd/src/activity.rs, supervisor.rs;
alarms: ADR 0105 "No wakeups". -->
