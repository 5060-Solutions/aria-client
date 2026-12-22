![Aria Client · 5060 Solutions](assets/aria-client.svg)

[![CI](https://img.shields.io/github/actions/workflow/status/5060-Solutions/aria-client/ci.yml?branch=main&label=CI&color=0284c7)](https://github.com/5060-Solutions/aria-client/actions/workflows/ci.yml) [![Rust](https://img.shields.io/badge/Rust-2024-0b0b0f?logo=rust)](Cargo.toml) [![Media](https://img.shields.io/badge/rtp--engine-0.1-087f72)](https://github.com/5060-Solutions/rtp-engine) [![License](https://img.shields.io/badge/license-Apache--2.0-475569)](LICENSE)

**Aria Client** is the embeddable Rust SIP and SDES-SRTP voice engine used across [5060 Solutions](https://github.com/5060-Solutions) apps and services. It runs registration, call state, encryption, codecs, and echo cancellation in one crate while leaving audio hardware, notifications, and UI to the host application.

[Quick start](#quick-start) · [Usage](#usage) · [Architecture](#architecture) · [Call control & events](#call-control--events) · [Audio & AEC](#audio--aec) · [Security](#security) · [Ecosystem](#ecosystem)

## Quick start

Run two full SIP clients talking encrypted SDES-SRTP audio over loopback (registration, call setup, audio frames, DTMF, mute, hold/resume, decline, and hangup). It needs no external PBX or audio hardware:

```sh
git clone https://github.com/5060-Solutions/aria-client.git
cd aria-client
cargo test --test client
```

On Linux, native builds need `pkg-config`, `meson`, `ninja-build`, `clang`, `cmake`, and `libopus-dev` for `webrtc-audio-processing-sys` and `audiopus_sys`.

## Usage

Add `aria-client` to your `Cargo.toml` (and mirror the root `[patch.crates-io]` override for `webrtc-audio-processing-sys` from [Cargo.toml](Cargo.toml)):

```toml
[dependencies]
aria-client = { git = "https://github.com/5060-Solutions/aria-client.git" }
```

Register an account, answer an incoming call, and bridge 20 ms 16 kHz PCM frames via `CallAudio`:

```rust,no_run
use aria_client::{
    AccountSpec, Apm, AriaClient, ClientConfig, ClientEvent, FRAME_SAMPLES, InboundAudio,
    MediaSecurity, PbxFlavor, SipTransport,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let client = AriaClient::start(ClientConfig {
    user_agent: "my-phone/0.1".into(),
    media_ip: None,
    rtp_ports: (20_000, 20_100),
    srtp: MediaSecurity::Required,
    apm: Apm::Client, // WebRTC AEC3; use Apm::Off behind hardware AEC (CallKit / Telecom)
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
                while let Some(InboundAudio::Pcm16k(_frame)) = audio.rx.recv().await {
                    audio.sink.send_pcm16k(&[0_i16; FRAME_SAMPLES]);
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

A phone app woken by a push has no registration to ring on: a gateway holds the SIP dialog and passes the caller's SDP offer over HTTPS. `client.answer_offer(&offer)` answers it with the same media engine and returns an `ExternalCall` (answer SDP, hold offers, mute, DTMF, stop) and its `CallAudio`.

## Architecture

![Aria Client architecture: Host App <-> AriaClient <-> aria-sip and aria-media](assets/architecture.svg)

| Component | Path | Responsibility |
| --- | --- | --- |
| **`aria-client`** | [src/](src/) | Async registration/call actor, hold SDP rewriting, 16 kHz PCM channel handoff |
| **`aria-sip`** | [crates/sip/](crates/sip/) | Sans-IO RFC 3261 stack, digest auth, route sets, RFC 3263 resolver, Tokio UDP/TCP/TLS |
| **`aria-media`** | [crates/media/](crates/media/) | SDP/SDES-SRTP negotiation, Opus/PCMU/PCMA via `rtp-engine`, WebRTC AEC3, jitter playout |

## Call control & events

| Operation | Method | Behavior |
| --- | --- | --- |
| Accounts | `register` / `unregister` | Digest auth (MD5 / SHA-256), half-expiry refresh, `423` backoff, RFC 5626 keepalives |
| Calls | `dial` / `answer` / `decline` / `hangup` | Offers SRTP + Opus/G.711/telephone-event; rejects with status codes (`486`, `603`, …) |
| Media | `set_mute` / `set_hold` | Mutes `AudioSink` locally; renegotiates `sendonly`/`recvonly`/`sendrecv` with `491` glare backoff |
| DTMF | `send_dtmf` | RFC 2833 RTP telephone-event and SIP `INFO` |
| Transfers | `transfer_blind` / `transfer_attended` | `REFER` (`Refer-To` / `Replaces`) with `sipfrag` progress events |
| Audio | `take_audio` | Returns `(InboundAudio rx, AudioSink)` once per active call |

`client.subscribe()` returns a `broadcast::Receiver<ClientEvent>` with `RegistrationChanged`, `IncomingCall`, `CallUpdated`, `CallEnded`, `DtmfReceived`, `TransferProgress`, `TransferRefused`, and `Error`.

## Audio & AEC

`AriaClient::take_audio(call_id)` decouples signaling/SRTP from audio device drivers (`cpal`, `AVAudioSession`, `Oboe`) over a single sample contract: **`16_000 Hz` mono signed 16-bit PCM**, `320` samples per `20 ms` frame (`SAMPLE_RATE_HZ`, `FRAME_SAMPLES`, `FRAME_MS`).

- `Apm::Client` runs WebRTC AEC3 and noise suppression inside `aria-media` for desktop or raw audio capture.
- `Apm::Off` bypasses software AEC when hardware cancellation (CallKit / Android `VoiceCommunication`) is active.

## Security

- **`#![forbid(unsafe_code)]`:** Enforced across all crates in the workspace alongside `.unwrap()`, `.expect()`, and `panic!()` bans in non-test code.
- **Post-quantum TLS:** Outbound SIP TLS uses `rustls` with `aws-lc-rs` and `prefer-post-quantum`, per-account custom CA pinning (`AccountSpec::ca_pem`), and connection isolation when certificate trust changes.
- **SDES-SRTP & source trust:** Supports mandatory (`MediaSecurity::Required`) or optional SRTP with replay protection and auth-tag verification, while stripping `X-Aria-*` metadata from untrusted peers.
- **PBX test traces:** Checked against golden protocol fixtures for Aria, Asterisk, and FreeSWITCH (`cargo test --workspace`).

## Ecosystem

| Repository | Role |
| --- | --- |
| **[`aria`](https://github.com/5060-Solutions/aria)** | Desktop & mobile business softphone with AI Voice and video |
| **[`aria-mobile-core`](https://github.com/5060-Solutions/aria-mobile-core)** | Shared UniFFI mobile engine for iOS (`CallKit`) and Android (`ConnectionService`) |
| **[`aria-sip-core`](https://github.com/5060-Solutions/aria-sip-core)** | Shared SIP header parser, RFC 2617/7616 digest auth, and RFC 3261 IDs |
| **[`rtp-engine`](https://github.com/5060-Solutions/rtp-engine)** | Rust RTP/SRTP transport, codecs, STUN, and WebRTC audio processing |
| **[`aria-push-gateway`](https://github.com/5060-Solutions/aria-push-gateway)** | Authenticated B2BUA SIP-to-push gateway for iOS & Android |

## License

Licensed under the [Apache License, Version 2.0](LICENSE). Copyright 2026 5060 Solutions, LTD.
