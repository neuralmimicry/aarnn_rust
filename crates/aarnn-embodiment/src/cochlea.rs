// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Mammalian cochlea and auditory nerve, from sound pressure to spikes.
//!
//! * Basilar membrane: a bank of 4th-order gammatone filters on the ERB-rate
//!   scale (Patterson et al. 1992; ERB from Glasberg & Moore 1990,
//!   bandwidth 1.019 ERB). Each band is a complex baseband cascade, so its
//!   cost does not depend on the centre frequency.
//! * Inner hair cell and synapse: release follows the band's envelope level
//!   through each fibre's rate-level function, and its fine-structure phase
//!   with a strength that falls with frequency as the hair-cell membrane
//!   low-pass removes the AC receptor potential: vector strength about 0.88
//!   below 1 kHz, 0.6 at 2.2 kHz and under 0.15 by 4 kHz (Johnson 1980;
//!   Palmer & Russell 1986). The phase is the band's own analytic phase, so
//!   spikes carry the interaural fine-structure timing.
//! * Auditory-nerve fibres in three spontaneous-rate classes: high (about
//!   60 sp/s, low threshold, narrow dynamic range), medium and low (wide
//!   range, high threshold), in the proportions of Liberman (1978); onset
//!   and short-term adaptation (Westerman & Smith 1984); 0.75 ms absolute
//!   and about 0.6 ms relative refractoriness. Spikes are drawn from the
//!   instantaneous rate, so fibres phase-lock to low frequencies.
//!
//! Input is sound pressure in pascals at the eardrum (or microphone). The
//! filterbank runs at the input rate; inner hair cells and fibres can run at
//! an integer multiple of it (`oversample`), interpolating the band outputs,
//! so spike times resolve the tens of microseconds interaural timing needs.

use crate::spiking::{Rng, flush};
use std::f64::consts::PI;

pub fn erb_hz(hz: f64) -> f64 {
    24.7 * (4.37 * hz / 1000.0 + 1.0)
}

pub fn erb_rate(hz: f64) -> f64 {
    21.4 * (4.37 * hz / 1000.0 + 1.0).log10()
}

pub fn erb_rate_to_hz(rate: f64) -> f64 {
    (10f64.powf(rate / 21.4) - 1.0) * 1000.0 / 4.37
}

/// `n` centre frequencies equally spaced on the ERB-rate scale.
pub fn erb_space(lo_hz: f64, hi_hz: f64, n: usize) -> Vec<f64> {
    assert!(n >= 1 && lo_hz > 0.0 && hi_hz > lo_hz);
    if n == 1 {
        return vec![(lo_hz * hi_hz).sqrt()];
    }
    let (a, b) = (erb_rate(lo_hz), erb_rate(hi_hz));
    (0..n)
        .map(|i| erb_rate_to_hz(a + (b - a) * i as f64 / (n - 1) as f64))
        .collect()
}

/// One 4th-order gammatone band (complex baseband implementation).
#[derive(Debug, Clone)]
pub struct Gammatone {
    pub cf_hz: f64,
    a: f64,
    rot: (f64, f64),
    phase: (f64, f64),
    s: [(f64, f64); 4],
    n: u32,
}

impl Gammatone {
    pub fn new(cf_hz: f64, fs_hz: f64) -> Self {
        let b = 1.019 * erb_hz(cf_hz);
        let w = 2.0 * PI * cf_hz / fs_hz;
        Self {
            cf_hz,
            a: (-2.0 * PI * b / fs_hz).exp(),
            rot: (w.cos(), w.sin()),
            phase: (1.0, 0.0),
            s: [(0.0, 0.0); 4],
            n: 0,
        }
    }

    /// Filters one sample; returns the band's real output (unit gain at CF).
    pub fn process(&mut self, x: f64) -> f64 {
        let (z, (c, s)) = self.process_analytic(x);
        2.0 * (z.0 * c - z.1 * s)
    }

    /// Filters one sample; returns the baseband analytic output `z` and the
    /// carrier `e^{i w n}` of this sample. The band signal is
    /// `2 Re(z e^{i w n})`, its envelope `2|z|`.
    pub fn process_analytic(&mut self, x: f64) -> ((f64, f64), (f64, f64)) {
        let (c, s) = self.phase;
        // shift to baseband: x e^{-i w n}
        let mut z = (x * c, -x * s);
        let g = 1.0 - self.a;
        for st in &mut self.s {
            st.0 = self.a * st.0 + g * z.0;
            st.1 = self.a * st.1 + g * z.1;
            flush(&mut st.0);
            flush(&mut st.1);
            z = *st;
        }
        // advance the oscillator; renormalise now and then against drift
        let (rc, rs) = self.rot;
        self.phase = (c * rc - s * rs, c * rs + s * rc);
        self.n += 1;
        if self.n.is_multiple_of(1024) {
            let m = (self.phase.0 * self.phase.0 + self.phase.1 * self.phase.1).sqrt();
            self.phase.0 /= m;
            self.phase.1 /= m;
        }
        (z, (c, s))
    }

    pub fn omega(&self) -> f64 {
        self.rot.1.atan2(self.rot.0)
    }

    pub fn has_subnormal_state(&self) -> bool {
        self.s.iter().any(|&(a, b)| {
            (a != 0.0 && a.abs() < f64::MIN_POSITIVE) || (b != 0.0 && b.abs() < f64::MIN_POSITIVE)
        })
    }
}

/// Spontaneous-rate class of an auditory-nerve fibre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SrClass {
    High,
    Medium,
    Low,
}

impl SrClass {
    pub fn label(self) -> &'static str {
        match self {
            Self::High => "hsr",
            Self::Medium => "msr",
            Self::Low => "lsr",
        }
    }

    /// (spontaneous sp/s, threshold dB SPL peak, dynamic range dB, mean
    /// saturated sp/s). Liberman 1978; Sachs & Abbas 1974; Yates 1990.
    fn params(self) -> (f64, f64, f64, f64) {
        match self {
            Self::High => (60.0, 12.0, 25.0, 260.0),
            Self::Medium => (5.0, 24.0, 35.0, 230.0),
            Self::Low => (0.3, 40.0, 50.0, 200.0),
        }
    }
}

/// Fibres per band in each class at a given count: Liberman's ~61/23/16 %.
pub fn sr_mix(per_band: usize) -> Vec<SrClass> {
    match per_band {
        0 => Vec::new(),
        1 => vec![SrClass::High],
        2 => vec![SrClass::High, SrClass::Medium],
        3 => vec![SrClass::High, SrClass::Medium, SrClass::Low],
        n => {
            let hi = ((n as f64) * 0.61).round().max(1.0) as usize;
            let lo = ((n as f64) * 0.16).round().max(1.0) as usize;
            let mid = n.saturating_sub(hi + lo).max(1);
            let mut v = vec![SrClass::High; hi];
            v.extend(std::iter::repeat_n(SrClass::Medium, mid));
            v.extend(std::iter::repeat_n(SrClass::Low, lo));
            v.truncate(n);
            v
        }
    }
}

#[derive(Debug, Clone)]
struct Fibre {
    band: usize,
    class: SrClass,
    spont: f64,
    thr_db: f64,
    slope_db: f64,
    rmax: f64,
    adapt_fast: f64,
    adapt_slow: f64,
    since_spike_s: f64,
}

/// Configuration of one ear's cochlea and nerve.
#[derive(Debug, Clone)]
pub struct CochleaConfig {
    pub fs_hz: f64,
    pub cf_hz: Vec<f64>,
    pub fibres_per_band: usize,
    /// Fibre and hair-cell rate = fs_hz * oversample.
    pub oversample: usize,
    /// Corner (Hz) of the phase-locking roll-off set by the inner-hair-cell
    /// membrane low-pass (see `phase_locking_vs`).
    pub ihc_lowpass_hz: f64,
    pub seed: u64,
}

impl CochleaConfig {
    pub fn new(fs_hz: f64, lo_hz: f64, hi_hz: f64, bands: usize, fibres_per_band: usize) -> Self {
        Self {
            fs_hz,
            cf_hz: erb_space(lo_hz, hi_hz.min(0.45 * fs_hz), bands),
            fibres_per_band,
            oversample: 2,
            ihc_lowpass_hz: 2200.0,
            seed: 1,
        }
    }
}

/// One ear: filterbank, inner hair cells, auditory-nerve fibres.
#[derive(Debug, Clone)]
pub struct Cochlea {
    cfg: CochleaConfig,
    bands: Vec<Gammatone>,
    // baseband analytic output and carrier at the previous and current sample
    prev_z: Vec<(f64, f64)>,
    cur_z: Vec<(f64, f64)>,
    prev_car: Vec<(f64, f64)>,
    cur_car: Vec<(f64, f64)>,
    // per band, per fine sub-step: carrier advance e^{i w (k+1)/os}
    sub_rot: Vec<Vec<(f64, f64)>>,
    // per band: von Mises concentration and its normaliser 1 / I0(kappa)
    kappa: Vec<f64>,
    inv_i0: Vec<f64>,
    // per band at the current fine step: envelope level (dB SPL peak), cos(phase)
    env_db: Vec<f64>,
    cos_ph: Vec<f64>,
    fibres: Vec<Fibre>,
    rng: Rng,
    dt_fine: f64,
    k_fast: f64,
    k_slow: f64,
    spikes: Vec<u32>,
}

/// Reference pressure for dB SPL.
pub const P_REF_PA: f64 = 20e-6;

impl Cochlea {
    pub fn new(cfg: CochleaConfig) -> Self {
        assert!(cfg.oversample >= 1);
        let fs_fine = cfg.fs_hz * cfg.oversample as f64;
        let dt_fine = 1.0 / fs_fine;
        let bands: Vec<_> = cfg
            .cf_hz
            .iter()
            .map(|&cf| Gammatone::new(cf, cfg.fs_hz))
            .collect();
        let mut fibres = Vec::new();
        for b in 0..bands.len() {
            for class in sr_mix(cfg.fibres_per_band) {
                let (spont, thr, dr, rmax) = class.params();
                fibres.push(Fibre {
                    band: b,
                    class,
                    spont,
                    thr_db: thr,
                    // a logistic's 10-90 % width is 4.39 slopes
                    slope_db: dr / 4.39,
                    rmax,
                    adapt_fast: 0.0,
                    adapt_slow: 0.0,
                    since_spike_s: 1.0,
                });
            }
        }
        let n = bands.len();
        let os = cfg.oversample;
        let sub_rot = bands
            .iter()
            .map(|b| {
                let w = b.omega();
                (0..os)
                    .map(|k| {
                        let a = w * (k as f64 + 1.0) / os as f64;
                        (a.cos(), a.sin())
                    })
                    .collect()
            })
            .collect();
        let kappa: Vec<f64> = cfg
            .cf_hz
            .iter()
            .map(|&cf| von_mises_kappa(phase_locking_vs(cf, cfg.ihc_lowpass_hz)))
            .collect();
        let inv_i0 = kappa.iter().map(|&k| 1.0 / bessel_i0(k)).collect();
        Self {
            rng: Rng::new(cfg.seed),
            k_fast: dt_fine / 3e-3,
            k_slow: dt_fine / 60e-3,
            dt_fine,
            bands,
            prev_z: vec![(0.0, 0.0); n],
            cur_z: vec![(0.0, 0.0); n],
            prev_car: vec![(1.0, 0.0); n],
            cur_car: vec![(1.0, 0.0); n],
            sub_rot,
            kappa,
            inv_i0,
            env_db: vec![-200.0; n],
            cos_ph: vec![0.0; n],
            fibres,
            spikes: Vec::new(),
            cfg,
        }
    }

    pub fn config(&self) -> &CochleaConfig {
        &self.cfg
    }

    pub fn fine_dt_s(&self) -> f64 {
        self.dt_fine
    }

    pub fn fibre_count(&self) -> usize {
        self.fibres.len()
    }

    pub fn fibre_band(&self, i: usize) -> usize {
        self.fibres[i].band
    }

    pub fn fibre_class(&self, i: usize) -> SrClass {
        self.fibres[i].class
    }

    /// Feeds one input sample (Pa). Then call `fine_step(k)` for
    /// k in 0..oversample to advance hair cells and fibres.
    pub fn push_sample(&mut self, pa: f64) {
        std::mem::swap(&mut self.prev_z, &mut self.cur_z);
        std::mem::swap(&mut self.prev_car, &mut self.cur_car);
        for (b, band) in self.bands.iter_mut().enumerate() {
            let (z, car) = band.process_analytic(pa);
            self.cur_z[b] = z;
            self.cur_car[b] = car;
        }
    }

    /// Envelope level (dB SPL, peak) of each band at the last fine step.
    pub fn band_levels_db(&self) -> &[f64] {
        &self.env_db
    }

    /// Advances hair cells and fibres by one fine step (sub-sample `k` of
    /// `oversample`); returns the fibres that spiked.
    pub fn fine_step(&mut self, k: usize) -> &[u32] {
        let os = self.cfg.oversample as f64;
        let frac = (k as f64 + 1.0) / os;
        self.spikes.clear();
        // hair cells: interpolate the slowly varying baseband output and
        // advance the carrier exactly to this fine step
        for b in 0..self.bands.len() {
            let (z0, z1) = (self.prev_z[b], self.cur_z[b]);
            let z = (z0.0 + (z1.0 - z0.0) * frac, z0.1 + (z1.1 - z0.1) * frac);
            let (c0, r) = (self.prev_car[b], self.sub_rot[b][k]);
            let car = (c0.0 * r.0 - c0.1 * r.1, c0.0 * r.1 + c0.1 * r.0);
            let re = z.0 * car.0 - z.1 * car.1;
            let mag = (z.0 * z.0 + z.1 * z.1).sqrt();
            self.env_db[b] = 20.0 * (2.0 * mag / P_REF_PA + 1e-9).log10();
            self.cos_ph[b] = if mag > 0.0 { re / mag } else { 0.0 };
        }
        // fibres
        for (i, f) in self.fibres.iter_mut().enumerate() {
            let b = f.band;
            let sat = rate_level((self.env_db[b] - f.thr_db) / f.slope_db);
            // adaptation: onset about twice steady state (rapid ~3 ms and
            // short-term ~60 ms components, Westerman & Smith 1984)
            let adapt = (1.0 - 0.35 * f.adapt_fast - 0.2 * f.adapt_slow).max(0.0);
            f.adapt_fast += self.k_fast * (sat - f.adapt_fast);
            f.adapt_slow += self.k_slow * (sat - f.adapt_slow);
            flush(&mut f.adapt_fast);
            flush(&mut f.adapt_slow);
            // phase locking (mean 1 over a cycle) applies to the whole
            // discharge once the band is driven: synchrony starts about
            // 10 dB below the rate threshold (Johnson 1980)
            let sync = rate_level((self.env_db[b] - (f.thr_db - 10.0)) / f.slope_db);
            let lock = (self.kappa[b] * self.cos_ph[b]).exp() * self.inv_i0[b];
            let rate = (f.spont + (f.rmax - f.spont) * sat * adapt) * (1.0 + sync * (lock - 1.0));
            // refractoriness: 0.75 ms absolute, then exponential recovery
            f.since_spike_s += self.dt_fine;
            let recovery = if f.since_spike_s < 0.75e-3 {
                0.0
            } else {
                1.0 - (-(f.since_spike_s - 0.75e-3) / 0.6e-3).exp()
            };
            if self.rng.uniform() < rate * recovery * self.dt_fine {
                f.since_spike_s = 0.0;
                self.spikes.push(i as u32);
            }
        }
        &self.spikes
    }

    pub fn has_subnormal_state(&self) -> bool {
        let sub = |x: f64| x != 0.0 && x.abs() < f64::MIN_POSITIVE;
        self.bands.iter().any(Gammatone::has_subnormal_state)
            || self
                .fibres
                .iter()
                .any(|f| sub(f.adapt_fast) || sub(f.adapt_slow))
    }
}

/// Saturating rate-level shape: a logistic of the level above threshold in
/// slope units, cut to zero three slopes below threshold so a quiet fibre
/// stays at its spontaneous rate (no long logistic tail).
#[inline]
fn rate_level(x: f64) -> f64 {
    const FLOOR: f64 = 0.047_425_873_177_566_78; // logistic(-3)
    let l = 1.0 / (1.0 + (-x).exp());
    ((l - FLOOR) / (1.0 - FLOOR)).max(0.0)
}

/// Vector strength of auditory-nerve phase locking at `cf_hz`: about 0.88
/// at low frequencies, falling with a 6th-order corner at `corner_hz`
/// (2.2 kHz gives 0.62 there, 0.15 at 4 kHz, 0.08 at 5 kHz; Johnson 1980).
pub fn phase_locking_vs(cf_hz: f64, corner_hz: f64) -> f64 {
    0.88 / (1.0 + (cf_hz / corner_hz).powi(6)).sqrt()
}

/// Modified Bessel function I0 (power series; fine for kappa < 30).
pub fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    let q = x * x / 4.0;
    for k in 1..60 {
        term *= q / (k * k) as f64;
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

fn bessel_i1(x: f64) -> f64 {
    let (mut sum, mut term) = (x / 2.0, x / 2.0);
    let q = x * x / 4.0;
    for k in 1..60 {
        term *= q / (k * (k + 1)) as f64;
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

/// Von Mises concentration whose mean resultant length is `vs`.
pub fn von_mises_kappa(vs: f64) -> f64 {
    let vs = vs.clamp(0.0, 0.97);
    if vs < 1e-6 {
        return 0.0;
    }
    // bisection on I1/I0, monotone in kappa
    let (mut lo, mut hi) = (0.0f64, 40.0f64);
    for _ in 0..80 {
        let mid = 0.5 * (lo + hi);
        if bessel_i1(mid) / bessel_i0(mid) < vs {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// Pascals for a level in dB SPL (RMS of a sine: peak = sqrt(2) x RMS).
pub fn sine_peak_pa(db_spl: f64) -> f64 {
    P_REF_PA * 10f64.powf(db_spl / 20.0) * std::f64::consts::SQRT_2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone_spikes(
        cf_list: &[f64],
        fibres: usize,
        tone_hz: f64,
        db: f64,
        secs: f64,
    ) -> (Cochlea, Vec<Vec<f64>>) {
        let fs = 16_000.0;
        let mut cfg = CochleaConfig::new(fs, 100.0, 6000.0, cf_list.len(), fibres);
        cfg.cf_hz = cf_list.to_vec();
        let mut c = Cochlea::new(cfg);
        let n = (secs * fs) as usize;
        let amp = sine_peak_pa(db);
        let mut times = vec![Vec::new(); c.fibre_count()];
        let dtf = c.fine_dt_s();
        for i in 0..n {
            c.push_sample(amp * (2.0 * PI * tone_hz * i as f64 / fs).sin());
            for k in 0..c.config().oversample {
                let t = i as f64 / fs + (k + 1) as f64 * dtf;
                for &s in c.fine_step(k) {
                    times[s as usize].push(t);
                }
            }
        }
        (c, times)
    }

    #[test]
    fn gammatone_has_unit_gain_at_cf_and_rejects_far_frequencies() {
        let fs = 16_000.0;
        for &cf in &[250.0, 1000.0, 4000.0] {
            let gain = |f: f64| {
                let mut g = Gammatone::new(cf, fs);
                let mut peak: f64 = 0.0;
                for i in 0..8000 {
                    let y = g.process((2.0 * PI * f * i as f64 / fs).sin());
                    if i > 4000 {
                        peak = peak.max(y.abs());
                    }
                }
                peak
            };
            assert!((gain(cf) - 1.0).abs() < 0.05, "cf {cf} gain {}", gain(cf));
            assert!(
                gain(cf * 2.0) < 0.1,
                "cf {cf} octave above leaks {}",
                gain(cf * 2.0)
            );
        }
    }

    #[test]
    fn fibres_rise_from_spontaneous_with_level_and_classes_differ() {
        let rate = |db: f64, class: SrClass| {
            let (c, t) = tone_spikes(&[1000.0], 3, 1000.0, db, 0.5);
            let i = (0..c.fibre_count())
                .find(|&i| c.fibre_class(i) == class)
                .unwrap();
            t[i].iter().filter(|&&x| x > 0.1).count() as f64 / 0.4
        };
        let hsr_quiet = rate(-20.0, SrClass::High);
        let hsr_loud = rate(60.0, SrClass::High);
        let lsr_quiet = rate(-20.0, SrClass::Low);
        let lsr_loud = rate(80.0, SrClass::Low);
        assert!((30.0..100.0).contains(&hsr_quiet), "HSR spont {hsr_quiet}");
        assert!(hsr_loud > 150.0, "HSR driven {hsr_loud}");
        assert!(lsr_quiet < 5.0, "LSR spont {lsr_quiet}");
        assert!(lsr_loud > 80.0, "LSR driven {lsr_loud}");
        // at a moderate level the HSR fibre is near saturation, the LSR not yet
        assert!(rate(35.0, SrClass::High) > 2.0 * rate(35.0, SrClass::Low));
    }

    #[test]
    fn fibres_phase_lock_at_low_but_not_high_frequencies() {
        let vs = |hz: f64| {
            let (_, t) = tone_spikes(&[hz], 1, hz, 60.0, 1.0);
            let ph: Vec<f64> = t[0]
                .iter()
                .filter(|&&x| x > 0.1)
                .map(|&x| 2.0 * PI * hz * x)
                .collect();
            let (s, c): (f64, f64) = ph
                .iter()
                .fold((0.0, 0.0), |a, &p| (a.0 + p.sin(), a.1 + p.cos()));
            (s * s + c * c).sqrt() / ph.len() as f64
        };
        let low = vs(400.0);
        let high = vs(5000.0);
        assert!(low > 0.6, "vector strength at 400 Hz {low}");
        assert!(high < 0.3, "vector strength at 5 kHz {high}");
    }

    #[test]
    fn tonotopy_each_band_answers_best_near_its_cf() {
        let cfs = erb_space(200.0, 5000.0, 8);
        for (b, &cf) in cfs.iter().enumerate() {
            let (c, t) = tone_spikes(&cfs, 1, cf, 30.0, 0.3);
            let counts: Vec<usize> = (0..c.fibre_count()).map(|i| t[i].len()).collect();
            let best = counts.iter().enumerate().max_by_key(|x| x.1).unwrap().0;
            assert!(
                (best as i64 - b as i64).abs() <= 1,
                "tone at band {b} peaks at {best}: {counts:?}"
            );
        }
    }

    #[test]
    fn silence_after_sound_leaves_no_subnormal_state() {
        let fs = 16_000.0;
        let mut c = Cochlea::new(CochleaConfig::new(fs, 100.0, 6000.0, 8, 3));
        for i in 0..32_000 {
            let x = if i < 1600 {
                sine_peak_pa(70.0) * (2.0 * PI * 500.0 * i as f64 / fs).sin()
            } else {
                0.0
            };
            c.push_sample(x);
            for k in 0..2 {
                c.fine_step(k);
            }
            if i > 1600 && i % 1000 == 0 {
                assert!(!c.has_subnormal_state(), "subnormal at sample {i}");
            }
        }
    }
}
