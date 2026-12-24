# 0281 - ART's libraries are split as in Android's ART APEX

**Status:** proposed, 2026-12-24.

## Context
On Android the ART APEX has `libartpalette.so`, `libartbase.so`,
`libdexfile.so` and `libprofile.so` beside `libart.so`. Andruna folded all
of them into `libart.so`, which nothing in the platform notices.

Apps notice. Packers and hooking libraries open ART's files, read their
symbol tables and work with functions in them; which file holds which
function depends on the Android version. `com.oceanwing.soundcore` 5.0.45
looks for `libdexfile.so` among the process's mappings and for
`art::dex::DexFileVerifier::Verify` in it, as is right for Android 12 and
later. There was no such file, and ART then refused the dex files the app
had unpacked (`Invalid debug_info_off`), with the check Android has too.

## Decision
The art stage links the four libraries as Android's build does, each once
in the process, with the dependencies Android gives them. `libart.so`
keeps the parts that are static there: the compiler, `libelffile`, and in
Andruna also the native bridge and the native loader, which are libraries
of their own on Android (quality-debt.md).

This adds nothing for a particular app and answers no check in its place:
the files are where Android has them, with the code Android has in them.

## Consequences
- Four more files in the ART root, for x64 and arm64, and four more
  relocated images per process.
- Calls between the libraries go through their dynamic symbol tables.
- A library that patches ART's code does so at its own risk, as on Android.
