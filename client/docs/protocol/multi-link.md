# Multi-link: a copy of the stream over a second network path

[Nightjar docs](../index.md) › [Engineering notes](../index.md#engineering-notes) · [Client roaming](client-roaming.md)

Status: experimental. The wire format, version 1, is `rubylight_protocol::multilink`.

A client with two network paths to the host (Wi-Fi and USB tethering, or two Wi-Fi bands) gets every video datagram, FEC included, over both. The first copy wins, so a pause or loss on one path is not seen. Audio is copied too. The client may send its control datagrams over both ([below](#control-copies)); direct input stays on the main path. It costs twice the network traffic.

The session itself keeps living on the main path. The second path only receives copies; losing it changes nothing.

## Negotiation

The host adds this line to the RTSP DESCRIBE answer when its `multi_link` setting is on (it is off by default):

```text
a=x-rl-multilink:2
```

The number says what the host takes; the wire format is version 1 in both cases:

| Number | The host |
|---|---|
| 1 | sends the media copies |
| 2 (phase 2) | also takes REPORT, [NEED](#standby-and-need) and [control copies](#control-copies) |

A client sends these only to a host that says 2 or more.

Without the line the client sends nothing. With it, the client asks by sending OPEN; there is no other request, and a client that sends none gets exactly the stream it gets today.

## Exchange

All datagrams below go between one **new client UDP socket**, bound to the second network, and the host's **control UDP port**. They are outside ENet.

1. **OPEN** (client to host), every 250 ms until answered, with one random `nonce_c` per attempt.
2. **CHALLENGE** (host to client), to the address OPEN came from.
3. **CONFIRM** (client to host), from the same socket to the address CHALLENGE came from, every 250 ms until answered, at most 3 s. Do not send OPEN meanwhile.
4. **ACCEPT** (host to client). Copies start now. They come from the host's `video_port` and `audio_port`, two new sockets, to the exact address and port that opened the path, from the host address CONFIRM was sent to. The port tells video from audio; `audio_port` 0 means audio is not copied.
5. **KEEPALIVE** (client to host), at once on ACCEPT and then every 250 ms, returning the newest token.
6. **STATUS** (host to client), one per KEEPALIVE, with the next token.
7. **CLOSE** (client to host) ends it; the host answers **CLOSED** with a reason.

**The host's address on the second path.** Use the host address of the main path when the second network reaches it. When it does not (with USB tethering the PC has another address on that link), send OPEN to the link's directed broadcast address, such as 192.168.42.255. The host answers from its own address there; use that one from then on. This needs a host that listens on all addresses, as it does by default.

**Client firewalls.** ACCEPT comes from the control port but copies from other ports. A client behind a stateful firewall sends each KEEPALIVE to `video_port` and `audio_port` as well (the same bytes); the host ignores those.

## Wire format, version 1

52 bytes, little-endian, AES-128-GCM, the same layout as [roaming](client-roaming.md#wire-format-version-1) with magic `0F FD 52 4C`:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `0F FD 52 4C` |
| 4 | 1 | version, `1` |
| 5 | 1 | type, below; odd is client to host, even is host to client |
| 6 | 2 | reserved, `0` |
| 8 | 8 | session tag |
| 16 | 4 | seq: per sender per launch key, starts at 1, strictly increasing, separate from roaming's |
| 20 | 16 | GCM tag |
| 36 | 16 | ciphertext of the payload |

AAD is bytes 0 to 19. Nonce: `type, direction (1 or 2), 0, 0, seq (4 bytes), 0, 0, 0, 0`.

- multi-link key = AES-128-ECB(rikey, `"RLMLNK-KEY-v1\0\0\0"`)
- session tag = the first 8 bytes of AES-128-ECB(rikey, `"RLMLNK-TAG-v1\0\0\0"`)

| Type | Payload (16 bytes, unused bytes zero) |
|---|---|
| 1 OPEN | `nonce_c` u64 |
| 2 CHALLENGE | `nonce_c` u64, `challenge` u64 |
| 3 CONFIRM | `challenge` u64 |
| 4 ACCEPT | `challenge` u64, `video_port` u16, `audio_port` u16, `token` u32 |
| 5 KEEPALIVE | `token` u32, `received` u32, `first` u32, `main` u32 |
| 6 STATUS | `echo_seq` u32, `token` u32, `sent` u32, `dropped` u32 |
| 7 CLOSE | none |
| 8 CLOSED | `reason` u32 |
| 9 REPORT | `main_lost` u32, `frames_saved` u32, `lag_us` u32, `pauses` u16, `both_pauses` u16 |
| 11 NEED | `picture` u32, `skip` u16, `flags` u16, `missing` u64 |

A receiver drops, without an answer, a datagram that is not exactly 52 bytes, has another version, an unknown type, nonzero reserved bytes, seq 0, an unknown session tag, a GCM tag that does not verify, nonzero padding, or (on both sides) a seq not above the last one accepted. Reordering therefore loses a datagram; every message is repeated, so that is harmless.

A reconnect under the same launch key continues the client's seq; a new launch starts at 1.

Known answers are in `rubylight_protocol::multilink::vectors`.

## Media copies

- A copy is **byte for byte** the datagram sent on the main path: same RTP sequence number, same ciphertext, same nonce. The host never encrypts anything anew for the second path.
- The client feeds both paths into the same receive queue and drops the second copy of a datagram **before** it counts loss, FEC reports or arrival times. Reports to the host describe the merged stream, by first arrival. So a duplicate never looks like a gain, and a bad second path never looks like loss.
- On the second socket the client accepts media only from the IP that sent ACCEPT, from `video_port` or `audio_port`.
- Copies may be missing at any time, whole pictures too. The host has a limit for this path, which follows `received` in KEEPALIVE. So count `received` honestly: every media datagram on this socket, duplicates of the main path's included.
- A client that finds the path useless (`first` stays near 0 over a long time, or it disturbs the main path) ends it with CLOSE.
- Wi-Fi keep-awake datagrams are not copied. The client may send its own small datagrams (such as the 96-byte `RLKA`) to `video_port` to keep its second radio awake; the host reads and drops them.

## Control copies

*Phase 2: only with a host that says `a=x-rl-multilink:2`.* While the path is open, the client may send each ENet datagram twice, the same bytes: once from its ENet socket as always, and once from the second path's socket to the host's control port.

- The host takes them only from the exact address and port that opened the path. ENet sees each datagram once, whichever path brings it first, as if from the main path. It pairs each copy with one of the last 256 unpaired datagrams of the other path; one that comes later than that goes to ENet, which knows its sequence number.
- ENet's answers go to the main path only. While that path is silent, the client's requests arrive and its acknowledgements do not, so it repeats them.
- ENet CONNECT is not taken here.
- **Direct input (`0F FE 49 4E`) must not be copied.** The host drops it from this address. A late copy of an old stick, gyro or touch position could be applied after the newer reliable one.
- Copies of ENet datagrams do not count toward the 40 a second.

## REPORT

*Phase 2.* Sent after each KEEPALIVE. The host does not answer it, and it does not keep the path open. Counters start at ACCEPT and wrap.

| Field | Meaning |
|---|---|
| `main_lost` | video datagrams only the second path brought |
| `frames_saved` | pictures complete only thanks to it |
| `lag_us` | how far the second path's copies were behind the main path's in the last 250 ms, on average; 0 when ahead, or when there were none. Not a counter |
| `pauses` | pauses of the main path |
| `both_pauses` | those during which the second path was silent too |

A pause is counted while it lasts, not when it ends: when the main path has brought nothing for 16 ms though something was due. Audio is copied always, so an audio datagram that came by the second path and not yet by the main one shows it even when no video copies come.

A link whose buffer fills delivers everything, but too late, long before it loses anything. So `lag_us` decides: over two picture times the host sends less with `all`, and rests the path with `auto`. Report the real value, without a cap.

## Standby and NEED

*Phase 2.* With the host's setting `multi_link_copies` = `standby`, or `auto` on a path where copies come late, the second path rests: audio copies, KEEPALIVE and STATUS, no video. The host keeps the video datagrams of the last 250 ms, as sent. When the main path falls silent the client asks for the video here:

NEED (type 11, client to host): `picture` u32, `skip` u16, `flags` u16, `missing` u64.

| Field | Meaning |
|---|---|
| `picture` | the first picture the client does not have whole, by its frame number on the wire (`frameIndex`) |
| `skip` | how many datagrams of that picture, from its first in RTP order, need not come: those the client has without a gap from the start. 0 when unsure; it only costs duplicates |
| `flags` | bit 0 (1): send the video here now. Bit 1 (2): this path lost datagrams of `picture`; send them again. 0: all is well. Other bits: 0 |
| `missing` | with bit 1: bit `i` set means datagram `skip + i` of `picture`, counted from its first in RTP order, FEC included. 0 means all from `skip` on. Without bit 1: 0 |

**The client**

1. sends NEED with flags 0 right after ACCEPT and after each KEEPALIVE while the main path is well. The first NEED tells the host that this client can ask. Until then the host copies all video, whatever the setting.
2. sends NEED with bit 0 as soon as the main path is silent: no video datagram for about two picture times though pictures are due (tune it; an audio datagram that came here first is a good second sign). It repeats this every 50 to 100 ms while the main path is silent, with `picture` and `skip` brought up to date, counting what the second path brought.
3. sends NEED with flags 0 at once when the main path has been well again for a short time (say 100 ms).
4. asks again (bit 1, with bit 0 as well while the main path is silent) as soon as it sees a hole: this path keeps its order, so when a later datagram has come here and `picture` still lacks some, those are lost. Do not wait for a timeout. Name only what is needed to complete the picture: with FEC any missing datagrams do. Give a repeat one round trip and a few milliseconds before asking for it once more. This works with every setting, and at rest too.
5. sends NEED whatever the setting; with `all` the host ignores it, but for `picture`.

**The host**

- on bit 0 sends what it has from `picture` on, oldest picture first, then goes on with each new picture as it is sent. No answer but that. While the client asks it sends at 1.25 times the rate of the stream or more, so that what waits shrinks, but less when `received` in KEEPALIVE shows for most of a second that more than a tenth is lost. Each picture's FEC comes right behind its data, but is left out while more pictures wait: FEC that never comes is no loss to ask for.
- makes smaller pictures while the client asks, if its encoder can without a keyframe, so that the path has to carry no more than `multi_link_standby_mbps`. It lowers them further when `picture` in the repeated NEEDs falls behind what it sent, since a slow link queues without losing anything. So the client repeats NEED every 50 ms, always with the newest `picture`, whatever path brought the ones before. Nothing on the wire says so: the pictures keep their dimensions, numbers and references.
- sends each datagram **once** on this path, however often NEED with bit 0 comes, and again only when bit 1 names it: at most **2** more times, from the last 250 ms, before anything else that waits. So this path never carries more than three times what the main path did. A repeated NEED without bit 1 only keeps the video coming, and drops waiting pictures before `picture`. A lost one is covered by the next.
- rests again on flags 0, or 500 ms after the last NEED with bit 0.
- when `picture` is older than what it kept, or a waiting picture gets older than 250 ms, drops everything that waits and goes on with the next new picture. The pictures between are missing then, and the client asks for recovery as always (over both paths, see [control copies](#control-copies)).

## Keepalive, expiry, health

- Each STATUS (and ACCEPT) carries a new random token. A KEEPALIVE returns the newest one the client has. The host stops sending 3 s after it issued the newest token the client returned. So the address must keep *receiving*, not only sending, or its copies stop.
- The client treats the path as dead after 3 s without STATUS: it closes the attempt and may send OPEN with a new `nonce_c`, at once the first time, then after 1, 2, 4 ... at most 30 s.
- Health for the host: `received`, `first` (copies that arrived before the main path's, or without one) and `main` in KEEPALIVE. Counters start at ACCEPT and wrap.
- Health for the client: `sent` minus `received` is the loss on the path, `dropped` is what the host left out, `echo_seq` gives the round trip.

## Closing

| Reason | Meaning | Client |
|---|---|---|
| 1 | The client sent CLOSE | done |
| 2 | The setting is off, or was turned off | do not ask again in this session |
| 3 | The path has the main path's IP | try another network |
| 4 | No path is open here (expired or replaced) | OPEN again |
| 5 | The host could not set it up | OPEN again after a pause |

CLOSED is also the answer to a KEEPALIVE without an open path, and to any request from the main path's IP. When the session ends the host just stops.

## With roaming

- A roam to a third address leaves the second path open.
- A roam onto the second path's IP closes it (reason 3). The client may open the network it left, once it is back.
- When the main path dies, the client roams as today. It may move at once to the second path's network, since it knows that one works; the copies carry the picture until MIGRATED arrives. The normal roaming exchange proves the new main address; an open second path is never taken as that proof.
- At most one second path per session. A confirmed OPEN from another address replaces the open one.

## Limits on the host

At most 40 authentic datagrams a second per session are handled. Each answer is the size of its request; REPORT has none. NEED brings video, but only to the open, proved path: each datagram of the main path once, and at most twice again when named as lost.

## Security

| Threat | Result |
|---|---|
| Video sent to a victim | Copies go only to an address that returned a random challenge sealed under the session's key, and only while it keeps returning new tokens. |
| Forged or replayed datagrams | Sealed under a key from the rikey (sent only in `/launch` over TLS); seq must increase. No answer. |
| Amplification | Control answers are 1:1 in size and count. Media needs the proof above, and goes at most three times (once, and two repeats a sealed, fresh NEED asked for) to that address only, at the path's pace. The address must have kept returning tokens within the last 3 s. |
| Nonce reuse | Its own key; seq never repeats; copies are identical ciphertext, not a new encryption. |
| Control injected from the second address | The same as on the main path: ENet's messages are sealed under the session's key and ordered by their own seq. Answers never go there. |
| Someone takes over the address | Copies stop within 3 s. Video is only as secret as on the main path. |
