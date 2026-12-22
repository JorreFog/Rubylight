# Third-party code

Rubylight is GPL-3.0-only. Its administration console is a Svelte application served by the Rust host; the bundle includes the Svelte runtime (MIT License, Svelte Contributors), and the console's npm dependencies and their versions are recorded in `rust/web/package-lock.json`. Rust package names, versions, license declarations and repositories are recorded in the packaged `rust-dependencies.json`; exact versions and registry checksums are in `Cargo.lock`. The exception is rusty_enet 0.4.0 (ENet 1.3.18, MIT), vendored with changes in `client/protocol/vendor/rusty_enet` (listed in its `Cargo.toml`, notice in `NOTICE`), which has no registry checksum there. Source is available in the corresponding repository checkout.

Clipboard images are decoded and encoded with the `png` crate 0.18 (MIT OR Apache-2.0, image-rs contributors, https://github.com/image-rs/image-png) and the DEFLATE crates it brings: `fdeflate` (MIT OR Apache-2.0), `miniz_oxide` (MIT OR Zlib OR Apache-2.0), `adler2` (0BSD OR MIT OR Apache-2.0) and `simd-adler32` (MIT). It was chosen over the `image` crate, which would add decoders the host never uses; it is pure Rust and fuzzed upstream, and `butterpollo-core`'s `clipboard_image` bounds every image's dimensions and pixel count before it allocates them.

Nightjar desktop's native bitstream layer (`client/protocol/desktop-media/src/native_decode/`, Phases 1–2 of `docs/designs/30-native-desktop-decoders.md`) parses H.264, HEVC and AV1 parameter sets and headers through cros-codecs 0.0.6 (BSD-3-Clause, Copyright 2022 The ChromiumOS Authors, https://github.com/google/crosvm/tree/main/media/libcros_codecs), used with default features only so no VA-API/V4L2 backend code is linked. Its LICENSE ships with the crate; the recorded notice follows.

```
Copyright 2022 The ChromiumOS Authors

Redistribution and use in source and binary forms, with or without modification,
are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its contributors
   may be used to endorse or promote products derived from this software without
   specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR
ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON
ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

The negotiated HEVC intra-refresh policy follows Eftimin70's Xbox workaround and the verified finite-GOP/CTB-row configuration in [Nonary/vibeshine commit 5671498](https://github.com/Nonary/vibeshine/commit/5671498664f5a8f14e959d4ba05904f11c92525c). Rubylight's Rust implementation adds paired-setting verification and restores its previous policy when the driver rejects the workaround. Startup and recovery keyframe requests remain enabled. This adaptation remains under GPL-3.0-only.

Per-app stream-menu commands (`rust/core/input-policy/src/menu_commands.rs`, the app key `menu-cmd`) follow [AlkaidLab/foundation-sunshine](https://github.com/AlkaidLab/foundation-sunshine)'s menu commands (`src/process.cpp`, `src/nvhttp/apps.cpp`, GPL-3.0, the Foundation Sunshine authors); the undo that runs when the app closes is Rubylight's. Settings backup and restore (`rust/core/session/src/settings_backup.rs`, `rust/host/stream/src/settings_backup.rs`, the tray's **Back up settings** and **Restore settings...**) follow its tray export, import and restore (v2025.1011.143611, pull request 248, GPL-3.0); the archive format, its checks and the staged restore are Rubylight's.

Forcing NVIDIA's global Vertical sync on while a stream shows the virtual display (`nvidia_virtual_display_vsync`, `rust/host/stream/src/radeon_session/release.rs`) follows [AlkaidLab/foundation-sunshine PR #1155](https://github.com/AlkaidLab/foundation-sunshine/pull/1155), commit 04d9188, its `nvenc_vdd_force_vsync` (GPL-3.0, the Foundation Sunshine authors); it runs on Rubylight's own driver-settings journal and restore.

The statistical video FEC (`rust/core/media-policy/src/statistical_fec.rs`) is ported from [AlkaidLab/foundation-sunshine](https://github.com/AlkaidLab/foundation-sunshine) commit 880f1ef, `src/streaming/fec.cpp` and `docs/dynamic-fec.zh-CN.md`; the encoder/FEC budget split in `Session::encoder_bitrate` follows its `src/video.cpp`. Both are GPL-3.0 and remain so here. Its native YUV 4:4:4 path for NVENC (commit `79423092eda6ccd011e58d04236c8f16e02765c5`, `src/nvenc/common_impl/` and the `convert_yuv444_*` shaders) was compared with LizardByte Sunshine's, where that path originates and from which Rubylight's is ported (next paragraph).

The `dscp_tagging` switch (`rust/core/media-policy/src/stream_policy.rs`, default on) follows [LizardByte/Sunshine#6067](https://github.com/LizardByte/Sunshine/pull/6067) (GPL-3.0, LizardByte and the Sunshine contributors).

HDR desktops streamed as SDR use ITU-R BT.2446-1 Method B: `method_b` and `limit_sdr_gamut` in `rust/windows/abi/src/shaders/color.hlsl`, with the CPU reference and test points in `rust/windows/graphics/src/color.rs`, are ported from `MethodBScRgbToSdr`, `LimitSdrGamut` and `test_hdr_encoding.cpp` of [AlkaidLab/foundation-sunshine PR #1387](https://github.com/AlkaidLab/foundation-sunshine/pull/1387), commit 9d761ba. GPL-3.0, Copyright (c) Foundation Sunshine authors.

AMD Direct Capture (`capture = amd`, `rust/windows/graphics/src/capture/amd_direct.rs`) follows Foundation Sunshine's `src/platform/windows/display_amd.cpp` with the AFMF capture fixes of commits 02d41dc (#151) and 804ad30 (#175). GPL-3.0, Copyright (c) Foundation Sunshine authors. The vendored AMF header `DisplayCapture.h` is AMD's (MIT), from the same AMF release as the others in `rust/windows/abi/include/AMF`.

NVENC variable bitrate and its bounds, fixed split counts and the frame budget guard in Rubylight follow the [Foundation Sunshine authors’ NVENC code](https://github.com/AlkaidLab/foundation-sunshine/tree/9a4542b42084c325a37f0565f40cf4bdc80f88e0/src/nvenc) (GPL-3.0). NVENC high refresh mode (`rust/core/media-policy/src/nvenc.rs`) adapts the HEVC and AV1 single-pass rule in [Foundation Sunshine’s `resolve_two_pass`](https://github.com/AlkaidLab/foundation-sunshine/blob/9a4542b42084c325a37f0565f40cf4bdc80f88e0/src/nvenc/frame_budget.cpp#L61-L69) (Foundation Sunshine authors, GPL-3.0). Rubylight gates the rule with `nvenc_high_refresh` and compares the negotiated rate in millihertz.

The NVIDIA encoder's native YUV 4:4:4 path is ported from [LizardByte/Sunshine](https://github.com/LizardByte/Sunshine) commit `ec2676b60bb8220a1807fc761bc2157e5e6dba63` (GPL-3.0, LizardByte and the Sunshine contributors): the input formats, 8-bit AYUV through an `R8G8B8A8_UINT` view and 10-bit as three `R16_UINT` planes stacked in one texture and copied through CUDA (`src/nvenc/nvenc_utils.cpp`, `nvenc_d3d11_native.cpp`, `nvenc_d3d11_on_cuda.cpp`, `src/platform/windows/display_vram.cpp`; here `rust/core/media-policy/src/nvenc.rs` and `rust/windows/graphics/src/gpu_color.rs`), the conversion shaders' output layout (`include/convert_yuv444_ps_base.hlsl`, `convert_yuv444_planar_vs.hlsl`; here the `yuv444_*` entries of `rust/windows/abi/src/shaders/color.hlsl`) and the YUV 4:4:4 capability check (`validate_encoder_capabilities` in `src/nvenc/nvenc_base.cpp`; here `rust/windows/graphics/src/nvenc/config.rs`). It remains GPL-3.0 here.

The virtual Switch 2 Pro Controller (`rust/core/input-policy/src/switch2.rs`) was written on 2026-11-13 from [Alia5/VIIPER](https://github.com/Alia5/VIIPER) commit `20aa112` (`device/ns2pro`, GPL-3.0): its USB descriptors, input report layouts, the bulk commands and their replies and the flash contents follow it. The Moonlight-to-Switch 2 button and motion mapping follows [eqnx-emu/Solstice](https://github.com/eqnx-emu/Solstice) commit `c9fdf3bc` (GPL-3.0, a Sunshine fork by Luiz Filipe Bandeira and contributors), and the axis scales, stick calibration, initialisation sequence, HD rumble encoding and motion timestamps follow SDL 3's `SDL_hidapi_switch2.c` at commit `fff6448` ([libsdl-org/SDL](https://github.com/libsdl-org/SDL), zlib license, Copyright (C) 1997-2026 Sam Lantinga; no SDL source is copied).

The DSU (cemuhook) motion server (`rust/core/input-policy/src/dsu.rs`, `rust/host/stream/src/dsu.rs`) follows the protocol of DS4Windows' DSU server, `DS4Control/UdpServer.cs` at [schmaldeo/DS4Windows](https://github.com/schmaldeo/DS4Windows) commit `ecae27a` (GPL-3.0, Jays2Kings, Ryochan7, schmaldeo and contributors), including its axis conventions (`DS4Sixaxis.cs`). Its setting names, default port 26760 and listening on every interface follow [AlkaidLab/foundation-sunshine](https://github.com/AlkaidLab/foundation-sunshine)'s `src/platform/windows/dsu_server.cpp` (GPL-3.0).

External SDKs are not a port of the original host:

- AMF headers 1.5.3 (MIT, Copyright Advanced Micro Devices, Inc.) are vendored unchanged apart from line endings in `rust/windows/abi/include/AMF`, with their license headers; see its README. The AMF runtime is loaded from the installed AMD graphics driver. SDK: https://github.com/GPUOpen-LibrariesAndSDKs/AMF.
- Native NVENC/CUDA ABI headers are vendored unchanged from FFmpeg/nv-codec-headers n13.0.19.1 (commit `88fee5c37318c991a8762d423530f91681e32e3a`), Video Codec SDK 13.0 headers. Their permission/copyright notices remain in the headers and are copied into the package. Only installed Windows system driver DLLs are loaded; no NVIDIA import library, CUDA toolkit or previous host implementation is linked. Source: https://github.com/FFmpeg/nv-codec-headers/tree/n13.0.19.1.
- PyroWave `a32b05e03d70826b19d4d11ff74fe166ed74371b`, API 1.0.0 (bitstream v1, frozen 2026-10-03 and identical on the wire to the `186f0393` bitstream Vibepollo 2.0 and its clients use); Granite `53090429539bf3404250d18fe58db971f0907c04`. `rust/tools/build_pyrowave.sh` builds the pinned upstream SDK and applies the patches in `rust/codec-patches/pyrowave`: Vibepollo 2.0's 4:4:4 payload sizing (0002) and short-decoder-block check (0003), from Punktfunk's patches 0001 and 0008 (see [PyroWave patches from Punktfunk](#pyrowave-patches-from-punktfunk)), plus incremental-distortion rate allocation and band-weighted detail preservation (0006, ported from [Nonary/Vibepollo](https://github.com/Nonary/Vibepollo) commits `83a96230`, `64d6d880`, and `2bec54f9`, GPL-3.0). Nightjar's PyroWave SDK (`client/app/src/main/jni/pyrowave-renderer/patches/0006-decoder-skip-empty-detail-bands.patch`) adds the empty detail-band skip optimization ported from [Nonary/moonlight-qt](https://github.com/Nonary/moonlight-qt) commit `0feb43f9` (GPL-3.0). The feasible-only critical FEC parity reservation (`rust/core/media-policy/src/pyrowave.rs`), negotiated capture-timing video frame header and capture-clock probes (`0x5510`/`0x5511`), `<HostPlatform>` `/serverinfo` element, and client-selected Dolby AC-3 / E-AC-3 quality negotiation (`rust/core/media-policy/src/audio_passthrough.rs`, `rust/host/stream/src/rtsp_server.rs`) follow [Nonary/Vibepollo](https://github.com/Nonary/Vibepollo) (`2.23.1`/`2.24.0`), [Nonary/vibeshine](https://github.com/Nonary/vibeshine) (`2.23.0`, `2.25.1`, PR `#430`), and [Nonary/moonlight-qt](https://github.com/Nonary/moonlight-qt) (GPL-3.0). The encoder buffer-pool patch (Vibepollo's 0001, Punktfunk's 0004) is no longer needed: upstream now keeps those buffers in each frame context. Punktfunk's global-priority queue patch (0005) is not needed either: `pyrowave_create_device_by_compat` takes the priority, which the host sets to HIGH or REALTIME. Their source patches are retained; packaged `pyrowave-build-info.txt` records revisions and patches. MIT notices are included for PyroWave/Granite/volk. Source: https://github.com/Themaister/pyrowave/tree/a32b05e03d70826b19d4d11ff74fe166ed74371b.
- KosmicKrisp and the Vulkan loader (Nightjar for macOS, Apple silicon): `libvulkan_kosmickrisp.dylib` is Mesa 26.2.7's KosmicKrisp Vulkan-on-Metal driver by LunarG and the Mesa contributors (MIT; https://archive.mesa3d.org/mesa-26.2.7.tar.xz), built by `client/protocol/desktop-media/macos-vulkan.sh`, with SPIRV-Tools `vulkan-sdk-1.4.357.0` (Apache-2.0) linked statically and built against SPIRV-Headers `vulkan-sdk-1.4.357.0` (Khronos MIT-style license). `libvulkan.1.dylib` is the Khronos Vulkan loader `vulkan-sdk-1.4.357.0` (Apache-2.0). `libpyrowave-shared.dylib` is the PyroWave SDK with Granite and volk (MIT), with `client/scripts/pyrowave-macos/granite-0001-macos-sleep.patch` modifying Granite's `util/timer.cpp` to build on macOS. License texts: `third-party/licenses` and `Nightjar.app/Contents/Resources/Licenses`. Sources: https://gitlab.freedesktop.org/mesa/mesa/-/tree/mesa-26.2.7/src/kosmickrisp, https://github.com/KhronosGroup/SPIRV-Tools, https://github.com/KhronosGroup/SPIRV-Headers, https://github.com/KhronosGroup/Vulkan-Loader.
- The Opus DLL comes from MSYS2 UCRT64. Its installed license notice, and those of the GCC and winpthreads runtimes, are copied into the package. MSYS2 source/build recipes: https://github.com/msys2/MINGW-packages.
- FFmpeg 8.1.3 (LGPL 2.1 or later) for audio passthrough: `rust/tools/build_ffmpeg.sh` builds `avcodec-62.dll` and `avutil-60.dll` from the official source release (SHA-256 `7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3`) with only the AC3 and E-AC3 encoders, decoders and parser, never `--enable-gpl` or `--enable-nonfree`, and checks that they import only Windows DLLs and each other (avutil links MinGW-w64's winpthreads statically; its notice is copied into the package with the runtimes' above). The host loads them at run time (`rust/windows/graphics/src/ffmpeg.rs`) and offers only Opus and PCM without them, so a user can swap in their own build of the same version. `COPYING.LGPLv2.1`, FFmpeg's `LICENSE.md` and `build-info.txt` (source checksum, configure line, compiler) are copied into the package under `licenses/ffmpeg`. Source: https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz.
- Rubylight's first-party UMDF2 VHF virtual gamepad and input driver (`rust/drivers/rubylight-vgamepad` and `rust/drivers/rubylight-vgamepad-proto`) is adapted from [Nonary/libvirtualgamepad](https://github.com/Nonary/libvirtualgamepad) (commit `93dc007`, MIT, Copyright (c) 2026 Chase Payne, including jlobue10's Steam Controller 2026 profile and NKRO keyboard + Consumer Control HID descriptors) and built from source with `rubylight-vgamepad`'s INF, shipping with `third-party/licenses/libvirtualgamepad-LICENSE.txt` and `licenses/rubylight-gamepad-MIT.txt`. Live bidirectional image and OS clipboard file sync (`client/protocol/core/src/clipboard_sync/offers.rs`, `rust/host/stream/src/stream/clipboard_blobs.rs`, `rust/host/stream/src/stream/clipboard_sync.rs`, `client/protocol/desktop-media/src/clipboard_files.rs`) follows the `KIND_REF`/`KIND_FILES`/`KIND_FILE_CHUNK_REQ` wire conventions, token-grouped compound bursts, pixel-hash echo suppression, and Wayland data-control design of [AlkaidLab/foundation-sunshine](https://github.com/AlkaidLab/foundation-sunshine) (`#633`, `#1385`) and [qiin2333/moonlight-qt](https://github.com/qiin2333/moonlight-qt) (`#75`, `#211`, `#214`, `#306`, `#317`, `#335`), both GPL-3.0. Setup removes earlier prebuilt virtual gamepad installations once Rubylight's device starts (`rust/setup/src/libvirtualgamepad.rs`). `nefconc.exe` (https://github.com/nefarius/nefcon) and the Sunshine Playnite Connector plugin (GPL-3.0, https://github.com/Nonary/Vibepollo) come from the pinned Vibepollo 2.0.0 release (SHA-256 `7b3500ec0c774644ce5a435a48f61c046c48494d0f18b67afa0b3561931794b7`). Its host mapping onto Steam Controller (`rust/core/input-policy/src/steam_pad.rs`) follows Vibepollo 2.0.6's `docs/steam_controller.md` (GPL-3.0); Nightjar's Bluetooth LE Steam Controller (2026) support (`28de:1303` desktop HID-over-GATT and Android Valve GATT service) follows [jlobue10/moonlight-android](https://github.com/jlobue10/moonlight-android) (GPL-3.0), [jlobue10/moonlight-qt-arm](https://github.com/jlobue10/moonlight-qt-arm) (GPL-3.0), Linux `hid-steam` (GPL-2.0+), SDL `SDL_hidapi_steam_triton.c` (zlib), and `SteamController-Android` (MIT). Rubylight no longer ships the libvirtualdisplay virtual display driver; setup removes it from earlier installations. No ViGEmBus driver or client code is included.
- NVIDIA RTX Video SDK 1.1.0 (NVIDIA RTX Video SDK License, proprietary), only in the NVIDIA component (`rust/build.ps1 -Nvidia`; unsigned, `rubylight-nvidia-component-<version>.zip` on each release, downloaded only at the user's request): archive SHA-256 `abf4f34e2b5a618e355b0d5a0365d8ecc3db4396e756e4c850a867e1ae2ed69e` from NVIDIA NGC. The adapter `rust/truehdr-runtime` (`butterpollo_truehdr.dll`, GPL-3.0, ours) links NVIDIA's NGX import library, and the component ships `nvngx_truehdr.dll` and `nvngx_vsr.dll` unmodified beside it with the SDK licence. The signed build contains none of it ([code signing policy](../docs/code-signing-policy.md#the-nvidia-component)). The per-application design of the image enhancements, the pre-encode slot RTX HDR takes first, and the scaled bilinear downsample proxy and matched-sample residual resolve for RTX Video enhancement (`rust/core/media-policy/src/nvidia_enhance.rs`, `rust/host/stream/src/nvidia_enhance.rs`, `rust/windows/graphics/src/rtx_video.rs`, `rust/windows/abi/src/shaders/rtx_video.hlsl`) follow [AlkaidLab/foundation-sunshine](https://github.com/AlkaidLab/foundation-sunshine)'s `src/platform/windows/image_enhancement/` (including `dlss_nr/hdr_filter.cpp`, GPL-3.0, Foundation Sunshine authors); the NVIDIA component's design (`rust/core/media-policy/src/nvidia_component.rs`, `rust/host/stream/src/nvidia_component.rs`, `rust/windows/graphics/src/nvidia_enhance.rs`) follows its `docs/native_sideload_components.md`, and the adapter's NGX set-up (data and feature paths, multithread protection, scratch-memory check, 400 to 2000 nit peak) its `src/platform/windows/image_enhancement/rtx_hdr/adapter/src/truehdr_adapter.cpp`.
- usbip-win2 0.9.8.1 (BSD-2-Clause, Copyright 2021-2026 Vadym Hrynchyshyn), https://github.com/vadimgrn/usbip-win2/tree/v.0.9.8.1. The original `USBip-0.9.8.1-x64.exe` is bundled unchanged with SHA-256 `38cad6d4432b52d5bb9409d9ad03b72fdffc4ada4cd3a48fbeca1a2752a8518a`. Its Authenticode signature is verified before packaging and installation. It contains the upstream Microsoft-signed drivers and original bundled runtime/license materials. The full BSD notice is shipped in `drivers/usbip/LICENSE.txt` and `licenses/usbip-win2.txt`. Rubylight's optional setup wrapper was added on 2026-10-13; the third-party installer is not modified or re-signed.
- Windows GPU, audio, input, service and security APIs are imported through Microsoft's Rust `windows` crate. Vulkan headers define the PyroWave ABI; Vulkan is supplied by the installed graphics driver.
- The host compiles its embedded HLSL GPU conversion shaders through Windows' D3DCompiler API. These shaders are part of Rubylight's source; the Windows compiler and GPU driver remain system dependencies.

The standalone C programs under `rust/tests` are independent interoperability fixtures. Moonlight-common-c, nanors, FFmpeg decoding, OpenSSL and Opus are used by these fixtures and are not compiled as original host implementation code.

## Composite DualSense haptics

The USB/IP audio and haptics implementation was adapted to Rust on 2026-10-13 from [Nonary/Vibepollo 8b3ea1c4](https://github.com/Nonary/Vibepollo/tree/8b3ea1c4a41c383752475ffa551168a16b024d48), under GPL-3.0-or-later (used here under GPLv3). USB descriptors, reports and calibration derive from [Nonary/libvirtualgamepad 9edbce11](https://github.com/Nonary/libvirtualgamepad/tree/9edbce11ad71e9455867c356c8368a6b39fa2242), by Chase Payne, and HIDMaestro's composite profile under the MIT terms below. Its rumble stop on an unflagged zero-motor output report follows [Vibepollo 7a5bb9ca](https://github.com/Nonary/vibeshine/commit/7a5bb9cabc02b8baf177ad135489b35a8da1ce7e) (GPL-3.0), ported on 2026-11-09. Windows packages bundle the optional usbip-win2 installer described above, shared by native Steam Deck controllers and composite DualSense haptics.

MIT License

Copyright (c) 2026 Chase Payne
Copyright (c) 2026 HIDMaestro Contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Dolby Vision RPUs from dovi_tool

The Dolby Vision profile 8.1 RPU writer in `rust/core/media-policy/src/dovi.rs` follows the syntax, default values and L1 limits of the `dolby_vision` crate 3.4.0 of [dovi_tool](https://github.com/quietvoid/dovi_tool/tree/libdovi-3.4.0) (`rpu/rpu_data_header.rs`, `rpu/rpu_data_mapping.rs`, `rpu/vdr_dm_data.rs`, `rpu/profiles/profile81.rs`, `rpu/extension_metadata/blocks`), used here under the MIT License. No dovi_tool code or crate is compiled in.

MIT License

Copyright (c) 2026 quietvoid

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Intel Video Processing Library

The Quick Sync bindings use [Intel's VPL headers](https://github.com/intel/libvpl) in `rust/windows/abi/include/vpl`, Copyright (c) 2020 Intel Corporation. See the [MIT license](../third-party/licenses/libvpl-LICENSE.txt). The Intel graphics runtime is supplied separately.

## Annex

The Windows child desktop in `rust/windows/io/src/workstation/desktop.rs`, shared with `rust/probes/src/workstation/connect.rs`, adapts Rubylight's earlier ActiveX viewer from [Annex](https://github.com/mattxslv/annex), Copyright (c) 2026 mattxslv, with [ocr1n's launcher rework](https://github.com/mattxslv/annex/pull/2). See the [MIT license](../third-party/licenses/annex-LICENSE.txt).

## mac-precision-touchpad

The virtual precision touchpad (`PrecisionTouchpad` in `rust/core/input-policy/src/virtual_hid/touchpad.rs` and `PTP_CERTIFICATION_BLOB` in `rust/core/input-policy/src/virtual_hid/descriptors.rs`) follows the report layout and the certification feature report of imbushuo's [mac-precision-touchpad](https://github.com/imbushuo/mac-precision-touchpad) SPI driver (`AmtPtpDeviceSpiKm/Hid.h`), whose SPI part is under the MIT License (the project's USB drivers are GPL-2.0 and nothing is taken from them). The full text is in `third-party/licenses/mac-precision-touchpad-LICENSE.txt`.

```
Copyright © 2018 Bingxing Wang

Permission is hereby granted, free of charge, to any person obtaining a copy of this
software and associated documentation files (the “Software”), to deal in the Software
without restriction, including without limitation the rights to use, copy, modify,
merge, publish, distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice shall be included in all copies
or substantial portions of the Software.

THE SOFTWARE IS PROVIDED “AS IS”, WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED,
INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR
PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE
FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

## PlayStation controller speaker

The speaker PCM message `0x5602` and the 20-byte speaker binding (input packet `0x55000009`) follow Nonary's wire format and rules in [Nonary/moonlight-common-c pull request 2](https://github.com/Nonary/moonlight-common-c/pull/2) (`src/ControllerSpeakerPcm.h`, merge `8101f711`) and [Nonary/vibeshine pull request 337](https://github.com/Nonary/vibeshine/pull/337) (`src/controller_speaker_pcm.h` and `docs/controller_speaker_pcm.md`, merge `c90dadd2`), both GPL-3.0-or-later; `client/protocol/core/src/ps_speaker_pcm.rs`, `rust/core/input-policy/src/ps_speaker.rs` and `client/protocol/client/src/control/ps_speaker.rs` are Rubylight's own Rust implementation of it. Nightjar desktop's DualSense speaker over Bluetooth (`client/protocol/desktop-media/src/dualsense_bt_audio.rs`: report `0x36`'s layout, the 512-to-480 frame resampling and the Opus settings) is ported from [Nonary's moonlight-qt fork](https://github.com/Nonary/moonlight-qt) by Chase Payne, `app/streaming/input/dualsensebtaudio.h` at commit [`b72d0c2`](https://github.com/Nonary/moonlight-qt/commit/b72d0c205ac0ecf8ddcb126b36c9324f9e8f77c3) (GPL-3.0-or-later, used here under GPL-3.0), whose protocol research is mrFunkill's [decky-dualsense-wired](https://github.com/mrFunkill/decky-dualsense-wired/blob/main/research/FINDINGS.md). Its checksum is the standard CRC-32, written independently. The licence text is the repository's `LICENSE`.

## Nightjar desktop's Fullscreen mode rule from SDL

The desktop Settings screen predicts the display mode Windows' Fullscreen takes by SDL 3's `SDL_GetClosestFullscreenDisplayMode` (`src/video/SDL_video.c`, SDL 3.4.20, [libsdl-org/SDL](https://github.com/libsdl-org/SDL), zlib license, Copyright (C) 1997-2026 Sam Lantinga): `closest_fullscreen_mode` in `client/protocol/desktop-ui/src/ui/settings/choices.rs` follows its loop over the display's modes. The zlib notice is quoted with the port in that file and kept in `third-party/licenses/SDL-LICENSE.txt`.

Nightjar Android's `DualSenseReport.java` (`client/app/src/main/java/com/limelight/binding/input/driver/DualSenseReport.java`, from SDL's `SDL_hidapi_ps5.c`) and `SwitchProReport.java` (`client/app/src/main/java/com/limelight/binding/input/driver/SwitchProReport.java`, from SDL's `SDL_hidapi_switch.c`) are likewise adapted from [SDL](https://github.com/libsdl-org/SDL) (zlib license, Copyright (C) 1997-2026 Sam Lantinga); their in-file notices keep the SDL terms, also kept in `third-party/licenses/SDL-LICENSE.txt`.

## Nightjar's connectivity test and stage names from moonlight-common-c

Nightjar's client connectivity test (`client/protocol/client/src/connectivity.rs`) and its connection stage names and port flags (`client/app/src/main/java/com/limelight/nvstream/jni/PortFlags.java`) are ported from [moonlight-common-c](https://github.com/moonlight-stream/moonlight-common-c) (`LiTestClientConnectivity`, `LiGetStageName`, `LiGetPortFlagsFromStage`, `LiGetPortFlagsFromTerminationErrorCode`, `LiStringifyPortFlags`) and shown as in [Moonlight Android](https://github.com/moonlight-stream/moonlight-android), both GPL-3.0 by Cameron Gutman and contributors. The Android app no longer carries the C library; the licence is GPL-3.0, as Rubylight's own (`LICENSE`).

## Nightjar gyroscope mapping from jvanderv42's fork

Nightjar's Apple TV controller filter (`client/protocol/desktop-media/src/gamepad.rs`) follows the extended-gamepad rule in [Moonlight iOS/tvOS](https://github.com/moonlight-stream/moonlight-ios/blob/master/Limelight/Input/ControllerSupport.m) by Cameron Gutman and contributors (GPL-3.0). Nightjar checks the SDL controller mapping for a shoulder button.

Nightjar's per-controller gyroscope mapping (axis choice, inversion and sensitivity, the Flydigi Apex 4 and Vader 4 Pro preset) and its in-stream motion readings are ported from [jvanderv42's Nightjar fork](https://github.com/jvanderv42/nightjar) at commit d0e14cf25 (GPL-3.0): `client/app/src/main/java/com/limelight/binding/input/GyroAxisTransformer.java`, `GyroMappingPreferences.java`, `GyroDiagnosticOverlay.java` and `client/app/src/main/java/com/limelight/preferences/GyroProfileEditor.java`. The desktop client's gyroscope axes and sensitivity (`client/protocol/desktop-media/src/gamepad.rs`) follow the same design. It remains under GPL-3.0.

## Nightjar's automatic mouse mode from Nonary's moonlight-qt fork

The state machine of Nightjar's automatic mouse mode, which switches between captured and desktop pointer input, is ported from jtsorlinis's [pull request 30](https://github.com/Nonary/moonlight-qt/pull/30) to [Nonary's moonlight-qt fork](https://github.com/Nonary/moonlight-qt) at commit `2a88ba569` (GPL-3.0): `app/streaming/input/cursormodepolicy.h` and its tests, `tests/input/tst_cursormodepolicy.cpp`, with the same thresholds. It is `Policy` in `client/protocol/policy/src/cursor_mode.rs`, shared by both apps (Android through `client/protocol/android/src/policy_input/cursor_mode.rs`), with its tests in `client/protocol/policy/src/cursor_mode/tests.rs`. Its echo suppression and the rest of automatic mouse mode are Nightjar's own. It remains under GPL-3.0.

## Nightjar's controller button hints from Moonlight V+ PC

Nightjar's button hints follow the connected controller: Xbox letters, PlayStation symbols or Switch labels. The styles and their labels are ported from [Moonlight V+ PC](https://github.com/qiin2333/moonlight-qt) (GPL-3.0, qiin2333 and contributors; `app/streaming/input/gamepadglyphs.h` and `SdlGamepadKeyNavigation::detectUiStyle`): `client/protocol/policy/src/input_glyphs.rs`, shared by both apps (Android through `client/protocol/android/src/policy_ui_70.rs` and `client/app/src/main/java/com/limelight/ui/InputSource.java`), and the desktop's drawing in `client/protocol/desktop-ui/src/glyphs.rs`. It remains under GPL-3.0.

## Nightjar's MediaTek decoder keys from Artemis and the derflacco fork

Nightjar's decoder low-latency setup and vendor key tables (`client/app/src/main/java/com/limelight/binding/video/MediaCodecHelper.java` and `VendorLowLatencyKeys.java`) follow [Artemis](https://github.com/ClassicOldSong/moonlight-android) (GPL-3.0, ClassicOldSong and contributors; the MediaTek flags are alonsojr1980's commits `b84a9ec1` and `f836c8d6`) and [derflacco's fork of it](https://github.com/derflacco/moonlight-android) (GPL-3.0), whose "Artemide" releases are built from its branch `Artemide_Experimental_Async`: the MediaTek preset set by decoder name, the operating rate without the real-time priority, and the Tegra keys. The MediaTek key list of Nightjar's preset is that of the branch's first configure try at its commit `32e38f0e` (its `359f83c3` removed the four skip and drop keys; its `8dc03f3f` had put one preset at boost and clock level 1 in place of a stronger and a milder one; the `pq` key never existed on that branch), with boost and clock level 1, without the `ultra-low-latency` key (the fork keeps it behind a setting) and the real-time priority, and with Nightjar's own `low-latency.mode.value`. The license text is the repository's `LICENSE`. It remains under GPL-3.0. Nightjar's TV display compatibility dot (`client/app/src/main/java/com/limelight/ui/CompositorHeartbeat.java` and its test `CompositorHeartbeatTest.java`) is ported from the fork's `app/src/main/java/com/limelight/ui/CompositorHeartbeat.java` and its test, branch `Artemide_Experimental_Async`, commit `784b4eca`, under the same license.

The base work and rest intervals for Balanced, Strong and Sustained and the battery temperature limits in `client/app/src/main/java/com/limelight/binding/video/DecoderCpuWarmup.java` follow [derflacco's CpuWarmUp.java](https://github.com/derflacco/moonlight-android/blob/bfdadbb88009c0369bc3bc66bd22ecbc63c9bbd0/app/src/main/java/com/limelight/perf/CpuWarmUp.java) (GPL-3.0). Nightjar keeps its own worker limits and foreground, thermal and Battery Saver checks.

The opt-in Fast V-Sync cooperative pacing loop (`client/app/src/main/java/com/limelight/binding/video/NanoPacer.java`), opt-in Immediate frame release (`releaseOutputBuffer(index, 0L)`), and opt-in MediaTek Boost keys (`media.low-latency.enable`, `vendor.low-latency.enable`, `ultra-low-latency`, `KEY_PRIORITY = 0`, and try 1 `vdec-lowlatency` in `MediaCodecLowLatencyOptions.java`) are adapted from `derflacco/moonlight-android` branch `Artemide_Experimental_Async` (`NanoPacer.java` commit `6796bc6c`, `MediaCodecHelper.java`/`MediaCodecDecoderRenderer.java` commit `bfdadbb8`, GPL-3.0).

## PyroWave patches from Punktfunk

The PyroWave SDK patches `0002-payload-data-444-sizing` and `0003-decoder-reject-short-block` in `rust/codec-patches/pyrowave` are adapted from patches 0001 and 0008 of [Punktfunk](https://git.unom.io/unom/punktfunk) (MIT OR Apache-2.0), used here under the MIT License. They are compiled into the shipped `libpyrowave-shared-1.dll`.

## Nightjar's Android PyroWave renderer from artemis-android-pyrowave

Nightjar's Android PyroWave renderer is adapted from [joemossjr16/artemis-android-pyrowave](https://github.com/joemossjr16/artemis-android-pyrowave) at commit `387d3a5c` (GPL-3.0): `client/app/src/main/jni/pyrowave-renderer/pyrowave_device.cpp`, `pyrowave_hdr_timing.cpp`, `pyrowave_pipeline.cpp`, `pyrowave_present.cpp`, `pyrowave_probe.cpp`, `pyrowave_renderer.cpp` and `pyrowave_warp.cpp`, `pyrowave_renderer_internal.h` and `pyrowave_vulkan.h` in the same folder, and `PyroWaveDecoderRenderer.java` (`client/app/src/main/java/com/limelight/binding/video/PyroWaveDecoderRenderer.java`). The shipped notice is in `client/app/src/main/assets/pyrowave_notices.txt`.

## Nightjar's Vulkan renderer from Moonlight-X

On 2026-12-21, [RamazanKara’s Rubylight](https://github.com/RamazanKara/Rubylight) updated the frame pacer and HDR metadata queue. The [modification notice](../NOTICE) also covers the changes to the other ports in this profiling pass.

Nightjar's Vulkan renderer for MediaCodec streams is adapted from [MoreOrLessSoftware/moonlight-android](https://github.com/MoreOrLessSoftware/moonlight-android) at commit `3e6665e7d192ac5e7f639f8f8172cda04701924e` (GPL-3.0): the renderer files in `client/app/src/main/jni/vulkan` (including `frame_pacer` and `present_scheduler`) and `VulkanRendererBridge.java` (`client/app/src/main/java/com/limelight/binding/video/VulkanRendererBridge.java`), as `client/app/src/main/jni/vulkan/SOURCE` records. The shipped notice is in `client/app/src/main/assets/pyrowave_notices.txt`.

## Rubylight virtual display driver

`rust/drivers/rubylight-vdisplay` (the UMDF IddCx driver), `rust/drivers/rubylight-vdisplay-proto` (its host-driver protocol, used by the host), and the host's `idd-push` capture are based on punktfunk's `pf-vdisplay`, `wdk-iddcx`, `pf-umdf-util`, and `pf-driver-proto` by Enrico Bühler (unom), [punktfunk](https://git.unom.io/unom/punktfunk) (originally forked from 0.44.0 commit `c5ed113` on 2026-10-15) under MIT OR Apache-2.0 and kept under those licenses; the full texts are in `rust/drivers/rubylight-vdisplay/LICENSE-MIT` and `LICENSE-APACHE`. Rubylight keeps its own driver identity, control protocol, host-shared texture/fence ring, and opt-in hardware cursor separation. punktfunk's INF was itself adapted from [MolotovCherry/virtual-display-rs](https://github.com/MolotovCherry/virtual-display-rs) (MIT) and SudoVDA's control-device DACL. The driver workspace vendors [microsoft/windows-drivers-rs](https://github.com/microsoft/windows-drivers-rs) 0.5.1 (`wdk-build`, `wdk-sys`; Copyright (c) Microsoft Corporation, MIT OR Apache-2.0) with punktfunk's added IddCx bindings. Their license texts are kept per crate in `rust/drivers/rubylight-vdisplay/vendor/wdk-sys/LICENSE-MIT` and `LICENSE-APACHE` and in `rust/drivers/rubylight-vdisplay/vendor/wdk-build/LICENSE-MIT` and `LICENSE-APACHE`.

MIT License

Copyright (c) 2026 unom - Enrico Bühler

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Rubylight 7.4 transport, crypto and recovery ports from Punktfunk

Rubylight 7.4's parity work ([design](../docs/designs/30-r71-parity.md)) ports or adapts parts of [Punktfunk](https://github.com/punktfunk/punktfunk) (upstream [git.unom.io/unom/punktfunk](https://git.unom.io/unom/punktfunk)) by Enrico Bühler (unom), version 0.48.0 at commit `f197660`. Punktfunk is licensed MIT OR Apache-2.0; Rubylight uses it under the MIT License below, and the ported code is distributed as part of Rubylight under GPL-3.0-only. Both upstream texts are kept in `third-party/licenses/punktfunk-LICENSE-MIT.txt` and `third-party/licenses/punktfunk-LICENSE-APACHE.txt`. `NOTICE` lists every part with its Punktfunk source files and the Rubylight files it lands in, and each ported file names Punktfunk in its header comment. In short:

| Area | Punktfunk source | Rubylight |
| --- | --- | --- |
| GF(2^16) video FEC | `crates/core/punktfunk-core/src/fec/gf16.rs`, `fec/mod.rs` | `client/protocol/core/src/fec_gf16.rs`, `client/protocol/client/src/fec_gf16.rs`, `client/protocol/wire/src/fec.rs` (shared coder adapted 2026-12-21), `rust/core/media-policy/src/fec_gf16.rs` |
| Lossless 16/24-bit PCM, loss-gated audio redundancy | `crates/core/punktfunk-core/src/audio/pcm.rs`, `audio/recovery.rs` | `client/protocol/core/src/audio_ext.rs`, `rust/core/media-policy/src/audio_passthrough.rs` |
| Certificate-bound SPAKE2 PIN pairing, ChaCha20-Poly1305 session cipher | `crates/core/punktfunk-core/src/quic/pake.rs`, `quic/pairing.rs`, `crypto.rs` | `rust/core/crypto/src/spake2.rs`, `rust/core/crypto/src/aead_media.rs`, `client/protocol/wire/src/spake2.rs`, `client/protocol/wire/src/aead_media.rs` |
| Deterministic bitrate and pacing simulator | `crates/core/punktfunk-core/src/abr/sim/` | `rust/core/media-policy/src/abr_sim/` |
| Post-loss recovery gate, client-acknowledged long-term references | `crates/core/punktfunk-core/src/reanchor.rs`, `crates/client/punktfunk-ffi/src/reanchor.rs`, `crates/host/pf-encode-core` | `client/protocol/policy/src/reanchor_gate.rs`, `rust/core/media-policy/src/ltr.rs` |

Dependencies these ports bring are recorded in `rust-dependencies.json` and `Cargo.lock`, not ported: `reed-solomon-simd` 3.1 (MIT, Anders Trier Olesen; a port of Christopher A. Taylor's Leopard-RS, BSD-3-Clause) for GF(2^16) in `rubylight-wire` (the `video-fec` feature used by `butterpollo-media-policy` and `nightjar-core`), `spake2` (MIT OR Apache-2.0) and `chacha20poly1305` (Apache-2.0 OR MIT). Punktfunk's vendored `fec-rs` (BSD-2-Clause, Hans Gaiser) is not used; Rubylight keeps its own GF(2^8) Reed-Solomon. The MIT notice under which Rubylight uses Punktfunk:

MIT License

Copyright (c) 2026 unom - Enrico Bühler

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## SADIE II HRTF data

Headphone surround renders with head-related impulse responses derived from the SADIE II database (subject D1, the Neumann KU100 dummy head, 48 kHz), Copyright 2018, University of York, AudioLab, Department of Electronic Engineering, licensed under the Apache License, Version 2.0: [Zenodo record 10886409](https://zenodo.org/records/10886409), file `D1_HRIR_SOFA.zip`. Rubylight changed them: it picked nine horizontal directions, applied diffuse-field equalization, made each filter minimum phase with its measured arrival time, symmetrized the left and right halves, trimmed the common onset and shortened them to 256 taps. `rust/tools/hrir/generate.py` makes `rust/core/media-policy/src/audio_dsp/hrir_sadie2_ku100_48k.bin` from the original download and records each step in its `.json` manifest; the upstream license is also in `rust/core/media-policy/src/audio_dsp/LICENSE-SADIE-II.txt`.

Citation: C. Armstrong, L. Thresh, D. Murphy and G. Kearney, "A Perceptual Evaluation of Individual and Non-Individual HRTFs: A Case Study of the SADIE II Database", Applied Sciences 8(11):2029, 2018, https://doi.org/10.3390/app8112029.

```text

                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
```

## Bundled components

These components ship with their license texts beside them: libadrenotools (BSD-2-Clause, Copyright (c) 2021 Billy Laws, https://github.com/bylaws/libadrenotools at `8fae8ce254dfc1344527e05301e43f37dea2df80`; text in `client/app/src/main/assets/pyrowave_notices.txt`), AMD FSR 1 (MIT, Copyright (c) 2021 Advanced Micro Devices, Inc.; text in `client/app/src/main/assets/NOTICE-FSR1.txt`), the Figtree font (SIL Open Font License 1.1, Copyright 2022 The Figtree Project Authors; text in `client/app/src/main/assets/Figtree-OFL.txt` and, for the web console, `rust/web/public/licenses/Figtree-OFL.txt`), and dav1d (BSD-2-Clause), whose COPYING is copied into desktop packages as `licenses-dav1d/COPYING` by `client/protocol/desktop-media/ffmpeg-decode-only.sh` and `macos-deps.sh`.

### Nightjar software AV1 decoder

Nightjar uses [rav1d 1.1.0](https://github.com/memorysafety/rav1d/tree/782dab2135ea64a057c097088a13eb8ed3cc3320) by VideoLAN, the dav1d authors and Internet Security Research Group under the [BSD 2-Clause license](../client/protocol/vendor/rav1d/COPYING). The production sources in `client/protocol/vendor/rav1d` come from the crates.io archive with SHA-256 `1932f060d5e7bd49dc9f8b272c1dc5e9ce0ffe141c28be900265d3989b36c9ed`. On 2026-12-22 [RamazanKara's Rubylight project](https://github.com/RamazanKara/Rubylight) narrowed the portable CDEF filter's top and bottom row borrows at the left edge so they cannot overlap a neighbouring worker's write. On ARM64 iPhone, iPad and Apple TV builds it also stopped exporting dav1d's C names, so FFmpeg runs the dav1d linked beside it. The assembly kernels, thread settings and debug checks are unchanged.

## ViGEmClient

`rust/windows/io/src/input/vigem.rs` ports the DeviceIoControl protocol and target lifecycle from [ViGEmClient](https://github.com/nefarius/ViGEmClient): `src/ViGEmClient.cpp`, `include/ViGEm/Common.h` and `include/ViGEm/km/BusShared.h`. It uses Windows APIs directly and does not link the C client. Controller mappings (`rust/windows/io/src/input/vigem/ds4.rs`) follow [Vibepollo's Windows input code](https://github.com/Nonary/Vibepollo/blob/master/src/platform/windows/input.cpp), under GPL-3.0: the DualShock 4 report with its touchpad, motion (with the inverse of ViGEmBus's calibration), battery, keepalive and lightbar is ported from commit `5e6ed8594184212d429bb093d7fd47904c9a6fa6`, which carries LizardByte Sunshine's DualShock 4 emulation (GPL-3.0). ViGEmBus itself is an optional, separately installed driver.

MIT License

Copyright (c) 2018 Benjamin Höglinger-Stelzer
Copyright (c) 2016-2019 Nefarius Software Solutions e.U. and Contributors
Copyright (c) 2017-2023 Nefarius Software Solutions e.U. and Contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

The Linux host generates its KDE output protocol bindings from `kde-output-device-v2.xml` and `kde-output-management-v2.xml` of KDE/plasma-wayland-protocols (MIT-CMU, https://github.com/KDE/plasma-wayland-protocols), kept unmodified in `rust/linux/desktop/protocols/` with their copyright notices, and takes `zkde_screencast_unstable_v1` from the `wayland-protocols-plasma` crate (MIT).
