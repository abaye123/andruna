# 0265 - Vulkan for apps over the Windows driver

**Status:** proposed, 2026-12-24. Carries out the Vulkan part of ADR 0121.

## Context
Engines choose Vulkan when the device says it has it, and then have no way
back: half a Vulkan is worse than none. So an app sees Vulkan only on a PC
where all of this works; elsewhere it falls back to OpenGL ES, as on an
Android device without Vulkan. HWUI stays on OpenGL ES.

## Decision
- **Generated from the registry.** `crates/andruna-vulkan/tools/gen_vulkan.py`
  reads AOSP's `vk.xml` (header version 335) and writes the guest library's
  exports (the 251 Android has), the thunks of 638 commands, the structures'
  sizes and the extension table. A command or extension the generator does
  not know is never offered. By hand: callbacks, instance and device,
  surface and swapchain, ETC2.
- **Function pointers.** Commands enter through System V thunks. The guest's
  allocators, debug messengers and report callbacks, also those in a `pNext`
  chain, are replaced by Microsoft x64 functions that call the guest's; an
  allocator is only called on a thread of the guest.
- **Swapchain.** Images are Direct3D 11 textures of the app's own device for
  Vulkan, imported with `VK_KHR_external_memory_win32`, ordered by shared
  fences imported as semaphores, and copied into the composition swap chain
  of the app's window. FIFO, MAILBOX and IMMEDIATE; a changed window size
  gives `VK_ERROR_OUT_OF_DATE_KHR`. The transform is always identity.
- **Who sees it.** sysd asks once: `andruna-app --vulkan-probe` loads the
  driver in a process of its own (10 s limit) and prints the features. Only
  then are they reported, and `gles\vulkan` put on the library search path.
  A driver is usable with Vulkan 1.1, a graphics queue, import of Direct3D
  11 textures and fences, and ETC2 (its own or decoded, below).
- **What is reported.** Version 1.0.3: from 1.1 Android promises
  `VK_ANDROID_external_memory_android_hardware_buffer` and `SYNC_FD`
  (CDD 7.1.4.2 C-3-1), which are not here; the driver's own version is still
  what `vkGetPhysicalDeviceProperties` says. Level and compute from the
  driver's features. No `android.software.vulkan.deqp.level`: the conformance tests
  were not run. The CDD's forbidden extensions (video queues, performance
  query) are never offered; `VK_KHR_incremental_present`, which it demands,
  always is.
- **ETC2 is decoded where the driver lacks it.** Hardware level 0 requires
  `textureCompressionETC2`, so a PC cannot honestly report Vulkan without
  it, and apps load such textures without asking.

  | Choice | Cards without Vulkan for apps |
  | --- | --- |
  | Hide Vulkan without ETC2 | all of NVIDIA's and AMD's desktop cards; Intel from Gen8 has it (Khronos' KTX guide) |
  | Decode (chosen) | none for this reason |

  An image of the ten ETC2 and EAC formats is then an RGBA8, R16 or RG16
  image, and a copy from a buffer is a compute shader that decodes
  (`etc2.rs`). Costs: four times the video memory of RGBA8 ETC2 (eight of
  RGB8), and no transfer-only queue families. ASTC is not decoded and
  reported as absent.
- **A lost device.** Direct3D's context waits for each presented frame, and a
  device lost after it took the present never signals it. An acquire that
  waits a second asks both devices (Vulkan with an empty submission), gives
  Direct3D the values the lost device owes, from a third device, and
  returns `VK_ERROR_DEVICE_LOST`; the window then takes a new device. A
  present whose submission failed is never shown. An app that itself never
  signals what its present waits for waits on, as on Android.
- **A way back.** "Vulkan for apps" in the manager's settings, on by default
  (`system\graphics-settings.txt`, `vulkan=no`), is read at each start of
  an app: its process gets no library, and the system server no longer
  declares the features, so the app falls back as on a card without Vulkan.
  It is one switch for all apps, as there are no graphics settings per app.
  Android writes the features apps read into shared memory once; the system
  server rewrites them there (`SharedFeatures.java`).

## Consequences
- A lost device was only simulated (`ANDRUNA_VULKAN_LOSE`: a submission
  that never signals, and a driver that says so 1.5 s later); no adapter
  was reset. That a removed Direct3D device ends its own waits is from
  Microsoft's documentation of `ID3D12Fence::GetCompletedValue`, not
  measured for shared fences.
- Verified on one card (Intel Arc 140V), x86_64, and arm64 code translated:
  the guest test (`tests/guest/vk_test.c`: callbacks, 0, 1 and many
  swapchains, two windows, resize, device recreated). In the AppContainer, on
  x86_64: a native program in its task window
  (`andruna-sysd/tests/vulkan_window.rs`) and an installed APK that asks
  `hasSystemFeature` and loads the library with `dlopen`, which draws
  without Vulkan when there is none (`native_graphics.rs`). Decoded ETC2 is
  bit for bit the card's own in all ten formats, over random blocks.
- Not verified: NVIDIA, AMD and Qualcomm drivers, a Windows on Arm PC, and a
  game engine.
- The driver's code runs in the app's process, as on Android, inside its
  AppContainer. In an LPAC the Windows loader does not load.
- An app that uses Vulkan has a second Direct3D 11 device (against ADR 0172's
  one per process): sharing HWUI's would put every present under its lock.
- Limits and shortcuts are in docs/plan/quality-debt.md under "Vulkan".
