//! How loud the agent's own echo should be on the inbound leg right now.
//!
//! Echo cancellation removes most of it, but a speakerphone or an analogue
//! hybrid leaves a residue the VAD hears as speech. Barge-in only counts the
//! caller when they are clearly louder than that residue.

use std::collections::VecDeque;

/// Frames of render history the echo can lag by: 200 ms.
const RENDER_HISTORY: usize = 10;
/// Frames of coupling estimates kept: 2 s.
const COUPLING_WINDOW: usize = 100;
/// Estimates needed before trusting them: until then, assume the echo is
/// as loud as the agent.
const MIN_ESTIMATES: usize = 25;
/// Render quieter than this is the agent not speaking.
const RENDER_ACTIVE_DB: f32 = -60.0;
/// Capture below this is silence.
const SILENCE_DB: f32 = -90.0;
/// A frame where the agent is this far below its recent peak is a pause
/// between its words: the echo is decaying, so it says nothing about the
/// coupling.
const RENDER_PAUSE_DB: f32 = 6.0;

/// The echo-return estimate: the agent's recent level plus the learned
/// coupling from what it plays to what comes back.
///
/// The coupling is the 40th percentile of capture minus render over the
/// last 2 s of frames where the agent is speaking, so a caller talking over
/// the agent for under a second does not raise it.
#[derive(Debug, Clone, Default)]
pub struct EchoReturnEstimator {
    render: VecDeque<f32>,
    coupling: VecDeque<f32>,
}

impl EchoReturnEstimator {
    /// A fresh estimator, assuming the worst.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one frame: `render_db` is the level of what the agent played in
    /// it, `capture_db` the level that came back (after echo cancellation).
    /// Returns the expected echo level, dBFS (-96 with the agent silent).
    pub fn update(&mut self, render_db: f32, capture_db: f32) -> f32 {
        self.render.push_back(render_db);
        if self.render.len() > RENDER_HISTORY {
            self.render.pop_front();
        }
        let envelope = self.render.iter().copied().fold(-96.0_f32, f32::max);
        if envelope < RENDER_ACTIVE_DB {
            return -96.0;
        }
        if render_db >= envelope - RENDER_PAUSE_DB {
            // Silence coming back while the agent talks is evidence too: of a
            // line with little or no echo.
            self.coupling
                .push_back(capture_db.max(SILENCE_DB) - envelope);
            if self.coupling.len() > COUPLING_WINDOW {
                self.coupling.pop_front();
            }
        }
        envelope + self.coupling_db()
    }

    /// The learned coupling, dB (0 until enough is known).
    #[must_use]
    pub fn coupling_db(&self) -> f32 {
        if self.coupling.len() < MIN_ESTIMATES {
            return 0.0;
        }
        let mut sorted: Vec<f32> = self.coupling.iter().copied().collect();
        sorted.sort_by(f32::total_cmp);
        sorted
            .get(sorted.len() * 2 / 5)
            .copied()
            .unwrap_or(0.0)
            .min(0.0)
    }
}

/// Decimation from the pipeline's 16 kHz to the 2 kHz the echo search runs
/// at.
const DECIMATE: usize = 8;
/// One 20 ms frame at 2 kHz.
const FRAME_LOW: usize = 40;
/// The correlation window: 120 ms at 2 kHz. Long enough that the caller's
/// own speech does not match the agent's by chance at some lag.
const WINDOW: usize = 240;
/// The longest echo delay searched: 500 ms at 2 kHz.
const MAX_LAG: usize = 1000;
/// A frame whose audio matches the agent's this closely is echo.
const ECHO_CORRELATION: f64 = 0.7;
/// Echo frames remembered for the coupling: 1 s of them.
const ECHO_HISTORY: usize = 50;
/// Echo frames the delay is taken from: the newest few, so a path change is
/// followed within a couple of hundred milliseconds.
const LAG_HISTORY: usize = 9;
/// Echo frames needed before trusting the delay and coupling.
const MIN_ECHO_FRAMES: usize = 3;
/// Echo frames among the recent active ones that mean the line has echo.
const ECHO_PRESENT_FRAMES: usize = 5;
/// At most this many (chance matches) on a line called echo-free.
const NO_ECHO_FRAMES: usize = 1;
/// How far either side of the delay the expected echo looks for the agent's
/// loudest audio, at 2 kHz: 10 ms, so echo tails and onsets are covered.
const ECHO_SPREAD: usize = 20;
/// Frames of the agent speaking remembered for "is there echo at all".
const ACTIVE_HISTORY: usize = 100;
/// Frames of the agent speaking with no echo before calling the line
/// echo-free.
const MIN_ACTIVE_FOR_NO_ECHO: usize = 50;
/// Taps of the shadow echo model either side of the delay, in the delay
/// search's 2 kHz units: 10 ms.
const MODEL_SPREAD: usize = 20;
/// The shadow model runs at 8 kHz, the whole telephone band: a real echo
/// path is louder at some frequencies than others, and a 2 kHz model cannot
/// see the agent's consonants come back.
const MODEL_DECIMATE: usize = 2;
/// 2 kHz samples to 8 kHz samples.
const MODEL_RATIO: usize = DECIMATE / MODEL_DECIMATE;
/// One 20 ms frame at 8 kHz.
const FRAME_MODEL: usize = FRAME_LOW * MODEL_RATIO;
/// The shadow model's NLMS step.
const MODEL_STEP: f64 = 0.5;
/// A learned delay must move by more than this to re-centre the model: the
/// model's own span, 10 ms at 2 kHz. Within it, the taps already cover the
/// echo.
const RECENTER_SAMPLES: usize = MODEL_SPREAD;
/// Voiced speech correlates with itself a pitch period away, so another lag
/// must beat the learned one by this much to be taken.
const LAG_HYSTERESIS: f64 = 0.05;
/// NLMS regularisation, in squared decimated sample units.
const MODEL_DELTA: f64 = 1.0e4;
/// Recent echo frames the model's floor is judged over: 300 ms of them.
const FLOOR_HISTORY: usize = 15;
/// The model is trusted once it removes at least this much of pure echo, dB.
const MODEL_READY_DB: f32 = -10.0;
/// A frame the model leaves this much more of than usual is double-talk,
/// dB: wider than the model's own frame-to-frame swing on pure echo.
const DOUBLE_TALK_DB: f32 = 10.0;

/// The G.168 worst case assumed before anything is learned: the echo 6 dB
/// below the agent.
const PRIOR_COUPLING_DB: f32 = -6.0;
/// Frames the prior looks back over for the agent's level: 500 ms.
const PRIOR_FRAMES: usize = 25;

/// A lag (at 2 kHz) and how well the line matches the agent's audio there.
type LagMatch = (usize, f64);

/// What the tracker expects of one inbound frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EchoView {
    /// The level the agent's echo should have in this raw frame, dBFS.
    pub echo_db: f32,
    /// Whether the line carries the agent's echo: `None` until it can tell.
    pub echo_present: Option<bool>,
    /// The loudest the echo in this frame plausibly is, dBFS: by the coupling
    /// of the loudest echo frames (a real echo path is louder at some
    /// frequencies, so the agent's consonants come back louder than
    /// [`Self::echo_db`] says). Raw well above this is surely not echo.
    pub echo_high_db: f32,
    /// Whether this frame itself is dominated by the echo.
    pub echo_frame: bool,
    /// This frame's energy the echo model does not explain, dBFS: the
    /// caller, noise, and what of the echo the model has not learned.
    pub near_db: f32,
    /// This frame's energy the echo model explains, dBFS.
    pub echo_now_db: f32,
    /// The echo a canceller as good as the model would leave in this frame,
    /// dBFS: [`Self::echo_now_db`] plus what the model leaves of pure echo.
    /// Against this, [`Self::near_db`] well above it is the caller.
    pub residual_db: f32,
}

impl Default for EchoPathTracker {
    fn default() -> Self {
        Self {
            render_decimator: Decimator::new(DECIMATE),
            raw_decimator: Decimator::new(DECIMATE),
            render_model_decimator: Decimator::new(MODEL_DECIMATE),
            raw_model_decimator: Decimator::new(MODEL_DECIMATE),
            render_model: VecDeque::new(),
            raw_model: Vec::new(),
            render: VecDeque::new(),
            render_low: VecDeque::new(),
            render_levels: VecDeque::new(),
            raw_low: VecDeque::new(),
            lags: VecDeque::new(),
            couplings: VecDeque::new(),
            active: VecDeque::new(),
            model: Vec::new(),
            model_center: None,
            floors: VecDeque::new(),
        }
    }
}

impl Default for EchoView {
    fn default() -> Self {
        Self {
            echo_db: -96.0,
            echo_present: None,
            echo_high_db: -96.0,
            echo_frame: false,
            near_db: -96.0,
            echo_now_db: -96.0,
            residual_db: -96.0,
        }
    }
}

/// Learns the echo path from the agent's audio to the raw inbound line by
/// correlation, so that a caller talking over the agent, however loud, is
/// never mistaken for echo.
///
/// Each frame, the last 60 ms of the line (at 2 kHz) is correlated against
/// the agent's audio over the last 500 ms. A frame that matches closely is
/// echo: its lag is the echo delay and its level against the agent's at that
/// lag is the coupling. Only such frames teach the tracker, so double-talk
/// cannot pollute what it learns. The expected echo of any frame is then the
/// agent's level one delay earlier plus the coupling.
#[derive(Debug, Clone)]
pub struct EchoPathTracker {
    render_decimator: Decimator,
    raw_decimator: Decimator,
    render_model_decimator: Decimator,
    raw_model_decimator: Decimator,
    /// The agent's audio and the raw line at 8 kHz, for the shadow model.
    render_model: VecDeque<f32>,
    raw_model: Vec<f32>,
    render: VecDeque<i16>,
    render_low: VecDeque<f32>,
    render_levels: VecDeque<f32>,
    raw_low: VecDeque<f32>,
    lags: VecDeque<usize>,
    couplings: VecDeque<f32>,
    active: VecDeque<bool>,
    /// The shadow echo model: an NLMS filter from the agent's audio to the
    /// line at 2 kHz, across the delay give or take 10 ms. It adapts only on
    /// frames the correlation says are echo, so double-talk cannot make it
    /// diverge, and its prediction error is what of a frame is not echo.
    model: Vec<f64>,
    model_center: Option<usize>,
    /// What the model leaves of pure echo, dB re the echo: from frames it
    /// adapted on.
    floors: VecDeque<f32>,
}

/// A 16 kHz to 2 kHz decimator with a triangular 16-tap window (a sinc²
/// response), so the two decimated streams stay a linear echo path apart
/// instead of differing by aliasing.
#[derive(Debug, Clone)]
struct Decimator {
    factor: usize,
    /// The previous input's last `factor` samples.
    tail: Vec<f32>,
}

impl Default for Decimator {
    fn default() -> Self {
        Self::new(DECIMATE)
    }
}

impl Decimator {
    fn new(factor: usize) -> Self {
        Self {
            factor,
            tail: Vec::new(),
        }
    }

    fn process(&mut self, pcm: &[i16]) -> Vec<f32> {
        let factor = self.factor;
        let mut input = std::mem::take(&mut self.tail);
        if input.is_empty() {
            input = vec![0.0; factor];
        }
        input.extend(pcm.iter().map(|s| f32::from(*s)));
        let half = crate::num::narrow(crate::num::count(factor));
        let weights: Vec<f32> = (0..2 * factor)
            .map(|k| {
                let k = crate::num::narrow(crate::num::count(k)) + 0.5;
                1.0 - (k - half).abs() / half
            })
            .collect();
        let norm: f32 = weights.iter().sum();
        let out = input
            .windows(2 * factor)
            .step_by(factor)
            .map(|w| w.iter().zip(&weights).map(|(x, h)| x * h).sum::<f32>() / norm)
            .collect();
        self.tail = input[input.len() - factor..].to_vec();
        out
    }
}

fn median<T: Copy + PartialOrd>(values: &VecDeque<T>) -> Option<T> {
    if values.len() < MIN_ECHO_FRAMES {
        return None;
    }
    let mut sorted: Vec<T> = values.iter().copied().collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sorted.get(sorted.len() / 2).copied()
}

impl EchoPathTracker {
    /// A tracker that knows nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The agent's next outbound frame (16 kHz).
    pub fn render(&mut self, pcm16k: &[i16]) {
        self.render.extend(pcm16k);
        let keep = (MAX_LAG + WINDOW) * DECIMATE + pcm16k.len();
        while self.render.len() > keep {
            self.render.pop_front();
        }
        let low = self.render_decimator.process(pcm16k);
        self.render_low.extend(low);
        let mid = self.render_model_decimator.process(pcm16k);
        self.render_model.extend(mid);
        while self.render_model.len() > (MAX_LAG + MODEL_SPREAD + 1) * MODEL_RATIO + FRAME_MODEL {
            self.render_model.pop_front();
        }
        while self.render_low.len() > MAX_LAG + WINDOW {
            self.render_low.pop_front();
        }
        self.render_levels.push_back(crate::level_db(pcm16k));
        while self.render_levels.len() > PRIOR_FRAMES {
            self.render_levels.pop_front();
        }
    }

    /// Whether the line carries the agent's echo: `None` until it can tell.
    #[must_use]
    pub fn echo_present(&self) -> Option<bool> {
        let echoes = self.active.iter().filter(|e| **e).count();
        if echoes >= ECHO_PRESENT_FRAMES {
            Some(true)
        } else if self.active.len() >= MIN_ACTIVE_FOR_NO_ECHO && echoes <= NO_ECHO_FRAMES {
            Some(false)
        } else {
            None
        }
    }

    /// The learned echo delay, ms.
    #[must_use]
    pub fn delay_ms(&self) -> Option<u32> {
        median(&self.lags).and_then(|lag| u32::try_from(lag * DECIMATE / 16).ok())
    }

    /// The learned coupling from the agent's audio to the line, dB: the
    /// median over recent echo frames.
    #[must_use]
    pub fn coupling_db(&self) -> Option<f32> {
        median(&self.couplings)
    }

    /// The coupling the loudest echo frames show, dB (the 90th percentile).
    /// A real echo path is louder at some frequencies than others, so frames
    /// rich in those (fricatives) come back louder than the median says; the
    /// expected echo uses this, so it is not exceeded by the agent's own
    /// consonants.
    fn coupling_high_db(&self) -> Option<f32> {
        if self.couplings.len() < MIN_ECHO_FRAMES {
            return None;
        }
        let mut sorted: Vec<f32> = self.couplings.iter().copied().collect();
        sorted.sort_by(f32::total_cmp);
        sorted.get(sorted.len() * 9 / 10).copied()
    }

    /// The full-band level of the agent's audio `lag` (at 2 kHz) before the
    /// newest `len` samples, over `len` samples.
    fn render_level_at(&self, lag: usize, len: usize) -> Option<f32> {
        let end = self.render.len().checked_sub(lag * DECIMATE)?;
        let start = end.checked_sub(len)?;
        let segment: Vec<i16> = self.render.range(start..end).copied().collect();
        Some(crate::level_db(&segment))
    }

    /// How much of `pcm16k` (a frame aligned with the newest rendered frame)
    /// is the agent's echo: its correlation with the agent's audio at the
    /// learned delay, give or take 10 ms. `rho²` of the frame's energy is
    /// echo and the rest is not. `None` until the delay is known.
    #[must_use]
    pub fn correlate(&self, pcm16k: &[i16]) -> Option<f64> {
        let lag = median(&self.lags)?;
        let frame: Vec<f64> = Decimator::default()
            .process(pcm16k)
            .into_iter()
            .map(f64::from)
            .collect();
        let frame_energy: f64 = frame.iter().map(|x| x * x).sum();
        if frame_energy <= 0.0 {
            return Some(0.0);
        }
        let render: Vec<f64> = self.render_low.iter().map(|x| f64::from(*x)).collect();
        let mut best = 0.0_f64;
        for l in lag.saturating_sub(ECHO_SPREAD)..=lag + ECHO_SPREAD {
            let Some(end) = render.len().checked_sub(l) else {
                continue;
            };
            let Some(start) = end.checked_sub(frame.len()) else {
                continue;
            };
            let segment = &render[start..end];
            let energy: f64 = segment.iter().map(|x| x * x).sum();
            if energy <= 0.0 {
                continue;
            }
            let dot: f64 = segment.iter().zip(&frame).map(|(f, r)| f * r).sum();
            best = best.max(dot.abs() / (energy * frame_energy).sqrt());
        }
        Some(best.min(1.0))
    }

    /// Run the newest raw frame (decimated) through the echo model, adapting
    /// it when `adapt`; the (error, prediction, input) energies.
    fn model_frame(&mut self, adapt: bool) -> Option<(f64, f64, f64)> {
        let center = median(&self.lags)?;
        let taps = 2 * MODEL_SPREAD * MODEL_RATIO + 1;
        match self.model_center {
            // The median delay wobbles by a sample or two; that is the same
            // path, and the model's taps already span it.
            Some(old) if old.abs_diff(center) <= RECENTER_SAMPLES => {}
            Some(old) => {
                // A new delay is a new echo path: the model must prove itself
                // again before its split counts.
                self.floors.clear();
                // Keep what it learned, shifted to the new centre.
                let shift = (isize::try_from(center).ok()? - isize::try_from(old).ok()?)
                    * isize::try_from(MODEL_RATIO).ok()?;
                let previous = std::mem::replace(&mut self.model, vec![0.0; taps]);
                for (k, w) in previous.iter().enumerate() {
                    let moved = isize::try_from(k).ok()? - shift;
                    if let Ok(moved) = usize::try_from(moved)
                        && let Some(slot) = self.model.get_mut(moved)
                    {
                        *slot = *w;
                    }
                }
                self.model_center = Some(center);
            }
            None => {
                self.model = vec![0.0; taps];
                self.model_center = Some(center);
            }
        }
        let raw: Vec<f64> = self.raw_model.iter().map(|x| f64::from(*x)).collect();
        let frame_len = raw.len();
        let render: Vec<f64> = self.render_model.iter().map(|x| f64::from(*x)).collect();
        let newest = render.len().checked_sub(1)?;
        let first_lag = (self.model_center.unwrap_or(center) * MODEL_RATIO)
            .saturating_sub(MODEL_SPREAD * MODEL_RATIO);
        let (mut error, mut predicted, mut input) = (0.0, 0.0, 0.0);
        let mut u = vec![0.0; taps];
        for (i, x) in raw.iter().enumerate() {
            let back = frame_len - 1 - i;
            for (k, slot) in u.iter_mut().enumerate() {
                *slot = newest
                    .checked_sub(back + first_lag + k)
                    .and_then(|idx| render.get(idx))
                    .copied()
                    .unwrap_or(0.0);
            }
            let y: f64 = self.model.iter().zip(&u).map(|(w, v)| w * v).sum();
            let e = x - y;
            error += e * e;
            predicted += y * y;
            input += x * x;
            if adapt {
                let norm: f64 = u.iter().map(|v| v * v).sum::<f64>() + MODEL_DELTA;
                for (w, v) in self.model.iter_mut().zip(&u) {
                    *w += MODEL_STEP * e * v / norm;
                }
            }
        }
        Some((error, predicted, input))
    }

    /// The best-matching lag for the newest raw window and its correlation,
    /// keeping the learned lag unless another clearly beats it.
    fn best_lag(&self) -> Option<(usize, f64)> {
        let (lag, rho, at_learned) = self.search_lags()?;
        match at_learned {
            Some((learned, learned_rho)) if learned_rho + LAG_HYSTERESIS >= rho => {
                Some((learned, learned_rho))
            }
            _ => Some((lag, rho)),
        }
    }

    /// The best lag and its correlation, and the correlation at the learned
    /// lag if there is one.
    fn search_lags(&self) -> Option<(usize, f64, Option<LagMatch>)> {
        let learned = median(&self.lags);
        let raw: Vec<f64> = self.raw_low.iter().map(|x| f64::from(*x)).collect();
        let raw_energy: f64 = raw.iter().map(|x| x * x).sum();
        if raw.len() < WINDOW || raw_energy <= 0.0 {
            return None;
        }
        let render: Vec<f64> = self.render_low.iter().map(|x| f64::from(*x)).collect();
        let lags = render.len().checked_sub(WINDOW)?;
        // Prefix sums of squares, so each lag's window energy is one subtraction.
        let mut squares = Vec::with_capacity(render.len() + 1);
        squares.push(0.0_f64);
        for x in &render {
            let last = squares.last().copied().unwrap_or(0.0);
            squares.push(last + x * x);
        }
        let mut best: Option<(usize, f64)> = None;
        let mut at_learned = None;
        for lag in 0..=lags.min(MAX_LAG) {
            let end = render.len() - lag;
            let segment = &render[end - WINDOW..end];
            let energy = squares[end] - squares[end - WINDOW];
            if energy <= 0.0 {
                continue;
            }
            let dot: f64 = segment.iter().zip(&raw).map(|(f, r)| f * r).sum();
            let rho = dot.abs() / (energy * raw_energy).sqrt();
            if Some(lag) == learned {
                at_learned = Some((lag, rho));
            }
            if best.is_none_or(|(_, b)| rho > b) {
                best = Some((lag, rho));
            }
        }
        best.map(|(lag, rho)| (lag, rho, at_learned))
    }

    /// The next raw inbound frame (16 kHz), time-aligned with the newest
    /// rendered frame; what the echo in it should be.
    pub fn observe(&mut self, raw16k: &[i16]) -> EchoView {
        let low = self.raw_decimator.process(raw16k);
        self.raw_low.extend(low);
        self.raw_model = self.raw_model_decimator.process(raw16k);
        while self.raw_low.len() > WINDOW {
            self.raw_low.pop_front();
        }
        let raw_db = crate::level_db(raw16k);
        let agent_db = self.render_levels.iter().copied().fold(-96.0_f32, f32::max);
        let agent_active = agent_db > -55.0;

        let mut echo_frame = false;
        if agent_active && let Some((lag, rho)) = self.best_lag() {
            let window = WINDOW * DECIMATE;
            if rho >= ECHO_CORRELATION
                && raw_db > -70.0
                && let Some(agent_at_lag) = self.render_level_at(lag, raw16k.len())
                && agent_at_lag > -55.0
                && self.render.len() >= window
            {
                echo_frame = true;
                self.lags.push_back(lag);
                self.couplings.push_back(raw_db - agent_at_lag);
                while self.lags.len() > LAG_HISTORY {
                    self.lags.pop_front();
                }
                while self.couplings.len() > ECHO_HISTORY {
                    self.couplings.pop_front();
                }
            }
        }
        if agent_active {
            self.active.push_back(echo_frame);
            while self.active.len() > ACTIVE_HISTORY {
                self.active.pop_front();
            }
        }

        let echo_present = self.echo_present();

        let expected = |coupling: Option<f32>| match echo_present {
            Some(false) => -96.0,
            _ => match (median(&self.lags), coupling) {
                (Some(lag), Some(coupling)) => {
                    [lag.saturating_sub(ECHO_SPREAD), lag, lag + ECHO_SPREAD]
                        .into_iter()
                        .filter_map(|l| self.render_level_at(l, raw16k.len()))
                        .fold(-96.0_f32, f32::max)
                        + coupling
                }
                _ if agent_active => agent_db + PRIOR_COUPLING_DB,
                _ => -96.0,
            },
        };
        let echo_db = expected(self.coupling_db());
        let echo_high_db = expected(self.coupling_high_db());
        let (near_db, echo_now_db) = match echo_present {
            Some(false) => (raw_db, -96.0),
            _ => match self.model_frame(echo_frame) {
                Some((error, predicted, input)) if input > 0.0 => {
                    let share = |part: f64| {
                        raw_db + crate::num::narrow(10.0 * (part / input).clamp(1e-6, 4.0).log10())
                    };
                    (share(error), share(predicted))
                }
                Some(_) => (raw_db, -96.0),
                None => (raw_db, echo_db),
            },
        };
        // Double-talk detection for the floor: once the model has a record,
        // a frame it leaves far more of than usual holds something besides
        // echo (a caller quieter than the echo still correlates with the
        // agent), and is not taken as the model doing badly.
        let unexplained = near_db - echo_now_db;
        let usual = (self.floors.len() >= FLOOR_HISTORY)
            .then(|| median(&self.floors))
            .flatten();
        if echo_frame
            && echo_now_db > -90.0
            && usual.is_none_or(|usual| unexplained <= usual + DOUBLE_TALK_DB)
        {
            self.floors.push_back(unexplained);
            while self.floors.len() > FLOOR_HISTORY {
                self.floors.pop_front();
            }
        }
        // The model's split counts only once it has shown, on recent pure
        // echo, that it explains the echo. Until then (and while it re-learns
        // after a path change) the evidence is the raw line against the echo
        // expected from the learned coupling.
        let floor = (self.floors.len() >= ECHO_PRESENT_FRAMES)
            .then(|| median(&self.floors))
            .flatten()
            .filter(|floor| *floor <= MODEL_READY_DB);
        let (near_db, residual_db) = match (echo_present, floor) {
            (Some(false), _) => (raw_db, -96.0),
            (_, Some(floor)) => (near_db, echo_now_db + floor),
            (_, None) => (raw_db, echo_db),
        };
        EchoView {
            echo_db,
            echo_present,
            echo_high_db,
            echo_frame,
            near_db,
            echo_now_db,
            residual_db,
        }
    }
}
