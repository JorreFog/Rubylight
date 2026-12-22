# Performance and validation

[Rubylight docs](README.md) › [Reference](README.md#reference) · [How compute works](architecture.md) · [Troubleshooting](troubleshooting.md) · [Full measurement record](../rust/PERFORMANCE.md)

Rubylight's performance work targets fresh pictures, even motion and low picture age, particularly while the GPU is busy with a game. Use the console's live **Stream details** panel (per-stage stutter attribution) and the per-frame timing CSV to inspect your own setup rather than relying on static charts. The dated engineering baselines below and in the [measurement record](../rust/PERFORMANCE.md) record specific controlled runs on an RX 7900 XT unless a row names another device; later builds can differ. The [3.0 results](#30-results) come first, followed by earlier full-stream and component tests that show where the time goes. The [matched October 8 comparison](#next-to-vibepollo-20) keeps its original builds and results.

**On this page:** [3.0 results](#30-results) · [2.5.0 comparisons](#october-17-250-comparisons) · [Metrics](#what-the-numbers-mean) · [Host latency between hosts](#comparing-host-latency-between-hosts) · [2.4.0 to an Intel receiver](#october-15-240-to-an-intel-receiver) · [2.2.9 measurements](#october-12-229-measurements) · [Host comparison](#next-to-vibepollo-20) · [Wi-Fi](#on-a-real-client-over-wi-fi) · [Radeon compute](#isolating-radeon-compute) · [GPU pressure](#radeon-under-pressure) · [Input](#input-under-load) · [WGC pacing](#wgc-capture-and-pacing) · [HDR and PyroWave](#hdr-and-pyrowave-validation) · [CPU](#cpu-and-correctness-work) · [Measure your setup](#measure-your-setup)

The [post-8.0.0 profiling record](performance-post-800.md) covers AV1, stream delivery, Workstation and the renderer probes, including cases where the change made little difference.

## 3.0 results

Every row links to the method and the raw numbers in the [full record](../rust/PERFORMANCE.md).

| What | Result | Record |
| --- | --- | --- |
| Virtual display refresh with a capped game | A test picture capped at 60 fps on the virtual display, HEVC 1080p60 to a laptop, 5 minutes per setting: frame intervals more than 4 ms off 16.7 ms were 0.04 % at 1000 Hz, 0.23 % at twice and 2.22 % at four times the stream rate, with the same time from capture to send (median 2.7 to 2.9 ms). | [November 16](../rust/PERFORMANCE.md#november-16-virtual-display-refresh-and-a-capped-games-frame-spacing) |
| Frame timing record, 1080p60, loopback | Median capture to client present, measured on 3.0.0-rc.2: AV1 5.89 ms, H.264 6.92 ms, HEVC 8.37 ms, PyroWave 11.14 ms (with the probe fix). Decode medians 3.17, 3.72, 5.12 and 1.22 ms. | [rc.2 record](../rust/PERFORMANCE.md#october-26-300-rc2-against-the-published-numbers), [baselines](../rust/PERFORMANCE.md#october-23-per-frame-timing-record-baselines) |
| PyroWave with a link hint | PyroWave 1080p60 at 20 Mbps over loopback, paced as for a wired client that reports its link (as Nightjar does): median capture to client present 2.35 ms; 7.05 ms at 400 Mbps. | [November 1](../rust/PERFORMANCE.md#november-1-pyrowave-send-spread-with-and-without-a-link-hint) |
| Scene cuts encoded again | HEVC 1440p60 at 250 Mbps with 0.3 % random loss, 45 s, two runs per arm: freezes after scene cuts fell from 15 to 0. | [October 28](../rust/PERFORMANCE.md#october-28-oversize-scene-cuts-encoded-again-as-keyframes) |
| Wi-Fi pacing from the first frame | HEVC 1080p60 at 47 Mbit/s on 2.4 GHz Wi-Fi, three runs per arm: unrecoverable frames per run 61 to 15.7; median unchanged at 4.7 ms on 5 GHz. | [October 25](../rust/PERFORMANCE.md#october-25-wi-fi-pacing-hint-on-a-real-laptop) |
| Client error correction | Retroid Pocket 6 on real Wi-Fi, HEVC 1080p60 at 150 Mbps: Automatic error correction lost 14 frames over six runs without its 10 % floor and none over four runs with it. | [November 1](../rust/PERFORMANCE.md#november-1-client-error-correction-on-real-wi-fi-retroid) |
| WebRTC | AV1 1080p60, Microsoft Edge on the same PC over loopback: median glass to glass 17 ms. From a frame to its last packet with a game running: 185 µs for P frames (402 µs on 3.1.0), 1,047 µs for key frames (2,825 µs). | [WebRTC run](../rust/PERFORMANCE.md#october-25-webrtc-on-the-real-host-pacing-rtx-90-and-120-fps-4k-and-hdr-b5b), [3.1.1 notes](../rust/RELEASE_NOTES.md#new-in-311) |
| VRR-aware capture | A 120 Hz game in a 60 fps stream: median age at the encoder 4.68 to 0.25 ms, present to sent 7.27 to 3.50 ms (3.0.0-rc.2), shown frame rate unchanged. Timing the game's own frames brought the age p95 to 2.3 ms (3.71 before). | [rc.2 record](../rust/PERFORMANCE.md#october-26-300-rc2-against-the-published-numbers), [pictures](../rust/PERFORMANCE.md#october-26-vrr-claims-follow-the-games-pictures), [VRR](../rust/PERFORMANCE.md#october-24-predictive-claim-waits-under-vrr) |
| Link-rate adaptation | 75 Mbps asked of a 50 Mbit/s link: under 2 % of frames lost after the start-up (6.7 % before), the first cut within 1.6 s of the latch, and no change on an emulated 150 Mbit/s Wi-Fi link with 0.5 % loss. With the standing-queue signal added after it, the same link lost 1.17 % and 1.08 % of frames in two runs. | [Link-rate fix](../rust/PERFORMANCE.md#october-24-link-rate-false-cuts-and-the-knee-hold-link-fix), [standing queue](../rust/PERFORMANCE.md#october-24-a-lossless-standing-queue-link-fix-delay-signal) |
| Stream presets | Lowest latency makes the first keyframe 29 % smaller on HEVC and 38 to 40 % smaller on H.264. The median end to end time of the three presets was within 0.15 ms. | [Presets](../rust/PERFORMANCE.md#october-23-stream-presets-b3) |
| Slice delivery (on for 4K-size pictures since 3.2.0) | 4K60 HEVC at 80 Mbps: the picture arrives 1.3 to 1.5 ms sooner on loopback and 1.2 to 1.4 ms sooner over Wi-Fi 6E to a laptop running Nightjar desktop. Android phone at 1080p: no measurable gain, so smaller pictures go out whole; the emulated Wi-Fi run missed the 1 ms gate. By picture size on the 3.1.1 package, 4K60 HEVC arrived 1.2 to 1.3 ms sooner over loopback and 0.5 to 1.0 ms sooner paced as for a Wi-Fi client; 1440p and 1080p pictures stay whole. | [Slice delivery](../rust/PERFORMANCE.md#october-23-slice-delivery-b2-step-2f), [by picture size](../rust/PERFORMANCE.md#november-1-slice-delivery-by-picture-size) |
| Sending a large frame block by block (on by default) | 4K60 over loopback with frames of about 790 KB: the first packet leaves about 0.55 ms sooner on HEVC and AV1, and HEVC's median end to end falls 0.5 ms. PyroWave 4K60 at 600 Mbps against 3.9.0: 3.4 % of a core less host CPU and packetizing in 0.09 instead of 0.32 ms. | [November 8](../rust/PERFORMANCE.md#november-8-sending-fec-and-amf-output-after-390) |
| Beam-raced PyroWave (when the client asks) | Nightjar desktop, PyroWave 1080p60 at 399 Mbps, loopback: the picture's middle row is on screen 1.4 ms sooner (median age 5.32 to 3.93 ms). | [Beam-race gate](../rust/PERFORMANCE.md#october-24-beam-raced-pyrowave-gate-b10-step-4-opt-in-missed-its-default-on-gate) |
| Frame Warp (when Nightjar asks, 4.0.0) | Loopback, a test game that takes 50 ms to show a turn, H.264 2560x1440 at 60 fps, two runs: the picture's distance from where the mouse said it should be fell from a median of 64.9 px to 2.2 and 1.4 px (p95 184.2 to 13.4 and 10.6 px), 95.8 and 96.4 % of it removed. Its GPU passes take 0.14 to 0.16 ms a frame (median) from 1080p to 4K; present to send stayed within 0.03 ms. | [November 12](../rust/PERFORMANCE.md#november-12-frame-warp) |
| Rust engine on Android | Retroid Pocket 6, HEVC 1080p60 at 40 Mbps, four runs of 75 s per engine: median end to end 6.92 ms against 7.04 ms for the classic engine. | [Rust engine](../rust/PERFORMANCE.md#october-23-rust-engine-against-the-c-engine-on-android-b8) |
| Against 2.6.0 | 56 streams on physical and virtual displays, ABBA order: every mean picture age within 0.15 ms of 2.6.0. Wired LAN to a second PC: mean host processing 0.45 ms. | [alpha.1 gate](../rust/PERFORMANCE.md#october-22-30-alpha1-hardware-gate) |

### VRR capture age

With variable refresh, a game that runs faster than the stream can reach the encoder up to a game frame old. Since 3.0 the host waits for a fresher frame; since 8.0.2 it sends the picture closest to each even slot as it arrives. The runs below are from 3.0. They used HEVC, 2560x720, a 60 fps stream, the VRR hint on, and a scripted game at three rates, A (without the wait) against B (default), ABBA, two runs each.

| Game | Age at the encoder, median A / B | Present to sent, median A / B |
| --- | --- | --- |
| 120 Hz | 4.68 / 0.27 ms | 7.27 / 3.80 ms |
| 240 Hz | 2.53 / 0.23 ms | 4.76 / 2.83 ms |
| 60 Hz | 0.26 / 0.23 ms | 2.81 / 2.80 ms |

On 3.0.0-rc.2 the 120 Hz case measured a median age of 0.25 ms and present to sent of 3.50 ms ([rc.2 record](../rust/PERFORMANCE.md#october-26-300-rc2-against-the-published-numbers)).

The pacer times the game's own frames rather than each capture: under VRR Windows can capture each frame of a 120 Hz game two or three times, which made some claims stop waiting just before the game's next frame. With that change (3.0.0-rc.3) the 120 Hz game's age p95 is 2.3 ms (3.71 on October 24) and present to sent p95 4.7 ms (6.39), with the median unchanged ([pictures](../rust/PERFORMANCE.md#october-26-vrr-claims-follow-the-games-pictures)).

### Soak and correctness

30 minutes of HEVC 1080p60 decoded all 107,814 frames at 60.1 fps with no growth in host or encode time. A moonlight-common-c client on wired LAN to a second PC decoded every frame of a 60 second HEVC 1080p60 stream, with an arrival interval p99 of 20.9 ms.

Phones and other GPU generations are labelled in the [hardware matrix](hardware-matrix.md).

## October 17: 2.5.0 comparisons

The 2.5.0 work targets smoother recovery, more accurate downscaling and an optional capture transport. Short isolated comparisons used an RX 7900 XT; the installed service and display settings were preserved.

- **Recovery cadence:** four native-resolution HEVC runs reduced the mean gap after a keyframe from **8.44 to 5.30 ms**. All **6,941 frames decoded**, and every recovery follow-up carried a fresh source timestamp. Overall picture age did not consistently improve. This is a shorter recovery gap, with the same pacing, FEC and encoder settings.
- **Downscaling:** an independent area reference checks thin moving features, fractional ratios, aspect bars and SDR/HDR across three GPU conversion paths. Native resolution, enlargement and aligned 2× output preserve their pixels. See the detailed record for accuracy, encoded output and GPU costs.
- **Fence transport:** host-side claim duration fell from about **32 to 1.8 µs** in a two-device component fixture. Completed conversion improved about **0.06 ms** on average, with one HDR pair slower. The [installed-driver follow-up](../rust/PERFORMANCE.md#october-17-installed-driver-fence-comparison) found mixed streaming results and fewer fresh pictures in some loaded fence runs, so the option stayed off by default in 2.5. The fence ring became the default in 3.0 after the [loaded comparison of October 22](../rust/PERFORMANCE.md#october-22-fence-ring-under-gpu-load).

The [full settings, results and limitations](../rust/PERFORMANCE.md#october-17-focused-250-comparisons) distinguish recovery timing, scaler accuracy and component overhead. These measurements do not establish a market-wide ranking or input-to-display latency.

## What the numbers mean

| Metric | What it measures |
| --- | --- |
| **Render-to-decode delay / picture age** | Time from a timestamped rendered picture through independent decoding and readback. The matched host comparisons use loopback on the same PC, so they include composition, capture, encoding and client decoding, but exclude remote network transit and display time. |
| **Render-to-received** | Ends at the fixture's arrival boundary: the October 12 hardware receiver estimates completed frame assembly/enqueue, excluding decoder-queue waiting and decoding. The historical October 8 method below describes arrival at decode start. Both include network transit and clock-mapping uncertainty; neither measures display latency. Do not compare their absolute values with render-to-decode measurements. |
| **95th / 99th percentile (p95 / p99)** | The slower end of the sample: 95% / 99% of observations are at or below this delay. The matched host-comparison table averages the per-run metrics rather than pooling samples. |
| **Fresh pictures per second** | Distinct pictures received, counted from changing picture IDs. Repeated frames do not increase this count. |
| **Encoder time** | Bounded by the probe's timer. In the native AMF stream, the timer starts before capacity checking and GPU conversion submission, and ends when `QueryOutput` returns the matching encoded frame. Pending capture-copy and conversion dependencies are included; this is not hardware compression time alone. |
| **Present to sent** (console; `present_to_sent_ms` in the `stream timings` log line) | New pictures, from the capture's present stamp to the last packet handed to the socket, with the stages in between. It includes the capture, the wait for the claim and the send that Moonlight's host latency leaves out. Static repeats have no present and are not counted. See [Comparing host latency between hosts](#comparing-host-latency-between-hosts). |
| **`host_mean_ms`, `host_p95_ms`, `host_p99_ms`, `host_max_ms`** | The duration reported in Moonlight's frame header; the session API calls these `host_processing_*`. It runs from the capture/encode loop tick that produces the output to entry into packetization. Output polled asynchronously uses that poll's tick, not the original frame's submission. Packetizer backlog is included; prepared-packet queueing, packet pacing and sending are excluded. The wire value truncates to 0.1 ms and saturates at 6553.5 ms. The API keeps microsecond precision. Measurements from 2.4.7 and earlier used a different span: from the original claim to the combined packetizer/sender dequeue, including its queue. |
| **Send queue** (`stages.send_queue`; `stage_send_queue_ms` in the log) | From completed packetization through the first socket send. It includes the prepared packets' wait for the sender and its initial pacing wait. Conventional threaded output reports this separately; inline output has no separate send queue. **Present to sent** still includes all of it. |
| **Where pictures lost time** (console, **Stream details & performance**; the `stream stutter report` line at the end of a stream) | New pictures compared with the stream's own usual path, the median of the previous five-second windows, so a constant capture, encoder or send time is not a stutter. A picture at least half a frame (or 1 ms, whichever is longer) later than usual is late, and the time it lost is split over the host stages that were above their usual: the capture's age at the claim, conversion, encoding, packetizing and sending. The report names the stage with the most lost time, or none when under a millisecond was lost. The five-second windows are `delivery`, `capture`, `hold`, `claim`, `convert`, `encode_hw`, `collect`, `queue`, `packetize`, `send_queue` and `send` (`STAGES` in `rust/core/src/performance.rs`); `delivery` is the capture's present to the poll that observed it (external + poll), `capture` is our own copy, `encode_hw` is the hardware encoder's time and `collect` is the host collecting its output. The report groups them as capture, convert, encode, packetize and send. The network, the decoder and the display come after the host's last packet and are not in it; a game slower than the stream shows as repeats in the pipeline rates. With slice delivery (`video_slice_delivery`), a frame's first blocks can leave before its encoder finishes, so the split between encoding and sending is approximate; the total and the late verdict are not. |

None of these timings measures button press to visible response on a client display. Compare hosts within the same fixture, and read picture age alongside fresh-picture throughput.

## Comparing host latency between hosts

Every host reports a "host latency", but each times a different part of a frame's trip, so two hosts' figures compare only when they start and end at the same points. A new picture passes these steps: Windows presents the composed desktop; the host gets the picture (capture); it waits for its turn to be encoded (the claim); it is converted and encoded; it is packetized and its packets are sent.

| Figure | Starts | Ends | Leaves out |
| --- | --- | --- | --- |
| Moonlight's host processing latency from **Sunshine** | The capture's present stamp: Desktop Duplication's `LastPresentTime` or the WGC frame's time (`frame_timestamp` in `src/stream.cpp`) | The send thread, before packetization | Packetization and sending |
| Moonlight's host processing latency from **Vibepollo** (since April 2026) | When its capture took the frame (`host_processing_timestamp`; the present stamp when there is none) | The same | Present to pickup, packetization and sending |
| Moonlight's host processing latency from **Rubylight** 2.4.8 and later (console: **Host processing**) | Capture/encode loop tick that produces the output, or the tick polling asynchronous output | Entry into packetization | Work before that tick, packetization, prepared-packet queueing and sending |
| Rubylight's host timing reports (control message 0x5536, for a client that asks; Nightjar shows them as host latency) | The capture's present stamp; on a Rubylight display, the driver's acquire | The frame's last packet handed to the socket, with queue, encode and send split out | Nothing on the host |
| Rubylight's **Present to sent** (console; `present_to_sent_ms` in the log) | The capture's present stamp, as Sunshine's | The last packet handed to the socket | Nothing on the host, for new pictures. WGC's stamp is late, see below |

Rubylight's display driver supplies textures for host encoding. Matching Moonlight's host-processing field does not turn it into a measurement of the entire asynchronous encode: use **Encoder time** and **Present to sent** for that.

The conventional sender emits a throttled `paced video frame delayed` line for a send lasting at least two frame periods or a queue wait of one period. It records actual encoded/wire bytes, the effective pacing rate, ideal wire time, queue time, deliberate pacing waits, socket-call time and writable-buffer waits. This distinguishes a large frame serialized at a low pacing rate from a socket stall. `packet_pacing` in the session API describes the automatic pacing controller; the adaptive-bitrate and lost-keyframe limits can further lower the effective rate shown in the sender log.

Measured on the RX 7900 XT, October 15, with an isolated host streaming 2560×1440 from the 240 Hz monitor to a receiver on the same PC (two runs per case; [method, every rate and the virtual display](../rust/PERFORMANCE.md#october-15-where-host-latency-goes)). WGC here is the helper process the service uses:

| 2560×1440 at 120 fps, mean ms | Moonlight shows | Present to sent (p99) | Of which capture |
| --- | ---: | ---: | ---: |
| HEVC, Desktop Duplication, idle | 3.3 | 4.3 (7.5) | 0.7 |
| HEVC, WGC, idle | 3.2 | 4.4 (8.4) | 0.7 + about 2 hidden |
| AV1, Desktop Duplication, idle | 3.0 | 3.8 (4.7) | 0.6 |
| AV1, WGC, idle | 2.9 | 3.8 (8.5) | 0.5 + about 2 hidden |
| HEVC, Desktop Duplication, GPU load | 3.5 | 5.6 (10.3) | 0.6 |
| HEVC, WGC, GPU load | 3.2 | 7.5 (14.6) | 1.5 + more hidden |
| AV1, Desktop Duplication, GPU load | 3.8 | 6.4 (9.8) | 0.6 |
| AV1, WGC, GPU load | 3.0 | 6.2 (11.2) | 1.0 + more hidden |

- **Idle, Present to sent is 0.8–2.4 ms above what Moonlight shows**, about 1 ms at 120 fps. Most of both is the encode (2.6–3.1 ms). Capture adds about 0.6 ms with Desktop Duplication, the wait for the claim 0–1.7 ms (most at 60 fps) and packetization 0.1–0.2 ms; on loopback sending adds almost nothing. On a real network the paced send adds about the frame's size over the pacing rate.
- **WGC's stamp is late.** For 47–99% of idle frames, WGC's frame time was later than the frame's arrival at the host. Rubylight then uses the arrival, so WGC's capture stage reads low. Against Desktop Duplication, the receiver's render-to-received times put the hidden part at about 2 ms idle on the 240 Hz monitor and about 1 ms on a virtual display. Add it to WGC's Present to sent before comparing with another host.
- **Under GPU load the time goes to waiting.** The wait for the claim grows to 1–4.5 ms at 60 and 120 fps (0.2–1.6 ms at 240), and WGC's pictures arrive later. Desktop Duplication hands the host a picture before DWM's GPU work on it has finished ([October 12 diagnosis](../rust/PERFORMANCE_WORK.md#av1-host-processing-p95-diagnosis-october-12)); under load that work waits behind the game's, and Desktop Duplication's encode stage grows by up to 1.1 ms instead. Moonlight's figure stays near 3–4 ms because it covers none of the waiting before the claim.

## October 15: 2.4.0 to an Intel receiver

Rubylight 2.4.0, installed, streamed the Desktop app on a per-device virtual display (extended layout, captured through Rubylight's display driver) over gigabit Ethernet to the [independent receiver](../rust/tests/moonlight_client.c) on an Intel NUC (i5-8259U, Iris Plus 655), decoding on Quick Sync through VA-API. The host was the RX 7900 XT while a game ran on it; the virtual desktop itself was still, so most frames sent were repeats.

| 1920×1080 at 60 fps, 20 Mbps | Frames received / decoded | Failures | Moonlight host processing, mean / p95 | Receiver decode, mean |
| --- | ---: | ---: | ---: | ---: |
| HEVC, 30 s | 681 / 681 | 0 | 2.6 / 3.4 ms | 17.9 ms |
| H.264, 15 s | 385 / 385 | 0 | 2.9 / 3.6 ms | 16.5 ms |
| HEVC 10-bit HDR (BT.2020/PQ), 15 s | 378 / 378 | 0 | 2.9 / 4.6 ms | 20.4 ms |

- **Capture through the driver takes 0.2 ms** (p95 0.3 ms), from the driver's acquire to the host holding the frame, against about 0.9 ms through WGC on a virtual display ([October 15](../rust/PERFORMANCE.md#october-15-where-host-latency-goes)). Each stream had its first picture from the driver's retained frame about 0.5 s after launch, and the HDR stream kept running through a swap-chain replacement when the display switched to HDR.
- **What is left is the encode.** For new pictures on the final build: capture 0.22 ms, convert 0.26 ms, AMF HEVC encode 2.43 ms (p95 3.12 ms), packetization 0.03 ms. Moonlight's host processing, which starts at the claim, read 2.69 ms mean and 3.63 ms p95 for them; present to sent read 3.54 ms, the difference being capture and the wait for the claim.
- **The release check passed** on the published installer: H.264, HEVC, AV1, HEVC with VRR, with keyframe requests, at 2560×1440 and 120 fps (plain and launched as Artemis's Warp does) and PyroWave SDR and HDR 4:4:4 all held their rate (60.05–60.12 and 120.12–120.13 fps) through an isolated host on loopback, with no decode failures. The protocol checks, the display self-test and the install passed too. Results: [`VALIDATION.json`](https://github.com/RamazanKara/Rubylight/releases/download/v2.4.0/VALIDATION.json).
- **Limits.** The table's runs used the first 2.4.0 build, whose Moonlight field started a new picture at its present stamp; most frames were repeats, which start at the claim either way. One run per case, beside a game, on a still desktop: the waits for the claim are those of rare new pictures, not of a moving stream. The NUC has no AV1 decoder, so AV1 was not part of this check.

## October 12: 2.2.9 measurements

Native virtual-HDR capture passed **28/28 stream and timing checks** across DDX and WGC, plus **4/4 HDR pixel checks**. The table below gives the **DDX** results: arithmetic means of two runs' statistics, measured from a timestamped rendered picture through local hardware decoding. It excludes remote network transit and display time.

| Rubylight 2.2.9, October 12 | Picture age mean / p95 / p99 (ms) | Fresh pictures/s | Host mean (ms) |
| --- | ---: | ---: | ---: |
| Under GPU load, 1968×2184 HEVC HDR 120 fps | **14.34 / 16.03 / 18.15** | 119.99 | 3.35 |
| Under GPU load, 1968×2184 AV1 HDR 120 fps | **13.65 / 18.00 / 18.95** | 119.98 | 5.25 |
| Under GPU load, 1920×1080 HEVC HDR 60 fps | **10.64 / 18.27 / 18.58** | 60.00 | 2.24 |
| Idle, 1968×2184 HEVC HDR 120 fps | 9.65 / 10.87 / 12.16 | 119.99 | 3.30 |
| Idle, 1968×2184 AV1 HDR 120 fps | 10.50 / 11.26 / 11.61 | 120.00 | 3.03 |
| Idle, 2560×1440 HEVC HDR 120 fps | 9.38 / 9.89 / 10.19 | 120.00 | 2.97 |
| Idle, 1920×1080 HEVC HDR 60 fps | 10.09 / 10.56 / 10.76 | 60.00 | 2.14 |

![Rubylight 2.2.9 October 12 and unchanged Vibepollo 2.0 October 8 mean and p95 picture age under GPU load, with different physical desktop conditions.](media/gaming-latency.svg)

**Different dates and physical desktop conditions.** The RX 7900 XT and 120 Hz virtual HDR source are retained; the physical desktop in these runs is **5120×1440 SDR at 240 Hz**, versus **2560×1440 at 120 Hz** on October 8. The loaded native rows request 80 Mbps and use the 60 fps-capped synthetic GPU load. Bars from different days do not establish a matched improvement. The original matched October 8 tables below remain unchanged. [Native runs, source validation and capture scope →](../rust/PERFORMANCE_WORK.md#native-virtual-hdr-headline-streams-october-12)

The AV1 host p95 was **8.4 ms in both morning repeats**. A [25-run follow-up](../rust/PERFORMANCE_WORK.md#av1-host-processing-p95-diagnosis-october-12) traced the slow frames to unfinished DWM graphics work behind DDX's producer-ready GPU fence, before compute copying and compression. Same-condition released-binary controls reproduced a slow tail on rc.24 as well as 2.2.9, and changing the load cadence shifted the slow-frame phase with it. An [earlier-signal experiment](../rust/PERFORMANCE_WORK.md#dwm-dependency-and-early-signal-experiment) and a [post-publication frame hold](../rust/PERFORMANCE_WORK.md#ddx-post-publication-hold-experiment) did not consistently improve picture age or shorten the slow producer waits, so neither was adopted. The original measurements above remain intact; the follow-up identifies a capture-dependency delay rather than a demonstrated persistent release regression.

The separate SDR VRR capture sweep has **20 valid requested-mode phases** and **12 unavailable phases** whose observed Windows refresh rates differed from the requested modes. Their timings are excluded rather than relabelled. The historical private HDR/RTSS source is unavailable.

The [October 12, 2026 release record](../rust/PERFORMANCE.md#october-12-rubylight-229-released-package-refresh) includes **81/81 repeat-frame encoder cases**, CPU/GPU conversion, FEC, packet, wait/input/ENet and PyroWave checks. The [32 current-default AMF quality cases](../rust/PERFORMANCE_WORK.md#current-amf-default-quality) and [116 settings variants](../rust/PERFORMANCE_WORK.md#current-amf-quality-settings-comparison) all encoded and scored **180 frames per case**. Passing means successful execution and scoring, not a minimum quality score. Settings readback was verified in 106 variants; it was unavailable for ten high-motion-boost requests. HDR quality here uses SDR clips converted to HDR, not native HDR capture.

The [AMF property sweeps](../rust/PERFORMANCE.md#retained-amf-property-sweeps-october-12) passed **1,018/1,030 probes**: 30/30 low-latency, 280/280 rate-control and 708/720 split-frame cases. All 12 failures used HEVC or AV1 4K SDR at 60 fps/80 Mbps with preanalysis enabled: ten did not complete the measured frames, and two reported 181 completed frames for 180 timing samples. Passing checks completion and accounting; it does not establish a latency target or prove that every optional setting applied. These synthetic encoder and clip-quality probes exclude capture, network, decoding and display timing.

The stream refresh passed **36/36 short release streams** and **12/12 static-keyframe checks**. Both **4K120 HEVC** runs and both **5120×1440 at 240 FPS** saturation attempts failed the unchanged stream gates. The separate [audio/load/outage batch](../rust/PERFORMANCE_WORK.md#audio-under-load-and-80-ms-outage-recovery) passed **6/11 full-stream checks**, while **all 11 kept continuous audio with zero source underruns**. [Per-run measurements and failures →](../rust/PERFORMANCE_WORK.md#rubylight-229-short-release-streams-2026-10-12)

Those earlier short-stream batches used the physical **5120×1440 SDR display at 240 Hz**; their HDR output is SDR conversion. Conventional streams use a loopback software decoder, and PyroWave uses Vulkan decode with CPU readback. Their scope differs from the new native-HDR results above and the historical host comparison below.

In the [eight 90-second loss checks](../rust/PERFORMANCE_WORK.md#ninety-second-control-and-20-ms-outage-streams), all four controls passed and all four injected-outage runs failed the normal gap gates. [Both 120-second audio streams](../rust/PERFORMANCE_WORK.md#two-minute-decoded-audio-continuity-and-video-windows) passed, with **24/24 continuous audio windows**. The short soak passed **64/67 cases**: three GPU-load cases failed fresh-picture delivery, while all 52 reconnect/churn cases, eight codec switches and helper recovery passed. Host working set, handle and thread growth checks passed. The [GPU-memory follow-up](../rust/PERFORMANCE_WORK.md#gpu-memory-counter-follow-up-october-12) reproduced the rising process counter as a reporting artifact: all 30 HEVC reconnects passed, while RX 7900 XT dedicated usage returned from **2.664 GB before launch to 2.659 GB after 30 seconds idle**. No sustained VRAM growth was observed in that focused test; it does not establish every path as leak-free. [Detailed soak results and scope →](../rust/PERFORMANCE_WORK.md#short-soak-switching-reconnects-and-wgc-helper-recovery)

The real Radeon 780M Wi-Fi receiver passed **20/20 stream checks**: 12 HDR-output conversion runs and eight SDR control/recovery runs, including four injected-outage cases. **19/20 calibrated timing records** passed exact source-ID/timestamp validation; AV1 HDR 1080p60 run 2 remains unavailable because three barcode timestamps disagreed with the source ledger. This independent D3D11VA receiver measures render-to-assembly/enqueue timing, excluding decoder queueing, decoding and display. [Per-repeat Wi-Fi timing, recovery and clock scope →](../rust/PERFORMANCE_WORK.md#real-wi-fi-hardware-receiver-streams-october-12)

Official **Moonlight 6.2.0** completed two **165-second 1080p60 HEVC SDR sessions requesting 80 Mbps** on the Radeon 780M laptop over Wi-Fi. Both reported **59.99 FPS rendering**; host counters measured **60.002 / 59.998 FPS** over separate **119.329 / 119.304-second** windows. Client decode averages were **0.59 / 0.50 ms**, queueing **0.02 / 0.02 ms**, and rendering **0.48 / 0.47 ms**. These endpoints and windows differ: do not add them or infer full picture age. Both wrappers failed their immediate exit check; later checks confirmed natural exit, with settings and pairings preserved. [Stock results and cleanup evidence →](../rust/PERFORMANCE_WORK.md#stock-moonlight-620-over-wi-fi-october-12)

## Next to Vibepollo 2.0

**In the October 8, 2026 rc.24 comparison, p95 picture age under game-like GPU load was 43% lower in HEVC and 48% lower in AV1.** Average picture age fell by 7.4 ms for both codecs. These matched results are separate from the October 12 chart above.

### Test setup

| Kept the same | Recorded setup |
| --- | --- |
| Hardware | AMD Radeon RX 7900 XT; host and independent hardware-decoding client on the same PC. |
| Stream | 1968×2184, 120 fps HDR, 80 Mbps requested; native AMF at ultra-low latency. The 1440p idle check requested 50 Mbps. |
| Capture and displays | Desktop Duplication on both hosts; Extended layout, 120 Hz virtual HDR display, physical monitor at 2560×1440/120 Hz. |
| GPU load | Synthetic `gpu_load 45 1000 60 200`, capped at 60 fps to leave room for the client's decoder. This is a repeatable game-like load, not a benchmark of a retail game. |
| Builds and repeats | Rubylight 2.0.0-rc.24 and the pinned Vibepollo 2.0 baseline; two alternating runs per host and codec, October 8, 2026. |
| Measurement | Rendered timestamp through independent decoding/readback over loopback. Each cell averages the corresponding per-run metrics. |

### Results

Picture age, average / p95 / p99. Host processing is shown separately and is not the basis for the percentage improvement: the implementations' host counters do not cover exactly the same work. The comparison isolates the hosts from a remote network, but includes the local client's decoding. Rubylight's automatic capture now uses direct driver push on its own virtual displays and WGC on other displays; these tests deliberately used DDX on both hosts.

| | Rubylight rc.24 | Vibepollo 2.0 |
| --- | ---: | ---: |
| **Under GPU load**, 1968×2184 AV1 HDR 120 fps | **17.15 / 18.96 / 22.18 ms**, host 3.1 ms | 24.53 / 36.77 / 38.05 ms, host 7.4 ms |
| **Under GPU load**, 1968×2184 HEVC HDR 120 fps | **19.61 / 21.56 / 23.10 ms**, host 3.4 ms | 26.96 / 37.62 / 39.25 ms, host 8.3 ms |
| No GPU load, 1968×2184 AV1 HDR 120 fps | **17.42 / 18.10 / 18.62 ms** | 18.88 / 19.54 / 19.90 ms |
| No GPU load, 1968×2184 HEVC HDR 120 fps | **17.81 / 18.94 / 19.56 ms** | 19.97 / 20.43 / 20.87 ms |
| No GPU load, 2560×1440 HEVC HDR 120 fps | 17.09 / 17.99 / 18.46 ms | 17.19 / 17.68 / 17.93 ms |

At 1968×2184, average picture age was 1.5–2.2 ms lower without the load and **7.4 ms lower for both codecs under load**. The p95 reduction was 16.06 ms (43%) for HEVC and 17.81 ms (48%) for AV1. Rubylight delivered 117–120 fresh pictures a second; Vibepollo delivered 103–118 in HEVC and 106–111 in AV1. At 1440p without the load, the two were effectively equal; at 1080p60 they were close. [All rows, including 1080p60 →](../rust/PERFORMANCE_WORK.md#rc24-against-vibepollo-20-on-the-same-gpu)

**Scope and limitations.** Two runs per cell on one Radeon establish this comparison, not a guarantee for every GPU, game or client. The capped load avoids starving the loopback client's hardware decoder. At this AV1 size, AMD produces a padded 1984×2186 coded frame; the source record documents the size-check limitation. Network transit, client display refresh and input-to-display response require separate measurements.

### Earlier stress comparison

An earlier whole-host comparison on October 4 showed the same pattern at a heavier load. It used **Vibepollo 2.0** and Rubylight 2.0.0-rc.2 with the same settings: native AMF at ultra-low latency, DDX and realtime GPU priority on both. 1080p60 HEVC HDR, 20 Mbps requested, controlled GPU load; arithmetic means of three alternating runs per host on October 4, 2026.

| Under controlled GPU load | Vibepollo 2.0 | Rubylight |
| --- | ---: | ---: |
| Average render-to-decode delay | 96.4 ms | **42.4 ms** |
| Mean per-run 95th-percentile delay | 137.0 ms | **56.5 ms** |
| Fresh pictures per second | 23.9 | **51.4** |
| Game frame rate beside the host | 176.7–177.4 fps | 173.8–174.9 fps |

The idle comparison measured 16.0 ms versus 13.8 ms. Most of the loaded gap is not the compute path: with compute off, Rubylight still delivered about 57 fresh pictures a second beside the same load in an earlier batch, and the [same-build comparison](#isolating-radeon-compute) puts the compute gain at 7.5 ms. Vibepollo handed its native AMF encoder about 24 frames a second, and the encoder logged that its output had not caught up. Rubylight's author contributed that encoder to Vibepollo ([Vibepollo #342](https://github.com/Nonary/Vibepollo/pull/342)).

[Baseline revision, workload and recorded runs →](../rust/PERFORMANCE.md#against-vibepollo-20)

## On a real client over Wi-Fi

The [October 12, 2026 2.2.9 hardware-receiver matrix](../rust/PERFORMANCE_WORK.md#real-wi-fi-hardware-receiver-streams-october-12) completed 20/20 ordinary receiver checks with 19 valid calibrated timing records. It uses a physical SDR source, including SDR-to-HDR output conversion, and an assembly/enqueue arrival boundary. Its 1.177 ms clock-fit diagnostic is not a confidence interval or proven error bound. The following October 8 values retain their original source, method and date; no new before/after delta is inferred.

The rc.24 host on Ethernet streamed to a client on **5 GHz Wi-Fi**, decoding in hardware. The client's clock was synchronised to the host with 200 ms pings (offset error about ±0.6 ms), so each rendered picture's age is measured on arrival. HDR on every row, one 30-second run per row on October 8, 2026.

| Render to received, average / p95 / p99 | Fresh pictures per second | Host time |
| --- | ---: | ---: |
| 1968×2184 AV1, 120 fps, 80 Mbps: **13.54 / 14.33 / 14.93 ms** | 120.0 | 3.0 ms |
| 1968×2184 HEVC, 120 fps, 80 Mbps: 14.13 / 14.97 / 15.90 ms | 120.0 | 3.7 ms |
| 2560×1440 AV1, 120 fps, 50 Mbps: 13.34 / 14.15 / 16.12 ms (repeat 13.28 / 14.07 / 15.63 ms) | 120.0 | 2.8 ms |
| 2560×1440 HEVC, 120 fps, 50 Mbps: 13.67 / 14.69 / 19.87 ms | 120.0 | 3.1 ms |
| 1920×1080 AV1, 60 fps, 20 Mbps: 12.91 / 15.05 / 17.89 ms | 60.6 | 2.2 ms |
| 1920×1080 HEVC, 60 fps, 20 Mbps: 12.99 / 14.15 / 16.62 ms | 60.5 | 2.4 ms |

"Received" is when the client starts decoding a fully received picture; hardware decoding adds well under a millisecond. Every row received all pictures, with zero decode failures.

With Moonlight on the same Wi-Fi link:

- **AV1 1440p120:** 119.7 fps, no loss, no frozen picture.
- **AV1 loss recovery:** with the host dropping 20 ms of video every 1.5 s for 90 s at 50 Mbps, all **59 of 59 lost frames were recovered without a keyframe**, at 117.7 fps and 2.7 ms host processing.
- **Moonlight's own statistics:** host processing 2.6–3.6 ms, network 1–3 ms, decode 0.3–0.7 ms, at 118–121 fps.

[Method, clock sync and every run →](../rust/PERFORMANCE_WORK.md#october-8-real-client-picture-age-over-wi-fi-rc24-laptop)

## Isolating Radeon compute

This separate test changes one setting in the **same Rubylight build**: compute off versus compute on. DDX, 1080p60 HEVC HDR, controlled GPU load; arithmetic means of two runs per path on October 4, 2026.

| Render-to-decode delay | Compute off | Compute on |
| --- | ---: | ---: |
| Average | 41.0 ms | **33.5 ms** |
| Mean per-run 95th percentile | 54.4 ms | **42.3 ms** |

This isolates the benefit of moving frame preparation onto compute. The whole-host result above includes the combined implementation. [Queue placement and synchronization](architecture.md#the-radeon-frame-path) explain the change.

[Same-build runs and component probes →](../rust/PERFORMANCE.md#1080p-at-60-fps)

## Radeon under pressure

Two separate October 7 tests on the RX 7900 XT target frame preparation and encoder queueing under pressure. Each compares the change with the code before it; the timings cover different boundaries and should not be added together.

| | Before | After |
| --- | ---: | ---: |
| **PyroWave repeat-frame processing under synthetic GPU load**, 1080p HDR 4:4:4 | 5.7 ms | **0.55 ms** |
| Same PyroWave processing probe, paced at 120 fps | 4.62 ms | **0.71 ms** |
| **Encoder saturated** (5120×1440 HEVC, 240 fps requested), present to send | 42.7 ms | **11.1 ms** |
| Encoder saturated, 99th percentile | 45.9 ms | **13.3 ms** |

The PyroWave probe measures repeat-frame processing through colour conversion and encoding; it excludes capture, transport, decoding and display. Moving conversion onto Radeon compute removed waiting behind the synthetic load's graphics work. Idle repeat-frame processing stayed at 0.47 ms, and the output planes were byte-identical. This is not a 0.55 ms end-to-end stream result.

The encoder-queue test compared rc.18 with rc.19 at 150 Mbps, with two alternating runs each. Limiting pictures in flight to two reduced stale frames waiting for the saturated encoder; throughput stayed at 220 fps in both builds.

[PyroWave runs →](../rust/PERFORMANCE.md#october-7-pyrowave-conversion-on-the-compute-queue) · [Encoder queue runs →](../rust/PERFORMANCE.md#october-7-two-frames-in-the-encoder)

**Earlier AMF low-latency measurements.** With the default ultra-low-latency usage, the driver already applies its internal low-latency mode and AV1's lowest latency; forcing them changed neither encode time nor output size, so they stay on Driver default. [When forcing them helps →](configuration.md#capture-and-video)

## Input under load

Every client's input passes through one host thread. Recent changes give virtual controllers a thread of their own, let the input thread keep its multimedia priority boost, and send the keyboard and mouse input of one network pass to Windows in one call. October 7, 2026:

| | Before | After |
| --- | ---: | ---: |
| Mouse move behind a controller update, CPU-bound load on every core, worst case | 287 ms | **2.0 ms** |
| Input packet to the input thread beside time-critical threads on every core, median | 3.5 ms | **17 µs** |

Smaller changes take a few tens of microseconds off every input packet (the network acknowledgement goes out after the input is applied) and remove 2–18 ms pauses at a stream's first input and while its display is created or renamed.

[Method and all runs →](../rust/PERFORMANCE.md#october-7-input-on-the-control-thread)

**Rumble and touch, November 8.** An Xbox 360 (ViGEmBus) pad now gets every rumble change as it happens: at 500 changes a second all 3000 were forwarded in a median 0.065 ms, where the build before forwarded about a quarter at 6.6 ms and, in that run, never the final stop. A two-finger pinch reaches Windows as one touch frame per pass instead of 2 to 4, in 28 to 34 µs instead of 49 to 145 µs. Over a loopback stream, mouse input took a median 0.14 to 0.15 ms from the first packet read to Windows. [Method and all runs →](../rust/PERFORMANCE.md#november-8-gamepad-feedback-touch-and-input-under-load)

## WGC capture and pacing

**Automatic** capture uses direct driver push on Rubylight's virtual displays and WGC on other displays, and supported Radeon streams use compute by default. A game faster than the stream is taken at even slots, placed where its pictures are freshest.

In an earlier controlled local 720p60 AV1 comparison, a first form of this pacing delivered **59.862–60.000 fresh pictures/s**, versus **57.650**, and reduced estimated source-presentation-to-software-decode age by about **3.8 ms on average**. The default-path SDR check recorded **59.999 fresh pictures/s**.

These WGC results use a different fixture from the DDX comparisons above. The full record includes slower sources, 120 FPS operation, helper recovery and GPU saturation.

[Pacing comparisons](../rust/PERFORMANCE.md#guarded-ab-stress-and-compatibility-checks) · [Default-path checks](../rust/PERFORMANCE.md#hdr-state-correction-and-current-sdr-validation)

## HDR and PyroWave validation

The table retains the earlier validation runs linked below. The [October 12 release results](#october-12-229-measurements) record the new native-HDR checks and the failed 4K120 stream attempts separately.

| Check | Recorded result | What was inspected |
| --- | --- | --- |
| **Native HEVC and AV1 HDR** | **5,173 / 5,173 frames decoded** across four runs | 720p60 FP16 virtual-HDR capture, decoded BT.2020/PQ, reference colours and display restoration. |
| **PyroWave HDR 4:4:4 transport** | **2,357 / 2,357 frames decoded**, zero video/audio decode errors | 1080p/120 encrypted transport, profile/HDR control state and independent vendor decoding. |
| **Moonlight** | Ten codec/reconnect sessions | H.264, HEVC, AV1, HEVC HDR and AV1 HDR, two connections each at 720p60. |
| **HDR over Wi-Fi** | All six HDR streams (1968×2184, 1440p120, 1080p60; HEVC and AV1) negotiated 10-bit and decoded in hardware | 10-bit P010, BT.2020 and PQ on every row. |
| **4K HDR** | HDR streaming at 3840×2160, 120 Hz, HEVC | The client receives the HDR state once per stream ([#11](https://github.com/RamazanKara/Rubylight/issues/11)). |

The native HDR tests include four reference-frame pixel dumps. Their per-channel mean error is below 0.51 ten-bit code values.

PyroWave streams carry 10-bit 4:4:4, validated here with encrypted 1080p/120 transport and independent decoding.

[Native HDR evidence](../rust/PERFORMANCE.md#final-native-virtual-hdr-pixels-excluding-physical-panel-calibration) · [PyroWave transport](../rust/PERFORMANCE.md#vibepollo-20-pyrowave-transport)

## CPU and correctness work

Video error correction uses **21–29% less CPU time** than the original C++ implementation on the recorded video blocks, with byte-identical parity. [FEC sources and reproduction](../rust/PERFORMANCE.md#controlled-comparison-with-the-original-c-fec) keep this component result separate from stream latency.

The [Windows workflow](../.github/workflows/rust-windows.yml) runs the Rust and release-script tests, web-console checks, formatting and Clippy for relevant code changes. Documentation-only changes run the [Pages build](../.github/workflows/pages.yml). These checks validate software and documentation; they do not replace hardware measurements. [Build and validation guide](building.md#development-checks).

## Measure your setup

Start with the [troubleshooting guide](troubleshooting.md) to collect the actual capture backend, codec, stream settings, GPU/driver, network type and client statistics. Compare one setting at a time with the same source motion and game load.

For development, the [full record](../rust/PERFORMANCE.md#reproduce-on-another-machine) documents capture/encode probes, picture-ID fixtures and independent decoding. Use a release build and record display restoration for fixtures that change the display layout.

To compare static-screen recovery, build the independent receiver, set `BUTTERPOLLO_TEST_IDR_PROBE=10` and run `python rust/tests/interop.py C:\path\to\artifacts hevc 1920 1080 60 25 20000 1` against each [isolated test host](../rust/PERFORMANCE.md#reproduce-on-another-machine). Keep the desktop still: no motion probe, `BUTTERPOLLO_TEST_REQUIRE_MOTION` or `BUTTERPOLLO_TEST_MIN_FPS`. After `BUTTERPOLLO_TEST_WARMUP_SECONDS` (default 2), `LiRequestIdrFrame` requests are at least 1.5 seconds apart, with one outstanding request. Allow an explicit duration of at least warm-up + N × 1.5 seconds. `IDR_PROBE` summarizes request-to-fully-assembled-IDR latency; `<BUTTERPOLLO_TEST_TIMING_CSV>.idr.csv` (default `idr-probe.csv`) records request, arrival and decode-completion times on Moonlight's local monotonic clock. Missing values are −1 and incomplete probes fail. Use identical fixture settings for both hosts; unset the probe variable for normal behavior.
