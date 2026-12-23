// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A conductance-based soma on a subthreshold FG FPAA (SIMULATED).
//!
//! Reference: the Pospischil et al. (2008) regular-spiking cell (leak,
//! Traub-Miles Na and delayed-rectifier K, slow M-type K), integrated by RK4
//! at 0.01 ms with the current held per 1 ms engine step. [`HhParams`] keeps
//! the field layout of the AN231 soma harness on the soma branch so the two
//! can share one reference later.
//!
//! Circuit: the thermodynamic form of each gate, as weak-inversion
//! transistors give it natively (Natarajan and Hasler 2018 use the same
//! correspondence): a Boltzmann steady state from a differential pair and a
//! rate `1 / tau(V) = a exp(b (V - c)) + d exp(-e (V - c)) + g` from two
//! transistor currents and a floor; m^3 h and n^4 by translinear loops; each
//! conductance times its driving force by a wide-range FG-OTA (tanh
//! compression set by `x_max`); the membrane a capacitor. The Boltzmann and
//! double-exponential forms are fitted to the Hodgkin-Huxley rates
//! (Nelder-Mead); the fit's own error is reported apart from the device's.
//! Thresholds PROPOSED.

use serde::{Deserialize, Serialize};

use crate::circuit_ir::{SubthresholdElements, SubthresholdPrimitive as P};
use crate::error::Result;
use crate::fpaa_subthreshold::SubthresholdModel;
use crate::kernel_subthreshold::{Class, Harness, Io, Knobs, Score, SubKernel};
use crate::stimulus::Split;
use crate::subthreshold_simulator::{Chip, ChipConfig, DiffPair, DpiDesign, Ota, quantise};
use crate::util;

/// RK4 sub-step (ms) and engine step (ms).
pub const HH_H_MS: f64 = 0.01;
const DT_MS: f64 = 1.0;
const SPIKE_MV: f64 = -20.0;
const REARM_MV: f64 = -40.0;
const STEP_PRE_MS: f64 = 20.0;
const STEP_MS: f64 = 1000.0;
/// Spike coincidence window (ms) and its PROPOSED pass line.
pub const COINCIDENCE_MS: f64 = 2.0;
pub const MIN_COINCIDENCE: f64 = 0.8;
/// Spike half-width, relative (PROPOSED; the AN231 soma harness uses 0.15).
pub const WIDTH_LIMIT: f64 = 0.15;
/// Membrane potential range the circuit maps (mV).
const V_LO: f64 = -90.0;
const V_HI: f64 = 50.0;

/// A single-compartment conductance-based neuron after Pospischil et al.
/// (2008): mS/cm2, mV, uF/cm2, ms, uA/cm2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HhParams {
    pub name: String,
    pub source: String,
    pub c_m: f64,
    pub g_leak: f64,
    pub e_leak: f64,
    pub g_na: f64,
    pub e_na: f64,
    pub g_kd: f64,
    pub e_k: f64,
    pub g_m: f64,
    pub tau_max: f64,
    pub v_t: f64,
}

impl HhParams {
    pub fn pospischil_rs() -> Self {
        Self {
            name: "Pospischil RS".into(),
            source: "Pospischil et al. (2008) Biol Cybern 99:427, regular-spiking cell (values as cited; verify against the paper's table)".into(),
            c_m: 1.0,
            g_leak: 0.1,
            e_leak: -70.0,
            g_na: 50.0,
            e_na: 50.0,
            g_kd: 5.0,
            e_k: -90.0,
            g_m: 0.07,
            tau_max: 1000.0,
            v_t: -56.2,
        }
    }
}

fn efun(x: f64) -> f64 {
    if x.abs() < 1e-6 {
        1.0 - x / 2.0
    } else {
        x / x.exp_m1()
    }
}

/// am, bm, ah, bh, an, bn, p_inf, 1 / tau_p at v.
pub fn hh_rates(p: &HhParams, v: f64) -> [f64; 8] {
    let vt = v - p.v_t;
    let w = v + 35.0;
    [
        1.28 * efun(-(vt - 13.0) / 4.0),
        1.4 * efun((vt - 40.0) / 5.0),
        0.128 * (-(vt - 17.0) / 18.0).exp(),
        4.0 / (1.0 + (-(vt - 40.0) / 5.0).exp()),
        0.16 * efun(-(vt - 15.0) / 5.0),
        0.5 * (-(vt - 10.0) / 40.0).exp(),
        1.0 / (1.0 + (-w / 10.0).exp()),
        (3.3 * (w / 20.0).exp() + (-w / 20.0).exp()) / p.tau_max,
    ]
}

/// Steady state and rate (1 / tau, per ms) of gate `g` (m, h, n, p).
fn hh_gate(p: &HhParams, g: usize, v: f64) -> (f64, f64) {
    let r = hh_rates(p, v);
    match g {
        0..=2 => {
            let (a, b) = (r[2 * g], r[2 * g + 1]);
            (a / (a + b), a + b)
        }
        _ => (r[6], r[7]),
    }
}

/// The thermodynamic form of one gate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ThermoGate {
    pub v_half: f64,
    pub slope: f64,
    pub a: f64,
    pub b: f64,
    pub d: f64,
    pub e: f64,
    pub c: f64,
    pub g: f64,
}

impl ThermoGate {
    pub fn inf(&self, v: f64) -> f64 {
        1.0 / (1.0 + (-(self.slope * (v - self.v_half)).clamp(-60.0, 60.0)).exp())
    }

    pub fn rate(&self, v: f64) -> f64 {
        let x = v - self.c;
        self.a * (self.b * x).clamp(-60.0, 60.0).exp()
            + self.d * (-self.e * x).clamp(-60.0, 60.0).exp()
            + self.g
    }
}

fn nelder_mead(f: &dyn Fn(&[f64]) -> f64, x0: &[f64], step: &[f64], iters: usize) -> Vec<f64> {
    let n = x0.len();
    let mut pts: Vec<Vec<f64>> = vec![x0.to_vec()];
    for i in 0..n {
        let mut p = x0.to_vec();
        p[i] += step[i];
        pts.push(p);
    }
    let mut fs: Vec<f64> = pts.iter().map(|p| f(p)).collect();
    for _ in 0..iters {
        let mut idx: Vec<usize> = (0..=n).collect();
        idx.sort_by(|&a, &b| fs[a].total_cmp(&fs[b]));
        pts = idx.iter().map(|&i| pts[i].clone()).collect();
        fs = idx.iter().map(|&i| fs[i]).collect();
        if (fs[n] - fs[0]).abs() <= 1e-14 * (1.0 + fs[0].abs()) {
            break;
        }
        let cen: Vec<f64> = (0..n)
            .map(|j| pts[..n].iter().map(|p| p[j]).sum::<f64>() / n as f64)
            .collect();
        let along =
            |t: f64| -> Vec<f64> { (0..n).map(|j| cen[j] + t * (pts[n][j] - cen[j])).collect() };
        let xr = along(-1.0);
        let fr = f(&xr);
        if fr < fs[0] {
            let xe = along(-2.0);
            let fe = f(&xe);
            if fe < fr {
                pts[n] = xe;
                fs[n] = fe;
            } else {
                pts[n] = xr;
                fs[n] = fr;
            }
        } else if fr < fs[n - 1] {
            pts[n] = xr;
            fs[n] = fr;
        } else {
            let xc = if fr < fs[n] { along(-0.5) } else { along(0.5) };
            let fc = f(&xc);
            if fc < fs[n].min(fr) {
                pts[n] = xc;
                fs[n] = fc;
            } else {
                let p0 = pts[0].clone();
                for i in 1..=n {
                    for (pj, &p0j) in pts[i].iter_mut().zip(&p0) {
                        *pj = p0j + 0.5 * (*pj - p0j);
                    }
                    fs[i] = f(&pts[i]);
                }
            }
        }
    }
    let best = (0..=n)
        .min_by(|&a, &b| fs[a].total_cmp(&fs[b]))
        .unwrap_or(0);
    pts[best].clone()
}

fn grid() -> Vec<f64> {
    (0..=260).map(|i| -90.0 + 0.5 * f64::from(i)).collect()
}

/// Fit the thermodynamic form to gate `g`; the M gate (`p`) is exact.
pub fn fit_gate(p: &HhParams, g: usize) -> ThermoGate {
    if g == 3 {
        return ThermoGate {
            v_half: -35.0,
            slope: 0.1,
            a: 3.3 / p.tau_max,
            b: 0.05,
            d: 1.0 / p.tau_max,
            e: 0.05,
            c: -35.0,
            g: 0.0,
        };
    }
    let vs = grid();
    let tgt: Vec<(f64, f64)> = vs.iter().map(|&v| hh_gate(p, g, v)).collect();
    // Steady state: start at the half point and the local slope.
    let i_half = (0..vs.len())
        .min_by(|&a, &b| (tgt[a].0 - 0.5).abs().total_cmp(&(tgt[b].0 - 0.5).abs()))
        .unwrap_or(0);
    let i1 = (i_half + 1).min(vs.len() - 1);
    let i0 = i_half.saturating_sub(1);
    let s0 = 4.0 * (tgt[i1].0 - tgt[i0].0) / (vs[i1] - vs[i0]);
    let f_inf = |x: &[f64]| -> f64 {
        vs.iter()
            .zip(&tgt)
            .map(|(&v, t)| {
                let y = 1.0 / (1.0 + (-(x[1] * (v - x[0])).clamp(-60.0, 60.0)).exp());
                (y - t.0).powi(2)
            })
            .sum()
    };
    let mut xi = vec![vs[i_half], s0];
    for _ in 0..3 {
        xi = nelder_mead(&f_inf, &xi, &[2.0, 0.2 * s0.abs().max(0.01)], 4000);
    }
    let r_mid = tgt[i_half].1;
    let r_min = tgt.iter().map(|t| t.1).fold(f64::INFINITY, f64::min);
    let f_rate = |x: &[f64]| -> f64 {
        let tg = ThermoGate {
            v_half: 0.0,
            slope: 0.0,
            a: x[0].exp(),
            b: x[1],
            d: x[2].exp(),
            e: x[3],
            c: x[4],
            g: x[5].exp(),
        };
        vs.iter()
            .zip(&tgt)
            .map(|(&v, t)| (tg.rate(v).max(1e-300).ln() - t.1.ln()).powi(2))
            .sum()
    };
    let mut xr = vec![
        (0.5 * r_mid).ln(),
        0.05,
        (0.5 * r_mid).ln(),
        0.05,
        vs[i_half],
        (0.1 * r_min).ln(),
    ];
    for _ in 0..4 {
        xr = nelder_mead(&f_rate, &xr, &[0.5, 0.02, 0.5, 0.02, 5.0, 0.5], 6000);
    }
    ThermoGate {
        v_half: xi[0],
        slope: xi[1],
        a: xr[0].exp(),
        b: xr[1],
        d: xr[2].exp(),
        e: xr[3],
        c: xr[4],
        g: xr[5].exp(),
    }
}

/// Largest steady-state error and largest |ln tau| error of a fit over
/// -90..40 mV.
pub fn fit_error(p: &HhParams, g: usize, t: &ThermoGate) -> (f64, f64) {
    grid().iter().fold((0.0f64, 0.0f64), |(a, b), &v| {
        let (xi, r) = hh_gate(p, g, v);
        (
            a.max((t.inf(v) - xi).abs()),
            b.max((t.rate(v).ln() - r.ln()).abs()),
        )
    })
}

// ---------------------------------------------------------------- models

/// A model the protocols integrate: the reference, or a realised circuit.
#[derive(Debug, Clone)]
pub struct SomaModel {
    p: HhParams,
    gates: Option<[ThermoGate; 4]>,
    /// Steady-state tail gains of the four gates.
    inf_gain: [f64; 4],
    /// Conductance factors: Na, Kd, M, leak.
    g: [f64; 4],
    e: [f64; 4],
    drive: [Option<Ota>; 4],
    tl: [f64; 2],
    g_in: f64,
    c_m: f64,
    in_fs: f64,
    in_levels: f64,
}

impl SomaModel {
    pub fn reference(p: &HhParams) -> Self {
        Self {
            p: p.clone(),
            gates: None,
            inf_gain: [1.0; 4],
            g: [1.0; 4],
            e: [p.e_na, p.e_k, p.e_k, p.e_leak],
            drive: [None; 4],
            tl: [1.0; 2],
            g_in: 1.0,
            c_m: 1.0,
            in_fs: 0.0,
            in_levels: 0.0,
        }
    }

    /// The thermodynamic circuit on a chip instance. `x_max` 0: linear
    /// driving forces (the fit floor).
    pub fn circuit(
        p: &HhParams,
        fit: &[ThermoGate; 4],
        chip: &Chip,
        k: &Knobs,
        in_fs: f64,
        in_levels: f64,
    ) -> Self {
        let dev = chip.dev;
        let drift = chip.rate_drift();
        let i_rate =
            |r_per_ms: f64| dev.i_for_tau(k.c_f, 1.0 / (r_per_ms.max(1e-9) * 1e3 * k.scale));
        let mut gates = *fit;
        let mut inf_gain = [1.0; 4];
        for (i, t) in gates.iter_mut().enumerate() {
            let name = format!("soma/gate{i}");
            let dp = DiffPair::new(chip, &name, t.slope, t.v_half, 100e-12);
            inf_gain[i] = dp.tail;
            t.slope = dp.slope;
            t.v_half = dp.v_half;
            for (j, (amp, sl)) in [
                (&mut t.a, Some(&mut t.b)),
                (&mut t.d, Some(&mut t.e)),
                (&mut t.g, None),
            ]
            .into_iter()
            .enumerate()
            {
                let mut rng = chip.rng(&format!("{name}/rate{j}"));
                let ia = i_rate(*amp);
                let kap = chip.kappa(&mut rng);
                let c = chip.cap(&mut rng);
                let pr = chip.prog(&mut rng, ia);
                let cal = chip.cal(&mut rng);
                let tr = chip.temp_ratio(ia, dev.i_ref_a, &mut rng);
                let att = 1.0 + dev.cap_local_sigma * util_n(chip, &mut rng);
                let cs = chip.cal(&mut rng);
                *amp *= if chip.cfg.calibrated {
                    cal
                } else {
                    kap * pr / c
                } * tr
                    * drift;
                if let Some(s) = sl {
                    *s *= if chip.cfg.calibrated { cs } else { kap * att } / chip.ut_eff();
                }
            }
        }
        let gbar = [p.g_na, p.g_kd, p.g_m, p.g_leak];
        let e0 = [p.e_na, p.e_k, p.e_k, p.e_leak];
        let mut g = [1.0; 4];
        let mut e = e0;
        let mut drive = [None; 4];
        for i in 0..4 {
            let name = format!("soma/ch{i}");
            let x = (V_LO - e0[i]).abs().max((V_HI - e0[i]).abs());
            let bias = dev.i_for_tau(k.c_f, p.c_m / gbar[i].max(1e-9) * 1e-3 / k.scale);
            let mut rng = chip.rng(&format!("{name}/abs"));
            if k.x_max > 0.0 {
                let o = Ota::new(chip, &name, x / k.x_max, 0.5, bias);
                drive[i] = Some(Ota { g: 1.0, ..o });
                g[i] = o.g;
            } else {
                g[i] = if chip.cfg.calibrated {
                    chip.cal(&mut rng)
                } else {
                    chip.prog(&mut rng, bias)
                } * chip.temp_ratio(bias, dev.i_ref_a, &mut rng);
            }
            g[i] *= drift;
            let off = if chip.cfg.calibrated {
                dev.offset_cal_sigma_v
            } else {
                dev.offset_trim_sigma_v
            };
            // Reversal potentials: FG-programmed voltages at 10 mV of circuit
            // per mV (ASSUMED scale).
            e[i] += off / 10.0e-3 * util_n(chip, &mut rng);
        }
        let mut rng = chip.rng("soma/misc");
        let tl = [
            crate::subthreshold_simulator::Gain::translinear(chip, "soma/m3h", 100e-12).0,
            crate::subthreshold_simulator::Gain::translinear(chip, "soma/n4", 100e-12).0,
        ];
        let c_m = if chip.cfg.calibrated {
            1.0
        } else {
            chip.cap(&mut rng)
        };
        let g_in = if chip.cfg.calibrated {
            chip.cal(&mut rng)
        } else {
            chip.prog(&mut rng, 1e-9)
        } * drift;
        Self {
            p: p.clone(),
            gates: Some(gates),
            inf_gain,
            g,
            e,
            drive,
            tl,
            g_in,
            c_m,
            in_fs,
            in_levels,
        }
    }

    fn gate(&self, i: usize, v: f64) -> (f64, f64) {
        match &self.gates {
            None => hh_gate(&self.p, i, v),
            Some(g) => (self.inf_gain[i] * g[i].inf(v), g[i].rate(v)),
        }
    }

    fn dv(&self, i: usize, v: f64) -> f64 {
        match &self.drive[i] {
            Some(o) => o.out(v - self.e[i]),
            None => v - self.e[i],
        }
    }

    fn deriv(&self, s: [f64; 5], i_in: f64) -> [f64; 5] {
        let [v, m, h, n, q] = s;
        let p = &self.p;
        let ion = p.g_na * self.g[0] * self.tl[0] * m * m * m * h * self.dv(0, v)
            + p.g_kd * self.g[1] * self.tl[1] * n * n * n * n * self.dv(1, v)
            + p.g_m * self.g[2] * q * self.dv(2, v)
            + p.g_leak * self.g[3] * self.dv(3, v);
        let mut d = [
            (i_in * self.g_in - ion) / (p.c_m * self.c_m),
            0.0,
            0.0,
            0.0,
            0.0,
        ];
        for (j, x) in [m, h, n, q].into_iter().enumerate() {
            let (inf, r) = self.gate(j, v);
            d[j + 1] = (inf - x) * r;
        }
        d
    }

    fn rk4(&self, s: [f64; 5], i: f64, h: f64) -> [f64; 5] {
        let add = |a: [f64; 5], k: [f64; 5], f: f64| {
            let mut o = a;
            for (x, d) in o.iter_mut().zip(k) {
                *x += f * d;
            }
            o
        };
        let k1 = self.deriv(s, i);
        let k2 = self.deriv(add(s, k1, h / 2.0), i);
        let k3 = self.deriv(add(s, k2, h / 2.0), i);
        let k4 = self.deriv(add(s, k3, h), i);
        let mut o = s;
        for q in 0..5 {
            o[q] += h / 6.0 * (k1[q] + 2.0 * k2[q] + 2.0 * k3[q] + k4[q]);
        }
        o
    }

    pub fn rest(&self) -> [f64; 5] {
        let v = self.p.e_leak;
        let mut s = [v, 0.0, 0.0, 0.0, 0.0];
        for j in 0..4 {
            s[j + 1] = self.gate(j, v).0;
        }
        for _ in 0..(1500.0 / 0.025) as usize {
            s = self.rk4(s, 0.0, 0.025);
        }
        s
    }

    /// Spike times (ms) for a current held per 1 ms step; the membrane
    /// potential every sub-step into `fine` when given.
    pub fn run(&self, s0: [f64; 5], current: &[f64], mut fine: Option<&mut Vec<f64>>) -> Vec<f64> {
        let n_sub = (DT_MS / HH_H_MS).round() as usize;
        let h = DT_MS / n_sub as f64;
        let mut s = s0;
        let mut armed = s[0] < REARM_MV;
        let mut spikes = Vec::new();
        for (k, &i) in current.iter().enumerate() {
            let iq = if self.in_levels > 0.0 {
                quantise(i, -self.in_fs, self.in_fs, 2.0 * self.in_levels).0
            } else {
                i
            };
            for j in 0..n_sub {
                let v0 = s[0];
                s = self.rk4(s, iq, h);
                if !s[0].is_finite() {
                    return spikes;
                }
                let t = k as f64 * DT_MS + (j + 1) as f64 * h;
                if armed && v0 < SPIKE_MV && s[0] >= SPIKE_MV {
                    spikes.push(t - h * (s[0] - SPIKE_MV) / (s[0] - v0).max(1e-12));
                    armed = false;
                }
                if s[0] < REARM_MV {
                    armed = true;
                }
                if let Some(f) = fine.as_deref_mut() {
                    f.push(s[0]);
                }
            }
        }
        spikes
    }
}

fn util_n(chip: &Chip, rng: &mut fastrand::Rng) -> f64 {
    if chip.cfg.ideal {
        0.0
    } else {
        util::truncated_normal(rng, 1.0, 4.0)
    }
}

// ---------------------------------------------------------------- protocol

fn steps(ms: f64) -> usize {
    (ms / DT_MS).round() as usize
}

fn step_current(amp: f64) -> Vec<f64> {
    let mut c = vec![0.0; steps(STEP_PRE_MS + STEP_MS)];
    for x in &mut c[steps(STEP_PRE_MS)..] {
        *x = amp;
    }
    c
}

fn fires(m: &SomaModel, s0: [f64; 5], amp: f64) -> bool {
    m.run(s0, &step_current(amp), None)
        .iter()
        .any(|&t| t >= STEP_PRE_MS)
}

fn rheobase(m: &SomaModel, s0: [f64; 5], guess: f64, iters: usize) -> f64 {
    let mut hi = guess;
    let mut n = 0;
    while !fires(m, s0, hi) && n < 6 {
        hi *= 1.5;
        n += 1;
    }
    let mut lo = 0.0;
    for _ in 0..iters {
        let mid = 0.5 * (lo + hi);
        if fires(m, s0, mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// Spike half-width (ms) of the first spike after `from_ms` in a fine
/// trace: half amplitude between the AP threshold (dV/dt >= 20 mV/ms) and
/// the peak.
fn half_width(f: &[f64], h: f64, from_ms: f64) -> Option<f64> {
    let start = ((from_ms / h) as usize).max(1);
    let i_thr = (start..f.len()).find(|&i| (f[i] - f[i - 1]) / h >= 20.0)?;
    let end = (i_thr + (5.0 / h) as usize).min(f.len());
    let (i_pk, pk) =
        f[i_thr..end]
            .iter()
            .enumerate()
            .fold((i_thr, f64::NEG_INFINITY), |a, (i, &x)| {
                if x > a.1 { (i + i_thr, x) } else { a }
            });
    let half = 0.5 * (f[i_thr - 1] + pk);
    let up = (i_thr..=i_pk).find(|&i| f[i] >= half)?;
    let down = (i_pk..f.len()).find(|&i| f[i] < half)?;
    let interp = |i: usize| -> f64 {
        let (a, b) = (f[i - 1], f[i]);
        (i - 1) as f64 + (half - a) / (b - a)
    };
    Some((interp(down) - interp(up)) * h)
}

fn ou(seed: u64, n: usize, mean: f64, sigma: f64, tau_ms: f64) -> Vec<f64> {
    let mut rng = fastrand::Rng::with_seed(seed);
    let a = (-DT_MS / tau_ms).exp();
    let mut x = 0.0;
    (0..n)
        .map(|_| {
            x = a * x + sigma * (1.0 - a * a).sqrt() * util::normal(&mut rng);
            mean + x
        })
        .collect()
}

/// Coincident spikes within the window, one-to-one, over the larger count.
pub fn coincidence(a: &[f64], b: &[f64], w: f64) -> f64 {
    let (mut i, mut j, mut hit) = (0, 0, 0usize);
    while i < a.len() && j < b.len() {
        if (a[i] - b[j]).abs() <= w {
            hit += 1;
            i += 1;
            j += 1;
        } else if a[i] < b[j] {
            i += 1;
        } else {
            j += 1;
        }
    }
    let n = a.len().max(b.len());
    if n == 0 { 1.0 } else { hit as f64 / n as f64 }
}

/// The protocol's measurements of one model (PROPOSED).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Profile {
    pub rheobase: f64,
    /// (multiple of the reference rheobase, rate Hz over the 1 s step).
    pub fi: Vec<(f64, f64)>,
    /// At twice the reference rheobase.
    pub latency_ms: f64,
    pub first_isi_ms: f64,
    pub adapt: f64,
    pub half_width_ms: Option<f64>,
    pub noise_spikes: Vec<f64>,
}

const FI_TRAIN: [f64; 3] = [1.25, 2.0, 3.0];
const FI_HELD: [f64; 4] = [1.5, 2.0, 2.5, 4.0];

fn profile(m: &SomaModel, unit: f64, split: Split, seed: u64) -> Profile {
    let s0 = m.rest();
    let mut pr = Profile {
        rheobase: rheobase(m, s0, unit.max(1e-3), 12),
        ..Default::default()
    };
    let mults: &[f64] = if split == Split::Train {
        &FI_TRAIN
    } else {
        &FI_HELD
    };
    for &x in mults {
        let fine_wanted = (x - 2.0).abs() < 1e-9;
        let mut fine = Vec::new();
        let sp: Vec<f64> = m
            .run(
                s0,
                &step_current(x * unit),
                fine_wanted.then_some(&mut fine),
            )
            .into_iter()
            .filter(|&t| t >= STEP_PRE_MS)
            .collect();
        pr.fi.push((x, sp.len() as f64 * 1000.0 / STEP_MS));
        if fine_wanted {
            pr.latency_ms = sp.first().map_or(STEP_MS, |t| t - STEP_PRE_MS);
            pr.first_isi_ms = if sp.len() >= 2 {
                sp[1] - sp[0]
            } else {
                STEP_MS
            };
            pr.adapt = if sp.len() >= 3 {
                (sp[1] - sp[0]) / (sp[sp.len() - 1] - sp[sp.len() - 2])
            } else {
                1.0
            };
            pr.half_width_ms = half_width(&fine, HH_H_MS, STEP_PRE_MS);
        }
    }
    let tag = if split == Split::Train {
        "soma/train/noise"
    } else {
        "soma/heldout/noise"
    };
    let cur = ou(
        util::mix(seed, util::tag(tag)),
        steps(3000.0),
        1.0 * unit,
        0.6 * unit,
        5.0,
    );
    pr.noise_spikes = m.run(s0, &cur, None);
    pr
}

/// Ratios to the PROPOSED limits and the two verdicts.
fn compare(c: &Profile, t: &Profile) -> Score {
    let fi =
        c.fi.iter()
            .zip(&t.fi)
            .map(|(a, b)| (a.1 - b.1).abs() / b.1.max(5.0))
            .fold(0.0, f64::max);
    let rheo = (c.rheobase - t.rheobase).abs() / t.rheobase.max(1e-12);
    let isi = (c.first_isi_ms - t.first_isi_ms).abs() / (1.0 + 0.05 * t.first_isi_ms);
    let lat = (c.latency_ms - t.latency_ms).abs() / (1.0 + 0.05 * t.latency_ms);
    let adapt = (c.adapt - t.adapt).abs();
    let width = match (c.half_width_ms, t.half_width_ms) {
        (Some(a), Some(b)) => (a - b).abs() / b.max(1e-9),
        (None, None) => 0.0,
        _ => f64::INFINITY,
    };
    let coin = coincidence(&t.noise_spikes, &c.noise_spikes, COINCIDENCE_MS);
    let ratios = vec![
        (
            "coincidence".to_string(),
            (1.0 - coin) / (1.0 - MIN_COINCIDENCE),
        ),
        ("fi".to_string(), fi / 0.05),
        ("rheobase".to_string(), rheo / 0.05),
        ("first-isi".to_string(), isi),
        ("latency".to_string(), lat),
        ("adaptation".to_string(), adapt / 0.05),
        ("half-width".to_string(), width / WIDTH_LIMIT),
    ];
    let worst = ratios.iter().map(|r| r.1).fold(0.0, f64::max);
    Score {
        worst: if worst.is_nan() { f64::INFINITY } else { worst },
        functional: coin >= MIN_COINCIDENCE && fi <= 0.10,
        biological: ratios[1..].iter().all(|r| r.1 <= 1.0),
        ratios,
        saturation: 0.0,
        cross: None,
    }
}

// ---------------------------------------------------------------- harness

pub(crate) struct SomaH {
    p: HhParams,
    fit: [ThermoGate; 4],
    unit: f64,
    ref_train: Profile,
    ref_held: Profile,
    tau: (f64, f64),
    seed: u64,
}

impl SomaH {
    pub(crate) fn new(_dev: &SubthresholdModel, seed: u64) -> Result<Self> {
        let p = HhParams::pospischil_rs();
        let fit = [0, 1, 2, 3].map(|g| fit_gate(&p, g));
        let r = SomaModel::reference(&p);
        let unit = rheobase(&r, r.rest(), 1.0, 16);
        let ref_train = profile(&r, unit, Split::Train, seed);
        let ref_held = profile(&r, unit, Split::HeldOut, seed);
        let (mut lo, mut hi) = (p.c_m / p.g_leak, p.c_m / p.g_leak);
        for v in grid() {
            for g in 0..4 {
                let t = 1.0 / hh_gate(&p, g, v).1;
                lo = lo.min(t);
                hi = hi.max(t);
            }
        }
        Ok(Self {
            p,
            fit,
            unit,
            ref_train,
            ref_held,
            tau: (lo, hi),
            seed,
        })
    }
}

impl Harness for SomaH {
    fn kernel(&self) -> SubKernel {
        SubKernel::Soma
    }

    fn reference(&self) -> String {
        format!(
            "{} ({}): C {} uF/cm2, gL {}, EL {}, gNa {}, ENa {}, gKd {}, EK {}, gM {}, tau_max {} ms, VT {}; RK4 at {} ms, current held per {} ms step; rheobase {:.4} uA/cm2",
            self.p.name,
            self.p.source,
            self.p.c_m,
            self.p.g_leak,
            self.p.e_leak,
            self.p.g_na,
            self.p.e_na,
            self.p.g_kd,
            self.p.e_k,
            self.p.g_m,
            self.p.tau_max,
            self.p.v_t,
            HH_H_MS,
            DT_MS,
            self.unit
        )
    }

    fn classes(&self) -> Vec<Class> {
        let mk = |name: &str, d: &str, cal: bool| Class {
            name: name.into(),
            description: d.into(),
            target: "hodgkin-huxley".into(),
            calibrated: cal,
            realtime: false,
            bits: None,
            peds: vec![0.0],
            heads: vec![1.5],
            xmax: vec![0.15, 0.3, 0.5],
        };
        vec![
            mk(
                "thermo/open",
                "thermodynamic gates (differential pair + two exponentials), translinear m^3 h and n^4, wide-range OTA driving forces; FG-programmed",
                false,
            ),
            mk("thermo/cal", "as above, calibrated per chip", true),
        ]
    }

    fn taus_ms(&self) -> (f64, f64) {
        self.tau
    }

    fn dpis(&self, dev: &SubthresholdModel, k: &Knobs) -> Vec<DpiDesign> {
        // Gate sections and the membrane, for current range and power.
        [self.tau.0, 1.0, self.p.c_m / self.p.g_leak, self.tau.1]
            .into_iter()
            .map(|t| DpiDesign {
                tau_ms: t,
                k: 1.0,
                ped: 2.0,
                c_f: k.c_f,
                scale: k.scale,
                i_th_a: dev.i_min_a * 10.0,
                external: k.external,
                in_fs: 1.0 - (-1.0 / t).exp(),
            })
            .collect()
    }

    fn elements(&self, _: &Class) -> SubthresholdElements {
        let mut e = SubthresholdElements::default();
        for (p, n) in [
            (P::DiffPairSigmoid, 4),
            (P::Dpi, 4),
            (P::CurrentMirror, 8),
            (P::WideRangeOta, 4),
            (P::TranslinearMultiplier, 2),
            (P::Capacitor, 1),
        ] {
            e += p.elements() * n;
        }
        e
    }

    fn io(&self, _: &Class) -> Io {
        Io {
            analog_in: 1,
            digital_in: 0,
            reads: 0,
        }
    }

    fn eval(
        &self,
        dev: &SubthresholdModel,
        k: &Knobs,
        _c: &Class,
        cfg: ChipConfig,
        split: Split,
    ) -> Result<Score> {
        let chip = Chip::new(dev, cfg);
        let lv = f64::from((1u32 << dev.signal_dac_bits) - 1).max(dev.pwm_levels(1e-3 / k.scale));
        let m = SomaModel::circuit(
            &self.p,
            &self.fit,
            &chip,
            k,
            6.0 * self.unit * k.headroom,
            lv,
        );
        let t = if split == Split::Train {
            &self.ref_train
        } else {
            &self.ref_held
        };
        Ok(compare(&profile(&m, self.unit, split, self.seed), t))
    }
}

/// The fit floor: the thermodynamic gates with linear driving forces and
/// no device error, against the reference on the held-out protocol.
pub(crate) fn notes(dev: &SubthresholdModel, seed: u64) -> Result<Vec<String>> {
    let h = SomaH::new(dev, seed)?;
    let mut out = Vec::new();
    for (g, name) in ["m", "h", "n", "p (M current)"].iter().enumerate() {
        let (a, b) = fit_error(&h.p, g, &h.fit[g]);
        out.push(format!(
            "Gate {name}: Boltzmann V1/2 {:.2} mV, slope {:.4}/mV; max steady-state error {:.4}, max |ln tau| error {:.3} over -90..40 mV.",
            h.fit[g].v_half, h.fit[g].slope, a, b
        ));
    }
    let chip = Chip::new(dev, ChipConfig::ideal());
    let k = Knobs {
        ped: 0.0,
        headroom: 1.5,
        x_max: 0.0,
        c_f: 1e-12,
        external: false,
        scale: 1.0,
        readout_bits: None,
    };
    let m = SomaModel::circuit(&h.p, &h.fit, &chip, &k, 0.0, 0.0);
    let s = compare(&profile(&m, h.unit, Split::HeldOut, seed), &h.ref_held);
    out.push(format!(
        "Fit floor (thermodynamic gates, linear driving forces, ideal chip) against Hodgkin-Huxley, held-out protocol: functional {}, biological {}, worst ratio {:.2} ({}).",
        if s.functional { "pass" } else { "fail" },
        if s.biological { "pass" } else { "fail" },
        s.worst,
        s.ratios
            .iter()
            .map(|(n, x)| format!("{n} {x:.2}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push(format!(
        "Reference profile (held-out): rheobase {:.4} uA/cm2, F-I {}, latency {:.1} ms, first ISI {:.1} ms, adaptation {:.3}, half-width {} ms, {} spikes on 3 s of noise.",
        h.ref_held.rheobase,
        h.ref_held
            .fi
            .iter()
            .map(|(x, r)| format!("{x}x {r:.0} Hz"))
            .collect::<Vec<_>>()
            .join(", "),
        h.ref_held.latency_ms,
        h.ref_held.first_isi_ms,
        h.ref_held.adapt,
        h.ref_held
            .half_width_ms
            .map_or("n/a".into(), |w| format!("{w:.3}")),
        h.ref_held.noise_spikes.len()
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m_gate_is_exact_and_fits_are_close() {
        let p = HhParams::pospischil_rs();
        let fp = fit_gate(&p, 3);
        let (a, b) = fit_error(&p, 3, &fp);
        assert!(a < 1e-12 && b < 1e-9);
        let fm = fit_gate(&p, 0);
        let (a, _) = fit_error(&p, 0, &fm);
        assert!(a < 0.05, "m_inf fit {a}");
    }

    #[test]
    fn reference_spikes_and_coincides_with_itself() {
        let p = HhParams::pospischil_rs();
        let r = SomaModel::reference(&p);
        let s0 = r.rest();
        let sp = r.run(s0, &step_current(10.0), None);
        assert!(sp.len() > 3);
        assert_eq!(coincidence(&sp, &sp, 2.0), 1.0);
    }
}
