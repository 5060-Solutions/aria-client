//! Just enough WAV for canned prompts and fixtures: mono 16-bit PCM, μ-law
//! or A-law.

use crate::MediaError;
use crate::g711;

/// Decoded mono audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wav {
    /// Sample rate.
    pub rate: u32,
    /// Linear samples.
    pub samples: Vec<i16>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(at)?,
        *b.get(at + 1)?,
        *b.get(at + 2)?,
        *b.get(at + 3)?,
    ]))
}

/// Parse a WAV file: mono, 16-bit PCM (format 1), A-law (6) or μ-law (7),
/// plain or `WAVE_FORMAT_EXTENSIBLE`. Other chunks are skipped.
///
/// # Errors
/// [`MediaError::Wav`] for anything else, or a truncated file.
pub fn parse(bytes: &[u8]) -> Result<Wav, MediaError> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(MediaError::Wav("not a RIFF WAVE file"));
    }
    let mut at = 12;
    let mut format: Option<(u16, u32, u16)> = None;
    while let (Some(id), Some(size)) = (bytes.get(at..at + 4), u32_at(bytes, at + 4)) {
        let size = usize::try_from(size).map_err(|_| MediaError::Wav("chunk too large"))?;
        let body = at + 8;
        let end = body
            .checked_add(size)
            .ok_or(MediaError::Wav("chunk too large"))?;
        match id {
            b"fmt " => {
                let mut tag = u16_at(bytes, body).ok_or(MediaError::Wav("short fmt chunk"))?;
                let channels = u16_at(bytes, body + 2).ok_or(MediaError::Wav("short fmt chunk"))?;
                let rate = u32_at(bytes, body + 4).ok_or(MediaError::Wav("short fmt chunk"))?;
                let bits = u16_at(bytes, body + 14).ok_or(MediaError::Wav("short fmt chunk"))?;
                if tag == 0xFFFE {
                    tag = u16_at(bytes, body + 24).ok_or(MediaError::Wav("short fmt chunk"))?;
                }
                if channels != 1 {
                    return Err(MediaError::Wav("not mono"));
                }
                format = Some((tag, rate, bits));
            }
            b"data" => {
                let (tag, rate, bits) = format.ok_or(MediaError::Wav("data before fmt"))?;
                let data = bytes
                    .get(body..end.min(bytes.len()))
                    .ok_or(MediaError::Wav("truncated data"))?;
                let samples = match (tag, bits) {
                    (1, 16) => data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| i16::from_le_bytes(*b))
                        .collect(),
                    (6, 8) => data.iter().map(|b| g711::alaw_decode(*b)).collect(),
                    (7, 8) => data.iter().map(|b| g711::ulaw_decode(*b)).collect(),
                    _ => return Err(MediaError::Wav("unsupported sample format")),
                };
                return Ok(Wav { rate, samples });
            }
            _ => {}
        }
        // Chunks are padded to an even length.
        at = end + (size & 1);
    }
    Err(MediaError::Wav("no data chunk"))
}

fn header(format: u16, rate: u32, bits: u16, data_len: usize) -> Vec<u8> {
    let data_len = u32::try_from(data_len).unwrap_or(u32::MAX - 36);
    let block = bits / 8;
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&format.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out
}

/// A mono 16-bit PCM WAV file.
#[must_use]
pub fn encode_pcm16(rate: u32, samples: &[i16]) -> Vec<u8> {
    let mut out = header(1, rate, 16, samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// An 8 kHz μ-law WAV file of already-encoded bytes (format 7), the shape
/// canned prompts are cached in.
#[must_use]
pub fn encode_mulaw_8k(ulaw: &[u8]) -> Vec<u8> {
    let mut out = header(7, 8000, 8, ulaw.len());
    out.extend_from_slice(ulaw);
    out
}
