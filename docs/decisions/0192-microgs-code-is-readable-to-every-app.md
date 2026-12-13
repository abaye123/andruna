# 0192 - microG's code is readable to every app (Google Maps)

**Status:** accepted, 2026-12-13, by the maintainer

## Context
Apps that show a Google map failed ("Unable to load maps module, maps
container context is null") or stayed empty. The Maps client library in an
app holds no renderer: it calls
`Context.createPackageContext("com.google.android.gms", INCLUDE_CODE |
IGNORE_SECURITY)` and loads the renderer from that package into the app's
own process. On Android every app can read the installed code of packages
it sees. In Andruna an app's process had only its own `/data/app/<package>`
mounted and its container could read only that directory, so opening
microG's `base.apk` failed.

The pinned microG (ADR 0178) has a renderer, based on a map library that
draws vector tiles with OpenGL ES 2, with its native library for every ABI.
No component is missing.

## Decision
While microG is shown to apps (ADR 0182), every framework app process gets
microG's code directory read-only at `/data/app/com.google.android.gms`,
and the directory lets Andruna's containers read and execute it (the
capability they have for the runtime files). Only microG's main package:
the code of other packages stays unreadable.

## Alternatives
- Every installed package's code readable to every app, as on Android: more
  than any reported app needs, and which apps the user has installed is
  not theirs to read. It can follow when an app needs it.
- A renderer of our own in the WebView: a second implementation of an
  interface microG already implements.

## Consequences
- The code is microG's public release; nothing of the user is in it. No app
  can write there. microG's data directory stays its own.
- The renderer runs in the app's process with the app's rights: an app
  without the internet permission gets no tiles.
- The map is microG's, not Google's: its tiles and style come from the
  servers built into microG, and parts of the Maps interface that microG
  does not implement do nothing.
- An app that was running when the user turned microG on sees its code from
  its next start.
- An update of microG at sysd's start replaces files that no app has open:
  no app runs then.
