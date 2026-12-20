use aria_media::{Codec, g711};

#[test]
fn g711_known_values() {
    // ITU-T G.711 tables: silence and full scale.
    assert_eq!(g711::ulaw_encode(0), 0xFF);
    assert_eq!(g711::alaw_encode(0), 0xD5);
    assert_eq!(g711::ulaw_decode(0xFF), 0);
    assert_eq!(g711::ulaw_decode(0x00), -32124);
    assert_eq!(g711::ulaw_decode(0x80), 32124);
    assert_eq!(g711::alaw_decode(0xD5), 8);
    assert_eq!(g711::alaw_decode(0x2A), -32256);
}

#[test]
fn g711_round_trips_within_its_quantization() {
    for s in (i16::MIN..=i16::MAX).step_by(97) {
        for (encode, decode) in [
            (
                g711::ulaw_encode as fn(i16) -> u8,
                g711::ulaw_decode as fn(u8) -> i16,
            ),
            (g711::alaw_encode, g711::alaw_decode),
        ] {
            let back = decode(encode(s));
            let error = (i32::from(back) - i32::from(s)).abs();
            assert!(
                error
                    <= (i32::from(s).abs() / 16).max(16)
                        + 1100 * i32::from(s.unsigned_abs() > 31000),
                "{s} -> {back}"
            );
        }
    }
}

#[test]
fn codec_rates_and_payload_types() {
    assert_eq!(
        (
            Codec::Pcmu.payload_type(),
            Codec::Pcmu.rtp_clock(),
            Codec::Pcmu.pcm_rate()
        ),
        (0, 8000, 8000)
    );
    assert_eq!(
        (Codec::Pcma.payload_type(), Codec::Pcma.pcm_rate()),
        (8, 8000)
    );
    assert_eq!(
        (
            Codec::G722.payload_type(),
            Codec::G722.rtp_clock(),
            Codec::G722.pcm_rate()
        ),
        (9, 8000, 16_000)
    );
    assert_eq!(
        (Codec::G729.payload_type(), Codec::G729.pcm_rate()),
        (18, 8000)
    );
    assert_eq!(
        (Codec::Opus.rtp_clock(), Codec::Opus.pcm_rate()),
        (48_000, 48_000)
    );
    assert_eq!(Codec::Opus.frame_samples(), 960);
    assert_eq!(Codec::G722.frame_samples(), 320);
}
