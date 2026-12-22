//! Bound packet bursts without accumulating a catch-up burst after a late send.
use std::time::{Duration, Instant};

mod recv_burst;
mod refusal;
pub use recv_burst::{RecvBurst, recv_burst_limit_bytes, recv_burst_suits};
pub use refusal::{
    REFUSAL_CARE, SendRefusal, recovery_cap_after_refusal, recovery_pace_after_refusal,
};

/// Whether to pace as a Wi-Fi route: the host's own route is wireless, or the
/// client says its route to the host is (`x-rl-video[0].clientWireless:1`).
/// The host cannot see a client behind an access point; absent means unknown.
pub fn route_is_wireless(host_route_wireless: bool, client_wireless: bool) -> bool {
    host_route_wireless || client_wireless
}

/// The route ceiling, before startup and loss-responsive pacing. Wired/unknown
/// routes allow up to 800 Mbps. Confirmed Wi-Fi retains three times the
/// encoder bitrate, allowing at least 25% headroom above packetized demand.
/// Explicit limits retain the stream-bitrate floor, subject to the physical link.
pub fn rate_bps(
    configured_kbps: i64,
    stream_kbps: u32,
    link_bps: u64,
    wireless: bool,
    needed_bps: u64,
) -> u64 {
    rate_bps_for_client(
        configured_kbps,
        stream_kbps,
        link_bps,
        wireless,
        needed_bps,
        0,
    )
}

/// [`rate_bps`] with the client's own link (`x-ss-video[0].pyrowaveLinkMbps`,
/// zero when it reports none, as stock Moonlight does). The cap is 4/5 of the
/// slower of the two NICs: a 1 GbE client stays at 800 Mbps, a 100 Mbps
/// client gets 80, so its first keyframe is not sent faster than its port.
pub fn rate_bps_for_client(
    configured_kbps: i64,
    stream_kbps: u32,
    link_bps: u64,
    wireless: bool,
    needed_bps: u64,
    client_link_bps: u64,
) -> u64 {
    rate_bps_following_client(
        configured_kbps,
        stream_kbps,
        link_bps,
        wireless,
        needed_bps,
        client_link_bps,
        false,
    )
}

/// Default for `pacing_follow_client_link`: both PyroWave and conventional codecs
/// follow confirmed >1 GbE wired client links by default (4/5 for conventional,
/// 95% for PyroWave), while stock Moonlight (no client link hint), 1 GbE links,
/// and Wi-Fi retain their conservative 800 Mbps / Wi-Fi ceilings.
pub fn follow_client_link_default(_pyrowave: bool) -> bool {
    true
}

/// [`rate_bps_for_client`], and with `follow_client_link`
/// (`pacing_follow_client_link`) a wired route whose host link is known and
/// whose client reported its own is no longer held to 800 Mbps: its ceiling
/// is 4/5 of the slower link, as PyroWave follows the client's report.
pub fn rate_bps_following_client(
    configured_kbps: i64,
    stream_kbps: u32,
    link_bps: u64,
    wireless: bool,
    needed_bps: u64,
    client_link_bps: u64,
    follow_client_link: bool,
) -> u64 {
    let host_link_bps = link_bps;
    let wired_ceiling = if follow_client_link && link_bps > 0 && client_link_bps > 0 {
        (link_bps.min(client_link_bps).saturating_mul(4) / 5).max(800_000_000)
    } else {
        800_000_000
    };
    let link_bps = match (link_bps, client_link_bps) {
        (0, client) => client,
        (host, 0) => host,
        (host, client) => host.min(client),
    };
    let requested = if configured_kbps > 0 {
        (configured_kbps as u64)
            .saturating_mul(1000)
            .max(u64::from(stream_kbps) * 1100)
    } else if wireless {
        (u64::from(stream_kbps) * 3000)
            .max(needed_bps.saturating_add(needed_bps / 4))
            .clamp(1_000_000, 800_000_000)
    } else {
        wired_ceiling
    };
    if link_bps > 0 {
        let cap = link_bps.saturating_mul(4) / 5;
        let mut floor = client_floor_bps(stream_kbps, host_link_bps, client_link_bps);
        // Only relax the client's 4/5 margin for automatic pacing when
        // packet headers and parity still fit the measured path. A slower
        // host port, an infeasible stream and a manual limit keep their caps.
        if configured_kbps <= 0 && floor > 0 && needed_bps <= link_bps {
            floor = floor.max(needed_bps);
        }
        requested.min(cap.max(floor)).max(1)
    } else {
        requested
    }
}

/// Granted client UDP receive buffers at or above this size (1 MiB) fit full
/// 4K60 keyframes without overflowing and receive zero throttling or added
/// latency (Rubylight#144). Smaller buffers (`< 1024 KiB`, e.g. 256 KiB Android
/// TV boxes in `nightjar#268`) remain shaped to avoid socket-queue drops.
pub const SMALL_RECV_BUF_THRESHOLD_KIB: u32 = 1024;

/// Receive-thread scheduling window over which a constrained client socket
/// buffer (`< SMALL_RECV_BUF_THRESHOLD_KIB`) must absorb a paced burst without
/// overflowing (at 75% buffer fill). At 256 KiB (typical constrained Android TV
/// `SO_RCVBUF`, `nightjar#268`) this shapes bursts to ~98 Mbps so 500 KB
/// keyframes cannot overflow the 256 KiB kernel buffer; at `>= 1024 KiB` (e.g.
/// wired Shield TV Pro) full route pacing applies with zero artificial cap.
pub const RECV_BUF_DRAIN_WINDOW: Duration = Duration::from_millis(16);

/// Leave a quarter of a constrained socket free for packets still in flight.
/// Use the same wire-byte allowance for the send rate and recovery pictures.
fn recv_buf_burst_bytes(recv_buf_kib: u32) -> Option<u64> {
    (1..SMALL_RECV_BUF_THRESHOLD_KIB)
        .contains(&recv_buf_kib)
        .then(|| u64::from(recv_buf_kib) * 1024 * 3 / 4)
}

/// Maximum burst-pacing rate in bps for a client that reported a small granted
/// UDP receive buffer (`x-rl-video[0].recvBufKiB`), or `None` when unknown (`0`)
/// or healthy (`>= SMALL_RECV_BUF_THRESHOLD_KIB`). Never drops below the
/// stream's own steady-state wire demand (with 12.5% headroom / 1.1x encoder
/// bitrate floor) so ordinary P-frames never queue on the host.
pub fn recv_buf_pace_cap_bps(recv_buf_kib: u32, stream_kbps: u32, needed_bps: u64) -> Option<u64> {
    let burst = recv_buf_burst_bytes(recv_buf_kib)?;
    let window_ms = RECV_BUF_DRAIN_WINDOW.as_millis().max(1) as u64;
    let budget_bps = burst * 8_000 / window_ms;
    let floor_bps = needed_bps
        .saturating_add(needed_bps / 8)
        .max(u64::from(stream_kbps).saturating_mul(1100))
        .max(1_000_000);
    Some(budget_bps.max(floor_bps))
}

/// Applies [`recv_buf_pace_cap_bps`] to `pace_bps` unless the user set an
/// explicit `configured_kbps` manual pacing override. Healthy buffer clients
/// (`recv_buf_kib == 0 || >= SMALL_RECV_BUF_THRESHOLD_KIB`) are returned
/// completely untouched.
pub fn apply_recv_buf_pace_cap(
    pace_bps: u64,
    configured_kbps: i64,
    recv_buf_kib: u32,
    stream_kbps: u32,
    needed_bps: u64,
) -> u64 {
    if configured_kbps > 0 {
        return pace_bps;
    }
    match recv_buf_pace_cap_bps(recv_buf_kib, stream_kbps, needed_bps) {
        Some(cap) => pace_bps.min(cap).max(1),
        None => pace_bps,
    }
}

/// Caps a single segmented UDP send batch to at most 1/8 of a constrained
/// client's granted `SO_RCVBUF` so one burst cannot consume a large share of
/// the kernel receive queue instantaneously. Leaves healthy large-buffer and
/// unknown clients completely untouched.
pub fn recv_buf_batch_cap(recv_buf_kib: u32, maximum: usize) -> usize {
    if recv_buf_kib == 0 || recv_buf_kib >= SMALL_RECV_BUF_THRESHOLD_KIB {
        return maximum;
    }
    let limit = (recv_buf_kib as usize).saturating_mul(1024) / 8;
    maximum.min(limit.max(1024))
}

/// Multiple of stream encoder bitrate used as the burst-pacing ceiling when a
/// wireless client reports no link speed (`client_link_mbps == 0`), keeping
/// clean Wi-Fi sessions from ratcheting up to wired port speeds.
pub const WIRELESS_UNKNOWN_LINK_MULTIPLIER: u64 = 4;

/// Ceiling for automatic burst pacing on a wireless client with an unknown
/// downstream link: at most `WIRELESS_UNKNOWN_LINK_MULTIPLIER` times the
/// encoder bitrate (or the 1.25x wire-demand headroom if higher), clamped below
/// the route's `base_bps`.
pub fn wireless_unknown_link_ceiling_bps(base_bps: u64, stream_kbps: u32, needed_bps: u64) -> u64 {
    let target = u64::from(stream_kbps)
        .saturating_mul(1000 * WIRELESS_UNKNOWN_LINK_MULTIPLIER)
        .max(needed_bps.saturating_add(needed_bps / 4))
        .max(1_000_000);
    base_bps.min(target).max(1)
}

/// The period of a 120 fps stream as the stream computes it ([`crate::framegen::Rate`]).
/// A shorter period is a stream above 120 fps.
pub const HIGH_HZ_PERIOD: Duration = Duration::from_nanos(1_000_000_000_000 / 120_000);

/// The wire time one conventional-video batch holds at 120 fps and below.
pub const BATCH_WINDOW: Duration = Duration::from_millis(1);

/// Whether a stream with this frame period runs above 120 fps. A zero period (unknown) is not.
pub fn above_120_fps(period: Duration) -> bool {
    !period.is_zero() && period < HIGH_HZ_PERIOD
}

/// Limit a batch to 1 ms of wire time or a quarter period, whichever is
/// shorter. The quarter-period bound takes effect above 250 Hz. A frame
/// that needs less wire time can still fit in a single batch.
pub fn batch_window(period: Duration) -> Duration {
    if above_120_fps(period) {
        BATCH_WINDOW.min(period / 4)
    } else {
        BATCH_WINDOW
    }
}

/// [`batch_payload_limit`] with the batch window of a stream at `period`.
/// Always one datagram at least; never more than the 1 ms limit.
pub fn batch_payload_limit_for_period(
    bps: u64,
    datagram: usize,
    ipv6: bool,
    maximum: usize,
    period: Duration,
) -> usize {
    batch_payload_limit_for_period_with_overhead(bps, datagram, overhead(ipv6), maximum, period)
}

/// [`batch_payload_limit_for_period`] with an explicit per-packet wire overhead
/// (a tunnelled peer's sealing included).
pub fn batch_payload_limit_for_period_with_overhead(
    bps: u64,
    datagram: usize,
    wire_overhead: usize,
    maximum: usize,
    period: Duration,
) -> usize {
    let window = batch_window(period);
    if window == BATCH_WINDOW {
        return batch_payload_limit_with_overhead(bps, datagram, wire_overhead, maximum);
    }
    let wire_packet = datagram.saturating_add(wire_overhead) as u64;
    let window_ns = window.as_nanos().min(u128::from(u64::MAX)) as u64;
    let bytes = (u128::from(bps) * u128::from(window_ns) / 8_000_000_000) as u64;
    let packets = (bytes / wire_packet.max(1)).max(1);
    packets
        .saturating_mul(datagram as u64)
        .min(maximum as u64)
        .max(datagram as u64) as usize
}

/// [`startup_batch_payload_limit`] with the batch window of a stream at
/// `period`: the first wire frames keep their start-up cap.
pub fn startup_batch_payload_limit_for_period(
    frame: u32,
    bps: u64,
    datagram: usize,
    ipv6: bool,
    maximum: usize,
    period: Duration,
) -> usize {
    startup_batch_payload_limit_for_period_with_overhead(
        frame,
        bps,
        datagram,
        overhead(ipv6),
        maximum,
        period,
    )
}

/// [`startup_batch_payload_limit_for_period`] with an explicit per-packet wire
/// overhead (a tunnelled peer's sealing included).
pub fn startup_batch_payload_limit_for_period_with_overhead(
    frame: u32,
    bps: u64,
    datagram: usize,
    wire_overhead: usize,
    maximum: usize,
    period: Duration,
) -> usize {
    let cap = startup_batch_cap(frame, maximum);
    batch_payload_limit_for_period_with_overhead(bps, datagram, wire_overhead, cap, period)
}

/// Whether `payload` is a client control periodic ping (`type 4`, 8 bytes:
/// LE16 `4` followed by 4-byte payload and 2 padding bytes in `ControlStream.c`).
pub(crate) fn is_periodic_ping(payload: &[u8]) -> bool {
    payload.len() == 8 && payload[..2] == 4u16.to_le_bytes()
}

/// Wrapping comparison: whether `frame` is strictly newer than `previous` in 32-bit sequence space.
pub(crate) fn newer_frame(frame: u32, previous: u32) -> bool {
    let distance = frame.wrapping_sub(previous);
    distance > 0 && distance < (1 << 31)
}

/// Whether video is busy over `elapsed`: pictures keep coming, at 60 % of the stream rate or
/// more than the 20 a second of a still picture with a set rate, and carry `byte_share` of the
/// bitrate that many frames get. Held against the whole stream rate, a game at half of it was
/// never busy, and a bitrate cut while it ran did not come back.
pub(crate) fn traffic_busy(
    elapsed: Duration,
    frames: u64,
    bytes: u64,
    period: Duration,
    kbps: u32,
    byte_share: f64,
) -> bool {
    const RUNNING_FPS: f64 = 22.;
    let seconds = elapsed.as_secs_f64();
    let expected = seconds / period.as_secs_f64().max(0.001);
    let sent = (frames as f64 / expected).min(1.);
    frames as f64 >= (expected * 0.6).min(seconds * RUNNING_FPS)
        && bytes as f64 * 8. >= f64::from(kbps) * 1000. * seconds * sent * byte_share
}

/// A client that says its link is slower than the stream still has to get the
/// stream: pacing never falls below 1.1 times the encoder bitrate because of
/// the client's hint (the host's own link keeps its plain cap). Zero when the
/// hint is not what limits the pace.
pub fn client_floor_bps(stream_kbps: u32, host_link_bps: u64, client_link_bps: u64) -> u64 {
    let client_limits =
        client_link_bps > 0 && (host_link_bps == 0 || client_link_bps < host_link_bps);
    if client_limits {
        u64::from(stream_kbps) * 1100
    } else {
        0
    }
}

/// The client's hint is below what the encoder sends, so the floor decides.
pub fn client_link_below_stream(
    stream_kbps: u32,
    host_link_bps: u64,
    client_link_bps: u64,
) -> bool {
    client_floor_bps(stream_kbps, host_link_bps, client_link_bps)
        > client_link_bps.saturating_mul(4) / 5
}

/// What the client tells the host about its own path with each PyroWave
/// stream (`x-ss-video[0].pyrowaveLinkMbps` and `pyrowavePaceMbps`, as Nonary's
/// Moonlight and Nightjar send them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientPath {
    /// The client's wired link, which it reports with each PyroWave stream.
    pub link_bps: u64,
    /// The pace the client's calibration found loss-free.
    pub pace_bps: u64,
}

/// A measured client pace, either endpoint's link and an explicit cap are
/// ceilings, even when the requested stream cannot fit. Confirmed wireless
/// paths start 25% above wire demand; unmeasured wired and loopback paths
/// start at the 800 Mbps wired ceiling (without bursting at a multi-gigabit
/// host NIC's line rate, while holding streams under 1 GbE to 950 Mbps and
/// allowing >950 Mbps streams 1.25x headroom up to the host link's 95% cap).
pub fn pyrowave_route_rate_bps(
    configured_kbps: i64,
    stream_kbps: u32,
    link_bps: u64,
    wireless: bool,
    demand_bps: u64,
    client: ClientPath,
) -> u64 {
    pyrowave_route_rate_bps_following_client(
        configured_kbps,
        stream_kbps,
        link_bps,
        wireless,
        demand_bps,
        client,
        true,
    )
}

/// [`pyrowave_route_rate_bps`] with explicit `follow_client_link`
/// (`pacing_follow_client_link`, `true` by default for PyroWave). Setting
/// `follow_client_link` to `false` holds uncalibrated wired streams whose
/// demand fits within 1 GbE to 1 GbE's 95% ceiling (950 Mbps) instead of
/// scaling with >1 GbE client link hints, while still respecting slower client
/// links, calibrated `pace_bps`, and explicit `packet_pacing` overrides.
pub fn pyrowave_route_rate_bps_following_client(
    configured_kbps: i64,
    stream_kbps: u32,
    link_bps: u64,
    wireless: bool,
    demand_bps: u64,
    client: ClientPath,
    follow_client_link: bool,
) -> u64 {
    const WIRED_CEILING: u64 = 800_000_000;
    const ONE_GBE_CEILING: u64 = 950_000_000;
    let needed = if demand_bps > 0 {
        demand_bps
    } else {
        u64::from(stream_kbps) * 1100
    };
    let effective_client_link = if follow_client_link || needed > ONE_GBE_CEILING {
        client.link_bps
    } else {
        client.link_bps.min(1_000_000_000)
    };
    let demand = {
        let burst = (needed.saturating_mul(5) / 4).max(1_000_000);
        // Without a client link or pace hint on a wired/loopback route, match
        // `rate_bps_following_client`'s 800 Mbps wired ceiling instead of
        // throttling medium-bitrate streams to 1.25x wire demand, while still
        // holding streams that fit inside 1 GbE to its 95% ceiling (950 Mbps)
        // and giving >950 Mbps streams 1.25x headroom up to the host link's
        // 95% cap. Wireless routes retain 1.25x wire demand.
        if client.pace_bps == 0 && !wireless && effective_client_link == 0 {
            if needed <= ONE_GBE_CEILING {
                burst.clamp(WIRED_CEILING, ONE_GBE_CEILING)
            } else {
                burst
            }
        } else if client.pace_bps == 0 && wireless && needed <= ONE_GBE_CEILING {
            burst.min(ONE_GBE_CEILING)
        } else {
            burst
        }
    };
    let requested = if configured_kbps > 0 {
        (configured_kbps as u64).saturating_mul(1000)
    } else if client.pace_bps > 0 {
        client.pace_bps
    } else if effective_client_link > 0 && !wireless {
        effective_client_link.saturating_mul(95) / 100
    } else {
        demand
    };
    let mut rate = requested.max(1);
    for ceiling in [
        link_bps.saturating_mul(95) / 100,
        client.link_bps.saturating_mul(95) / 100,
        client.pace_bps,
    ] {
        if ceiling > 0 {
            rate = rate.min(ceiling);
        }
    }
    rate
}

/// PyroWave groups used by both calibration and streaming: at most one
/// millisecond on the wire, capped at one segmented UDP send.
pub fn pyrowave_batch_limit(bps: u64, packet: usize, ipv6: bool) -> usize {
    batch_payload_limit(bps, packet, ipv6, 65_507.min(packet.saturating_mul(64)))
}

/// [`pyrowave_batch_limit`] with an explicit per-packet wire overhead (a
/// tunnelled peer's sealing included), for callers that already counted it.
pub fn pyrowave_batch_limit_with_overhead(bps: u64, packet: usize, wire_overhead: usize) -> usize {
    batch_payload_limit_with_overhead(
        bps,
        packet,
        wire_overhead,
        65_507.min(packet.saturating_mul(64)),
    )
}

/// Stable wire allowance for adaptation. Records include their headers and
/// critical parity in the encoder budget. Legacy containers can add one
/// four-byte length per eight-byte record, plus transport framing. Charge
/// IPv6/encryption overhead conservatively for both address families.
pub fn pyrowave_wire_rate_bps(
    kbps: u32,
    packet_size: usize,
    records: bool,
    period: Duration,
) -> u64 {
    pyrowave_wire_rate_bps_for_header(
        kbps,
        packet_size,
        records,
        period,
        crate::pyrowave::BASE_FRAME_HEADER_BYTES,
    )
}

/// PyroWave wire allowance including the negotiated short frame header.
pub fn pyrowave_wire_rate_bps_for_header(
    kbps: u32,
    packet_size: usize,
    records: bool,
    period: Duration,
    header_bytes: usize,
) -> u64 {
    let packet = packet_size.saturating_add(crate::pyrowave::WIRE_OVERHEAD) as f64;
    let minimum = (packet * 8. / period.as_secs_f64().max(0.000_001)).ceil() as u64;
    if records {
        return (u64::from(kbps) * 1000).max(minimum);
    }
    let payload = packet_size.saturating_sub(16).max(1) as f64;
    let bytes = (f64::from(kbps) * 125. * period.as_secs_f64()).ceil();
    // The legacy container's packet count adds four bytes before the
    // negotiated frame header. Both can cross a shard boundary.
    let packets = ((bytes * 1.5 + 4. + header_bytes as f64) / payload).ceil();
    ((packets * packet * 8. / period.as_secs_f64().max(0.000_001)).ceil() as u64).max(minimum)
}

/// Whether an average packetized frame occupies at least a quarter-period
/// on the wire. Use wire demand, since FEC/minimum parity can dominate small
/// frames. Such streams need the dedicated sender to keep capture moving.
pub fn paced(bps: u64, needed_bps: u64) -> bool {
    bps <= needed_bps.saturating_mul(4)
}

pub fn report_rate(
    warnings: &(impl crate::WarningSink + ?Sized),
    bps: u64,
    needed_bps: u64,
    configured_kbps: i64,
) {
    if configured_kbps > 0 && bps > (configured_kbps as u64).saturating_mul(1000) {
        warnings.set("network_pacing_floor", &format!("Requested pacing cap {configured_kbps} Kbps was raised to {:.1} Mbps by the encoder-bitrate floor. Bursts can exceed the requested cap; lower the encoder bitrate or choose a pacing cap with room for audio and FEC.", bps as f64 / 1_000_000.));
    } else {
        warnings.clear("network_pacing_floor");
    }
    if bps < needed_bps {
        warnings.set("network_pacing", &format!("Network pacing is limited to {:.1} Mbps by the configured cap, measured client path or routed link, below the stream's wire budget. Sending may delay or replace frames; lower client bitrate/FEC or raise the pacing cap only if the network has headroom.", bps as f64 / 1_000_000.));
    } else {
        warnings.clear("network_pacing");
    }
}

/// Ethernet framing, inter-packet gap, IP and UDP, beyond the UDP payload.
pub fn overhead(ipv6: bool) -> usize {
    if ipv6 { 86 } else { 66 }
}

/// At most one millisecond of wire traffic per conventional-video batch,
/// further bounded by the user's payload limit. Always allow one datagram.
/// Small batches protect downstream queues even when the host NIC is fast.
pub fn batch_payload_limit(bps: u64, datagram: usize, ipv6: bool, maximum: usize) -> usize {
    batch_payload_limit_with_overhead(bps, datagram, overhead(ipv6), maximum)
}

/// [`batch_payload_limit`] with an explicit per-packet wire overhead.
pub fn batch_payload_limit_with_overhead(
    bps: u64,
    datagram: usize,
    wire_overhead: usize,
    maximum: usize,
) -> usize {
    let wire_packet = datagram.saturating_add(wire_overhead) as u64;
    let packets = (bps / 8000 / wire_packet.max(1)).max(1);
    packets
        .saturating_mul(datagram as u64)
        .min(maximum as u64)
        .max(datagram as u64) as usize
}

/// The most datagrams [`opening_burst_payload_limit`] lets out at once: half of the 64 one
/// 802.11 block acknowledgement covers, so an access point can forward them in one or two turns.
pub const OPENING_BURST_PACKETS: usize = 32;

/// Payload limit for the first batch of an ordinary picture whose later batches hold `batch`
/// payload bytes: as many whole batches as one picture of the stream's average packetized size
/// (`needed_bps` over `period`) takes, at most [`OPENING_BURST_PACKETS`].
///
/// A batch is about 1 ms at the pace, so an average picture otherwise ends one or two batches
/// late with a handful of datagrams. The pacer charges the burst in full: a larger picture's last
/// datagram leaves when it did, and the average rate is the same. `batch` alone while the pace is
/// under twice the demand: at the start of a stream, and after loss lowered it.
pub fn opening_burst_payload_limit(
    bps: u64,
    needed_bps: u64,
    period: Duration,
    datagram: usize,
    wire_overhead: usize,
    batch: usize,
    maximum: usize,
) -> usize {
    if bps < needed_bps.saturating_mul(2) {
        return batch;
    }
    let datagram = datagram.max(1);
    let wire_packet = datagram.saturating_add(wire_overhead) as f64;
    let picture = needed_bps as f64 * period.as_secs_f64() / 8. / wire_packet;
    let packets = (batch / datagram).max(1);
    let most = (picture.round() as usize)
        .min(OPENING_BURST_PACKETS)
        .min(maximum / datagram);
    ((most / packets).max(1) * packets * datagram).max(batch)
}

/// First wire frames whose segmented batches are bounded so stream startup does
/// not overflow an unprimed adapter send queue while QoS initializes.
pub const STARTUP_BATCH_FRAMES: u32 = 8;

/// Per-batch payload ceiling used during [`STARTUP_BATCH_FRAMES`].
pub const STARTUP_BATCH_CAP_BYTES: usize = 16 * 1024;

/// Batch payload limit that caps the first [`STARTUP_BATCH_FRAMES`] wire frames
/// to [`STARTUP_BATCH_CAP_BYTES`], leaving steady-state batches unchanged.
pub fn startup_batch_payload_limit(
    frame: u32,
    bps: u64,
    datagram: usize,
    ipv6: bool,
    maximum: usize,
) -> usize {
    batch_payload_limit(bps, datagram, ipv6, startup_batch_cap(frame, maximum))
}

/// The payload ceiling of wire frame `frame`: [`STARTUP_BATCH_CAP_BYTES`] during
/// [`STARTUP_BATCH_FRAMES`], else `maximum`.
pub fn startup_batch_cap(frame: u32, maximum: usize) -> usize {
    if (1..=STARTUP_BATCH_FRAMES).contains(&frame) {
        maximum.min(STARTUP_BATCH_CAP_BYTES)
    } else {
        maximum
    }
}

pub fn video_wire_rate_bps(
    packetizer: &crate::packet::VideoPacketizer,
    stream_kbps: u32,
    period: Duration,
    ipv6: bool,
) -> u64 {
    video_wire_rate_bps_for(packetizer, stream_kbps, period, ipv6, false)
}

/// [`video_wire_rate_bps`] accounting for GF(2^16) framing when `fec_gf16` is true.
pub fn video_wire_rate_bps_for(
    packetizer: &crate::packet::VideoPacketizer,
    stream_kbps: u32,
    period: Duration,
    ipv6: bool,
    fec_gf16: bool,
) -> u64 {
    video_wire_rate_bps_with_extra(packetizer, stream_kbps, period, ipv6, fec_gf16, 0)
}

/// [`video_wire_rate_bps_for`] with `extra_overhead_bytes` charged per
/// datagram beyond Ethernet/IP/UDP framing (for example a tunnel header).
pub fn video_wire_rate_bps_with_extra(
    packetizer: &crate::packet::VideoPacketizer,
    stream_kbps: u32,
    period: Duration,
    ipv6: bool,
    fec_gf16: bool,
    extra_overhead_bytes: usize,
) -> u64 {
    video_wire_rate_bps_for_header(
        packetizer,
        stream_kbps,
        period,
        ipv6,
        fec_gf16,
        extra_overhead_bytes,
        crate::pyrowave::BASE_FRAME_HEADER_BYTES,
    )
}

/// Average frame demand with the negotiated frame header and per-datagram tunnel overhead.
pub fn video_wire_rate_bps_for_header(
    packetizer: &crate::packet::VideoPacketizer,
    stream_kbps: u32,
    period: Duration,
    ipv6: bool,
    fec_gf16: bool,
    extra_overhead_bytes: usize,
    header_bytes: usize,
) -> u64 {
    let payload = (f64::from(stream_kbps) * 125. * period.as_secs_f64()).ceil() as usize;
    video_frame_wire_rate_bps_for_header(
        packetizer,
        payload,
        period,
        ipv6,
        fec_gf16,
        extra_overhead_bytes,
        header_bytes,
    )
}

fn gf16_frame_packets(
    packetizer: &crate::packet::VideoPacketizer,
    payload: usize,
    header_bytes: usize,
) -> Option<usize> {
    let slice = crate::fec_gf16::slice_bytes(packetizer.packet_size)?;
    if !crate::fec_gf16::shard_bytes_ok(slice) {
        return None;
    }
    let total_shards = (payload + header_bytes).div_ceil(slice);
    let fec = crate::fec_gf16::Gf16Fec {
        percentage: packetizer.fec_percent.min(100),
        minimum: packetizer.min_fec,
    };
    match crate::fec_gf16::plan(total_shards, fec) {
        Ok(blocks) => Some(blocks.iter().map(|b| b.data + b.parity).sum()),
        Err(_) => {
            let parity = if fec.percentage == 0 {
                0
            } else {
                (total_shards.saturating_mul(fec.percentage))
                    .div_ceil(100)
                    .max(fec.minimum.min(total_shards))
            };
            Some(total_shards.saturating_add(parity))
        }
    }
}

/// Wire demand for one encoded frame per period. Sender selection must also
/// account for a large individual frame, even when the average fits inline.
pub fn video_frame_wire_rate_bps(
    packetizer: &crate::packet::VideoPacketizer,
    payload: usize,
    period: Duration,
    ipv6: bool,
    fec_gf16: bool,
) -> u64 {
    video_frame_wire_rate_bps_with_extra(packetizer, payload, period, ipv6, fec_gf16, 0)
}

/// [`video_frame_wire_rate_bps`] with `extra_overhead_bytes` charged per
/// datagram beyond Ethernet/IP/UDP framing (for example a tunnel header).
pub fn video_frame_wire_rate_bps_with_extra(
    packetizer: &crate::packet::VideoPacketizer,
    payload: usize,
    period: Duration,
    ipv6: bool,
    fec_gf16: bool,
    extra_overhead_bytes: usize,
) -> u64 {
    video_frame_wire_rate_bps_for_header(
        packetizer,
        payload,
        period,
        ipv6,
        fec_gf16,
        extra_overhead_bytes,
        crate::pyrowave::BASE_FRAME_HEADER_BYTES,
    )
}

/// Wire demand for a single encoded frame with negotiated framing.
pub fn video_frame_wire_rate_bps_for_header(
    packetizer: &crate::packet::VideoPacketizer,
    payload: usize,
    period: Duration,
    ipv6: bool,
    fec_gf16: bool,
    extra_overhead_bytes: usize,
    header_bytes: usize,
) -> u64 {
    let wire = frame_wire_bytes(
        packetizer,
        payload,
        overhead(ipv6).saturating_add(extra_overhead_bytes),
        fec_gf16,
        header_bytes,
    );
    (wire as f64 * 8. / period.as_secs_f64().max(1e-6)).ceil() as u64
}

/// Bytes one encoded frame of `payload` takes on the wire, parity included, with
/// `packet_overhead` header bytes around every datagram.
pub fn frame_wire_bytes(
    packetizer: &crate::packet::VideoPacketizer,
    payload: usize,
    packet_overhead: usize,
    fec_gf16: bool,
    header_bytes: usize,
) -> u64 {
    if payload == 0 {
        return 0;
    }
    let packets: usize = if fec_gf16 {
        gf16_frame_packets(packetizer, payload, header_bytes)
    } else {
        None
    }
    .unwrap_or_else(|| {
        packetizer
            .conventional_plan_for_header(payload, header_bytes)
            .layout
            .iter()
            .map(|(data, fec)| data + fec)
            .sum()
    });
    let datagram = packetizer.packet_size + 16 + if packetizer.key.is_some() { 32 } else { 0 };
    (packets as u64).saturating_mul(datagram.saturating_add(packet_overhead) as u64)
}

/// Pace used to size and send a recovery picture (an IDR keyframe or
/// reference-invalidation repair). Both the encoder and sender supply the
/// safe rate for the recovery parity. Wireless and unmeasured WAN routes cap recovery
/// bursts to their 3x wireless `safe_bps` allowance unless an explicit
/// `configured_kbps` override is set, keeping clean-link P-frame headroom
/// (up to 4x on unknown-link Wi-Fi) from inflating keyframes and flooding
/// access-point queues.
pub fn recovery_pace_bps(
    pace_bps: u64,
    safe_bps: u64,
    configured_kbps: i64,
    host_wireless: bool,
    client_wireless: bool,
    remote_unknown: bool,
) -> u64 {
    if configured_kbps <= 0 && (route_is_wireless(host_wireless, client_wireless) || remote_unknown)
    {
        pace_bps.min(safe_bps)
    } else {
        pace_bps
    }
}

/// Encoded payload that fits roughly two frame periods at the current pace,
/// bounded to 2–8 nominal frames. The lower bound protects recovery quality
/// when the link cannot carry even that budget; it is not a latency guarantee.
///
/// Include parity and all packet headers, conservatively reserving encryption
/// overhead even for an unencrypted stream. Packet/FEC rounding and minimum
/// parity can add wire time, especially for tiny frames. The sender still
/// accounts for the actual packetized frame when pacing it.
pub fn recovery_frame_cap(
    pace_bps: u64,
    bitrate_kbps: u32,
    period: Duration,
    fec_percent: usize,
    packet_size: usize,
    ipv6: bool,
) -> u64 {
    recovery_frame_cap_for_receiver(
        pace_bps,
        bitrate_kbps,
        period,
        fec_percent,
        packet_size,
        ipv6,
        0,
    )
}

/// Like [`recovery_frame_cap`], but also fit a recovery picture into one
/// receive burst when the client reports a small buffer. Two stream periods
/// can span several socket drain windows (#291). Keep the two-frame quality
/// floor even when that leaves a longer send. Pass zero for manual pacing.
pub fn recovery_frame_cap_for_receiver(
    pace_bps: u64,
    bitrate_kbps: u32,
    period: Duration,
    fec_percent: usize,
    packet_size: usize,
    ipv6: bool,
    recv_buf_kib: u32,
) -> u64 {
    let average = f64::from(bitrate_kbps) * 125. * period.as_secs_f64();
    let minimum = two_frames(bitrate_kbps, period);
    let maximum = ((average * 8.).floor() as u64).max(minimum);
    // Conventional packet_size includes the video headers but excludes the
    // extra 16-byte RTP allowance and optional 32-byte encryption wrapper.
    let payload = packet_size.saturating_sub(16).max(1) as f64;
    let wire = packet_size.saturating_add(48 + overhead(ipv6)) as f64;
    let expansion = wire / payload * (1. + fec_percent.min(100) as f64 / 100.);
    let mut wire_budget = pace_bps as f64 / 8. * period.as_secs_f64() * 2.;
    if let Some(burst) = recv_buf_burst_bytes(recv_buf_kib) {
        wire_budget = wire_budget.min(burst as f64);
    }
    ((wire_budget / expansion).floor() as u64).clamp(minimum, maximum)
}

/// [`recovery_frame_cap`]'s `cap` held to `fec_whole`, the largest frame that
/// keeps its full parity within Moonlight's four FEC blocks
/// ([`crate::packet::VideoPacketizer::fec_whole_payload_limit`]). A larger
/// recovery keyframe leaves with less parity or none, so one lost packet on a
/// clean route costs it, and losing it again latches the slow pace. Where two
/// nominal frames, `recovery_frame_cap`'s floor, already pass `fec_whole`, no
/// cap at the floor keeps full parity, so `cap` stays as it is.
pub fn fec_whole_frame_cap(cap: u64, fec_whole: usize, bitrate_kbps: u32, period: Duration) -> u64 {
    fec_whole_frame_limit(fec_whole, bitrate_kbps, period).map_or(cap, |limit| cap.min(limit))
}

/// The bound [`fec_whole_frame_cap`] holds a cap to: `fec_whole`, or none
/// where two nominal frames already pass it. An encoded frame above it loses
/// parity, so the encoder re-encodes an inter frame that large as a keyframe;
/// with no bound, a keyframe at the cap would lose it as well, so none is.
pub fn fec_whole_frame_limit(fec_whole: usize, bitrate_kbps: u32, period: Duration) -> Option<u64> {
    (two_frames(bitrate_kbps, period) <= fec_whole as u64).then_some(fec_whole as u64)
}

/// Two nominal frames at `bitrate_kbps`: the least [`recovery_frame_cap`]
/// gives, and the least the keyframe cap scale lowers a cap to.
pub fn two_frames(bitrate_kbps: u32, period: Duration) -> u64 {
    (f64::from(bitrate_kbps) * 125. * period.as_secs_f64() * 2.).ceil() as u64
}

/// The bitrate at which two nominal frames are `bytes`, [`two_frames`] the
/// other way round. A stream's ordinary frames keep to a frame cap up to it:
/// they vary by up to twice their mean.
pub fn two_frame_kbps(bytes: u64, period: Duration) -> u32 {
    (bytes as f64 / (250. * period.as_secs_f64().max(1e-6))) as u32
}

/// How much longer than an ordinary picture one may take to send that gets more
/// than the stream's bits ([`crate::stream_policy::BitrateShare`]). Sharper
/// pictures are no reason for a default that adds noticeable delay.
pub const RAISE_DELAY: Duration = Duration::from_micros(1500);

/// The bitrate at which a picture takes [`RAISE_DELAY`] longer to send at
/// `pace_bps` than one at `bitrate_kbps`, whose stream needs `needed_bps` on
/// the wire with FEC and headers.
pub fn raised_kbps(bitrate_kbps: u32, needed_bps: u64, pace_bps: u64, period: Duration) -> u32 {
    let picture = needed_bps.max(1) as f64 * period.as_secs_f64().max(1e-6);
    let more = pace_bps as f64 * RAISE_DELAY.as_secs_f64();
    (f64::from(bitrate_kbps) * (1. + more / picture)) as u32
}

/// The send buffer every video socket starts with (Vibepollo's 1 MiB), and
/// the least [`paced_send_buffer`] gives.
pub const SEND_BUFFER_FLOOR: usize = 1 << 20;
/// The most [`paced_send_buffer`] gives: 32 MiB covers 8–10 Gbps with full
/// 10 ms+ kernel burst headroom while still bounding stale queued data.
pub const SEND_BUFFER_CEILING: usize = 32 << 20;
/// Wire time at the pace that the paced sender's socket buffer holds.
pub const SEND_BUFFER_SPAN: Duration = Duration::from_millis(10);

/// The paced sender's socket buffer (`SO_SNDBUF`) at `pace_bps`: the bytes
/// [`SEND_BUFFER_SPAN`] carries at that pace, rounded up to whole MiB and held
/// to [`SEND_BUFFER_FLOOR`]..=[`SEND_BUFFER_CEILING`].
///
/// Winsock refuses a non-blocking UDP send (WSAEWOULDBLOCK) once the bytes
/// the adapter has not yet completed pass the buffer. At 1.4 Gbps PyroWave
/// paces at 1.75 Gbps, where 1 MiB is under 5 ms: a late transmit completion
/// on the host (an adapter or a busy core) refused whole batches. Below
/// about 840 Mbps this stays at 1 MiB, so H.26x rates keep today's buffer.
pub fn paced_send_buffer(pace_bps: u64) -> usize {
    let bytes = (pace_bps / 8).saturating_mul(SEND_BUFFER_SPAN.as_micros() as u64) / 1_000_000;
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    bytes
        .clamp(SEND_BUFFER_FLOOR, SEND_BUFFER_CEILING)
        .next_multiple_of(1 << 20)
}

/// Time spent in the send call or waking late that still counts toward the
/// batch's interval. It covers a typical 64 KB send (about 0.2 ms) plus timer
/// lateness; a longer stall or idle gap earns no more than this.
pub const SEND_SLACK: Duration = Duration::from_micros(500);

/// How long the send of one video frame may wait for room in a full socket
/// before its sender abandons the rest of that frame: about one frame period,
/// at most this. A busy CPU can keep the socket full for 20 to 60 ms; waiting
/// a frame carries it instead of dropping holes, and giving up the rest of the
/// frame keeps a failure inside one picture.
pub const SEND_FRAME_WAIT: Duration = Duration::from_millis(20);

/// [`SEND_FRAME_WAIT`] for a stream whose pictures come `period` apart.
pub fn frame_send_wait(period: Duration) -> Duration {
    period.min(SEND_FRAME_WAIT)
}

/// First wire frames granted a wider transient `WSAENOBUFS` retry budget
/// while the adapter queue and QoS flow settle.
pub const STARTUP_ENOBUFS_FRAMES: u32 = 15;

/// Total `WSAENOBUFS` retry budget per frame during [`STARTUP_ENOBUFS_FRAMES`].
pub const STARTUP_ENOBUFS_WAIT: Duration = Duration::from_millis(30);

/// Total transient `WSAENOBUFS` retry budget for one video frame (`frame` is
/// the 1-based wire frame counter, `period` the frame interval). Startup
/// frames keep the wider [`STARTUP_ENOBUFS_WAIT`]; steady-state frames wait
/// at most one frame period ([`frame_send_wait`]), so brief driver buffer
/// exhaustion recovers without holding a high-refresh frame past its
/// successor, and adds no latency when the adapter accepts datagrams at once.
pub fn enobufs_frame_wait(frame: u32, period: Duration) -> Duration {
    if (1..=STARTUP_ENOBUFS_FRAMES).contains(&frame) {
        STARTUP_ENOBUFS_WAIT
    } else {
        frame_send_wait(period)
    }
}

/// One picture's cumulative wait for socket space. Only a refusal starts the
/// clock. Pacing between sends costs nothing, and alternating refusal types
/// cannot spend the same picture period twice.
#[derive(Debug)]
pub struct FrameRetryBudget {
    wait: Duration,
    enobufs_wait: Duration,
    blocked: Duration,
    started: Option<Instant>,
}

impl FrameRetryBudget {
    pub fn new(wait: Duration, enobufs_wait: Duration) -> Self {
        Self {
            wait,
            enobufs_wait,
            blocked: Duration::ZERO,
            started: None,
        }
    }

    /// Backoff and readiness polling for this refusal share one deadline.
    pub fn deadline(&mut self, now: Instant, enobufs: bool) -> Instant {
        let limit = if enobufs {
            self.enobufs_wait
        } else {
            self.wait
        };
        *self.started.get_or_insert(now) + limit.saturating_sub(self.blocked)
    }

    /// Charge the wait even when it led to a successful retry.
    pub fn finish_wait(&mut self, now: Instant) {
        if let Some(started) = self.started.take() {
            self.blocked += now.saturating_duration_since(started);
        }
    }

    pub fn spent(&self) -> bool {
        self.blocked >= self.wait.max(self.enobufs_wait)
    }
}

/// Whether the software pacer can defer to the host NIC's hardware TX line-rate
/// clock without introducing 500 µs Windows timer overshoot jitter: only on a
/// confirmed wired route with no manual cap when the active pace is already at
/// least 95% (`19/20`) of the host NIC's physical link speed (never on loopback,
/// Wi-Fi, or when a slower client link or congestion latch caps below host line
/// rate).
///
/// The threshold must stay above the default wired ceiling: 800 Mbps is exactly
/// 80% of a 1 GbE link, so the former 80% gate engaged the bypass for every
/// hint-less stock client on a gigabit route, leaving its bursts unpaced. At
/// 95% the bypass only engages for a pace that derives from a measured or
/// client-reported link (PyroWave's follow-client ceiling is 95% of the slower
/// link), preserving the #211 timer-jitter motivation where the NIC clock
/// really is the binding constraint.
pub fn is_line_rate(bps: u64, route_bps: u64, wireless: bool, configured_kbps: i64) -> bool {
    !wireless && configured_kbps <= 0 && route_bps > 0 && bps >= route_bps.saturating_mul(19) / 20
}

pub struct Pacer {
    due: Instant,
}
impl Pacer {
    pub fn new(now: Instant) -> Self {
        Self { due: now }
    }
    pub fn due(&self) -> Instant {
        self.due
    }
    /// Called immediately after a batch is sent. Up to [`SEND_SLACK`] of send
    /// time and timer overshoot consumes the interval; beyond that, a stall or
    /// idle gap earns no catch-up credit, so the next batch waits at least the
    /// interval less [`SEND_SLACK`].
    ///
    /// Keeping the full [`SEND_SLACK`] (rather than clamping it to `interval / 2`)
    /// is essential on multi-gigabit links where segmented 64 KiB batches have
    /// sub-500 µs wire intervals (~194 µs at 2.375 Gbps): clamping slack forced
    /// a future deadline on every batch even when the previous Windows timer
    /// wake overshot by ~500 µs, capping throughput at ~900 Mbps (#211).
    /// Account for bytes on the wire, including one header per datagram.
    pub fn sent(
        &mut self,
        completed: Instant,
        payload: usize,
        packets: usize,
        ipv6: bool,
        bps: u64,
    ) {
        let bytes = payload.saturating_add(packets.saturating_mul(overhead(ipv6)));
        let interval = Duration::from_secs_f64(bytes as f64 * 8. / bps.max(1) as f64);
        self.due = (self.due + interval).max(completed + interval.saturating_sub(SEND_SLACK));
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod overhead_tests {
    use super::*;

    #[test]
    fn startup_batch_payload_limit_with_overhead_accounts_for_tunnel_bytes() {
        let datagram = 1_200;
        let maximum = 64 * 1024;
        let bps = 100_000_000;
        let base_overhead = overhead(false);
        let tunnel_overhead = base_overhead + 32;
        for period in [
            Duration::from_micros(16_667), // 60 Hz (1 ms window)
            Duration::from_micros(2_000),  // 500 Hz (0.5 ms window)
        ] {
            assert_eq!(
                startup_batch_payload_limit_for_period(10, bps, datagram, false, maximum, period),
                startup_batch_payload_limit_for_period_with_overhead(
                    10,
                    bps,
                    datagram,
                    base_overhead,
                    maximum,
                    period,
                )
            );
            let plain = startup_batch_payload_limit_for_period_with_overhead(
                10,
                bps,
                datagram,
                base_overhead,
                maximum,
                period,
            );
            let tunnelled = startup_batch_payload_limit_for_period_with_overhead(
                10,
                bps,
                datagram,
                tunnel_overhead,
                maximum,
                period,
            );
            assert!(
                tunnelled <= plain,
                "tunnel overhead must never enlarge batch limit: {tunnelled} > {plain}"
            );
            // Verify packet count matches window budget including tunnel overhead.
            let window_ns = batch_window(period).as_nanos() as u64;
            let bytes = (u128::from(bps) * u128::from(window_ns) / 8_000_000_000) as u64;
            let expected_packets =
                (bytes / datagram.saturating_add(tunnel_overhead) as u64).max(1) as usize;
            assert_eq!(
                tunnelled,
                (expected_packets * datagram).min(maximum).max(datagram)
            );
        }
        // First STARTUP_BATCH_FRAMES stay capped to STARTUP_BATCH_CAP_BYTES.
        let startup = startup_batch_payload_limit_for_period_with_overhead(
            1,
            bps,
            datagram,
            tunnel_overhead,
            maximum,
            Duration::from_micros(16_667),
        );
        assert!(startup <= STARTUP_BATCH_CAP_BYTES);
    }
}
