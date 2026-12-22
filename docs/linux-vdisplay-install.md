# Installing the Linux virtual display driver

For CachyOS and Arch. The driver is a kernel module that DKMS builds for each installed kernel.

## Install

You need the headers of every kernel you boot, for example:

```sh
sudo pacman -S --needed dkms linux-cachyos-headers linux-cachyos-lts-headers
cd packaging/dkms && makepkg -si
sudo modprobe rubylight_vdisplay
```

`makepkg` runs as an ordinary user, in a checkout of this repository. The module loads by
itself at the next start. Check it:

```sh
dkms status rubylight-vdisplay      # "installed" for each kernel
ls -l /dev/rubylight-vdisplay
```

Whoever sits at the machine may use it. A host that runs without a local session needs the
group:

```sh
sudo usermod -aG rubylight USER     # then log in again
```

Start the desktop after the module, or restart once. Some compositors add a graphics card that
appears while they run and others do not.

Options are explained in `/etc/modprobe.d/rubylight-vdisplay.conf`. The one that matters if the
compositor and the encoder use different GPUs is `linear_only=1`.

## Secure Boot

The kernels of Arch and CachyOS load a module that is not signed by a key they know, and mark
themselves tainted. Nothing to do.

A kernel that enforces signatures (`CONFIG_MODULE_SIG_FORCE`, `module.sig_enforce=1` or
lockdown) refuses it. `modprobe` then says "Key was rejected by service". DKMS signs
modules with its own key, which must be enrolled once. This needs a boot chain with shim:

```sh
sudo mokutil --import /var/lib/dkms/mok.pub   # choose a password
sudo mokutil --trust-mok                      # let the kernel trust such keys for modules
```

Restart, choose "Enroll MOK" in the blue screen and enter the password. A key made with
`sbctl` lets the firmware start a kernel; it does not make the kernel accept a module.

This was not tried here: the test machine has no Secure Boot.

## Update

`pacman -U` or `makepkg -si` with the new version builds it for all kernels. The running
module stays until a restart, or until `modprobe -r rubylight_vdisplay && modprobe
rubylight_vdisplay` when no compositor has the device open.

DKMS rebuilds the module when a kernel is updated. If a build fails, that kernel
starts without virtual displays and with everything else. The log is
`/var/lib/dkms/rubylight-vdisplay/1.0.0/build/make.log`.

## Remove

```sh
sudo pacman -R rubylight-vdisplay-dkms
```

This unloads the module if nothing uses it; otherwise it is gone after a restart. The group
`rubylight` stays, as pacman never deletes groups: `sudo groupdel rubylight`.

## If something goes wrong

**The desktop does not start, or shows on a monitor that is not there.** Start without the
module: in the boot menu press `e` and add to the kernel's command line

```
module_blacklist=rubylight_vdisplay
```

This works for one start. To keep it away, remove the package, or put `blacklist
rubylight_vdisplay` in a file in `/etc/modprobe.d`.

**A virtual monitor stays after a stream.** It goes when the host's process ends, or up to ten
minutes later if the host asked for a grace period. This lists them:

```sh
grep -l '^connected' /sys/class/drm/card*-Virtual-*/status
```

Stopping the host removes them. To remove all of them at once, without the module's help
(compositors lose the whole device):

```sh
echo rubylight-vdisplay | sudo tee /sys/bus/platform/drivers/rubylight-vdisplay/unbind
```

`bind` in the same place, or loading the module again, brings the device back.

**`modprobe -r` says the module is in use.** A compositor has the device open. The `unbind`
above works all the same; then log out.

**Reporting a problem.** Send `dkms status`, `uname -r`, and
`journalctl -k -b | grep -i -e rubylight -e drm`.
