//! SDP stays opaque in the SIP stack: offers go to the media crate (V2) as received,
//! and its answers and offers go out as given. The stack only checks what it must to
//! carry a body safely: the content type, UTF-8, and that it is not empty.

/// The SDP content type.
pub const CONTENT_TYPE: &str = "application/sdp";

/// The largest SDP body accepted from the media crate.
pub const MAX_SDP: usize = 16 * 1024;

/// Whether `sdp` can be carried in a message: non-empty, bounded, no NUL.
#[must_use]
pub fn carriable(sdp: &str) -> bool {
    !sdp.trim().is_empty() && sdp.len() <= MAX_SDP && !sdp.contains('\0')
}

/// An SDP offer or answer from a message body, if the body is SDP.
pub(crate) fn from_body(content_type: Option<&str>, body: &[u8]) -> Option<String> {
    if content_type != Some(CONTENT_TYPE) || body.is_empty() {
        return None;
    }
    std::str::from_utf8(body).ok().map(str::to_owned)
}
