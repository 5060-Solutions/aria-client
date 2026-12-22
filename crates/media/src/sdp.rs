//! SDP offer and answer for one audio stream (RFC 3264), with SDES-SRTP keys
//! (RFC 4568).
//!
//! The agent offers Opus, PCMU and PCMA, plus `telephone-event`, at 20 ms.
//! An answer picks by the agent's preference, not the offerer's order, and
//! also accepts G.722 (never G.729: see [`Codec::G729`]). Only the first
//! `m=audio` line is used.
//!
//! What a peer's SDP may not do: aim the agent's media at an address no peer
//! can have (loopback, unspecified, multicast, broadcast, link-local, or a
//! privileged port); use SDES keys the agent cannot honour (session
//! parameters, the 32-bit tag suite, an MKI, a key that is not 30 bytes);
//! echo the agent's own key back; put telephone-event on the audio payload
//! type; or answer a ptime other than 20 ms.

use std::fmt;
use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::Codec;

/// The one SRTP crypto suite supported.
const SUITE: &str = "AES_CM_128_HMAC_SHA1_80";
/// Master key and salt.
const KEY_LEN: usize = 30;

/// Whether SRTP is required.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrtpPolicy {
    /// SRTP when the peer offers it, plain RTP otherwise. Offers are plain.
    Optional,
    /// SRTP whenever the peer can, plain RTP otherwise. Offers are `RTP/AVP` with a
    /// key, which a peer without SRTP ignores and one with it answers with its own;
    /// a key in a peer's `RTP/AVP` offer is taken the same way. Only for signaling
    /// that hides the keys (TLS, HTTPS).
    Preferred,
    /// SRTP or no call: for signalling over TLS across the internet, where
    /// plain RTP would undo it. Offers carry keys; offers and answers
    /// without them are refused.
    Required,
}

/// SDES master key and salt for one direction. Its `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyMaterial([u8; KEY_LEN]);

impl KeyMaterial {
    /// Fresh random keying material from the OS.
    ///
    /// # Errors
    /// [`SdpError::Random`] if the OS random source fails.
    pub fn generate() -> Result<Self, SdpError> {
        let mut key = [0u8; KEY_LEN];
        getrandom::fill(&mut key).map_err(|_| SdpError::Random)?;
        Ok(Self(key))
    }

    /// Key material from an `inline:` value: exactly 30 bytes of base64.
    #[must_use]
    pub fn from_base64(text: &str) -> Option<Self> {
        let bytes = STANDARD.decode(text.trim()).ok()?;
        Some(Self(bytes.as_slice().try_into().ok()?))
    }

    /// The `inline:` value.
    #[must_use]
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }

    /// The raw key and salt.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl fmt::Debug for KeyMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyMaterial(..)")
    }
}

/// The SRTP keys of one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtpKeys {
    /// Ours, sent in our SDP: encrypts what we send.
    pub local: KeyMaterial,
    /// Theirs, from their SDP: decrypts what we receive.
    pub remote: KeyMaterial,
    /// The `a=crypto` tag the keys were agreed under.
    pub tag: u32,
}

/// What we put in SDP about ourselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMedia {
    /// The address media should be sent to (the host's public IP).
    pub ip: IpAddr,
    /// The local RTP port.
    pub port: u16,
    /// The `telephone-event` payload type to offer.
    pub dtmf_pt: u8,
    /// The `o=` session id and version.
    pub session_id: u64,
    /// Accept a loopback media address from the peer. Only for tests and
    /// local development: in production a loopback target would aim the
    /// agent's RTP at the host's own services.
    pub allow_loopback: bool,
}

impl LocalMedia {
    /// Media at `ip:port`, offering `telephone-event` on 101.
    #[must_use]
    pub fn new(ip: IpAddr, port: u16) -> Self {
        let mut id = [0u8; 4];
        let session_id = getrandom::fill(&mut id).map_or(1, |()| u64::from(u32::from_be_bytes(id)));
        Self {
            ip,
            port,
            dtmf_pt: 101,
            session_id,
            allow_loopback: false,
        }
    }
}

/// The result of negotiation: everything the media path needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negotiated {
    /// The audio codec.
    pub codec: Codec,
    /// The payload type it is carried on.
    pub payload_type: u8,
    /// The `telephone-event` payload type, if both sides have it.
    pub dtmf_pt: Option<u8>,
    /// Where to send media.
    pub remote: SocketAddr,
    /// The SRTP keys, if the call is encrypted.
    pub srtp: Option<SrtpKeys>,
    /// Packetization time, ms.
    pub ptime_ms: u32,
}

/// An offer we sent, waiting for its answer.
#[derive(Debug, Clone)]
pub struct PendingOffer {
    policy: SrtpPolicy,
    local_key: Option<KeyMaterial>,
    allow_loopback: bool,
}

impl PendingOffer {
    /// The key our offer carried, if it carried one.
    #[must_use]
    pub fn local_key(&self) -> Option<&KeyMaterial> {
        self.local_key.as_ref()
    }
}

/// Why negotiation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SdpError {
    /// No usable audio stream (none, or rejected with port 0).
    #[error("no audio stream")]
    NoAudio,
    /// No codec in common.
    #[error("no codec in common")]
    NoCommonCodec,
    /// SRTP is required and the peer did not offer a usable key.
    #[error("SRTP is required")]
    SrtpRequired,
    /// No connection address for the stream.
    #[error("no connection address")]
    NoAddress,
    /// The OS random source failed.
    #[error("no randomness for SRTP keys")]
    Random,
    /// A media address or port no real peer has: loopback, unspecified,
    /// multicast, broadcast, link-local, or a privileged port.
    #[error("unusable media address")]
    BadAddress,
    /// A packetization time other than 20 ms.
    #[error("unsupported ptime")]
    UnsupportedPtime,
}

impl SdpError {
    /// The SIP status to refuse the INVITE with.
    #[must_use]
    pub fn sip_status(self) -> u16 {
        match self {
            Self::Random => 500,
            Self::NoAudio
            | Self::NoCommonCodec
            | Self::SrtpRequired
            | Self::NoAddress
            | Self::BadAddress
            | Self::UnsupportedPtime => 488,
        }
    }
}

/// A crypto attribute we can use.
#[derive(Debug)]
struct Crypto {
    tag: u32,
    key: KeyMaterial,
}

/// The parts of a session description this crate reads.
#[derive(Debug, Default)]
struct Parsed {
    session_ip: Option<IpAddr>,
    media_ip: Option<IpAddr>,
    port: Option<u16>,
    secure: bool,
    formats: Vec<u8>,
    rtpmaps: Vec<(u8, String, u32)>,
    crypto: Option<Crypto>,
    ptime: Option<u32>,
}

fn parse_ip(rest: &str) -> Option<IpAddr> {
    let mut parts = rest.split_whitespace();
    let (net, kind, addr) = (parts.next()?, parts.next()?, parts.next()?);
    if net != "IN" || !matches!(kind, "IP4" | "IP6") {
        return None;
    }
    // A multicast address may carry /ttl; unicast is all this handles.
    addr.split('/').next()?.parse().ok()
}

fn parse_crypto(rest: &str) -> Option<Crypto> {
    let mut parts = rest.split_whitespace();
    let tag = parts.next()?.parse().ok()?;
    if parts.next()? != SUITE {
        return None;
    }
    let params = parts.next()?.strip_prefix("inline:")?;
    // Session parameters (UNENCRYPTED_SRTP, KDR, ...) change how the keys are
    // used, and none is supported: the line cannot be honoured.
    if parts.next().is_some() {
        return None;
    }
    let mut fields = params.split('|');
    let key = KeyMaterial::from_base64(fields.next()?)?;
    // A lifetime is fine; an MKI is not supported.
    if fields.any(|f| f.contains(':')) {
        return None;
    }
    Some(Crypto { tag, key })
}

fn parse(sdp: &str) -> Parsed {
    let mut parsed = Parsed::default();
    // 0: session level, 1: the first audio section, 2: anything after it.
    let mut section = 0;
    for line in sdp.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("m=") {
            if section == 0 && rest.starts_with("audio ") {
                section = 1;
                let mut parts = rest.split_whitespace().skip(1);
                parsed.port = parts.next().and_then(|p| p.split('/').next()?.parse().ok());
                let proto = parts.next().unwrap_or_default();
                parsed.secure = proto == "RTP/SAVP";
                parsed.formats = parts.filter_map(|f| f.parse().ok()).collect();
            } else {
                section = 2;
            }
            continue;
        }
        match section {
            0 => {
                if let Some(rest) = line.strip_prefix("c=") {
                    parsed.session_ip = parse_ip(rest);
                }
            }
            1 => {
                if let Some(rest) = line.strip_prefix("c=") {
                    parsed.media_ip = parse_ip(rest);
                } else if let Some(rest) = line.strip_prefix("a=rtpmap:") {
                    let Some((pt, map)) = rest.split_once(char::is_whitespace) else {
                        continue;
                    };
                    let mut map = map.trim().split('/');
                    if let (Ok(pt), Some(name), Some(Ok(clock))) =
                        (pt.parse(), map.next(), map.next().map(str::parse))
                    {
                        parsed.rtpmaps.push((pt, name.to_owned(), clock));
                    }
                } else if let Some(rest) = line.strip_prefix("a=crypto:") {
                    if parsed.crypto.is_none() {
                        parsed.crypto = parse_crypto(rest);
                    }
                } else if let Some(rest) = line.strip_prefix("a=ptime:") {
                    parsed.ptime = rest.trim().parse().ok();
                }
            }
            _ => {}
        }
    }
    parsed
}

impl Parsed {
    /// What a payload type in the m= line carries: its rtpmap if it has one,
    /// else the static assignment.
    fn codec_of(&self, pt: u8) -> Option<Codec> {
        match self.rtpmaps.iter().find(|(p, _, _)| *p == pt) {
            Some((_, name, clock)) => Codec::from_rtpmap(name, *clock),
            None => Codec::from_static(pt),
        }
    }

    /// The telephone-event payload type at 8000 Hz, if offered.
    fn dtmf_pt(&self) -> Option<u8> {
        self.rtpmaps
            .iter()
            .find(|(pt, name, clock)| {
                name.eq_ignore_ascii_case("telephone-event")
                    && *clock == 8000
                    && self.formats.contains(pt)
            })
            .map(|(pt, _, _)| *pt)
    }

    /// The first codec of `preference` the peer listed, with its PT.
    fn pick(&self, preference: &[Codec]) -> Option<(Codec, u8)> {
        preference.iter().find_map(|wanted| {
            self.formats
                .iter()
                .find(|pt| self.codec_of(**pt) == Some(*wanted))
                .map(|pt| (*wanted, *pt))
        })
    }

    fn remote(&self, allow_loopback: bool) -> Result<SocketAddr, SdpError> {
        let port = self.port.filter(|p| *p != 0).ok_or(SdpError::NoAudio)?;
        let ip = self
            .media_ip
            .or(self.session_ip)
            .ok_or(SdpError::NoAddress)?;
        if port < 1024 || !usable_peer(ip, allow_loopback) {
            return Err(SdpError::BadAddress);
        }
        Ok(SocketAddr::new(ip, port))
    }
}

/// Whether `ip` can be a real media peer: not unspecified, multicast,
/// broadcast, link-local, or (unless allowed) loopback.
fn usable_peer(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_link_local()
                || (v4.is_loopback() && !allow_loopback))
        }
        IpAddr::V6(v6) => {
            let link_local = v6.segments()[0] & 0xffc0 == 0xfe80;
            !(v6.is_unspecified()
                || v6.is_multicast()
                || link_local
                || (v6.is_loopback() && !allow_loopback))
        }
    }
}

fn address_line(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => format!("IN IP4 {v4}"),
        IpAddr::V6(v6) => format!("IN IP6 {v6}"),
    }
}

/// Write a session description for `codecs` (codec, PT) and DTMF.
fn write(
    local: &LocalMedia,
    codecs: &[(Codec, u8)],
    dtmf: Option<u8>,
    crypto: Option<(u32, &KeyMaterial)>,
    demand_srtp: bool,
) -> String {
    let address = address_line(local.ip);
    let proto = if crypto.is_some() && demand_srtp {
        "RTP/SAVP"
    } else {
        "RTP/AVP"
    };
    let mut formats: Vec<String> = codecs.iter().map(|(_, pt)| pt.to_string()).collect();
    formats.extend(dtmf.map(|pt| pt.to_string()));
    let mut sdp = format!(
        "v=0\r\no=aria {id} {id} {address}\r\ns=aria\r\nc={address}\r\nt=0 0\r\n\
         m=audio {port} {proto} {formats}\r\n",
        id = local.session_id,
        port = local.port,
        formats = formats.join(" "),
    );
    for (codec, pt) in codecs {
        let _ = write!(sdp, "a=rtpmap:{pt} {}\r\n", codec.rtpmap());
        if *codec == Codec::Opus {
            let _ = write!(sdp, "a=fmtp:{pt} useinbandfec=1\r\n");
        }
    }
    if let Some(pt) = dtmf {
        let _ = write!(
            sdp,
            "a=rtpmap:{pt} telephone-event/8000\r\na=fmtp:{pt} 0-16\r\n"
        );
    }
    sdp.push_str("a=ptime:20\r\na=sendrecv\r\n");
    if let Some((tag, key)) = crypto {
        let _ = write!(sdp, "a=crypto:{tag} {SUITE} inline:{}\r\n", key.to_base64());
    }
    sdp
}

/// Answer an offer.
///
/// # Errors
/// [`SdpError::NoAudio`] or [`SdpError::NoAddress`] for an offer without a
/// usable audio stream, [`SdpError::NoCommonCodec`], [`SdpError::SrtpRequired`]
/// when the policy requires SRTP and the offer has no usable key, and
/// [`SdpError::Random`] if no key could be made. All but the last map to 488.
pub fn answer_sdp(
    offer: &str,
    local: &LocalMedia,
    policy: SrtpPolicy,
) -> Result<(String, Negotiated), SdpError> {
    let parsed = parse(offer);
    let remote = parsed.remote(local.allow_loopback)?;
    let (codec, payload_type) = parsed
        .pick(&Codec::ACCEPTED)
        .ok_or(SdpError::NoCommonCodec)?;
    let crypto = if parsed.secure || policy == SrtpPolicy::Preferred {
        parsed.crypto.as_ref()
    } else {
        None
    };
    // A SAVP offer without a key the agent can use is refused, never answered
    // in the clear.
    if (policy == SrtpPolicy::Required || parsed.secure) && crypto.is_none() {
        return Err(SdpError::SrtpRequired);
    }
    let srtp = match crypto {
        Some(c) => Some(SrtpKeys {
            local: KeyMaterial::generate()?,
            remote: c.key.clone(),
            tag: c.tag,
        }),
        None => None,
    };
    let dtmf_pt = parsed.dtmf_pt().filter(|pt| *pt != payload_type);
    let answer = write(
        local,
        &[(codec, payload_type)],
        dtmf_pt,
        srtp.as_ref().map(|k| (k.tag, &k.local)),
        // The answer keeps the offer's profile (RFC 3264 6).
        parsed.secure,
    );
    Ok((
        answer,
        Negotiated {
            codec,
            payload_type,
            dtmf_pt,
            remote,
            srtp,
            ptime_ms: 20,
        },
    ))
}

/// Make an offer: Opus, PCMU and PCMA with telephone-event, and an SRTP key
/// when the policy requires SRTP (`RTP/SAVP`) or prefers it (`RTP/AVP`, so a peer
/// without SRTP can still answer).
///
/// # Errors
/// [`SdpError::Random`] if no key could be made.
pub fn offer_sdp(
    local: &LocalMedia,
    policy: SrtpPolicy,
) -> Result<(String, PendingOffer), SdpError> {
    let local_key = match policy {
        SrtpPolicy::Required | SrtpPolicy::Preferred => Some(KeyMaterial::generate()?),
        SrtpPolicy::Optional => None,
    };
    let codecs: Vec<(Codec, u8)> = Codec::OFFERED
        .iter()
        .map(|c| (*c, c.payload_type()))
        .collect();
    let offer = write(
        local,
        &codecs,
        Some(local.dtmf_pt),
        local_key.as_ref().map(|k| (1, k)),
        policy == SrtpPolicy::Required,
    );
    Ok((
        offer,
        PendingOffer {
            policy,
            local_key,
            allow_loopback: local.allow_loopback,
        },
    ))
}

/// Take the answer to our offer.
///
/// # Errors
/// As [`answer_sdp`]; [`SdpError::SrtpRequired`] when we offered a key and the
/// answer has none.
pub fn accept_answer(pending: PendingOffer, answer: &str) -> Result<Negotiated, SdpError> {
    let parsed = parse(answer);
    let remote = parsed.remote(pending.allow_loopback)?;
    let (codec, payload_type) = parsed
        .pick(&Codec::OFFERED)
        .ok_or(SdpError::NoCommonCodec)?;
    let dtmf_pt = parsed.dtmf_pt().filter(|pt| *pt != payload_type);
    let ptime_ms = parsed.ptime.unwrap_or(20);
    if ptime_ms != 20 {
        return Err(SdpError::UnsupportedPtime);
    }
    let preferred = pending.policy == SrtpPolicy::Preferred;
    let theirs = (parsed.secure || preferred)
        .then_some(parsed.crypto)
        .flatten();
    let srtp = match (pending.local_key, theirs) {
        // A PBX that copied our key line without reading it does not encrypt.
        (Some(local), Some(c)) if c.key == local && preferred && !parsed.secure => None,
        // Our own key echoed back would make our own packets, reflected,
        // authenticate as the peer's.
        (Some(local), Some(c)) if c.key == local => return Err(SdpError::SrtpRequired),
        (Some(local), Some(c)) => Some(SrtpKeys {
            local,
            remote: c.key,
            tag: c.tag,
        }),
        (Some(_), None) if preferred && !parsed.secure => None,
        (Some(_), None) => return Err(SdpError::SrtpRequired),
        (None, _) if pending.policy == SrtpPolicy::Required => return Err(SdpError::SrtpRequired),
        (None, _) => None,
    };
    Ok(Negotiated {
        codec,
        payload_type,
        dtmf_pt,
        remote,
        srtp,
        ptime_ms,
    })
}
