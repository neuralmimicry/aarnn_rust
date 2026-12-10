// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Behavioural simulator for subthreshold floating-gate circuits (AMES).
//!
//! Each primitive of [`crate::circuit_ir::SubthresholdPrimitive`] is
//! simulated in continuous time with the device instance's own errors:
//! floating-gate programming error, capacitor and kappa spread,
//! differential-pair offsets, translinear gain error, junction leakage,
//! log-domain shot noise and slow gain wander, and temperature (thermal
//! voltage, absolute bias drift, the FG-mirror ratio law), with no, global
//! (FG bootstrap reference) or full (temperature-indexed re-targeting)
//! compensation. Every draw comes from a stream keyed by the instance seed
//! and the element's name, so results do not depend on evaluation order.
//!
//! Time is biological milliseconds throughout: a circuit accelerated `s`
//! times runs `s` times faster in hardware, which changes its bias currents
//! (and so leakage, programming accuracy and power), not its trajectory in
//! biological time.

use serde::{Deserialize, Serialize};

use crate::fpaa_subthreshold::SubthresholdModel;
use crate::util;

/// Smallest DPI state (I_out / I_th): the floor of a weak-inversion current.
pub const Z_FLOOR: f64 = 1.0e-4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TempComp {
    /// Biases from DAC voltages or fixed FG charge.
    None,
    /// Biases from an FG bootstrap (PTAT) reference through FG mirrors.
    Global,
    /// Temperature-indexed re-targeting of every bias and PTAT input
    /// scaling of the sigmoid inputs.
    Full,
}

impl TempComp {
    pub fn label(self) -> &'static str {
        match self {
            TempComp::None => "none",
            TempComp::Global => "global",
            TempComp::Full => "full",
        }
    }
}

/// One device instance at one operating temperature.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ChipConfig {
    pub seed: u64,
    /// Temperature above the programming (calibration) temperature (K).
    pub delta_k: f64,
    pub comp: TempComp,
    /// Kernel-level calibration of each time constant, gain, slope and
    /// offset after programming.
    pub calibrated: bool,
    pub noise: bool,
    /// No mismatch, noise or temperature: the design itself.
    pub ideal: bool,
}

impl ChipConfig {
    pub fn ideal() -> Self {
        Self {
            seed: 0,
            delta_k: 0.0,
            comp: TempComp::Global,
            calibrated: false,
            noise: false,
            ideal: true,
        }
    }
}

pub struct Chip<'a> {
    pub dev: &'a SubthresholdModel,
    pub cfg: ChipConfig,
    c_global: f64,
    kappa_global: f64,
}

impl<'a> Chip<'a> {
    pub fn new(dev: &'a SubthresholdModel, cfg: ChipConfig) -> Self {
        let mut rng = Self::stream(cfg.seed, "chip/global");
        let (c_global, kappa_global) = if cfg.ideal {
            (1.0, 1.0)
        } else {
            (
                1.0 + util::truncated_normal(&mut rng, dev.cap_abs_sigma, 3.0 * dev.cap_abs_sigma),
                1.0 + util::truncated_normal(
                    &mut rng,
                    dev.kappa_sigma_global,
                    3.0 * dev.kappa_sigma_global,
                ),
            )
        };
        Self {
            dev,
            cfg,
            c_global,
            kappa_global,
        }
    }

    fn stream(seed: u64, name: &str) -> fastrand::Rng {
        fastrand::Rng::with_seed(util::mix(seed, util::tag(name)))
    }

    /// The element's own random stream.
    pub fn rng(&self, name: &str) -> fastrand::Rng {
        Self::stream(self.cfg.seed, name)
    }

    pub fn n(&self, rng: &mut fastrand::Rng) -> f64 {
        if self.cfg.ideal {
            0.0
        } else {
            util::truncated_normal(rng, 1.0, 4.0)
        }
    }

    fn t(&self) -> f64 {
        self.dev.t0_k + self.cfg.delta_k
    }

    /// Thermal voltage relative to the programming temperature, as the
    /// circuits see it (1 under full compensation: PTAT input scaling and
    /// re-targeted biases).
    pub fn ut_eff(&self) -> f64 {
        if self.cfg.ideal || self.cfg.comp == TempComp::Full {
            1.0
        } else {
            self.t() / self.dev.t0_k
        }
    }

    fn residual(&self, rng: &mut fastrand::Rng) -> f64 {
        if self.cfg.ideal || self.cfg.delta_k == 0.0 {
            return 1.0;
        }
        1.0 + self.dev.full_comp_sigma * self.cfg.delta_k.abs() / 10.0 * self.n(rng)
    }

    /// Drift of a rate set by a current on a capacitor (kappa I / (C U_T))
    /// at the reference current: the measured filter drift.
    pub fn rate_drift(&self) -> f64 {
        if self.cfg.ideal || self.cfg.delta_k == 0.0 {
            return 1.0;
        }
        match self.cfg.comp {
            TempComp::None => (self.dev.fc_drift_none_per_k * self.cfg.delta_k).exp(),
            TempComp::Global => (self.dev.fc_drift_global_per_k * self.cfg.delta_k).exp(),
            TempComp::Full => 1.0,
        }
    }

    /// Absolute temperature factor of a programmed current `i_a`.
    pub fn temp_abs(&self, i_a: f64, rng: &mut fastrand::Rng) -> f64 {
        if self.cfg.ideal || self.cfg.delta_k == 0.0 {
            return 1.0;
        }
        let d = self.dev;
        let dk = self.cfg.delta_k;
        let law = (i_a / d.i_ref_a).max(1e-12).powf(d.t0_k / self.t() - 1.0);
        match self.cfg.comp {
            TempComp::None => ((d.fc_drift_none_per_k + 1.0 / d.t0_k) * dk).exp() * law,
            TempComp::Global => ((d.fc_drift_global_per_k + 1.0 / d.t0_k) * dk).exp() * law,
            TempComp::Full => self.residual(rng),
        }
    }

    /// Temperature factor of a programmed ratio `i_a / j_a` (FG mirror law
    /// R^(T0/T)).
    pub fn temp_ratio(&self, i_a: f64, j_a: f64, rng: &mut fastrand::Rng) -> f64 {
        if self.cfg.ideal || self.cfg.delta_k == 0.0 {
            return 1.0;
        }
        match self.cfg.comp {
            TempComp::Full => self.residual(rng),
            _ => (i_a / j_a).max(1e-12).powf(self.dev.t0_k / self.t() - 1.0),
        }
    }

    /// Programming error of one FG current source (realised / target at
    /// the programming temperature).
    pub fn prog(&self, rng: &mut fastrand::Rng, i_a: f64) -> f64 {
        1.0 + self.dev.prog_sigma_at(i_a) * self.n(rng)
    }

    /// Residual of a kernel-level calibration.
    pub fn cal(&self, rng: &mut fastrand::Rng) -> f64 {
        1.0 + self.dev.cal_sigma * self.n(rng)
    }

    /// A programmed gain (current ratio `i_a / j_a`), open or calibrated,
    /// at the operating temperature.
    pub fn ratio(&self, name: &str, i_a: f64, j_a: f64) -> f64 {
        let mut rng = self.rng(name);
        let m = self.prog(&mut rng, i_a) / self.prog(&mut rng, j_a);
        let c = self.cal(&mut rng);
        let t = self.temp_ratio(i_a, j_a, &mut rng);
        (if self.cfg.calibrated { c } else { m }) * t
    }

    pub fn cap(&self, rng: &mut fastrand::Rng) -> f64 {
        self.c_global * (1.0 + self.dev.cap_local_sigma * self.n(rng))
    }

    pub fn kappa(&self, rng: &mut fastrand::Rng) -> f64 {
        self.kappa_global * (1.0 + self.dev.kappa_sigma_local * self.n(rng))
    }

    /// Leakage at a capacitor node at the operating temperature (A).
    pub fn leak_a(&self, rng: &mut fastrand::Rng, pad: bool) -> (f64, f64) {
        if self.cfg.ideal {
            return (0.0, 0.0);
        }
        let base = if pad {
            self.dev.pad_leak_a
        } else {
            self.dev.leak_a
        };
        let at0 = base * (self.dev.leak_sigma_ln * self.n(rng)).exp();
        (
            at0 * 2f64.powf(self.cfg.delta_k / self.dev.leak_doubling_k),
            at0,
        )
    }
}

// ---------------------------------------------------------------- DPI

/// Advance the DPI state `z = I_out / I_th` by `x = dt / tau` at input
/// `s = (I_in + I_ped) / I_tau - 1` (constant over the interval), exactly:
/// `tau dz/dt = z (s - z) / (1 + z)` is separable,
/// `(1/s) ln z - ((1 + s)/s) ln |s - z| = t / tau + c`.
pub fn dpi_advance(z0: f64, s: f64, x: f64) -> f64 {
    let z0 = z0.max(Z_FLOOR);
    if x.is_nan() || x <= 0.0 || !s.is_finite() {
        return z0;
    }
    let w0 = z0.ln();
    if s.abs() < 1e-9 {
        // tau dz/dt = -z^2 / (1 + z): -1/z + ln z decreases by x.
        let target = -1.0 / z0 + w0 - x;
        let (mut lo, mut hi) = (Z_FLOOR.ln(), w0);
        let h = |w: f64| -(-w).exp() + w - target;
        if h(lo) >= 0.0 {
            return Z_FLOOR;
        }
        let mut w = w0;
        for _ in 0..80 {
            let g = h(w);
            if g.abs() < 1e-13 {
                break;
            }
            if g > 0.0 {
                hi = w;
            } else {
                lo = w;
            }
            let step = w - g / ((-w).exp() + 1.0);
            w = if step > lo && step < hi {
                step
            } else {
                0.5 * (lo + hi)
            };
        }
        return w.exp().max(Z_FLOOR);
    }
    if (z0 - s).abs() < 1e-12 * s.abs().max(1.0) {
        return z0;
    }
    let d0 = (s - z0).abs().ln();
    let g = |w: f64| (w - w0) / s - (1.0 + s) / s * ((s - w.exp()).abs().ln() - d0) - x;
    // The flow never crosses the equilibrium z = s.
    let (mut lo, mut hi) = if s > 0.0 && z0 < s {
        (w0, s.ln())
    } else if s > 0.0 {
        (s.ln(), w0)
    } else {
        (Z_FLOOR.ln() - 30.0, w0)
    };
    let increasing = s > 0.0 && z0 < s;
    // Start from the linearised solution.
    let zl = s + (z0 - s) * (-x * z0 / (1.0 + z0)).exp();
    let mut w = if zl > 0.0 && zl.ln() > lo && zl.ln() < hi {
        zl.ln()
    } else {
        0.5 * (lo + hi)
    };
    for _ in 0..200 {
        let gw = g(w);
        if !gw.is_finite() {
            w = 0.5 * (lo + hi);
            continue;
        }
        if gw.abs() < 1e-12 || (hi - lo) < 1e-14 {
            break;
        }
        // g increases with w when z < s.
        if (gw > 0.0) == increasing {
            hi = w;
        } else {
            lo = w;
        }
        let z = w.exp();
        let dg = (1.0 + z) / (s - z);
        let step = w - gw / dg;
        w = if dg.is_finite() && step > lo && step < hi {
            step
        } else {
            0.5 * (lo + hi)
        };
    }
    w.exp().max(Z_FLOOR)
}

/// A DPI section as designed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DpiDesign {
    /// Target (small-signal) time constant, biological ms.
    pub tau_ms: f64,
    /// State units (z) per engine unit.
    pub k: f64,
    /// Pedestal p = I_ped / I_tau (0: the classic DPI, at rest near zero).
    pub ped: f64,
    pub c_f: f64,
    /// Acceleration: hardware time = biological time / scale.
    pub scale: f64,
    pub i_th_a: f64,
    /// Capacitor off chip (pad leakage).
    pub external: bool,
    /// Largest input (engine units per step) the source is sized for.
    pub in_fs: f64,
}

impl DpiDesign {
    pub fn z0(&self) -> f64 {
        (self.ped - 1.0).max(0.0)
    }

    /// The core tau that gives the target small-signal tau at the pedestal.
    pub fn tau_core_ms(&self) -> f64 {
        let z0 = self.z0();
        if z0 > 0.0 {
            self.tau_ms * z0 / (1.0 + z0)
        } else {
            self.tau_ms
        }
    }

    pub fn i_tau_a(&self, dev: &SubthresholdModel) -> f64 {
        dev.i_for_tau(self.c_f, self.tau_core_ms() * 1e-3 / self.scale)
    }

    /// Bias currents: I_tau, pedestal, I_th and the input full scale (A).
    pub fn currents(&self, dev: &SubthresholdModel, dt_ms: f64) -> [f64; 4] {
        let it = self.i_tau_a(dev);
        let d = (-dt_ms / self.tau_ms).exp();
        [
            it,
            it * self.ped,
            self.i_th_a,
            it * self.k * self.in_fs / (1.0 - d),
        ]
    }
}

/// A DPI instance.
#[derive(Debug, Clone)]
pub struct Dpi {
    pub d: DpiDesign,
    /// Realised core tau over the target core tau (with leakage).
    tau_ratio: f64,
    g_in: f64,
    g_ped: f64,
    g_out: f64,
    leak: f64,
    sigma: f64,
    alpha: f64,
    pub z: f64,
    z_rest: f64,
    rng: fastrand::Rng,
    /// Width of a spike pulse (biological ms).
    pulse_ms: f64,
    /// Clamp of the state in engine units (realised), if any.
    clamp: Option<(f64, f64)>,
}

impl Dpi {
    pub fn new(chip: &Chip, name: &str, d: DpiDesign, dt_ms: f64) -> Self {
        let dev = chip.dev;
        let mut rng = chip.rng(&format!("dpi/{name}"));
        let [it, ip, ith, ifs] = d.currents(dev, dt_ms);
        let c = chip.cap(&mut rng);
        let kap = chip.kappa(&mut rng);
        let p_tau = chip.prog(&mut rng, it);
        let p_in = chip.prog(&mut rng, ifs);
        let p_ped = chip.prog(&mut rng, ip.max(it));
        let p_th = chip.prog(&mut rng, ith);
        let c_tau = chip.cal(&mut rng);
        let c_in = chip.cal(&mut rng);
        let c_out = chip.cal(&mut rng);
        let t_tau = chip.temp_abs(it, &mut rng);
        let t_in = chip.temp_ratio(ifs, it, &mut rng);
        let t_ped = chip.temp_ratio(ip.max(it), it, &mut rng);
        let t_out = chip.temp_ratio(ith, dev.i_ref_a, &mut rng);
        let (leak_t, leak_0) = chip.leak_a(&mut rng, d.external);
        let flick = 1.0 + dev.flicker_sigma * chip.n(&mut rng);
        let ut = chip.ut_eff();
        let cal = chip.cfg.calibrated;
        let tau_ratio = if cal {
            c_tau * ut / t_tau
        } else {
            c * ut / (kap * p_tau * t_tau)
        };
        let it_real = it * if cal { 1.0 } else { p_tau } * t_tau;
        let leak = if cal {
            (leak_t - leak_0) / it_real
        } else {
            leak_t / it_real
        };
        let g_in = if cal { c_in } else { p_in / p_tau } * t_in;
        let g_ped = if cal { c_in } else { p_ped / p_tau } * t_ped;
        let g_out =
            if cal { c_out } else { p_th } * t_out * if chip.cfg.ideal { 1.0 } else { flick };
        let tau_d = d.tau_ms;
        let dd = (-dt_ms / tau_d).exp();
        let sigma = if chip.cfg.noise && !chip.cfg.ideal {
            dev.sigma_ln(d.c_f)
        } else {
            0.0
        };
        let mut x = Self {
            d,
            tau_ratio,
            g_in,
            g_ped,
            g_out,
            leak,
            sigma,
            alpha: d.k / (1.0 - dd),
            z: 0.0,
            z_rest: 0.0,
            rng,
            pulse_ms: (0.02 * dt_ms).min(0.05 * tau_d),
            clamp: None,
        };
        x.z_rest = x.s_of(0.0).max(Z_FLOOR);
        if d.ped <= 1.0 {
            x.z_rest = Z_FLOOR;
        }
        x.z = x.z_rest;
        x
    }

    /// Draw the noise of this run from its own stream (one per stimulus).
    pub fn with_noise_stream(mut self, chip: &Chip, run: &str) -> Self {
        self.rng = chip.rng(&format!("noise/{run}"));
        self
    }

    /// Hold the state between `lo` and `hi` engine units (a limiter on the
    /// capacitor node; `name` keys its level errors).
    pub fn with_clamp(mut self, chip: &Chip, name: &str, lo: f64, hi: f64) -> Self {
        let mut rng = chip.rng(&format!("clamp/{name}"));
        let span = (hi - lo).abs().max(1e-9);
        let e = |rng: &mut fastrand::Rng| {
            if chip.cfg.calibrated {
                chip.dev.cal_sigma * chip.n(rng)
            } else {
                chip.dev.prog_sigma * chip.n(rng)
            }
        };
        let lo_r = lo + e(&mut rng) * span;
        let hi_r = hi + e(&mut rng) * span;
        self.clamp = Some((lo_r, hi_r));
        self
    }

    fn s_of(&self, u: f64) -> f64 {
        (self.g_in * u + self.g_ped * self.d.ped) / (1.0 + self.leak) - 1.0
    }

    fn tau_core(&self) -> f64 {
        self.d.tau_core_ms() * self.tau_ratio / (1.0 + self.leak)
    }

    fn apply_clamp(&mut self) {
        if let Some((lo, hi)) = self.clamp {
            let zl = self.z_rest + self.d.k * lo / self.g_out;
            let zh = self.z_rest + self.d.k * hi / self.g_out;
            self.z = self.z.clamp(zl.max(Z_FLOOR), zh.max(Z_FLOOR));
        }
    }

    /// Advance over `dt_ms` with a deposit of `dep` engine units per step
    /// held over it (zero-order hold, matched to the engine's
    /// `x = d x + dep` at the step boundaries).
    pub fn step(&mut self, dep: f64, dt_ms: f64) {
        let s = self.s_of(self.alpha * dep);
        self.z = dpi_advance(self.z, s, dt_ms / self.tau_core());
        if self.sigma > 0.0 {
            let z = self.z.max(Z_FLOOR);
            let tau_eff = self.tau_core() * (1.0 + z) / z;
            let a = (-2.0 * dt_ms / tau_eff).exp();
            self.z *= (self.sigma * (1.0 - a).sqrt() * util::normal(&mut self.rng)).exp();
        }
        self.apply_clamp();
    }

    /// A charge packet of `dx` engine units at the operating point (a short
    /// current pulse; `gain` is the pulse source's realised amplitude).
    pub fn pulse(&mut self, dx: f64, gain: f64) {
        if dx <= 0.0 {
            return;
        }
        let w = self.pulse_ms;
        let u = self.d.k * dx * self.d.tau_ms / w * gain;
        let s = (self.g_in * u + self.g_ped * self.d.ped) / (1.0 + self.leak) - 1.0;
        self.z = dpi_advance(self.z, s, w / self.tau_core());
        self.apply_clamp();
    }

    /// The host's (or the next stage's) view of the state, engine units.
    pub fn x(&self) -> f64 {
        self.g_out * (self.z - self.z_rest) / self.d.k
    }

    /// Output current (A).
    pub fn i_out_a(&self) -> f64 {
        self.d.i_th_a * self.z
    }
}

// ---------------------------------------------------------------- others

/// A differential-pair sigmoid `1 / (1 + exp(-slope (v - v_half)))`, v in
/// biological units; `slope_v` is the slope in circuit 1/V of the design
/// (kappa / U_T times any input attenuation), which sets how far an input
/// offset moves the curve.
#[derive(Debug, Clone, Copy)]
pub struct DiffPair {
    pub slope: f64,
    pub v_half: f64,
    pub tail: f64,
}

impl DiffPair {
    pub fn new(chip: &Chip, name: &str, slope: f64, v_half: f64, tail_a: f64) -> Self {
        let dev = chip.dev;
        let mut rng = chip.rng(&format!("dp/{name}"));
        let kap = chip.kappa(&mut rng);
        let att = 1.0 + dev.cap_local_sigma * chip.n(&mut rng);
        let off_v = if chip.cfg.calibrated {
            dev.offset_cal_sigma_v
        } else {
            dev.offset_trim_sigma_v
        } * chip.n(&mut rng);
        let c_slope = chip.cal(&mut rng);
        let p_tail = chip.prog(&mut rng, tail_a);
        let c_tail = chip.cal(&mut rng);
        let t_tail = chip.temp_ratio(tail_a, tail_a * 1.0001, &mut rng);
        // Circuit volts per biological unit.
        let v_scale = slope * dev.ut(0.0) / dev.kappa;
        let g_slope = if chip.cfg.calibrated {
            c_slope
        } else {
            kap * att
        } / chip.ut_eff();
        Self {
            slope: slope * g_slope,
            v_half: v_half + off_v / v_scale,
            tail: if chip.cfg.calibrated { c_tail } else { p_tail } * t_tail,
        }
    }

    pub fn frac(&self, v: f64) -> f64 {
        self.tail / (1.0 + (-(self.slope * (v - self.v_half)).clamp(-60.0, 60.0)).exp())
    }
}

/// A gain stage: current mirror, translinear loop or pulse source.
#[derive(Debug, Clone, Copy)]
pub struct Gain(pub f64);

impl Gain {
    /// FG current mirror of ratio `ratio` at input current `i_a`.
    pub fn mirror(chip: &Chip, name: &str, i_a: f64, ratio: f64) -> Self {
        Gain(chip.ratio(&format!("mirror/{name}"), i_a * ratio, i_a))
    }

    /// Translinear loop (product or normaliser) at unit current `i_a`.
    pub fn translinear(chip: &Chip, name: &str, i_a: f64) -> Self {
        let dev = chip.dev;
        let mut rng = chip.rng(&format!("tl/{name}"));
        let m = 1.0 + dev.translinear_sigma * chip.n(&mut rng);
        let c = chip.cal(&mut rng);
        let t = chip.temp_ratio(i_a, dev.i_ref_a, &mut rng);
        Gain(if chip.cfg.calibrated { c } else { m } * t)
    }

    /// A pulse source programmed to `i_a` (amplitude; the width is digital).
    pub fn pulse(chip: &Chip, name: &str, i_a: f64, i_tau_a: f64) -> Self {
        Gain(chip.ratio(&format!("pulse/{name}"), i_a, i_tau_a))
    }
}

/// An FG-programmed level in engine units (a threshold current or
/// reference): realised as `x (1 + e)` plus an offset of `off_frac` of
/// `span`.
pub fn level(chip: &Chip, name: &str, x: f64, i_a: f64) -> f64 {
    let mut rng = chip.rng(&format!("level/{name}"));
    let e = if chip.cfg.calibrated {
        chip.cal(&mut rng)
    } else {
        chip.prog(&mut rng, i_a)
    };
    x * e * chip.temp_ratio(i_a, chip.dev.i_ref_a, &mut rng)
}

/// A wide-linear-range FG-OTA: `g vl tanh((x + off) / vl)` with x in
/// biological units and `vl` the design's linear range in the same units.
#[derive(Debug, Clone, Copy)]
pub struct Ota {
    pub g: f64,
    pub vl: f64,
    pub off: f64,
}

impl Ota {
    /// `vl` the linear range in biological units; the circuit range is
    /// `range_v` volts (an attenuated FG input).
    pub fn new(chip: &Chip, name: &str, vl: f64, range_v: f64, bias_a: f64) -> Self {
        let dev = chip.dev;
        let mut rng = chip.rng(&format!("ota/{name}"));
        let kap = chip.kappa(&mut rng);
        let att = 1.0 + dev.cap_local_sigma * chip.n(&mut rng);
        let off_v = if chip.cfg.calibrated {
            dev.offset_cal_sigma_v
        } else {
            dev.offset_trim_sigma_v
        } * chip.n(&mut rng);
        let p = chip.prog(&mut rng, bias_a);
        let c_g = chip.cal(&mut rng);
        let c_v = chip.cal(&mut rng);
        let t = chip.temp_ratio(bias_a, dev.i_ref_a, &mut rng);
        let vl_r = if chip.cfg.calibrated {
            vl * c_v
        } else {
            vl * att / kap
        } * chip.ut_eff();
        Self {
            g: if chip.cfg.calibrated { c_g } else { p } * t,
            vl: vl_r,
            off: off_v * vl / range_v,
        }
    }

    pub fn out(&self, x: f64) -> f64 {
        self.g * self.vl * ((x + self.off) / self.vl).tanh()
    }
}

/// Quantise `x` to `levels` steps over [lo, hi]; returns the value and
/// whether it was clipped.
pub fn quantise(x: f64, lo: f64, hi: f64, levels: f64) -> (f64, bool) {
    let span = (hi - lo).max(1e-30);
    let clipped = x < lo || x > hi;
    let c = x.clamp(lo, hi);
    if levels < 1.0 {
        return (c, clipped);
    }
    let q = ((c - lo) / span * levels).round() / levels;
    (lo + q * span, clipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn euler(z0: f64, s: f64, x: f64) -> f64 {
        let n = 200_000;
        let h = x / n as f64;
        let mut z = z0;
        for _ in 0..n {
            z += h * z * (s - z) / (1.0 + z);
        }
        z
    }

    #[test]
    fn dpi_exact_solution_matches_integration() {
        for &(z0, s, x) in &[
            (0.5, 3.0, 0.4),
            (50.0, 120.0, 0.05),
            (120.0, 99.0, 0.3),
            (2.0, -0.5, 0.7),
            (1.0, 0.0, 0.5),
            (1e-3, 400.0, 0.2),
        ] {
            let a = dpi_advance(z0, s, x);
            let b = euler(z0, s, x);
            assert!(
                (a - b).abs() <= 1e-3 * b.abs().max(1e-3),
                "{z0} {s} {x}: {a} vs {b}"
            );
        }
    }

    #[test]
    fn ideal_pedestal_dpi_tracks_the_engine_filter() {
        let dev = SubthresholdModel::default();
        let chip = Chip::new(&dev, ChipConfig::ideal());
        let d = DpiDesign {
            tau_ms: 20.0,
            k: 100.0,
            ped: 1000.0,
            c_f: 1e-12,
            scale: 10.0,
            i_th_a: 100e-12,
            external: false,
            in_fs: 1.0,
        };
        let mut p = Dpi::new(&chip, "t", d, 1.0);
        let dd = (-1.0f64 / 20.0).exp();
        let mut x = 0.0;
        let mut worst: f64 = 0.0;
        for k in 0..300 {
            let dep = if k % 37 == 0 { 0.5 } else { 0.0 };
            x = x * dd + dep;
            p.step(dep, 1.0);
            worst = worst.max((p.x() - x).abs());
        }
        // The residual (1 + 1/z) nonlinearity at z ~ 1000: well under 1 %.
        assert!(worst < 5e-3, "{worst}");
    }
}
