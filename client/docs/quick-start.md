# Quick start

[Nightjar docs](index.md) › [Get started](index.md#get-started)

Start with both devices on the same local network. Connect the PC by Ethernet if possible. After a successful local stream, follow [Play away from home](remote-setup.md).

- **On the PC**, use a Moonlight-compatible host such as [Sunshine](https://github.com/LizardByte/Sunshine), [Apollo](https://github.com/ClassicOldSong/Apollo), [Vibepollo](https://github.com/Nonary/Vibepollo) or [Rubylight](https://github.com/RamazanKara/Rubylight).
- **On the device you play from**, check [Nightjar's requirements](../README.md#requirements). There are builds for Android, iPhone, iPad, Windows, Linux, macOS and [supported TVs](index.md#get-started).

## Five steps to your first stream

1. **Prepare the PC.** Start the host, open its web UI and check that the game is in its app list.
2. **Install Nightjar.** Choose the [package for your device](../README.md#install). On macOS, drag Nightjar to Applications and [allow it to open](../protocol/desktop/README.md#install). See the [Steam Deck guide](steam-deck.md) for Game Mode and Flatpak.
3. **Find the PC.** Select the PC in Nightjar. If it is missing, choose **Add PC** and enter its local IP address or host name. Use the address of the PC running the host. The address `127.0.0.1` always refers to the device you are using.
4. **Pair.** Enter Nightjar’s PIN in the host’s pairing page on the PC. With Rubylight, you can also use **Add PC → Scan QR code** on Android, iPhone and iPad or **Paste link** on desktop. The code and link are under **Devices → Pair a device** in Rubylight’s console. Check [pairing and permissions](pairing.md) for other methods.
5. **Play.** Select a game on Home or in the PC library. If the host offers **Desktop**, try it first to check the picture, sound and input. For a refused launch, check that the host allows your device to list, view and launch apps and use the controls you need.

Start with the recommended settings. If the picture stutters, try 1080p at 60 fps with HDR off and check the [performance overlay](video-and-latency.md#performance-overlay). Raise one setting at a time. If a change seems to have no effect, check [which value the stream uses](settings.md#which-value-a-stream-uses).

The pairing guide shown on first launch can be skipped and reopened from **Pairing help** on the empty PC list. The **?** button opens the built-in help, which works offline.

## Use a lower bitrate on Wi-Fi

Keep the wired bitrate in your main settings or active profile. Under **Settings → Profiles**, create a profile with just a lower **Bitrate**. Turn on **Choose by network** on Android or **Choose automatically** on desktop and assign it to **Other Wi-Fi**. If you have saved home networks, assign it to **Home Wi-Fi** too.

Nightjar picks a profile when you start a stream. Ethernet uses the active profile or main settings. Metered Wi-Fi follows the mobile rule on both clients, as does metered Ethernet on desktop. If the bitrate stays the same, check for a [display, PC or game override](settings.md#which-value-a-stream-uses).

## Your PC library

Select a PC to open its library, pair it or wake it. Use the options button or long-press for **PC settings…**. [Home](console.md#home) gathers games from paired PCs. A running game appears first in its PC's library. See [app navigation](controls.md#app-navigation) for shortcuts.

[Games and Work](console.md#games-and-work) appear together when a Rubylight 8.0+ PC offers Workstation Mode. Nightjar remembers your selection for each PC and waits for you to start a session. On Windows, **Desktop** under **Games** still streams the existing local session.

## During a stream

Open the **Control Center** without leaving your game.

| Client | Touch, keyboard or remote | Controller |
| --- | --- | --- |
| Android | **Back** (or the back gesture), or **Ctrl+Alt+Shift+Tab** | **Start+Back+LB+RB**, or hold **Guide** for a second |
| Windows and Linux | **Ctrl+Alt+Shift+Tab** | **Start+Back**, or hold **Guide** for a second |
| macOS | **Control+Option+Shift+Tab** | **Start+Back**, or hold **Guide** for a second |
| [Apple TV](tvos.md) | Press **Play/Pause** on the remote. | See [Apple TV controls](tvos.md#controls). |
| [LG webOS](webos.md) | Hold **BACK** on the remote. | **Start+Back** |

On Android and desktop, **Quick**, **Picture**, **Audio** and **Controls & PC** show the actions available to this device. Choose **Picture** to adjust bitrate where supported. See [the Control Center](controls.md#the-control-center) for every action.

- **Disconnect** ends this connection. The game stays open unless the host is set to close it when the last device leaves. Select the same game to resume.
- **Reconnect stream** (desktop **Reconnect**) restarts the connection to the running game.
- **Quit game** asks the host to close the game. Save progress first. The host must allow it and Nightjar asks you to confirm.

Hosts such as Apollo, Vibepollo and Rubylight also accept clipboard text and commands configured on the host, both from the Control Center. A PC whose host supports sharing adds clipboard sync, images, files, shared folders and USB devices; see [sharing](sharing.md).

## Next

- Choose [presets and per-PC profiles](settings.md).
- Set up your [controls](controls.md).
- If pairing or the stream fails, start with [troubleshooting](TROUBLESHOOTING.md).
