//! The codecs a call can use.

/// An audio codec, as negotiated in SDP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    /// Opus at 48 kHz: offered first, for wideband audio through PBXs that
    /// pass it.
    Opus,
    /// G.711 μ-law: the PSTN default in North America.
    Pcmu,
    /// G.711 A-law: the PSTN default elsewhere.
    Pcma,
    /// G.722 wideband: desk phones on internal transfers. Accepted, not
    /// offered.
    G722,
    /// G.729's payload type. Never negotiated: rtp-engine's codec on it is not
    /// ITU-T G.729 compatible, so a G.729 call would carry noise both ways.
    /// It comes back with a conformant implementation.
    G729,
}

impl Codec {
    /// The codecs offered, in preference order.
    pub const OFFERED: [Self; 3] = [Self::Opus, Self::Pcmu, Self::Pcma];
    /// Every codec an answer may pick, in preference order. Not G.729 (see
    /// [`Self::G729`]): a G.729-only offer gets 488.
    pub const ACCEPTED: [Self; 4] = [Self::Opus, Self::Pcmu, Self::Pcma, Self::G722];

    /// The payload type: static for the G.7xx codecs, 111 by convention for
    /// Opus (an answer uses whatever the offer used).
    #[must_use]
    pub fn payload_type(self) -> u8 {
        match self {
            Self::Opus => 111,
            Self::Pcmu => 0,
            Self::Pcma => 8,
            Self::G722 => 9,
            Self::G729 => 18,
        }
    }

    /// The RTP clock rate, as the `a=rtpmap` line names it.
    #[must_use]
    pub fn rtp_clock(self) -> u32 {
        match self {
            Self::Opus => 48_000,
            // RFC 3551 §4.5.2: G.722's RTP clock is 8000 though its audio is 16 kHz.
            Self::Pcmu | Self::Pcma | Self::G722 | Self::G729 => 8000,
        }
    }

    /// The rate of the PCM the codec encodes and decodes.
    #[must_use]
    pub fn pcm_rate(self) -> u32 {
        match self {
            Self::Opus => 48_000,
            Self::G722 => 16_000,
            Self::Pcmu | Self::Pcma | Self::G729 => 8000,
        }
    }

    /// PCM samples in one 20 ms packet.
    #[must_use]
    pub fn frame_samples(self) -> usize {
        usize::try_from(self.pcm_rate() / 50).unwrap_or(0)
    }

    /// The encoding name in `a=rtpmap`.
    #[must_use]
    pub fn sdp_name(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Pcmu => "PCMU",
            Self::Pcma => "PCMA",
            Self::G722 => "G722",
            Self::G729 => "G729",
        }
    }

    /// The `a=rtpmap` value: `PCMU/8000`, `opus/48000/2`.
    #[must_use]
    pub fn rtpmap(self) -> String {
        match self {
            Self::Opus => "opus/48000/2".to_owned(),
            other => format!("{}/{}", other.sdp_name(), other.rtp_clock()),
        }
    }

    /// The codec an `a=rtpmap` names, matching name and clock.
    #[must_use]
    pub fn from_rtpmap(name: &str, clock: u32) -> Option<Self> {
        Self::ACCEPTED
            .into_iter()
            .find(|c| c.sdp_name().eq_ignore_ascii_case(name) && c.rtp_clock() == clock)
    }

    /// The codec a static payload type means without an `a=rtpmap`.
    #[must_use]
    pub fn from_static(pt: u8) -> Option<Self> {
        [Self::Pcmu, Self::Pcma, Self::G722]
            .into_iter()
            .find(|c| c.payload_type() == pt)
    }
}
