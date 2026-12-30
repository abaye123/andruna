# Andruna 0.1.0-alpha.7: release notes

Released on 2026-12-30. Contents are from main at `539ac594`; the installer was
built and signed from the same sources.

**Coming from 0.1.0-alpha.4 or later:** Andruna offers this version itself
and installs it after you agree. **From 0.1.0-alpha.3 or earlier:** download
this installer and run it once. Your apps and their data stay either way.

[הערות הגרסה בעברית](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.7/docs/release/RELEASE_NOTES-0.1.0-alpha.7.he.md)

## What's new

- **A full proxy for an app**: HTTP or SOCKS5, with a switch that sends all of the app's connections through it, or nowhere (ADR [0289](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.7/docs/decisions/0289-all-of-an-app-s-connections-through-its-proxy.md)).
- **Closing a window with X can end the app**: a setting, off by default. An app that plays, navigates or downloads goes on until it is done (ADR [0291](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.7/docs/decisions/0291-closing-a-window-ends-the-app.md)).
- **Swipe with two fingers on the touchpad to go back**: a setting, off by default (ADR [0290](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.7/docs/decisions/0290-two-finger-swipe-goes-back.md)).
- **An older version over newer data**: when you kept an app's data and install an older version, Andruna says so and offers to delete the data first. Nothing is deleted without your answer (ADR [0292](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.7/docs/decisions/0292-an-older-version-over-kept-data.md)).
- **Extra components**: a page for optional packages. None are offered yet (ADR [0286](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.7/docs/decisions/0286-extra-components.md)).

## Privacy and safety

- **Where a picture was taken** is hidden from apps that may not know it, in pictures and videos of other apps.
- **A web page's camera and microphone** stop when you leave its app.
- **An app's proxy, and Windows' proxy for an app with a chosen adapter,** do not lead the app to this PC, or to the home network without your permission.
- **The report center** does not show what strangers write on GitHub, and refuses replies that ask to run a command or download a program.
- **Files you share to Windows** have a size limit, and room stays free on the drive.

## Fixed

- **Fields that took no typing or touches** when one screen of an app opened over another (#209).
- **The number pad** typed each digit twice (#191).
- **Bluetooth turned on after Andruna started** is on for apps (#203).
- **Pages in apps**: sign-in pages behind a redirect load, a page under another screen is no longer blank, and pages that stayed empty when the PC was busy load.
- **Apps with their own compression library** no longer crash through a mix-up with the system's.
- **A voice of Windows that crashes** ends one sentence, not Andruna and every app.
- **Installing on arm64** no longer fails now and then while the runtime is prepared.
- **Apps that follow changes in photos or contacts** no longer run the same job without end.
- **Dialogs** keep their place when the window is resized, and one under another screen takes no keys.
- Crashes when a window closes, when a player is released while it reads, and when an app without hardware drawing opens a second screen.

## Good to know

- **Chrome, Cromite and other Chromium browsers do not show pages yet.**
- **Pango does not work yet** (#149): its protection component ends it at start. We do not get around apps' protections.
- Most of these fixes were tested with test apps, not with the apps in the reports. If your report is not solved, please say so in it.
- With "all connections through the proxy", what an app's native code asks of Windows directly is out of reach.
- A login of the NTLM kind to Windows' proxy works for `https` only, in an app with a chosen adapter.
- Data that an earlier version of Andruna kept has no note of its version, so an older app is still installed over it without a question.
