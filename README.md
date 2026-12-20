![5060 Solutions · Aria Client · Embeddable Rust SIP and SRTP voice core](assets/aria-client.svg)

[![CI](https://img.shields.io/github/actions/workflow/status/5060-Solutions/aria-client/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/5060-Solutions/aria-client/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-2024-0b0b0f?style=flat-square&logo=rust)](Cargo.toml)
[![Signaling](https://img.shields.io/badge/SIP-UDP%20%7C%20TCP%20%7C%20TLS-6366f1?style=flat-square)](crates/sip/)
[![Media](https://img.shields.io/badge/SRTP-Opus%20%7C%20PCMU%20%7C%20PCMA-087f72?style=flat-square)](crates/media/)
[![License](https://img.shields.io/badge/license-Apache--2.0-475569?style=flat-square)](LICENSE)

**Aria Client** is the embeddable Rust SIP and SRTP voice engine for applications in the [5060 Solutions](https://github.com/5060-Solutions) ecosystem — desktop apps (Tauri + `cpal`), mobile native shells (CallKit / ConnectionService), CLI dialers, and headless voice services. It separates **SIP signaling, SDES-SRTP encryption, echo cancellation, and call orchestration** cleanly from UI frameworks and audio device drivers.

[Quick start](#quick-start) · [Architecture](#architecture) · [Call control & events](#call-control--events) · [Audio bridge & AEC](#audio-bridge--aec) · [Security & PBXs](#security--pbxs) · [Crates](#crates) · [Ecosystem](#ecosystem) · [License](#license)

---

## Quick start

Run a live loopback call end-to-end (SIP registration, `INVITE` / `200 OK` / `ACK`, encrypted SDES-SRTP PCM audio, RFC 2833 DTMF, mute, hold/resume, and hangup) with no external PBX or audio hardware required:

```sh
git clone https://github.com/5060-Solutions/aria-client.git
cd aria-client
cargo test --workspace
```

Or add `aria-client` directly to your application's `Cargo.toml`:

```toml
[dependencies]
aria-client = { git = "https://github.com/5060-Solutions/aria-client.git" }
```

> Downstream workspaces that depend on `aria-client` via git also need Cargo's `[patch.crates-io]` override for `webrtc-audio-processing-sys` from [`5060-Solutions/webrtc-audio-processing`](https://github.com/5060-Solutions/webrtc-audio-processing) (until published cleanly to crates.io); see [Cargo.toml](Cargo.toml#L29-L30).

### Minimal voice client example

```rust,no_run
use aria_client::{
    AccountSpec, Apm, AriaClient, ClientConfig, ClientEvent, InboundAudio, MediaSecurity,
    PbxFlavor, SipTransport,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let client = AriaClient::start(ClientConfig {
    user_agent: "my-phone/0.1".into(),
    media_ip: None,
    rtp_ports: (20_000, 20_100),
    srtp: MediaSecurity::Required,
    apm: Apm::Client, // WebRTC AEC3; use Apm::Off behind CallKit/Telecom hardware AEC
    listeners: Vec::new(),
    keepalive_secs: 25,
}).await?;

let mut events = client.subscribe();
let account = client.register(AccountSpec {
    label: "front-desk".into(),
    registrar: "sips:pbx.example.com:5061".into(),
    outbound_proxy: None,
    user: "1001".into(),
    password: "secret".into(),
    transport: SipTransport::Tls,
    pbx: PbxFlavor::Aria,
    expires_secs: 300,
    ca_pem: None,
    trusted_sources: Vec::new(),
}).await?;

while let Ok(ev) = events.recv().await {
    match ev {
        ClientEvent::IncomingCall { call } => {
            client.answer(call.call_id).await?;
            if let Some(mut audio) = client.take_audio(call.call_id).await {
                // Read decoded 16 kHz / 20 ms mono frames & send mic audio via `audio.sink`
                if let Some(InboundAudio::Pcm16k(_frame)) = audio.rx.recv().await {
                    audio.sink.send_pcm16k(&vec![0_i16; aria_client::FRAME_SAMPLES]);
                }
            }
        }
        ClientEvent::CallEnded { .. } => break,
        _ => {}
    }
}

let _ = account;
client.shutdown().await?;
# Ok(())
# }
```

---

## Architecture

![Aria Client architecture: App/Audio Layer <-> AriaClient actor <-> aria-sip and aria-media](assets/architecture.svg)

`AriaClient` keeps **policy, audio hardware, and UI** out of the core:

| Layer | Crate / Owner | Responsibility |
| --- | --- | --- |
| **Host app** | Tauri, Swift/Kotlin, CLI, daemon | Captures/plays audio devices, shows call UI or screen-pop, persists credentials |
| **Client core** | [`aria-client`](src/lib.rs) | Manages registration & call actor, maps SIP dialogs to media sessions, emits `ClientEvent`, hands off `CallAudio` |
| **SIP stack** | [`aria-sip`](crates/sip/src/lib.rs) | Sans-IO RFC 3261 user agent (`SipStack`) + Tokio UDP/TCP/TLS runtime (`SipRuntime`), clean-room RFC 3263 resolver & dialog route sets |
| **Media path** | [`aria-media`](crates/media/src/lib.rs) | SDP/SDES-SRTP offer/answer, Opus/PCMU/PCMA codecs via [`rtp-engine`](https://github.com/5060-Solutions/rtp-engine), WebRTC AEC3, jitter playout, DTMF |

---

## Call control & events

Every method on `AriaClient` is async and safe to call from UI threads, Tauri command handlers, or server workers:

| Operation | Method | SIP / Media behavior |
| --- | --- | --- |
| **Registration** | `register(spec)` / `unregister(id)` | Digest auth (MD5 / SHA-256), half-expiry refresh, `423 Interval Too Brief` backoff, RFC 5626 outbound flow recovery & keepalives |
| **Call setup** | `dial(acct, target)` / `answer(call)` / `decline(call, code)` | Offers SDES-SRTP + Opus/PCMU/PCMA/telephone-event; answers or rejects cleanly (`486`, `603`, etc.) |
| **In-call media** | `set_mute(call, bool)` / `set_hold(call, bool)` | Local mic mute at `AudioSink` plus re-INVITE / UPDATE `sendonly`/`recvonly`/`sendrecv` SDP negotiation (with RFC 3261 491 glare backoff) |
| **DTMF** | `send_dtmf(call, digit)` | RFC 2833 telephone-event over RTP with SIP `INFO` handling |
| **Transfers** | `transfer_blind(call, target)` / `transfer_attended(call, consult)` | Sends `REFER` (`Refer-To`, `Replaces` for attended consult legs) and tracks `sipfrag` progress |
| **Audio handoff** | `take_audio(call)` | Moves `(InboundAudio rx, AudioSink)` once to your device loop without locking callers into any specific audio backend |

`client.subscribe()` returns a `broadcast::Receiver<ClientEvent>` emitting:

- `RegistrationChanged { account_id, state }` (`Registering`, `Registered { expires_secs }`, `Unregistered`, `Failed`)
- `IncomingCall { call }` & `CallUpdated { call }` (`Dialing`, `Incoming`, `Active`, `Held`, `Ended`, local/remote hold, `FlowInfo`)
- `CallEnded { call_id, reason }` (`RemoteHangup`, `LocalHangup`, `Rejected { status }`, `Timeout`, `AckTimeout`, `SessionExpired`, `Transferred`, `MediaFailed`)
- `DtmfReceived { call_id, digit }`
- `TransferProgress { call_id, status }` / `TransferRefused { call_id, status }` / `Error { message }`

---

## Audio bridge & AEC

Rather than hard-coding `cpal`, AVAudioSession, or Oboe inside the signaling crate, `AriaClient::take_audio(call_id)` hands your app a [`CallAudio`](src/audio.rs) pair:

- **Fixed telemetry contract:** `16_000 Hz` mono signed 16-bit PCM (`SAMPLE_RATE_HZ = 16_000`), `320` samples per `20 ms` frame (`FRAME_SAMPLES = 320`, `FRAME_MS = 20`).
- **Two AEC modes ([`Apm`](src/types.rs)):**
  - `Apm::Client`: runs WebRTC AEC3 and noise suppression inside `aria-media` — designed for desktop (`cpal`/CoreAudio/WASAPI/ALSA) or raw audio devices.
  - `Apm::Off`: skips software AEC when native hardware echo cancellation (Apple `CallKit` / Android `VoiceCommunication`) is already in path.

---

## Security & PBXs

- **Memory & panic safety:** Workspace lints enforce `#![forbid(unsafe_code)]` across all three crates and deny `.unwrap()`, `.expect()`, and `panic!()` in non-test code.
- **Post-quantum TLS:** Outbound SIP over TLS uses `rustls` with `aws-lc-rs` and `prefer-post-quantum` key exchange enabled, strict per-account CA roots (`AccountSpec::ca_pem`) when connecting to private PBXs, and connection isolation when certificate trust changes.
- **SDES-SRTP:** Supports mandatory (`MediaSecurity::Required`) or opportunistic (`MediaSecurity::Optional`) encrypted RTP with replay protection and auth-tag verification.
- **Flow & header trust:** Only authenticated connections matching trusted registrar sources may inject Aria call metadata (`X-Aria-Flow-Id`, `X-Aria-Caller`, `X-Aria-Context`), blocking spoofed headers from untrusted peers.
- **PBX compatibility:** Tested against captured & golden protocol traces for **Aria**, **Asterisk**, and **FreeSWITCH** (`crates/sip/tests/traces.rs`).

---

## Crates

| Crate | Path | Description |
| --- | --- | --- |
| **`aria-client`** | [src/](src/) | High-level async client runtime, call & registration actor, SDP direction rewriter, PCM bridge |
| **`aria-sip`** | [crates/sip/](crates/sip/) | Sans-IO RFC 3261 SIP state machine, RFC 3263 DNS/port resolver, RFC 3261 route-set builder, Tokio UDP/TCP/TLS runtime |
| **`aria-media`** | [crates/media/](crates/media/) | SDP offer/answer & crypto negotiation, Opus/G.711 RTP/SRTP pump, WebRTC AEC3, jitter buffer, VAD, WAV recorder |

---

## Development

Native builds require `meson`, `ninja`, `clang`, `cmake`, `pkg-config`, and `libopus-dev` (on Linux) for `webrtc-audio-processing-sys` and `audiopus_sys`:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

---

## Ecosystem

| Repository | Role |
| --- | --- |
| **[`aria`](https://github.com/5060-Solutions/aria)** | Desktop & mobile business softphone with AI Voice noise reduction and video |
| **[`aria-mobile-core`](https://github.com/5060-Solutions/aria-mobile-core)** | Shared UniFFI mobile engine for iOS (`CallKit`) and Android (`ConnectionService`) |
| **[`aria-sip-core`](https://github.com/5060-Solutions/aria-sip-core)** | Shared SIP message parsing, RFC 2617/7616 digest auth, and RFC 3261 IDs |
| **[`rtp-engine`](https://github.com/5060-Solutions/rtp-engine)** | Rust RTP/SRTP engine, codecs, STUN, and WebRTC audio processing wrapper |
| **[`aria-push-gateway`](https://github.com/5060-Solutions/aria-push-gateway)** | Authenticated B2BUA SIP-to-push wakeup gateway for iOS & Android |

## License

Licensed under the [Apache License, Version 2.0](LICENSE). Copyright 2026 5060 Solutions, LTD.
