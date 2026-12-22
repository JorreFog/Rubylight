# HDR on the GPU renderer straight to the display (Linux)

[Nightjar docs](index.md) › [Engineering notes](index.md#engineering-notes) · [Nightjar for macOS, Windows and Linux](../protocol/desktop/README.md)

How desktop Nightjar presents HDR when it draws straight to the display (KMS: a Linux machine with
no X11 or Wayland session, Nightjar started on a text console), why the GPU renderer does not
present HDR there by default, and how to try it. Found and measured on a Beelink Mini S13 (Intel
N150, ADL-N) on Ubuntu Server 24.04 with kernel 7.0, on a 4K60 HDR LG TV, in November 2026.

## What works

- **HDR streams on video planes.** With the **Automatic** or **OpenGL** renderer, an HDR stream
  goes on a KMS video plane (`src/stream/kms_scanout.rs`): Nightjar sets the connector's
  `Colorspace` to BT.2020 and its `HDR_OUTPUT_METADATA` itself, where the connector takes them and
  the display's EDID says it takes PQ. This is the HDR path straight to the display, and it does not
  depend on the Vulkan driver.
- **The GPU renderer, in SDR.** 4:4:4, PyroWave, upscaling and the other streams that need the GPU
  renderer draw through Vulkan's `VK_KHR_display`. SDL's KMSDRM made every window without
  `SDL_WINDOW_VULKAN` an OpenGL window that kept the DRM master, so Vulkan found no displays ("Vulkan
  can't find any displays"); `vendor/sdl3-src/patches/window-vulkan-kmsdrm.patch` makes the window
  Vulkan before the renderer's device is made.

## HDR on the GPU renderer

Straight to the display the Vulkan driver, not Nightjar, sets the connector's colour state, from the
swapchain. What that needs:

1. **A driver that offers HDR10 on `VK_KHR_display`.** Mesa does from **25.3** (merge request
   !35461, "wsi/display: HDR support for KHR_display"), built with libdisplay-info: it reads the
   display's EDID and offers `VK_COLOR_SPACE_HDR10_ST2084_EXT` (A2B10G10R10, A2R10G10B10 and RGBA16F)
   only for a display that takes PQ. Mesa 25.2 offers SRGB_NONLINEAR only. Ubuntu 24.04 ships 25.2;
   the kisak-mesa PPA has 26.x.
2. **HDR metadata on the swapchain.** Mesa changes the connector to BT.2020 and PQ only once the
   swapchain has had `vkSetHdrMetadataEXT`; an HDR10 swapchain without it leaves the display in SDR.
   The patched SDL passes the window's metadata on (`window-hdr-metadata.patch`).
3. **Nightjar's own HDR decision.** SDL's KMSDRM reports no HDR for any display or window, so
   Nightjar takes the display's HDR from the connector and EDID, as for video planes
   (`sdl::display_hdr_for`), and sets the window's HDR state for the PQ renderer itself, as under
   gamescope. Only a renderer made for an HDR stream leaves SDR (`handheld::kms_hdr_stream_only`):
   the launcher and SDR streams stay SDR whatever the swapchain offers, as on video planes.
4. **SDR again after the stream.** Straight to the display the HDR swapchain is what keeps the
   display in HDR, so back in the launcher Nightjar makes the GPU renderer again for SDR once the
   stream has let go of the device (`handheld::sdr_after_hdr_stream`), or goes back to OpenGL at
   Automatic with video planes: the display leaves HDR as it does after a stream on video planes.
   Destroying the HDR swapchain there is the same cleanup that crashes unpatched Mesa below. Under
   a compositor the renderer stays for the next HDR stream.

### Why it is off: a crash in Mesa

Mesa 25.3 to 26.3.1 crash a process that replaces an HDR swapchain straight to the display.
Destroying a swapchain that had HDR metadata puts the display back to SDR
(`_wsi_display_cleanup_state`) with a non-blocking atomic commit that asks for a page flip event,
whose user data is the swapchain's first image, and then frees the swapchain. When the event comes,
Mesa's display thread handles it in `wsi_display_page_flip_handler2`, which reads `image->chain`
from freed memory: SIGSEGV or SIGBUS in `libvulkan_intel.so`, called from `drmHandleEvent` in
`wsi_display_wait_thread`. A process that destroys its instance right after the swapchain never
handles the event; Nightjar replaces its renderer between the launcher and an HDR stream and goes on
presenting, so the next swapchain's first flip crashes it.

Whether it crashes depends on whether the freed memory was reused by then: a small Vulkan program
that presents on an HDR10 swapchain with HDR metadata, destroys it and goes on presenting on an SDR
swapchain on the same device read stale but intact memory and did not crash, while Nightjar crashed
on both HDR stream starts with Mesa 26.3.1. The fix makes that commit blocking with no page flip
event, and makes swapchain destruction wait, a bounded time, for flips of its images still in
flight; with it, the same build ran three HDR streams (the GPU renderer forced, then Automatic, then
OpenGL and back) without a crash. Reported to Mesa with the fix as
[mesa#17046](https://gitlab.freedesktop.org/mesa/mesa/-/work_items/17046); the crashing cleanup came with
!35461's "wsi/display: Clean up DRM hdr/color state on swapchain destruction". Until a released Mesa
has the fix, `handheld::KMS_HDR_FIXED_MESA` is None.

### What Nightjar does

`handheld::kms_gpu_hdr` decides from the GPU renderer's Vulkan driverInfo, each time the renderer is
made for an HDR stream straight to the display:

| Driver | GPU renderer HDR straight to the display |
| --- | --- |
| Mesa before 25.3 | No: not offered. |
| Mesa 25.3 and later, before `KMS_HDR_FIXED_MESA` | No: the crash above. |
| Mesa from `KMS_HDR_FIXED_MESA` | Yes. |
| Another driver | No: untested. |

When it is off, the renderer stays SDR and the log says why, for example:

```text
nightjar: kms: no HDR on the GPU renderer: Mesa 26.3.1 can crash when an HDR swapchain straight to the display is replaced (docs/kms-gpu-hdr.md); NIGHTJAR_KMS_GPU_HDR=1 turns it on with a Mesa that has the fix
nightjar: renderer "gpu": swapchain offers scRGB no, HDR10 yes; ...; output SDR, HDR straight to the display is off for this Vulkan driver; the Automatic or OpenGL renderer shows HDR on video planes
```

An HDR stream then plays on video planes with the Automatic renderer. Where the stream needs the GPU
renderer too (the Renderer setting at GPU, or 4:4:4, PyroWave or upscaling with HDR), HDR at **Auto**
plays in SDR and the start says why. HDR turned on by hand (under Video, in a profile, for a PC or
game, or with `--hdr`) is refused with that reason.

`NIGHTJAR_KMS_GPU_HDR=1` turns it on whatever the driver, for a Mesa with the fix; `0` turns it off.
With it on, an HDR stream's renderer logs `output HDR as HDR10 PQ (BT.2020, ST 2084)` and the
display switches to HDR as the stream starts.

### Checking a machine

- `vulkaninfo --summary | grep driverInfo` names the Mesa version.
- A small program that makes a `VK_KHR_display` surface and lists
  `vkGetPhysicalDeviceSurfaceFormatsKHR` shows whether `HDR10_ST2084` is offered. Run it on the
  console with nothing else on the display: Mesa's descriptor of the card has to be DRM master, which
  it is only when no other descriptor is as it opens the card.
- `ldd /usr/lib/x86_64-linux-gnu/libvulkan_intel.so | grep display-info` shows whether Mesa was built
  with libdisplay-info.
