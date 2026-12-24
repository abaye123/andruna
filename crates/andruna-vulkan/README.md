# andruna-vulkan

Vulkan for apps over the Windows driver ([ADR 0265](../../docs/decisions/0265-vulkan-over-the-windows-driver.md)):
the guest's `libvulkan.so` and the host functions behind it.

| Part | What |
| --- | --- |
| `guest/libvulkan.c` | The guest library (generated): exports that jump to host functions |
| `src/commands.rs`, `extensions.rs`, `vk.rs` | Thunks, extension table and structures (generated) |
| `src/thunk.rs`, `callbacks.rs`, `chain.rs` | Calling conventions, the guest's callbacks, `pNext` chains |
| `src/instance.rs` | Instances and devices, what is offered, `features()` for sysd |
| `src/surface.rs`, `present.rs` | `VK_KHR_android_surface` and `VK_KHR_swapchain` over Direct3D 11 textures |
| `src/etc2.rs`, `shaders/etc2.comp` | ETC2 and EAC textures on drivers without them |

## Environment

| Variable | Effect |
| --- | --- |
| `ANDRUNA_VULKAN=1` | Set by sysd for app processes on a PC with usable Vulkan |
| `ANDRUNA_VULKAN_TRACE=1` | Instances, devices, swapchains and decoded copies on stderr |
| `ANDRUNA_VULKAN_LOSE=<n>` | The device is lost with the process's `n`th present (tests) |
| `ANDRUNA_VULKAN_ETC2=decode` | Decode ETC2 also where the driver has it (tests) |

## Building and testing

```
python crates/andruna-gles/tools/build_guest.py --arch x64
python crates/andruna-vulkan/tools/build_guest.py --arch x64
cargo test -p andruna-vulkan
cargo test -p andruna-sysd --test vulkan_window
```

The tests skip without the guest build or a usable driver unless
`ANDRUNA_REQUIRE_VULKAN=1`. After an update of the Vulkan headers run
`tools/gen_vulkan.py --aosp <AOSP tree>`; after a change of a shader,
`tools/etc2_shader.py <glslc>`.
