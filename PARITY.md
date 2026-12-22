# Parity with Rubylight on Windows

This compares the Linux host with Rubylight at `d2541088`, feature by feature. It was written from the source and the test ledger; [TESTING.md](TESTING.md) has the runs.

**One graphics card was available**, a GeForce RTX 4080 SUPER on KDE Plasma. VA-API on AMD and Intel, and every other desktop with a GPU, are untested.

| Status | Meaning |
|---|---|
| works | ran here, in the way the evidence column says |
| built, not tested | the code is there and nothing here has exercised it end to end |
| built, needs hardware | as above, and it cannot run without a GPU |
| partial | a part of the feature is missing; the last column says which |
| not on Linux | not available, and the host reports or refuses it |

"Upstream code" means the same source as on Windows, compiled for Linux. "Upstream's unit tests" are those of the core crates and of the modules the Linux crates reuse; the tests of `rust/host` itself ran on Linux, and 45 of them fail ([known issues](docs/linux-known-issues.md)).

## Video and encoding

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| AMF on Radeon (`docs/features.md:14`) | `encoder = amf` is VA-API on the AMD GPU (`rust/linux/encode`) | built, needs hardware | not run: no such GPU here | AMF's own tuning (pre-analysis, VMAF presets) has no VA-API counterpart |
| Quick Sync on Intel (`docs/features.md:15`) | `encoder = qsv` is VA-API on the Intel GPU | built, needs hardware | not run: no such GPU here | As above |
| NVENC on NVIDIA (`docs/features.md:16`) | `encoder = nvenc` is NVENC through the driver's library, loaded at run time | works | RTX 4080 SUPER: H.264, HEVC and AV1, 1080p to 1440p at 120 fps ([BENCHMARKS.md](BENCHMARKS.md#on-a-pc-with-a-graphics-card)) | One card and driver; no HDR stream tried |
| GPU compute (PyroWave) (`docs/features.md:17`) | None. The probe refuses it and the host does not offer it | not on Linux | The probe's answer is in the e2e logs | Upstream has `rust/tools/build_pyrowave_linux.sh`; the encoder is not wired in |
| HDR end to end (`docs/features.md:18`) | 10-bit encoding with BT.2020 PQ and static metadata; HDR switch through KWin's and Mutter's interfaces | partial | 10-bit software encoding in crate tests; no HDR display was available | Desktop capture gives 8 bits on KDE and GNOME. Use the driver's display on wlroots |
| Keep HDR highlights in SDR streams (`docs/features.md:19`) | Upstream's tone map runs where the picture has HDR pixels | built, not tested | — | Needs an HDR capture |
| Dolby Vision, HDR10+ and HLG (`docs/features.md:20`) | Upstream's metadata code over the HEVC and AV1 streams | built, not tested | Upstream's unit tests | Needs an HDR capture |
| Windows HDR Calibration profiles (`docs/features.md:21`) | None: the profiles are Windows' | not on Linux | — | Choose profile "none" |
| Full colour (4:4:4) (`docs/features.md:22`) | H.264 and HEVC 4:4:4 where the encoder has it; packed 4:4:4 is refused | partial | Software encoding in crate tests | Packed 4:4:4 needs PyroWave |
| Stream presets (`docs/features.md:23`) | Upstream code | built, not tested | Upstream's unit tests | Presets that name AMF options change nothing under VA-API |
| Frames timed to the device's screen (`docs/features.md:24`) | Upstream code; the driver's display also shifts its phase (`Display::set_phase`) | works | e2e at 720p60 | Phase works with the driver's display only |
| Frame Warp 2 (`docs/features.md:25`) | Upstream's pass on the CPU for pictures in memory | partial | — | No pass for pictures in GPU memory |
| Frame limits through RTSS (`docs/features.md:26`) | A Vulkan layer of its own (`rust/linux/limiter`) in every Vulkan game, whoever starts it, at the exact refresh of the device's display | partial | `limiter::tests`, `client_refresh::tests`; Odin 2 Portal | Not OpenGL games or those of a Flatpak; 32-bit Linux games need a 32-bit build of the layer, which the package lacks |
| VRR-aware capture (`docs/features.md:27`) | Upstream code; capture is event driven | works | e2e | — |
| Encoder focus (`docs/features.md:28`) | Refused with upstream's reason | not on Linux | — | libx264 and VA-API have regions of interest; not used yet |
| Slice delivery (`docs/features.md:29`) | H.264 slices leave the software encoder as they are done; GPU encoders give whole pictures | partial | e2e; `BENCHMARKS.md` | No slices from VA-API or NVENC yet |
| Large frames leave block by block (`docs/features.md:30`) | Upstream code | works | Upstream's unit tests; e2e | — |
| Beam-raced PyroWave (`docs/features.md:31`) | None, as PyroWave | not on Linux | — | As PyroWave |
| RTX HDR and RTX Video enhancement (`docs/features.md:32`) | None: NVIDIA's SDK runs them on Direct3D only; the console says so | not on Linux | — | — |
| Hardware color conversion (`docs/features.md:33`) | The encoder's GPU converts (a Vulkan shader for NVENC, VA-API video processing otherwise); the CPU converts for software encoding | works | NVENC route on an RTX 4080 SUPER; CPU path: crate tests, e2e | VA-API path not run |
| Aspect ratio and scaling (`docs/features.md:34`) | Upstream policy; conversion scales and adds bars | works | Crate tests | — |
| Per-frame timing record (`docs/features.md:35`) | Upstream code | works | e2e reads it | Game present times come only as far as the compositor tells |

## Network resilience

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Scene cuts without freezes (`docs/features.md:39`) | Upstream code | built, not tested | Upstream's unit tests | Not exercised on a lossy link |
| Recovery without a keyframe (`docs/features.md:40`) | Upstream code | built, not tested | Upstream's unit tests | Reference picture invalidation depends on the encoder: libx264 and VA-API recover with an intra refresh or a keyframe |
| Link-rate adaptation (`docs/features.md:41`) | Upstream code | built, not tested | Upstream's unit tests | Not exercised on a lossy link |
| Congestion control from packet arrivals (`docs/features.md:42`) | Upstream code | built, not tested | Upstream's unit tests | Not exercised on a lossy link |
| Client-chosen error correction (`docs/features.md:44`) | Upstream code | built, not tested | Upstream's unit tests | Not exercised on a lossy link |
| Changes without reconnecting (`docs/features.md:45`) | Upstream code | built, not tested | Upstream's unit tests | Not exercised on a lossy link |
| Roaming (`docs/features.md:48`) | Upstream code | built, not tested | Upstream's unit tests | Not exercised on a lossy link |
| Adaptive Wi-Fi and wired-loss pacing (`docs/features.md:43`) | Upstream code; Wi-Fi power saving off through `iw` | built, not tested | Upstream's unit tests | `iw` needs CAP_NET_ADMIN |
| Play over the internet (`docs/features.md:46`) | Upstream's port mapping and relay code | built, not tested | — | Not run against a router |
| Away wake relay (`docs/features.md:47`) | Upstream code | built, not tested | — | — |
| Prioritized stream traffic (`docs/features.md:49`) | DSCP and socket priority (`IP_TOS`, `SO_PRIORITY`) | works | `rubylight-linux-io` tests | — |

## Capture

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Frames from Rubylight's display driver (`docs/features.md:53`) | The kernel driver `rubylight-vdisplay` hands each picture over as a DMA-BUF or in memory | works | CachyOS guest: captured; first frame 194 ms, against 1964 ms through the compositor (emulated CPU) | Streamed there: 154 pictures decoded, 0 failures. GPU import not run. On KDE the driver is not used: KWin copies through the CPU |
| Windows Graphics Capture (`docs/features.md:54`) | The compositor: ext-image-copy-capture, wlr-screencopy, KWin's screen cast, Mutter's screen cast, else the portal | works | Whole streams from sway and from Mutter 46; KWin 6.8.4: its own cast only (`examples/cast.rs` in the guest) | The portal route has not run against a portal that shares a screen. KDE and GNOME give 8 bits |
| Live monitor switching (`docs/features.md:55`) | Upstream code over the desktop's outputs | built, not tested | — | — |
| One app's window (`docs/features.md:56`) | Refused with a reason; run the game on its own virtual display | not on Linux | — | The portals could share a window |
| Constant-rate capture (`docs/features.md:57`) | Upstream code | works | e2e | — |
| AMD Direct Capture (`docs/features.md:58`) | None: a feature of AMD's Windows driver | not on Linux | — | Driver frames serve the same end |
| The lock screen and the sign-in prompt (`docs/features.md:59`) | The desktop's lock screen is a part of the picture; the sign-in screen is not, as the host runs in the user's session | partial | — | No stream before sign-in |
| Services, virtual machines and containers (`docs/features.md:60`) | A systemd user unit; software encoding where asked for | works | All tests here run in a container or a guest | — |

## Displays

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| A virtual display for each device (`docs/features.md:64`) | KWin's own on KDE, the driver's elsewhere, sway's and Hyprland's own without the driver | partial | Guest: made, set to 120 Hz and removed on KWin; streamed on sway with the driver (picture and most input; the sound was silent) | No whole stream of KWin has passed. GNOME needs the driver. KDE's have 8 bits and no HDR |
| Your monitors as you left them (`docs/features.md:65`) | Snapshot and restore through KWin, Mutter or wlr-output-management in one transaction | works | Guest and headless sway | KWin's was only used to set a mode; Mutter's not run with several monitors |
| Client-side display choice (`docs/features.md:66`) | Upstream code | works | Nightjar e2e | — |
| Rotation (`docs/features.md:67`) | Output transforms | built, not tested | Unit tests | — |
| Monitors stay off while a device is away (`docs/features.md:68`) | Upstream code over the same transactions | built, not tested | — | — |
| Concurrent clients (`docs/features.md:69`) | Upstream code | works | `tests/linux/clients.py`: a second device joins | — |
| Dual screen (`docs/features.md:70`) | Upstream code | built, not tested | — | — |

## Audio

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Surround (`docs/features.md:74`) | PipeWire capture with up to 8 channels | built, not tested | Stereo in e2e | — |
| Receiver formats (`docs/features.md:75`) | AC3 and E-AC3 by the system's FFmpeg | built, not tested | Unit tests | — |
| Night mode and headphone surround (`docs/features.md:76`) | Upstream code | built, not tested | Upstream's unit tests | — |
| Couch Party Audio (`docs/features.md:77`) | Upstream code | built, not tested | — | — |
| Play audio on this PC too (`docs/features.md:78`) | The stream's sound also on the PC's output | built, not tested | — | — |
| Game-only audio (`docs/features.md:79`) | A virtual sink for the game, moved there by PipeWire metadata | built, not tested | — | — |
| Microphone (`docs/features.md:80`) | A virtual PipeWire source | built, not tested | — | — |

## Input and controllers

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Keyboard, mouse, touch and pen (`docs/features.md:84`) | uinput devices with a layout from xkbcommon | partial | Guest: pointer, buttons, keys and touch from a client reached a window on the display of the driver, upstream's input tests | A client's wheel did not reach the window in the guest. Text the layout lacks is typed through Ctrl+Shift+U |
| Automatic mouse mode for Nightjar (`docs/features.md:85`) | Upstream code | built, not tested | — | — |
| Zero-latency client-side cursor (`docs/features.md:86`) | The cursor's position and shape as far as the compositor gives them | partial | — | No cursor shape from KWin, Mutter or wlr-screencopy: the cursor stays in the picture |
| Virtual mouse and touchpad (`docs/features.md:87`) | uinput | works | Guest | — |
| A matching virtual pad (`docs/features.md:88`) | Xbox pads through uinput; DualShock 4, DualSense and Switch Pro through uhid | works | Guest: `pad-check` for Xbox 360, One and Series, DualShock 4, DualSense and Switch Pro (buttons, sticks, rumble; motion, touchpad and light where the pad has them) | Joy-Cons not run |
| Steam Controller (`docs/features.md:89`) | uhid | works | Guest: `pad-check` | Needs Steam running or `hid_steam lizard_mode=0`, as the real one does |
| Xbox 360 and DualShock 4 (ViGEmBus) (`docs/features.md:90`) | As a matching virtual pad: no ViGEmBus | works | Guest | — |
| DualSense and Steam Deck over USB (`docs/features.md:91`) | USB/IP through `vhci_hcd` | built, not tested | — | Needs the module and rights to attach |
| Switch 2 Pro Controller over USB (`docs/features.md:92`) | USB/IP | built, not tested | — | As above |
| Motion server for emulators (`docs/features.md:93`) | Upstream code | built, not tested | Upstream's unit tests | — |
| Haptics from game audio (`docs/features.md:94`) | Upstream code on the captured sound | built, not tested | — | — |
| Back grips (`docs/features.md:95`) | Upstream mapping | built, not tested | Upstream's unit tests | — |
| On-screen keyboard follows text fields (`docs/features.md:96`) | None yet: the host logs that focus is not available | not on Linux | Seen in the Nightjar run | AT-SPI could tell |
| Couch menu (`docs/features.md:97`) | Upstream code | built, not tested | — | — |

## Game library

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Every installed game (`docs/features.md:101`) | Steam, Heroic (Epic, GOG, Amazon), Lutris and the desktop's menu | works | Unit tests on recorded folders | — |
| Host Hub Sync (`docs/features.md:102`) | Upstream code | built, not tested | Upstream's unit tests | — |
| Steam (`docs/features.md:103`) | The native and Flatpak client | works | Unit tests | Not run with a real Steam client |
| Collections (`docs/features.md:104`) | Upstream code | built, not tested | Upstream's unit tests | — |
| Playnite (`docs/features.md:105`) | None: Playnite is a Windows program | not on Linux | — | Lutris and Heroic take its place |
| Launch focus (`docs/features.md:106`) | The stream's display is the primary one and has the focus | partial | — | A Wayland compositor places windows itself |
| Launch curtain (`docs/features.md:107`) | Upstream code | built, not tested | — | — |
| Apps (`docs/features.md:108`) | Commands run as the user | works | e2e | — |
| Per-game and per-device settings (`docs/features.md:109`) | Upstream code | built, not tested | Upstream's unit tests | — |
| Game settings files per device (`docs/features.md:110`) | Upstream code for files | partial | — | No registry settings: choose the file in the game's prefix |
| Close apps on disconnect (`docs/features.md:111`) | Process groups and the tree of children | built, not tested | — | — |
| Confirmed game switch (`docs/features.md:112`) | Upstream code | built, not tested | — | — |
| Launcher status (`docs/features.md:113`) | The window list of KWin, sway or Hyprland | partial | Unit tests | GNOME does not tell its windows |

## Workstation Mode

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Isolated Windows apps (`docs/features.md:117`) | None: it needs Windows sandbox accounts and per-window capture. The console says so | not on Linux | — | — |
| Multi-app windows, input, clipboard, files and displays (`docs/features.md:118`) | None: it needs Windows sandbox accounts and per-window capture. The console says so | not on Linux | — | — |
| Invitations and permissions (`docs/features.md:119`) | None: it needs Windows sandbox accounts and per-window capture. The console says so | not on Linux | — | — |

## Co-op and background streaming

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Split-screen co-op (`docs/features.md:123`) | None: Nucleus Co-op is a Windows program | not on Linux | — | — |
| Guests from other devices (`docs/features.md:124`) | Upstream code | built, not tested | `tests/linux/clients.py` joins a second paired device; invitations were not tried | — |
| Background streaming (`docs/features.md:125`) | A virtual display beside the user's own | partial | — | One seat: the game shares pointer and keyboard focus with the user |

## Control from a client

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Native API (`docs/features.md:131`) | Upstream code | works | `tests/linux/nightjar.py` | — |
| Nightjar as a remote console (`docs/features.md:132`) | Upstream code | works | `tests/linux/nightjar.py`: 527 pictures in 10 s at 60 Hz, H.264 | The console side was not used |
| Move or share a running game (`docs/features.md:133`) | Upstream code | built, not tested | — | — |
| Session actions (`docs/features.md:134`) | Upstream code | works | `tests/linux/clients.py`: pause, resume, end | — |
| Quick Suspend (`docs/features.md:135`) | Signals the game's processes | built, not tested | — | — |
| Instant replay and recording (`docs/features.md:136`) | Upstream code | built, not tested | Upstream's unit tests | — |
| Stream Doctor (`docs/features.md:137`) | Upstream code; firewalld and ufw are read | built, not tested | — | Some advice still names Windows settings |
| Host control (`docs/features.md:138`) | Upstream code | built, not tested | — | — |
| Driver settings with restore (`docs/features.md:139`) | None: AMD's and NVIDIA's panels are Windows' | not on Linux | — | — |
| A driver profile per game (`docs/features.md:140`) | None | not on Linux | — | — |
| Sleep, wake, restart and shut down (`docs/features.md:141`) | systemd-logind; Wake-on-LAN through ethtool's interface | built, not tested | Refusals without logind are handled | Needs a systemd session; not run here |
| PC commands in the Control Center (`docs/features.md:142`) | Upstream code | built, not tested | — | — |
| Commands when a device connects (`docs/features.md:143`) | Upstream code | built, not tested | Upstream's unit tests | — |
| Lock when you leave (`docs/features.md:144`) | `loginctl lock-session` through logind | built, not tested | — | — |
| Live hardware readings (`docs/features.md:145`) | /proc, /sys and NVML | built, not tested | Unit tests | GPU readings not run |

## Clipboard, files and USB

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Clipboard (`docs/features.md:151`) | ext-data-control and wlr-data-control: text, PNG and files | works | `clipboard` tests of `rubylight-linux-io` on headless sway: text and files | Images and a client's end were not tried. GNOME gives background programs no clipboard |
| Shared folders (`docs/features.md:152`) | `openat2` below the folder's own descriptor | works | Unit tests | — |
| File transfer (`docs/features.md:153`) | Upstream code | built, not tested | Upstream's unit tests | — |
| USB forwarding (`docs/features.md:154`) | USB/IP through `vhci_hcd`; the console says what is missing | built, not tested | — | The administrator loads the module |

## Browsers and TVs

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| A play page for TVs and consoles (`docs/features.md:159`) | Upstream code | built, not tested | — | Not run with a browser yet |
| Stream in the console (`docs/features.md:160`) | Upstream code | works | `tests/linux/webrtc.cjs`: Chromium signs in, picks H.264, gets moving picture and sound | Keyboard and mouse from the browser not tested |
| Guests in the browser (`docs/features.md:161`) | Upstream code | built, not tested | — | Not run with a browser yet |
| WebRTC server (`docs/features.md:158`) | Upstream code | works | `tests/linux/webrtc.cjs` with Chromium, run on the integration branch | — |
| Browser Workstation (`/work/`) (`docs/features.md:162`) | None, as Workstation Mode | not on Linux | — | — |

## Console and pairing

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Pairing (`docs/features.md:166`) | Upstream code | works | Every e2e run pairs | — |
| Pairing from the couch (`docs/features.md:167`) | The tray's notification and the console in place of the full-screen PIN prompt | partial | — | — |
| Home (`docs/features.md:168`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| Games (`docs/features.md:169`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| Who decides a setting (`docs/features.md:170`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| A map of your displays (`docs/features.md:171`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| The stream card (`docs/features.md:172`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| Sessions (`docs/features.md:173`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| Costly settings named (`docs/features.md:174`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| Help (`docs/features.md:175`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| Client build warnings (`docs/features.md:176`) | Upstream console; wording for Linux in `rust/web/linux-words.mjs` | built, not tested | `rust/web` tests | — |
| Webhooks (`docs/features.md:177`) | Upstream code | built, not tested | Upstream's unit tests | — |
| Tray icon (`docs/features.md:178`) | StatusNotifierItem and notifications on the session bus | built, not tested | Unit tests of the menu and the icon | GNOME needs the AppIndicator extension |
| Logs and support (`docs/features.md:179`) | Upstream code; crash bundles without minidumps | partial | Unit tests | The kernel's core dumps are systemd's |
| Connection route (`docs/features.md:180`) | Upstream code over netlink | works | `rubylight-linux-io` tests in the guest | — |

## Installation and updates

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| One installer (`docs/features.md:184`) | Arch packages for the host and the driver (DKMS) | built, not tested | — | `makepkg` had not run when this was written |
| Updates (`docs/features.md:185`) | The package manager; the host does not replace itself | partial | — | — |
| Crash recovery and repair (`docs/features.md:186`) | systemd restarts the host (exit code 75 asks for it) | built, not tested | — | — |
| Separate instances (`docs/features.md:187`) | Another configuration path and port | works | Every e2e run is one | — |
| Settings backup and restore (`docs/features.md:188`) | Upstream code | built, not tested | Upstream's unit tests | — |

## Settings, API and protocol

| Upstream feature (evidence) | Linux implementation | Status | Test evidence | Remaining limitation |
|---|---|---|---|---|
| Settings and their defaults (`docs/configuration.md, settings.toml`) | The same file, names and defaults | works | Every e2e run; the tests of `rust/core/config` at the baseline | `encoder = software` is new and never chosen by Automatic. Names of Windows features stay valid and say why they do nothing |
| Console and settings API (`docs/api.md`) | The same routes | works | e2e uses pairing, apps and settings | — |
| Native API for Nightjar (`docs/native-api.md`) | The same routes and version | works | Nightjar e2e | — |
| Control messages (`docs/control-messages.md`) | The same protocol version | works | Moonlight client and Nightjar | — |
