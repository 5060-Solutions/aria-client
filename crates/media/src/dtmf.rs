//! In-band DTMF: detecting the tones in the caller's audio, for phones and
//! PBXs that send tones rather than RFC 4733 events, and generating them.
//! RFC 4733 events themselves are decoded by the RTP engine.

use crate::MediaError;
use crate::num;

/// The row (low group) frequencies.
const ROWS: [f32; 4] = [697.0, 770.0, 852.0, 941.0];
/// The column (high group) frequencies.
const COLUMNS: [f32; 4] = [1209.0, 1336.0, 1477.0, 1633.0];
/// The keypad, row by column.
const KEYS: [[char; 4]; 4] = [
    ['1', '2', '3', 'A'],
    ['4', '5', '6', 'B'],
    ['7', '8', '9', 'C'],
    ['*', '0', '#', 'D'],
];

/// Each tone must be at least this loud, dBFS.
const MIN_TONE_DB: f32 = -42.0;
/// The two tones together must carry this share of the block's energy: a
/// digit is two pure tones, speech is not.
const MIN_PURITY: f32 = 0.7;
/// The strongest of a group must beat the next by this much, dB.
const MIN_GROUP_LEAD_DB: f32 = 6.0;
/// Allowed difference between the two tones' levels, dB.
const MAX_TWIST_DB: f32 = 8.0;
/// Consecutive 20 ms blocks a digit must hold for: 40 ms (ITU-T Q.24).
const BLOCKS_TO_DETECT: u32 = 2;
/// Blocks without the tone before the same key counts as pressed again: 40 ms
/// (ITU-T Q.24), so one lost or concealed packet in a held key is not a
/// second press.
const BLOCKS_TO_RELEASE: u32 = 2;

/// The power of `freq` in `block` by the Goertzel algorithm, scaled to the
/// energy a sinusoid at that frequency would carry in the block.
fn goertzel(block: &[f32], freq: f32, rate: f32) -> f32 {
    let coefficient = 2.0 * (2.0 * std::f32::consts::PI * freq / rate).cos();
    let (mut s1, mut s2) = (0.0_f32, 0.0_f32);
    for x in block {
        let s0 = x + coefficient * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coefficient * s1 * s2;
    2.0 * power / num::narrow(num::count(block.len()))
}

fn db(power_ratio: f32) -> f32 {
    10.0 * power_ratio.max(1e-12).log10()
}

/// The strongest frequency of a group and its lead over the next, dB.
fn strongest(powers: &[f32; 4]) -> (usize, f32, f32) {
    let mut order = [0usize, 1, 2, 3];
    order.sort_by(|a, b| powers[*b].total_cmp(&powers[*a]));
    let (best, next) = (powers[order[0]], powers[order[1]]);
    (order[0], best, db(best / next.max(1e-9)))
}

/// Detects DTMF digits in a stream of audio, once per press.
#[derive(Debug, Clone)]
pub struct InbandDetector {
    rate: f32,
    block: usize,
    pending: Vec<f32>,
    candidate: Option<char>,
    held: u32,
    reported: bool,
    /// Blocks since the candidate digit was last heard.
    gap: u32,
}

impl InbandDetector {
    /// A detector for audio at `rate` (8 or 16 kHz).
    ///
    /// # Errors
    /// [`MediaError::UnsupportedRate`] for other rates.
    pub fn new(rate: u32) -> Result<Self, MediaError> {
        if rate != 8000 && rate != 16_000 {
            return Err(MediaError::UnsupportedRate {
                from: rate,
                to: rate,
            });
        }
        Ok(Self {
            rate: num::narrow(f64::from(rate)),
            block: usize::try_from(rate / 50).unwrap_or(320),
            pending: Vec::new(),
            candidate: None,
            held: 0,
            reported: false,
            gap: 0,
        })
    }

    /// Feed audio of any length; returns a digit when a press is first
    /// recognized.
    pub fn push(&mut self, pcm: &[i16]) -> Option<char> {
        self.pending.extend(pcm.iter().map(|s| f32::from(*s)));
        let mut found = None;
        while self.pending.len() >= self.block {
            let block: Vec<f32> = self.pending.drain(..self.block).collect();
            if let Some(digit) = self.on_block(&block) {
                found = Some(digit);
            }
        }
        found
    }

    fn classify(&self, block: &[f32]) -> Option<char> {
        let energy: f32 = block.iter().map(|x| x * x).sum();
        let rows = ROWS.map(|f| goertzel(block, f, self.rate));
        let columns = COLUMNS.map(|f| goertzel(block, f, self.rate));
        let (row, row_power, row_lead) = strongest(&rows);
        let (column, column_power, column_lead) = strongest(&columns);
        let samples = num::narrow(num::count(block.len()));
        // A full-scale sine has energy (32768^2 / 2) per sample.
        let level = |p: f32| db(p / (samples * 32_768.0 * 32_768.0 / 2.0));
        let loud = level(row_power) >= MIN_TONE_DB && level(column_power) >= MIN_TONE_DB;
        let pure = (row_power + column_power) >= MIN_PURITY * energy;
        let distinct = row_lead >= MIN_GROUP_LEAD_DB && column_lead >= MIN_GROUP_LEAD_DB;
        let twist = (level(row_power) - level(column_power)).abs() <= MAX_TWIST_DB;
        (loud && pure && distinct && twist).then(|| KEYS[row][column])
    }

    fn on_block(&mut self, block: &[f32]) -> Option<char> {
        let digit = self.classify(block);
        let Some(heard) = digit else {
            self.gap += 1;
            if self.gap >= BLOCKS_TO_RELEASE {
                self.candidate = None;
                self.held = 0;
                self.reported = false;
            }
            return None;
        };
        self.gap = 0;
        if Some(heard) != self.candidate {
            self.candidate = Some(heard);
            self.held = 1;
            self.reported = false;
            return None;
        }
        self.held += 1;
        if self.held >= BLOCKS_TO_DETECT && !self.reported {
            self.reported = true;
            return digit;
        }
        None
    }
}

/// `ms` of the DTMF tone for `digit` at `rate`, each of its two tones at
/// `dbfs` peak. `None` for a character that is not a DTMF digit.
#[must_use]
pub fn tone(digit: char, rate: u32, ms: u32, dbfs: f32) -> Option<Vec<i16>> {
    let digit = digit.to_ascii_uppercase();
    let (row, column) = KEYS
        .iter()
        .enumerate()
        .find_map(|(r, keys)| keys.iter().position(|k| *k == digit).map(|c| (r, c)))?;
    let amplitude = 32_767.0 * 10f32.powf(dbfs / 20.0);
    let rate_f = num::narrow(f64::from(rate));
    let samples = u64::from(rate) * u64::from(ms) / 1000;
    Some(
        (0..samples)
            .map(|n| {
                let t = num::narrow(num::count(usize::try_from(n).unwrap_or(0))) / rate_f;
                let two_pi = 2.0 * std::f32::consts::PI;
                num::sample(
                    amplitude
                        * ((two_pi * ROWS[row] * t).sin() + (two_pi * COLUMNS[column] * t).sin()),
                )
            })
            .collect(),
    )
}
