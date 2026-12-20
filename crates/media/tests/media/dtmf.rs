use aria_media::dtmf::{InbandDetector, tone};

use super::common::{fixture, mix, noise};

fn detect(rate: u32, samples: &[i16]) -> Vec<char> {
    let Ok(mut detector) = InbandDetector::new(rate) else {
        return vec!['?'];
    };
    samples
        .chunks(rate as usize / 50)
        .filter_map(|c| detector.push(c))
        .collect()
}

/// "0" is the caller's way out to a person: it must be heard in-band too,
/// for PBXs and phones that send tones rather than RFC 4733 events.
#[test]
fn inband_zero_detected_once() {
    for rate in [8000, 16_000] {
        let press = tone('0', rate, 100, -10.0).unwrap();
        let silence = vec![0; rate as usize / 10];
        let input = [silence.clone(), press, silence].concat();
        assert_eq!(detect(rate, &input), vec!['0'], "at {rate} Hz");
    }
}

#[test]
fn every_digit_detected_inband() {
    let digits = "0123456789*#ABCD";
    let mut input = Vec::new();
    for d in digits.chars() {
        input.extend(tone(d, 16_000, 80, -12.0).unwrap());
        input.extend(vec![0; 1280]);
    }
    let found: String = detect(16_000, &input).into_iter().collect();
    assert_eq!(found, digits);
}

#[test]
fn a_held_digit_is_one_press_and_a_repeat_is_two() {
    let press = tone('5', 16_000, 400, -10.0).unwrap();
    assert_eq!(detect(16_000, &press), vec!['5']);
    let gap = vec![0; 1600];
    let twice = [press.clone(), gap, press].concat();
    assert_eq!(detect(16_000, &twice), vec!['5', '5']);
}

/// Speech and noise are not digits.
#[test]
fn speech_and_noise_are_not_digits() {
    for name in ["agent", "caller", "quiet", "backchannel"] {
        assert_eq!(
            detect(16_000, &fixture(name).unwrap()),
            Vec::<char>::new(),
            "{name}"
        );
    }
    assert_eq!(detect(16_000, &noise(48_000, -20.0, 5)), Vec::<char>::new());
}

#[test]
fn a_digit_over_noise_is_still_heard() {
    let press = tone('0', 16_000, 120, -12.0).unwrap();
    let input = mix(&noise(press.len(), -35.0, 9), &press);
    assert_eq!(detect(16_000, &input), vec!['0']);
}

#[test]
fn a_short_blip_is_not_a_digit() {
    // Under 40 ms is not a valid DTMF tone (ITU-T Q.24).
    let blip = tone('0', 16_000, 20, -10.0).unwrap();
    assert_eq!(
        detect(16_000, &[blip, vec![0; 3200]].concat()),
        Vec::<char>::new()
    );
}

#[test]
fn tone_refuses_a_non_digit() {
    assert!(tone('x', 16_000, 100, -10.0).is_none());
}

/// One lost or concealed 20 ms packet in the middle of a held key is not a
/// second press: re-arming takes 40 ms without the tone (ITU-T Q.24).
#[test]
fn a_dropout_in_a_held_key_is_one_press() {
    let press = tone('7', 16_000, 200, -10.0).unwrap();
    let mut held = press[..1600].to_vec();
    held.extend(vec![0; 320]);
    held.extend_from_slice(&press[1600..]);
    assert_eq!(detect(16_000, &held), vec!['7']);
    // 40 ms of silence or more is a new press.
    let mut twice = press[..1600].to_vec();
    twice.extend(vec![0; 640]);
    twice.extend_from_slice(&press[1600..]);
    assert_eq!(detect(16_000, &twice), vec!['7', '7']);
}

/// The agent's own prompt coming back as echo is not a digit (talk-off).
#[test]
fn the_agents_echo_is_not_a_digit() {
    let agent = fixture("agent").unwrap();
    for gain_db in [-6.0, -12.0, -25.0] {
        let echo = super::common::gain(&super::common::delayed(&agent, 768), gain_db);
        let line = mix(&echo, &noise(echo.len(), -60.0, 4));
        assert_eq!(
            detect(16_000, &line),
            Vec::<char>::new(),
            "echo at {gain_db} dB"
        );
    }
}
