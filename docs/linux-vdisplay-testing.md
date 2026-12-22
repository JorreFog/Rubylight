# Tests of the Linux virtual display

Run on 2026-12-22. Every row says what ran and what came out. *Not run* means nobody tried.

## Environment

| | |
|---|---|
| Host | Virtual machine, 4 vCPU of a 2.1 GHz Xeon, shared with other builds; **no KVM** |
| Guest | QEMU 8.2.2 with TCG (the processor is emulated), 2 vCPU, 3 GB, CachyOS packages |
| Kernels | 7.3.9-1-cachyos (clang), 6.18.68-1-cachyos-lts (gcc), and a 7.3.9 debug build with KASAN, UBSAN, lockdep, atomic-sleep checks, object debugging and kmemleak |
| Compositors | KWin 6.8.4, sway 1.12 (wlroots 0.20.3), weston 16; Mesa 26.3.2 llvmpipe or pixman |
| IGT | igt-gpu-tools 2.7, `fdd72b2` |

Emulation makes everything 10 to 50 times slower and adds pauses of milliseconds when the host
is busy. **No time on this page says how fast the driver is on real hardware.** Times show
only what is large compared with what, and that a limit already holds under emulation.

There was no GPU. Nothing here says that a buffer from an AMD, NVIDIA or Intel GPU works.

## The driver's own tests

`kernel/tests/rvd-test` plays compositor and host at once: it lights displays through DRM and
takes their frames. In the guest: `rvd-test $(rvd-test -l | grep -v suspend)`.

| Kernel | Result |
|---|---|
| 7.3.9 | 38 of 38 pass |
| 6.18.68 LTS | 38 of 38 pass |
| 7.3.9 debug | 34 pass, 1 skipped (`user-limits` needs a faster machine), 3 failed: `overrun`, `refresh`, `vrr`. The three pass alone with the present tests. **The full run was not repeated after the last test fixes** |
| 7.3.9, suspend and resume (`rtcwake`) | Pass, twice, with a frame shown after it. The same on LTS |
| `unload.sh`: `rmmod` with displays in grace, and under open descriptors | 6 of 6 pass on 7.3.9 and LTS, two of them 30 times over |

These ran on a busy host. Some tests failed there at first through faults of their own:

- `overrun` counted refreshes by the clock; now by the vblanks that passed.
- `vrr` wants a frame within 2.5 ms of its commit. The debug kernel does not reach that (2.5 to
  3.5 ms at best when alone), so **with lockdep in the kernel the delay is printed and not judged**. The
  normal kernels are still held to it. New on all: distances between frames must not be
  multiples of the fixed period.
- `phase` broke when a vblank fell between two calls; it repeats that step now.
- `stress` found "leaked" displays. They were left by `fuzz`, in grace periods of up to ten
  minutes that it had drawn at random. `fuzz` now shortens them, and looks for leaks itself.

`refresh` was killed once by the 120 s limit per test, on the debug kernel with four guests on
the host. Alone it takes 72 s there and passes.

### The checkers of the debug kernel

| Checker | Result |
|---|---|
| KASAN, UBSAN, object debugging, atomic-sleep checks | No report in 37 tests, fuzzing for 75 s, stress for 20 s, and unloading |
| lockdep | No report. It was seen still active (`debug_locks: 1`) after a shorter run of six tests |
| kmemleak | No unreferenced object of any kind after unloading |

No checker reported anything. That covers the paths these tests take, and not the import of a GPU's buffer.

A small module with a use after free, 20 leaks and a lock order inversion was loaded
in the same setup as a control. KASAN, kmemleak and lockdep each reported it.

### Fuzzing

`fuzz`: two threads call every ioctl of both nodes with mostly valid data and a few odd fields,
sizes and pointers, while a compositor flips. `stress`: seven threads flip, take frames, configure,
plug, probe and set modes for 20 s. This is short, and not guided by coverage (no syzkaller).

| Kernel | ioctls | succeeded | displays plugged |
|---|---|---|---|
| 7.3.9 | 214,823 | 116,665 | 8,712 |
| 6.18.68 LTS | 218,117 | 118,304 | 9,339 |
| 7.3.9 debug, 75 s | 38,255 | 21,134 | 1,557 |

## Compositors

`kernel/ci/desktop-check.sh` shows a test image and compares every pixel the host gets.

| Compositor | Picture | Cursor |
|---|---|---|
| sway, 1280x720 | 0 of 921,600 pixels differ | 454 positions |
| **sway rendering for a PCI card** (`virtio-gpu-pci`), 1280x720 | 0 of 921,600 differ; the buffers are the other card's, imported | Not run |
| weston, 1280x720 | 0 of 921,600 differ | 309 positions |
| KWin, 640x480 | 0 of 307,200 differ | 330 positions |
| KWin, HDR and VRR switched on with `kscreen-doctor` | PQ, BT.2020, 10 bit, mastering metadata and VRR arrive | |
| mutter | **Not run** | |

In that second row wlroots logs "falling back to scanning out from primary GPU". It is the path
for a real GPU, but with linear buffers and a CPU renderer.

KWin rendered with llvmpipe. On a real GPU KWin takes [another path](linux-vdisplay.md#compositors-and-gpus),
so its HDR row holds for software rendering only. KWin needed `RVD_CPU=Nehalem`: llvmpipe
crashes on an AVX2 instruction under emulation, with the kernel's VKMS as well.

## IGT GPU Tools

`kernel/ci/igt.sh`, one display with every feature on. IGT skips what needs an Intel or AMD GPU
or a render node.

| Test | Passed | Failed | Skipped |
|---|---|---|---|
| kms_addfb_basic | 27 | 0 | 14 |
| kms_atomic | 16 | 0 | 4 |
| kms_atomic_transition | 8 | **10** | 7 |
| kms_color | 81 | 0 | 1 |
| kms_concurrent | 0 | **2** | 0 |
| kms_concurrent, patched | 2 | 0 | 0 |
| kms_cursor_legacy (stopped by the time limit) | 18 | 0 | |
| kms_flip, `linear_only=1` (cut short by a restart) | 23 | **1** | 29 |
| kms_getfb | 12 | 0 | 2 |
| kms_hdr | 3 | 0 | 7 |
| kms_invalid_mode | 26 | 0 | 0 |
| kms_lease | 35 | **1** | 0 |
| kms_pipe_crc_basic | 13 | 0 | 2 |
| kms_plane | 11 | **6** | 34 |
| kms_plane_cursor | 4 | 0 | 2 |
| kms_plane_multiple | 2 | 0 | 9 |
| kms_prime | 0 | **2** | |
| kms_prime, patched | 2 | 0 | 3 |
| kms_prop_blob | 9 | 0 | 0 |
| kms_properties | 46 | 0 | 2 |
| kms_rmfb | 4 | 0 | 0 |
| kms_rotation_crc | 0 | **5** | 23 |
| kms_rotation_crc, patched | 3 | **2** | 23 |
| kms_sequence | 12 | 0 | 0 |
| kms_universal_plane | 4 | 0 | 3 |
| kms_vblank | 2 | 0 | 24 |
| kms_vrr | 0 | **8** | 10 |
| core_auth, core_getversion, core_setmaster | 9 | 0 | 0 |

Only skips: kms_async_flips, kms_cursor_crc, kms_cursor_edge_walk, kms_display_modes,
kms_explicit_fence, kms_force_connector_basic, kms_plane_alpha_blend, kms_plane_scaling,
kms_setmode, core_hotunplug. Our own `unbind` test covers the last one.

A failing dynamic subtest also fails the subtest it belongs to and counts twice.
"Patched" means `kernel/ci/igt.patch`. Both numbers of a test come from the same driver.

What the failures are:

- **kms_atomic_transition, kms_concurrent, kms_rotation_crc, and kms_plane on the cursor plane**
  light a display without its primary plane. The driver refuses that, as amdgpu does; IGT knows
  about amdgpu only. No compositor we ran does it. With the patch all rotation checksums agree;
  the two failures left are the test's last commit, which switches the planes off. For kms_atomic_transition this is inferred
  from the error (`EINVAL`), not shown with a patch.
- **kms_plane, other formats:** checksums came 1 to 3 frames late at 30 Hz under emulation. The
  same formats pass on the primary plane at 24 Hz.
- **kms_flip, `flip-vs-expired-vblank`:** one wait took 512 µs; the limit is 500 µs. The kernel's own
  **VKMS fails the same subtest** in the same guest, 12 rounds of 12 for both. Waits of 500 µs or
  more: VKMS 15 of 1,751, ours 17 of 1,260; medians 45 and 58 µs; the longest 8 and 24 ms.
  A real machine has to show that nothing is left of it.
- **kms_lease, `lease-uevent`:** failed once after another subtest, whose late event it probably
  saw. Alone it passes 3 times of 3.
- **kms_vrr:** 54 to 75 % of the frames were within 1 Hz of the target; IGT wants more than 75 %.
  It counts pauses of the emulated machine too. **Open** until it runs on real hardware.
- **kms_prime:** IGT asks every device an Intel-only question.

## How fast it turns on and off

Emulated, and with other builds on the host. The medians are the useful part; the tail
is mostly the host (`getppid()` took up to 0.3 ms, `RVD_IOC_INFO` up to 6.7 ms).

**The driver alone**, `rvd-bench -n 300 onoff warm`, 1920x1080@120, in µs. The test program is
the compositor and does nothing else:

| | n | p50 | p95 | p99 |
|---|---|---|---|---|
| Plug in (`CREATE`) | 300 | 341 | 2,634 | 6,972 |
| On to first frame ready | 299 | 1,426 | 8,657 | 12,212 |
| On to mode set complete (up to one refresh of 8.3 ms) | 299 | 11,220 | 18,964 | 22,274 |
| Unplug (`DESTROY`) | 150 | 258 | 1,729 | 7,410 |
| Unplug (`close`) | 150 | 303 | 2,429 | 11,708 |
| Into standby | 60 | 21 | 130 | 720 |
| Out of standby | 60 | 62 | 261 | 1,237 |
| Out of standby to next frame acquired | 60 | 135 | 368 | 3,143 |

**With sway**, `kernel/ci/desktop-on-off.sh`, 100 times each, 1920x1080@120, in ms:

| | p50 | p95 | p99 |
|---|---|---|---|
| New monitor: on to first frame acquired | 210 | 302 | 325 |
| Owner killed: off, until sway reports no output | 142 | 216 | 236 |
| Same client back after 5 ms (grace period): frame acquired | 0.55 | 250 | 279 |
| Out of standby: frame acquired | 0.11 | 0.46 | 2.0 |

A new monitor waits for the compositor, not for the driver: the hotplug event is out after
0.26 ms. So **keep the display and use standby or the grace period** to turn it on at once. In the third
row the p95 are rounds in which the compositor had already reacted to the unplug.

## Package

`kernel/ci/package-check.sh` in a booted guest with 7.3.9: all pass. Built and signed by DKMS,
loads, nothing connected after installation; members of the group `rubylight` can use the device and
others cannot; reinstalling while loaded works; removal unloads the module and leaves no device,
module or DKMS state. The LTS kernel's package build, Secure Boot enrolment and an upgrade of the
kernel were **not run**.

## Known issues, by priority

| Priority | Issue | Way out |
|---|---|---|
| High | Stock KWin copies each frame through the CPU into 8-bit SDR buffers when it runs on a real GPU. Read in its source, not measured | KWin's own virtual output over PipeWire (8 bit, no HDR), sway, or a change in KWin |
| High | Never run with a real GPU, on a real processor, or under a stream | Try it on hardware before anyone relies on it |
| Medium | IGT `kms_vrr` fails; the cause is probably emulation, which is not proven | Repeat on hardware |
| Medium | Turning a *new* monitor on takes the compositor long (sway: 0.2 s, emulated) | Keep the display: standby or grace period |
| Medium | The compositor on one GPU and the encoder on another need `linear_only=1`; nothing detects this | Set the module option |
| Low | A CRTC without a primary plane is refused, so four IGT tests fail unpatched | Deliberate, as in amdgpu |
| Low | Waits for a vblank that has passed sometimes take over 0.5 ms (VKMS too) | Repeat on hardware |
| Low | sway makes a whole new frame for every pointer movement | In sway, not here |

## Not run

- **Any real GPU**, AMD, NVIDIA or Intel, and any real processor. No buffer of theirs was imported,
  no fence of theirs awaited. NVIDIA's six block-linear layouts are accepted, listed and handed on
  unchanged, tested with ordinary memory.
- mutter (GNOME), Hyprland, X11.
- Nightjar or any streaming on top of this driver.
- Other virtual display drivers next to this one. There is no measured comparison.
- Long runs: the longest was about ten minutes.
