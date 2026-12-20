use aria_media::{MediaError, Resampler};
use num_traits::ToPrimitive;

use super::common::{float, sample};

fn tone(rate: u32, hz: f32, seconds: f32) -> Vec<i16> {
    let rate_f = float(usize::try_from(rate).unwrap_or(0));
    (0..(rate_f * seconds).to_usize().unwrap_or(0))
        .map(|n| sample(12_000.0 * (2.0 * std::f32::consts::PI * hz * float(n) / rate_f).sin()))
        .collect()
}

fn rms(samples: &[i16]) -> f64 {
    (samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>()
        / f64::from(float(samples.len().max(1))))
    .sqrt()
}

/// Run `input` through `r` in 20 ms chunks, as the media path does.
fn stream(r: &mut Resampler, input: &[i16], from: u32) -> Vec<i16> {
    input
        .chunks(from as usize / 50)
        .flat_map(|c| r.process(c))
        .collect()
}

/// Best SNR of `out` against `reference` over a range of alignments.
fn snr(reference: &[i16], out: &[i16]) -> f64 {
    (0..200)
        .map(|delay| {
            let (mut s, mut n) = (0.0_f64, 0.0_f64);
            for i in 2000..reference.len().min(out.len().saturating_sub(delay)) - 200 {
                let e = f64::from(out[i + delay]) - f64::from(reference[i]);
                s += f64::from(reference[i]).powi(2);
                n += e * e;
            }
            10.0 * (s / n.max(1e-9)).log10()
        })
        .fold(f64::MIN, f64::max)
}

#[test]
fn every_provider_and_codec_rate_pair_is_supported() {
    for (from, to) in [
        (8000, 16_000),
        (16_000, 8000),
        (48_000, 16_000),
        (16_000, 48_000),
        (16_000, 16_000),
        (24_000, 16_000),
    ] {
        assert!(Resampler::new(from, to).is_ok(), "{from} -> {to}");
    }
    assert!(matches!(
        Resampler::new(44_100, 16_000),
        Err(MediaError::UnsupportedRate { .. })
    ));
}

#[test]
fn lengths_follow_the_ratio_exactly_over_a_stream() {
    let mut up = Resampler::new(8000, 16_000).unwrap();
    let out = stream(&mut up, &vec![100; 8000], 8000);
    assert_eq!(out.len(), 16_000);
    let mut down = Resampler::new(48_000, 16_000).unwrap();
    let out = stream(&mut down, &vec![100; 48_000], 48_000);
    assert_eq!(out.len(), 16_000);
    // Odd chunk sizes come out right too.
    let mut odd = Resampler::new(16_000, 8000).unwrap();
    let total: usize = [7, 13, 1, 299, 680]
        .iter()
        .map(|n| odd.process(&vec![0; *n]).len())
        .sum();
    assert_eq!(total, 500);
}

#[test]
fn a_voice_band_tone_survives_the_round_trip() {
    let input = tone(8000, 1000.0, 1.0);
    let mut up = Resampler::new(8000, 16_000).unwrap();
    let mut down = Resampler::new(16_000, 8000).unwrap();
    let wide = stream(&mut up, &input, 8000);
    let back = stream(&mut down, &wide, 16_000);
    let round_trip = snr(&input, &back);
    assert!(round_trip > 35.0, "8k -> 16k -> 8k SNR {round_trip:.1} dB");
    let mut from48 = Resampler::new(48_000, 16_000).unwrap();
    let out = stream(&mut from48, &tone(48_000, 1000.0, 1.0), 48_000);
    assert!(snr(&tone(16_000, 1000.0, 1.0), &out) > 35.0);
}

/// Downsampling must filter what the lower rate cannot carry, or it folds
/// back into the voice band as aliasing.
#[test]
fn downsampling_rejects_what_would_alias() {
    let mut down = Resampler::new(48_000, 16_000).unwrap();
    let out = stream(&mut down, &tone(48_000, 11_000.0, 1.0), 48_000);
    let ratio = rms(&out[1600..]) / rms(&tone(48_000, 11_000.0, 1.0));
    assert!(
        20.0 * ratio.log10() < -40.0,
        "11 kHz leaked through at {:.1} dB",
        20.0 * ratio.log10()
    );
    let mut down8 = Resampler::new(16_000, 8000).unwrap();
    let out = stream(&mut down8, &tone(16_000, 6000.0, 1.0), 16_000);
    assert!(20.0 * (rms(&out[800..]) / 8485.0).log10() < -40.0);
}
