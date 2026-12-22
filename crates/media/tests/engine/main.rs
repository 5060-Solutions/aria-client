//! The media path on rtp-engine: real UDP on loopback, SRTP, echo
//! cancellation, DTMF both ways, and the ★ robustness tests.
#![cfg(feature = "engine")]

mod aec;
mod guard;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use aria_media::{
    ApmMode, AudioChunk, BargeInConfig, BargeInDetector, CallMedia, Codec, JitterTargets,
    LocalMedia, MediaConfig, MediaIn, Negotiated, PortPool, SrtpPolicy, accept_answer, answer_sdp,
    dtmf, offer_sdp, start, wav,
};
use num_traits::ToPrimitive;
use rtp_engine::rtp::RtpHeader;
use rtp_engine::srtp::SrtpContext;
use tokio::net::UdpSocket;

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Each test gets its own port range, so tests in parallel never collide.
static NEXT_RANGE: AtomicU16 = AtomicU16::new(36_000);

fn config(apm: ApmMode) -> Option<MediaConfig> {
    let first = NEXT_RANGE.fetch_add(20, Ordering::Relaxed);
    Some(MediaConfig {
        public_ip: LOOPBACK,
        ports: PortPool::new(first, first + 19).ok()?,
        jitter: JitterTargets::default(),
        apm,
        srtp: SrtpPolicy::Required,
    })
}

/// A fixture from `tests/fixtures/audio` at 16 kHz.
#[must_use]
pub fn fixture(name: &str) -> Option<Vec<i16>> {
    let path = format!(
        "{}/tests/fixtures/audio/{name}.wav",
        env!("CARGO_MANIFEST_DIR")
    );
    let parsed = wav::parse(&std::fs::read(path).ok()?).ok()?;
    (parsed.rate == 16_000).then_some(parsed.samples)
}

/// Two calls' media wired to each other through a real offer and answer:
/// `a` offers, `b` answers.
async fn pair(policy: SrtpPolicy, apm: ApmMode, dtmf: bool) -> Option<(CallMedia, CallMedia)> {
    let (mut a_cfg, mut b_cfg) = (config(apm)?, config(apm)?);
    a_cfg.srtp = policy;
    b_cfg.srtp = policy;
    let (a_lease, b_lease) = (a_cfg.ports.lease().ok()?, b_cfg.ports.lease().ok()?);
    let mut a_local = LocalMedia::new(LOOPBACK, a_lease.rtp_port());
    let mut b_local = LocalMedia::new(LOOPBACK, b_lease.rtp_port());
    // These tests run on loopback, which production refuses.
    a_local.allow_loopback = true;
    b_local.allow_loopback = true;
    if !dtmf {
        a_local.dtmf_pt = 0;
    }
    let (mut offer, pending) = offer_sdp(&a_local, policy).ok()?;
    if !dtmf {
        // An offer without telephone-event: in-band DTMF only.
        offer = offer
            .lines()
            .filter(|l| !l.contains("telephone-event") && !l.starts_with("a=fmtp:0"))
            .map(|l| {
                if l.starts_with("m=audio") {
                    l.trim_end_matches(" 0").replacen(" 111 0 8", " 0 8", 1)
                } else {
                    l.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\r\n");
        offer.push_str("\r\n");
    }
    let (answer, b_neg) = answer_sdp(&offer, &b_local, policy).ok()?;
    let a_neg = accept_answer(pending, &answer).ok()?;
    let a = start(a_neg, a_lease, &a_cfg).await.ok()?;
    let b = start(b_neg, b_lease, &b_cfg).await.ok()?;
    Some((a, b))
}

/// Local media on loopback, which production refuses and these tests use.
fn loopback_local(port: u16) -> LocalMedia {
    let mut local = LocalMedia::new(LOOPBACK, port);
    local.allow_loopback = true;
    local
}

/// Drain `media` for `for_ms`, collecting what arrived.
async fn collect(media: &mut CallMedia, for_ms: u64) -> Vec<MediaIn> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(for_ms);
    let mut out = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, media.frames.recv()).await {
        out.push(event);
    }
    out
}

fn energy(events: &[MediaIn]) -> f64 {
    events
        .iter()
        .filter_map(|e| match e {
            MediaIn::Frame(f) => Some(f.pcm16k.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>()),
            _ => None,
        })
        .sum()
}

fn tone(ms: usize) -> Vec<i16> {
    (0..ms * 16)
        .map(|n| {
            let t = f64::from(u32::try_from(n).unwrap_or(0)) / 16_000.0;
            (8000.0 * (2.0 * std::f64::consts::PI * 440.0 * t).sin())
                .round()
                .to_i16()
                .unwrap_or(0)
        })
        .collect()
}

/// Two ends that prefer SRTP use it, and each says so.
#[tokio::test]
async fn preferred_srtp_is_used_by_both_ends() {
    let (a, mut b) = pair(SrtpPolicy::Preferred, ApmMode::Off, true)
        .await
        .unwrap();
    assert!(a.is_encrypted() && b.is_encrypted());
    assert_eq!((a.codec(), b.codec()), (Codec::Opus, Codec::Opus));
    a.playout.push(1, AudioChunk::Pcm16k(tone(400)));
    assert!(energy(&collect(&mut b, 800).await) > 1e8);
}

#[tokio::test]
async fn call_media_round_trip_opus_srtp() {
    let (a, mut b) = pair(SrtpPolicy::Required, ApmMode::Off, true)
        .await
        .unwrap();
    a.playout.push(1, AudioChunk::Pcm16k(tone(1000)));
    let events = collect(&mut b, 1500).await;
    let frames = events
        .iter()
        .filter(|e| matches!(e, MediaIn::Frame(_)))
        .count();
    assert!(frames >= 50, "{frames} frames");
    assert!(energy(&events) > 1e9, "the tone came through");
    let stats = b.stats.borrow().clone();
    assert_eq!(stats.dropped_unauthenticated, 0);
    assert_eq!(stats.latched.map(|l| l.port()), Some(a.local_addr().port()));
}

#[tokio::test]
async fn call_media_round_trip_pcmu_plain() {
    let (a, mut b) = pair(SrtpPolicy::Optional, ApmMode::Off, false)
        .await
        .unwrap();
    a.playout.push(1, AudioChunk::Pcm16k(tone(600)));
    let events = collect(&mut b, 1000).await;
    assert!(energy(&events) > 1e9);
}

/// "0" is the way out to a person: heard as RFC 4733 one way and in-band
/// the other.
#[tokio::test]
async fn dtmf_zero_detected_both_ways() {
    let (a, mut b) = pair(SrtpPolicy::Required, ApmMode::TelephonyAgent, true)
        .await
        .unwrap();
    a.send_dtmf('0').unwrap();
    let digits: Vec<char> = collect(&mut b, 800)
        .await
        .into_iter()
        .filter_map(|e| match e {
            MediaIn::Dtmf(d) => Some(d),
            _ => None,
        })
        .collect();
    assert_eq!(digits, vec!['0'], "RFC 4733, once");

    // The other way, as tones in the audio, on a call with no telephone-event.
    let (mut c, d) = pair(SrtpPolicy::Optional, ApmMode::TelephonyAgent, false)
        .await
        .unwrap();
    d.playout.push(
        1,
        AudioChunk::Pcm16k(dtmf::tone('0', 16_000, 120, -10.0).unwrap()),
    );
    d.playout.finish(1);
    let digits: Vec<char> = collect(&mut c, 800)
        .await
        .into_iter()
        .filter_map(|e| match e {
            MediaIn::Dtmf(d) => Some(d),
            _ => None,
        })
        .collect();
    assert_eq!(digits, vec!['0'], "in-band, once");
    assert!(a.send_dtmf('x').is_err());
}

/// One answered call whose offerer is a raw socket: the test holds the key
/// the call decrypts with.
async fn answered(policy: SrtpPolicy) -> Option<(CallMedia, UdpSocket, Option<SrtpContext>)> {
    let cfg = config(ApmMode::Off)?;
    let lease = cfg.ports.lease().ok()?;
    let peer = UdpSocket::bind(SocketAddr::new(LOOPBACK, 0)).await.ok()?;
    let port = peer.local_addr().ok()?.port();
    let (key_ctx, key) = SrtpContext::generate().ok()?;
    let crypto = match policy {
        SrtpPolicy::Required | SrtpPolicy::Preferred => {
            format!("a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:{key}\r\n")
        }
        SrtpPolicy::Optional => String::new(),
    };
    let proto = if policy == SrtpPolicy::Required {
        "RTP/SAVP"
    } else {
        "RTP/AVP"
    };
    let offer = format!(
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\n\
         m=audio {port} {proto} 0 101\r\na=rtpmap:0 PCMU/8000\r\n\
         a=rtpmap:101 telephone-event/8000\r\n{crypto}"
    );
    let (_, neg): (String, Negotiated) =
        answer_sdp(&offer, &loopback_local(lease.rtp_port()), policy).ok()?;
    let media = start(neg, lease, &cfg).await.ok()?;
    peer.connect(media.local_addr()).await.ok()?;
    Some((
        media,
        peer,
        (policy == SrtpPolicy::Required).then_some(key_ctx),
    ))
}

fn rtp(seq: u16, payload: &[u8]) -> Vec<u8> {
    let mut packet = RtpHeader::new(0, seq, u32::from(seq) * 160, 0xCAFE).to_bytes();
    packet.extend_from_slice(payload);
    packet
}

async fn settle(media: &mut CallMedia) {
    let _ = collect(media, 1200).await;
}

/// ★ Packets that fail SRTP authentication are dropped, counted, and never
/// played; replays of real packets likewise.
#[tokio::test]
async fn srtp_auth_failure_and_replay_are_dropped() {
    let (mut media, peer, key) = answered(SrtpPolicy::Required).await.unwrap();
    let mut key = key.unwrap();
    let (mut forger, _) = SrtpContext::generate().unwrap();
    for seq in 0..20 {
        let bogus = forger.protect_rtp(&rtp(seq, &[0x00; 160])).unwrap();
        peer.send(&bogus).await.unwrap();
    }
    let real = key.protect_rtp(&rtp(100, &[0x00; 160])).unwrap();
    peer.send(&real).await.unwrap();
    peer.send(&real).await.unwrap();
    peer.send(&real).await.unwrap();
    settle(&mut media).await;
    let stats = media.stats.borrow().clone();
    assert_eq!(stats.dropped_unauthenticated, 20);
    assert_eq!(stats.dropped_replayed, 2);
    assert_eq!(stats.packets_in, 1);
    assert!(media.is_running());
}

/// ★ Whatever arrives on the RTP port, the call's media task survives it
/// and keeps working.
#[tokio::test]
async fn malformed_rtp_never_kills_the_call() {
    for policy in [SrtpPolicy::Optional, SrtpPolicy::Required] {
        let (mut media, peer, _) = answered(policy).await.unwrap();
        let mut x = 0x1234_5678u32;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        for n in 0..3000u32 {
            let len = usize::try_from(next() % 300).unwrap_or(0);
            let mut datagram: Vec<u8> = (0..len).map(|_| next().to_le_bytes()[0]).collect();
            if n % 3 == 0 && datagram.len() > 12 {
                // Mostly-valid headers reach deeper into the parser.
                datagram[0] = 0x80 | (datagram[0] & 0x3F);
            }
            let _ = peer.send(&datagram).await;
            if n % 200 == 0 {
                tokio::task::yield_now().await;
            }
        }
        let _ = collect(&mut media, 300).await;
        assert!(media.is_running(), "{policy:?}");
        let good = rtp(7, &[0xFF; 160]);
        let _ = peer.send(&good).await;
        let _ = collect(&mut media, 1200).await;
        assert!(media.is_running());
    }
}

/// ★ A flood of packets with scattered sequence numbers cannot grow the
/// jitter buffer past its bound.
#[tokio::test]
async fn jitter_buffer_is_bounded_under_a_flood() {
    let (mut media, peer, _) = answered(SrtpPolicy::Optional).await.unwrap();
    let mut x = 0xDEAD_BEEFu32;
    for n in 0..20_000u32 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        let seq = u16::try_from(x >> 16).unwrap_or(0);
        let _ = peer.send(&rtp(seq, &[0xFF; 160])).await;
        if n % 500 == 0 {
            tokio::task::yield_now().await;
        }
    }
    settle(&mut media).await;
    let stats = media.stats.borrow().clone();
    assert!(stats.packets_in > 1000, "{stats:?}");
    assert!(stats.jitter_depth <= 50, "{stats:?}");
    assert!(media.is_running());
}

/// The frame cadence keeps up: once audio flows, two seconds of RTP give
/// about a hundred frames.
#[tokio::test]
async fn frames_arrive_every_20ms() {
    let (a, mut b) = pair(SrtpPolicy::Optional, ApmMode::TelephonyAgent, true)
        .await
        .unwrap();
    a.playout.push(1, AudioChunk::Pcm16k(tone(4000)));
    let _ = collect(&mut b, 500).await;
    let started = Instant::now();
    let events = collect(&mut b, 2000).await;
    let frames = events
        .iter()
        .filter(|e| matches!(e, MediaIn::Frame(_)))
        .count();
    assert!(
        (85..=105).contains(&frames),
        "{frames} frames in {:?}",
        started.elapsed()
    );
}

/// End to end, a caller talking over the agent is detected within the
/// barge-in budget: the 450 ms rule plus the jitter buffer's 40 ms and a
/// frame of APM, from when the caller's speech left their phone.
///
/// Deterministic: it runs on tokio's paused clock, which the media pipeline
/// (rtp-engine's stream and the session's pacing) keeps time with, so the
/// latency is measured in media time and a loaded machine can't stretch it.
/// The detector is fed the same clock.
#[tokio::test(start_paused = true)]
async fn bargein_latency_end_to_end() {
    let latency = bargein_latency(|| tokio::time::Instant::now().into_std())
        .await
        .expect("no barge-in, or the flush did not stop the agent");
    assert!(
        latency <= Duration::from_millis(450 + 40 + 60),
        "{latency:?} of media time"
    );
    assert!(
        latency >= Duration::from_millis(200),
        "{latency:?}: fired before the 200 ms speech floor"
    );
}

/// Smoke test on the real clock, with a generous bound: the pipeline keeps up
/// with real time at all. The budget itself is checked in media time by
/// [`bargein_latency_end_to_end`]; this one only catches a pipeline that has
/// become far too slow, and tolerates a loaded machine.
#[tokio::test]
async fn bargein_latency_real_time_smoke() {
    let latency = bargein_latency(Instant::now)
        .await
        .expect("no barge-in, or the flush did not stop the agent");
    assert!(latency <= Duration::from_millis(2_000), "{latency:?}");
}

/// The agent talks, the caller interrupts; returns how long after the caller's
/// speech onset left their side the barge-in fired, on `clock` (`None`: it never
/// fired, or the setup failed).
async fn bargein_latency(clock: impl Fn() -> Instant) -> Option<Duration> {
    let (caller, mut agent) = pair(SrtpPolicy::Required, ApmMode::TelephonyAgent, true).await?;
    // The agent talks for a while.
    agent.playout.push(1, AudioChunk::Pcm16k(fixture("agent")?));
    let _ = collect(&mut agent, 2000).await;
    // Then the caller interrupts.
    let speech = fixture("quiet")?;
    let onset = speech
        .chunks(320)
        .position(|f| aria_media::level_db(f) > -45.0)?;
    let sent_at = clock() + Duration::from_millis(u64::try_from(onset).ok()? * 20);
    caller.playout.push(7, AudioChunk::Pcm16k(speech));
    let mut detector = BargeInDetector::new(BargeInConfig::default());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut fired = None;
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, agent.frames.recv()).await {
        if let MediaIn::Frame(frame) = event
            && let Some(barge) = detector.on_frame(&frame, agent.playout.is_speaking(), clock())
        {
            fired = Some(barge.at);
            break;
        }
    }
    let latency = fired?.saturating_duration_since(sent_at);
    let report = agent.playout.flush();
    (report.utterance == Some(1) && !agent.playout.is_speaking()).then_some(latency)
}

/// A consumer that falls a second behind loses frames, never a digit: DTMF
/// has slots of its own in the queue.
#[tokio::test]
async fn a_slow_consumer_never_loses_a_digit() {
    let (a, mut b) = pair(SrtpPolicy::Required, ApmMode::Off, true)
        .await
        .unwrap();
    a.playout.push(1, AudioChunk::Pcm16k(tone(3000)));
    // Nobody reads b for 1.5 s: its frame queue fills.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    a.send_dtmf('0').unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let events = collect(&mut b, 1000).await;
    let digits: Vec<char> = events
        .iter()
        .filter_map(|e| match e {
            MediaIn::Dtmf(d) => Some(*d),
            _ => None,
        })
        .collect();
    assert_eq!(digits, vec!['0']);
    assert!(b.stats.borrow().frames_dropped > 0, "the queue did fill");
}

/// Stopping a call frees its ports for the next call at once, even when the
/// pool has just the one.
#[tokio::test]
async fn a_dropped_call_frees_its_ports_for_the_next() {
    let first = NEXT_RANGE.fetch_add(2, Ordering::Relaxed);
    let single = MediaConfig {
        public_ip: LOOPBACK,
        ports: PortPool::new(first, first + 1).unwrap(),
        jitter: JitterTargets::default(),
        apm: ApmMode::Off,
        srtp: SrtpPolicy::Optional,
    };
    let negotiated = || Negotiated {
        codec: aria_media::Codec::Pcmu,
        payload_type: 0,
        dtmf_pt: Some(101),
        remote: SocketAddr::new(LOOPBACK, 40_000),
        srtp: None,
        ptime_ms: 20,
    };
    for _ in 0..5 {
        let lease = single.ports.lease().unwrap();
        let call = start(negotiated(), lease, &single).await.unwrap();
        call.stop().await;
    }
}

/// ★ Each call has its own echo canceller: the one running cancellation
/// reports its ERLE, the one without reports nothing.
#[cfg(feature = "apm")]
#[tokio::test]
async fn apm_config_is_per_call() {
    let (with, _peer_a) = pair(SrtpPolicy::Optional, ApmMode::TelephonyAgent, true)
        .await
        .unwrap();
    let (without, _peer_b) = pair(SrtpPolicy::Optional, ApmMode::Off, true)
        .await
        .unwrap();
    with.playout.push(1, AudioChunk::Pcm16k(tone(2500)));
    without.playout.push(1, AudioChunk::Pcm16k(tone(2500)));
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(
        with.stats.borrow().erle_db.is_some(),
        "the call with APM runs it"
    );
    assert!(without.stats.borrow().erle_db.is_none());
    assert!(with.is_running() && without.is_running());
}
