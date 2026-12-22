# Virtual display drivers compared

What the drivers' sources and documents say, read on 2026-12-22. **Nobody ran the others
here**: this page compares features and design, and claims no measured speed advantage.
Rubylight's module ran only in an emulated machine with software-rendering compositors, never
with a real GPU. The others have users with real hardware.

| Driver | Source read |
|---|---|
| **Rubylight Linux** | [`kernel/rubylight-vdisplay`](../kernel/rubylight-vdisplay), our own DRM driver |
| **Vibepollo Linux** | `vibeshine-drm`, a derivative of Linux 7.2's VKMS: [libvirtualdisplay `9fc7b61`](https://github.com/Nonary/libvirtualdisplay/tree/9fc7b61b72c79328654d943b2ad7768021cc7d7f/linux/vibeshine-drm) |
| **Vibepollo Windows** | [libvirtualdisplay v1.6.5, `b687468`](https://github.com/Nonary/libvirtualdisplay/tree/b6874684d82925d0d76f487d8e4ba3ec71c9721a), a Windows IddCx driver |
| **SudoVDA** | [`a4b09fa`](https://github.com/SudoMaker/SudoVDA/tree/a4b09fa2aa731a964d0cb5d139cb1e6240e4da12), the Windows IddCx driver of Apollo and earlier Vibepollo versions |
| **Rubylight Windows** | [`rust/drivers/rubylight-vdisplay`](../rust/drivers/rubylight-vdisplay), the project's own IddCx driver |

Tests in the "Shown by" column are those of `kernel/tests/rvd-test` unless another name is
given. [linux-vdisplay-testing.md](linux-vdisplay-testing.md) has their results.

## Against Vibepollo's Linux module

| | Rubylight Linux | Shown by | Vibepollo Linux |
|---|---|---|---|
| Frame reaches the host | At the commit, with a fence, up to a refresh before vblank | `frame`, `fences`; `rvd-bench frames` | After the flip completes: "publication still waits for flip completion" ([README](https://github.com/Nonary/libvirtualdisplay/blob/9fc7b61b72c79328654d943b2ad7768021cc7d7f/linux/vibeshine-drm/README.md)) |
| At vblank instead | `RVD_DISPLAY_AT_VBLANK` | `at-vblank` | The only way |
| Buffers of the compositor's GPU | Passed through with their modifier, never mapped, if the compositor imports them. **Stock KWin does not** | `import-udmabuf` with another driver's buffers; **real GPUs untested** | Passed through; a library preloaded into KWin makes it do so on NVIDIA |
| Buffers of CPU-rendering compositors | Exported and mappable | `frame`, `desktop-check.sh` | Export "fails rather than silently copying a virtual-device shmem buffer" |
| Reader too slow | Told of an overrun, or the flip waits up to 4 vblanks if asked | `overrun`, `newest-wins` | Newest frame; the ABI has no release and no overrun report |
| Reader's fence on the buffer | Yes | `fences` | No |
| Damage | Up to 16 rectangles, summed over frames not acquired | `damage` | Not reported |
| Cursor | Own plane; position, picture and hotspot apart from the frame | `cursor`, `desktop-check.sh weston` | Always composited into the picture ("does not create cursor or overlay planes") |
| Moving only the cursor makes no frame | Yes, if the compositor uses the plane without redrawing | `desktop-check.sh weston` | No |
| HDR metadata with each frame | In the frame | `hdr` | As KMS properties, not in the frame ABI |
| 10 bit, colorspace, max bpc | Yes, and FP16; not from stock KWin on a real GPU | `formats`, `hdr` | Yes |
| Scaling, rotation, gamma, CTM | Offered if the consumer applies them | `transform`, `color` | Not in the frame ABI |
| Refresh | Any fraction, 1 to 1000 Hz; exact 60000/1001 | `refresh`, `mode-table`; `rvd-bench vblank` | 1 to 1000 Hz, whole kilohertz of pixel clock; its source names a worst error of 0.021 Hz |
| Vblank phase and rate control | Yes, slewed | `phase` | No |
| VRR | Yes, on 6.18 and 7.3 | `vrr`; IGT `kms_vrr` in part, see the results | Yes, on 7.0 and later |
| Size | 16 to 16384 pixels | `mode-table` | 64 to 8192 pixels |
| Displays | 16 | `pool`, `multi` | Pool of 8 |
| Turn on | One ioctl on a file descriptor | `create-destroy`; `rvd-bench onoff` | Request to a root broker over a socket, which writes configfs attributes |
| Host crashes | The kernel removes the display when the descriptor closes, or after the grace period | `owner-death`, `grace` | Leases kept by the broker |
| Resume without a mode set | Grace with identity, and standby | `identity`, `grace`, `standby` | Leases; no standby |
| Identity | EDID, name and connector per client | `identity`, `edid` | One fixed EDID for all connectors |
| Live mode change | Yes, with optional replug | `configure` | Yes |
| Rights the host needs | Access to one device node | `kernel/ci/package-check.sh` | `CAP_SYS_ADMIN` to export a frame |
| Isolation of users | Only the descriptor's holder gets frames; shares and rate limits per user | `user-limits` | Leases by uid in the broker |
| CRC for tests | Yes, with rotation and colour applied | `crc`; IGT | From VKMS |
| Kernels | 6.18 and 7.3 tested | | 6.16 and later |

Where Vibepollo's is ahead today:

- **It is used with real GPUs.** Ours was never tried with one.
- It has a [bridge for KWin on NVIDIA](https://github.com/Nonary/libvirtualdisplay/blob/9fc7b61b72c79328654d943b2ad7768021cc7d7f/linux/kwin-gpu-bridge.md),
  a library preloaded into the compositor. Without it KWin copies each frame through the CPU
  into 8-bit buffers, and **that is what happens with ours**, on AMD too. We do not load code
  into the compositor; [the reasons and the other ways](linux-vdisplay.md#compositors-and-gpus).
- Its installer handles the Secure Boot key. Ours leaves that to DKMS and
  [a few commands](linux-vdisplay-install.md#secure-boot).
- It builds on two older kernel series.

One thing we took from reading it: linear buffers need a pitch that is a multiple of 256 bytes
before AMD GPUs import them. The code is our own.

## Against the Windows drivers

Windows drivers of this kind get finished frames from the system (IddCx) and cannot be compared
line by line. What a user or the host notices:

| | Rubylight Linux | Shown by | Vibepollo Windows | SudoVDA | Rubylight Windows |
|---|---|---|---|---|---|
| Size | up to 16384x16384 | `mode-table` | 320x200 to 7680x4320 | 640x480 to 8K | up to 16384 |
| Refresh | 1 to 1000 Hz, any fraction | `refresh` | in millihertz | whole hertz, up to 500 | 1 to 1000 Hz in millihertz |
| Displays | 16 | `pool` | 16 states | 10 by default | 16 |
| Frame to the host | The compositor's buffer, no copy by the driver; stock KWin itself copies | `frame` | By desktop capture; an experimental ring of 4 copies, off by default, SDR only | By desktop capture | Copied into a ring of 4 (keyed mutex) or 8 (fence) textures |
| Host crashes | Removed when the descriptor closes | `owner-death` | Lease of 3 to 300 s, 10 s by default | Watchdog, 3 s | Heartbeat, 10 s |
| Cursor | Up to 256x256, separate | `cursor` | Hardware cursor up to 256x256 | By Windows | Hardware cursor |
| HDR | Metadata from the compositor; not from stock KWin on a real GPU | `hdr` | Yes, 400 to 2000 cd/m² | In full only on Windows 11 24H2 | Yes |
| Phase control | Yes | `phase` | None found | None found | None found |

Whether streaming from Linux is faster than from Windows depends on the compositor, the encoder
and the GPU, and is **not measured**.
