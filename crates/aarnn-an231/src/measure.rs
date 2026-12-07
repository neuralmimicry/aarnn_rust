// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Frequency and duty estimates from sampled GPIO level words.
//!
//! The FPAA's IO5 outputs are analogue (switched-capacitor steps around
//! mid-rail), so a digital input can chatter near its threshold. An edge is
//! only counted once the new level has held for `debounce` samples.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PinEstimate {
    pub pin: u8,
    pub rising_edges: usize,
    pub freq_hz: f64,
    pub high_fraction: f64,
}

/// Robust estimate from several separately timed chunks: each chunk gives
/// its own frequency (span between its first and last rising edge), and the
/// median across chunks is reported, so a chunk stretched by the scheduler
/// cannot skew the result. `high_fraction` is the mean over chunks.
pub fn estimate_chunks(
    chunks: &[(Vec<u32>, f64)],
    pins: &[u8],
    debounce: usize,
) -> Vec<PinEstimate> {
    pins.iter()
        .map(|&pin| {
            let per_chunk: Vec<PinEstimate> = chunks
                .iter()
                .map(|(s, d)| estimate(s, *d, &[pin], debounce)[0])
                .collect();
            let mut freqs: Vec<f64> = per_chunk
                .iter()
                .map(|e| e.freq_hz)
                .filter(|f| *f > 0.0)
                .collect();
            freqs.sort_by(|a, b| a.total_cmp(b));
            let freq_hz = if freqs.is_empty() {
                0.0
            } else {
                freqs[freqs.len() / 2]
            };
            PinEstimate {
                pin,
                rising_edges: per_chunk.iter().map(|e| e.rising_edges).sum(),
                freq_hz,
                high_fraction: if per_chunk.is_empty() {
                    0.0
                } else {
                    per_chunk.iter().map(|e| e.high_fraction).sum::<f64>() / per_chunk.len() as f64
                },
            }
        })
        .collect()
}

/// Estimate each pin's frequency from `samples` (one GPLEV0 word per
/// sample) taken evenly over `duration_s`.
pub fn estimate(
    samples: &[u32],
    duration_s: f64,
    pins: &[u8],
    debounce: usize,
) -> Vec<PinEstimate> {
    let debounce = debounce.max(1);
    pins.iter()
        .map(|&pin| {
            let mask = 1u32 << pin;
            let mut stable = samples.first().map(|w| w & mask != 0).unwrap_or(false);
            let mut candidate = stable;
            let mut run = 0usize;
            let mut rising = 0usize;
            let mut first_rise: Option<usize> = None;
            let mut last_rise = 0usize;
            let mut highs = 0usize;
            for (i, word) in samples.iter().enumerate() {
                let level = word & mask != 0;
                highs += usize::from(level);
                if level == candidate {
                    run += 1;
                } else {
                    candidate = level;
                    run = 1;
                }
                if candidate != stable && run >= debounce {
                    stable = candidate;
                    if stable {
                        rising += 1;
                        first_rise.get_or_insert(i);
                        last_rise = i;
                    }
                }
            }
            // Period from the span between the first and last rising edge,
            // which avoids the partial periods at either end.
            let freq_hz = match first_rise {
                Some(first) if rising >= 2 && !samples.is_empty() && duration_s > 0.0 => {
                    let span_s = (last_rise - first) as f64 * duration_s / samples.len() as f64;
                    (rising - 1) as f64 / span_s
                }
                _ => 0.0,
            };
            PinEstimate {
                pin,
                rising_edges: rising,
                freq_hz,
                high_fraction: if samples.is_empty() {
                    0.0
                } else {
                    highs as f64 / samples.len() as f64
                },
            }
        })
        .collect()
}

/// Duty over whole periods: the high fraction of the samples between the
/// first and the last debounced rising edge, so a burst that ends part way
/// through a period does not bias it (a spaced burst of a slow signal holds
/// only a few tens of periods). Returns (duty, periods), or None with fewer
/// than two rising edges.
pub fn whole_period_duty(samples: &[u32], pin: u8, debounce: usize) -> Option<(f64, usize)> {
    let debounce = debounce.max(1);
    let mask = 1u32 << pin;
    let mut stable = samples.first().map(|w| w & mask != 0)?;
    let mut candidate = stable;
    let mut run = 0usize;
    let mut rises = Vec::new();
    for (i, word) in samples.iter().enumerate() {
        let level = word & mask != 0;
        if level == candidate {
            run += 1;
        } else {
            candidate = level;
            run = 1;
        }
        if candidate != stable && run >= debounce {
            stable = candidate;
            if stable {
                // The edge itself, not where the debounce accepted it.
                rises.push(i + 1 - debounce);
            }
        }
    }
    let (&first, &last) = (rises.first()?, rises.last()?);
    if last <= first {
        return None;
    }
    let highs = samples[first..last]
        .iter()
        .filter(|w| *w & mask != 0)
        .count();
    Some((highs as f64 / (last - first) as f64, rises.len() - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_period_duty_ignores_the_partial_period() {
        // Period 100 samples, high 30 of them, then 60 extra high samples at
        // the end (a burst stopping mid-period): the plain high fraction is
        // biased, the whole-period duty is not.
        let mut samples: Vec<u32> = (0..1000)
            .map(|i| if i % 100 >= 70 { 1 << 16 } else { 0 })
            .collect();
        samples.extend(std::iter::repeat_n(1 << 16, 60));
        let plain = estimate(&samples, 1.0, &[16], 3)[0].high_fraction;
        let (duty, periods) = whole_period_duty(&samples, 16, 3).unwrap();
        assert!((plain - 0.30).abs() > 0.02, "{plain}");
        assert!((duty - 0.30).abs() < 1e-9, "{duty}");
        assert_eq!(periods, 9);
        assert!(whole_period_duty(&[0u32; 500], 16, 3).is_none());
    }

    #[test]
    fn square_wave_frequency_is_recovered() {
        // 1 MS/s for 10 ms: a 50 kHz square wave on pin 16 (period 20 samples).
        let samples: Vec<u32> = (0..10_000)
            .map(|i| if (i / 10) % 2 == 1 { 1 << 16 } else { 0 })
            .collect();
        let est = estimate(&samples, 0.01, &[16], 2);
        assert!((est[0].freq_hz - 50_000.0).abs() < 100.0, "{:?}", est[0]);
        assert!((est[0].high_fraction - 0.5).abs() < 0.01);
    }

    #[test]
    fn chatter_shorter_than_debounce_is_ignored() {
        // 10 kHz square wave with one-sample glitches on every level.
        let samples: Vec<u32> = (0..10_000)
            .map(|i| {
                let high = (i / 50) % 2 == 1;
                let glitch = i % 50 == 25;
                if high ^ glitch { 1 << 12 } else { 0 }
            })
            .collect();
        let est = estimate(&samples, 0.01, &[12], 3);
        assert!((est[0].freq_hz - 10_000.0).abs() < 50.0, "{:?}", est[0]);
    }

    #[test]
    fn flat_line_is_zero_hz() {
        let est = estimate(&[0u32; 1000], 0.001, &[20], 3);
        assert_eq!(est[0].rising_edges, 0);
        assert_eq!(est[0].freq_hz, 0.0);
    }
}
