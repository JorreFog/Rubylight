# 33 — Session-Isolated Security Keys (FIDO2 / WebAuthn) in Workstation Mode

## 1. Summary & User Experience

People using Rubylight Workstation Mode often need to sign into work websites, password managers, code hosts, and corporate SSO using a **YubiKey**, FIDO2 security key, or passkey plugged into their remote Nightjar device — while someone else is gaming at the physical PC.

Machine-wide USB forwarding (`usbip-win2`) cannot safely serve a security key inside Workstation Mode because Windows exposes USB/IP devices to every session on the PC, including the physical console session (`docs/designs/32-workstation-mode.md` §4).

Instead, Workstation Mode forwards **WebAuthn / FIDO2 requests** exclusively from the isolated Windows child session to the active remote controller's Nightjar device using Windows's native **`[MS-RDPEWA]` WebAuthn Dynamic Virtual Channel**:

- Browsers and native apps running inside the background child session (Chrome, Edge, Firefox, Electron, VS Code, Windows WebAuthn apps) trigger `webauthn.dll` normally.
- Windows routes the WebAuthn request solely through that child session's **`"WebAuthN_Channel"`** Dynamic Virtual Channel — the physical console session never sees a USB device, HID endpoint, or Windows Security prompt.
- Before forwarding over `rubylight-work/1`, the host strips/scrubs the Windows **`HWND`** embedded inside `[MS-RDPEWA]` requests so the wire protocol carries **only** sanitized CBOR, an opaque 16-byte ceremony ID, and bounded RP ID metadata (never an `HWND`, PID, username, or host path).
- The user taps their **YubiKey** (or uses Touch ID / Android passkey / Windows Hello) on their remote Nightjar device.
- Plain-language permission: **Security keys (WebAuthn)** under Workstation device access — **off by default**, controller-only, separate from USB forwarding, never granted to viewers or browser guests.
- No kernel driver required, zero added latency to GameStream or the default path, and zero "Experimental" labels.

---

## 2. Protocol, Native API & Capability Contract

Preserve `PROTOCOL_VERSION`, stock Moonlight compatibility, and `native-api` v1 additive guarantees. Reserve every new wire ID in `docs/designs/00-protocol-reservations.md` before coding:

1. **Peripheral grant (`PeripheralClass::SecurityKey`)**:
   - Additive wire enum value `"security_key"` in `client/protocol/native-api/src/workstation.rs` (`PeripheralClass::SecurityKey`) and `rust/core/session/src/workstation/` (`PeripheralClass::SecurityKey`, `grant.security_key`, default `false`, never migrated from `grant.usb` / `allow_usb`).
   - Older clients parse unknown peripheral classes into `PeripheralClass::Unknown` cleanly.
   - `HostCapabilities` / Workstation `status.capabilities.security_key` defaults to `false` on the host and reports `true` only once Slice 2's child-session `[MS-RDPEWA]` DVC bridge and connected-key isolation verification have passed. Never gate by host brand or version string.
2. **Dedicated Work channel (`RWBN` + `RWWA` v1 over `rubylight-work/1`)**:
   - Add `Service::WebAuthn = 5` to `client/protocol/wire/src/work_bind/stop.rs` (wired as `RWBN` / `RWST` kind `10` so `RWBN` kind `5` remains ordinary video; controller-only bindings, viewers always refused).
   - Reserve `RWWA` version 1 for bounded, authenticated WebAuthn CBOR envelopes on an active `Role::Control` `rubylight-work/1` connection:
     - ChaCha20-Poly1305 with a 40-byte associated header (`RWWA`, version `1`, direction `1=host->client / 2=client->host`, kind `1=Request / 2=Response / 3=Cancel / 4=Version`, reserved `0`, nonzero generation, 16-byte stream ID, monotonic 64-bit sequence from 1 without gaps or wrap).
     - Separate host/client keys derived with HMAC-SHA-256 over the secret, header domain (`RWWA`, version `1`, direction, `0, 0`), generation, stream ID, SHA-256 of the ASCII attachment token, and 16-byte binding challenge.
     - Strict payload ceiling: **64 KiB** per CBOR WebAuthn message (`MAX_WEBAUTHN_PAYLOAD = 65_536`).
     - At most **1 in-flight WebAuthn ceremony** per workstation generation; any concurrent request returns `Busy` / cancelled cleanly.
     - Request includes an opaque 16-byte host `ceremony_id` (scrubbing any embedded Windows `HWND`, PID, username, or host path), bounded UTF-8 `rp_id` (`<= 255` bytes), and bounded `timeout_ms` (`1..=120_000` ms).
     - Cancellation matches Windows's `webAuthNPara.cancellationId` (distinct from `transactionId`) and maps cleanly to `0x80090036` (`NTE_USER_CANCELLED`).
3. **No fallback to `usbip-win2` or console `webauthn.dll`**:
   - If the `Service::WebAuthn` channel is closed, ungranted, or unavailable, the host's in-process DVC handler immediately returns `0x80090036` (`NTE_USER_CANCELLED`) / `ERROR_NOT_SUPPORTED` to the child session — never falling back to the PC's local console authenticators or Windows Hello!

---

## 3. Architecture & Layering

| Layer | Responsibility | Target paths |
| --- | --- | --- |
| Wire codec (pure) | `Service::WebAuthn = 5`, `RWWA` v1 framing, key derivation, 64 KiB cap, strict sequence & cancel records | `client/protocol/wire/src/work_bind/`, `client/protocol/wire/src/work_webauthn.rs` |
| Native API & policy (pure) | `PeripheralClass::SecurityKey`, `security_key` capability/grant projection, single-ceremony state machine | `client/protocol/native-api/src/workstation.rs`, `rust/core/session/src/workstation/`, `client/protocol/policy/src/workstation/` |
| Windows DVC proof & bridge | In-process `IWTSPlugin` / `IWTSVirtualChannelCallback` for `[MS-RDPEWA]` (`"WebAuthN_Channel"` DVC) registered **solely in-process** on the `MsRdpClient9` child-session owner (zero global `HKLM` AddIns writes!), HWND scrubbing, `cancellationId` tracking, bounded CBOR framing, isolation recheck before every request/response | `rust/windows/io/src/workstation/webauthn.rs`, `rust/windows/io/src/workstation/desktop.rs`, `rust/probes/src/workstation/` |
| Host runtime wiring | Bridges `Service::WebAuthn` on `rubylight-work/1` (`listener.rs`, `services.rs`, `runtime.rs`) with live `grant.security_key` check at request admission AND before returning the signed assertion | `rust/host/stream/src/workstation/` |
| Nightjar Desktop client | Handles `RWWA` requests on the remote client by invoking the OS native WebAuthn / CTAP2 stack (Windows `webauthn.dll`, macOS `ASAuthorization` / `ctap-hid`, Linux `hidapi` CTAP2 for YubiKey) with a clear origin + RP ID confirmation banner | `client/protocol/client/src/work_webauthn.rs`, `client/protocol/desktop/src/workstation/`, `client/protocol/desktop-ui/src/ui/work/` |
| Nightjar Android client | Bridges `RWWA` requests via JNI (`work_session.rs`) to Android `CredentialManager` / FIDO2 (`Fido2ApiClient` / USB & NFC YubiKey!) with cancel-on-background/detach | `client/protocol/android/src/work_session.rs`, `client/app/src/main/java/com/limelight/workstation/` |

---

## 4. State Machine, Reconnect Matrix & Isolation Invariants

### Ceremony states (serialized inside `Coordinator` / `WindowController`)
`Idle` → `PendingApproval` (optional local/client notice showing RP ID) → `InFlight { ceremony_id, generation, attachment_id, deadline }` → `Idle`

| Event | Required invariant |
| --- | --- |
| Viewer or browser guest requests WebAuthn | Refused (`Denied`); DVC never binds for non-controller roles. |
| `grant.security_key` revoked mid-ceremony | Immediately send `RWWA` `Cancel(ceremony_id)`, abort the child DVC wait with `CANCELLED`, drop any late signed assertion even if it arrives milliseconds later. |
| Controller disconnects, hands off (`Continue here`), or loses isolation | Immediately cancel in-flight ceremony on both host and client, close `Service::WebAuthn`, and require a fresh binding on the new controller generation. |
| Physical PC locks or console user clicks a prompt | Child DVC never displays a prompt on console session 1 and never accesses a YubiKey plugged into the host PC. |
| Host crash / helper exit | In-process DVC plugin leaves **zero** registry mutations or persistent host state (no `RecoveryJournalV2` registry cleanup required; channel dies with the process). |

### Lock order
Follow `docs/designs/32-workstation-mode.md` §4 strictly: snapshot grants → workstation state lock → member channel queue lock. Never perform blocking CTAP/WebAuthn I/O under any coordinator lock.

---

## 5. Settings & Craft

- **No extra global toggle needed on the host:** governed per paired device under **Console → Workstations → Device access → Security keys (WebAuthn)** (off by default) and surfaced in **Nightjar → Work → Devices**.
- **Plain-language prompt on Nightjar:** `"<PC Name> is asking for a security key for <rpId>"` with a clear **Cancel** button — never silently signing a background WebAuthn assertion without showing which PC and relying party asked.

---

## 6. Disjoint Implementation Slices & Verification Plan

### Gate 0 — Live `[MS-RDPEWA]` Child-Session Proof (PASSED on Windows 11 Pro)
1. A live fixture (`rust/probes/src/workstation/webauthn_dvc.rs` and `.cpp`, last in tag `v8.0.1`; the plugin in `rust/windows/io/src/workstation/webauthn/plugin.rs` took its place) hosted an in-process `IWTSPlugin` on the loopback child session (`MsRdpClient9`) and measured:
   - Actual Windows `[MS-RDPEWA]` DVC name is **`"WebAuthN_Channel"`** (not `"webauthn"`), opened exclusively for the child session with zero WebAuthn prompt or HID access in console session 1.
   - Windows embeds an **`HWND`** inside the `[MS-RDPEWA]` request payload; the host MUST scrub/strip it before serializing `RWWA` records so no `HWND`, PID, username, or host path ever leaves the host.
   - Cancellation matches `webAuthNPara.cancellationId` (distinct from `transactionId`) and cleanly aborts `webauthn.dll` with `0x80090036` (`NTE_USER_CANCELLED`): **2.36 ms** cancel latency and **6.93 ms** channel close latency, with zero hang.
   - **Connected-key gating:** `status.capabilities.security_key` MUST stay `false` by default until Slice 2's in-process DVC bridge passes live connected-key isolation verification (confirming a YubiKey plugged into the host PC is never exposed or triggered by the child session).

### Slices (after Gate 0 passes)
1. **Slice 1 (Wire + Policy + Native API):** `docs/designs/00-protocol-reservations.md`, `client/protocol/wire/src/work_webauthn.rs` + `work_bind/stop.rs`, `client/protocol/native-api/src/workstation.rs`, `rust/core/session/src/workstation/`, `client/protocol/policy/src/workstation/`.
2. **Slice 2 (Windows Host DVC + Runtime):** `rust/windows/io/src/workstation/webauthn.rs` + `desktop.rs`, `rust/host/stream/src/workstation/{listener,runtime,services}.rs`, `rust/host/web/` device grant field.
3. **Slice 3 (Nightjar Desktop + Android + Console UI):** `client/protocol/client/src/work_webauthn.rs`, Desktop CTAP2/WebAuthn handler, Android `CredentialManager`/FIDO2 bridge (supporting USB-C & NFC YubiKeys!), Console & Nightjar Devices toggle + RP ID banner.
4. **Slice 4 (Interop & Live Hardware Verification):** Real cross-crate `rubylight-interop` cancellation/revocation tests + live Windows 11 Pro ↔ Nightjar YubiKey test confirming sign-in inside the background child browser while console session 1 sees nothing.
