//! ★ No caller audio is ever lost to echo cancellation.
//!
//! Each scenario plays the recorded agent prompt as the far end, puts it
//! back on the line through an echo path, and has a caller speak over it.
//! For every one, through the same `EchoCanceller` and `BargeInDetector` the
//! media path uses:
//! - barge-in fires within the budget: no earlier than the caller starts,
//!   and within 450 ms (the sustained-speech rule) + one 20 ms frame + 40 ms
//!   of their onset (the first 20 ms of their speech above -45 dBFS);
//! - the audio STT receives keeps the caller: projected onto the clean
//!   caller signal, its gain is at least -6 dB over the first 500 ms from
//!   onset and over the whole utterance, so neither the onset nor the rest
//!   is suppressed.

use std::time::{Duration, Instant};

use aria_media::{ApmMode, BargeInConfig, BargeInDetector, EchoCanceller, EnergyVad, InFrame, Vad};

use super::fixture;

/// Least caller gain allowed in what STT hears, dB.
const MIN_CALLER_GAIN_DB: f64 = -6.0;
/// Barge-in budget from the caller's onset: the 450 ms sustained-speech
/// rule, plus one 20 ms frame of quantization (the rule fires at the first
/// frame end at or after 450 ms), plus the 40 ms barge-in budget.
const BUDGET_MS: u64 = 510;

/// An echo path: (delay in samples, gain) taps.
type Path = &'static [(usize, f32)];
/// A change of echo path at a sample index.
type Switch = (usize, Path);

const WEAK: Path = &[(768, 0.056), (775, -0.02)]; // 48 ms, about -25 dB
const TYPICAL: Path = &[(768, 0.25), (770, -0.12), (775, 0.06), (790, 0.03)]; // 48 ms, about -12 dB
const STRONG: Path = &[(960, 0.5), (965, -0.2), (980, 0.1)]; // 60 ms, about -6 dB
const DELAYED: Path = &[(4000, 0.25), (4010, -0.1)]; // 250 ms, about -12 dB
const CHANGED: Path = &[(1920, 0.35), (1930, 0.15), (1960, -0.08)]; // 120 ms, about -8 dB

fn sample(x: f32) -> i16 {
    use num_traits::ToPrimitive;
    x.round().clamp(-32768.0, 32767.0).to_i16().unwrap_or(0)
}

/// `far` through `path` (switching to `after` at sample `switch`), plus
/// line noise.
fn echo(far: &[i16], path: Path, after: Option<Switch>) -> Vec<f32> {
    let mut x = 0x1357_9BDFu32;
    (0..far.len())
        .map(|n| {
            let taps = match after {
                Some((switch, later)) if n >= switch => later,
                _ => path,
            };
            let e: f32 = taps
                .iter()
                .filter_map(|(d, g)| n.checked_sub(*d).map(|i| f32::from(far[i]) * g))
                .sum();
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            e + (f32::from(u16::try_from(x >> 16).unwrap_or(0)) / 65_536.0 - 0.5) * 16.0
        })
        .collect()
}

struct Scenario {
    near: Vec<i16>,
    /// The caller's signal as mixed in, aligned with `near`.
    caller: Vec<f32>,
    onset: usize,
}

/// The line: `echo` plus the caller fixture `name` at `gain_db`, starting at
/// sample `start`.
fn scenario(far: &[i16], echo: &[f32], name: &str, gain_db: f32, start: usize) -> Option<Scenario> {
    let speech = fixture(name)?;
    let g = 10f32.powf(gain_db / 20.0);
    let caller: Vec<f32> = (0..far.len())
        .map(|n| {
            n.checked_sub(start)
                .and_then(|i| speech.get(i))
                .map_or(0.0, |s| f32::from(*s) * g)
        })
        .collect();
    // The onset: the first 20 ms of the caller above -45 dBFS, as the base
    // barge-in goldens measure it.
    let first = speech
        .chunks(320)
        .position(|f| aria_media::level_db(f) + gain_db > -45.0)?
        * 320;
    let near = echo
        .iter()
        .zip(&caller)
        .map(|(e, c)| sample(e + c))
        .collect();
    Some(Scenario {
        near,
        caller,
        onset: start + first,
    })
}

struct Outcome {
    stt: Vec<i16>,
    fired_ms: Option<u64>,
}

/// Run the scenario through the canceller and the barge-in detector, as the
/// media path does, with the agent speaking throughout.
fn run(far: &[i16], s: &Scenario) -> Outcome {
    let mut aec = EchoCanceller::new(ApmMode::TelephonyAgent);
    let mut vad = EnergyVad::new();
    let mut detector = BargeInDetector::new(BargeInConfig::default());
    let t0 = Instant::now();
    let mut stt: Vec<i16> = Vec::with_capacity(far.len());
    let mut fired_ms = None;
    for (far, near) in far.chunks(320).zip(s.near.chunks(320)) {
        aec.render(far);
        for cleaned in aec.capture(near) {
            let at = t0 + Duration::from_millis(stt.len() as u64 / 16);
            stt.extend_from_slice(&cleaned.stt[..]);
            let frame = InFrame {
                speech_prob: vad.speech_prob(&cleaned.stt[..]),
                level_db: cleaned.level_db,
                echo_return_db: cleaned.echo_return_db,
                pcm16k: cleaned.stt,
                raw16k: cleaned.raw,
                cancelled: cleaned.cancelled,
                at,
            };
            let done = at + Duration::from_millis(20);
            if fired_ms.is_none() && detector.on_frame(&frame, true, done).is_some() {
                fired_ms = Some(stt.len() as u64 / 16);
            }
        }
    }
    // Frame k is input samples k * 320..: aligned, short only of the last
    // partial frame.
    stt.resize(s.near.len(), 0);
    Outcome { stt, fired_ms }
}

/// The caller's gain in `stt` over `span`: its projection onto the clean
/// caller signal, dB.
fn caller_gain_db(stt: &[i16], caller: &[f32], span: std::ops::Range<usize>) -> f64 {
    let (mut dot, mut norm) = (0.0_f64, 0.0_f64);
    for n in span {
        let c = f64::from(caller[n]);
        dot += f64::from(stt[n]) * c;
        norm += c * c;
    }
    20.0 * (dot.max(1e-9) / norm.max(1e-9)).log10()
}

/// Assert both properties for one scenario.
fn assert_caller_kept(name: &str, far: &[i16], s: &Scenario) {
    let out = run(far, s);
    let onset_ms = s.onset as u64 / 16;
    assert!(out.fired_ms.is_some(), "{name}: no barge-in");
    let fired = out.fired_ms.unwrap_or_default();
    assert!(
        fired >= onset_ms,
        "{name}: barge-in at {fired} ms, before the caller spoke at {onset_ms} ms"
    );
    assert!(
        fired - onset_ms <= BUDGET_MS,
        "{name}: barge-in {} ms after onset",
        fired - onset_ms
    );
    let end = (s.onset + 32_000).min(far.len());
    let onset_gain = caller_gain_db(&out.stt, &s.caller, s.onset..s.onset + 8000);
    let whole_gain = caller_gain_db(&out.stt, &s.caller, s.onset..end);
    assert!(
        onset_gain >= MIN_CALLER_GAIN_DB,
        "{name}: the onset kept {onset_gain:.1} dB of the caller"
    );
    assert!(
        whole_gain >= MIN_CALLER_GAIN_DB,
        "{name}: the utterance kept {whole_gain:.1} dB of the caller"
    );
}

fn agent() -> Vec<i16> {
    fixture("agent").unwrap_or_default()
}

#[test]
fn no_echo_keeps_the_caller() {
    let far = agent();
    let silence = vec![0.0; far.len()];
    let s = scenario(&far, &silence, "caller", 0.0, 40_000).unwrap();
    assert_caller_kept("no echo", &far, &s);
}

#[test]
fn weak_echo_keeps_the_caller() {
    let far = agent();
    let s = scenario(&far, &echo(&far, WEAK, None), "caller", 0.0, 40_000).unwrap();
    assert_caller_kept("weak echo", &far, &s);
}

#[test]
fn typical_echo_keeps_the_caller() {
    let far = agent();
    let s = scenario(&far, &echo(&far, TYPICAL, None), "caller", 0.0, 40_000).unwrap();
    assert_caller_kept("typical echo", &far, &s);
}

#[test]
fn strong_echo_keeps_the_caller() {
    let far = agent();
    let s = scenario(&far, &echo(&far, STRONG, None), "caller", 0.0, 40_000).unwrap();
    assert_caller_kept("strong echo", &far, &s);
}

#[test]
fn delayed_echo_keeps_the_caller() {
    let far = agent();
    let s = scenario(&far, &echo(&far, DELAYED, None), "caller", 0.0, 40_000).unwrap();
    assert_caller_kept("delayed echo", &far, &s);
}

/// The echo path changes (a transfer, a handset to speakerphone) half a
/// second before the caller speaks, while the canceller is reconverging.
#[test]
fn an_echo_path_change_keeps_the_caller() {
    let far = agent();
    let line = echo(&far, TYPICAL, Some((32_000, CHANGED)));
    let s = scenario(&far, &line, "caller", 0.0, 40_000).unwrap();
    assert_caller_kept("echo path change", &far, &s);
}

/// The caller talks over the agent's first words, before anything has
/// converged.
#[test]
fn double_talk_at_call_start_keeps_the_caller() {
    let far = agent();
    let s = scenario(&far, &echo(&far, TYPICAL, None), "caller", 0.0, 4_800).unwrap();
    assert_caller_kept("double talk at call start", &far, &s);
}

/// A quiet caller, 20 dB down, over typical and weak echo.
#[test]
fn a_quiet_caller_is_kept() {
    let far = agent();
    for (name, path) in [
        ("quiet caller, typical echo", TYPICAL),
        ("quiet caller, weak echo", WEAK),
    ] {
        let s = scenario(&far, &echo(&far, path, None), "quiet", -20.0, 40_000).unwrap();
        assert_caller_kept(name, &far, &s);
    }
}

/// Echo alone, however strong, delayed or changing, never fires barge-in.
#[test]
fn echo_alone_is_not_the_caller() {
    let far = agent();
    let cases: [(&str, Path, Option<Switch>); 5] = [
        ("weak", WEAK, None),
        ("typical", TYPICAL, None),
        ("strong", STRONG, None),
        ("delayed", DELAYED, None),
        ("changing", TYPICAL, Some((32_000, CHANGED))),
    ];
    for (name, path, change) in cases {
        let line: Vec<i16> = echo(&far, path, change).into_iter().map(sample).collect();
        let s = Scenario {
            caller: vec![0.0; far.len()],
            near: line,
            onset: far.len(),
        };
        let out = run(&far, &s);
        assert_eq!(
            out.fired_ms, None,
            "{name} echo fired barge-in at {:?}",
            out.fired_ms
        );
    }
}
