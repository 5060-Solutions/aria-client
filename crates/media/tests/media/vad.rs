use aria_media::{EnergyVad, Vad};

use super::common::{fixture, float, gain, mix, noise};

/// Fraction of 20 ms frames the VAD calls speech (probability >= 0.5).
fn speech_fraction(vad: &mut impl Vad, samples: &[i16]) -> f32 {
    let frames: Vec<f32> = samples
        .as_chunks::<320>()
        .0
        .iter()
        .map(|f| vad.speech_prob(f))
        .collect();
    float(frames.iter().filter(|p| **p >= 0.5).count()) / float(frames.len())
}

#[test]
fn silence_and_steady_noise_are_not_speech() {
    let mut vad = EnergyVad::new();
    assert!(speech_fraction(&mut vad, &vec![0; 16_000]) < 0.01);
    let mut vad = EnergyVad::new();
    let fraction = speech_fraction(&mut vad, &noise(48_000, -35.0, 3));
    assert!(fraction < 0.05, "steady noise called speech {fraction}");
}

#[test]
fn speech_is_speech() {
    let mut vad = EnergyVad::new();
    let caller = fixture("caller").unwrap();
    let fraction = speech_fraction(&mut vad, &caller);
    assert!(fraction > 0.4, "{fraction}");
}

/// Speech over street noise: the VAD finds the speech spans, not the noise.
#[test]
fn street_noise_speech_spans() {
    let caller = fixture("caller").unwrap();
    let street = noise(caller.len() + 32_000, -38.0, 11);
    let input = mix(&street, &super::common::delayed(&caller, 32_000));
    let mut vad = EnergyVad::new();
    let probs: Vec<f32> = input
        .as_chunks::<320>()
        .0
        .iter()
        .map(|f| vad.speech_prob(f))
        .collect();
    let noise_only = &probs[25..100];
    assert!(
        noise_only.iter().filter(|p| **p >= 0.5).count() <= 3,
        "noise called speech"
    );
    let speech = &probs[100..];
    assert!(float(speech.iter().filter(|p| **p >= 0.5).count()) / float(speech.len()) > 0.3);
}

#[test]
fn quiet_caller_detected() {
    let quiet = gain(&fixture("quiet").unwrap(), -24.0);
    let mut vad = EnergyVad::new();
    let input = [vec![0; 8000], quiet].concat();
    assert!(speech_fraction(&mut vad, &input) > 0.2);
}
