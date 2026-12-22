//! Media for a call whose signaling happens outside this client's SIP stack.
//!
//! A phone app that is woken by a push has no SIP registration to ring on: a push
//! gateway holds the SIP dialog and hands the app the caller's SDP offer over HTTPS.
//! [`crate::AriaClient::answer_offer`] turns that offer into an SDP answer and running
//! media, and [`ExternalCall`] controls it. Ending the dialog is the host's to do.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use aria_media::{LocalMedia, MediaConfig, answer_sdp};
use tokio::sync::mpsc;

use crate::audio::{ActiveMedia, CallAudio};
use crate::sdp::sdp_with_direction;
use crate::types::{AudioCodec, ClientError};

/// Running media of a call that was answered outside the SIP stack.
///
/// Dropping it leaves the media task to end on its own; call [`ExternalCall::stop`].
pub struct ExternalCall {
    media: ActiveMedia,
    local_sdp: String,
}

impl ExternalCall {
    pub(crate) async fn answer(
        cfg: &MediaConfig,
        offer: &str,
    ) -> Result<(Self, CallAudio), ClientError> {
        let failed = |e: String| ClientError::Media(e);
        let lease = cfg.ports.lease().map_err(|e| failed(e.to_string()))?;
        let mut local = LocalMedia::new(cfg.public_ip, lease.rtp_port());
        local.allow_loopback = cfg.public_ip.is_loopback();
        let (local_sdp, negotiated) =
            answer_sdp(offer, &local, cfg.srtp).map_err(|e| failed(e.to_string()))?;
        let media = aria_media::start(negotiated, lease, cfg)
            .await
            .map_err(|e| failed(e.to_string()))?;
        // Digits also arrive on `CallAudio::rx`; there is no event stream for this call.
        let (dtmf_tx, _) = mpsc::unbounded_channel();
        let (media, audio) = ActiveMedia::attach(media, Arc::new(AtomicBool::new(false)), dtmf_tx);
        Ok((Self { media, local_sdp }, audio))
    }

    /// The codec in use.
    #[must_use]
    pub fn codec(&self) -> AudioCodec {
        self.media.describe().0
    }

    /// Whether the media runs over SRTP.
    #[must_use]
    pub fn is_encrypted(&self) -> bool {
        self.media.describe().1
    }

    /// The SDP answer, to be sent to whoever holds the dialog.
    #[must_use]
    pub fn local_sdp(&self) -> &str {
        &self.local_sdp
    }

    /// The SDP offer that places the call on hold (`true`) or resumes it (`false`).
    /// Each one has a newer session version than the last, so an offer the far end
    /// refused can simply be followed by another.
    pub fn hold_sdp(&mut self, hold: bool) -> String {
        let direction = if hold { "sendonly" } else { "sendrecv" };
        self.local_sdp = sdp_with_direction(&self.local_sdp, direction);
        self.local_sdp.clone()
    }

    /// Mutes or unmutes local outbound microphone audio.
    pub fn set_muted(&self, muted: bool) {
        self.media.set_muted(muted);
    }

    /// Sends one DTMF digit (`0-9`, `*`, `#`, `A-D`) over RFC 4733.
    ///
    /// # Errors
    /// Fails if the digit is invalid or the far end did not negotiate telephone events.
    pub fn send_dtmf(&self, digit: char) -> Result<(), ClientError> {
        self.media
            .send_dtmf(digit)
            .map_err(|e| ClientError::Media(e.to_string()))
    }

    /// Stops the media and returns its RTP ports.
    pub async fn stop(self) {
        self.media.stop().await;
    }
}
