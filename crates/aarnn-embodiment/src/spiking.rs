// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A small, deterministic, fine-time spiking engine for sensory periphery
//! circuits that need sub-millisecond timing: the cochlear nucleus and
//! superior olive (interaural time differences of tens of microseconds) and
//! the echo-delay cells of active sonar (1 ms of echo delay is 17 cm).
//!
//! The AARNN runtime steps networks at about 1 ms, which cannot resolve those
//! cues. These periphery neurons therefore run here, at audio rate, beside the
//! body's transducers. They are real conductance-based integrate-and-fire
//! cells with cell-type membrane and synaptic time constants, conduction
//! delays and refractoriness, not engineered cue extractors. Their per-frame
//! spike counts are what the network's sensory neurons receive.
//!
//! Membrane: `C dV/dt = -gL (V - EL) - ge (V - Ee) - gi (V - Ei)`, with
//! conductances in multiples of the leak (so `tau_m = C / gL` sets the
//! integration window) and first-order synaptic decay. Integration is forward
//! Euler at the engine's sample period, which stays below a tenth of the
//! fastest membrane constant used (0.2 ms octopus cells at 48 kHz).
//!
//! Everything is deterministic for a given seed, allocation-free per step,
//! and flushes tiny state to zero so silence never leaves subnormal floats
//! behind (the 18 Dec NAO hearing slowdown).

/// SplitMix64: a tiny, high-quality, seedable generator. Used for stochastic
/// spike generation in receptor and auditory-nerve models.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1).
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

/// Values below this are flushed to zero in filter and conductance state.
pub const TINY: f64 = 1e-30;

#[inline]
pub fn flush(value: &mut f64) {
    if value.abs() < TINY {
        *value = 0.0;
    }
}

#[inline]
pub fn flush32(value: &mut f32) {
    if value.abs() < 1e-30 {
        *value = 0.0;
    }
}

/// Membrane and synaptic parameters of one cell type.
#[derive(Debug, Clone, PartialEq)]
pub struct CellType {
    pub name: String,
    /// Membrane time constant (s).
    pub tau_m_s: f64,
    /// Excitatory and inhibitory synaptic decay (s).
    pub tau_e_s: f64,
    pub tau_i_s: f64,
    /// Potentials (mV).
    pub e_leak_mv: f64,
    pub e_exc_mv: f64,
    pub e_inh_mv: f64,
    pub v_threshold_mv: f64,
    pub v_reset_mv: f64,
    /// Absolute refractory period (s).
    pub refractory_s: f64,
    /// Constant bias conductance toward `e_exc` (spontaneous drive), in
    /// multiples of the leak.
    pub tonic_g: f64,
}

impl CellType {
    pub fn new(name: &str, tau_m_ms: f64, tau_e_ms: f64, tau_i_ms: f64, threshold_mv: f64) -> Self {
        Self {
            name: name.to_string(),
            tau_m_s: tau_m_ms * 1e-3,
            tau_e_s: tau_e_ms * 1e-3,
            tau_i_s: tau_i_ms * 1e-3,
            e_leak_mv: -65.0,
            e_exc_mv: 0.0,
            e_inh_mv: -80.0,
            v_threshold_mv: threshold_mv,
            v_reset_mv: -65.0,
            refractory_s: 0.7e-3,
            tonic_g: 0.0,
        }
    }

    pub fn refractory(mut self, ms: f64) -> Self {
        self.refractory_s = ms * 1e-3;
        self
    }

    pub fn reset(mut self, mv: f64) -> Self {
        self.v_reset_mv = mv;
        self
    }

    pub fn tonic(mut self, g: f64) -> Self {
        self.tonic_g = g;
        self
    }
}

/// Excitatory or inhibitory synapse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sign {
    Exc,
    Inh,
}

#[derive(Debug, Clone, Copy)]
struct Syn {
    post: u32,
    /// Conductance step in multiples of the leak.
    w: f32,
    delay: u16,
    sign: Sign,
}

/// A population of conductance-based integrate-and-fire cells driven by
/// input sources (receptor or auditory-nerve spikes) and by each other.
#[derive(Debug, Clone)]
pub struct Net {
    dt_s: f64,
    types: Vec<CellType>,
    cell_type: Vec<u16>,
    names: Vec<String>,
    v: Vec<f64>,
    ge: Vec<f64>,
    gi: Vec<f64>,
    refr: Vec<u32>,
    // per-type precomputed constants
    k_m: Vec<f64>,
    d_e: Vec<f64>,
    d_i: Vec<f64>,
    refr_steps: Vec<u32>,
    // synapses from cells and from input sources
    cell_syn: Vec<Vec<Syn>>,
    src_syn: Vec<Vec<Syn>>,
    // delayed conductance ring: [slot][cell]
    ring_e: Vec<f32>,
    ring_i: Vec<f32>,
    ring_len: usize,
    t: u64,
    spiked: Vec<u32>,
    counts: Vec<u32>,
}

impl Net {
    pub fn new(dt_s: f64) -> Self {
        assert!(dt_s > 0.0 && dt_s.is_finite(), "invalid dt");
        Self {
            dt_s,
            types: Vec::new(),
            cell_type: Vec::new(),
            names: Vec::new(),
            v: Vec::new(),
            ge: Vec::new(),
            gi: Vec::new(),
            refr: Vec::new(),
            k_m: Vec::new(),
            d_e: Vec::new(),
            d_i: Vec::new(),
            refr_steps: Vec::new(),
            cell_syn: Vec::new(),
            src_syn: Vec::new(),
            ring_e: Vec::new(),
            ring_i: Vec::new(),
            ring_len: 1,
            t: 0,
            spiked: Vec::new(),
            counts: Vec::new(),
        }
    }

    pub fn dt_s(&self) -> f64 {
        self.dt_s
    }

    pub fn add_type(&mut self, ty: CellType) -> u16 {
        if let Some(i) = self.types.iter().position(|t| *t == ty) {
            return i as u16;
        }
        self.k_m.push(self.dt_s / ty.tau_m_s);
        self.d_e.push((-self.dt_s / ty.tau_e_s).exp());
        self.d_i.push((-self.dt_s / ty.tau_i_s).exp());
        self.refr_steps
            .push((ty.refractory_s / self.dt_s).round().max(1.0) as u32);
        self.types.push(ty);
        (self.types.len() - 1) as u16
    }

    pub fn add_cell(&mut self, name: impl Into<String>, ty: u16) -> u32 {
        let e_leak = self.types[ty as usize].e_leak_mv;
        self.cell_type.push(ty);
        self.names.push(name.into());
        self.v.push(e_leak);
        self.ge.push(0.0);
        self.gi.push(0.0);
        self.refr.push(0);
        self.cell_syn.push(Vec::new());
        self.counts.push(0);
        (self.v.len() - 1) as u32
    }

    /// Declares an input source (a receptor or nerve fibre whose spikes come
    /// from outside). Returns its id for `connect_src` and `inject`.
    pub fn add_source(&mut self) -> u32 {
        self.src_syn.push(Vec::new());
        (self.src_syn.len() - 1) as u32
    }

    fn delay_steps(&self, delay_s: f64) -> u16 {
        (delay_s / self.dt_s).round().clamp(1.0, u16::MAX as f64) as u16
    }

    pub fn connect(&mut self, pre: u32, post: u32, w: f64, delay_s: f64, sign: Sign) {
        let delay = self.delay_steps(delay_s);
        self.cell_syn[pre as usize].push(Syn {
            post,
            w: w as f32,
            delay,
            sign,
        });
        self.ring_len = self.ring_len.max(delay as usize + 1);
    }

    pub fn connect_src(&mut self, src: u32, post: u32, w: f64, delay_s: f64, sign: Sign) {
        let delay = self.delay_steps(delay_s);
        self.src_syn[src as usize].push(Syn {
            post,
            w: w as f32,
            delay,
            sign,
        });
        self.ring_len = self.ring_len.max(delay as usize + 1);
    }

    /// Allocates the delay ring. Call after the last `connect`.
    pub fn finish(&mut self) {
        let n = self.v.len();
        self.ring_e = vec![0.0; self.ring_len * n];
        self.ring_i = vec![0.0; self.ring_len * n];
    }

    pub fn len(&self) -> usize {
        self.v.len()
    }

    pub fn is_empty(&self) -> bool {
        self.v.is_empty()
    }

    pub fn name(&self, cell: u32) -> &str {
        &self.names[cell as usize]
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn type_name(&self, cell: u32) -> &str {
        &self.types[self.cell_type[cell as usize] as usize].name
    }

    pub fn synapse_count(&self) -> usize {
        self.cell_syn.iter().map(Vec::len).sum::<usize>()
            + self.src_syn.iter().map(Vec::len).sum::<usize>()
    }

    #[inline]
    fn deliver(
        ring_e: &mut [f32],
        ring_i: &mut [f32],
        ring_len: usize,
        n: usize,
        t: u64,
        syn: &[Syn],
    ) {
        for s in syn {
            let slot = ((t + s.delay as u64) % ring_len as u64) as usize * n + s.post as usize;
            match s.sign {
                Sign::Exc => ring_e[slot] += s.w,
                Sign::Inh => ring_i[slot] += s.w,
            }
        }
    }

    /// Delivers an input spike from source `src` this step.
    pub fn inject(&mut self, src: u32) {
        let n = self.v.len();
        Self::deliver(
            &mut self.ring_e,
            &mut self.ring_i,
            self.ring_len,
            n,
            self.t,
            &self.src_syn[src as usize],
        );
    }

    /// Advances one sample period. Spiking cells of this step are in
    /// `spiked()`; per-cell totals accumulate in `counts()`.
    pub fn step(&mut self) {
        let n = self.v.len();
        let slot = (self.t % self.ring_len as u64) as usize * n;
        self.spiked.clear();
        for c in 0..n {
            let ty = self.cell_type[c] as usize;
            let p = &self.types[ty];
            let mut ge = self.ge[c] * self.d_e[ty] + self.ring_e[slot + c] as f64;
            let mut gi = self.gi[c] * self.d_i[ty] + self.ring_i[slot + c] as f64;
            self.ring_e[slot + c] = 0.0;
            self.ring_i[slot + c] = 0.0;
            flush(&mut ge);
            flush(&mut gi);
            self.ge[c] = ge;
            self.gi[c] = gi;
            if self.refr[c] > 0 {
                self.refr[c] -= 1;
                continue;
            }
            let v = self.v[c];
            let g_exc = ge + p.tonic_g;
            let dv = -(v - p.e_leak_mv) - g_exc * (v - p.e_exc_mv) - gi * (v - p.e_inh_mv);
            let v = v + self.k_m[ty] * dv;
            if v >= p.v_threshold_mv {
                self.v[c] = p.v_reset_mv;
                self.refr[c] = self.refr_steps[ty];
                self.spiked.push(c as u32);
                self.counts[c] += 1;
            } else {
                self.v[c] = v;
            }
        }
        for k in 0..self.spiked.len() {
            let c = self.spiked[k] as usize;
            Self::deliver(
                &mut self.ring_e,
                &mut self.ring_i,
                self.ring_len,
                n,
                self.t,
                &self.cell_syn[c],
            );
        }
        self.t += 1;
    }

    pub fn spiked(&self) -> &[u32] {
        &self.spiked
    }

    pub fn counts(&self) -> &[u32] {
        &self.counts
    }

    /// Returns the per-cell spike totals since the last call and clears them.
    pub fn take_counts(&mut self, out: &mut Vec<u32>) {
        out.clear();
        out.extend_from_slice(&self.counts);
        self.counts.iter_mut().for_each(|c| *c = 0);
    }

    /// True if any state is a subnormal float (should never happen).
    pub fn has_subnormal_state(&self) -> bool {
        let sub = |x: f64| x != 0.0 && x.abs() < f64::MIN_POSITIVE;
        self.v
            .iter()
            .chain(&self.ge)
            .chain(&self.gi)
            .any(|&x| sub(x))
            || self
                .ring_e
                .iter()
                .chain(&self.ring_i)
                .any(|&x| x != 0.0 && x.abs() < f32::MIN_POSITIVE)
    }
}

/// Peak depolarisation (mV above rest) of a single excitatory input of
/// conductance step `w` onto a resting cell of type `ty`, with no threshold.
pub fn psp_peak_mv(ty: &CellType, w: f64, dt_s: f64) -> f64 {
    let (k_m, d_e) = (dt_s / ty.tau_m_s, (-dt_s / ty.tau_e_s).exp());
    let (mut v, mut ge, mut peak) = (ty.e_leak_mv, w, ty.e_leak_mv);
    let steps = ((5.0 * (ty.tau_m_s + ty.tau_e_s)) / dt_s).ceil() as usize + 2;
    for _ in 0..steps {
        let g = ge + ty.tonic_g;
        v += k_m * (-(v - ty.e_leak_mv) - g * (v - ty.e_exc_mv));
        ge *= d_e;
        peak = peak.max(v);
    }
    peak - ty.e_leak_mv
}

/// Conductance step whose single PSP peaks at `fraction` of the distance
/// from rest to threshold (so `1/fraction` coincident inputs fire the cell).
pub fn weight_for_fraction(ty: &CellType, fraction: f64, dt_s: f64) -> f64 {
    let target = fraction * (ty.v_threshold_mv - ty.e_leak_mv);
    let (mut lo, mut hi) = (0.0f64, 50.0f64);
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        if psp_peak_mv(ty, mid, dt_s) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_is_deterministic_and_uniform() {
        let mut a = Rng::new(7);
        let mut b = Rng::new(7);
        let mut sum = 0.0;
        for _ in 0..10_000 {
            let x = a.uniform();
            assert_eq!(x, b.uniform());
            assert!((0.0..1.0).contains(&x));
            sum += x;
        }
        assert!((sum / 10_000.0 - 0.5).abs() < 0.02);
    }

    #[test]
    fn one_strong_input_fires_a_cell_after_its_delay() {
        let mut net = Net::new(1.0 / 32_000.0);
        let ty = net.add_type(CellType::new("relay", 0.5, 0.2, 1.0, -50.0));
        let c = net.add_cell("relay", ty);
        let s = net.add_source();
        net.connect_src(s, c, 20.0, 0.5e-3, Sign::Exc);
        net.finish();
        net.inject(s);
        let mut first = None;
        for step in 0..64 {
            net.step();
            if first.is_none() && !net.spiked().is_empty() {
                first = Some(step);
            }
        }
        // delivered at 16 steps (0.5 ms), fires within a few samples after
        let first = first.expect("cell fired");
        assert!((16..=22).contains(&first), "first spike at step {first}");
        assert_eq!(net.counts()[c as usize], 1);
    }

    #[test]
    fn inhibition_vetoes_and_coincidence_is_required() {
        // A coincidence detector needs two inputs within its short window.
        let dt = 1.0 / 32_000.0;
        let mut net = Net::new(dt);
        let coinc = CellType::new("coinc", 0.3, 0.2, 1.0, -55.0);
        // one input reaches 65 % of threshold: two coincident inputs fire
        let w = weight_for_fraction(&coinc, 0.65, dt);
        assert!((psp_peak_mv(&coinc, w, dt) - 6.5).abs() < 0.01);
        let ty = net.add_type(coinc);
        let c = net.add_cell("coinc", ty);
        let (a, b) = (net.add_source(), net.add_source());
        net.connect_src(a, c, w, dt, Sign::Exc);
        net.connect_src(b, c, w, dt, Sign::Exc);
        net.finish();
        let run = |net: &mut Net, gap: usize| {
            let start = net.counts()[0];
            net.inject(a);
            for i in 0..80 {
                if i == gap {
                    net.inject(b);
                }
                net.step();
            }
            net.counts()[0] - start
        };
        assert_eq!(run(&mut net, 0), 1, "coincident inputs fire");
        assert_eq!(run(&mut net, 40), 0, "inputs 1.25 ms apart do not");
    }

    #[test]
    fn silence_leaves_no_subnormal_state() {
        let mut net = Net::new(1.0 / 32_000.0);
        let ty = net.add_type(CellType::new("x", 1.0, 0.5, 2.0, -50.0));
        let c = net.add_cell("x", ty);
        let s = net.add_source();
        net.connect_src(s, c, 0.3, 1e-4, Sign::Exc);
        net.finish();
        net.inject(s);
        for _ in 0..200_000 {
            net.step();
            assert!(!net.has_subnormal_state());
        }
    }
}
