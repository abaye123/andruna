# Andruna 0.1.0-alpha.8: release notes

Released on 2027-01-01. Contents are from main at `3b1b8474`; the installer was
built and signed from the same sources.

**Coming from 0.1.0-alpha.4 or later:** Andruna offers this version itself
and installs it after you agree. **From 0.1.0-alpha.3 or earlier:** download
this installer and run it once. Your apps and their data stay either way.

[הערות הגרסה בעברית](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.8/docs/release/RELEASE_NOTES-0.1.0-alpha.8.he.md)

This version fixes problems from your reports. Thank you to everyone who sent one.

## Fixed

- **Google sign-in that stayed on its last page** after "I agree" (#196, #222, #224, #225). The same fix lets other apps notice that a sign-in page inside them has finished.
- **Apps that stayed on their first screen while they look for root access** (#226). Android's shell in Andruna now runs subshells, pipelines, `$(...)` and background commands (ADR [0226](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.8/docs/decisions/0226-mksh-as-the-guest-shell.md)).
- **Apps made for older Android versions get the behavior of their version.** Until now Android's runtime treated every app as one made for the newest version, and some apps closed at their start (#125) (ADR [0127](https://github.com/abaye123/andruna/blob/v0.1.0-alpha.8/docs/decisions/0127-compatibility-changes-by-target-sdk.md)).
- **A crash when an app finds a Bluetooth device nearby** (#227).
- **Packed apps whose own code calls the system directly** start more often (#106). Thanks to gwngdwl for this change (#229).
- **"Open by default" in an app's settings** now tells you where to choose it in Andruna (#225).

## Reports that say more

- When a Bluetooth device does not connect (#233), or a page inside an app does not load (#194, #201, #223), the report now carries the reason. It names the site, never the full address of the page, and not the Bluetooth device's address. If it still happens, please send a new report from this version.

## Good to know

- The fixes were checked with test apps, not with the apps in the reports. Google sign-in was not tried with a real account. If your problem is still there, say so in the report.
- **Chrome, Cromite and other Chromium browsers still do not show pages.**
- **Pango still does not work** (#149): its protection closes it at the start. We do not work around the protection of apps. Anker (#106) starts further than before and then closes itself for a similar reason.
- Not solved yet: a crash in Discount's check deposit when the window is maximized (#234), messages from the banker in Pagi (#235), and the crashes of Clalit (#208) and Dreame (#142).
