use std::sync::Arc;

use aria_media::{AudioChunk, Playout, g711, wav};

fn drain(playout: &Playout, frames: usize) -> Vec<Option<[i16; 320]>> {
    (0..frames).map(|_| playout.next_frame()).collect()
}

/// A barge-in flushes the queue: the very next frame is silence, so the
/// caller hears at most the one frame already on the wire.
#[test]
fn flush_within_one_frame() {
    let playout = Playout::new();
    playout.push(1, AudioChunk::Pcm16k(vec![1000; 16_000]));
    assert!(playout.is_speaking());
    drain(&playout, 5);
    let report = playout.flush();
    assert_eq!(report.utterance, Some(1));
    assert_eq!(report.played_ms, 100);
    assert_eq!(report.dropped_ms, 900);
    assert!(!playout.is_speaking());
    assert_eq!(playout.next_frame(), None, "nothing left to play");
    // Audio for the flushed utterance that arrives late is dropped too.
    playout.push(1, AudioChunk::Pcm16k(vec![1000; 3200]));
    assert_eq!(playout.next_frame(), None);
    // A new utterance plays.
    playout.push(2, AudioChunk::Pcm16k(vec![7; 320]));
    assert_eq!(playout.next_frame(), Some([7; 320]));
}

#[test]
fn played_ms_matches_frames_sent() {
    let playout = Playout::new();
    playout.push(3, AudioChunk::Mulaw8k(vec![g711::ulaw_encode(2000); 8000]));
    playout.push(4, AudioChunk::Pcm16k(vec![5; 3200]));
    drain(&playout, 30);
    assert_eq!(playout.played_ms(3), 600);
    assert_eq!(playout.played_ms(4), 0, "queued behind 3");
    drain(&playout, 20);
    assert_eq!(playout.played_ms(3), 1000);
    assert_eq!(playout.played_ms(4), 0);
    drain(&playout, 10);
    assert_eq!(playout.played_ms(4), 200);
    assert!(!playout.is_speaking());
}

/// A partial last frame is padded, not held back forever.
#[test]
fn a_short_tail_is_padded_to_a_frame() {
    let playout = Playout::new();
    playout.push(5, AudioChunk::Pcm16k(vec![9; 100]));
    playout.finish(5);
    let frame = playout.next_frame().unwrap();
    assert_eq!(&frame[..100], &[9; 100]);
    assert!(frame[100..].iter().all(|s| *s == 0));
}

#[test]
fn canned_prompt_plays_without_tts() {
    let pcm = vec![g711::ulaw_encode(3000); 4000];
    let file: Arc<[u8]> = wav::encode_mulaw_8k(&pcm).into();
    let playout = Playout::new();
    playout.play_canned(&file).unwrap();
    assert!(playout.is_speaking());
    let frames: Vec<_> = drain(&playout, 30).into_iter().flatten().collect();
    assert_eq!(frames.len(), 25, "0.5 s of prompt");
    assert!(frames[5].iter().any(|s| *s > 2000));
    assert!(playout.play_canned(b"not a wav").is_err());
}

#[test]
fn the_playout_handle_is_shared() {
    let playout = Playout::new();
    let other = playout.clone();
    other.push(1, AudioChunk::Pcm16k(vec![1; 640]));
    assert!(playout.next_frame().is_some());
}

/// The in-agent bridge relays the other leg under its own id: no flush, playing or
/// queued, can ever mark it flushed, or the bridge goes silent for good.
#[test]
fn a_flush_never_silences_the_bridge() {
    let playout = Playout::new();
    let bridge = aria_media::BRIDGE_UTTERANCE;
    playout.push(bridge, AudioChunk::Pcm16k(vec![3; 3200]));
    drain(&playout, 2);
    let _ = playout.flush();
    playout.push(bridge, AudioChunk::Pcm16k(vec![4; 320]));
    assert_eq!(
        playout.next_frame(),
        Some([4; 320]),
        "relayed after a flush"
    );
    // Queued behind another utterance, and flushed with it.
    playout.push(9, AudioChunk::Pcm16k(vec![1; 3200]));
    playout.push(bridge, AudioChunk::Pcm16k(vec![5; 3200]));
    let _ = playout.flush();
    playout.push(bridge, AudioChunk::Pcm16k(vec![6; 320]));
    assert_eq!(playout.next_frame(), Some([6; 320]));
}

/// A filler cut short when the reply arrives: the rest of that utterance is dropped at
/// the boundary given, the reply behind it plays at once, and late audio for the cut
/// utterance is dropped.
#[test]
fn trim_ends_one_utterance_at_a_boundary_and_keeps_the_next() {
    let playout = Playout::new();
    playout.push(1, AudioChunk::Pcm16k(vec![1; 16_000])); // 1 s
    playout.push(2, AudioChunk::Pcm16k(vec![2; 3_200])); // 200 ms
    drain(&playout, 10); // 200 ms of 1 played
    playout.trim(1, 300);
    assert_eq!(drain(&playout, 5), vec![Some([1; 320]); 5]);
    assert_eq!(playout.played_ms(1), 300);
    assert_eq!(
        playout.next_frame(),
        Some([2; 320]),
        "the reply follows at once"
    );
    playout.push(1, AudioChunk::Pcm16k(vec![9; 3_200]));
    let rest = drain(&playout, 20);
    assert!(
        rest.iter().flatten().all(|f| f[0] == 2),
        "late audio of 1 dropped"
    );
    // A boundary already played past changes nothing played; nothing more of it plays.
    let p = Playout::new();
    p.push(5, AudioChunk::Pcm16k(vec![5; 6_400]));
    drain(&p, 10);
    p.trim(5, 100);
    assert_eq!(p.next_frame(), None);
}

/// Live audio that piled up is caught up with, the oldest dropped first.
#[test]
fn a_backlog_of_live_audio_is_trimmed() {
    let playout = Playout::new();
    playout.push(1, AudioChunk::Pcm16k(vec![1; 1_600]));
    assert_eq!(playout.trim_backlog(1, 100, 40), 0, "100 ms may wait");
    playout.push(1, AudioChunk::Pcm16k(vec![2; 640]));
    assert_eq!(playout.trim_backlog(2, 100, 40), 0, "not this utterance");
    assert_eq!(playout.trim_backlog(1, 100, 40), 100);
    assert_eq!(
        drain(&playout, 3),
        vec![Some([2; 320]), Some([2; 320]), None]
    );
}
