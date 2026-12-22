# The Linux virtual display

A stream needs a monitor with the client's size and refresh rate. On Linux that is
`rubylight_vdisplay`, a kernel module with its own DRM device. Every Wayland compositor and
X11 see an ordinary graphics card with ordinary monitors; the host gets each picture the
compositor commits, as the compositor's own buffer.

- [Install, sign, remove, recover](linux-vdisplay-install.md)
- [Compared with Vibepollo's drivers and Rubylight's Windows driver](linux-vdisplay-comparison.md)
- [What was tested, how, and what was not](linux-vdisplay-testing.md)

| Where | What |
|---|---|
| `kernel/rubylight-vdisplay/` | The module, GPL-2.0-only |
| `kernel/rubylight-vdisplay/include/uapi/rubylight_vdisplay.h` | The interface, and its reference |
| `rust/linux/vdisplay/` | Safe Rust API, EDID builder, and a fake driver for tests without a kernel |
| `kernel/tests/` | Tests and a benchmark that talk to the raw interface |
| `kernel/ci/` | A CachyOS guest for QEMU, and scripts that run compositors and IGT in it |
| `packaging/dkms/` | The Arch/CachyOS package |

## Why a new driver

| Foundation | Why not |
|---|---|
| VKMS | Made to test compositors: its frames stay in the kernel. Handing them out, taking other GPUs' buffers without mapping them, timing beyond whole kilohertz of pixel clock, and hotplug as a file's lifetime would each replace a part of it. |
| EVDI | Its interface copies the changed pixels into the reader's memory. That costs a readback from the GPU and an upload to the encoder for each frame. |
| vgem | Buffers only. It has no displays. |
| Virtual outputs of compositors | KWin, wlroots and Mutter each have their own, with their own limits. Nothing works on all of them. |
| Forcing a connector of the real GPU on with an EDID | Needs a free connector, takes one of the GPU's few display pipelines and its bandwidth, and cannot be added at run time without root. |

So it is a driver of its own on DRM's atomic helpers and shmem buffers. No code came from VKMS,
EVDI or another virtual display driver.

## How it works

The DRM device exists while the module is loaded. It has 16 pipelines, each a primary plane,
cursor plane, CRTC, encoder and connector (`Virtual-1` to `Virtual-16`), all disconnected.
DRM cannot add a CRTC later, and a fixed set is what makes turning a display on cheap: the
ioctl fills in modes and EDID and sends a hotplug event.

```
host                         rubylight_vdisplay              compositor
RVD_IOC_CREATE ────────────▶ connector connected ──uevent──▶ probe, mode set
                                                             render on the GPU
poll(): POLLIN ◀──────────── frame published ◀────────────── atomic commit (buffer, fence)
RVD_IOC_ACQUIRE ───────────▶ DMA-BUF, fence, damage
encode
RVD_IOC_RELEASE(fence) ────▶ read fence on the buffer
                             vblank timer ─────────────────▶ flip done, old buffer free
```

**Frames.** A frame is published inside the atomic commit when nothing stands in the way, or
else when the commit's turn comes. It is not held back until vblank: the consumer gets it up to
one refresh earlier, with a fence if the GPU still draws. `RVD_DISPLAY_AT_VBLANK` gives
the other behaviour. The newest frame wins. The compositor never waits for a consumer unless
that asks for it with `hold_vblanks`.

**Zero copy.** The driver does not copy pixels. If the compositor imports a buffer of its GPU
into this device, the driver never maps it, and the host gets the same DMA-BUF back with its
modifier. Whether a compositor does that is its decision, and **stock KWin does not**: see
[below](#compositors-and-gpus). Compositors that render on the CPU use the driver's own
buffers, which can be mapped.

**Who owns a buffer.** KMS gives a buffer back to the compositor when the next one is shown. A
consumer that still reads it then would see two pictures. `RVD_IOC_RELEASE` tells it
(`RVD_RELEASE_OVERRUN`). With `hold_vblanks` a held buffer delays the flip by up to that many
vblanks instead.

**Synchronisation.** `IN_FENCE_FD` and implicit fences of the compositor become the
frame's `fence_fd`. The fence a consumer passes to `RVD_IOC_RELEASE` is added to the buffer as
a reader. Compositors get `OUT_FENCE_PTR` from DRM's helpers.

**Time.** Each display has a high-resolution timer. The refresh is a fraction, so 60000/1001
is exact, and period remainders are carried so that they do not add up. `RVD_IOC_PHASE` slides
the vblanks to where the client needs a frame, or trims the rate by up to 0.5 %, a small step
at a time. With VRR the next vblank comes with the next commit, within the range.

**Turning on and off.** `RVD_IOC_CREATE` plugs in; closing the last descriptor unplugs, also
when the host crashes. Two ways are faster still, because the compositor never notices:

- *Grace*: after the owner closes, the monitor stays for `grace_ms`. The same user and identity
  gets it back in the same state, without a mode set.
- *Standby*: the monitor stays lit, at 4 vblanks a second, and wakes nobody.

Unplugging and plugging within a few milliseconds is safe for the driver, but a compositor may
miss it. `Display::wait_lit` in the crate waits for the mode set and replugs if none comes.

**Identity.** The caller's 16 bytes choose the connector and the crate derives the EDID's
serial number from them, so compositors find the client's saved scale and position again.

**Cursor.** With `RVD_DISPLAY_CURSOR` the pointer has its own plane: position, picture and
hotspot come through `RVD_IOC_CURSOR`, and moving it does not make a frame. Compositors tell
the hotspot only if the module option `cursor_hotspot` is on, which hides the plane
from those that do not know it.

**HDR and colour.** This too depends on the compositor; [stock KWin on a real GPU sends 8-bit
SDR pictures only](#compositors-and-gpus). `HDR_OUTPUT_METADATA`, `Colorspace` and `max bpc` pass through with the
frame, with 10-bit and FP16 formats. Scaling, rotation, gamma and CTM are offered only if the
consumer says that it applies them, since the driver does not touch pixels.

## Compositors and GPUs

A card that can show pictures but not render is unusual, and compositors treat it differently.
This is **read from their source** and not tried with a real GPU:

| Compositor | AMD | NVIDIA |
|---|---|---|
| KWin 6.8.4 | **Copy through the CPU for each frame, 8 bit, no HDR** | The same |
| wlroots 0.20.3 (sway 1.12) | No copy, with tiled buffers. The GPU's card must come first in `WLR_DRM_DEVICES` | No copy, if its GBM allocates in a layout both sides list. We list the six block-linear layouts that NVIDIA's kernel module lists for its own displays (Turing and later) |
| mutter 50.3 (GNOME) | No copy, but linear buffers and 8 bit. Falls back to copies if the import fails | Unclear: the same path needs the GPU to render to linear buffers |

**KWin.** `GpuManager::findCompatibleRenderDevice` (`src/core/gpumanager.cpp`) looks for the GPU
that renders for each card. A card on the platform bus gets a software renderer, or a GPU that is
on the platform bus as well. A PCI card gets a software renderer or a GPU at *the same* PCI
address. `EglGbmLayerSurface::createSurface` (`src/backends/drm/drm_egl_layer_surface.cpp`) then
refuses to share or to copy on the GPU, and is left with `glReadnPixels` into a dumb buffer, in
`ARGB8888` or `XRGB8888`.

What was considered against it:

- *A PCI address of its own for the virtual card* (an emulated bus, as `vmd` has): no use. KWin
  compares addresses with `drmDevicesEqual`, and only the GPU's own address is equal.
- *The GPU's PCI address*: libdrm folds two cards with one address into one entry that names
  one primary node (`drmFoldDuplicatedDevices`), so KWin would lose either the virtual card or
  the real one.
- *A library preloaded into KWin* that reports the pair and allocates on the GPU. Vibepollo does
  this for NVIDIA. It means running our code inside the user's compositor, which breaks with
  KWin's private interfaces. We do not do it; it would be the user's decision.
- *KWin's own virtual output*, streamed over PipeWire, needs no driver: KWin allocates on the
  GPU it renders with. It starts at 60 Hz (`DrmVirtualOutput`) but has the custom modes
  capability, and follows the refresh of the mode that is set. It does not have the HDR
  capability, and the stream's formats (`screencaststream.cpp`) have 8 bits per channel.
- *A change in KWin* to pair display-only cards with the primary GPU. This is the real
  solution, and is not ours to ship.

**wlroots.** For a second card it tries to make a renderer for copies. That fails for a card that
cannot render (it does not accept software EGL or pixman there), and wlroots then scans out
buffers of the first GPU directly, with explicit modifiers only (`init_mgpu_renderer`,
`backend/drm/backend.c`). If the virtual card is the only one, set `WLR_RENDER_DRM_DEVICE`.

**mutter.** `init_secondary_gpu_data` chooses its zero-copy mode for cards without hardware
rendering, and shared surfaces are allocated linear without 10-bit formats.

## Limits

16 displays, 64 modes each, 16 to 16384 pixels a side, 1 to 1000 Hz, 8 frames held, cursors up
to 256 pixels, 16 damage rectangles, 10 minutes of grace.

- An active display always has a picture: enabling a CRTC without its primary plane is refused,
  as amdgpu does.
- The driver has no render node and cannot render. The compositor needs a GPU or a
  software renderer.
- A compositor decides alone what it commits. sway was seen to commit a whole new picture for
  every pointer movement although the pointer is on its plane; weston was not.
- The consumer must import the buffer on a device that understands its modifier. If the
  compositor renders on another GPU than the encoder, load the module with `linear_only=1`.
- Protected content (HDCP) is not offered.

## Security

`/dev/rubylight-vdisplay` decides who can create a display. The package gives it to the user at
the machine (`uaccess`) and the group `rubylight`. Nobody else can open it.

- A display is a file descriptor. Only its holder sees its frames. There is no way to get at
  the frames of another process's display, and the driver never shows a real monitor.
- `RVD_IOC_LIST` shows a client identity to the same user only, and grace displays go
  back only to the user who made them.
- One user has at most `user_displays` (12) displays and a limited rate of new ones.
  `CAP_SYS_ADMIN` lifts both.
- Buffers created in the device are zeroed. Structures are copied with their size checked and
  unknown flags refused.
- The DRM node has the permissions of any graphics card. A process that is DRM master can draw
  on the displays but not read them back through this interface.

## Kernels

Built and tested on 6.18 (LTS) and 7.3. `Kbuild` looks the interfaces up in the headers instead
of guessing from the version number. What changed between the two:

- `struct drm_atomic_state` is `struct drm_atomic_commit`, and its functions with it.

A module has to be built with its kernel's compiler; the Makefile picks clang for
CachyOS's kernels.

## Building and testing

```sh
make -C kernel/rubylight-vdisplay KDIR=/usr/lib/modules/$(uname -r)/build
make -C kernel/tests
sudo insmod kernel/rubylight-vdisplay/rubylight_vdisplay.ko
sudo kernel/tests/rvd-test          # all tests, or their names
sudo kernel/tests/rvd-bench         # latencies, vblank accuracy
```

Some tests take the display device over, unload or suspend. Use a virtual machine:

```sh
export RVD_VM=~/vm                  # about 10 GB
kernel/ci/make-guest.sh             # once, as root, on a system with pacman
kernel/ci/run-guest.sh -- /mnt/share/kernel/tests/rvd-test
```

`make-guest.sh` reads the distribution's repositories from `$RVD_VM/pacman.conf`. On CachyOS
copy `/etc/pacman.conf`. Elsewhere, with pacman's keyrings set up for both distributions:

```ini
[options]
Architecture = x86_64
SigLevel = Required DatabaseOptional
[cachyos]
Server = https://mirror.cachyos.org/repo/x86_64/cachyos
[core]
Server = https://geo.mirror.pkgbuild.com/core/os/x86_64
[extra]
Server = https://geo.mirror.pkgbuild.com/extra/os/x86_64
```

QEMU without KVM is good for correctness and useless for speed.
