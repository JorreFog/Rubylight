# What the Linux host expects of its package

| Matter | What |
|---|---|
| Configuration and data | Settings in `$XDG_CONFIG_HOME/rubylight` (`~/.config/rubylight`; the unit passes it as `--config-dir`), shared data in `$XDG_DATA_HOME/rubylight` (`~/.local/share/rubylight`) |
| Console files | `assets/web` beside the program, else `/usr/share/rubylight/assets/web` |
| Service | A systemd user unit. The host ends with 75 to be started again, which `Restart=on-failure` does |
| Realtime threads | rtkit, or `LimitRTPRIO` in the unit |
| Devices (udev, `uaccess`) | `/dev/uinput`, `/dev/uhid`, `/dev/input/event*`, `/dev/rubylight-vdisplay` |
| Modules | `uinput`, `uhid`; `vhci_hcd` for USB forwarding |
| KDE | `rubylight-host.desktop` in `/usr/share/applications`, whose `Exec=` is the real path of the program (`/usr/bin/butterpollo`): older versions of KWin read there which protocols it may use |
| Needed at build time | `libpipewire-0.3` 0.3.65 or newer, FFmpeg, libx264, Wayland, `vulkan-headers` |
| Loaded at run time, each optional | `libxkbcommon.so.0`, `libopus.so.0`, `libgbm.so.1`, `libva` with the GPU's driver, NVIDIA's `libnvidia-encode` and NVML |
| Programs it calls when present | `kscreen-doctor` (KWin older than its output protocol 18), `iw`, `usbip`, `xdg-open` |
| Rights | `CAP_NET_ADMIN` only for Wi-Fi power saving and Wake-on-LAN settings; the host works without |
| Tray on GNOME | The AppIndicator extension |
| Ports | TCP 47984, 47989, 47990, 48010; UDP 47998-48010 |
