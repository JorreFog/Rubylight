# Nightjar on LG webOS TVs

[Nightjar docs](index.md) › [Get started](index.md#get-started) · [Building](building.md) · [Code map](code-map.md)

Nightjar runs as a native app on LG TVs with webOS 5 or later; it is tested on webOS 26 (an LG C5) and webOS 25 (an LG B2, 2022). It streams from PCs running Sunshine or another Moonlight host. You install it in the TV's Developer Mode as an `.ipk`.

**On LG TVs from 2018 and 2019 (webOS 4)**, add `https://ramazankara.github.io/nightjar/webos44/repo.json` in Homebrew Channel, or install `com.butterpollo.nightjar_<version>_arm-webos44.ipk` from the [stable release](https://github.com/RamazanKara/nightjar/releases/latest) with Dev Manager. A release can come without this package; the repository then keeps the version before. It is tested on a 2018 TV with webOS 4.4 (LG UK6500); nobody has reported on a 2019 TV yet. If the TV needs the older video decoder, use H.264 at up to 1080p60.

The package for webOS 5 closes at once on these TVs, before it can show a message: it needs a newer system library (glibc 2.28) than they have. Both packages share an app ID, so each replaces the other.

## What it does

The TV app shows Nightjar's own interface, the one the desktop app draws: Home with your games and their covers, the PCs, a page for every game, Settings and the same dialogs. It runs on the TV's engine, with the TV's hardware decoder (LG's NDL DirectMedia, the path moonlight-tv uses).

- **PCs:** found on your network, or added by address. While Nightjar knows no PC, it asks the network again every 20 seconds, and **Search again** does so at once. Pairing shows a PIN to type into the host's web page; for Sunshine that is `https://<pc>:47990`, then **PIN**. Where the host makes a one-time PIN (Rubylight, Apollo), **Pair with one-time PIN** in the PC's menu pairs with that PIN and its passphrase instead. Wake-on-LAN, rename, unpair and remove work as on the desktop; Nightjar keeps waking a PC for up to 90 seconds until it answers. On a PC that offers Nightjar's native API (Rubylight), the PC's menu also puts it to sleep, restarts or shuts it down and installs its host update, and the TV lets in or turns away other devices waiting to pair. **Manage PC → View details** tests whether the PC answers from the network the TV is on, and joins a Nucleus Co-op session that runs on it.
- **Games:** every paired PC that is online lists its games on Home, with covers; Home keeps them while the PC is off. Start, resume and quit them, with each PC's and each game's own settings. Favourite and hidden games, and settings profiles, work as on the desktop. When a game is being played on another device and the PC can move a stream (Rubylight), Nightjar asks first: continue here, join or stream here too, or leave it. A native-API PC adds its library (last played, play time, collections); its launch curtain covers the screen while a game starts.
- **Settings:** the shared Nightjar settings. Native resolution and Automatic frame rate follow the TV's panel as webOS reports it. On unsupported TVs that report a webOS version below 5, Native uses up to 1080p and Automatic uses up to 60 fps. You can still select a higher resolution or frame rate. Above 4K or 60 fps, Settings warns that it may be more than the TV can decode in time; choose a lower frame rate or resolution if the stream falls behind. Turn off **Hide connection warnings** to be told at the start of a stream too, also about a codec the TV can't play, and while the TV's decoder falls behind. On the TV a stream follows Resolution, Frame rate, Bitrate, Video codec (Automatic, H.264, HEVC or AV1; PyroWave needs a GPU decoder the TV lacks, so a PyroWave chosen on another device streams as Automatic), HDR, Audio (surround plays as 5.1 where the TV's output takes it), Play audio on the PC, Optimise game settings, Mouse mode (Captured for relative mouse look or Desktop pointer for absolute positioning), Mouse speed, Mouse back/forward buttons, Send system keys, Auto-reconnect, Network dropout timeout, PC display (PC display mode, PC render resolution and PC display scaling, under Display & image), the statistics overlay and Interface size. Settings that only the desktop app uses (its windows, decoders, upscaling, other mouse and keyboard options, microphone, other network tuning, updates and Debug) are hidden on the TV.
- **Input:** the remote (arrows, OK, BACK, and Hold OK or a coloured key for options), the Magic Remote's pointer, USB mice, game controllers and USB keyboards. During a stream, the TV's own pointer hides automatically (returning in the Control Center, on-screen keyboard, and launcher); **Mouse mode** defaults to **Captured** (relative movement for games) and can be switched to **Desktop pointer** (absolute). With **Send system keys** on (default), webOS's Back/Esc key and the Windows key (webOS 23 and later) are forwarded to the PC alongside Alt+Tab; turn it off if you prefer short **BACK** on the remote to open the Control Center. A text field (Add a PC, a name, a number in Settings) opens the TV's keyboard when you choose it with OK or the pointer, or when it opens ready to type; **BACK** closes the keyboard and OK on the field opens it again. The arrows pass over a text field without opening it.
- **Controllers:** Settings → Controller works as on the desktop: Controllers (each player, one player or off), Emulated controller, the buttons page with each controller model's mapping and the controller test, dead zones, motion, vibration, Nintendo layout, the buttons that leave the stream, the controller mouse (hold Start), holding Guide or pressing Back for the Control Center. Motion and the touchpad reach the PC, and a game's trigger rumble and light bar colour reach the controller, where the TV's SDL supports them. While a game starts without a controller, the connecting screen says so; when the last one disconnects in a stream, a message says what to do.
- **During a stream:** **Hold BACK** on the remote (or short **BACK** when Send system keys is off), **Start + Back** on a controller, or **Ctrl+Alt+Shift+Tab** on a keyboard opens the Control Center. It offers back to game, the TV's keyboard (it types on the PC; **BACK** closes it), statistics, keyboard shortcuts for the PC (send, add, edit and delete them), reconnect, disconnect (the game keeps running unless **Quit game when I leave** is on for it; Nightjar then asks first, also after the controller's quit combo) and quit game, plus a bitrate slider where the PC changes its bitrate mid-stream, the PC's own commands where it offers them (Apollo, Vibepollo), the controller mouse, Controller settings (leaves the stream for Settings → Controller; the game keeps running) and the Stream Doctor (Picture → Why did my stream stutter?), which can step the bitrate down and back. Its first page also says what is wrong with the stream: a TV that takes no picture or sound, controllers that are off for this stream and, on a PC with the Stream Doctor (Rubylight), what the PC reports, such as no sound, a stopped picture, a missing controller driver or refused input, with **Reconnect** where that helps. On such a PC the Stream Doctor also names the part of the PC that fell behind. A native-API PC adds End session and Quit game, Quick Suspend, Instant Replay clips, its night mode and headphone surround, and the Guests page (let devices join, change what they may do, invite).
- **Language:** **System default** follows the language of the TV's menus where the TV tells Nightjar what it is, and is read again when you come back to Nightjar. If the TV doesn't tell it, has no font with its letters, or Nightjar doesn't have that language, it speaks English; **Settings → Language** picks one by hand. Messages before, during and after a stream follow it too; only the labels of the statistics overlay and the technical details of an error stay English.
- **When a stream fails to start:** the message offers **Test the network**, as on the desktop. It checks whether your network lets a stream's ports out, against Moonlight's test server, and never touches the PC.
- **When the connection drops:** Nightjar goes back into the running game by itself, with up to five attempts within a minute. **Stop reconnecting** or **BACK** ends that once you have pressed no button for a second, or after five seconds, and so does leaving Nightjar. It only resumes the game, and never starts or closes one. A stream that never showed a picture, or that the PC ended, isn't reconnected. **Settings → Streaming → Auto-reconnect** turns it off.
- **When another app takes the TV's video decoder:** Nightjar keeps the stream when the TV refuses its picture, says so and keeps trying to bring the picture back. This hasn't been confirmed on a TV yet: if the picture stays frozen, choose **Reconnect** in the Control Center. On webOS 4.4 the stream ends and offers **Reconnect**.
- **Not on the TV:** the microphone, clipboard, USB forwarding, a DualSense's speaker and waveform haptics, and files: sending them, shared folders and saved clips. The TV has no browser for Nightjar to open either, so its guides, a PC's web UI and other links show their address to open on another device.
- **The TV's own settings:** the remote's settings key opens them at any time, also over a running game. On webOS 26 this also leaves a controller's View button to webOS, which may open LG's Gaming Portal.

## Install with Homebrew Channel (automatic updates)

If your LG TV already has the [webOS Homebrew Channel](https://github.com/webosbrew/webos-homebrew-channel) installed, add Nightjar's repository once to install Nightjar and receive updates directly on the TV:

1. Open **Homebrew Channel** on the TV and go to **Settings → Repositories**.
2. Add the repository URL for your TV:

   **webOS 5 or later** (TVs from 2020)

   ```text
   https://ramazankara.github.io/nightjar/webos/repo.json
   ```

   **webOS 4** (TVs from 2018 and 2019)

   ```text
   https://ramazankara.github.io/nightjar/webos44/repo.json
   ```

3. Return to the main list, pick **Nightjar** (**Nightjar (webOS 4)** from the second address), and choose **Install** (or **Update** whenever a new release ships).

Add only the address for your TV: Homebrew Channel lists every package whatever webOS the TV has. If a webOS 4 TV already has the package for webOS 5, remove the other address and choose **Uninstall** first. Both have the same version number, so Homebrew Channel would not offer to install the right one over it.

Each stable GitHub release automatically publishes an updated repository manifest and SHA-256 checksum to these addresses.

For catalog maintainers, releases containing the webOS 4.4 package also include `com.butterpollo.nightjar.manifest.json`. Its download URL and SHA-256 digest identify the 4.4 package for that exact release.

## Install with webOS Dev Manager

1. **Turn on Developer Mode on the TV:**
   1. Install the **Developer Mode** app from the LG Content Store.
   2. Sign in with an LG developer account.
   3. Turn on **Dev Mode Status** and let the TV restart.
   4. Turn on **Key Server**.
2. **Add the TV to Dev Manager:**
   1. Install [webOS Dev Manager](https://github.com/webosbrew/dev-manager-desktop/releases) on your computer.
   2. Add the TV with its IP address and the passphrase the Developer Mode app shows.
   3. On webOS 26, use Dev Manager **1.99.20 or later**. Older versions cannot install on webOS 11.x, which is the version webOS 26 reports.
3. **Install Nightjar:** in Dev Manager open **Apps**, choose **Install**, and pick the file ending in `_arm.ipk` for webOS 5 or later, or `_arm-webos44.ipk` for webOS 4.
4. Start **Nightjar** from the TV's home screen.

Developer Mode expires after 50 hours unless you extend it in the Developer Mode app. Dev Manager can extend it for you.

## Build the .ipk

On Linux or macOS, with [rustup](https://rustup.rs) and [zig](https://ziglang.org) installed:

```bash
protocol/build-webos.sh
```

- **Output:** `protocol/target/webos/com.butterpollo.nightjar_<version>_arm.ipk`. The version is the Android app's `versionName`.
- **No LG SDK needed:** zig cross-compiles and links for the TV's 32-bit ARM userland. The app opens NDL DirectMedia and libopus from the TV at run time.
- **SDL comes with the app:** the first build downloads webosbrew's [SDL-webOS](https://github.com/webosbrew/SDL-webOS) 2.30.12, the build moonlight-tv ships. The download is checked against a fixed SHA-256 and packaged in `lib/backports/`. LG's own SDL 2.0.14 does not deliver the remote's arrow keys to the app.
- **`NIGHTJAR_WEBOS_SDL=/path/libSDL2-2.0.so.0`** ships another SDL build instead. **`NIGHTJAR_WEBOS_SDL=system`** ships none and uses the TV's SDL.
- **`NIGHTJAR_WEBOS_OPUS=/path/libopus.so.0`** bundles your own libopus instead of using the TV's copy.

## Troubleshooting

Nightjar writes `nightjar.log` (and `nightjar.log.prev` from the run before) to its data folder. It keeps its pairing data and settings there too. **Settings** shows the folder's path at the bottom of the screen.

- **Usual location:** `/media/developer/temp/nightjar/`. Open it in Dev Manager's **Files**. This folder is kept across restarts and reinstalls.
- **Fallback:** if the TV doesn't let the app write there, the log goes to the next writable folder. The log's first lines list the folders it couldn't use.
- **A damaged pairing key:** if `identity.json` can't be read, Nightjar says so at the start and offers **Try again**, **Pair again** and **Close**. **Pair again** gives the TV a new key, so every PC has to be paired once more; the old file stays beside it as `identity.json.old1`.
- **What the log shows:** each stream's start and what failed (the decoder, a PC's answer, saving, a crash). Covers are cached in its `covers/` folder.

- **The app closes right after it starts:** `nightjar.log` has the reason. When the TV gives Nightjar no window, it also asks the TV to show a message naming that file; some TVs may not allow it. On webOS 24 and later, a firmware update can leave Developer Mode's jail without its settings: turn Developer Mode off, restart the TV and turn it on again. If it still closes, send `nightjar.log` and `nightjar.log.prev` with your report.
- **It worked before a webOS update and now hangs:** reinstall the `.ipk`.
- **No PCs appear:** add the PC by its address. Discovery needs mDNS, which some networks block.
- **"The PC answered, but no video arrived":** the PC's firewall must let TCP 48010 and UDP 47998–48000 through.
- **The picture stutters or blocks up:** turn on **Statistics**, then lower Bitrate or Resolution. A wired connection helps most at 4K and 120 fps.
- **The picture lags behind the controls:** **Statistics** splits the delay Nightjar can see into its stages: **PC encode** (the host's capture to send), **Frame transfer** (a frame's first packet to its last), **Nightjar** (its queue and the hand-off to the TV's decoder), **TV buffer** (pictures waiting inside the TV's decoder) and their sum, **Measured delay**; the TV's own decoding and picture processing are not in it. A TV buffer of more than one or two frames, or one that keeps rising, means the TV can't keep up: lower Resolution or Frame rate. A long Frame transfer means the link is slow for the bitrate. The TV's TruMotion (OLED Motion) and noise reduction add delay of their own; the remote's settings key turns them off during a stream.
- **Surround sound shows "Stereo only on this TV":** the TV's NDL output does not report multichannel PCM, so Nightjar asks the PC for stereo.
