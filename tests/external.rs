//! A call whose SDP is exchanged outside the SIP stack, over real SRTP on loopback.

use std::error::Error;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use aria_client::{
    AriaClient, ClientConfig, ClientError, FRAME_SAMPLES, InboundAudio, MediaSecurity,
};
use aria_media::{
    ApmMode, AudioChunk, BRIDGE_UTTERANCE, JitterTargets, LocalMedia, MediaConfig, MediaIn,
    PortPool, SrtpPolicy, accept_answer, offer_sdp,
};

type TestResult = Result<(), Box<dyn Error>>;

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

async fn client(srtp: MediaSecurity, ports: (u16, u16)) -> Result<AriaClient, ClientError> {
    AriaClient::start(ClientConfig {
        media_ip: Some(LOCAL),
        rtp_ports: ports,
        srtp,
        ..ClientConfig::default()
    })
    .await
}

#[tokio::test]
async fn an_offer_from_outside_sip_is_answered_with_two_way_audio() -> TestResult {
    let client = client(MediaSecurity::Required, (61_000, 61_009)).await?;
    let far = MediaConfig {
        public_ip: LOCAL,
        ports: PortPool::new(61_100, 61_109)?,
        jitter: JitterTargets::default(),
        apm: ApmMode::Off,
        srtp: SrtpPolicy::Required,
    };
    let lease = far.ports.lease()?;
    let mut local = LocalMedia::new(LOCAL, lease.rtp_port());
    local.allow_loopback = true;
    let (offer, pending) = offer_sdp(&local, SrtpPolicy::Required)?;

    let (mut call, mut audio) = client.answer_offer(&offer).await?;
    let negotiated = accept_answer(pending, call.local_sdp())?;
    let mut caller = aria_media::start(negotiated, lease, &far).await?;

    let tone: Vec<i16> = (0..FRAME_SAMPLES)
        .map(|i| if i % 16 < 8 { 8_000 } else { -8_000 })
        .collect();
    let loud = |pcm: &[i16]| pcm.iter().any(|s| s.unsigned_abs() > 3_000);
    let (mut near_heard, mut far_heard) = (false, false);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !(near_heard && far_heard) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{near_heard} {far_heard}"
        );
        audio.sink.send_pcm16k(&tone);
        caller
            .playout
            .push(BRIDGE_UTTERANCE, AudioChunk::Pcm16k(tone.clone()));
        tokio::time::sleep(Duration::from_millis(20)).await;
        while let Ok(item) = audio.rx.try_recv() {
            near_heard |= matches!(&item, InboundAudio::Pcm16k(f) if loud(&f[..]));
        }
        while let Ok(item) = caller.frames.try_recv() {
            far_heard |= matches!(&item, MediaIn::Frame(f) if loud(&f.pcm16k[..]));
        }
    }

    call.set_muted(true);
    assert!(audio.sink.is_muted());
    call.send_dtmf('5')?;
    let digit = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(item) = caller.frames.recv().await {
            if let MediaIn::Dtmf(d) = item {
                return Some(d);
            }
        }
        None
    })
    .await?;
    assert_eq!(digit, Some('5'));

    let origin = |sdp: &str| sdp.lines().find(|l| l.starts_with("o=")).map(str::to_owned);
    let answered = origin(call.local_sdp());
    let held = call.hold_sdp(true);
    assert!(held.contains("a=sendonly"));
    assert_ne!(origin(&held), answered);
    let resumed = call.hold_sdp(false);
    assert!(resumed.contains("a=sendrecv"));
    assert_ne!(origin(&resumed), origin(&held));

    call.stop().await;
    caller.stop().await;
    Ok(())
}

#[tokio::test]
async fn an_unusable_offer_is_refused_and_gives_its_port_back() -> TestResult {
    // One RTP/RTCP pair: a leaked lease would make the last answer fail.
    let client = client(MediaSecurity::Required, (61_200, 61_201)).await?;
    for bad in [
        "",
        "v=0\r\n",
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 4000 RTP/AVP 0\r\n",
    ] {
        assert!(matches!(
            client.answer_offer(bad).await,
            Err(ClientError::Media(_))
        ));
    }
    let mut local = LocalMedia::new(LOCAL, 61_300);
    local.allow_loopback = true;
    let (offer, _pending) = offer_sdp(&local, SrtpPolicy::Required)?;
    let (call, _audio) = client.answer_offer(&offer).await?;
    call.stop().await;
    Ok(())
}
