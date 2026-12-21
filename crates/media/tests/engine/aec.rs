//! ★ Echo cancellation converges on the recorded agent prompt played back
//! through a synthetic echo path, and leaves the caller's voice alone.

use aria_media::{ApmMode, EchoCanceller};
use num_traits::ToPrimitive;

use super::fixture;

/// The agent's audio as a phone line would return it: 48 ms late, through
/// a short decaying response, 12 dB down, over a little line noise.
fn echo_path(far: &[i16]) -> Vec<i16> {
    let taps: [(usize, f32); 5] = [
        (768, 0.25),
        (770, -0.12),
        (775, 0.06),
        (790, 0.03),
        (830, -0.015),
    ];
    let mut x = 0x2468_ACE1u32;
    (0..far.len())
        .map(|n| {
            let echo: f32 = taps
                .iter()
                .filter_map(|(delay, gain)| n.checked_sub(*delay).map(|i| f32::from(far[i]) * gain))
                .sum();
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let noise = f32::from(u16::try_from(x >> 16).unwrap_or(0)) / 65_536.0 - 0.5;
            (echo + noise * 20.0).round().clamp(-32768.0, 32767.0)
        })
        .map(|v| v.to_i16().unwrap_or(0))
        .collect()
}

fn energy(pcm: &[i16]) -> f64 {
    pcm.iter().map(|s| f64::from(*s).powi(2)).sum()
}

/// Run `near` through a canceller fed `far` as the reference, 20 ms at a
/// time. Output frame `k` is input samples `k * 320..`: the canceller delays
/// emitting a frame, not its position, so the output is aligned with the
/// input and only the last partial frame is missing.
fn cancel(mode: ApmMode, far: &[i16], near: &[i16]) -> (Vec<i16>, Option<f64>) {
    let mut aec = EchoCanceller::new(mode);
    let mut out = Vec::with_capacity(near.len());
    for (far, near) in far.chunks(320).zip(near.chunks(320)) {
        aec.render(far);
        out.extend(aec.capture(near).iter().flat_map(|c| c.stt.iter().copied()));
    }
    out.resize(near.len(), 0);
    (out, aec.erle_db())
}

#[cfg(feature = "apm")]
#[test]
fn the_echo_canceller_converges_on_the_agent_prompt() {
    let far = fixture("agent").unwrap();
    let near = echo_path(&far);
    let (out, erle) = cancel(ApmMode::TelephonyAgent, &far, &near);
    // AEC3 takes about three seconds of speech to converge (and until then
    // the raw line is used, so no caller is lost). After that, the echo is at
    // least 15 dB down.
    let tail = 48_000..far.len() - 1600;
    let reduction = 10.0 * (energy(&near[tail.clone()]) / energy(&out[tail]).max(1.0)).log10();
    assert!(reduction >= 15.0, "echo reduced by {reduction:.1} dB");
    assert!(erle.is_some(), "the canceller reports its ERLE");
}

/// The control: with no reference the canceller has nothing to cancel, so
/// the same input comes out at least as loud; and with cancellation off the
/// audio passes through untouched.
#[test]
fn without_a_reference_nothing_is_cancelled() {
    let far = fixture("agent").unwrap();
    let near = echo_path(&far);
    let silent = vec![0i16; far.len()];
    let (out, _) = cancel(ApmMode::TelephonyAgent, &silent, &near);
    let tail = 32_000..far.len() - 1600;
    let change = 10.0 * (energy(&out[tail.clone()]) / energy(&near[tail]).max(1.0)).log10();
    assert!(change > -6.0, "audio with no reference lost {change:.1} dB");
    let (passed, erle) = cancel(ApmMode::Off, &far, &near);
    let whole = near.len() - near.len() % 320;
    assert_eq!(passed[..whole], near[..whole]);
    assert_eq!(erle, None);
}

/// Double talk: the caller speaking over the echo comes through.
#[test]
fn the_caller_survives_double_talk() {
    let far = fixture("agent").unwrap();
    let caller = fixture("caller").unwrap();
    let start = 48_000;
    let echo = echo_path(&far);
    let near: Vec<i16> = echo
        .iter()
        .enumerate()
        .map(|(n, e)| {
            let c = n
                .checked_sub(start)
                .and_then(|i| caller.get(i))
                .copied()
                .unwrap_or(0);
            i16::try_from((i32::from(*e) + i32::from(c) / 2).clamp(-32768, 32767)).unwrap_or(0)
        })
        .collect();
    let (out, _) = cancel(ApmMode::TelephonyAgent, &far, &near);
    let span = start..(start + caller.len()).min(far.len());
    let caller_alone: Vec<i16> = caller.iter().map(|c| c / 2).collect();
    let kept =
        10.0 * (energy(&out[span.clone()]) / energy(&caller_alone[..span.len()]).max(1.0)).log10();
    assert!(
        kept > -10.0,
        "the caller lost {kept:.1} dB under double talk"
    );
}

/// On a line with no echo at all (a digital PBX leg), AEC3 has nothing to
/// converge on and treats the caller's first second of speech over the agent
/// as echo, removing it. The canceller must notice there is no echo and get
/// out of the way, or every interruption on such a line is masked.
#[test]
fn a_line_without_echo_does_not_mask_the_caller() {
    let far = fixture("agent").unwrap();
    let caller = fixture("quiet").unwrap();
    let start = 32_000;
    let near: Vec<i16> = (0..far.len())
        .map(|n| {
            n.checked_sub(start)
                .and_then(|i| caller.get(i))
                .copied()
                .unwrap_or(0)
        })
        .collect();
    let (out, _) = cancel(ApmMode::TelephonyAgent, &far, &near);
    let onset = start + caller.iter().position(|s| s.unsigned_abs() > 600).unwrap();
    let span = onset..onset + 8000;
    let kept = 10.0 * (energy(&out[span.clone()]) / energy(&near[span]).max(1.0)).log10();
    assert!(
        kept > -3.0,
        "the caller's first half second lost {kept:.1} dB"
    );
}

/// With real echo on the line, the canceller stays in.
#[test]
fn a_line_with_echo_keeps_the_canceller() {
    let far = fixture("agent").unwrap();
    let mut aec = EchoCanceller::new(ApmMode::TelephonyAgent);
    for (far, near) in far.chunks(320).zip(echo_path(&far).chunks(320)) {
        aec.render(far);
        let _ = aec.capture(near);
    }
    assert!(!aec.bypassed());
}
