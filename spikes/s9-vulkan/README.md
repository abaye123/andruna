# Spike: Vulkan in an AppContainer, frames through Direct3D 11 textures

Question (ADR 0265): can an app process, which runs in an AppContainer,
load the Windows Vulkan loader and the PC's driver, render into a Direct3D
11 texture imported into Vulkan, and synchronise both APIs?

`probe.cpp` answers it without opening a window. Build it with llvm-mingw
and the Vulkan headers of AOSP's `external/vulkan-headers`:

```text
x86_64-w64-mingw32-clang++ -static -O1 -std=c++20 -w -D_WIN32_WINNT=0x0A00
    -DNTDDI_VERSION=0x0A000010 -I<vulkan-headers>/include probe.cpp
    -o probe.exe -ld3d11 -ldxgi -luserenv -ladvapi32 -ldxguid
```

## Results (2026-12-24, Intel Arc 140V, driver 101.8132, loader 1.4.313)

- `contain`: passes, 13 of 13 runs. RGBA8, RGBA8 sRGB, RGBA16F and
  RGB10A2 textures were imported, cleared by Vulkan and read back by
  Direct3D with the right pixel, three frames each. The shared fence is
  Direct3D's (`ID3D11Fence`) imported as a timeline semaphore; the app's
  semaphore and fence are signalled by a queue of our own.
- `run` (no container): the same.
- `contain lpac`: `vulkan-1.dll` does not load (access denied). Andruna's
  containers are not less privileged by default (ADR 0114). Not
  investigated.

## Open: a driver crash that was not reproduced

The first version of the probe faulted in `igvk64.dll+0x38d32` (read of
0x10000012f) in `vkGetSemaphoreWin32HandleKHR` in both of its runs inside
the container, and not in its one run outside. Later versions make the
same call with `export` and passed 41 of 41 runs inside the container,
also with the first version's single queue, creation order and enabled
extensions restored. The cause is unknown; it is not established that the
container matters. The design does not export from Vulkan.
