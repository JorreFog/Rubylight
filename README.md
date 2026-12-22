<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/wordmark-dark.png">
    <img src="docs/media/readme/wordmark-light.png" width="320" alt="Rubylight 8.0">
  </picture>
</h1>
<p align="center">
  <strong>4K120 HDR Game Streaming. Private Workstation Mode. Safe AI Agent Computer Use.</strong><br>
  One free, open-source Windows host for <a href="client/README.md">Nightjar</a>, Moonlight, and any modern browser.<br>
  <strong>Coming from Sunshine, Apollo or Vibepollo?</strong> <a href="docs/getting-started.md#coming-from-another-host">Your devices stay paired.</a>
</p>
<p align="center">
  <a href="https://github.com/RamazanKara/Rubylight/releases/latest"><img src="docs/media/readme/download.svg" width="228" height="44" alt="Download Rubylight for Windows"></a>
  <a href="#requirements"><img src="docs/media/readme/badges.png" width="320" height="44" alt="Windows x64 · Moonlight host · GPL-3.0"></a>
</p>
<p align="center">
  <a href="#get-started-in-three-steps">Quick start</a> ·
  <a href="#workstations">Workstation Mode</a> ·
  <a href="#mcp-remote-computer-use">AI Agent MCP</a> ·
  <a href="#4k120-hdr-444-and-live-studio-console">4K120 &amp; Console</a> ·
  <a href="#play-on-any-screen">Play Anywhere</a> ·
  <a href="client/README.md">Get Nightjar</a> ·
  <a href="docs/README.md">Guides</a> ·
  <a href="rust/RELEASE_NOTES.md">Release notes</a>
</p>
<p align="center">
  <a href="https://ramazankara.github.io/Rubylight/"><img src="docs/media/readme/showcase.webp" width="960" alt="Rubylight’s Home while Redline streams to a phone at 120 fps, next to the same game’s page in Nightjar on a phone."></a><br>
  <sub><b>DEMO</b> · Rubylight 8.0 Console and Nightjar for Android · Sample library and simulated readings</sub>
</p>

| What you want to do | How Rubylight 8.0 delivers |
| --- | --- |
| **Game at 4K120 HDR anywhere** | Direct Driver Push virtual displays (`rubylight-vdisplay`), **zero-latency local cursor &amp; automatic mouse mode**, Fixed Grid pacing + Phase Lock, Real VRR, **PyroWave 4:4:4** (up to 8 Gbps), **Frame Warp 2**, Direct-UDP input, and first-party signed HID drivers (`rubylight-vgamepad` for controllers, keyboard, mouse &amp; Precision Touchpad). |
| **Share one PC without fighting over the screen** | **Workstation Mode** runs approved apps or a full desktop on an isolated background session while someone games at the desk — with pinned input, private clipboard, scoped files, and timed audio. |
| **Let an AI assistant operate your PC safely** | Standalone **`rubylight-mcp`** server with direct host capture &amp; input, isolated Spectator virtual display, explicit local approval, live audit feed, and instant **`Ctrl+Alt+Esc`** panic takeover. |
| **Play on TVs, phones, handhelds, or any browser** | Native [Nightjar](client/README.md) across Android, TV, Desktop, Apple &amp; webOS, stock Moonlight clients, zero-install **`/play`** &amp; **`/guest`** browser streaming (with local cursor), host-drawn Couch Menu, Couch Party Audio, Launch Curtain, Quick Suspend, Instant Replay DVR, and Remote Wake Relay. |

---

## Workstations

**One PC. Two worlds.** Play a fullscreen game at the desk while someone else opens a code editor, terminal, and shared project folders from a laptop, tablet, or browser. Approved apps run on an isolated Windows child desktop — your game never loses focus, and remote keyboard, pointer, clipboard, and audio stay strictly pinned to Work.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-workstations-dark.webp">
    <img src="docs/media/readme/console-workstations-light.webp" width="920" alt="The Workstations page, with a PC that is ready, 4 passed checks and the Work access of three devices.">
  </picture>
</p>

1. **Guided isolation setup.** Install the Windows service on **Windows Pro, Education, or Enterprise**, sign in locally, and follow **Workstations**. Rubylight verifies Windows edition, isolated child sessions, separate virtual speakers, and pinned input before accepting any connection.
2. **Granular per-device grants.** Pairing a device for games grants zero Work access. Click **Edit access** to enable viewing, control, terminal, bidirectional clipboard, scoped shared folders, audio playback, or local approval — independently per device.
3. **Multi-window or full desktop, native or browser.** Attach from Nightjar Desktop, Nightjar Android, or the isolated **`/work/`** browser client with its own live **Diagnostics** drawer and PI-drift timed audio. Detach while apps keep running, resume later, or hit **Emergency disconnect** at the PC to cut off every session instantly.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-access-dark.webp">
    <img src="docs/media/readme/console-access-light.webp" width="49%" alt="The Work access of a laptop, with switches for viewing, control, internet access and approval at the PC.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-active-dark.webp">
    <img src="docs/media/readme/console-active-light.webp" width="49%" alt="A running Work session with a laptop in control, a tablet watching, live measurements and the Emergency disconnect button.">
  </picture>
</p>

The ordinary **Desktop** entry shares your current Windows session. Native Work connections run over a separate, mutually authenticated **TLS 1.3** transport. Session-isolated WebAuthn security key forwarding remains off by default pending physical-key verification.

[Workstation Mode guide](docs/workstation-mode.md) · [Device permissions](docs/everyday-use.md#workstations) · [Games and Work in Nightjar](client/README.md#games-and-work)

---

## MCP Remote Computer Use

**“Find Redline. I’ll take it from here.”** Connect Claude, Codex, Cursor, T3 Code, or Antigravity to **Rubylight Host** (direct Windows capture, input, and isolated Spectator display) or **Nightjar Desktop** through the standalone **`rubylight-mcp`** server (`rust/mcp`) — opt-in, isolated, rate-limited, and always subordinate to human input.

<p align="center">
  <a href="docs/media/readme/mcp-workstation-demo.mp4"><picture>
    <source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme: light)" srcset="docs/media/readme/console-mcp-active-light.webp">
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/readme/console-mcp-active-dark.webp">
    <img src="docs/media/readme/mcp-workstation-demo.webp" width="920" alt="A short film in which an AI assistant asks to use the PC, someone approves it, its actions are listed, and Take over stops it.">
  </picture></a><br>
  <sub><b>DEMO</b> · <a href="docs/media/readme/mcp-workstation-demo.mp4">Watch the Host Console MCP approval &amp; takeover demo (MP4)</a> · Sample Workstation session</sub>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-mcp-settings-dark.webp">
    <img src="docs/media/readme/console-mcp-settings-light.webp" width="49%" alt="The MCP computer use settings, with the configuration to copy, the check command and the registered takeover hotkey.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-mcp-active-dark.webp">
    <img src="docs/media/readme/console-mcp-active-light.webp" width="49%" alt="A Work session with an AI agent active, its last five actions, and the Pause agent and Take over buttons.">
  </picture>
</p>
<p align="center">
  <sub><b>DEMO</b> · Live Host MCP Setup Card (<code>Bridge ready</code>, <code>--doctor</code>, hotkey status) and active 5-row redacted audit feed</sub>
</p>

### Instant Human Preemption on Desktop &amp; Android

Move the mouse or touch a key and Nightjar Desktop immediately pauses the agent, releases every held key and button, and flips the zero-blur perimeter border from **teal** to **amber** with a live cooldown timer — or press **`Ctrl+Alt+Esc`** globally at any time.

<p align="center">
  <a href="client/docs/assets/readme/mcp-takeover.mp4"><picture>
    <source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme: light)" srcset="client/docs/assets/readme/desktop-mcp-active-light.webp">
    <source media="(prefers-reduced-motion: reduce)" srcset="client/docs/assets/readme/desktop-mcp-active-dark.webp">
    <source media="(prefers-color-scheme: light)" srcset="client/docs/assets/readme/mcp-takeover-light.webp">
    <img src="client/docs/assets/readme/mcp-takeover.webp" width="920" alt="Demo of an MCP agent searching the Games library for Redline under a teal AI AGENT ACTIVE border, opening the 5-row action feed, and immediately yielding to an amber AI AGENT PAUSED border when the human moves the pointer.">
  </picture></a><br>
  <sub><b>DEMO</b> · <a href="client/docs/assets/readme/mcp-takeover.mp4">Watch the Desktop pointer-preemption demo (MP4)</a> · Simulated agent lease over the sample library</sub>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="client/docs/assets/readme/desktop-mcp-active-dark.webp">
    <img src="client/docs/assets/readme/desktop-mcp-active-light.webp" width="49%" alt="Nightjar Desktop HUD showing the teal AI AGENT ACTIVE perimeter border, Pause, Take over, and 5 recent actions.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="client/docs/assets/readme/desktop-mcp-paused-dark.webp">
    <img src="client/docs/assets/readme/desktop-mcp-paused-light.webp" width="49%" alt="Nightjar Desktop HUD immediately after human pointer movement showing the amber AI AGENT PAUSED border and live 5.0s override countdown.">
  </picture>
</p>
<p align="center">
  <sub><b>DEMO</b> · Nightjar Desktop zero-blur HUD (active teal vs. immediate amber human override)</sub>
</p>

- **Off by default, explicit approval.** Enable in **Settings → Advanced → MCP computer use → Allow MCP Computer Use**. Every session requires local **Approve** / **Deny** confirmation before input is accepted, with 1-click JSON config and `rubylight-mcp --doctor` built right into the setup card.
- **Human always wins.** Moving the pointer or pressing a key immediately pauses the agent (default `5000 ms` cooldown) and releases all held keys and buttons. Hit **`Ctrl+Alt+Esc`** globally — or **Take over** from the Web Console, Nightjar Desktop, or Nightjar Android — to trigger the panic kill switch (cleared only from local UI).
- **Isolated, rate-limited, and redacted.** Defaults to `10 actions/s`, runs on an isolated **Spectator virtual display** so your primary monitor stays untouched, and redacts clipboard payloads (`<redacted N bytes>`) in the bounded audit feed.
- **Standalone binary, zero host bloat.** `rubylight-mcp` keeps `rmcp` completely out of the host and Nightjar binaries. Default stdio serves 9 `computer-use` tools; pass **`--dev`** during isolated QA to add 8 diagnostic tools (`dev_process`, `dev_telemetry`, `dev_logs`, `dev_config`, `dev_fault_inject`, `dev_watchdogs`, `dev_wait_for_state`, `dev_assert_frame`).

Drop into Claude Desktop, Cursor, Codex, T3 Code, or Antigravity (or use the repo’s [`.mcp.json`](.mcp.json)):

```json
{
  "mcpServers": {
    "rubylight": {
      "command": "rubylight-mcp",
      "args": ["--target", "auto"]
    }
  }
}
```

[MCP Computer Use guide](docs/mcp-computer-use.md) · [`.mcp.json`](.mcp.json) · [Agent E2E skill](.agents/skills/mcp-e2e/SKILL.md)

---

## 4K120 HDR, 4:4:4 and Live Studio Console

The **Rubylight 8.0 Studio Console** keeps **Home**, **Games**, **Workstations**, **Devices**, **Settings** and **Help** in one sidebar, with everything else under **Advanced** — plus the **`Ctrl+K`** command palette, Dark &amp; Light themes, and a tab bar on phones.

<p align="center">
  <a href="docs/media/readme/console-tour.mp4"><picture>
    <source media="(prefers-reduced-motion: reduce) and (prefers-color-scheme: light)" srcset="docs/media/readme/console-stream-light.webp">
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/media/readme/console-stream-dark.webp">
    <img src="docs/media/readme/console-tour.webp" width="920" alt="A short film through the console, from the live stream and its details to one game’s settings, the main settings, pairing, the displays and saved clips.">
  </picture></a><br>
  <sub><b>DEMO</b> · <a href="docs/media/readme/console-tour.mp4">Watch the full 8.0 Console tour (MP4)</a> · Sample library and simulated readings</sub>
</p>

### Live Telemetry Sparklines &amp; Physical Privacy Curtain

When a stream is live, **Home** becomes your real-time telemetry stage. Blank or poster-cover your physical monitors with one click using **Privacy curtain** (`Off · Blank · Poster · Dismiss`), and expand **Stream details** to inspect live charts of the network round trip, bitrate and host processing, and the exact **Present to sent** pipeline breakdown. Android’s **Keep Wi-Fi awake** option coordinates bidirectionally with the host’s Stream Doctor to cut wireless power-save jitter. If anything ever hiccups, click **Copy diagnostics** on the spot.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-details-dark.webp">
    <img src="docs/media/readme/console-details-light.webp" width="920" alt="Redline streaming to a phone, with charts of the network round trip, bitrate and host processing and a bar that shows where the time goes on the PC.">
  </picture>
</p>
<p align="center">
  <sub><b>DEMO</b> · Simulated readings illustrate the live telemetry controls · See the <a href="docs/performance.md">performance guide</a> for real release measurements</sub>
</p>

### Engineered for Sub-Frame Latency &amp; Fluid Motion

| Stage | What Rubylight does under the hood |
| --- | --- |
| **Virtual Display &amp; Capture** | **Direct Driver Push** pulls composed frames straight out of `rubylight-vdisplay` (480/1000 Hz modes, separate per-device Desktop displays, zero WGC fallback on shared displays) with D3D12 compute queues beside your game. Physical monitors use Windows Graphics Capture with automatic Desktop Duplication failover and lock-screen / headless VM capture. |
| **Local Cursor &amp; Automatic Mouse** | Hardware cursor separation streams your PC’s live cursor shapes, hotspots, visibility, and clip bounds off the frame path so Nightjar (Desktop—including Captured mode—and Android **Local cursor**) and WebRTC browsers render a **zero-latency local cursor** at native screen refresh. Nightjar’s **Automatic mouse mode** switches seamlessly between captured FPS mouse-look and desktop pointer with zero timers, and separates cleanly before RTX HDR/Video. |
| **Pacing, Real VRR &amp; Frame Warp 2** | **Fixed Grid** source-aware pacing and **Display Phase Lock** align capture to fixed-refresh screens; [Real VRR](client/docs/real-vrr.md) follows the game’s cadence natively on variable-refresh displays; [Frame Warp 2](docs/frame-warp.md) projects mouse, right-stick, and gyro turns in 3D with central crosshair lock. [Trace a single frame](docs/timing-record.md) |
| **Hardware Encoding, HDR &amp; 4:4:4** | Native **AMD Radeon AMF** and **NVIDIA NVENC** (including single-pass **High refresh mode**, fence-synced **RTX HDR &amp; RTX Video**, and native NVIDIA 4:4:4) for H.264, HEVC, and AV1, plus **Intel Quick Sync** codec probing. **HDR10, HDR10+, HLG, Dolby Vision**, BT.2446 HDR-to-SDR highlights, 3-step HDR calibration, and **PyroWave 4:4:4** up to 8 Gbps (with [native Metal GPU decode](client/docs/pyrowave-decode.md) on Apple Silicon). |
| **Audio &amp; Couch Party Mixing** | Up to **7.1.4 Opus**, **lossless Hi-Res PCM**, and Dolby Digital / DD+ passthrough; **Display app (stereo)** per-display audio; game-only audio isolation; **Couch Party Audio** per-guest voice mixing &amp; ducking; per-game **Keep PC audio playing**; and your device's microphone as the PC's microphone. |
| **First-Party HID Drivers &amp; Direct-UDP** | Signed `rubylight-vgamepad` driver delivers **Xbox**, **DualSense** (with composite [haptics &amp; speaker](docs/dualsense-haptics.md)), **Switch Pro / Switch 2 Pro**, and wired **Steam Controller (2026)** (250 Hz gyro) **plus** hardware-origin **virtual keyboard, mouse, and Windows Precision Touchpad** built in (never flagged as injected input, [details](docs/virtual-mouse.md)), paired with **Direct-UDP input**, DSU emulator motion, and optional [USB forwarding](docs/usb-forwarding.md). |
| **Wi-Fi &amp; WAN Resilience** | Packet-slab UDP GSO, **GF(2<sup>16</sup>) SIMD FEC**, 4K slice delivery, packet-arrival congestion control, bidirectional **Keep Wi-Fi awake**, oversize scene-cut protection, no-keyframe LTR recovery, SPAKE2 / ChaCha20-Poly1305 security, and dual-stack IPv4/IPv6 roaming &amp; direct P2P internet play. |

<a id="interactive-display-topology--blanket-host-defaults"></a>

### Interactive Display Topology &amp; Essentials

On Windows 11 23H2 or later, the PC changes to your screen's shape, ultrawide too, and back after the stream. Virtual displays are automatically matched to every phone, handheld, laptop, or 4K TV — then drag monitors into place under **Advanced → Troubleshoot → Displays**, with automatic pre-stream layout restore and a saved golden layout backup. **Settings** opens on **Essentials**, the few settings most people change (including the **`Workstation` stream preset** for crisp text and steady pacing), and its monitor-layout preview updates live as you choose whether physical displays stay on. Switch live displays mid-stream with **`Ctrl+Alt+Shift+F1`–`F12`**.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-displays-dark.webp">
    <img src="docs/media/readme/console-displays-light.webp" width="49%" alt="Two monitors and a virtual display drawn to scale where Windows puts them, with the saved layout below.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-settings-dark.webp">
    <img src="docs/media/readme/console-settings-light.webp" width="49%" alt="The Essentials in Settings, with the stream preset, the virtual display, the monitors while streaming, sound and pairing.">
  </picture>
</p>

[Display setup](docs/getting-started.md#virtual-displays-and-updates) · [Stream formats](docs/getting-started.md#choose-your-stream-format) · [How overrides work](docs/configuration.md#settings-for-one-app-or-device)

### Every Launcher, One Cover-Lit Override Studio

Import your library automatically from **Steam** (with optional stream-scoped Big Picture), **Epic Games, Battle.net, EA app, Ubisoft Connect, GOG, Xbox, Microsoft Store, Playnite**, **ROM folders** (with emulator profiles), or custom commands (with 6-style auto-generated covers). **Launch Curtain** keeps the game’s cover over desktop and launcher splash windows while it starts, and **Host Hub Sync** keeps per-game profiles and covers synced across paired Nightjar devices. Every title inherits the PC's **Settings** — or click any game to open its cover-lit **Override Studio** for per-game bitrate, RTSS frame limits, Lossless Scaling, emulated controller type, display mode, per-device config-file &amp; registry swaps, or AMD Radeon / NVIDIA driver profiles (automatically restored on exit).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-games-dark.webp">
    <img src="docs/media/readme/console-games-light.webp" width="49%" alt="The Games page, a wall of covers with the launcher under each game and two custom settings on Ashen Crown.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-game-dark.webp">
    <img src="docs/media/readme/console-game-light.webp" width="49%" alt="Ashen Crown’s page, with its cover and a maximum bitrate of its own that Reset to inherited removes.">
  </picture>
</p>

[Games and apps](docs/everyday-use.md#games-and-apps) · [Per-game settings](docs/configuration.md#settings-for-one-app-or-device)

---

## Play on Any Screen

### Zero-Install Browser Streaming (`/play` &amp; `/guest`)

No app required on a borrowed laptop, TV browser, or friend’s computer. The play page is off until you turn on **WebRTC server** (**Settings → Network → WebRTC**) and restart Rubylight. Then pair a WebRTC browser with **`/play`** for full-screen H.264, HEVC, or AV1 streaming with an opaque **Play Dock** (live codec, resolution, and frame-rate switching, 1-click **Recommended** quality reset, stream volume, and **Copy diagnostics**). Or send a time-limited **`/guest`** link so a friend can watch or jump in with controller, keyboard, and mouse — complete with a live FPS / Mbps / RTT stats capsule.

<p align="center">
  <img src="docs/media/readme/browser-play.webp" width="49%" alt="The stream menu in the browser player over Redline, with sound, resolution, frame rate and codec.">
  <img src="docs/media/readme/browser-guest.webp" width="49%" alt="A guest named Sam playing Redline in a browser, with the controls and the stream’s figures at the top.">
</p>
<p align="center">
  <sub><b>DEMO</b> · Built-in WebRTC <code>/play</code> Play Dock (left) and time-limited <code>/guest</code> invite stream (right)</sub>
</p>

[Browser streaming (`/play`)](docs/webrtc.md) · [Browser guest links (`/guest`)](docs/browser-guests.md)

### Host-Drawn Couch Menu, Instant Replay DVR &amp; Local Co-op

- **Host-Drawn Couch Menu (`L3 + R3` or `Ctrl+Alt+Backspace`):** Rendered directly into the stream so it works on **every Moonlight client**, not just Nightjar. Toggle **Night mode**, **Headphone surround**, **Privacy curtain**, **Save clip**, **Radeon settings**, **Stream preset**, or **Disconnect / Quit game** without leaving the couch.
- **Zero-Re-Encode Instant Replay &amp; Clips:** Keep a rolling 30–120 second ring buffer right off the live encoder and save crisp HDR / AV1 / HEVC MP4 highlights in one click — or record full sessions from **Clips**. Off until you turn on **Instant replay & clips** (**Settings → Picture → Stream DVR and clips**).
- **Quick Suspend:** Pause supported single-player games safely (automatically refuses while anti-cheat is active). Off until you set **Settings → Games → Quick Suspend** to **Allow from devices**.
- **Launch Curtain:** See the game's cover in Nightjar instead of the desktop while the game starts. Turn on **Settings → Games → Launch curtain**.

<p align="center">
  <img src="docs/media/readme/couch-menu.webp" width="49%" alt="Rubylight 8.0 Host-Drawn Couch Menu over Redline showing GPU temperature, power, 2560x1440 120 Hz telemetry, Radeon settings, Stream preset, Night mode, Headphone surround toggle, and gamepad keycap hints.">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-clips-dark.webp">
    <img src="docs/media/readme/console-clips-light.webp" width="49%" alt="The Clips page, with a replay buffer of 120 seconds ready to save and five saved clips.">
  </picture>
</p>
<p align="center">
  <sub><b>DEMO</b> · Real CPU-rasterized 8.0 Couch Menu over sample scene (left) and Stream DVR Clips browser (right)</sub>
</p>

- **Play Together (Co-op &amp; Multi-Client):** Invite another paired device or browser guest into your session, move a live game across devices with **Continue here** or **Dual screen**, or [set up co-op](docs/nucleus-coop.md) for up to **4 independent players** — each player gets their own picture, audio, and virtual controller.
- **90-Day Sessions History, Clipboard, Remote Power &amp; Self-Healing:** Track frame rate, bitrate, packet loss, and end reasons across every device in **Sessions**, sync text/image/file clipboard bidirectionally, adjust bitrate &amp; presets right from the **system tray**, repair drivers automatically (including **USB/IP Repair Doctor**), remotely **Sleep, Hibernate, Restart, or Shut down**, and enrol an always-on home PC as a Nightjar wake relay to [wake a sleeping PC from away](docs/play-anywhere.md#wake-the-pc-from-away) over VPN or [direct internet play](docs/internet-play.md).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-coop-dark.webp">
    <img src="docs/media/readme/console-coop-light.webp" width="49%" alt="A co-op game with three devices playing, one free slot and a button that lets a tablet join.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-sessions-dark.webp">
    <img src="docs/media/readme/console-sessions-light.webp" width="49%" alt="The Sessions page, a list of past streams with their length, picture, frame rate, bitrate and how they ended.">
  </picture>
</p>

[Couch menu](docs/configuration.md#couch-menu) · [Stream DVR &amp; Clips](docs/configuration.md#stream-dvr-and-clips) · [Quick Suspend](docs/configuration.md#quick-suspend) · [Co-op setup](docs/nucleus-coop.md)

### Nightjar — the Companion Client Built Alongside Rubylight

[Nightjar](client/README.md) brings your games and Work sessions to **Android phones, tablets, handhelds, Android TV, Fire TV, Windows, Linux, macOS, iOS, iPadOS, Apple TV, and LG webOS TVs**. Tune sticks and triggers in **Controller Studio**, open the zero-blur **Control Center** mid-stream to adjust bitrate, save a clip, or hand off your live game to another device with **Continue here** — and enjoy full inner-screen and half-open layouts on iPhone Duo (iOS 27.1).

Easy to miss, and most of it is off until you turn it on:

- **Copy on one side, paste on the other.** **Clipboard sync** in Nightjar's settings. The PC must allow the clipboard for that device.
- **Aim with your phone.** **Use device motion sensors** in Nightjar on Android, iPhone and iPad, for a controller without a gyro.
- **Talk in voice chat.** **Microphone forwarding** in Nightjar's audio settings. The PC needs Steam installed.
- **Use the device as a controller only.** On the PC, turn on **Remote Input app entry** (**Settings → Sound & controls → Input devices**), then choose **Remote Input** in Nightjar's library.
- **Start a game from your Android home screen.** **Create shortcut** on a game, or the **Nightjar PC** widget.
- **Less banding in skies and gradients.** **10-bit SDR color** in Nightjar's video settings, for streams without HDR.

<p align="center">
  <a href="client/README.md"><img src="client/docs/assets/readme/showcase.webp" width="920" alt="Demo of Nightjar Desktop, Android phone, and in-stream Control Center."></a>
</p>

<p align="center">
  <img src="client/docs/assets/readme/desktop-controls.webp" width="49%" alt="Nightjar Controller Studio with hardware diagram and stick response curve.">
  <img src="client/docs/assets/readme/desktop-center.webp" width="49%" alt="Nightjar Desktop Control Center over a demo stream.">
</p>

[Download Nightjar](https://github.com/RamazanKara/nightjar/releases/latest) · [Google Play](https://play.google.com/store/apps/details?id=com.butterpollo.client) · [Client guide](client/README.md) · [Video tour](client/docs/assets/readme/nightjar-tour.mp4) · [Website](https://ramazankara.github.io/nightjar/)

### Works With the Client You Already Have

Keep your existing Moonlight client. Rubylight speaks the standard Moonlight protocol and enables [native extras](docs/native-api.md) strictly when a client advertises support.

| Client | Platforms | What it unlocks |
| --- | --- | --- |
| [Nightjar](https://github.com/RamazanKara/nightjar) ([website](https://ramazankara.github.io/nightjar/)) | Android 7.1+, Android TV, Fire TV, Windows, Linux, Steam Deck, macOS, iOS, iPadOS, Apple TV, webOS | Workstation Mode, one page of everyday settings, **local cursor &amp; automatic mouse mode**, Frame Warp 2, Real VRR, Direct-UDP input, 3D LUT calibration, Host Hub Sync, Couch Party Audio, PyroWave &amp; packed 4:4:4, QR pairing, full game library, Quick Suspend &amp; Instant Replay, Radeon &amp; NVIDIA driver toggles, MCP takeover HUD, Decky Loader plugin |
| [Moonlight](https://moonlight-stream.org) | Windows, macOS, Linux, Android, iOS, Apple TV, Xbox &amp; community ports | H.264, HEVC, and AV1 in SDR or HDR, plus the host-drawn Couch Menu (`L3 + R3`) |
| [Artemis](https://github.com/ClassicOldSong/moonlight-android) | Android | Virtual displays matched to the device |
| [Nonary’s Moonlight](https://github.com/Nonary/moonlight-qt) | Desktop (Moonlight-Qt fork) | PyroWave 4:4:4 &amp; DualSense controller speakers |
| Browsers &amp; Samsung Tizen TVs | WebRTC (`/play`, `/guest`, `/work`) | H.264, HEVC, and AV1 with HDR, surround sound, gamepads, **local cursor**, Play Dock &amp; adaptive bitrate ([WebRTC](docs/webrtc.md)) |

---

## Get started in three steps

1. **[Download for Windows](https://github.com/RamazanKara/Rubylight/releases/latest) and run the installer.** It sets up the Windows service plus the signed virtual display and virtual gamepad drivers. Already using Sunshine, Apollo, or Vibepollo? Replace it, and your settings and paired devices come along, or [install alongside it](docs/getting-started.md#coming-from-another-host).
2. **Pair on your home network.** Open [https://localhost:47990](https://localhost:47990) on the PC and create your console account. Open **Devices** and select **Pair a device**, then either scan the one-time QR code with Nightjar or enter the client’s 4-digit PIN.
3. **Launch Desktop or any game.** Start at 1080p60 SDR to verify picture, sound, and controls — then dial up 4K120 HDR, PyroWave 4:4:4, or Real VRR. **Home** shows your live stream health in real time.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-devices-dark.webp">
    <img src="docs/media/readme/console-devices-light.webp" width="49%" alt="The Devices page while a TV pairs, with a field for its PIN and a sample QR code for Nightjar.">
  </picture>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/readme/console-home-dark.webp">
    <img src="docs/media/readme/console-home-light.webp" width="49%" alt="Home when nothing streams, with Ready to play, the last game’s cover and a shelf of games.">
  </picture>
</p>

[Step-by-step setup](docs/getting-started.md) · [Pairing problems](docs/troubleshooting.md#moonlight-cannot-find-or-pair-with-the-pc) · [Black screen](docs/troubleshooting.md#black-picture-no-display-or-wgc-fails) · [Code signing policy](docs/code-signing-policy.md)

<details>
<summary>Installer and portable package names</summary>

Use the version number on the [latest download page](https://github.com/RamazanKara/Rubylight/releases/latest). The file names below show the version in this source tree. Its [release](https://github.com/RamazanKara/Rubylight/releases/tag/v8.0.2) page becomes available on publication.

- `rubylight-setup-8.0.2.exe` installs the Windows service and virtual display / gamepad drivers.
- `rubylight-8.0.2-windows-x64.zip` runs without installation. Extract the complete archive and open **Start Rubylight.exe**. Use an active monitor for the first stream.

</details>

---

## Requirements

| | Requirement |
| --- | --- |
| **Operating system** | Windows 10 or Windows 11, x64. Virtual displays need Windows 11 23H2 or later. Workstation Mode needs Windows Pro, Education, or Enterprise. |
| **Graphics** | AMD Radeon with AMF and AMD Software, or NVIDIA with NVENC and its graphics driver ([NVENC](docs/nvenc.md)). AV1 on Radeon needs an RX 7000 or RX 9000 series GPU or a Radeon 780M or 890M. |
| **Intel** | [Quick Sync](docs/quick-sync.md) probes supported codecs on an Intel GPU with its Intel graphics driver (automatic selection keeps AMD or NVIDIA preferred on multi-GPU PCs). See the [hardware matrix](docs/hardware-matrix.md) for codec availability and verification status. |
| **Linux (experimental)** | CachyOS or Arch with PipeWire, built from source: [Linux host](docs/linux.md), [what works](PARITY.md), [known issues](docs/linux-known-issues.md). |
| **Network** | Local network, private VPN, or [direct internet play](docs/internet-play.md). Ethernet is recommended for the host. PyroWave works best on Gigabit Ethernet or Wi-Fi 6E/7. |
| **Client** | Any [Moonlight-compatible client](#works-with-the-client-you-already-have) or modern WebRTC browser. |

The [hardware matrix](docs/hardware-matrix.md) records what has been tested on each GPU generation, Windows version, and client, with evidence for each entry.

## Documentation

| Topic | Document |
| --- | --- |
| Installing, pairing, and the first stream | [Getting started](docs/getting-started.md) |
| Streaming isolated Windows apps | [Workstation Mode](docs/workstation-mode.md) |
| Remote AI control, guardrails, and standalone `rubylight-mcp` server | [MCP Computer Use](docs/mcp-computer-use.md) |
| Displays, HDR, codecs, audio, controllers, per-game settings, and every configuration key | [Configuration](docs/configuration.md) |
| Pairing, picture, colour, smoothness, and update problems | [Troubleshooting](docs/troubleshooting.md) |
| Complete feature list | [Features](docs/features.md) |
| Playing away from home | [Play over the internet](docs/internet-play.md) |
| Co-op, guests, and browsers | [Co-op](docs/nucleus-coop.md) · [Guests in the browser](docs/browser-guests.md) · [Browser streaming](docs/webrtc.md) |
| Camera turns on the client’s next refresh | [Frame Warp](docs/frame-warp.md) |
| Variable refresh rate | [Real VRR](client/docs/real-vrr.md) |
| Latency, smoothness, timings, and measuring your own setup | [Performance](docs/performance.md) · [Timing record](docs/timing-record.md) |
| Tested GPUs, Windows versions, and clients | [Hardware matrix](docs/hardware-matrix.md) |
| Internal host architecture | [Architecture](docs/architecture.md) |
| What the host sends over the network | [Privacy](docs/privacy.md) |
| Integrations | [HTTP API](docs/api.md) · [Native API](docs/native-api.md) · [Webhooks](docs/webhooks.md) |

[Documentation index](docs/README.md) · [Rubylight website](https://ramazankara.github.io/Rubylight/)

## What players are saying

<details>
<summary>Read feedback from players</summary>

- *“The host latency on my RX 6900 XT is outstanding”* — **almosnagy**
- *“My Xbox Series X streaming at 4K120 HEVC HDR has been extremely stable.”* — **j-scrizz**
- *“Fantastic job! Host processing latency has never been this low 🎉.”* — **u/Short_Dimension7967**
- *“It's the lowest latency I got after testing a ton of hosts.”* — **u/LukasSTM**
- *“My encoding times are actually slashed in half which is incredible.”* — **u/astero-dax**
- *“Really liking this setup, thanks for giving AMD some love!”* — **duwial**
- *“Gameplay felt very smooth.”* — **j-scrizz**
- *“stream is running flawlessly.”* — **SirvanD**
- *“So far, I'm really enjoying my 9070 XT.”* — **RunAway189**
- *“You have been doing an awesome job putting time where it matters.”* — **mdahal**
- *“Runs amazing on my 6900XT. There is a noticable improvement in latency the host latency is now much better too.”* — **u/ChartFlashy6299**
- *“The difference was especially noticeable when streaming from work over Tailscale.”* — **u/Amaanx6191**
- *“I absolutely love what you have done here.”* — **u/AlphaLo**
- *“reWASD/joy.cpl are detecting the controller as an XBOX 360”* — **kagc**

</details>

## Building from source

The host builds with Rust 1.98.1 (GNU target) and MSYS2. The virtual display and virtual gamepad drivers also use Visual Studio with the Windows Driver Kit. Run these commands in a Visual Studio x64 developer PowerShell.

```powershell
git clone https://github.com/RamazanKara/Rubylight.git
cd Rubylight
git submodule update --init --recursive
.\rust\build.ps1 -FetchDependencies -Package
```

The [build guide](docs/building.md) lists the prerequisites, options, and outputs. The [developer guide](rust/README.md) describes the crates and how to run the host from source. Nightjar is developed in this repository under [`client/`](client) and released from [RamazanKara/nightjar](https://github.com/RamazanKara/nightjar) with its own version numbers. [Building Nightjar](client/docs/building.md) covers its toolchains.

## Support

Report problems in [GitHub issues](https://github.com/RamazanKara/Rubylight/issues/new/choose) and attach the support bundle from the console’s **Help** page. [Sponsorship](https://github.com/sponsors/RamazanKara) and [Buy Me a Coffee](https://buymeacoffee.com/RamazanKara) go towards a code signing certificate for the installer and the virtual display driver ([#55](https://github.com/RamazanKara/Rubylight/issues/55)).

## Project status

- Rubylight is developed on `main` for AMD Radeon GPUs with AMF, NVIDIA GPUs with NVENC, and Intel GPUs with Quick Sync codec detection. Nightjar is the matching client. Patch releases fix bugs and minor releases add features. The [release notes](rust/RELEASE_NOTES.md) list every change.
- Rubylight was called **Butterpollo** until October 2026. The executable (`butterpollo.exe`), the profile folder (`%ProgramData%\Butterpollo`), and the `BUTTERPOLLO_*` environment variables keep that name, so existing installations and scripts continue to work.

## Credits and license

Rubylight is licensed under **GPL-3.0**. Everyone who helped, with their GitHub names, is in [CONTRIBUTORS.md](CONTRIBUTORS.md).

**Pull request contributors** — thank you to everyone who contributed pull requests to Rubylight and Nightjar:
- **Wan Arif** ([@zerofltexx](https://github.com/zerofltexx)) for Apple TV (tvOS) support ([#284](https://github.com/RamazanKara/Rubylight/pull/284)), **Cliwen21** ([@cliwen21](https://github.com/cliwen21)) for iPhone Duo screens and fold-aware layouts ([#295](https://github.com/RamazanKara/Rubylight/pull/295)), **Karan Misra** ([@kidoman](https://github.com/kidoman)) for Apple CI runner retries and release verification ([#300](https://github.com/RamazanKara/Rubylight/pull/300)), and **harleybong** ([@harleybong](https://github.com/harleybong)) for webOS packaging, quit handling, build optimization, defaults, polling, and cover-blur memory improvements ([nightjar#388](https://github.com/RamazanKara/nightjar/pull/388)–[#393](https://github.com/RamazanKara/nightjar/pull/393)) and separate pairings for two hosts on one PC ([nightjar#406](https://github.com/RamazanKara/nightjar/pull/406)), **ouryuk** ([@ouryuk](https://github.com/ouryuk)) for direct HEVC display on the Raspberry Pi 5 ([#323](https://github.com/RamazanKara/Rubylight/pull/323)), and **stemyk8-ops** ([@stemyk8-ops](https://github.com/stemyk8-ops)) for the website's plain-text guide ([#330](https://github.com/RamazanKara/Rubylight/pull/330)).
- Also thank you to [@justin-delano](https://github.com/justin-delano), [@umbertomarotta](https://github.com/umbertomarotta), [@griff12](https://github.com/griff12), [@kobimx](https://github.com/kobimx), [@fpanizza1](https://github.com/fpanizza1), [@MarcAlmirallBertran](https://github.com/MarcAlmirallBertran), [@chakib-belgaid](https://github.com/chakib-belgaid), [@madesho](https://github.com/madesho), and [@Sapd](https://github.com/Sapd) for their merged pull requests.

Rubylight began as a fork of [Vibepollo](https://github.com/Nonary/Vibepollo) (whose native AMF encoder came from the same author, [#342](https://github.com/Nonary/Vibepollo/pull/342)); improvements made here remain GPL-3.0 and available for Vibepollo to adopt. Thanks to **Nonary** for Vibepollo, **ClassicOldSong** for Apollo, and **LizardByte and the Sunshine contributors**.

[License](LICENSE) · [NOTICE](NOTICE) · [Third-party components](rust/THIRD_PARTY.md) · [Project history](docs/butterpollo-cpp.md) · [Code signing policy](docs/code-signing-policy.md) · [Privacy](docs/privacy.md)

<details>
<summary><strong>Upstream ports &amp; third-party credits</strong></summary>

- The AMD encoder’s low-latency defaults, the statistical video FEC, and the encoder/FEC budget split draw on **qiin2333’s** and the contributors’ work in AlkaidLab’s Foundation Sunshine. The HDR10+ and HDR Vivid metadata writers, their GPU luminance statistics, and the HLG encoding curve are ported in part from **the Foundation Sunshine authors’** code (GPL-3.0), as are the BT.2446 Method B conversion of HDR desktops for SDR streams, AMD Direct Capture’s settings for capturing AMD Fluid Motion Frames, and per-app stream-menu commands and the settings backup and restore follow theirs. The per-app RTX HDR and RTX Video enhancement, and the HDR proxy RTX Video enhancement uses, follow their image enhancement design; the NVIDIA component and its adapter’s NGX set-up follow their native sideload components and TrueHDR adapter. Forcing NVIDIA’s Vertical sync on for virtual display streams follows theirs too.
- NVENC variable bitrate, fixed split counts and the frame budget guard follow Foundation Sunshine. NVENC high refresh mode follows the automatic pass selection in **the Foundation Sunshine authors’** [frame budget code](https://github.com/AlkaidLab/foundation-sunshine/blob/9a4542b42084c325a37f0565f40cf4bdc80f88e0/src/nvenc/frame_budget.cpp) (GPL-3.0).
- The NVIDIA encoder’s native YUV 4:4:4 input, its conversion layout, and capability check are ported from **LizardByte and the Sunshine contributors’** Sunshine (GPL-3.0), compared against Foundation Sunshine’s copy of the same path; the DSCP switch follows Sunshine’s.
- KosmicKrisp, the driver bundled in optional Vulkan builds of Nightjar for macOS, is by **LunarG and the Mesa contributors** (MIT); the Vulkan loader and SPIRV-Tools are by **The Khronos Group** (Apache-2.0).
- PyroWave and Granite are by **Themaister** (MIT); the PyroWave Moonlight protocol and clients are **joemossjr16’s** work.
- Nightjar's software AV1 fallback uses [rav1d](https://github.com/memorysafety/rav1d) by **VideoLAN, the dav1d authors and Internet Security Research Group** (BSD 2-Clause), with a [portable CDEF edge fix](rust/THIRD_PARTY.md#nightjar-software-av1-decoder).
- Composite DualSense haptics draw on **Nonary’s** Vibepollo protocol and its DualSense rumble-stop fix, **Chase Payne’s** libvirtualgamepad USB reports, and **HIDMaestro contributors’** composite descriptors.
- PlayStation controller speakers for Nonary’s Moonlight and Nightjar’s speaker over Bluetooth follow **Nonary’s** speaker PCM format and **Chase Payne’s** Bluetooth audio reports in Nonary’s moonlight-qt, built on **mrFunkill’s** DualSense research.
- The virtual Steam Controller is **jlobue10’s** profile in Nonary’s libvirtualgamepad, and the host maps clients onto it as **Nonary’s** Vibepollo does; Nightjar’s Steam Controller (2026) Bluetooth LE support follows **jlobue10’s** Moonlight Android and Qt drivers (GPL-3.0), Linux `hid-steam`, SDL’s Triton driver (zlib), and `SteamController-Android` (MIT).
- The DualShock 4 on ViGEmBus follows **Nonary’s** Vibepollo, built on **LizardByte and the Sunshine contributors’** DualShock 4 emulation.
- The virtual Switch 2 Pro Controller follows **Alia5’s** libVIIPER, **Luiz Filipe Bandeira’s and the contributors’** Solstice, and **SDL’s** Switch 2 driver by **Sam Lantinga and the SDL contributors** (zlib).
- The DSU motion server speaks the protocol of **Jays2Kings’, Ryochan7’s, and schmaldeo’s** DS4Windows, with the settings and port of **the Foundation Sunshine authors’** server.
- Clipboard sync uses the control message frame of **qiin2333’s** Moonlight V+ (GPL-3.0), and Nightjar’s controller button hints follow **qiin2333’s** and the contributors’ Moonlight V+ PC (GPL-3.0).
- Nightjar’s Apple TV controller selection follows the extended-gamepad rule in [Moonlight iOS/tvOS](https://github.com/moonlight-stream/moonlight-ios) by **Cameron Gutman** and contributors (GPL-3.0).
- Nightjar’s MediaTek decoder keys, opt-in MediaTek Boost preset keys, opt-in immediate frame release (`releaseOutputBuffer(index, 0L)`), and opt-in Fast V-Sync cooperative pacing (`NanoPacer.java`) follow **ClassicOldSong’s** [Artemis](https://github.com/ClassicOldSong/moonlight-android) and **derflacco’s** [fork of it](https://github.com/derflacco/moonlight-android), [source branch and revisions](rust/THIRD_PARTY.md#nightjars-mediatek-decoder-keys-from-artemis-and-the-derflacco-fork) (GPL-3.0). The Android decoder CPU warm-up profiles also draw on **derflacco’s** work.
- Nightjar desktop predicts the display mode of Windows’ Fullscreen by the rule of **SDL’s** `SDL_GetClosestFullscreenDisplayMode`, by **Sam Lantinga and the SDL contributors** (zlib).
- Nightjar’s upscalers use **AMD’s** [FidelityFX Super Resolution 1](https://github.com/GPUOpen-Effects/FidelityFX-FSR) (MIT) and **Qualcomm’s** [Snapdragon Game Super Resolution 1](https://github.com/SnapdragonGameStudios/snapdragon-gsr) (BSD-3-Clause).
- Nightjar’s Android Vulkan renderer and frame pacing are adapted from **MoreOrLessSoftware’s** [Moonlight-X](https://github.com/MoreOrLessSoftware/moonlight-android) (GPL-3.0).
- Nightjar’s per-controller gyroscope mapping and motion readings are ported from **jvanderv42’s** [Nightjar fork](https://github.com/jvanderv42/nightjar) (GPL-3.0).
- Nightjar’s automatic mouse mode switches between captured and desktop pointer input with **jtsorlinis’s** state machine from [Nonary’s moonlight-qt](https://github.com/Nonary/moonlight-qt/pull/30) (GPL-3.0).
- The virtual mouse and its Automatic / Virtual mouse / Injection choice follow **the Foundation Sunshine authors’** virtual mouse, and device touchpads use their touchpad packets; the virtual precision touchpad’s reports follow **Bingxing Wang’s (imbushuo)** [mac-precision-touchpad](https://github.com/imbushuo/mac-precision-touchpad) (MIT).
- Rubylight’s virtual display driver, zero-copy in-driver virtual display encoding pool, AU ring consumer, [shared GF(2^16) video FEC](client/protocol/wire/src/fec.rs), lossless Hi-Res PCM and loss-gated audio redundancy, certificate-bound SPAKE2 pairing, ChaCha20-Poly1305/AEAD media crypto, deterministic ABR simulator, acknowledged long-term reference repairs, and Nightjar’s post-loss reanchor gate adapt parts of **Enrico Bühler’s (unom)** [punktfunk](https://git.unom.io/unom/punktfunk) (MIT OR Apache-2.0, used under MIT).
- Rubylight’s virtual gamepad driver is adapted from **Chase Payne’s** [Nonary/libvirtualgamepad](https://github.com/Nonary/libvirtualgamepad) (MIT), including **jlobue10’s** Steam Controller (2026) profile.
- The bundled usbip-win2 installer is **Vadym Hrynchyshyn’s** (BSD-2-Clause); the control connection’s ENet transport is **Lee Salzman’s** (MIT), via rusty_enet.
- The couch menu’s bitmaps are **Frederic Cambus’s** Spleen font (BSD-2-Clause); headphone surround uses the **University of York’s** SADIE II HRTF data (Apache-2.0).
- The virtual display driver’s vendored WDK bindings are **Microsoft’s** windows-drivers-rs (MIT OR Apache-2.0); its INF draws on **MolotovCherry’s** virtual-display-rs and **SudoVDA’s** control-device DACL.
- Nightjar’s audio-to-haptics scene modes draw inspiration from **AlkaidLab’s** moonlight-audio-haptics (Apache-2.0); its Razer Kishi waveform facts are **PeaSyo’s** documented wire format (AGPL-3.0, facts only).
- Quick Sync uses **Intel’s** [Video Processing Library](https://github.com/intel/libvpl) headers (MIT).
- The Windows child desktop and its diagnostic draw on **mattxslv’s** [Annex](https://github.com/mattxslv/annex) (MIT) with **ocr1n’s** launcher rework.
- Co-op and the optional background game helper run games through **SplitScreen.Me’s** [Nucleus Co-op](https://github.com/SplitScreen-Me/splitscreenme-nucleus) (GPL-3.0) and **Ilyaki’s** ProtoInput (MIT), which you download yourself; Rubylight neither bundles nor downloads them.

</details>

Windows releases after 4.7.1 are signed with a Certum code signing certificate for open-source developers (Open Source Developer Ramazan Kara); earlier releases are unsigned.

**Copying or building on this code?** Keep the copyright and license notices and credit RamazanKara as the original author, as the GPL-3.0 requires for notices and modifications. AI coding agents are asked to do the same and to tell their users; see [AGENTS.md](AGENTS.md).

The name Butterpollo came from a tester’s verdict: **“smooth as butter.”**

<sub>Thank you to everyone who opened pull requests, reported bugs, requested features, and tested builds; you are all in [CONTRIBUTORS.md](CONTRIBUTORS.md).</sub>
