//! Splitting a TCP or TLS byte stream into SIP messages (RFC 3261 §18.3) and RFC 5626
//! keepalives. Sans-IO: the runtime pushes what it reads.
//!
//! Each push scans only the bytes it adds (a slowloris dripping one byte at a time
//! costs linear time), and the header section is capped at [`MAX_HEADER_SECTION`]
//! whatever the message limit.

use bytes::Bytes;

/// The largest header section a stream message may have.
pub const MAX_HEADER_SECTION: usize = 32 * 1024;

/// One item read from a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// A complete SIP message.
    Message(Bytes),
    /// A double-CRLF keepalive ping (answer with a single CRLF).
    Ping,
    /// A single-CRLF keepalive pong.
    Pong,
}

/// Why a stream must be closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// A message (or a header section still without its end) over the limit.
    #[error("message over the stream size limit")]
    TooLarge,
    /// A message without `Content-Length`, which a stream requires.
    #[error("message without Content-Length on a stream")]
    NoContentLength,
    /// A `Content-Length` that is not a number, or two of them.
    #[error("malformed Content-Length")]
    Malformed,
}

/// Accumulates stream bytes and yields whole messages.
#[derive(Debug)]
pub struct StreamFramer {
    buf: Vec<u8>,
    max: usize,
    /// How far the search for the end of the header section has got.
    scanned: usize,
    /// Once a message's header section is complete: its total length, so a body that
    /// arrives a byte at a time is not re-parsed per byte.
    pending_total: Option<usize>,
}

impl StreamFramer {
    /// A framer refusing messages over `max` bytes.
    #[must_use]
    pub fn new(max: usize) -> Self {
        Self {
            buf: Vec::new(),
            max,
            scanned: 0,
            pending_total: None,
        }
    }

    /// Bytes held for a message not yet complete.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    fn consume(&mut self, n: usize) {
        self.buf.drain(..n);
        self.scanned = 0;
        self.pending_total = None;
    }

    /// Adds bytes and returns every complete frame.
    ///
    /// # Errors
    /// A [`FrameError`] means the stream is unusable and should be closed.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Frame>, FrameError> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            if self.buf.starts_with(b"\r\n") {
                if self.buf.starts_with(b"\r\n\r\n") {
                    self.consume(4);
                    out.push(Frame::Ping);
                    continue;
                }
                if self.buf.len() == 3 {
                    // "\r\n\r" may be the start of a ping.
                    break;
                }
                self.consume(2);
                out.push(Frame::Pong);
                continue;
            }
            if self.buf.is_empty() {
                break;
            }
            if let Some(total) = self.pending_total {
                if self.buf.len() < total {
                    break;
                }
                let msg: Vec<u8> = self.buf.drain(..total).collect();
                self.scanned = 0;
                self.pending_total = None;
                out.push(Frame::Message(Bytes::from(msg)));
                continue;
            }
            // Resume the search where the last one stopped (less 3, for a terminator
            // split across pushes).
            let from = self.scanned.saturating_sub(3);
            let found = self
                .buf
                .get(from..)
                .and_then(|tail| find(tail, b"\r\n\r\n"))
                .map(|i| i + from);
            let Some(end) = found else {
                self.scanned = self.buf.len();
                if self.buf.len() > self.max.min(MAX_HEADER_SECTION) {
                    return Err(FrameError::TooLarge);
                }
                break;
            };
            if end > MAX_HEADER_SECTION {
                return Err(FrameError::TooLarge);
            }
            let head_len = end + 4;
            let length = content_length(self.buf.get(..end).unwrap_or_default())?;
            let total = head_len.checked_add(length).ok_or(FrameError::TooLarge)?;
            if total > self.max {
                return Err(FrameError::TooLarge);
            }
            if self.buf.len() < total {
                // Only the body is missing: remember how long the message is.
                self.pending_total = Some(total);
                break;
            }
            let msg: Vec<u8> = self.buf.drain(..total).collect();
            self.scanned = 0;
            out.push(Frame::Message(Bytes::from(msg)));
        }
        Ok(out)
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The `Content-Length` of a header section: exactly one, on an unfolded line.
fn content_length(head: &[u8]) -> Result<usize, FrameError> {
    let text = String::from_utf8_lossy(head);
    let mut found = None;
    for line in text.split("\r\n").skip(1) {
        if line.starts_with([' ', '\t']) {
            // A continuation of the previous header, not a header of its own.
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("l") {
            if found.is_some() {
                return Err(FrameError::Malformed);
            }
            let value = value.trim();
            if value.is_empty() || value.len() > 9 || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(FrameError::Malformed);
            }
            found = Some(value.parse().map_err(|_| FrameError::Malformed)?);
        }
    }
    found.ok_or(FrameError::NoContentLength)
}
