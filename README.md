# aria-client

Exportable Rust SIP & SRTP voice client core for desktop softphones, Tauri/staff apps, mobile native bridges, and headless voice services.

## Crates

- **`aria-client`** (workspace root): High-level `AriaClient` actor runtime managing SIP account registration, inbound/outbound calls, mute, hold/resume, RFC 2833 + SIP INFO DTMF, blind/attended transfer (`REFER`), Aria flow headers, and 20 ms PCM audio streams (`CallAudio`).
- **`aria-sip`** ([crates/sip](crates/sip/)): Sans-IO RFC 3261 SIP user agent and `tokio` UDP/TCP/TLS transport runtime (`SipStack`, `SipRuntime`).
- **`aria-media`** ([crates/media](crates/media/)): SDP/SDES-SRTP offer/answer negotiation, Opus/G.711 RTP/SRTP media pump, WebRTC AEC3/APM, jitter playout, VAD, and DTMF via `rtp-engine`.

## Quick Start

Add to your `Cargo.toml`:

```toml
[dependencies]
aria-client = { git = "https://github.com/5060-Solutions/aria-client.git" }
```

Minimal usage:

```rust,no_run
use aria_client::{
    AccountSpec, Apm, AriaClient, ClientConfig, ClientEvent, MediaSecurity, PbxFlavor, SipTransport,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let client = AriaClient::start(ClientConfig {
    user_agent: "my-softphone/0.1".into(),
    media_ip: None,
    rtp_ports: (20_000, 20_100),
    srtp: MediaSecurity::Required,
    apm: Apm::WebRtc,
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
    if let ClientEvent::IncomingCall { call } = ev {
        client.answer(call.call_id).await?;
        if let Some(mut audio) = client.take_audio(call.call_id).await {
            // Read 20 ms 16 kHz PCM frames from `audio.rx` and push outbound PCM via `audio.sink`.
            let _ = audio.rx.try_recv();
        }
        break;
    }
}
# client.shutdown().await?;
# let _ = account;
# Ok(())
# }
```

## Development

Native builds require `meson`, `ninja`, `clang`, `cmake`, `pkg-config`, and `libopus-dev` (on Linux) for `webrtc-audio-processing-sys` and `audiopus_sys`:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## License

Apache License 2.0. See [LICENSE](LICENSE).
