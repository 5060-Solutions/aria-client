//! Barge-in on audio goldens: the agent's own speech coming back as echo,
//! a caller interrupting, and backchannels.

use std::time::{Duration, Instant};

use aria_media::{
    BargeIn, BargeInCause, BargeInConfig, BargeInDetector, EchoReturnEstimator, EnergyVad, InFrame,
    Vad, is_backchannel, level_db,
};

use super::common::{delayed, fixture, gain, mix, onset};

/// What the media path would hand the detector for `capture`, with
/// `render` being what the agent was playing at the same time: the VAD's
/// probability, the level, and the echo-return estimate, frame by frame.
fn frames(capture: &[i16], render: &[i16], t0: Instant) -> Vec<InFrame> {
    let mut vad = EnergyVad::new();
    let mut echo = EchoReturnEstimator::new();
    capture
        .as_chunks::<320>()
        .0
        .iter()
        .enumerate()
        .map(|(n, frame)| {
            let rendered = render.get(n * 320..(n + 1) * 320).unwrap_or(&[]);
            let mut pcm = Box::new([0i16; 320]);
            pcm.copy_from_slice(frame);
            let frame = frame.as_slice();
            let level = level_db(frame);
            InFrame {
                speech_prob: vad.speech_prob(frame),
                level_db: level,
                echo_return_db: echo.update(level_db(rendered), level),
                raw16k: pcm.clone(),
                cancelled: false,
                pcm16k: pcm,
                at: t0 + Duration::from_millis(n as u64 * 20),
            }
        })
        .collect()
}

/// Run the detector over the frames, with the agent speaking throughout,
/// delivering `words` (frame index, word, backchannel?) as STT would.
fn run(frames: &[InFrame], words: &[(usize, &str, bool)]) -> Option<BargeIn> {
    let mut detector = BargeInDetector::new(BargeInConfig::default());
    for (n, frame) in frames.iter().enumerate() {
        for (_, word, backchannel) in words.iter().filter(|(at, _, _)| *at == n) {
            detector.on_stt_word(word, *backchannel);
        }
        if let Some(barge) = detector.on_frame(frame, true, frame.at + Duration::from_millis(20)) {
            return Some(barge);
        }
    }
    None
}

/// The agent's prompt as it comes back after echo cancellation: 40 ms late
/// and 25 dB down (ERL plus ERLE on a typical line).
fn echo_of(agent: &[i16]) -> Vec<i16> {
    gain(&delayed(agent, 640), -25.0)
}

/// The caller talks over the agent two seconds in, once the echo estimate
/// has had a sentence to learn from.
fn interruption() -> Option<(Vec<i16>, Vec<i16>, usize)> {
    interruption_by("caller")
}

/// As [`interruption`], with the caller saying the fixture `name`.
fn interruption_by(name: &str) -> Option<(Vec<i16>, Vec<i16>, usize)> {
    let agent = fixture("agent")?;
    let caller = fixture(name)?;
    let start = 32_000 + onset(&caller)?;
    let capture = mix(&echo_of(&agent), &delayed(&caller, 32_000));
    Some((capture, agent, start))
}

/// With no STT word yet, a real interruption fires on sustained speech:
/// 450 ms after it starts, within two frames.
#[test]
fn bargein_fires_on_real_interruption_without_words_within_450ms() {
    let (capture, agent, start) = interruption().unwrap();
    let t0 = Instant::now();
    let barge = run(&frames(&capture, &agent, t0), &[]).expect("no barge-in");
    let started = t0 + Duration::from_millis(start as u64 / 16);
    let latency = barge.at.saturating_duration_since(started);
    assert_eq!(barge.cause, BargeInCause::Sustained);
    assert!(
        latency >= Duration::from_millis(440),
        "fired early: {latency:?}"
    );
    assert!(
        latency <= Duration::from_millis(490),
        "fired late: {latency:?}"
    );
}

/// With a word from STT, it fires as soon as 200 ms of speech is in: within
/// the 40 ms barge-in budget of the later of the two. ("Can you hear me?"
/// has no pause in its first 200 ms.)
#[test]
fn bargein_fires_on_real_interruption_within_40ms() {
    let (capture, agent, start) = interruption_by("quiet").unwrap();
    let t0 = Instant::now();
    let first_frame = start / 320;
    // STT delivers "actually" 150 ms in (before the 200 ms floor) and the
    // detector waits for the floor.
    let barge = run(
        &frames(&capture, &agent, t0),
        &[(first_frame + 8, "actually", false)],
    )
    .expect("no barge-in");
    let started = t0 + Duration::from_millis(start as u64 / 16);
    let latency = barge.at.saturating_duration_since(started);
    assert_eq!(barge.cause, BargeInCause::Word);
    let speech = barge.at.saturating_duration_since(barge.speech_started);
    assert!(
        speech >= Duration::from_millis(200),
        "before the 200 ms floor: {speech:?}"
    );
    assert!(latency <= Duration::from_millis(240), "{latency:?}");
    assert!(barge.speech_started <= started + Duration::from_millis(40));
}

/// The agent's own voice coming back loud on a speakerphone is not the
/// caller interrupting, even though the VAD hears speech.
#[test]
fn no_bargein_on_speakerphone_echo() {
    let agent = fixture("agent").unwrap();
    let loud_echo = gain(&delayed(&agent, 960), -6.0);
    let t0 = Instant::now();
    assert_eq!(run(&frames(&loud_echo, &agent, t0), &[]), None);
}

/// "Mm-hm" while the agent talks is listening, not interrupting.
#[test]
fn no_bargein_on_backchannels() {
    let agent = fixture("agent").unwrap();
    let back = fixture("backchannel").unwrap();
    let capture = mix(&echo_of(&agent), &delayed(&back, 16_000));
    let start = (16_000 + onset(&back).unwrap()) / 320;
    let t0 = Instant::now();
    let barge = run(
        &frames(&capture, &agent, t0),
        &[(start + 10, "mm-hm", true)],
    );
    assert_eq!(barge, None);
}

#[test]
fn nothing_fires_while_the_agent_is_silent() {
    let caller = fixture("caller").unwrap();
    let t0 = Instant::now();
    let mut detector = BargeInDetector::new(BargeInConfig::default());
    for frame in frames(&caller, &[], t0) {
        assert_eq!(detector.on_frame(&frame, false, frame.at), None);
    }
}

#[test]
fn fires_once_per_agent_turn() {
    let (capture, agent, _) = interruption().unwrap();
    let t0 = Instant::now();
    let mut detector = BargeInDetector::new(BargeInConfig::default());
    let fired = frames(&capture, &agent, t0)
        .iter()
        .filter(|f| {
            detector
                .on_frame(f, true, f.at + Duration::from_millis(20))
                .is_some()
        })
        .count();
    assert_eq!(fired, 1);
}

#[test]
fn backchannels_are_two_words_at_most_from_the_list() {
    for text in [
        "Mm-hm.",
        "yeah",
        "Okay!",
        "right",
        "uh huh",
        "yeah, okay",
        "Mhm",
    ] {
        assert!(is_backchannel(text), "{text}");
    }
    for text in [
        "",
        "yeah I need",
        "wait",
        "okay okay okay",
        "no",
        "actually",
    ] {
        assert!(!is_backchannel(text), "{text}");
    }
}

fn level_frame(speech: bool, at: Instant) -> InFrame {
    InFrame {
        pcm16k: Box::new([0; 320]),
        raw16k: Box::new([0; 320]),
        cancelled: true,
        speech_prob: if speech { 0.95 } else { 0.02 },
        level_db: if speech { -22.0 } else { -70.0 },
        echo_return_db: -60.0,
        at,
    }
}

/// A one-word answer ("yes", 380 ms) whose word the recognizer reports only after the
/// speech stopped (its partial lags): the word still counts for the run it came from,
/// so the caller's answer cuts the agent while the pause after it lasts.
#[test]
fn a_short_word_reported_in_the_pause_after_it_still_fires() {
    let t0 = Instant::now();
    let mut d = BargeInDetector::new(BargeInConfig::default());
    let at = |n: u64| t0 + Duration::from_millis(n * 20);
    let mut fired = None;
    for n in 0..40u64 {
        // 19 frames of speech (380 ms), then silence; the word lands at 560 ms.
        if n == 28 {
            d.on_stt_word("yes", false);
        }
        if let Some(b) = d.on_frame(&level_frame(n < 19, at(n)), true, at(n + 1)) {
            fired = Some((n, b));
            break;
        }
    }
    let (n, b) = fired.expect("the word fires it");
    assert_eq!(b.cause, BargeInCause::Word);
    assert_eq!(n, 28);
    // A backchannel there does not.
    let mut d = BargeInDetector::new(BargeInConfig::default());
    for n in 0..40u64 {
        if n == 28 {
            d.on_stt_word("mm-hm", true);
        }
        assert!(
            d.on_frame(&level_frame(n < 19, at(n)), true, at(n + 1))
                .is_none()
        );
    }
    // Recognition may lag more than the gap: a word 440 ms into the pause still fires.
    let mut d = BargeInDetector::new(BargeInConfig::default());
    let late = (0..60u64).find_map(|n| {
        if n == 40 {
            d.on_stt_word("yes", false);
        }
        d.on_frame(&level_frame(n < 19, at(n)), true, at(n + 1))
            .map(|_| n)
    });
    assert_eq!(late, Some(40));
    // Not one after the late-word window (a pause of 840 ms).
    let mut d = BargeInDetector::new(BargeInConfig::default());
    for n in 0..80u64 {
        if n == 60 {
            d.on_stt_word("yes", false);
        }
        assert!(
            d.on_frame(&level_frame(n < 19, at(n)), true, at(n + 1))
                .is_none()
        );
    }
}
