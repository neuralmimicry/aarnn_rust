// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Mammalian cochlear nucleus and superior olivary complex as spiking cells
//! at audio rate, fed by the auditory nerve of `cochlea`.
//!
//! Interaural time and level differences are not computed here: they emerge
//! from coincidence and inhibition in the cells, as in the animal.
//!
//! Cell types, inputs and time constants (per side, per frequency band):
//! * Spherical bushy cell (AVCN): a few endbulbs of Held from same-band
//!   high/medium-SR fibres, fast membrane (Kv1), so it needs coincident
//!   inputs and phase-locks better than the nerve (Joris et al. 1994;
//!   Rothman & Manis 2003).
//! * Globular bushy cell: many smaller inputs from neighbouring bands, even
//!   tighter timing; drives the contralateral MNTB through the calyx of Held.
//! * MNTB principal cell: one suprathreshold calyx, glycinergic output to the
//!   ipsilateral LSO and MSO (it carries the contralateral ear's timing).
//! * LSO principal cell: ipsilateral excitation from bushy cells,
//!   contralateral inhibition via MNTB, timed to arrive together: rate falls
//!   as the contralateral ear gets louder (ILD; Tollin 2003; Joris & Yin 1998).
//! * MSO principal cell (bands below `mso_max_cf_hz`): bilateral bushy-cell
//!   excitation onto a 0.3 ms membrane (Scott et al. 2005), so it fires on
//!   binaural coincidence; best ITDs differ by the contralateral conduction
//!   delay, cluster within about 1/8 cycle on the contralateral-leading side
//!   (McAlpine et al. 2001), and are shaped by precisely timed MNTB
//!   inhibition (Brand et al. 2002).
//! * T-stellate (chopper) cell: integrates a few same-region fibres on a slow
//!   membrane; rate codes the spectral envelope and level (Blackburn & Sachs
//!   1990); projects to the IC.
//! * Octopus cell (PVCN): many weak inputs across a wide frequency span on a
//!   0.2 ms membrane, so only broadband transients and onsets fire it
//!   (Golding et al. 1995; Oertel et al. 2000).
//! * DCN fusiform cell (when a front/rear microphone pair per side exists):
//!   excited by the front receiver, inhibited by narrowband vertical cells
//!   driven by the rear one. The DCN's monaural spectral-cue processing
//!   (Young & Davis 2002), with the robot's front/rear receivers standing in
//!   for the pinna's direction-dependent filtering: it disambiguates front
//!   from back. A robot-specific mapping, labelled as such.
//!
//! Output: per-frame spike counts of the cells that project beyond the
//! olive (MSO, LSO, T-stellate, octopus, DCN fusiform, GBC towards the
//! lateral lemniscus), which become the network's sensory inputs. Labels
//! follow `{receiver}.{cell}.b{band:02}` with an ITD suffix for MSO cells.
#![allow(clippy::needless_range_loop)] // wiring is indexed by side, band and cell, as in the anatomy

use crate::cochlea::{Cochlea, CochleaConfig, SrClass, erb_space};
use crate::spiking::{CellType, Net, Sign, weight_for_fraction};

/// Depth tier of the periphery model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Detail {
    /// 16 bands, 3 fibres per band, 3 MSO best delays.
    Core,
    /// 32 bands, 6 fibres, 5 best delays, 2 bushy cells per band.
    Standard,
    /// 64 bands, 12 fibres, 7 best delays, 3 bushy cells per band.
    Detailed,
}

impl Detail {
    fn bands(self) -> usize {
        match self {
            Self::Core => 16,
            Self::Standard => 32,
            Self::Detailed => 64,
        }
    }

    fn fibres(self) -> usize {
        match self {
            Self::Core => 3,
            Self::Standard => 6,
            Self::Detailed => 12,
        }
    }

    fn best_delays(self) -> usize {
        match self {
            Self::Core => 3,
            Self::Standard => 5,
            Self::Detailed => 7,
        }
    }

    fn bushy_per_band(self) -> usize {
        match self {
            Self::Core => 1,
            Self::Standard => 2,
            Self::Detailed => 3,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BrainstemConfig {
    /// Input sample rate (Hz).
    pub fs_hz: f64,
    pub oversample: usize,
    pub lo_hz: f64,
    pub hi_hz: f64,
    pub detail: Detail,
    /// Highest centre frequency with MSO cells (fine-structure ITD).
    pub mso_max_cf_hz: f64,
    /// Largest interaural delay the head produces (s); best ITDs are kept
    /// inside it.
    pub max_itd_s: f64,
    /// Receiver labels: left and right ear.
    pub ears: [String; 2],
    /// Optional rear receivers (left, right) for the DCN front/back cue.
    pub rear: Option<[String; 2]>,
    pub octopus_groups: usize,
    pub seed: u64,
}

impl BrainstemConfig {
    /// The NAO+ head: front microphone pair 61.8 mm apart (about 0.18 ms of
    /// straight-path delay; 0.25 ms allows for diffraction round the head),
    /// rear pair for front/back.
    pub fn nao_plus(detail: Detail) -> Self {
        Self {
            fs_hz: 16_000.0,
            oversample: 2,
            lo_hz: 100.0,
            hi_hz: 6_500.0,
            detail,
            mso_max_cf_hz: 1_500.0,
            max_itd_s: 0.25e-3,
            ears: [
                "Microphone/FrontLeft".into(),
                "Microphone/FrontRight".into(),
            ],
            rear: Some(["Microphone/RearLeft".into(), "Microphone/RearRight".into()]),
            octopus_groups: 4,
            seed: 11,
        }
    }
}

/// What a network-facing output cell is.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputCell {
    /// Sensor label `{ear}.{receptor}.{index:04}` (the pathway convention).
    pub label: String,
    /// Descriptive name, e.g. `Microphone/FrontLeft.mso.b05.itd+125us`.
    pub detail: String,
    pub cell_type: &'static str,
    /// 0 left, 1 right.
    pub side: usize,
    pub band: Option<usize>,
    pub cf_hz: Option<f64>,
    /// MSO only: the interaural delay it prefers, positive when the left
    /// ear leads (s).
    pub best_itd_s: Option<f64>,
    /// Rate at which the normalised value reaches 1.
    pub full_rate_hz: f64,
    cell: u32,
}

/// The mammalian auditory periphery and brainstem of one head.
#[derive(Debug, Clone)]
pub struct MammalBrainstem {
    cfg: BrainstemConfig,
    cochleae: Vec<Cochlea>,
    src: Vec<Vec<u32>>,
    net: Net,
    outputs: Vec<OutputCell>,
    counts: Vec<u32>,
    samples_in_frame: usize,
}

impl MammalBrainstem {
    pub fn new(cfg: BrainstemConfig) -> Self {
        let d = cfg.detail;
        let cfs = erb_space(cfg.lo_hz, cfg.hi_hz.min(0.45 * cfg.fs_hz), d.bands());
        let nb = cfs.len();
        let ncoch = if cfg.rear.is_some() { 4 } else { 2 };
        let mut cochleae = Vec::new();
        for i in 0..ncoch {
            let mut cc = CochleaConfig::new(cfg.fs_hz, cfg.lo_hz, cfg.hi_hz, nb, d.fibres());
            cc.cf_hz = cfs.clone();
            cc.oversample = cfg.oversample;
            cc.seed = cfg.seed.wrapping_mul(31).wrapping_add(i as u64);
            // rear receivers only feed DCN vertical cells: one HSR fibre per band
            if i >= 2 {
                cc.fibres_per_band = 1;
            }
            cochleae.push(Cochlea::new(cc));
        }
        let dt = cochleae[0].fine_dt_s();
        let mut net = Net::new(dt);

        // --- cell types
        let sbc_t = CellType::new("spherical_bushy", 0.6, 0.25, 3.0, -50.0);
        let gbc_t = CellType::new("globular_bushy", 0.4, 0.2, 3.0, -50.0);
        let mntb_t = CellType::new("mntb_principal", 0.5, 0.3, 2.0, -50.0);
        let lso_t = CellType::new("lso_principal", 1.5, 0.5, 1.5, -52.0).refractory(1.0);
        let mso_t = CellType::new("mso_principal", 0.3, 0.2, 1.0, -55.0);
        let tst_t = CellType::new("t_stellate", 5.0, 1.0, 3.0, -52.0).refractory(1.0);
        let oct_t = CellType::new("octopus", 0.2, 0.15, 1.0, -50.0).refractory(1.0);
        let fus_t = CellType::new("dcn_fusiform", 5.0, 1.0, 5.0, -52.0).refractory(1.5);
        let ver_t = CellType::new("dcn_vertical", 2.0, 0.6, 3.0, -52.0);
        let w = |t: &CellType, frac: f64| weight_for_fraction(t, frac, dt);
        let w_sbc = w(&sbc_t, 1.05); // endbulbs of Held: one input can fire the cell
        let w_gbc = w(&gbc_t, 0.6);
        let w_mntb = w(&mntb_t, 1.6);
        let w_lso = w(&lso_t, 0.55);
        let w_mso = w(&mso_t, 0.7);
        let w_tst = w(&tst_t, 0.25);
        let w_oct = w(&oct_t, 0.34);
        let w_fus = w(&fus_t, 0.3);
        let w_ver = w(&ver_t, 0.5);
        let (sbc_ty, gbc_ty, mntb_ty, lso_ty, mso_ty, tst_ty, oct_ty, fus_ty, ver_ty) = (
            net.add_type(sbc_t),
            net.add_type(gbc_t),
            net.add_type(mntb_t),
            net.add_type(lso_t),
            net.add_type(mso_t),
            net.add_type(tst_t),
            net.add_type(oct_t),
            net.add_type(fus_t),
            net.add_type(ver_t),
        );

        // --- auditory-nerve sources
        let src: Vec<Vec<u32>> = cochleae
            .iter()
            .map(|c| (0..c.fibre_count()).map(|_| net.add_source()).collect())
            .collect();
        let fibres_of = |c: &Cochlea, band: usize, classes: &[SrClass]| -> Vec<usize> {
            (0..c.fibre_count())
                .filter(|&i| c.fibre_band(i) == band && classes.contains(&c.fibre_class(i)))
                .collect()
        };
        let all = [SrClass::High, SrClass::Medium, SrClass::Low];
        let fast = [SrClass::High, SrClass::Medium];

        let mut outputs = Vec::new();
        let nbushy = d.bushy_per_band();
        let mut sbc = vec![vec![Vec::new(); nb]; 2];
        let mut gbc = vec![vec![Vec::new(); nb]; 2];
        let mut mntb = vec![vec![Vec::new(); nb]; 2];
        for side in 0..2 {
            let ear = &cfg.ears[side];
            for b in 0..nb {
                for k in 0..nbushy {
                    let s = net.add_cell(format!("{ear}.spherical_bushy.b{b:02}.{k}"), sbc_ty);
                    for (j, &f) in fibres_of(&cochleae[side], b, &fast).iter().enumerate() {
                        // each bushy cell takes a rotating subset of up to 3 endbulbs
                        if nbushy == 1 || (j + k) % nbushy != 0 || j < 3 {
                            net.connect_src(src[side][f], s, w_sbc, 0.5e-3, Sign::Exc);
                        }
                    }
                    sbc[side][b].push(s);
                    let g = net.add_cell(format!("{ear}.globular_bushy.b{b:02}.{k}"), gbc_ty);
                    for bb in b.saturating_sub(1)..=(b + 1).min(nb - 1) {
                        for &f in &fibres_of(&cochleae[side], bb, &all) {
                            net.connect_src(src[side][f], g, w_gbc, 0.5e-3, Sign::Exc);
                        }
                    }
                    gbc[side][b].push(g);
                    if k == 0 {
                        outputs.push(OutputCell {
                            label: format!("{ear}.globular_bushy.b{b:02}"),
                            detail: String::new(),
                            cell_type: "globular_bushy",
                            side,
                            band: Some(b),
                            cf_hz: Some(cfs[b]),
                            best_itd_s: None,
                            full_rate_hz: 400.0,
                            cell: g,
                        });
                    }
                }
            }
        }
        // MNTB on each side is driven by the opposite side's GBCs
        for side in 0..2 {
            let ear = &cfg.ears[side];
            for b in 0..nb {
                for k in 0..nbushy {
                    let m = net.add_cell(format!("{ear}.mntb.b{b:02}.{k}"), mntb_ty);
                    net.connect(gbc[1 - side][b][k], m, w_mntb, 0.4e-3, Sign::Exc);
                    mntb[side][b].push(m);
                }
            }
        }
        // LSO: ipsilateral bushy excitation, MNTB inhibition, aligned in time
        let lso_inh = 6.0 * w_lso;
        for side in 0..2 {
            let ear = &cfg.ears[side];
            for b in 0..nb {
                let l = net.add_cell(format!("{ear}.lso.b{b:02}"), lso_ty);
                for bb in b.saturating_sub(1)..=(b + 1).min(nb - 1) {
                    for &s in &sbc[side][bb] {
                        net.connect(s, l, w_lso, 0.6e-3, Sign::Exc);
                    }
                    for &m in &mntb[side][bb] {
                        net.connect(m, l, lso_inh, 0.2e-3, Sign::Inh);
                    }
                }
                outputs.push(OutputCell {
                    label: format!("{ear}.lso.b{b:02}"),
                    detail: String::new(),
                    cell_type: "lso_principal",
                    side,
                    band: Some(b),
                    cf_hz: Some(cfs[b]),
                    best_itd_s: None,
                    full_rate_hz: 300.0,
                    cell: l,
                });
            }
        }
        // MSO: binaural coincidence; best ITD = ipsilateral minus
        // contralateral conduction delay (positive: left ear leads)
        let base = 0.5e-3;
        for b in 0..nb {
            if cfs[b] > cfg.mso_max_cf_hz {
                continue;
            }
            let eighth = (1.0 / (8.0 * cfs[b])).min(cfg.max_itd_s);
            let n = d.best_delays();
            let half = (n / 2) as i64;
            for j in -half..=half {
                let itd = eighth * j as f64 / half.max(1) as f64 * if n > 3 { 2.0 } else { 1.0 };
                let itd = itd.clamp(-cfg.max_itd_s, cfg.max_itd_s);
                // hemisphere: the side for which this ITD is contralateral-leading
                // (left MSO prefers right-leading, i.e. negative ITD); 0 on both
                let sides: &[usize] = if j < 0 {
                    &[0]
                } else if j > 0 {
                    &[1]
                } else {
                    &[0, 1]
                };
                for &side in sides {
                    let ear = &cfg.ears[side];
                    let label = format!("{ear}.mso.b{b:02}.itd{:+04.0}us", itd * 1e6);
                    let c = net.add_cell(label.clone(), mso_ty);
                    // left-ear arrival + d_left == right-ear arrival + d_right
                    // => itd (t_right - t_left) = d_left - d_right
                    let (d_left, d_right) = if itd >= 0.0 {
                        (base + itd, base)
                    } else {
                        (base, base - itd)
                    };
                    let (d_ipsi, d_contra) = if side == 0 {
                        (d_left, d_right)
                    } else {
                        (d_right, d_left)
                    };
                    for &s in &sbc[side][b] {
                        net.connect(s, c, w_mso, d_ipsi, Sign::Exc);
                    }
                    for &s in &sbc[1 - side][b] {
                        net.connect(s, c, w_mso, d_contra, Sign::Exc);
                    }
                    // MNTB (contralateral-ear) inhibition leads the contralateral
                    // excitation by ~0.1 ms (Brand et al. 2002)
                    for &m in &mntb[side][b] {
                        net.connect(
                            m,
                            c,
                            0.4 * w_mso,
                            (d_contra - 0.6e-3).max(0.1e-3),
                            Sign::Inh,
                        );
                    }
                    outputs.push(OutputCell {
                        label,
                        detail: String::new(),
                        cell_type: "mso_principal",
                        side,
                        band: Some(b),
                        cf_hz: Some(cfs[b]),
                        best_itd_s: Some(itd),
                        full_rate_hz: 400.0,
                        cell: c,
                    });
                }
            }
        }
        // T-stellate and octopus cells
        for side in 0..2 {
            let ear = &cfg.ears[side];
            for b in 0..nb {
                let t = net.add_cell(format!("{ear}.t_stellate.b{b:02}"), tst_ty);
                for bb in b.saturating_sub(1)..=(b + 1).min(nb - 1) {
                    for &f in &fibres_of(&cochleae[side], bb, &all) {
                        net.connect_src(src[side][f], t, w_tst, 0.6e-3, Sign::Exc);
                    }
                }
                outputs.push(OutputCell {
                    label: format!("{ear}.t_stellate.b{b:02}"),
                    detail: String::new(),
                    cell_type: "t_stellate",
                    side,
                    band: Some(b),
                    cf_hz: Some(cfs[b]),
                    best_itd_s: None,
                    full_rate_hz: 300.0,
                    cell: t,
                });
            }
            let groups = cfg.octopus_groups.clamp(1, nb);
            for g in 0..groups {
                let o = net.add_cell(format!("{ear}.octopus.g{g:02}"), oct_ty);
                let (b0, b1) = (
                    g * nb / groups,
                    ((g + 1) * nb / groups).max(g * nb / groups + 1),
                );
                for b in b0..b1 {
                    for &f in &fibres_of(&cochleae[side], b, &all) {
                        net.connect_src(src[side][f], o, w_oct, 0.5e-3, Sign::Exc);
                    }
                }
                outputs.push(OutputCell {
                    label: format!("{ear}.octopus.g{g:02}"),
                    detail: String::new(),
                    cell_type: "octopus",
                    side,
                    band: None,
                    cf_hz: Some((cfs[b0] * cfs[b1 - 1]).sqrt()),
                    best_itd_s: None,
                    full_rate_hz: 600.0,
                    cell: o,
                });
            }
        }
        // DCN front/back
        if let Some(rear) = &cfg.rear {
            for side in 0..2 {
                let ear = &cfg.ears[side];
                for b in 0..nb {
                    let v = net.add_cell(format!("{}.dcn_vertical.b{b:02}", rear[side]), ver_ty);
                    for &f in &fibres_of(&cochleae[2 + side], b, &all) {
                        net.connect_src(src[2 + side][f], v, w_ver, 0.6e-3, Sign::Exc);
                    }
                    let fu = net.add_cell(format!("{ear}.dcn_fusiform.b{b:02}"), fus_ty);
                    for &f in &fibres_of(&cochleae[side], b, &all) {
                        net.connect_src(src[side][f], fu, w_fus, 0.6e-3, Sign::Exc);
                    }
                    net.connect(v, fu, 4.0 * w_fus, 0.3e-3, Sign::Inh);
                    outputs.push(OutputCell {
                        label: format!("{ear}.dcn_fusiform.b{b:02}"),
                        detail: String::new(),
                        cell_type: "dcn_fusiform",
                        side,
                        band: Some(b),
                        cf_hz: Some(cfs[b]),
                        best_itd_s: None,
                        full_rate_hz: 200.0,
                        cell: fu,
                    });
                }
            }
        }
        net.finish();
        canonical_labels(&mut outputs);
        Self {
            counts: Vec::new(),
            samples_in_frame: 0,
            cfg,
            cochleae,
            src,
            net,
            outputs,
        }
    }

    /// Output values for one sensor frame: 1 if the cell spiked in it (the
    /// runtime's one event per frame), in `outputs()` order.
    pub fn take_frame_events(&mut self) -> Vec<i8> {
        self.take_frame()
            .0
            .into_iter()
            .map(|c| i8::from(c > 0))
            .collect()
    }

    pub fn config(&self) -> &BrainstemConfig {
        &self.cfg
    }

    pub fn outputs(&self) -> &[OutputCell] {
        &self.outputs
    }

    pub fn cell_count(&self) -> usize {
        self.net.len()
    }

    pub fn fibre_count(&self) -> usize {
        self.cochleae.iter().map(Cochlea::fibre_count).sum()
    }

    pub fn synapse_count(&self) -> usize {
        self.net.synapse_count()
    }

    /// Counts of every brainstem cell type, for the counts tables.
    pub fn type_counts(&self) -> Vec<(String, usize)> {
        let mut map: std::collections::BTreeMap<String, usize> = Default::default();
        for c in 0..self.net.len() as u32 {
            *map.entry(self.net.type_name(c).to_string()).or_default() += 1;
        }
        map.insert("auditory_nerve_fibre".into(), self.fibre_count());
        map.into_iter().collect()
    }

    /// Feeds one block of sound pressure (Pa) per receiver: left, right,
    /// then rear-left, rear-right when configured. Blocks must be equal in
    /// length. Counts accumulate until `take_frame`.
    pub fn process(&mut self, blocks: &[&[f32]]) {
        assert_eq!(blocks.len(), self.cochleae.len(), "one block per receiver");
        let n = blocks[0].len();
        assert!(
            blocks.iter().all(|b| b.len() == n),
            "blocks differ in length"
        );
        let os = self.cfg.oversample;
        for i in 0..n {
            for (c, blk) in self.cochleae.iter_mut().zip(blocks) {
                let x = blk[i];
                c.push_sample(if x.is_finite() { x as f64 } else { 0.0 });
            }
            for k in 0..os {
                for (ci, c) in self.cochleae.iter_mut().enumerate() {
                    for &f in c.fine_step(k) {
                        self.net.inject(self.src[ci][f as usize]);
                    }
                }
                self.net.step();
            }
        }
        self.samples_in_frame += n;
    }

    /// Spike counts of the output cells since the last call (in `outputs()`
    /// order) and the frame length in seconds.
    pub fn take_frame(&mut self) -> (Vec<u32>, f64) {
        let mut all = Vec::new();
        self.net.take_counts(&mut all);
        let frame_s = self.samples_in_frame as f64 / self.cfg.fs_hz;
        self.samples_in_frame = 0;
        self.counts.clear();
        self.counts
            .extend(self.outputs.iter().map(|o| all[o.cell as usize]));
        (self.counts.clone(), frame_s)
    }

    /// The same frame as normalised values in [0, 1] (count / (full rate x
    /// frame length)), the form the network's sensory neurons take.
    pub fn take_frame_normalised(&mut self) -> Vec<f32> {
        let (counts, frame_s) = self.take_frame();
        self.outputs
            .iter()
            .zip(counts)
            .map(|(o, c)| {
                if frame_s <= 0.0 {
                    0.0
                } else {
                    (c as f64 / (o.full_rate_hz * frame_s)).min(1.0) as f32
                }
            })
            .collect()
    }

    pub fn has_subnormal_state(&self) -> bool {
        self.net.has_subnormal_state() || self.cochleae.iter().any(Cochlea::has_subnormal_state)
    }
}

/// Short receptor name of an output type in sensor labels.
pub fn receptor_key(cell_type: &str) -> &'static str {
    match cell_type {
        "globular_bushy" => "gbc",
        "lso_principal" => "lso",
        "mso_principal" => "mso",
        "t_stellate" => "t_stellate",
        "octopus" => "octopus",
        "dcn_fusiform" => "dcn_fusiform",
        _ => "other",
    }
}

/// Renames outputs `{ear}.{receptor}.{index:04}` (index counted per ear and
/// type), keeping the descriptive name in `detail`.
fn canonical_labels(outputs: &mut [OutputCell]) {
    let mut next: std::collections::HashMap<(String, &'static str), usize> = Default::default();
    for o in outputs.iter_mut() {
        let ear = o.label.split('.').next().unwrap_or("").to_string();
        let key = receptor_key(o.cell_type);
        let k = next.entry((ear.clone(), key)).or_default();
        o.detail = std::mem::replace(&mut o.label, format!("{ear}.{key}.{:04}", *k));
        *k += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cochlea::sine_peak_pa;
    use std::f64::consts::PI;

    /// Binaural tone: the right ear is delayed by `itd` (left leads when
    /// positive) and attenuated by `ild_db` (left louder when positive).
    fn binaural(
        bs: &mut MammalBrainstem,
        hz: f64,
        db: f64,
        itd: f64,
        ild_db: f64,
        secs: f64,
    ) -> Vec<u32> {
        let fs = bs.config().fs_hz;
        let n = (secs * fs) as usize;
        let amp = sine_peak_pa(db) as f32;
        let gain_r = 10f32.powf(-(ild_db as f32) / 20.0);
        let rear = bs.config().rear.is_some();
        let mut l = vec![0f32; n];
        let mut r = vec![0f32; n];
        for i in 0..n {
            let t = i as f64 / fs;
            let ramp = (t / 0.01).min(1.0) as f32;
            l[i] = ramp * amp * (2.0 * PI * hz * t).sin() as f32;
            r[i] = ramp * gain_r * amp * (2.0 * PI * hz * (t - itd)).sin() as f32;
        }
        // settle 50 ms, then count
        let settle = (0.05 * fs) as usize;
        let quiet = vec![0f32; n];
        let mut blocks: Vec<&[f32]> = vec![&l[..settle], &r[..settle]];
        if rear {
            blocks.extend([&quiet[..settle], &quiet[..settle]]);
        }
        bs.process(&blocks);
        bs.take_frame();
        let mut blocks: Vec<&[f32]> = vec![&l[settle..], &r[settle..]];
        if rear {
            blocks.extend([&quiet[settle..], &quiet[settle..]]);
        }
        bs.process(&blocks);
        bs.take_frame().0
    }

    fn core() -> BrainstemConfig {
        let mut c = BrainstemConfig::nao_plus(Detail::Core);
        c.rear = None;
        c
    }

    /// Best ITD of a rate curve over one full cycle: the circular mean of
    /// the rates (the characteristic-delay estimate of Yin & Kuwada 1983).
    fn best_itd(itds: &[f64], rates: &[u32], hz: f64) -> f64 {
        let (s, c) = itds.iter().zip(rates).fold((0.0, 0.0), |a, (&t, &r)| {
            let ph = 2.0 * PI * hz * t;
            (a.0 + r as f64 * ph.sin(), a.1 + r as f64 * ph.cos())
        });
        s.atan2(c) / (2.0 * PI * hz)
    }

    #[test]
    fn mso_cells_prefer_their_best_itd_and_the_hemispheres_mirror() {
        let mut bs = MammalBrainstem::new(core());
        let target = 800.0;
        let band = bs
            .outputs()
            .iter()
            .filter(|o| o.cell_type == "mso_principal")
            .min_by(|a, b| {
                (a.cf_hz.unwrap() - target)
                    .abs()
                    .total_cmp(&(b.cf_hz.unwrap() - target).abs())
            })
            .and_then(|o| o.band)
            .unwrap();
        let cells: Vec<usize> = (0..bs.outputs().len())
            .filter(|&i| {
                bs.outputs()[i].cell_type == "mso_principal" && bs.outputs()[i].band == Some(band)
            })
            .collect();
        let hz = bs.outputs()[cells[0]].cf_hz.unwrap();
        // one full cycle of interaural delay in 16 steps
        let period = 1.0 / hz;
        let itds: Vec<f64> = (0..16)
            .map(|k| -period / 2.0 + period * k as f64 / 16.0)
            .collect();
        let mut curves = vec![Vec::new(); cells.len()];
        for &itd in &itds {
            let counts = binaural(&mut bs, hz, 60.0, itd, 0.0, 0.6);
            for (j, &i) in cells.iter().enumerate() {
                curves[j].push(counts[i]);
            }
        }
        let mut measured = Vec::new();
        for (j, &i) in cells.iter().enumerate() {
            let o = &bs.outputs()[i];
            let designed = o.best_itd_s.unwrap();
            let got = best_itd(&itds, &curves[j], hz);
            let (lo, hi) = (
                *curves[j].iter().min().unwrap() as f64,
                *curves[j].iter().max().unwrap() as f64,
            );
            assert!(
                (hi - lo) / (hi + lo) > 0.3,
                "{} weakly tuned: {:?}",
                o.label,
                curves[j]
            );
            assert!(
                (got - designed).abs() < 120e-6,
                "{}: best ITD {:.0} us, designed {:.0} us, curve {:?}",
                o.label,
                got * 1e6,
                designed * 1e6,
                curves[j]
            );
            measured.push((designed, got, o.side));
        }
        measured.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.cmp(&b.2)));
        for w in measured.windows(2) {
            if w[1].0 > w[0].0 {
                assert!(w[1].1 > w[0].1, "best ITDs out of order: {measured:?}");
            }
        }
        // hemispheres mirror: left MSO prefers right-leading (negative), right MSO left-leading
        for &(_, got, side) in &measured {
            if side == 0 {
                assert!(got < 60e-6, "left MSO cell at {:.0} us", got * 1e6);
            } else {
                assert!(got > -60e-6, "right MSO cell at {:.0} us", got * 1e6);
            }
        }
    }

    #[test]
    fn lso_rate_falls_as_the_other_ear_gets_louder() {
        let mut bs = MammalBrainstem::new(core());
        let hz = 3000.0;
        let pick = |bs: &MammalBrainstem, side: usize| {
            (0..bs.outputs().len())
                .filter(|&i| {
                    bs.outputs()[i].cell_type == "lso_principal" && bs.outputs()[i].side == side
                })
                .min_by(|&a, &b| {
                    (bs.outputs()[a].cf_hz.unwrap() - hz)
                        .abs()
                        .total_cmp(&(bs.outputs()[b].cf_hz.unwrap() - hz).abs())
                })
                .unwrap()
        };
        let (left, right) = (pick(&bs, 0), pick(&bs, 1));
        let mut l_curve = Vec::new();
        let mut r_curve = Vec::new();
        for ild in [-20.0, -10.0, 0.0, 10.0, 20.0] {
            let c = binaural(&mut bs, hz, 50.0, 0.0, ild, 0.4);
            l_curve.push(c[left]);
            r_curve.push(c[right]);
        }
        // left louder (positive ILD) drives the left LSO up and the right down
        assert!(l_curve[4] > l_curve[0] + 10, "left LSO {l_curve:?}");
        assert!(r_curve[0] > r_curve[4] + 10, "right LSO {r_curve:?}");
        assert!(
            l_curve.windows(2).filter(|w| w[1] + 3 < w[0]).count() == 0,
            "left LSO not monotone: {l_curve:?}"
        );
    }

    #[test]
    fn silence_after_sound_leaves_no_subnormal_state() {
        let mut bs = MammalBrainstem::new(BrainstemConfig::nao_plus(Detail::Core));
        binaural(&mut bs, 800.0, 70.0, 0.0, 0.0, 0.1);
        let quiet = vec![0f32; 16_000];
        bs.process(&[&quiet, &quiet, &quiet, &quiet]);
        assert!(!bs.has_subnormal_state());
    }
}

#[cfg(test)]
mod diag {
    use super::*;
    use crate::cochlea::sine_peak_pa;
    use std::f64::consts::PI;

    #[test]
    #[ignore]
    fn print_type_rates() {
        for hz in [500.0, 3000.0] {
            let mut c = BrainstemConfig::nao_plus(Detail::Core);
            c.rear = None;
            let mut bs = MammalBrainstem::new(c);
            let fs = 16_000.0;
            let n = 8000;
            let amp = sine_peak_pa(60.0) as f32;
            let l: Vec<f32> = (0..n)
                .map(|i| amp * (2.0 * PI * hz * i as f64 / fs).sin() as f32)
                .collect();
            bs.process(&[&l, &l]);
            let mut all = Vec::new();
            bs.net.take_counts(&mut all);
            let mut by: std::collections::BTreeMap<String, (u32, u32)> = Default::default();
            for (i, &k) in all.iter().enumerate() {
                let e = by
                    .entry(bs.net.type_name(i as u32).to_string())
                    .or_default();
                e.0 += k;
                e.1 += 1;
            }
            for (t, (k, m)) in by {
                println!(
                    "{hz} Hz {t}: mean {:.1} sp/s over {m}",
                    k as f64 / m as f64 / 0.5
                );
            }
            // max per type
            let mut mx: std::collections::BTreeMap<String, u32> = Default::default();
            for (i, &k) in all.iter().enumerate() {
                let e = mx
                    .entry(bs.net.type_name(i as u32).to_string())
                    .or_default();
                *e = (*e).max(k);
            }
            println!("{hz} Hz max counts {mx:?}");
        }
    }
}
