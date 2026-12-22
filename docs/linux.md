# Rubylight on CachyOS and Arch Linux

What works is in [PARITY.md](../PARITY.md), what was tested where in [TESTING.md](../TESTING.md).

What does not work yet, and what nobody has tried: [known issues](linux-known-issues.md).

## What you need

- CachyOS or Arch Linux, x86-64, with PipeWire (and `pipewire-pulse`).
- A desktop: sway, Hyprland or another wlroots compositor, KDE Plasma, or X11. A Wayland desktop
  that offers neither `ext-image-copy-capture-v1` nor `wlr-screencopy` can only be streamed through a
  Rubylight virtual display, whose pictures come from the kernel module instead.
- For hardware encoding a GPU with VA-API (AMD, Intel) or NVENC (NVIDIA). Without one, choose
  **Software** as the encoder in the console: Automatic never falls back to the CPU by itself.

## Build and install the packages

```sh
git clone --recurse-submodules https://github.com/RamazanKara/Rubylight
cd Rubylight/packaging/arch
./build.sh            # runs makepkg; needs base-devel
sudo pacman -U work/rubylight-*.pkg.tar.zst
```

The virtual display is its own package, because it is a kernel module:
see [linux-vdisplay.md](linux-vdisplay.md).

To build without a package:

```sh
sudo pacman -S --needed rust clang cmake nasm nodejs npm pkgconf ffmpeg x264 opus libpipewire libpulse libva libxkbcommon mesa wayland wayland-protocols
cargo build --release -p butterpollo
(cd rust/web && npm ci && npm run build)
./target/release/butterpollo
```

## First start

Run the host as your own user, never with `sudo`:

```sh
systemctl --user enable --now rubylight
```

Open <https://localhost:47990>, accept the host's own certificate, choose a console password, and
pair your device as with upstream. Settings and pairings live in `~/.config/rubylight`.

The service starts with your graphical session. Under sway and Hyprland, which start no systemd
session by themselves, put this in the compositor's configuration:

```
exec systemctl --user import-environment WAYLAND_DISPLAY SWAYSOCK HYPRLAND_INSTANCE_SIGNATURE XDG_CURRENT_DESKTOP DISPLAY && systemctl --user restart rubylight
```

### Permissions

| For | Needed | Set up by |
| --- | --- | --- |
| Keyboard, mouse, touch, pen, controllers | `/dev/uinput`, `/dev/uhid` | the package's udev rule, for the user at the seat |
| Virtual displays | `/dev/rubylight-vdisplay` | the module package's udev rule |
| Real-time media threads | rtkit or a `memlock`/`rtprio` limit | rtkit, installed with PipeWire |

The rules give access to the person signed in at the machine. A host started without a seat (over
SSH, with lingering) needs a group rule of your own.

### Firewall

CachyOS turns on `ufw`. Open upstream's ports:

```sh
sudo ufw allow 47984,47989,47990,48010/tcp
sudo ufw allow 47998:48000,48002/udp
```

47990 is the console; leave it out unless other devices should reach it.

## First test on a PC with a graphics card

No graphics card was available during development, so do this first, in this order, and stop at the first step that fails.
[Known issues](linux-known-issues.md) says what each failure probably means.

1. **Without the kernel module.** Install only `rubylight`, stream your real monitor at 1080p60 SDR, H.264, `encoder = auto`.
   `journalctl --user -u rubylight -b | grep -E 'video encoder opened|capturing through|refus'` must show an NVENC encoder on an
   NVIDIA card (a processor's own GPU is never preferred to a graphics card) and `gpu_buffers=true`.
   `nvidia-smi dmon -s u` shows the `enc` column at work.
2. **Look at the picture**: right colours, no shifted rows, no tearing while a game keeps the card busy.
3. **Sound and input**: keyboard, mouse, one controller.
4. **HEVC and AV1**, then 1440p or 4K at 120.
5. **A virtual display.** On KDE Plasma it is KWin's own and needs no module. On sway or Hyprland install
   `rubylight-vdisplay-dkms`, and keep [the way back](linux-vdisplay-install.md) at hand: boot with
   `module_blacklist=rubylight_vdisplay` if the desktop does not come up.
6. **HDR** only on sway or Hyprland with the module; KDE's and GNOME's captures have 8 bits.
7. Compare with Sunshine, or with Vibepollo's Linux beta, on the same PC: `tests/linux/bench.py`, see
   [BENCHMARKS.md](../BENCHMARKS.md).

### What to send back when a step fails

The number of the step, what you saw, and this file. Look through it first: it can name your devices and addresses.

```sh
{ uname -r; echo "$XDG_CURRENT_DESKTOP $XDG_SESSION_TYPE"; nvidia-smi; pacman -Q rubylight ffmpeg pipewire
  journalctl --user -u rubylight -b --no-pager | tail -2000
  journalctl -k -b --no-pager | grep -iE 'rubylight|nvidia|drm'; } > ~/rubylight-report.txt 2>&1
```

### Latency

- Leave **virtual display refresh** at its default of four times the stream's rate: a game's picture waits for the desktop's next
  refresh before it can be captured. At 60 fps this saved 9 ms here.
- Limit the game to the stream's rate, or let the card have some room: an overloaded card delays capture and encoding.
- Rate changes under a tenth are ignored with GPU encoders, because their FFmpeg interface answers each with a keyframe.
- With NVENC the stream preset **Lowest latency** encodes in one pass and splits HEVC and AV1 over the card's encoders: 0.8 ms
  instead of 1.5 for HEVC at 1080p in one test, but pictures come out up to a third larger than their share of the
  bitrate. Split encoding alone costs quality at low bitrates.


### Frame limit

While a device streams, Vulkan games, and Windows games through Proton or Wine, are limited to the
refresh rate of the device's display, whoever started them: the host, a Steam that runs already,
another launcher or you. The host measures that rate from the reports a Nightjar device sends while it
streams, about 30 s of them, and keeps it with the paired device: an Odin 2 Portal says 120.00 Hz and
runs at 119.7 to 119.85.
Until a device was measured, and for clients without these reports, the limit is the stream's rate.
Once it is measured, the host also moves the limit by up to 0.7 % all the time, so that pictures are
ready about 3 ms before the device's screen takes them.

The limit is Rubylight's own Vulkan layer. The Vulkan loader puts it into every Vulkan program, where
it does nothing while nothing streams. Desktops, browsers and programs built on one, GTK 4 programs,
video players and OBS are never limited; another program that draws with Vulkan is taken for a game.
`DISABLE_RUBYLIGHT_LIMITER=1` in a program's environment keeps the layer out of it.
It does nothing in OpenGL games, nor in games of a Flatpak (that of Steam too), which cannot see it:
limit those in their own settings. 32-bit Linux games need the layer's 32-bit build as well.
**Phase lock** set to off turns only this off.
**Limit every stream** (`frame_limiter_enable`) set to off turns the limit off.

A Steam that the host started keeps running when the game or the host ends. It takes several seconds
to start, and after each start it may test every Proton version it has for a minute or two, also while
the game runs. It also keeps the environment of the stream it was started in: launch options that use
`SUNSHINE_CLIENT_WIDTH` and the like see that stream's values until
Steam is restarted.

While a game is suspended, other programs that play on the host's sound device can go silent too:
PipeWire waits for every program that plays there.

## Remove

```sh
systemctl --user disable --now rubylight
sudo pacman -Rs rubylight                 # and rubylight-vdisplay-dkms if installed
```

This leaves `~/.config/rubylight`. Delete it to forget settings, pairings and certificates.

## Recover

**The desktop's layout stayed changed after a crash.** The host writes down the layout before it
changes it, and puts it back at its next start: `systemctl --user restart rubylight`. By hand, use
your desktop's display settings, `kscreen-doctor`, or `swaymsg output ... enable`.

**A virtual display stayed.** Displays belong to the process that made them and go away with it, at
the latest after the grace period. `sudo modprobe -r rubylight_vdisplay` removes them all; it is
refused while a compositor holds the device, so sign out first if it says that the module is in use.

**The machine shows no picture after the module was installed.** Boot with
`module_blacklist=rubylight_vdisplay` on the kernel's command line, then remove the package.

**No picture, or an encoder error.** `journalctl --user -u rubylight -b` has the reason in words. The
console's Logs page shows the same.
