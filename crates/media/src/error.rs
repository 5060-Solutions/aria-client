//! Errors.

/// What can go wrong in the media layer.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// Every RTP port in the pool is leased.
    #[error("no RTP port is free")]
    PortsExhausted,
    /// A port range with no even port and its RTCP pair inside it.
    #[error("invalid RTP port range {first}-{last}")]
    InvalidPortRange {
        /// First port.
        first: u16,
        /// Last port.
        last: u16,
    },
    /// A sample rate conversion this crate does not do.
    #[error("cannot resample {from} Hz to {to} Hz")]
    UnsupportedRate {
        /// Source rate.
        from: u32,
        /// Target rate.
        to: u32,
    },
    /// A WAV file this crate cannot read.
    #[error("unreadable WAV: {0}")]
    Wav(&'static str),
    /// The OS random number generator failed.
    #[error("no randomness for SRTP keys")]
    Random,
    /// Socket I/O.
    #[error("media I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The RTP engine refused something.
    #[error("media engine: {0}")]
    Engine(String),
}
