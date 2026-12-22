//! One call's media on rtp-engine's headless stream: one tokio task per
//! call, no OS threads.
//!
//! Inbound, every 20 ms: RTP → SRTP → jitter buffer → decode at the codec's
//! rate → resample to 16 kHz → in-band DTMF → echo cancellation (the agent's
//! own outbound audio is the reference) → VAD, level and echo estimate →
//! [`MediaIn::Frame`]. RFC 4733 digits and RTP timeouts come out as
//! [`MediaIn::Dtmf`] and [`MediaIn::NoRtp`].
//!
//! Outbound, every 20 ms: the [`Playout`] queue (silence when empty) → echo
//! canceller reference → resample to the codec's rate → encode → SRTP → RTP.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use rtp_engine::CodecType;
use rtp_engine::jitter::JitterMode;
use rtp_engine::srtp::SrtpContext;
use rtp_engine::stream::{MediaStream, SrtpPair, StreamConfig, StreamEvent};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};

use crate::dtmf::InbandDetector;
use crate::frame::{FRAME_SAMPLES, PIPELINE_RATE};
use crate::{
    Codec, EchoCanceller, EnergyVad, InFrame, MediaConfig, MediaError, MediaIn, MediaStats,
    Negotiated, Playout, PortLease, Resampler, Vad,
};

/// Frames buffered for a slow consumer before new ones are dropped: 1 s.
const FRAME_QUEUE: usize = 50;
/// Queue slots frames may not take: kept for digits and timeout reports.
const RESERVED_SLOTS: usize = 4;
/// How often RTCP goes out and the stats are refreshed.
const RTCP_INTERVAL: Duration = Duration::from_secs(5);
const STATS_INTERVAL: Duration = Duration::from_secs(1);
/// A sender this far behind (the process was suspended) starts afresh instead of
/// catching up packet by packet.
const SEND_CATCH_UP: Duration = Duration::from_millis(200);

fn codec_type(codec: Codec) -> CodecType {
    match codec {
        Codec::Opus => CodecType::Opus,
        Codec::Pcmu => CodecType::Pcmu,
        Codec::Pcma => CodecType::Pcma,
        Codec::G722 => CodecType::G722,
        Codec::G729 => CodecType::G729,
    }
}

fn engine(e: &rtp_engine::Error) -> MediaError {
    MediaError::Engine(e.to_string())
}

/// What the call's owner can ask of its media task.
#[derive(Debug)]
enum Control {
    Dtmf(char),
}

/// A running call's media.
#[derive(Debug)]
pub struct CallMedia {
    /// The caller's audio and events, 20 ms at a time.
    pub frames: mpsc::Receiver<MediaIn>,
    /// The agent's outbound queue.
    pub playout: Playout,
    /// Counters, refreshed every second.
    pub stats: watch::Receiver<MediaStats>,
    control: mpsc::Sender<Control>,
    task: tokio::task::JoinHandle<()>,
    local: SocketAddr,
    codec: Codec,
    encrypted: bool,
}

impl CallMedia {
    /// Send a DTMF digit as RFC 4733 events (it replaces the next 100 ms of
    /// outbound audio).
    ///
    /// # Errors
    /// [`MediaError::Engine`] if the call has ended or `digit` is not a DTMF
    /// digit.
    pub fn send_dtmf(&self, digit: char) -> Result<(), MediaError> {
        if crate::dtmf::tone(digit, PIPELINE_RATE, 1, 0.0).is_none() {
            return Err(MediaError::Engine(format!("not a DTMF digit: {digit:?}")));
        }
        self.control
            .try_send(Control::Dtmf(digit))
            .map_err(|_| MediaError::Engine("the call's media has stopped".to_owned()))
    }

    /// The codec in use.
    #[must_use]
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Whether the media runs over SRTP, both ways.
    #[must_use]
    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }

    /// The local RTP address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Stop the call's media and wait until its sockets have closed and its
    /// ports are back in the pool.
    pub async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }

    /// Whether the media task is still running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        !self.task.is_finished()
    }
}

impl Drop for CallMedia {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn srtp_pair(neg: &Negotiated) -> Result<Option<SrtpPair>, MediaError> {
    let Some(keys) = &neg.srtp else {
        return Ok(None);
    };
    let context = |material: &crate::KeyMaterial| {
        let bytes = material.as_bytes();
        SrtpContext::new(&bytes[..16], &bytes[16..]).map_err(|e| engine(&e))
    };
    Ok(Some(SrtpPair {
        inbound: context(&keys.remote)?,
        outbound: context(&keys.local)?,
    }))
}

async fn bind(ip: IpAddr, port: u16) -> Result<UdpSocket, MediaError> {
    let any = match ip {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    Ok(UdpSocket::bind(SocketAddr::new(any, port)).await?)
}

/// Start a call's media on the leased ports, from the negotiated SDP.
///
/// # Errors
/// [`MediaError::Io`] if the ports cannot be bound, [`MediaError::Engine`]
/// for an unusable codec or key, [`MediaError::UnsupportedRate`] never in
/// practice (every codec's rate is supported).
pub async fn start(
    neg: Negotiated,
    lease: PortLease,
    cfg: &MediaConfig,
) -> Result<CallMedia, MediaError> {
    let media_socket = bind(cfg.public_ip, lease.rtp_port()).await?;
    let control_socket = bind(cfg.public_ip, lease.rtcp_port()).await?;
    let local = media_socket.local_addr()?;

    let (used, encrypted) = (neg.codec, neg.srtp.is_some());
    let codec = codec_type(neg.codec);
    let mut config = StreamConfig::new(codec, neg.remote);
    config.payload_type = neg.payload_type;
    config.dtmf_payload_type = neg.dtmf_pt;
    config.jitter = JitterMode::Adaptive {
        target_ms: cfg.jitter.target_ms,
        min_ms: cfg.jitter.min_ms,
        max_ms: cfg.jitter.max_ms,
    };
    let stream = MediaStream::new(media_socket, config, srtp_pair(&neg)?)
        .map_err(|e| engine(&e))?
        .with_rtcp(control_socket);

    let pipeline = Pipeline {
        aec: EchoCanceller::new(cfg.apm),
        up: Resampler::new(neg.codec.pcm_rate(), PIPELINE_RATE)?,
        down: Resampler::new(PIPELINE_RATE, neg.codec.pcm_rate())?,
        inband: InbandDetector::new(PIPELINE_RATE)?,
        vad: EnergyVad::new(),
        rfc4733_seen: false,
    };

    let (frames_tx, frames) = mpsc::channel(FRAME_QUEUE);
    let (control, control_rx) = mpsc::channel(16);
    let (stats_tx, stats) = watch::channel(MediaStats::default());
    let playout = Playout::new();
    // The lease goes into the task, so the ports return to the pool only
    // after the sockets on them have closed.
    let task = tokio::spawn(run(
        lease,
        stream,
        pipeline,
        playout.clone(),
        frames_tx,
        control_rx,
        stats_tx,
    ));
    tracing::debug!(%local, codec = ?neg.codec, srtp = neg.srtp.is_some(), "call media started");
    Ok(CallMedia {
        frames,
        playout,
        stats,
        control,
        task,
        local,
        codec: used,
        encrypted,
    })
}

/// The per-call signal chain.
struct Pipeline {
    aec: EchoCanceller,
    up: Resampler,
    down: Resampler,
    inband: InbandDetector,
    vad: EnergyVad,
    /// Once the peer sends RFC 4733, in-band detection stops, so one press
    /// sent both ways is one digit.
    rfc4733_seen: bool,
}

impl Pipeline {
    /// One decoded inbound frame in; the frames and digits it completes out.
    fn inbound(&mut self, pcm: &[i16], out: &mut Vec<MediaIn>) {
        let wide = self.up.process(pcm);
        if !self.rfc4733_seen
            && let Some(digit) = self.inband.push(&wide)
        {
            out.push(MediaIn::Dtmf(digit));
        }
        for cleaned in self.aec.capture(&wide) {
            out.push(MediaIn::Frame(InFrame {
                speech_prob: self.vad.speech_prob(&cleaned.stt[..]),
                level_db: cleaned.level_db,
                echo_return_db: cleaned.echo_return_db,
                pcm16k: cleaned.stt,
                raw16k: cleaned.raw,
                cancelled: cleaned.cancelled,
                at: Instant::now(),
            }));
        }
    }

    /// The next outbound frame at 16 kHz in; the codec-rate PCM to send out.
    fn outbound(&mut self, frame: &[i16; FRAME_SAMPLES]) -> Vec<i16> {
        self.aec.render(frame);
        self.down.process(frame)
    }
}

async fn run(
    // First, so it is dropped last: after the stream and its sockets.
    lease: PortLease,
    mut stream: MediaStream,
    mut pipeline: Pipeline,
    playout: Playout,
    frames: mpsc::Sender<MediaIn>,
    mut control: mpsc::Receiver<Control>,
    stats: watch::Sender<MediaStats>,
) {
    let _lease = lease;
    let mut send = tokio::time::interval(Duration::from_millis(20));
    // A late tick is made up for: skipping it would send slower than real time, and the
    // audio still to send would wait longer with every late one.
    send.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
    let mut rtcp = tokio::time::interval(RTCP_INTERVAL);
    let mut report = tokio::time::interval(STATS_INTERVAL);
    let mut digits = 0u32;
    let mut dropped_frames = 0u64;
    let mut events = Vec::new();
    loop {
        tokio::select! {
            event = stream.recv_frame() => {
                match event {
                    Ok(StreamEvent::Frame(frame)) => pipeline.inbound(&frame.pcm, &mut events),
                    Ok(StreamEvent::Dtmf(event)) => {
                        pipeline.rfc4733_seen = true;
                        events.push(MediaIn::Dtmf(event.digit));
                    }
                    Ok(StreamEvent::Timeout { silent_for }) => events.push(MediaIn::NoRtp {
                        for_ms: u32::try_from(silent_for.as_millis()).unwrap_or(u32::MAX),
                    }),
                    Err(e) => {
                        tracing::warn!(error = %e, "call media stopped: receive failed");
                        break;
                    }
                }
                for event in events.drain(..) {
                    if matches!(event, MediaIn::Dtmf(_)) {
                        digits += 1;
                    }
                    // Frames leave the last few slots free, so a consumer
                    // that falls behind loses audio, never a digit or a
                    // timeout report.
                    if matches!(event, MediaIn::Frame(_)) && frames.capacity() <= RESERVED_SLOTS {
                        dropped_frames += 1;
                        continue;
                    }
                    match frames.try_send(event) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => dropped_frames += 1,
                        Err(mpsc::error::TrySendError::Closed(_)) => return,
                    }
                }
            }
            due = send.tick() => {
                if due.elapsed() > SEND_CATCH_UP {
                    send.reset();
                }
                let next = playout.next_frame();
                let pcm = pipeline.outbound(&next.unwrap_or([0; FRAME_SAMPLES]));
                if let Err(e) = stream.send_frame(&pcm).await {
                    tracing::debug!(error = %e, "RTP send failed");
                }
            }
            command = control.recv() => match command {
                Some(Control::Dtmf(digit)) => {
                    if let Err(e) = stream.send_dtmf(digit) {
                        tracing::debug!(error = %e, "DTMF not sent");
                    }
                }
                None => break,
            },
            _ = rtcp.tick() => {
                if let Err(e) = stream.rtcp_tick().await {
                    tracing::debug!(error = %e, "RTCP send failed");
                }
            }
            _ = report.tick() => {
                stats.send_replace(snapshot(&stream, &pipeline, digits, dropped_frames));
            }
        }
    }
    stats.send_replace(snapshot(&stream, &pipeline, digits, dropped_frames));
}

fn snapshot(
    stream: &MediaStream,
    pipeline: &Pipeline,
    digits: u32,
    dropped_frames: u64,
) -> MediaStats {
    let s = stream.stats();
    MediaStats {
        packets_in: s.packets_received,
        packets_out: s.packets_sent,
        packets_lost: s.jitter.packets_lost,
        dropped_unauthenticated: s.dropped_unauthenticated,
        dropped_replayed: s.dropped_replayed,
        dropped_source: s.dropped_source,
        dropped_malformed: s.dropped_malformed,
        jitter_ms: s.jitter.observed_jitter_ms,
        jitter_delay_ms: s.jitter.current_delay_ms,
        jitter_depth: s.jitter.buffer_depth,
        latched: s.latched,
        erle_db: pipeline.aec.erle_db(),
        digits,
        frames_dropped: dropped_frames,
    }
}
