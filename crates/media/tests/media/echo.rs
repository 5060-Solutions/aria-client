use aria_media::EchoReturnEstimator;

/// With the agent silent there is no echo to expect.
#[test]
fn no_render_means_no_echo() {
    let mut est = EchoReturnEstimator::new();
    for _ in 0..100 {
        assert!(est.update(-96.0, -40.0) <= -90.0);
    }
}

/// The estimate learns how much of the agent's own level comes back, and
/// does not mistake the caller talking over it for more echo.
#[test]
fn learns_the_echo_path_and_ignores_double_talk() {
    let mut est = EchoReturnEstimator::new();
    let mut last = 0.0;
    // Agent at -20 dBFS; its echo comes back 18 dB down.
    for _ in 0..100 {
        last = est.update(-20.0, -38.0);
    }
    assert!((last - -38.0).abs() < 2.0, "{last}");
    // The caller speaks at -22 dBFS over it for a second.
    for _ in 0..50 {
        last = est.update(-20.0, -22.0);
    }
    assert!(last < -33.0, "double talk raised the estimate to {last}");
}

/// Before it has learned anything, the estimate assumes the worst: the
/// echo as loud as the agent. A false barge-in on the first sentence is
/// worse than a late one.
#[test]
fn starts_conservative() {
    let mut est = EchoReturnEstimator::new();
    assert!(est.update(-20.0, -60.0) >= -21.0);
}

/// A line with no echo at all: the agent talks and nothing comes back. That
/// is learned too, or the estimate stays at its worst case for the whole
/// call and no caller is ever loud enough to interrupt.
#[test]
fn learns_a_line_with_no_echo() {
    let mut est = EchoReturnEstimator::new();
    let mut last = 0.0;
    for _ in 0..100 {
        last = est.update(-20.0, -96.0);
    }
    assert!(last < -60.0, "{last}");
}

mod tracker {
    use aria_media::EchoPathTracker;

    use super::super::common::{delayed, fixture, gain, mix, noise};

    /// Run `far` and `near` through a tracker frame by frame; the last view.
    fn track(far: &[i16], near: &[i16]) -> (EchoPathTracker, aria_media::EchoView) {
        let mut tracker = EchoPathTracker::new();
        let mut view = None;
        for (f, n) in far
            .as_chunks::<320>()
            .0
            .iter()
            .zip(near.as_chunks::<320>().0.iter())
        {
            tracker.render(f);
            view = Some(tracker.observe(n));
        }
        (tracker, view.unwrap_or_default())
    }

    fn agent() -> Vec<i16> {
        fixture("agent").unwrap_or_default()
    }

    #[test]
    fn learns_the_delay_and_coupling_of_an_echo() {
        let far = agent();
        let near = mix(
            &gain(&delayed(&far, 768), -12.0),
            &noise(far.len() + 768, -70.0, 3),
        );
        let (tracker, view) = track(&far, &near);
        assert_eq!(view.echo_present, Some(true));
        let delay = tracker.delay_ms().unwrap();
        assert!((44..=52).contains(&delay), "delay {delay} ms");
        let coupling = tracker.coupling_db().unwrap();
        assert!(
            (-14.0..=-10.0).contains(&coupling),
            "coupling {coupling:.1} dB"
        );
    }

    #[test]
    fn a_long_delay_is_tracked() {
        let far = agent();
        let near = gain(&delayed(&far, 4000), -12.0);
        let (tracker, _) = track(&far, &near);
        let delay = tracker.delay_ms().unwrap();
        assert!((245..=255).contains(&delay), "delay {delay} ms");
    }

    /// The caller talking over the echo does not make the echo look louder:
    /// only frames that match the agent's audio teach the coupling.
    #[test]
    fn double_talk_does_not_pollute_the_coupling() {
        let far = agent();
        let echo = gain(&delayed(&far, 768), -12.0);
        let caller = delayed(&fixture("caller").unwrap(), 4800);
        let (tracker, _) = track(&far, &mix(&echo, &caller));
        let coupling = tracker.coupling_db().unwrap();
        assert!(
            (-15.0..=-9.0).contains(&coupling),
            "coupling {coupling:.1} dB"
        );
    }

    /// The expected echo follows the agent's audio frame by frame, and a
    /// caller well above it is recognized as such.
    #[test]
    fn the_expected_echo_tracks_the_agent() {
        let far = agent();
        let near = gain(&delayed(&far, 768), -12.0);
        let mut tracker = EchoPathTracker::new();
        let mut errors = Vec::new();
        for (f, n) in far
            .as_chunks::<320>()
            .0
            .iter()
            .zip(near.as_chunks::<320>().0.iter())
        {
            tracker.render(f);
            let view = tracker.observe(n);
            let actual = aria_media::level_db(n);
            if tracker.coupling_db().is_some() && actual > -50.0 {
                errors.push((view.echo_db - actual).abs());
            }
        }
        errors.sort_by(f32::total_cmp);
        let median = errors[errors.len() / 2];
        assert!(median < 3.0, "median error {median:.1} dB");
    }

    #[test]
    fn a_line_without_echo_is_recognized() {
        let far = agent();
        let near = noise(far.len(), -65.0, 8);
        let (tracker, view) = track(&far, &near);
        assert_eq!(view.echo_present, Some(false));
        assert_eq!(tracker.coupling_db(), None);
    }

    /// Before anything is known, the expected echo assumes the G.168 worst
    /// case: 6 dB below the agent.
    #[test]
    fn before_learning_the_echo_is_assumed_6_db_down() {
        let far = agent();
        let mut tracker = EchoPathTracker::new();
        let loud = far
            .as_chunks::<320>()
            .0
            .iter()
            .find(|f| aria_media::level_db(&f[..]) > -25.0)
            .unwrap();
        tracker.render(loud);
        let view = tracker.observe(&[0; 320]);
        assert_eq!(view.echo_present, None);
        assert!(
            (view.echo_db - (aria_media::level_db(loud) - 6.0)).abs() < 1.0,
            "{}",
            view.echo_db
        );
    }

    /// Once the delay is known, any frame can be split into the part that is
    /// the agent's echo and the part that is not: echo frames are almost all
    /// echo, the caller's frames almost none.
    #[test]
    fn a_frame_splits_into_echo_and_caller() {
        let far = agent();
        let echo = gain(&delayed(&far, 768), -12.0);
        let caller = fixture("caller").unwrap();
        let mut tracker = EchoPathTracker::new();
        let (mut echo_rhos, mut caller_rhos) = (Vec::new(), Vec::new());
        for (n, f) in far.as_chunks::<320>().0.iter().enumerate() {
            tracker.render(f);
            let near = &echo[n * 320..(n + 1) * 320];
            let _ = tracker.observe(near);
            if tracker.delay_ms().is_none() || aria_media::level_db(near) < -45.0 {
                continue;
            }
            if let Some(rho) = tracker.correlate(near) {
                echo_rhos.push(rho);
            }
            if let Some(c) = caller.get(n * 320..(n + 1) * 320)
                && aria_media::level_db(c) > -45.0
                && let Some(rho) = tracker.correlate(c)
            {
                caller_rhos.push(rho);
            }
        }
        echo_rhos.sort_by(f64::total_cmp);
        caller_rhos.sort_by(f64::total_cmp);
        let echo_median = echo_rhos[echo_rhos.len() / 2];
        let caller_median = caller_rhos[caller_rhos.len() / 2];
        assert!(echo_median > 0.9, "echo correlates {echo_median:.2}");
        assert!(
            caller_median < 0.4,
            "the caller correlates {caller_median:.2}"
        );
    }

    /// The tracker's echo model splits a frame into echo and the rest even
    /// for a multipath echo, a quiet caller under the echo, and after the
    /// path changes (given a second to re-learn): above the media path's
    /// -55 dBFS floor, pure echo mostly stays under the 6 dB barge-in margin
    /// over the residual a canceller would leave (median under 3 dB, nine
    /// frames in ten under 8), and the quiet caller clears it.
    #[test]
    fn the_echo_model_separates_a_quiet_caller_from_multipath_echo() {
        let far = agent();
        // Multipath echo, -12 dB, changing at 4 s to a new delay and shape.
        let first = mix(
            &gain(&delayed(&far, 768), -13.0),
            &gain(&delayed(&far, 800), -19.0),
        );
        let second = mix(
            &gain(&delayed(&far, 1920), -10.0),
            &gain(&delayed(&far, 1960), -16.0),
        );
        let echo: Vec<i16> = (0..far.len())
            .map(|n| if n < 64_000 { first[n] } else { second[n] })
            .collect();
        let quiet = gain(&fixture("quiet").unwrap(), -20.0);
        let mut tracker = EchoPathTracker::new();
        let (mut echo_margins, mut caller_margins) = (Vec::new(), Vec::new());
        for (n, f) in far.as_chunks::<320>().0.iter().enumerate() {
            tracker.render(f);
            let span = n * 320..(n + 1) * 320;
            let caller = quiet.get(span.start.wrapping_sub(40_000)..span.end.wrapping_sub(40_000));
            let line: Vec<i16> = match caller {
                Some(c) if n * 320 >= 40_000 => mix(&echo[span.clone()], c),
                _ => echo[span.clone()].to_vec(),
            };
            let view = tracker.observe(&line);
            let loud_echo = aria_media::level_db(&echo[span.clone()]) > -40.0;
            let talking =
                caller.is_some_and(|c| aria_media::level_db(c) > -50.0) && n * 320 >= 40_000;
            // Judge only once the model has had 1 s on each path.
            let settled = (50..200).contains(&n) || n >= 250;
            // Below -55 dBFS nothing counts as a caller (the VAD's floor, as in the media path).
            let margin = view.near_db.max(-55.0) - view.residual_db.max(-55.0);
            if settled && loud_echo && !talking {
                echo_margins.push(margin);
            } else if settled && talking {
                caller_margins.push(margin);
            }
        }
        echo_margins.sort_by(f32::total_cmp);
        caller_margins.sort_by(f32::total_cmp);
        let echo_median = echo_margins[echo_margins.len() / 2];
        let echo_high = echo_margins[echo_margins.len() * 9 / 10];
        let caller_median = caller_margins[caller_margins.len() / 2];
        // Isolated frames above the margin are not a barge-in (that takes
        // 200 ms of speech frames); the distribution is what matters.
        assert!(
            echo_median < 3.0,
            "echo frames' median margin {echo_median:.1} dB"
        );
        assert!(
            echo_high < 8.0,
            "echo frames' 90th percentile margin {echo_high:.1} dB"
        );
        assert!(
            caller_median > 6.0,
            "the quiet caller's median margin is only {caller_median:.1} dB"
        );
    }
}
