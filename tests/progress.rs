//! A call placed here before it is answered: ringing, and audio that comes early.

use std::error::Error;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use aria_client::{
    AccountSpec, Apm, AriaClient, AudioCodec, CallInfo, CallProgress, CallState, ClientConfig,
    ClientEvent, FRAME_SAMPLES, InboundAudio, MediaSecurity, PbxFlavor, RegistrationState,
    SipTransport,
};
use aria_media::{
    ApmMode, AudioChunk, BRIDGE_UTTERANCE, CallMedia, JitterTargets, LocalMedia, MediaConfig,
    MediaIn, PortPool, SrtpPolicy, answer_sdp,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

static NEXT_PORTS: AtomicU16 = AtomicU16::new(20_000);

/// Ten ports nothing else has, below the ones the system hands out.
fn free_ports() -> (u16, u16) {
    loop {
        let first = NEXT_PORTS.fetch_add(10, Ordering::Relaxed);
        let free = |port| std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok();
        if (first..first + 10).all(free) {
            return (first, first + 9);
        }
    }
}

/// The PBX and the far end in one: it reads requests and answers as the test says.
struct FarEnd {
    stream: TcpStream,
    buffer: Vec<u8>,
}

impl FarEnd {
    /// The next request with this method, and its body.
    async fn request(&mut self, method: &str) -> TestResult<(String, String)> {
        loop {
            while let Some((head, body)) = self.take() {
                if head.starts_with(method) {
                    return Ok((head, body));
                }
            }
            let mut chunk = [0_u8; 4096];
            let read = tokio::time::timeout(Duration::from_secs(6), self.stream.read(&mut chunk))
                .await??;
            if read == 0 {
                return Err("the client closed the connection".into());
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn take(&mut self) -> Option<(String, String)> {
        let text = String::from_utf8_lossy(&self.buffer).into_owned();
        let trimmed = text.trim_start_matches("\r\n");
        let skipped = text.len() - trimmed.len();
        let (head, rest) = trimmed.split_once("\r\n\r\n")?;
        let length = header(head, "Content-Length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let body = rest.get(..length)?.to_owned();
        self.buffer.drain(..skipped + head.len() + 4 + length);
        Some((head.to_owned(), body))
    }

    async fn reply(&mut self, request: &str, status: &str, sdp: &str) -> TestResult {
        let mut out = format!("SIP/2.0 {status}\r\n");
        for name in ["Via", "From", "Call-ID", "CSeq"] {
            let value = header(request, name).unwrap_or_default();
            write!(out, "{name}: {value}\r\n")?;
        }
        let to = header(request, "To").unwrap_or_default();
        write!(out, "To: {to};tag=far\r\n")?;
        if request.starts_with("REGISTER") {
            let contact = header(request, "Contact").unwrap_or_default();
            write!(out, "Contact: {contact}\r\nExpires: 300\r\n")?;
        } else {
            let addr = self.stream.local_addr()?;
            write!(out, "Contact: <sip:far@{addr};transport=tcp>\r\n")?;
        }
        if !sdp.is_empty() {
            out.push_str("Content-Type: application/sdp\r\n");
        }
        write!(out, "Content-Length: {}\r\n\r\n{sdp}", sdp.len())?;
        self.stream.write_all(out.as_bytes()).await?;
        Ok(())
    }
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

/// Media of the far end for `offer`, and its answer.
async fn far_media(offer: &str) -> TestResult<(CallMedia, String)> {
    let ports = free_ports();
    let config = MediaConfig {
        public_ip: LOCAL,
        ports: PortPool::new(ports.0, ports.1)?,
        jitter: JitterTargets::default(),
        apm: ApmMode::Off,
        srtp: SrtpPolicy::Preferred,
    };
    let lease = config.ports.lease()?;
    let mut local = LocalMedia::new(LOCAL, lease.rtp_port());
    local.allow_loopback = true;
    let (answer, negotiated) = answer_sdp(offer, &local, SrtpPolicy::Preferred)?;
    Ok((aria_media::start(negotiated, lease, &config).await?, answer))
}

struct Dialed {
    client: AriaClient,
    events: broadcast::Receiver<ClientEvent>,
    far: FarEnd,
    call: u64,
    invite: String,
    offer: String,
}

/// A registered client that has just sent an INVITE.
async fn dialed() -> TestResult<Dialed> {
    let listener = TcpListener::bind((LOCAL, 0)).await?;
    let registrar = format!("sip:{}", listener.local_addr()?);
    let client = AriaClient::start(ClientConfig {
        media_ip: Some(LOCAL),
        rtp_ports: free_ports(),
        srtp: MediaSecurity::Preferred,
        apm: Apm::Off,
        ..ClientConfig::default()
    })
    .await?;
    let mut events = client.subscribe();
    let account = client
        .register(AccountSpec {
            label: "test".to_owned(),
            registrar: registrar.clone(),
            outbound_proxy: None,
            user: "1001".to_owned(),
            password: "secret".to_owned(),
            transport: SipTransport::Tcp,
            pbx: PbxFlavor::Aria,
            expires_secs: 300,
            ca_pem: None,
            trusted_sources: Vec::new(),
        })
        .await?;
    let (stream, _) = tokio::time::timeout(Duration::from_secs(6), listener.accept()).await??;
    let mut far = FarEnd {
        stream,
        buffer: Vec::new(),
    };
    let (register, _) = far.request("REGISTER").await?;
    far.reply(&register, "200 OK", "").await?;
    loop {
        if let ClientEvent::RegistrationChanged {
            state: RegistrationState::Registered { .. },
            ..
        } = tokio::time::timeout(Duration::from_secs(6), events.recv()).await??
        {
            break;
        }
    }
    let target = registrar.replacen("sip:", "sip:1002@", 1);
    let call = client.dial(account, &target).await?;
    let (invite, offer) = far.request("INVITE").await?;
    far.reply(&invite, "100 Trying", "").await?;
    Ok(Dialed {
        client,
        events,
        far,
        call,
        invite,
        offer,
    })
}

impl Dialed {
    /// The next change of the call that `wanted` accepts.
    async fn changed(&mut self, wanted: impl Fn(&CallInfo) -> bool) -> TestResult<CallInfo> {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(6), self.events.recv()).await??;
            if let ClientEvent::CallUpdated { call } = event
                && wanted(&call)
            {
                return Ok(call);
            }
        }
    }
}

fn tone() -> Vec<i16> {
    (0..FRAME_SAMPLES)
        .map(|i| if i % 16 < 8 { 8_000 } else { -8_000 })
        .collect()
}

fn loud(pcm: &[i16]) -> bool {
    pcm.iter().any(|s| s.unsigned_abs() > 3_000)
}

/// Sends a tone both ways for a second. Returns whether each end heard it: the client,
/// the far end.
async fn heard(audio: &mut aria_client::CallAudio, far: &mut CallMedia) -> (bool, bool) {
    let tone = tone();
    let (mut near_heard, mut far_heard) = (false, false);
    for _ in 0..50 {
        audio.sink.send_live_pcm16k(&tone, 100, 40);
        far.playout
            .push(BRIDGE_UTTERANCE, AudioChunk::Pcm16k(tone.clone()));
        tokio::time::sleep(Duration::from_millis(20)).await;
        while let Ok(item) = audio.rx.try_recv() {
            near_heard |= matches!(&item, InboundAudio::Pcm16k(f) if loud(&f[..]));
        }
        while let Ok(item) = far.frames.try_recv() {
            far_heard |= matches!(&item, MediaIn::Frame(f) if loud(&f.pcm16k[..]));
        }
    }
    (near_heard, far_heard)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_far_end_that_rings_without_audio_is_ringing() -> TestResult {
    let mut call = dialed().await?;
    // Over TCP a key would travel in the clear: none is offered.
    assert!(call.offer.contains("RTP/AVP ") && !call.offer.contains("a=crypto"));
    let invite = call.invite.clone();
    call.far.reply(&invite, "180 Ringing", "").await?;
    let info = call
        .changed(|c| c.progress == CallProgress::Ringing)
        .await?;
    assert_eq!(info.state, CallState::Dialing);
    assert_eq!((info.codec, info.encrypted), (None, None));
    assert!(call.client.take_audio(call.call).await.is_none());

    let (far, answer) = far_media(&call.offer).await?;
    call.far.reply(&invite, "200 OK", &answer).await?;
    let info = call.changed(|c| c.state == CallState::Active).await?;
    assert_eq!(info.progress, CallProgress::None);
    assert_eq!(
        (info.codec, info.encrypted),
        (Some(AudioCodec::Opus), Some(false))
    );
    far.stop().await;
    call.client.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn early_audio_is_heard_and_the_microphone_waits_for_the_answer() -> TestResult {
    let mut call = dialed().await?;
    let invite = call.invite.clone();
    let (mut far, answer) = far_media(&call.offer).await?;
    call.far
        .reply(&invite, "183 Session Progress", &answer)
        .await?;
    let info = call
        .changed(|c| c.progress == CallProgress::EarlyMedia)
        .await?;
    assert_eq!(info.state, CallState::Dialing);
    assert_eq!(info.codec, Some(AudioCodec::Opus));
    let mut audio = call
        .client
        .take_audio(call.call)
        .await
        .ok_or("no early audio")?;
    assert_eq!(heard(&mut audio, &mut far).await, (true, false));

    // The same answer again: the same media goes on, with the microphone open.
    call.far.reply(&invite, "200 OK", &answer).await?;
    let info = call.changed(|c| c.state == CallState::Active).await?;
    assert_eq!(info.progress, CallProgress::None);
    assert!(call.client.take_audio(call.call).await.is_none());
    assert_eq!(heard(&mut audio, &mut far).await, (true, true));
    far.stop().await;
    call.client.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_from_elsewhere_replaces_the_early_audio() -> TestResult {
    let mut call = dialed().await?;
    let invite = call.invite.clone();
    let (announcement, first) = far_media(&call.offer).await?;
    call.far
        .reply(&invite, "183 Session Progress", &first)
        .await?;
    call.changed(|c| c.progress == CallProgress::EarlyMedia)
        .await?;
    let mut early = call
        .client
        .take_audio(call.call)
        .await
        .ok_or("no early audio")?;

    // Plain media stays with the first address it hears: the announcement is over first.
    announcement.stop().await;
    let (mut person, second) = far_media(&call.offer).await?;
    call.far.reply(&invite, "200 OK", &second).await?;
    call.changed(|c| c.state == CallState::Active).await?;
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        while early.rx.recv().await.is_some() {}
    });
    assert!(ended.await.is_ok(), "the early audio ends");
    let mut audio = call
        .client
        .take_audio(call.call)
        .await
        .ok_or("no audio after the answer")?;
    assert_eq!(heard(&mut audio, &mut person).await, (true, true));
    person.stop().await;
    call.client.shutdown().await?;
    Ok(())
}
