# Known issues of the Linux host

[Rubylight on CachyOS and Arch Linux](linux.md) · [Parity with Windows](../PARITY.md) · [Test ledger](../TESTING.md)

In the order they should be looked at. "Seen" happened in a test here; "expected" follows from the source; "unknown" could not be tried, mostly for want of the hardware.

## 1. One graphics card only (unknown)

GPU encoding has run on one PC: CachyOS, KDE Plasma (KWin 6.8.4), a GeForce RTX 4080 SUPER with driver 620.85.02, H.264, HEVC and AV1
through NVENC, pictures passed as DMA-BUFs ([BENCHMARKS.md](../BENCHMARKS.md#on-a-pc-with-a-graphics-card)). VA-API on AMD and Intel, Vulkan
encoding, other NVIDIA cards and drivers, and the iGPU-to-graphics-card route have never run on hardware.

To check: set `encoder = auto`, stream a game, and look in the log for `video encoder opened` (the encoder, `gpu_buffers=true`) and
`capturing through the compositor` (`route`). [TESTING.md](../TESTING.md#two-gpus-the-game-on-one-the-encoder-on-the-other) has the steps for two GPUs.

## 2. Sound and the mouse wheel did not arrive in the guest's stream (seen)

On 22 December a stream of the driver's display delivered picture and most input for the first time: sway in the emulated CachyOS guest, 640x360, software H.264, 154 pictures decoded without a failure. Two checks of that run failed, and neither is explained:

- the sound arrived but was silent (`AUDIO_SIGNAL rms=0.000000`). The same tone is heard in the container's tests, on sway and on Mutter;
- `wev` saw no wheel event, neither vertical nor sideways, although the client sent both. In their place it saw the pointer move by 2 and 22. Pointer motion, three buttons, keys with Shift and touch did reach it.

The rate there, 3.5 pictures a second, is that of an emulated processor and says nothing about a PC. The run also counts as failed for its uneven rate. The encoder was still restarted twice after 2 s without a picture.

To reproduce: `tests/linux/guest/pack.sh` as its header says, then `RVD_CPU=Nehalem kernel/ci/run-guest.sh -t 900 -m 2560 -s OUT -o RESULTS -- env DESK=sway MODE=640x360x15 PICTURE=8 SECONDS_=45 bash /mnt/share/stream.sh`. It needs an otherwise idle machine and takes about four minutes.

**The virtual display driver's own issues** are in [its test ledger](linux-vdisplay-testing.md#known-issues). The one that matters
most on KDE: KWin copies every picture for our driver's displays through the CPU, in 8 bits and without HDR (read in its source), so on KDE the
host uses KWin's own virtual display instead. There is no virtual display with HDR and without copies on an unmodified KWin.

## 3. KWin's own virtual display was slow in the emulated guest (seen)

On the PC above it is the display of every measured stream, 1920x1080 and 2560x1440 at 120 fps, with the monitors on or switched off. In the
guest the one stream tried failed: KWin needed more than 10 s for the display. The host now waits 20 s; the guest's run was not repeated.

**A stream of it was black once (seen)**, at the first start of a game on that PC. It did not come back in the later runs; the cause is unknown.

**Sound had at least one short gap in a 30-minute stream (seen).** On a PC full of other work; no packet was lost. Short streams on a quiet
one were whole. To reproduce: `bench.py --seconds 1830`, `tone_continuous` in its answer; `BUTTERPOLLO_TEST_AUDIO_RAW` keeps the sound to find
the gaps in.

## 4. KDE and GNOME capture has 8 bits and no HDR (expected)

Both desktops' screen casts give 8 bits per colour. An HDR stream from them carries SDR pictures. KWin's virtual display has no HDR at all. HDR pictures can come only from the driver's display on a wlroots desktop, and that has not been tried.

## 5. Torn or old pictures on GNOME with NVIDIA (unknown)

The host waits for the fence in a DMA-BUF before it reads the picture (`rust/linux/screencast/src/stream.rs`, `wait_drawn`). NVIDIA's driver may attach none. KWin finishes drawing first in that case; whether Mutter does is not known. The cure is `SPA_META_SyncTimeline`, which the host does not negotiate yet.

To check: GNOME on an NVIDIA card, a fast-moving picture, `encoder = auto`; look for torn or repeated pictures.

## 6. A screen cast that stops is noticed after 500 ms (expected)

When the source of a cast goes away, the host opens the capture again after half a second. It is new and was not tested by taking a display away. A desktop that pauses its cast for longer on purpose would make the host open it again each time.

KWin also says `closed` on its Wayland connection; the host does not read that after the start (`rust/linux/screencast/src/kwin.rs`) and relies on PipeWire alone.

To check: stream a display on KDE or GNOME and unplug it; the log must show `the screen cast ended`.

## 7. The portal route has never shared a screen (seen)

On desktops that are neither KDE, GNOME nor wlroots the host asks the screen-sharing portal. Here only `xdg-desktop-portal-wlr` was available, and it refused for want of GPU buffers: `the desktop's screen-sharing portal failed`. The kept permission (`$XDG_DATA_HOME/rubylight/screen-sharing`) is therefore untested too.

To reproduce: headless sway with the pixman renderer, both portal programs, and `cast portal HEADLESS-1` (the example of `rust/linux/screencast`).

## 8. An unlimited game costs GPU time on KDE (expected)

The host takes KWin's pictures as they are drawn, up to 1000 a second, so that none waits for a slower clock. A game without a frame limit makes KWin draw the cast as often as the game draws. The host limits the Vulkan games it starts on a virtual display (see [linux.md](linux.md#frame-limit)); limit others in their own settings or with gamescope.

## 9. Missing on Linux for now

- The on-screen keyboard does not open for text fields: the log says `text field focus is not available on this desktop`.
- No frame limiter from outside a game that runs already, no PyroWave, no packed 4:4:4, no capture of a single window.
- GNOME: no clipboard, and virtual displays need the driver, which has not been tried there.
- Some of the console's texts, mostly on the Workstations and Repair pages, still speak of Windows.
- After a disconnect from Desktop the virtual speakers stay for a program that plays silence too: PipeWire tells that it plays, not how loud.
- A game below the stream's rate does not get the bitrate it leaves unused, and `capture_gpu_priority` has no effect.
- Text the keyboard layout lacks is typed through Ctrl+Shift+U, which many programs ignore.

## 10. Two input tests fail in the emulated guest (seen)

`dualsense_audio_out_wakes_worker_outside_poll_interval` and `deferred_synthetic_modifier_tap_flushes_before_subsequent_keypress_and_click` fail there and pass outside it. Timing is the likely cause; it was not analysed.

To reproduce: run the test program of `rubylight-linux-io` in the guest with the filter `input::`.

## 11. 45 of the host's own tests fail on Linux (seen)

Of the 1,687 library tests of `rust/host/stream`, 1,562 pass in the ordinary run and 37 fail; 44 of `process::` pass in a sandbox and 8 fail; those of
`lossless` and one of `dsu` never end. Most stand for what only Windows has: junctions and reparse points, UNC paths, user
impersonation, the NVIDIA component's folders, the updater's setup program. Not read yet: `session_control::tests::teardown_and_journal`
and the adoption tests of `game_settings`. `another_start_ends_the_join_the_device_waits_for` fails in some further runs.

To reproduce: `cargo test -p butterpollo-stream --lib -- --skip lossless --skip process:: --skip dsu::`.

## 12. Nightjar crashed once at its start (seen)

On 22 December at 04:41, before pairing: SDL 3's PipeWire output, which Nightjar bundles, used a buffer that was not there
(`PIPEWIRE_PlayDevice`, `SDL_pipewire.c:964`). It is not the host's code. If it comes back, start Nightjar with
`SDL_AUDIODRIVER=pulseaudio`; that has not been tried.

## 13. Some words are still about Windows

Log lines and a few warnings name Windows or WASAPI, for example `Windows dropped 0.5-1 s of captured sound` and `WASAPI audio capture started`.
