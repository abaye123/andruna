# 0223 - arm64-v8a in the ABI list on x64 PCs

**Status:** accepted (maintainer, 2026-12-18). Amends ADR 0019.

## Context
ADR 0019 set the CPU ABI properties to the build's ABI only: on x64 PCs
`ro.product.cpu.abilist` and `abilist64` were `x86_64`. Andruna runs
arm64-v8a code on x64 through translation (ADR 0118), and the package
installer already accepts arm64-only apps there and records arm64-v8a for
them (ADR 0028, ADR 0112). But apps and app stores read
`Build.SUPPORTED_ABIS` (from `abilist`) to decide which native code to
download or load, and saw only x86_64: an app that ships its native code
separately, or a store choosing an APK, did not take the arm64 code that
runs. A device with a native bridge lists the bridged ABI after its own.

## Decision
- On x64 PCs `ro.product.cpu.abilist` and `ro.product.cpu.abilist64` are
  `x86_64,arm64-v8a`; `ro.product.cpu.abi` stays `x86_64` and
  `abilist32` stays empty. On ARM64 PCs nothing changes (`arm64-v8a`).
  `andruna_lx::properties::cpu_abis` holds both.
- The order is the preference: x86_64 first. Every place that chooses an
  ABI follows it: andruna-pkg's install (`apk::supported_abis`), the
  system server's `primaryCpuAbi` (`NativeAbi.installable`, from
  `Build.SUPPORTED_64_BIT_ABIS[0]`), the native loader's namespaces (the
  app's `lib/<isa>` directory) and the translated library loading, which
  goes by the ELF machine of each library. An app with both gets
  x86_64; an arm64-only app gets arm64-v8a.

## Consequences
- `Build.SUPPORTED_ABIS` and `SUPPORTED_64_BIT_ABIS` are
  `[x86_64, arm64-v8a]` and `Build.CPU_ABI2` is `arm64-v8a` on x64, as on
  an x86_64 device with a native bridge.
- An app that loads arm64 code it chose from the list runs it translated,
  slower than native code; that is the same code the installer already
  accepted.
- Tests: `crates/andruna-lx/src/properties.rs` (the lists of both builds
  and the area's values), `crates/andruna-pkg/tests/install.rs` (the
  install choice follows the list), `java/services/test/.../NativeAbiTest`
  (the system server's order).
