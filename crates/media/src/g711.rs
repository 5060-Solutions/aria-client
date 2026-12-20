//! G.711 μ-law and A-law (ITU-T G.711), for prompts and speech providers
//! that speak telephony-native 8 kHz audio.

const ULAW_BIAS: i32 = 0x84;
const ULAW_CLIP: i32 = 32_635;

/// One linear sample as a μ-law byte.
#[must_use]
pub fn ulaw_encode(sample: i16) -> u8 {
    let mut s = i32::from(sample);
    let sign = if s < 0 {
        s = -s;
        0x80
    } else {
        0
    };
    s = s.min(ULAW_CLIP) + ULAW_BIAS;
    let mut exponent = 7;
    let mut mask = 0x4000;
    while s & mask == 0 && exponent > 0 {
        exponent -= 1;
        mask >>= 1;
    }
    let mantissa = (s >> (exponent + 3)) & 0x0F;
    u8::try_from(!(sign | (exponent << 4) | mantissa) & 0xFF).unwrap_or(0xFF)
}

/// One μ-law byte as a linear sample.
#[must_use]
pub fn ulaw_decode(byte: u8) -> i16 {
    let u = i32::from(!byte);
    let exponent = (u >> 4) & 0x07;
    let mantissa = u & 0x0F;
    let magnitude = (((mantissa << 3) + ULAW_BIAS) << exponent) - ULAW_BIAS;
    let value = if u & 0x80 == 0 { magnitude } else { -magnitude };
    i16::try_from(value).unwrap_or(0)
}

/// Upper bounds of the A-law segments, on the 13-bit magnitude.
const ALAW_SEGMENTS: [i32; 8] = [0x1F, 0x3F, 0x7F, 0xFF, 0x1FF, 0x3FF, 0x7FF, 0xFFF];

/// One linear sample as an A-law byte.
#[must_use]
pub fn alaw_encode(sample: i16) -> u8 {
    let mut p = i32::from(sample) >> 3;
    let mask = if p >= 0 {
        0xD5
    } else {
        p = -p - 1;
        0x55
    };
    let code = match ALAW_SEGMENTS.iter().position(|end| p <= *end) {
        None => 0x7F,
        Some(segment) => {
            let shift = if segment < 2 { 1 } else { segment };
            let segment = i32::try_from(segment).unwrap_or(7);
            (segment << 4) | ((p >> shift) & 0x0F)
        }
    };
    u8::try_from((code ^ mask) & 0xFF).unwrap_or(0xD5)
}

/// One A-law byte as a linear sample.
#[must_use]
pub fn alaw_decode(byte: u8) -> i16 {
    let a = i32::from(byte ^ 0x55);
    let mut t = (a & 0x0F) << 4;
    let segment = (a & 0x70) >> 4;
    match segment {
        0 => t += 8,
        1 => t += 0x108,
        _ => {
            t += 0x108;
            t <<= segment - 1;
        }
    }
    let value = if a & 0x80 == 0 { -t } else { t };
    i16::try_from(value).unwrap_or(0)
}
