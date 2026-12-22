<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/wordmark-dark.png">
    <img src="docs/assets/readme/wordmark-light.png" width="276" alt="Nightjar 8.0">
  </picture>
</h1>
<a id="download"></a>
<p align="center">
  <strong>Your PC games — and your Windows workspace — on every screen in your hands.</strong><br>
  A console-grade, ultra-low-latency Moonlight client with native hardware decoding, a zero-latency local cursor, automatic mouse mode, Real VRR, Frame Warp 2 and true HDR — across Android, Windows, Linux, SteamOS, macOS, iOS, Apple TV and LG webOS.<br>
  100% free, open-source GPL-3.0. No Nightjar account, no ads, no tracking.
</p>
<p align="center">
  <a href="https://github.com/RamazanKara/nightjar/releases/latest"><img src="docs/assets/readme/download.svg" width="204" height="44" alt="Download Nightjar"></a>
  <a href="#host-compatibility"><img src="docs/assets/readme/badges.png" width="320" height="44" alt="Moonlight client · No account · GPL-3.0"></a>
</p>
<p align="center">
  <a href="https://github.com/RamazanKara/nightjar/releases/latest"><b>Windows · macOS · Linux</b></a> &nbsp;·&nbsp;
  <a href="https://play.google.com/store/apps/details?id=com.butterpollo.client"><b>Google Play</b></a> ·
  <a href="https://github.com/RamazanKara/nightjar/releases/latest/download/nightjar.apk">Android APK</a> ·
  <a href="docs/steam-deck.md">Steam Deck</a> ·
  <a href="docs/ios.md">iOS &amp; iPadOS</a> ·
  <a href="docs/tvos.md">tvOS</a> ·
  <a href="docs/webos.md">LG webOS</a>
</p>
<p align="center">
  <a href="#see-nightjar-80-in-action"><picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/showcase-light.webp">
    <img src="docs/assets/readme/showcase.webp" width="960" alt="Nightjar 8.0 on Desktop and Android showing Redline ready to resume alongside the zero-blur Control Center over a sample stream.">
  </picture></a><br>
  <sub><b>DEMO</b> · Nightjar 8.0 across Desktop, Handheld and Phone · Adapts automatically to Dark &amp; Light themes · Original sample library</sub>
</p>
<p align="center">
  <a href="#see-nightjar-80-in-action">Watch Tour</a> ·
  <a href="#console-quality-everywhere">Every Screen</a> ·
  <a href="#interactive-controller-studio-and-live-visual-settings">Studio &amp; Previews</a> ·
  <a href="#zero-interruption-in-stream-controls">In-Stream Controls</a> ·
  <a href="#frame-warp-v2-444-hdr10-and-ultra-low-latency">Engine &amp; Latency</a> ·
  <a href="#workstation-mode-and-live-ai-agent-supervision">Work &amp; MCP</a> ·
  <a href="#install">Install</a>
</p>

## See Nightjar 8.0 in action

One shared Rust streaming engine. Zero stream-time blur. Nightjar 8.0 turns any phone, handheld, TV or computer into a first-class console for your PC — and switches into an isolated Windows **Workstation** when it's time to get work done.

<p align="center">
  <a href="docs/assets/readme/nightjar-tour.mp4"><picture>
    <source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-home-day.webp">
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/readme/desktop-home.webp">
    <img src="docs/assets/readme/nightjar-tour.webp" width="920" alt="Animated demo tour of Nightjar 8.0 across Console Home (Night &amp; Alabaster Day), live HDR split-loupe preview, Interactive Controller Studio with live stick &amp; rumble waves, Zero-Blur Control Center 8.0 tabs, 8-sector Radial Quick Wheel, Tactile Virtual Keyboard, Workstation Mode, and Android layouts.">
  </picture></a><br>
  <sub><b>DEMO</b> · <a href="docs/assets/readme/nightjar-tour.mp4">Watch full 1280×800 MP4 tour</a> · Real Nightjar 8.0 frames over the sample library and simulated telemetry</sub>
</p>

- **Zero-latency local cursor &amp; automatic mouse mode:** Renders your PC’s real cursor locally at native display refresh on desktop (including Captured mode and Wayland HiDPI) and Android — and flips instantly between captured FPS mouse-look and desktop pointer with zero timers.
- **Zero stream-time blur:** While you play, overlays add zero backdrop blur, zero extra compositor layers and zero GPU frame overhead.
- **Native to your input:** Dynamic Xbox, PlayStation, Nintendo, Keyboard and TV Remote glyphs follow the last device you touched — with zero cluttered hints for touch or mouse.
- **Host-neutral by design:** Works out of the box with **Rubylight**, **Apollo**, **Vibepollo**, **Sunshine** and any Moonlight-compatible PC. Extras are strictly capability-gated — never locked to one host.

---

## Console-quality everywhere

Whether you pick up a phone on the couch, dock a Steam Deck to an OLED TV, unfold a tablet or launch Nightjar at your desk, every screen shares one cohesive design language in **Obsidian Night**, **Alabaster Day**, **OLED Black** and **WCAG AAA High Contrast**.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-home-day.webp">
    <img src="docs/assets/readme/desktop-home.webp" width="49%" alt="Nightjar 8.0 Console Home on Desktop with Redline running on Studio PC, Recently played row, and Steam shelf.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-game-light.webp">
    <img src="docs/assets/readme/desktop-game.webp" width="49%" alt="Game Detail page for Open World with Play CTA, stream profile summary, and IGDB critic &amp; member rating rings.">
  </picture>
</p>
<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-pcs-light.webp">
    <img src="docs/assets/readme/desktop-pcs.webp" width="49%" alt="PCs overview showing a running stream, an online PC, an offline PC with Wake up, and an unpaired PC.">
  </picture>
  <img src="docs/assets/readme/desktop-settings.webp" width="49%" alt="Desktop Settings applying resolution, frame rate, bitrate, HDR, controllers and audio across every PC and game.">
</p>
<p align="center">
  <sub><b>DEMO</b> · Multi-PC unified library, ruby running bookmarks, Wake-on-LAN, IGDB metadata rings and defaults with per-PC / per-game overrides</sub>
</p>

- **One library across every PC &amp; store.** Resume or launch recent games straight from Home, wake a sleeping PC from **PCs** (or from away through a wake relay), launch from Android home-screen PC widgets, and sync covers and per-game profiles across devices with **Host Hub Sync** (plus encrypted SAF backup and TLS-pinned host WebUI on Android).
- **Phone, Handheld, TV, Desktop &amp; Foldable ready.** Dedicated layouts adapt to upright phones, camera cutouts (**Safe fit** &amp; manual centering), landscape handhelds, 4K living-room TVs (Android TV, Apple TV 4K, LG webOS), wide tablets, **iPhone Duo** fold-aware screens, and desktop **macOS Own Space**, **system tray**, and **Windows IME guard**.
- **Steam Deck &amp; desktop-free Linux.** Install from the GPG-signed Flatpak repository for automatic Discover updates, host Gamescope WSI HDR/VRR, raw Deck gyro/trackpads/back-grips via `hidraw`, opt-in BenQ GR10 dock VRR recovery, and Nightjar’s native **Decky Loader** Quick Access plugin — or run straight to Linux **DRM/KMS** with HDR10, VRR and `evdev` input with no desktop session required.

<p align="center">
  <img src="docs/assets/readme/phone-home.webp" width="30%" alt="Nightjar 8.0 Phone Home with Redline ready to resume and Games/Work switcher.">
  <img src="docs/assets/readme/phone-game.webp" width="30%" alt="Nightjar 8.0 Phone Game Detail with Play CTA and per-game stream settings.">
  <img src="docs/assets/readme/phone-work.webp" width="30%" alt="Nightjar 8.0 Phone Work tab connected to a saved Editing suite workspace.">
</p>
<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/handheld-home.webp">
    <img src="docs/assets/readme/handheld-light.webp" width="49%" alt="Nightjar 8.0 Handheld layout with Games and Work switcher and Steam cover shelf.">
  </picture>
  <img src="docs/assets/readme/tv-home.webp" width="49%" alt="Nightjar 8.0 Android TV layout with Bright Water focused and remote OK / Hold OK hints.">
</p>
<p align="center">
  <img src="docs/assets/readme/tablet-home.webp" width="840" alt="Nightjar 8.0 Tablet layout displaying the active game hero, full Steam shelf and Studio PC card side by side.">
</p>

[Library &amp; Console guide](docs/console.md) · [Steam Deck &amp; Game Mode](docs/steam-deck.md) · [Launcher integrations](docs/FRONTENDS.md) · [Desktop shortcuts &amp; scaling](protocol/desktop/README.md#using-nightjar)

---

## Interactive Controller Studio and live visual settings

Stop guessing what a slider does. Nightjar 8.0 turns video and controller tuning into **live interactive studio instruments** right inside Settings — sweep a Before/After split-loupe, watch a real-time frame-pacing oscilloscope react, and test sticks, triggers and hardware rumble before you launch a game.

<p align="center">
  <a href="docs/assets/readme/studio-and-previews.mp4"><picture>
    <source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-preview-hdr-light.webp">
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/readme/desktop-preview-hdr-dark.webp">
    <img src="docs/assets/readme/studio-and-previews.webp" width="920" alt="Live interactive demo sweeping the Alpine Sunset HDR split-loupe, running the Motion-Target Runway &amp; calibrated frame-pacing oscilloscope across Balanced and Lowest latency, sweeping the FSR 1 optical split-lens upscaler, and testing live DualSense stick deflection, response curve and Rumble Test waves in Controller Studio.">
  </picture></a><br>
  <sub><b>DEMO</b> · <a href="docs/assets/readme/studio-and-previews.mp4">Watch full 1280×800 MP4 clip</a> · Real Nightjar 8.0 interactive settings visualizers and Controller Studio</sub>
</p>

### Live visual settings previews

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-preview-hdr-light.webp">
    <img src="docs/assets/readme/desktop-preview-hdr-dark.webp" width="49%" alt="Alpine Sunset HDR split-loupe preview with live PiP tone curve, HDR display calibration and 3D LUT color calibration rows.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-preview-pacing-light.webp">
    <img src="docs/assets/readme/desktop-preview-pacing-dark.webp" width="49%" alt="Anodized display bezel Video scaling preview paired with the calibrated Motion-Target Runway and Frame pacing oscilloscope.">
  </picture>
</p>
<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-preview-upscaling-light.webp">
    <img src="docs/assets/readme/desktop-preview-upscaling.webp" width="760" alt="Optical micro-detail split-lens comparator previewing FSR 1 upscaling and sharpness over enlarged stream pixels.">
  </picture>
</p>

- **Alpine Sunset HDR split-loupe &amp; calibration:** Drag `< >` to compare clipped SDR against full HDR headroom alongside a live PiP tone curve — then run per-display **HDR calibration** or import custom **`.cube` 3D LUTs** (up to 65³, SDR &amp; HDR10 slots, with an instant in-stream A/B toggle).
- **Oscilloscope pacing &amp; anodized bezel scaling:** Watch arriving frames, refresh intervals and motion smoothness update live as you switch between **Lowest latency**, **Balanced**, **Smoothest video** and **Fit / Fill / Stretch**, or pick one-click presets (**Native**, **Enthusiast**, **Smooth TV**, **Wi-Fi / Away**, **Battery saver**).
- **Optical split-lens upscaling:** Inspect raw stream pixels side by side with **FSR 1**, **Snapdragon GSR (SGSR 1)**, **MetalFX** (macOS/iOS) or **Windows GPU AI enhancement**.

### Interactive Controller Studio

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-controls-light.webp">
    <img src="docs/assets/readme/desktop-controls.webp" width="49%" alt="Interactive Controller Studio on Desktop displaying live thumbstick vectors, analog trigger meters, pressed buttons and the stick deadzone response curve.">
  </picture>
  <img src="docs/assets/readme/desktop-controls-rumble.webp" width="49%" alt="Controller Studio triggering a live hardware Rumble Test with expanding dual-motor pulse waves on both grips.">
</p>
<p align="center">
  <img src="docs/assets/readme/android-controller-studio.webp" width="760" alt="Android Interactive Controller Studio card showing live pressed buttons, analog trigger meters, stick coordinates and deadzone response graph.">
</p>
<p align="center">
  <sub><b>DEMO</b> · Live stick telemetry, inner/outer deadzone curve, trigger deadzone and hardware Rumble Test across Desktop and Android</sub>
</p>

- **Zero-latency local cursor &amp; automatic mouse mode:** **Local cursor** draws your PC’s real cursor shape locally at your display’s native refresh rate across Android and desktop Nightjar — including a synced cursor sprite overlay in desktop **Captured** mouse mode and HiDPI-scaled Wayland OS cursors — eliminating video-round-trip pointer lag. With **Automatic mouse mode** on supporting hosts, Nightjar switches instantly between captured FPS mouse-look in games and a desktop pointer in menus and on Windows with zero timers (plus desktop **pointer lock**, native precision touchpad gestures, and a smooth **250 Hz** desktop controller-emulated mouse).
- **Every modern controller, first-class:** Live interactive diagram, **stick calibration wizard**, per-game emulated controller overrides, and deadzone curve for **Xbox**, **PlayStation DualSense**, **Nintendo Switch / Switch 2 Pro** and **Steam Deck**, plus native direct-HID/BLE support for **Steam Controller (2026)** (dual capacitive trackpads, back grips, stick touch, gyro &amp; haptics) and Nintendo **Joy-Con L+R** pairing.
- **DualSense haptics, speaker &amp; Audio-to-Haptics:** Adaptive triggers, lightbar, Edge paddles, waveform haptics and controller speaker over USB (and Bluetooth DualSense speaker/haptics on Windows, Linux &amp; macOS), plus client-side **Audio-to-Haptics** and Razer Kishi Sensa HD support on Android.
- **Sculpted Android touch &amp; FPS studio:** Drag, resize, split and mirror-lock on-screen controls with grid snapping, named presets, floating WASD/camera **FPS touch zones** with optional **gyro aiming**, aim-while-holding touch buttons, custom keyboard/mouse buttons, **stylus handwriting isolation** (with pressure and tilt), **Android 16.1+ physical keyboard capture**, JSON layout import/export and presets you can move to another device.

[Controls &amp; Controller Studio guide](docs/controls.md) · [Settings precedence &amp; profiles](docs/settings.md#which-value-a-stream-uses)

---

## Zero-interruption in-stream controls

Adjust audio, switch PC monitors, blank the PC screen for privacy, grab a screenshot or instant replay, or type a complex PC shortcut — **without ever leaving your game or triggering compositor blur.**

### 8-Sector Hold-Start Radial Quick Wheel &amp; Tactile Desktop Virtual Keyboard

<p align="center">
  <img src="docs/assets/readme/desktop-radial-wheel.webp" width="49%" alt="8-Sector Hold-Start Radial Quick Wheel floating over Redline with Control Center, Mouse, Keyboard, Stats, Screenshot, Save clip, Mute mic and Disconnect sectors.">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-pc-keyboard-light.webp">
    <img src="docs/assets/readme/desktop-pc-keyboard-dark.webp" width="49%" alt="Tactile Desktop On-Screen PC Virtual Keyboard over Redline with Esc, F1–F12, sticky/locked Shift and Ctrl modifiers, and controller button hints.">
  </picture>
</p>

- **Unified 8-Sector Radial Quick Wheel:** Turn on **Hold Start radial wheel** in Controller settings (off by default). Then hold **Start** on Android or Desktop to flick straight to **Control Center**, **Mouse**, **Keyboard**, **Stats**, **Screenshot**, **Save clip**, **Mute mic** or a safe 2-second cancelable **Disconnect** — zero blur, full High-Contrast AAA legibility.
- **Tactile PC Virtual Keyboard:** Full 6-row (`Esc`, `F1`–`F12`, arrows, `Del`/`Home`/`End`/`PgUp`/`PgDn`) and large-key **Compact** layouts with sticky &amp; double-tap-locked `Shift`/`Ctrl`/`Alt`/`Win` modifiers, driven smoothly by controller, TV remote, mouse or touch.

### Zero-blur Console Control Center 8.0 &amp; built-in DVR Clips

Press **Back** on Android, **Start+Back** on handhelds or **Ctrl+Alt+Shift+Tab** on Desktop (`LT`/`RT` or `LB`/`RB` step tabs). Every tab docks cleanly beside the live frame with zero blur:

<p align="center">
  <img src="docs/assets/readme/desktop-center.webp" width="49%" alt="Control Center 8.0 Quick tab over Redline with live 120 FPS / 4.2 ms HEVC HDR telemetry, Mouse, Overlay, Shortcuts, Save clip, Start recording and Screenshot.">
  <img src="docs/assets/readme/desktop-center-monitors.webp" width="49%" alt="Control Center 8.0 Picture tab showing Live Monitor Switcher between LG UltraGear OLED 2560x1440 and Dell 4K Studio 3840x2160.">
</p>
<p align="center">
  <img src="docs/assets/readme/desktop-center-audio.webp" width="49%" alt="Control Center 8.0 Audio tab showing Microphone toggle, Local Stream Volume slider at 75%, and Mute audio switch.">
  <img src="docs/assets/readme/desktop-center-privacy.webp" width="49%" alt="Control Center 8.0 Controls &amp; PC tab showing PC keyboard, Session and graphics, and Live Privacy Curtain set to Blank.">
</p>
<p align="center">
  <img src="docs/assets/readme/control-center.webp" width="74%" alt="Android Zero-Blur Control Center over the sample racing stream with Keyboard, Overlay, Shortcuts and Touch mode.">
  <img src="docs/assets/readme/android-dvr-clips.webp" width="19%" alt="Android Built-In DVR Clips Browser listing saved replays and recordings with Save to Movies, Save &amp; share and Delete actions.">
</p>
<p align="center">
  <sub><b>DEMO</b> · All four Control Center 8.0 tabs (Quick, Picture/Monitors, Audio/Volume, Controls &amp; Privacy Curtain) alongside Android Control Center &amp; DVR Clips Browser</sub>
</p>

- **Local Stream Volume, Mute, Mic Switcher &amp; Couch Party Audio:** Adjust local stream volume, toggle **Mute in background** or per-game **Play audio on the PC too**, switch microphone inputs live on Android, and balance game sound against individual guest voices with voice ducking on multi-player hosts.
- **Live Monitor Switcher (`Ctrl+Alt+Shift+F1`–`F12`) &amp; 3D LUT A/B:** Jump between physical and virtual PC monitors mid-stream without disconnecting (joined guests follow automatically), and toggle per-display **`.cube` 3D LUT** color calibration live on the **Picture** tab.
- **Live Privacy Curtain &amp; Instant Screenshots:** Blank your PC monitors while streaming in a shared room, capture clean zero-HUD local screenshots, save **Instant Replay** clips or browse, download with live progress/cancel, and share clips from the built-in **DVR Clips Browser**.
- **Continue here, Quick Suspend, Power &amp; Sharing:** Move a running stream from your TV straight to your phone in one press, suspend/resume PC games manually or automatically on device sleep (**Auto Quick Suspend**), remotely **Sleep / Hibernate / Restart / Shut down** or trigger one-tap host updates, sync text/image/file clipboard bidirectionally, and auto-forward USB devices cleanly (passwordless on Windows `usbipd-win`, Linux polkit, and macOS install-once USB helper).

[Control Center guide](docs/controls.md#the-control-center) · [Clipboard, files &amp; USB device forwarding](docs/sharing.md)

---

## Frame Warp v2, 4:4:4 HDR10 and ultra-low-latency

Built from the ground up in Rust for minimal decode-to-photon latency across every GPU and display stack:

| Capability | What you get in Nightjar 8.0 |
| --- | --- |
| **Native Decoders &amp; Vulkan Front Buffer** | macOS and iOS decode with **VideoToolbox + Metal** (ProMotion `CADisplayLink`), without FFmpeg. On Windows and Linux, **Native decoders** under Video does the same with **D3D12VA**, **VA-API** or **Vulkan Video**; FFmpeg is the default there and takes over when a stream cannot use them. Android adds per-chip low-latency tuning, opt-in **Vulkan front buffer** (MediaCodec &amp; PyroWave), **Android 16+ ARR pacing**, and opt-in **Decoder CPU warm-up**. |
| **Local Cursor &amp; Direct-UDP Input** | Hardware-synced **local cursor** at native display refresh plus **Automatic mouse mode** (instant FPS capture ↔ desktop pointer with zero timers), backed by a **Direct-UDP input fast path** so sticks, gyro, mouse, and touchpad never wait behind reliable-queue retransmits. |
| **Frame Warp v2** | Exact **3×3 rotational homography** projects mouse, right-stick and gyro camera turns onto the very next display refresh with scanout-lead prediction, central crosshair lock and HDR-safe edges ([Frame Warp](docs/protocol/frame-warp.md)). |
| **True 10-bit HDR &amp; 4:4:4** | Hardware **H.264**, **HEVC** and **AV1** with **HDR10**, **HDR10+**, **HLG**, **Dolby Vision**, **10-bit SDR color** and **YUV 4:4:4** (*Sharper colored text*) — plus 3-step HDR calibration and per-display **`.cube` 3D LUT** color calibration ([Video &amp; latency](docs/video-and-latency.md)). |
| **PyroWave GPU Decoding** | Ultra-low-latency wavelet streaming up to **8 Gbps** (with early decode) including **4:4:4 HDR**, GPU-decoded via **Vulkan** on Windows, Linux &amp; Android (with custom **Adreno** and **Mali/MediaTek PanVK** Vulkan driver import) and native **Metal** on Apple Silicon ([PyroWave decode](docs/pyrowave-decode.md)). |
| **Real VRR, Phase Lock &amp; Direct Scanout** | **[Real VRR](docs/real-vrr.md)** follows the game’s true frame rhythm on VRR, ProMotion and Android 16 ARR screens; **Display Phase Lock** aligns host capture to vblank; **Fractional V-Sync** locks 60 fps smoothly on 120/180/240 Hz panels; Linux runs direct **Wayland DMA-BUF explicit sync** or **DRM/KMS**. |
| **Stream Doctor &amp; Wi-Fi Resilience** | **GF(2<sup>16</sup>) SIMD error correction**, **Keep Wi-Fi awake** synced bidirectionally with the host, **4-style draggable HUD** (*Micro / Compact / Statistics / Debug*), automatic recovery &amp; IPv4/IPv6 roaming, **7.1.4 / Hi-Res PCM / Dolby passthrough**, and **Stream Doctor** with one-tap fixes + undo ([Stream health](docs/stream-health.md)). |

[Performance measurements](docs/measurements.md) · [Android Rust vs C engine comparison](docs/PARITY-MATRIX.md#october-23-rust-engine-against-the-c-engine-on-android-b8) · [Automatic recovery](docs/recovery-and-quality.md)

---

<a id="games-and-work"></a>

## Workstation Mode and live AI Agent supervision

### Workstation Mode 8.0 — your own isolated Windows desktop

**Workstation Mode in 8.0** opens a separate, verified-isolated Windows desktop while someone else plays at the PC. On any host that offers it, tap **Work** beside **Games** to attach to your workspace — Nightjar remembers your last tab per PC and waits for you to start.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-work-light.webp">
    <img src="docs/assets/readme/desktop-work.webp" width="900" alt="Nightjar 8.0 Workstation Overview showing Active &amp; Isolation verified badges, Windows 11 Pro AMD AMF status, Disconnect / Restart / End workstation actions, and Full Desktop / App windows presentation controls.">
  </picture>
</p>
<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-work-toolbar-light.webp">
    <img src="docs/assets/readme/desktop-work-toolbar.webp" width="900" alt="Nightjar Desktop live Work Toolbar with Release input (Ctrl+Alt+Shift+R), Desktop / App windows switcher, Sharing, Recording, Audio, Mute mic, Files, Clipboard, Audience, Hand off control, Disconnect and Auto-hide.">
  </picture>
</p>

- **Isolated, mutual-TLS 1.3 security.** Native Work connections use mutual TLS 1.3 with per-device Work grants (pairing for Games alone grants zero Work permissions) and guided setup in the [Rubylight 8.0 Console](https://github.com/RamazanKara/Rubylight/blob/main/docs/workstation-mode.md) on Windows Pro or Enterprise.
- **Multi-window desktop &amp; pinned Work Toolbar.** Run in **App windows** or **Full Desktop** mode across Nightjar Desktop and Android. Keyboard and pointer stay pinned to Work (`Ctrl+Alt+Shift+R` releases locally); clipboard, file transfers, audio and audience viewers each require explicit permission.
- **Detach, resume &amp; `/work/` browser access.** Detach and come back later without closing your apps, trigger **Emergency disconnect** locally at the PC, or connect from a scoped browser session via `/work/` with its built-in **Diagnostics** drawer. *(Host session-isolated WebAuthn security key forwarding stays off until physical-key testing completes.)*

### MCP Remote Computer Use — “Find Redline. I'll take it from here.”

Connect an MCP AI assistant to **Nightjar Desktop** or **Rubylight Host** through the standalone **`rubylight-mcp`** server — **off by default, zero-blur, and always subordinate to your hands.**

<p align="center">
  <a href="docs/assets/readme/mcp-takeover.mp4"><picture>
    <source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme: light)" srcset="docs/assets/readme/desktop-mcp-active-light.webp">
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/readme/desktop-mcp-active-dark.webp">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/readme/mcp-takeover-light.webp">
    <img src="docs/assets/readme/mcp-takeover.webp" width="900" alt="Live demo of an MCP AI agent searching the Games library for Redline under a zero-blur teal AI AGENT ACTIVE border, streaming a 5-row audit feed, and instantly yielding to an amber AI AGENT PAUSED border the moment the human moves the pointer.">
  </picture></a><br>
  <sub><b>DEMO</b> · <a href="docs/assets/readme/mcp-takeover.mp4">Watch the MCP takeover demo in MP4</a> · Real Nightjar 8.0 zero-blur agent HUD over simulated agent lease</sub>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/desktop-mcp-active-dark.webp">
    <img src="docs/assets/readme/desktop-mcp-active-light.webp" width="49%" alt="Nightjar Desktop HUD showing the teal AI AGENT ACTIVE border, status indicator, Pause, Take over, and 5 recent actions.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/desktop-mcp-paused-dark.webp">
    <img src="docs/assets/readme/desktop-mcp-paused-light.webp" width="49%" alt="Nightjar Desktop HUD immediately after human pointer movement showing the amber AI AGENT PAUSED border and live 5.0s override countdown.">
  </picture>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/android-mcp-active-dark.webp">
    <img src="docs/assets/readme/android-mcp-active-light.webp" width="49%" alt="Nightjar Android WorkToolbar showing the teal AI AGENT ACTIVE border, Take over chip, and expanded 5-row action feed.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/readme/android-mcp-paused-dark.webp">
    <img src="docs/assets/readme/android-mcp-paused-light.webp" width="49%" alt="Nightjar Android WorkToolbar showing the amber AI AGENT PAUSED border and 5-row action feed after human preemption.">
  </picture>
</p>
<p align="center">
  <sub><b>DEMO</b> · Matching zero-blur perimeter borders and live 5-row audit feeds on both Nightjar Desktop and Nightjar Android (teal active, amber human-paused)</sub>
</p>

- **Opt-in with explicit session approval.** Nightjar Desktop listens only when `mcp_computer_use_enabled` is on (or `--enable-mcp-bridge` is passed) and requires **Approve session** / **Deny** before accepting any input.
- **Human always wins.** Touching your mouse, keyboard or gamepad immediately pauses the agent (default `5000 ms` cooldown), releases every held key/button, and flips the zero-blur perimeter border from **teal** to **amber**. Hit **`Ctrl+Alt+Esc`** anywhere for the panic kill switch (reset locally only).
- **Zero dependency bloat + `--dev` harness.** `rubylight-mcp` stays outside Nightjar's binary dependencies. Default stdio registers 9 `computer-use` tools; **`--dev`** adds 8 diagnostic tools for isolated E2E verification (`dev_process`, `dev_telemetry`, `dev_logs`, `dev_config`, `dev_fault_inject`, `dev_watchdogs`, `dev_wait_for_state`, `dev_assert_frame`).

From a [Rubylight repository](https://github.com/RamazanKara/Rubylight) checkout, build and stage `rubylight-mcp` with `python3 tools/mcp.py build`, then point your MCP client at `tools/mcp.py` (or run `python3 tools/mcp.py print-config` for an absolute staged binary path):

```json
{
  "mcpServers": {
    "rubylight": {
      "command": "python3",
      "args": ["tools/mcp.py", "run", "--target", "auto"]
    }
  }
}
```

[MCP Computer Use guide](https://github.com/RamazanKara/Rubylight/blob/main/docs/mcp-computer-use.md) · [`.mcp.json`](https://github.com/RamazanKara/Rubylight/blob/main/.mcp.json)

---

## Get started in three steps

1. **Prepare the PC.** Nightjar works with **Rubylight**, **Apollo**, **Vibepollo**, **Sunshine**, NVIDIA GameStream and other [Moonlight-compatible hosts](#host-compatibility). Need a host? Try [Rubylight](https://github.com/RamazanKara/Rubylight) on Windows or [Sunshine](https://github.com/LizardByte/Sunshine).
2. **Pair on the same network.** [Install Nightjar](#install), select your PC and enter the PIN in the host's pairing page — or scan a **QR code** on Android / paste a **pairing link** on Desktop with Rubylight.
3. **Launch and play.** Pick any game or **Desktop**. Open the **Control Center** with **Back** on Android, **Start+Back** on handhelds, or **Ctrl+Alt+Shift+Tab** on Desktop (or hold **Start** for the radial wheel, once you turn it on). By default, **Disconnect** leaves the game running; **Quit game** closes it on the PC.

[Quick start](docs/quick-start.md) · [Pairing and permissions](docs/pairing.md) · [Play together &amp; away from home](docs/remote-setup.md) · [Troubleshooting](docs/TROUBLESHOOTING.md)

### Easy to miss

Paths are for Android. On Windows, Linux and macOS, **Touch &amp; keyboard** is called **Mouse &amp; keyboard**.

- **The PC takes your screen's shape.** Nightjar asks for this screen's own resolution by default. A PC with virtual displays (Rubylight on Windows 11 23H2 or later, Apollo, Vibepollo) makes one to match, ultrawide too.
- **Copy on one side, paste on the other.** **Settings → Touch &amp; keyboard → More settings → Clipboard sync**, off by default. The PC must offer it and allow it for this device.
- **Aim with your phone.** **Settings → Controller → More settings → Use device motion sensors**, off by default, for a controller without a gyro. Android, iPhone and iPad.
- **Talk in voice chat.** **Settings → Audio → Microphone forwarding**, off by default. A Rubylight PC needs Steam installed.
- **A controller only, no picture.** Start the PC's **Remote Input** or **Input-only** entry; on Rubylight turn on **Remote Input app entry** first. On a PC without one, such as Sunshine, turn on **Settings → Streaming → More settings → Input-only on any PC**, then pick **Input-only** in a game's menu. A small video stream still runs.
- **Start from your Android home screen.** **Create shortcut** in a game's menu, or the **Nightjar PC** widget with wake, library and launch buttons.
- **Small targets with a controller.** **Settings → Controller → More settings → Step-based controller mouse**: in controller mouse mode, hold **X** to move in fixed steps.
- **Less banding in skies and gradients.** **Settings → Video → More settings → 10-bit SDR color**, for streams without HDR.
- **Zoom in with two fingers.** **Settings → Touch &amp; keyboard → More settings → Pinch to zoom**, off by default.
- **Turn these on at a Rubylight PC.** Launch curtain, instant replay and Quick Suspend are off until you [enable them there](https://github.com/RamazanKara/Rubylight/blob/main/docs/features.md#turned-off-until-you-need-them).
- **Using MoonDeck on a Steam Deck?** See [MoonDeck](docs/steam-deck.md#moondeck).

---

## Install

Grab the package for your screen from the [latest release](https://github.com/RamazanKara/nightjar/releases/latest) (checksums in `SHA256SUMS-<version>.txt`). Check [system requirements](#requirements) before installing.

| Device | Installation |
| --- | --- |
| Android phones, tablets &amp; handhelds | Install from [Google Play](https://play.google.com/store/apps/details?id=com.butterpollo.client) or download [nightjar.apk](https://github.com/RamazanKara/nightjar/releases/latest/download/nightjar.apk). |
| Android TV &amp; Fire TV | Install via Google Play where available, or enter **3815143** in AFTVnews' [Downloader](https://www.aftvnews.com/downloader/). |
| Windows (`x86_64` &amp; `arm64`) | Run the per-user setup executable (no admin required) or extract the portable ZIP. |
| macOS (Apple Silicon &amp; Intel) | Run `brew install --cask ramazankara/tap/nightjar`, or open the universal DMG and drag **Nightjar** to Applications. Then [allow it on first launch](protocol/desktop/README.md#install). |
| Linux (`x86_64` &amp; `aarch64`) | Install from the Flatpak repo (`flatpak install --user --from https://ramazankara.github.io/nightjar/flatpak/nightjar.flatpakref`), `.deb`, `.rpm`, AppImage or `.tar.gz`. |
| Steam Deck &amp; SteamOS | Follow the [Flatpak, Game Mode &amp; Decky Loader guide](docs/steam-deck.md). |
| iPhone &amp; iPad | [Sideload the iOS IPA](docs/ios.md) (`nightjar-ios-<version>-arm64.ipa`) with AltStore, SideStore, Sideloadly or Xcode. |
| Apple TV 4K | [Re-sign and install the tvOS IPA](docs/tvos.md) (`nightjar-tvos-<version>-arm64.ipa`, when the release includes it) with an Apple TV provisioning profile. |
| LG TV (webOS 5+) | Follow the [LG webOS guide](docs/webos.md) for Homebrew Channel or Developer Mode. For TVs from 2018 and 2019 (webOS 4), add `https://ramazankara.github.io/nightjar/webos44/repo.json` in Homebrew Channel. |

<details>
<summary>Desktop package names and Linux install commands</summary>

Replace `<version>` with the release version from your download:

- **Windows** — `nightjar-desktop-<version>-windows-x86_64-setup.exe` or `nightjar-desktop-<version>-windows-arm64-setup.exe`
- **macOS** — `nightjar-desktop-<version>-macos-universal.dmg`
- **Debian / Ubuntu** — `sudo apt install ./nightjar-desktop-<version>-linux-x86_64.deb`
- **Fedora** — `sudo dnf install ./nightjar-desktop-<version>-linux-x86_64.rpm`
- **Flatpak** — `flatpak install --user ./nightjar-desktop-<version>-x86_64.flatpak`
- **AppImage / archive** — `chmod +x` the AppImage and run it, or extract `.tar.gz` and run `./nightjar`.

</details>

<details>
<summary>Signing, automatic updates &amp; Obtainium</summary>

Release APKs are signed with the Nightjar release key (SHA-256 `312ed322c7c29d1aec4fae4a3979ebcb557af44d821d7f4746c0968548eb630b`). Google Play builds update through Play; sideloaded Android builds check GitHub and prompt before installing. For [Obtainium](https://github.com/ImranR98/Obtainium), add `https://github.com/RamazanKara/nightjar`.

The Windows installer, macOS DMG copy and Linux AppImage check for updates once per launch and preserve settings and paired PCs. See the [desktop installation guide](protocol/desktop/README.md#installing) for uninstall, signing and config locations.

</details>

---

## Host compatibility

Nightjar speaks standard Moonlight discovery, PIN pairing, Wake-on-LAN, app lists, video, audio, input, recovery and diagnostics with **any** compatible PC. Extra capabilities unlock cleanly only when the host advertises them — zero host lock-in.

| Host capability | Provided by | What Nightjar unlocks |
| --- | --- | --- |
| Sunshine protocol extensions | [Sunshine](https://github.com/LizardByte/Sunshine) and forks | DualSense adaptive triggers &amp; lightbar, controller motion &amp; touchpads, native touch and pen |
| Virtual displays &amp; permissions | [Apollo](https://github.com/ClassicOldSong/Apollo), [Vibepollo](https://github.com/Nonary/Vibepollo), Rubylight | One-time PIN pairing, per-device permissions, virtual display at client resolution &amp; fractional refresh, clipboard transfer and server commands |
| Rubylight Native API (3.0+) | [Rubylight](https://ramazankara.github.io/Rubylight/) 3.0+ | Unified multi-store Home library, Session &amp; graphics page, QR pairing, clipboard sync, file transfers, shared folders &amp; USB forwarding, co-op sessions, HDR10+, HLG &amp; Dolby Vision, 7.1.4 &amp; audio passthrough, live bitrate/FPS changes, host telemetry |
| Rubylight 6.5+ extensions | Rubylight 6.5+ | Frame Warp 2, Quick Suspend, Instant Replay (Stream DVR) &amp; DVR Clips Browser, Launch Curtain, host-side Stream Doctor, away wake relay, video encoder load |
| Rubylight 7.0 / 7.0.1 extensions | Rubylight 7.0+ | **Local cursor &amp; automatic mouse mode** (`0x5542`), **Direct-UDP input**, **GF(2<sup>16</sup>) FEC**, Couch Party Audio (`0x554C`), Host Hub Sync (per-game profiles, ETag covers, override summaries), Frame Warp 2 3D rotational homography &amp; crosshair lock, per-game PC speaker routing &amp; emulated controller overrides, live monitor switching (`Ctrl+Alt+Shift+F1`–`F12`), Hibernate PC, one-tap host updates |
| Rubylight 8.0 extensions | Rubylight 8.0+ | **Workstation Mode** (isolated Windows sessions over `rubylight-work/1` mutual TLS 1.3 on Windows Pro/Enterprise, per-device Work grants, detach/resume, emergency disconnect, `/work/` web client), **Live Privacy Curtain**, `Workstation` stream preset, bidirectional **Keep Wi-Fi awake**, and opt-in **MCP Remote Computer Use** via standalone `rubylight-mcp` |

Error correction, host-side automatic bitrate, PyroWave and Dolby passthrough also work with any non-Rubylight host that advertises them. When a host lacks a capability, Nightjar hides the option or explains the required host setting/permission. See the full [host feature support matrix](docs/PARITY-MATRIX.md).

---

## Requirements

| Platform | Requirement |
| --- | --- |
| Android, Android TV, Fire TV | Android 7.1+. PyroWave needs 64-bit Android 10+ with Vulkan 1.1. Audio passthrough needs Android 10+; 7.1.4 needs Android 12L+ and a 12-channel output. |
| Windows | Windows 10 or 11 (`x86_64` or `arm64` native builds). HDR requires an HDR display with Windows HDR enabled. PyroWave GPU decoding needs Vulkan 1.3. |
| Linux &amp; SteamOS | `x86_64` or `aarch64` with glibc 2.35+ (Ubuntu 22.04, Debian 12, Fedora 36+, SteamOS). Hardware decode via VA-API (including native 8-bit H.264/HEVC VA-API), Vulkan Video, V4L2 M2M or NVDEC. |
| macOS | macOS 13+ on Apple Silicon or Intel (VideoToolbox + Metal + MetalFX + ProMotion + Own Space). PyroWave defaults to CPU; choose **GPU** in Settings on Apple Silicon for native [Metal decoding](docs/pyrowave-decode.md). |
| iOS &amp; iPadOS | iOS / iPadOS 16+ (`arm64`), built with the iOS 27.1 SDK for **iPhone Duo** full-screen and half-open layouts while preserving iOS 16+ support. |
| Apple TV | Apple TV 4K with tvOS 17+. |
| LG TV | webOS 5+, or webOS 4 (tested on 4.4) with [a package of its own](docs/webos.md). |
| PC | Any Moonlight-compatible streaming host. |

Run the built-in decoder benchmark to measure your own hardware, or browse community-submitted [device results](docs/devices.md#devices).

## Documentation

Explore the [Nightjar website](https://ramazankara.github.io/nightjar/) or jump straight to a guide in the [documentation index](docs/index.md):

| Topic | Guides |
| --- | --- |
| Setup | [Quick start](docs/quick-start.md), [pairing &amp; permissions](docs/pairing.md), [play away from home](docs/remote-setup.md) |
| Daily use | [Home &amp; session menu](docs/console.md), [Control Center](docs/controls.md#the-control-center), [controls &amp; Controller Studio](docs/controls.md), [clipboard, files &amp; USB](docs/sharing.md), [MCP Computer Use](https://github.com/RamazanKara/Rubylight/blob/main/docs/mcp-computer-use.md) |
| Tuning | [Video &amp; latency](docs/video-and-latency.md), [Real VRR](docs/real-vrr.md), [PyroWave decode](docs/pyrowave-decode.md), [recovery &amp; automatic quality](docs/recovery-and-quality.md), [settings reference](docs/settings.md) |
| Diagnostics | [Troubleshooting](docs/TROUBLESHOOTING.md), [Stream Doctor &amp; health](docs/stream-health.md), [FAQ](docs/faq.md) |
| Platforms | [Desktop (Windows / Linux / macOS)](protocol/desktop/README.md), [Android &amp; desktop parity](docs/CLIENT-PARITY.md), [Steam Deck](docs/steam-deck.md), [iOS](docs/ios.md), [tvOS](docs/tvos.md), [LG webOS](docs/webos.md) |

## What players are saying

<details>
<summary>Read feedback from players</summary>

- *“The inclusion of support for high polling mice and keyboard, the smoothness of the VRR, the reduced latency overall; I'm absolutely floored by how good it's turned out!”* — **/u/flyingk**
- *“Nightjar is currently my favourite Android client. I really love its modern, clean UI. It feels great to use!”* — **daniel7277**
- *“The integrated library, session controls, and host-aware options make it feel like a complete console experience.”* — **tylerlane**
- *“thank you for creating such a beautiful, clean Android client.”* — **rishisinghawadhiya**
- *“I really like your modern on-screen controller design.”* — **magicwand9099**
- *“the vrr works wonders”* — **u/Potential_Sorbet1809**
- *“Played for about 30 minutes, worked great, no issues.”* — **elkinjosetm**
- *“I believe Nightjar is currently the superior client for Android.”* — **jun182**
- *“It looks absolutely beautiful”* — **daniel7277**
- *“feels absolutely amazing! It's so satisfying.”* — **daniel7277**
- *“I love nightjar”* — **ASE236-lang**
- *“the telemetry/export tools make this kind of investigation much easier.”* — **VirtualGIT20**
- *“its working perfectly right now.”* — **leonardo7999-byte**
- *“I have been using nightjar and reporting issues to the developer! It has been great!”* — **u/ssjucrono**
- *“much more plug and play and easier to understand.”* — **u/wolf0x**

</details>

## Building from source

The shared Rust streaming engine and desktop client live in the Cargo workspace under [`protocol/`](protocol). The Android app builds with Gradle + JDK 21 alongside the Android NDK and Rust.

- [Building Nightjar](docs/building.md): toolchains, tests, signing, release workflow and documentation checks.
- [Building the desktop client](protocol/desktop/README.md#building): Windows, Linux and [macOS](protocol/desktop/README.md#macos) builds and packaging.

## Contributing

Report bugs and request features in the [issue tracker](https://github.com/RamazanKara/nightjar/issues/new/choose). Submit hardware benchmarks in [device results](docs/devices.md) or improve any of Nightjar's **15 languages** in [translations](docs/TRANSLATIONS.md#help-translate). Optional support for ongoing development is also welcome via [Buy Me a Coffee](https://buymeacoffee.com/RamazanKara).

## Privacy

Video, audio, input, clipboard contents and files travel directly between your device and your PC — except that when you explicitly enable opt-in **MCP Computer Use**, connected local MCP clients receive screen captures and clipboard contents from your session and may forward them to the external AI provider you choose to use. Nightjar contacts GitHub to check for updates (the Google Play build updates through Play instead) and Moonlight's STUN server (`stun.moonlight-stream.org`) to learn the network's public address, so it can tell whether the PC is reachable from outside. On Android it also uses Moonlight's connection-test server (`android.conntest.moonlight-stream.org`) to diagnose connection failures. Problem reports stay on the device until you share them. The [privacy policy](docs/PRIVACY.md) has the details.

## License and credits

Nightjar is licensed under the [GNU General Public License v3.0](LICENSE.txt). Everyone who helped, with their GitHub names, is in [CONTRIBUTORS.md](CONTRIBUTORS.md).

**Pull request contributors** — thank you to everyone whose pull requests have been merged into Nightjar:
- **Wan Arif** ([@zerofltexx](https://github.com/zerofltexx)) for Apple TV (tvOS) support ([Rubylight#284](https://github.com/RamazanKara/Rubylight/pull/284)), **Cliwen21** ([@cliwen21](https://github.com/cliwen21)) for iPhone Duo screens and fold-aware layouts ([Rubylight#295](https://github.com/RamazanKara/Rubylight/pull/295)), **Karan Misra** ([@kidoman](https://github.com/kidoman)) for Apple CI runner retries and release verification ([Rubylight#300](https://github.com/RamazanKara/Rubylight/pull/300)), and **harleybong** ([@harleybong](https://github.com/harleybong)) for webOS packaging, quit handling, build optimization, defaults, polling, and cover-blur memory improvements ([#388](https://github.com/RamazanKara/nightjar/pull/388)–[#393](https://github.com/RamazanKara/nightjar/pull/393)) and separate pairings for two hosts on one PC ([#406](https://github.com/RamazanKara/nightjar/pull/406)), and **ouryuk** ([@ouryuk](https://github.com/ouryuk)) for direct HEVC display on the Raspberry Pi 5 ([Rubylight#323](https://github.com/RamazanKara/Rubylight/pull/323)).
- Thanks to [@chakib-belgaid](https://github.com/chakib-belgaid) for macOS support.
- Also thank you to [@umbertomarotta](https://github.com/umbertomarotta), [@griff12](https://github.com/griff12), [@justin-delano](https://github.com/justin-delano), [@madesho](https://github.com/madesho), [@kobimx](https://github.com/kobimx), [@fpanizza1](https://github.com/fpanizza1), [@MarcAlmirallBertran](https://github.com/MarcAlmirallBertran), and [@Sapd](https://github.com/Sapd) for their merged pull requests.

Nightjar is a fork of [Moonlight Android](https://github.com/moonlight-stream/moonlight-android) by Cameron Gutman, Diego Waxemberg, Aaron Neyer, Andrew Hennessy and contributors, and was previously published as Butterpollo and as Rubylight Android ([rename history](docs/RENAME.md)).

[License](LICENSE.txt) · [License and credits](docs/index.md#license-and-credits) · [Decoder notices](protocol/desktop/assets/NOTICE-DECODERS.txt) · [Privacy](docs/PRIVACY.md)

<details>
<summary><strong>Upstream ports &amp; third-party credits</strong></summary>

Nightjar incorporates work from these projects:

- [rav1d](https://github.com/memorysafety/rav1d) by VideoLAN, the dav1d authors and Internet Security Research Group, for software AV1 decoding. Nightjar's [BSD-licensed copy](protocol/vendor/rav1d/COPYING) narrows the portable CDEF filter's row borrows at the left edge and keeps its C names private on iPhone, iPad and Apple TV (2026-12-22).
- [moonlight-common-c](https://github.com/moonlight-stream/moonlight-common-c), the protocol library Nightjar's Rust engine was ported from and the project Nightjar began as, and [moonlight-qt](https://github.com/moonlight-stream/moonlight-qt) by Cameron Gutman and contributors, for the desktop client's keyboard and controller tables, decoder setup, default bitrate curve, drawing straight to the display through DRM/KMS on Linux and the display's native resolution on macOS, and Moonlight's FFmpeg patch for HEVC 4:4:4 hardware decoding on Windows ([moonlight-qt-deps](https://github.com/moonlight-stream/moonlight-qt-deps))
- [Artemis Android](https://github.com/ClassicOldSong/moonlight-android) by ClassicOldSong, for Apollo extension behavior, decoder setup and the touchpad gestures (tap to click, two-finger scroll, tap-and-drag), which Umberto Marotta ported
- [Moonlight V+](https://github.com/qiin2333/moonlight-vplus) by qiin2333, for soft-keyboard, stylus handwriting isolation, Android 16.1+ keyboard capture, Nintendo Joy-Con L+R pairing, encrypted backup/SAF sync workflow, home-screen widget and embedded host WebUI concepts, decoder and controller handling, the GL renderer probe, inspiration for the Hold-Start radial quick wheel, draggable 4-style performance HUD and analog stick calibration wizard, the passive USB waveform haptics companion architecture for Razer Kishi Sensa HD and waveform-to-rumble fallback (`binding/input/haptics/`), audio-to-haptics UX inspiration, and in-stream microphone input switcher inspiration (#727), alongside [Moonlight V+ PC](https://github.com/qiin2333/moonlight-qt), for controller button hints, the desktop client's D3D11 draw pass, AI enhancement, touchpad input, Linux USB forwarding, crash dumps, update check, macOS DualSense Bluetooth HID research and the Universal macOS `.dmg` packaging flow
- [AlkaidLab/moonlight-audio-haptics](https://github.com/AlkaidLab/moonlight-audio-haptics) (Apache-2.0), as architectural inspiration for Nightjar Android's client-side audio-to-haptics scene modes and output-target routing (implemented independently in Rust/Java), and [PeaSyo](https://github.com/Geocld/PeaSyo) (AGPL-3.0), for documenting the Razer Kishi HID-PCM wire-format facts used by `KishiPcmEncoder.java` and `KishiUsbHapticsSink.java`
- [Moonlight X](https://github.com/MoreOrLessSoftware/moonlight-android/tree/mlsoft-x) by MoreOrLessSoftware, for Exynos and Tensor decoder settings and the Vulkan renderer
- [Moonlight iOS/tvOS](https://github.com/moonlight-stream/moonlight-ios) by Cameron Gutman and contributors (GPL-3.0), for the Apple TV controller selection rule
- [jvanderv42's Nightjar fork](https://github.com/jvanderv42/nightjar), for the per-controller gyroscope mapping (axes, inversion, sensitivity and the Flydigi preset) and the in-stream motion readings
- [moonlight-noir](https://github.com/derflacco/moonlight-android) by derflacco, for decoder low-latency settings, opt-in MediaTek Boost preset keys, opt-in immediate frame release, opt-in Fast V-Sync cooperative pacing (`NanoPacer.java`), and the Android CPU warm-up profiles
- Nonary's moonlight-qt fork, the reference for the desktop client's VRR pacing and D3D11VA rendering, and the source of the Windows VRR sync switch `blank` (`stream/present/{pacer,vrr}.rs` and `stream/render/pacing.rs`), the macOS refresh range (`client/protocol/desktop-media/src/mac_display.rs`, commit 19758e5e6), and SteamOS/Flatpak Gamescope WSI host-layer preference, Steam Input controller identity, Steam Performance Overlay VRR advisory detection, and opt-in BenQ GR10 dock VRR recovery (`packaging/linux/flatpak/`, `stream/steamos_vrr/`)
- [Punktfunk](https://git.unom.io/unom/punktfunk) (MIT / Apache-2.0), as an architectural reference for Nightjar's native SteamOS Decky Loader plugin (`client/decky/`)
- [Nonary/moonlight-common-c](https://github.com/Nonary/moonlight-common-c), for the DualSense waveform protocol and the controller speaker PCM format, and Nonary's moonlight-qt fork by Chase Payne at commit b72d0c2, for the DualSense speaker over Bluetooth (`client/protocol/desktop-media/src/dualsense_bt_audio.rs`), built on mrFunkill's [decky-dualsense-wired](https://github.com/mrFunkill/decky-dualsense-wired) research
- [jlobue10/moonlight-android](https://github.com/jlobue10/moonlight-android) and [jlobue10/moonlight-qt-arm](https://github.com/jlobue10/moonlight-qt-arm) by jlobue10, for Steam Controller (2026) Bluetooth LE GATT and HID-over-GATT support (`SteamControllerBleDriver.java`, `SteamControllerBleManager.java`, `sc26_hid.rs`, and `steam_controller_2026.rs`), alongside Linux `hid-steam`, SDL's `SDL_hidapi_steam_triton.c` (zlib), and `SteamController-Android` (MIT)

The desktop and iOS builds include [cros-codecs](https://github.com/chromeos/cros-codecs), [OpenH264](https://github.com/ralfbiedert/openh264-rust) and [rav1d](https://github.com/memorysafety/rav1d). Their [decoder notices](protocol/desktop/assets/NOTICE-DECODERS.txt) ship with each build, alongside the license for [libde265](https://github.com/strukturag/libde265).

The bundled third-party components (PyroWave, Granite, volk, KosmicKrisp from Mesa, the Khronos Vulkan loader, SPIRV-Tools, SPIRV-Headers, libadrenotools, AMD FSR 1, Qualcomm SGSR 1, SDL, FFmpeg, the Figtree font and others) keep their own licenses. [License and credits](docs/index.md#license-and-credits) names each contribution and the notices to retain when redistributing.

</details>

<sub>Thank you to everyone who opened pull requests, reported bugs, requested features and tested builds; you are all in [CONTRIBUTORS.md](CONTRIBUTORS.md).</sub>
