# Test ledger

Environment for everything below unless a row says otherwise: Ubuntu 24.04 container, 4 vCPU Xeon
2.1 GHz shared with other builds, no GPU, no DRM device, no KVM. Kernel tests run linux-cachyos in QEMU with software CPU emulation (TCG).

## On a PC: CachyOS, KDE Plasma, GeForce RTX 4080 SUPER

22 December 2026, on Rubylight 8.0.2 with the Linux host merged in, unless a row says "before the merge".

| Test | Outcome |
| --- | --- |
| `butterpollo-media-policy`, `-session`, `-input-policy`, `-config` | passed: 1797, 1515, 315 and 93 |
| `rubylight-linux-io`, `-graphics`, `-encode`, `-limiter` | passed: 292, 179, 10 and 4 |
| `-display`, `-desktop`, `-screencast`, `-vdisplay`, `-wlcapture`, `-convert` | passed |
| `butterpollo-stream`, without `lossless`, `process::` and `dsu` | 1562 passed, 37 failed ([known issues](docs/linux-known-issues.md)) |
| Windows: `cargo clippy --target x86_64-pc-windows-gnu --all-targets -- -D warnings` for `butterpollo-stream` and `butterpollo-web`, from Linux | passed, as on `main`. **Nothing was linked or run on Windows** |
| `python3 tools/dev.py check --local` | passed: format, clippy and tests of the crates that build on Linux, web console, tool tests, generated documents, code map, architecture. Its Windows part does not run on Linux |
| Streams to an Odin 2 Portal and an AYN Thor, HEVC 1080p120 | passed, no packet lost ([BENCHMARKS.md](BENCHMARKS.md#on-a-pc-with-a-graphics-card)) |
| H.264, HEVC and AV1 at several bitrates, before the merge | passed |
| Monitors off for a stream and back after it: normal stop, lost client, killed host; before the merge | passed on KWin |
| Boltgun 2 through Steam and Proton with the monitors off, before the merge | passed: 119.9 fps at a limit of 119.92, sound arrived, saves unchanged, monitors back |
| Frame limit changed 27,600 times in 60 s under a running game | passed: 119.5 fps, no crash |
| HDR, controllers beyond Boltgun 2, play of more than some minutes, other GPUs, other desktops | **not run** |

## In the container: upstream baseline (unmodified `d2541088`, Linux)

| Command | Outcome |
| --- | --- |
| `cargo test -p butterpollo-config -p butterpollo-crypto -p butterpollo-input-policy` | passed: 32 + 92 + 311 (crate order as built) |
| `cargo test -p butterpollo-media-policy` | passed: 1699, 4 ignored by upstream |
| `cargo test -p butterpollo-session` | passed: 1483, 1 ignored by upstream |
| `rust/web`: `npm ci && npm run build` | passed |
| `rust/web`: `node --test *.test.mjs` | passed: 842 of 842 |

## Integration rig

| Command | Outcome |
| --- | --- |
| `tests/linux/check-session.sh` (headless sway, PipeWire null sink) | passed: picture moves, 440 Hz tone measured |

## Virtual display crate (userspace fake, no kernel module)

| Command | Outcome |
| --- | --- |
| `cargo test -p rubylight-linux-vdisplay` | passed: 8 unit tests, 1 doc test. Simulated: the fake backend stands in for the driver |

## Capture, conversion and encoding crates

| Command | Outcome |
| --- | --- |
| `cargo test -p rubylight-linux-convert` | passed: 6 (portable, AVX2 and AVX-512 agree bit for bit), 2 measurements ignored |
| `cargo test -p rubylight-linux-wlcapture` | passed: 4 |
| `examples/probe.rs` with `tests/linux/motion.c`, 1080p60, sway 1.9 (wlr-screencopy) | passed: 0 repeated, 0 missed, pictures arrive 1.8 ms after the compositor's time |
| the same with Arch's sway (ext-image-copy-capture-v1) | passed: 0 repeated, 0 missed, 1.8 ms |
| `cargo test -p rubylight-linux-encode` | passed: 8 (AC3 and E-AC3 round trips). Decoded with FFmpeg: H.264 (slices, 10 bit, 4:4:4), HEVC and AV1 with HDR10 |
| `cargo test -p rubylight-linux-graphics --lib` | passed: 157, 3 ignored (hardware). Mostly upstream's own tests of the reused modules; new ones for timers, telemetry, images, windows, journal locks |
| `cargo test -p rubylight-linux-desktop --lib` | passed: 3 (recorded sway and Hyprland answers; the KWin script has not run in KWin yet) |
| capture into GPU buffers; VA-API, NVENC, Vulkan and Quick Sync encoding | not run: no GPU |

Again at 04:16 on the merged branch: `rubylight-linux-encode` passed 10, 2 ignored; `-wlcapture` passed 7. The conversion
shader for NVENC and Vulkan gives the exact codes on FFmpeg 6.1 and 9.1 with a software Vulkan driver (lavapipe), without a
message from Khronos' validation layer. **Not run:** NVENC, CUDA, and importing a real GPU's buffer.

Valgrind over the encode crate's test program (04:54 to 04:59; sound, lost picture, panic, slices, refused settings, bitrate
change; stopped before the last test had ended, so no leak summary for it): no invalid access and no uninitialised value from our code. x265
itself reads 8 bytes past its own buffers in its vector code, and x264 reports values that this one test leaves unwritten on
purpose (it draws every third sample).

## Hosts compared, and Nightjar

[BENCHMARKS.md](BENCHMARKS.md) has the numbers. Nightjar 8.0.1 (unmodified, software decoder) showed 59.9 to 60.1 new pictures
a second in the last six complete streams with vsync off. **One further start of Nightjar crashed** (04:41): its bundled SDL 3 used a missing
PipeWire buffer in `PIPEWIRE_PlayDevice` (`SDL_pipewire.c:964`) before it had paired. The fault is in the client's library, not
in the host. Seen once; not reproduced on purpose.

## Console and browser streaming

| Command | Outcome |
| --- | --- |
| `console.cjs`: every console page in Chromium, desktop and phone size, with the Linux wording | passed: 28 of 28 pages |
| `webrtc.cjs`: Chromium signs in, picks H.264 at 720p, starts the desktop | passed: moving picture and sound, no packet lost. 40 fps with the PC full of other builds; rate to be repeated |
| Browser keyboard and mouse reaching a window | not run |

## The last build, 05:29 to 05:31 UTC

Optimised build of the merged branch, software encoder, headless sway in the container.

| Test | Outcome |
| --- | --- |
| `bench.py` 720p60, one round | passed: picture age 11.7 ms median, 14.1 ms at 99 % (Sunshine 22.6 / 28.2), 60.2 new pictures a second, sound whole |
| `nightjar.py` 1280x720x60, 12 s | passed: 662 pictures (55 a second) shown by the unmodified Nightjar |
| `webrtc.cjs`, Chromium, 720p H.264 | passed: 56 fps, nothing lost, moving picture and sound |
| Library tests after the last formatting, 05:33 | passed: `butterpollo-media-policy` 1,699, `rubylight-linux-graphics` 177, `-encode` 10, `-wlcapture` 7; 10 ignored |
| `clients.py`: pause, resume, vanish, offline, second device, end, launch again | passed: 12 of 12 steps, descriptors 44 before and after |

## A 30-minute stream

04:48:03 to 05:18:33 UTC, `bench.py --seconds 1830`, 1280x720 at 60 fps, H.264 in software, 10 Mbps, 240 Hz headless sway, over loopback, while
the machine also ran virtual machines and builds (load 4 to 15).

| | |
| --- | --- |
| Pictures | 110,169 decoded, none failed; 59.98 new ones a second; 37 of the source's pictures left out |
| Picture age | median 13.2 ms, 99 % 27.7, worst 121; first third 13.5, last third 12.8: no drift |
| Time between pictures | 99 % 21.5 ms, longest 69; two over 50 ms |
| Host memory | 171 MB after the first minute, 171 MB at the end; 54 threads and 61 descriptors throughout |
| **Sound** | **failed**: all 365,911 packets came (30.5 minutes of sound), but the tone was not whole: at least one block was almost silent. The client reports only the worst block, so neither the number of gaps nor who caused them (host, test tone or load) is known |

## The host's own tests on Linux

`cargo test --release -p butterpollo-stream --lib` (1,641 tests), 05:21 to 05:25 UTC, for the first time on Linux: **1,561 passed, 63 failed,
14 ignored by upstream, 3 had not ended after four minutes** (`dsu::tests::oversized_datagram_is_classified_as_datagram_lost_and_keeps_serving` and two of
`lossless::tests`). Five tests that run PowerShell are for Windows only.

- 17 failures were **one real fault**: a game's own settings files were refused, as every path had to start with a drive letter.
  Fixed afterwards, with a test (`butterpollo-session`: 1,483 passed, 1 ignored). The redirection of a program's output to nowhere created a file `NUL`; fixed as well.
- Read and understood as the tests' own Windows paths, commands or devices: about ten (a `C:\ProgramData` folder, `cmd` syntax, a captured
  window). **The others were not looked into.**

<details><summary>The 63</summary>

- `display_session::tests::scale_turn::a_closed_configured_window_refuses_the_stream_with_the_reason`
- `dvr_store::tests::the_folder_and_quota_come_from_the_settings`
- `game_files::tests::a_managed_file_that_is_also_a_swapped_settings_file_fails_the_launch_unwritten`
- `game_files::tests::same_file_rejects_unc_paths_without_network_resolution`
- `game_files::tests::saving_refuses_a_managed_file_that_is_also_a_swapped_settings_file`
- `game_settings::tests::a_cancelled_launch_saves_no_copy_for_the_device`
- `game_settings::tests::a_console_put_back_waits_for_an_adoption_in_flight`
- `game_settings::tests::a_game_moved_to_another_device_saves_its_settings_for_the_device_now_playing`
- `game_settings::tests::a_game_settings_swap_is_not_adopted_for_a_reused_process_id`
- `game_settings::tests::a_game_settings_orphan_can_be_put_back_from_the_console_while_it_runs`
- `game_settings::tests::a_game_settings_swap_left_by_a_crash_is_adopted_while_its_game_runs`
- `game_settings::tests::a_game_that_outlives_its_app_keeps_the_files_until_it_closes`
- `game_settings::tests::a_game_settings_swap_whose_game_died_is_put_back_not_adopted`
- `game_settings::tests::a_launch_swaps_the_devices_copy_in_and_the_app_stopping_puts_the_pcs_back`
- `game_settings::tests::a_launch_without_a_device_or_files_swaps_nothing_and_a_missing_file_fails_it`
- `game_settings::tests::a_swap_stuck_on_a_process_is_put_back_from_the_console`
- `game_settings::tests::a_swap_that_never_saw_its_game_warns_in_the_console`
- `game_settings::tests::adopt_filters_out_dead_and_reused_pids_from_adopted_app`
- `game_settings::tests::an_adoption_is_published_whole_so_a_stop_cannot_half_record_it`
- `game_settings::tests::console_release_after_stop_took_adopted_app_does_not_warn_on_swap_drop`
- `game_settings::tests::launching_treats_adopted_swaps_as_active`
- `game_settings::tests::what_a_crash_left_is_put_back_by_the_retry`
- `mic::tests::a_host_that_cannot_find_its_executable_fails_loudly`
- `mic::tests::oversized_datagram_is_classified_as_datagram_lost_in_microphone_loop`
- `network::ipv6::tests::ipv6_soap_round_trip_renews_and_deletes_only_returned_ids`
- `network::pcp_pinholes::tests::ipv6_firewall_tracks_guest_mappings_clears_on_total_failure_and_stale_local`
- `nucleus::registry::tests::game_folder_probes_always_run_under_user_impersonation_and_refuse_when_unavailable`
- `nucleus::registry::tests::hsc22_tests::own_status_cache_hit_within_ttl_skips_user_impersonation_probes`
- `nvhttp::launch_steps::launch_mode_rate_tests::sdl_gamepad_launch_uses_host_decision_even_if_the_client_requests_the_opposite`
- `nvidia_component::tests::a_checked_component_holds_its_folders_in_place`
- `nvidia_component::tests::a_component_behind_a_link_is_refused`
- `nvidia_component::tests::a_component_folder_that_is_a_link_is_never_cleared`
- `nvidia_component::tests::a_folder_still_in_use_is_passed_over`
- `nvidia_component::tests::a_held_folder_cannot_be_renamed_away`
- `nvidia_component::tests::a_link_above_the_data_root_is_refused`
- `playnite::tests::artwork_conversion_waits_when_the_pass_budget_is_spent`
- `playnite::tests::artwork_tests::playnite_png_rejects_reparse_junction_and_oversized_files_and_caches_valid_cover`
- `process::parity_tests::application_executable_paths_preserve_shell_environment_expansion`
- `process::parity_tests::natural_exit_leaves_foreign_game_running_while_explicit_stop_closes_it`
- `process::parity_tests::preparation_undo_and_failed_preparation_keep_global_order_and_rollback`
- `process::parity_tests::sdl_gamepad_hint_reaches_the_game_and_its_child_but_not_hooks`
- `process::parity_tests::stopping_an_app_ends_its_state_commands_and_runs_undo`
- `process::tests::a_playnite_games_processes_are_recorded_for_its_settings_files`
- `process::tests::a_process_of_the_apps_own_job_is_the_game_and_an_unrelated_one_is_not`
- `process::tests::output_redirection_preserves_shell_opening_for_uris_and_shortcuts`
- `process::tests::the_process_stopped_notice_arrives_before_undo_commands`
- `pyrowave_send::transport::tests::concurrent_send_buffer_fits_never_shrink_the_shared_socket`
- `pyrowave_send::transport::tests::the_send_buffer_follows_the_pace_and_is_set_only_on_a_change`
- `runtime::tests::prechecked_adopted_throttles_to_one_hz_and_exited_prechecked_skips_syscalls_under_lock`
- `session_control::tests::teardown_and_journal::a_journal_recovery_could_not_delete_is_deleted_by_the_writer_later`
- `session_control::tests::teardown_and_journal::a_journal_that_could_not_be_deleted_is_deleted_by_a_later_try`
- `session_control::tests::teardown_and_journal::shutdown_releases_the_audio_route_before_the_games_undo_commands`
- `session_end::tests::only_a_supervised_host_ended_with_its_session_leaves_as_windows_ends_it`
- `state::tests::persistence_and_retry::nvidia_settings_a_2_6_host_left_pending_are_reported_at_start`
- `stream::audio_encoder::tests::opus_and_pcm_need_no_ffmpeg_and_dolby_without_it_is_refused_by_name`
- `stream::keyboard_layout::tests::each_layout_is_read_once_and_a_failure_warns`
- `stream::tests::capture_and_hdr::a_game_windows_capture_is_tried_again_only_within_the_streams_wait`
- `stream::tests::input_queue::a_program_another_program_started_is_checked_off_the_stream_thread`
- `updater::tests::downloads::a_download_a_setup_still_runs_from_is_left_for_later`
- `updater::tests::downloads::a_link_at_or_in_the_staging_folder_is_refused_not_followed`
- `updater::tests::downloads::an_update_the_host_started_but_setup_never_took_over_ends_as_failed`
- `workstation::services::files::tests::directory_pages_recheck_host_grants_and_stop_on_revocation`
- `workstation::services::files::tests::list_directory_stat_and_prepare_upload_succeed_on_real_share_directory`

</details>

## The CachyOS package

`packaging/arch/PKGBUILD` built by an ordinary user in an Arch root with CachyOS's packages (FFmpeg 9.1, kernel headers not needed), from
the committed source; 05:09 to 05:12 UTC.

| Step | Outcome |
| --- | --- |
| `makepkg` | passed (`--nodeps`: the dependencies were installed already, pacman's own check of them was skipped): 19 MB, `check()` included |
| `pacman -U` | passed. Its hooks could not reload udev or load modules, as nothing is booted in that root |
| Stream from the installed host: H.264, 1280x720x30, sound, 10 s | passed, host ends with 0 |
| Every console page, served from the package's own files | passed: 28 of 28 (a first run without `/sys` failed 3: no network card was visible) |
| `pacman -R` | passed: no program, console or unit left |
| The systemd user unit, udev rules and module loading on a booted CachyOS desktop | not run |

The driver's package was tested in a booted guest: [its ledger](docs/linux-vdisplay-testing.md).

## Two GPUs: the game on one, the encoder on the other

The decisions are pure functions and tested: `rubylight-linux-wlcapture` `share::tests`,
`rubylight-linux-graphics` `capture::route::tests` (passed). On hardware: **not run**, no GPU here.
Steps, on a PC with a discrete GPU (compositor and game) and an integrated one:

1. In the console choose the integrated GPU as **Graphics card**, `encoder = auto`, and stream a
   physical display. The log must show `tested whether the encoder's GPU reads the desktop's
   pictures` with `result="works"`, then `capturing through the compositor` with
   `route="linear GPU buffers, drawn on one GPU and encoded on another"`.
2. Compare the picture with the desktop: colours, no shifted rows (a wrong stride), no tiles.
3. `intel_gpu_top`, `amdgpu_top` or `nvidia-smi dmon`: the video engine of the chosen GPU works,
   the other one's does not.
4. Choose the discrete GPU again: `route="GPU buffers, drawn and encoded on one GPU"`, no test line.
5. Take the import away (`LIBVA_DRIVER_NAME=none` is too much; use a compositor without linear
   buffers, or an NVENC driver without DMA-BUF import): the stream must still start, with
   `route="shared memory, uploaded by the encoder"`.
6. The same with a Rubylight virtual display. Its frames come from the driver; when the encoder
   refuses them the capture must move to the compositor's without ending the stream.
7. Compare the age of pictures (`tests/linux/bench.py`) and the game's frame rate between 1 and 4.

## Codecs, and clients that come and go

Software encoders, headless sway, debug build, on a PC shared with other builds.

| Test | Result |
|---|---|
| `e2e.py --codec h264 --codec hevc --codec av1 --mode 640x360x30` | passed: 30 fps each |
| `e2e.py --codec hevc --codec av1 --mode 1280x720x60` | failed on the rate: 13 and 20 fps while the PC was overloaded; to be measured on an idle one |
| `clients.py`: pause, resume, back at once after the client vanished, back after 12 s without network, a second device beside the first, end session, launch again | passed; the host keeps its descriptors and ends with 0 |
| `nightjar.py --codec hevc`, `--codec av1` | not run: Nightjar offers only H.264 where no GPU decodes the others, and says so |

## GNOME and KDE capture, and the clipboard

| Test | Result |
|---|---|
| `e2e.py --mode 1280x720x30` on Mutter 46 headless, software encoder, debug build | passed: picture and 440 Hz tone; first picture 74 ms after the capture opened |
| `examples/cast.rs` on the same Mutter, 720p60, PC overloaded | pictures arrive, 126 and 100 in 4 s; no rate measured on an idle PC |
| `examples/cast.rs kwin virtual:1280x720@120` on KWin 6.8.4 in the emulated guest, driver's card (`tests/linux/guest/cast.sh`) | KWin made the display, took the 120 Hz mode, delivered pictures and removed the display. The first run of two gave no stream within 5 s. Pictures came as 1920x1080; the size is now fixed and that was not run again |
| the same, whole stream (`tests/linux/guest/stream.sh`, `DESK=kwin`) | **failed**: `/launch` timed out, KWin needed over 10 s for the display |
| `tests/linux/guest/stream.sh`, `DESK=sway`, 640x360 at 15 fps, driver, software H.264, debug host, emulated guest | **partly passed**: display on in 0.87 s, first picture 13 ms after the capture opened, 154 pictures decoded and 0 failures, display off in 3.2 ms; `wev` on that display got pointer motion, three buttons, keys with Shift and touch. **Failed**: the tone was silent, no wheel event arrived, 3.5 fps |
| portal route with `xdg-desktop-portal-wlr` | **failed**: that portal needs GPU buffers |
| `cargo test -p rubylight-linux-io --lib clipboard` on headless sway | passed: 3 (text and files through the compositor; slow and endless owners) |
| GPU buffers from KWin or Mutter, real displays, HDR | not run: no GPU |

## Clients used for host tests

| Client | State |
| --- | --- |
| `rust/tests/moonlight_client.c` with moonlight-common-c | built; software decode |
| `nightjar-cli` (unmodified upstream, `ffmpeg` feature) | built; software decode |
| Nightjar desktop 8.0.1 (unmodified upstream) | built; its launcher opens and draws in the test desktop (OpenGL on llvmpipe). No stream yet |

No Android device, TV or physical PC client is available.
