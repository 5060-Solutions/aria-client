//! aria-media's sans-IO parts: SDP, resampling, VAD, barge-in, DTMF,
//! playout, ports and the echo-return estimate. None of these touch rtp-engine;
//! the media path itself is in `tests/engine`.

mod bargein;
mod codec;
mod common;
mod dtmf;
mod echo;
mod playout;
mod ports;
mod resample;
mod sdp;
mod vad;
