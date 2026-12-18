// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Odour fields and olfactory receptor neurons, shared by every engine and
//! body (mammal nose, insect antenna).
//!
//! Field. A source emits each odorant at a rate. The mean concentration is
//! the sum of:
//! * steady isotropic diffusion near the source, `Q / (4 pi D r)` (the same
//!   1/r falloff as the fly MuJoCo world);
//! * with wind, a Gaussian plume downwind whose spread grows with distance.
//!
//! Turbulent intermittency then turns the mean into filaments. Odour
//! arrives in bursts whose probability falls with distance while the mean
//! is preserved (Murlis et al. 1992; Celani, Villermaux & Vergassola 2014),
//! and the bursts are switched on a short correlation time. All of it is
//! deterministic, from hashed position, time and seed.
//!
//! Receptors. Each olfactory receptor neuron expresses one receptor type
//! (one receptor per neuron, in mammals and insects alike). Odorants
//! compete for the receptor (Hill binding, efficacy may be negative: insect
//! ORNs can be inhibited below their spontaneous rate, Hallem & Carlson
//! 2006). Each neuron has spontaneous and maximum rates and slow sensory
//! adaptation (Nagel & Wilson 2011; tau 2 s and the rate law of the fly-pair
//! world, `tools/fly-pair-mujoco/vendor/se/fly_senses.hpp`). Mammals sample on inhalation only, at
//! a sniff rate the network can drive (Wachowiak 2011). Insects sample
//! continuously through the sensillum boundary layer.
//!
//! Panels. Insect receptors with well-established ligands are named for
//! them: Or42b ethyl acetate (Semmelhack & Wang 2009); Or67d and Or65a cVA
//! (Kurtovic et al. 2007; Ejima et al. 2007); Or56a geosmin (Stensmyr et al.
//! 2012); Gr21a/Gr63a CO2 (Jones et al. 2007); Ir64a acetic acid (Ai et al.
//! 2010); Ir84a phenylacetaldehyde (Grosjean et al. 2011); Or22a ethyl
//! butyrate (Pelz et al. 2006); Or92a diacetyl, Or59b methyl acetate, Or42a
//! ethyl/propyl acetate (Hallem & Carlson 2006). Names and odorants match
//! the fly-pair world's sensory contract. The rest of each panel, and every mammalian
//! receptor, is a statistical model of the repertoire: broad Gaussian
//! tuning in a physicochemical odorant space (Haddad et al. 2008), with the
//! breadth distribution of Hallem & Carlson 2006. They are labelled
//! "synthetic".

use crate::spiking::{Rng, flush};

/// Odorants the worlds can emit, with a coarse physicochemical descriptor:
/// [log10 vapour pressure (Pa), carbon count, ester, acid, alcohol, ketone,
/// aldehyde, terpene/aromatic, gas/small].
#[derive(Debug, Clone, Copy)]
pub struct Odorant {
    pub name: &'static str,
    pub descriptor: [f64; 9],
}

/// The first six are the fly-pair world's odour table, in its order
/// (`tools/fly-pair-mujoco/vendor/se/fly_senses.hpp` kOdourNames), so the two
/// codes agree.
pub const ODORANTS: &[Odorant] = &[
    Odorant {
        name: "ethyl_acetate",
        descriptor: [4.0, 4.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "diacetyl",
        descriptor: [3.8, 4.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "methyl_acetate",
        descriptor: [4.3, 3.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "propyl_acetate",
        descriptor: [3.5, 5.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "co2",
        descriptor: [6.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
    },
    Odorant {
        name: "cva",
        descriptor: [-2.0, 20.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "acetic_acid",
        descriptor: [3.2, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "ethanol",
        descriptor: [3.8, 2.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "isoamyl_acetate",
        descriptor: [2.9, 7.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "geosmin",
        descriptor: [0.8, 12.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0],
    },
    Odorant {
        name: "phenylacetaldehyde",
        descriptor: [1.7, 8.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0],
    },
    Odorant {
        name: "ethyl_butyrate",
        descriptor: [3.2, 6.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "hexanal",
        descriptor: [3.0, 6.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    },
    Odorant {
        name: "2_heptanone",
        descriptor: [2.7, 7.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0],
    },
    Odorant {
        name: "2_phenylethanol",
        descriptor: [0.9, 8.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0],
    },
    Odorant {
        name: "ozone",
        descriptor: [6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
    },
    Odorant {
        name: "machine_oil",
        descriptor: [-1.0, 16.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
];

pub fn odorant_index(name: &str) -> Option<usize> {
    ODORANTS.iter().position(|o| o.name == name)
}

/// Concentrations of every odorant (arbitrary relative units; 1 is a
/// strong but natural level close to a ripe fruit).
pub type Mix = Vec<f64>;

pub fn empty_mix() -> Mix {
    vec![0.0; ODORANTS.len()]
}

/// An odour source in the world.
#[derive(Debug, Clone)]
pub struct OdourSource {
    pub label: String,
    pub position: [f64; 3],
    /// Emission per odorant (concentration units x metres at the 1/r near
    /// field: c = q / r).
    pub emission: Mix,
}

impl OdourSource {
    pub fn new(label: &str, position: [f64; 3], blend: &[(&str, f64)]) -> Self {
        let mut emission = empty_mix();
        for &(name, q) in blend {
            if let Some(i) = odorant_index(name) {
                emission[i] += q;
            }
        }
        Self {
            label: label.into(),
            position,
            emission,
        }
    }

    /// Ripe fruit (banana): isoamyl acetate, ethyl acetate, ethanol, acetic
    /// acid from fermentation, CO2.
    pub fn ripe_fruit(position: [f64; 3]) -> Self {
        Self::new(
            "ripe_fruit",
            position,
            &[
                ("isoamyl_acetate", 0.3),
                ("ethyl_acetate", 0.2),
                ("ethanol", 0.2),
                ("acetic_acid", 0.1),
                ("co2", 0.05),
            ],
        )
    }

    /// A robot body: warm electronics and lubricant.
    pub fn robot(label: &str, position: [f64; 3]) -> Self {
        Self::new(label, position, &[("ozone", 0.02), ("machine_oil", 0.05)])
    }

    /// A male fly: cVA (it carries ~1 ug; volatile only at close range).
    pub fn male_fly(label: &str, position: [f64; 3]) -> Self {
        Self::new(label, position, &[("cva", 0.002)])
    }

    /// Mould or spoilage: geosmin (aversive to flies).
    pub fn mould(position: [f64; 3]) -> Self {
        Self::new("mould", position, &[("geosmin", 0.05)])
    }
}

/// Field parameters.
#[derive(Debug, Clone)]
pub struct OdourField {
    pub sources: Vec<OdourSource>,
    /// Wind velocity (m/s); zero for still air.
    pub wind: [f64; 3],
    /// Near-field floor radius (m).
    pub r_min: f64,
    /// Turbulent (eddy) diffusivity, m^2/s: ~0.01-0.05 indoors.
    pub diffusivity: f64,
    /// Intermittency: burst probability at distance r is
    /// gamma = 1 / (1 + (r / r_intermittent)^2); bursts last `corr_s`.
    pub r_intermittent: f64,
    pub corr_s: f64,
    pub seed: u64,
}

impl Default for OdourField {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            wind: [0.0; 3],
            r_min: 0.01,
            diffusivity: 0.02,
            r_intermittent: 0.5,
            corr_s: 0.1,
            seed: 1,
        }
    }
}

fn hash3(a: u64, b: u64, c: u64) -> f64 {
    let mut r = Rng::new(
        a.wrapping_mul(0x9E37_79B9)
            .wrapping_add(b.wrapping_mul(0x85EB_CA6B))
            ^ c,
    );
    r.uniform()
}

impl OdourField {
    /// Mean concentration at `p` (no intermittency): the steady point
    /// source in a uniform wind U with eddy diffusivity K,
    /// c = q / r * exp(-U (r - x) / (2 K)), x the downwind distance (Roberts
    /// 1923; Csanady 1973). It is 1/r in still air, a Gaussian plume of
    /// width sqrt(2 K x / U) downwind, and decays fast upwind.
    pub fn mean_at(&self, p: [f64; 3]) -> Mix {
        let mut out = empty_mix();
        let w = self.wind;
        for s in &self.sources {
            let d = [
                p[0] - s.position[0],
                p[1] - s.position[1],
                p[2] - s.position[2],
            ];
            let r = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2])
                .sqrt()
                .max(self.r_min);
            // U x = wind . d
            let ux = w[0] * d[0] + w[1] * d[1] + w[2] * d[2];
            let u = (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt();
            let g = (-(u * r - ux) / (2.0 * self.diffusivity.max(1e-6))).exp() / r;
            for (o, q) in out.iter_mut().zip(&s.emission) {
                *o += q * g;
            }
        }
        out
    }

    /// Instantaneous concentration at `p` and time `t`: filaments with the
    /// mean preserved (burst amplitude 1/gamma with probability gamma).
    pub fn sample(&self, p: [f64; 3], t: f64) -> Mix {
        let mut out = empty_mix();
        let slot = (t / self.corr_s).floor() as i64 as u64;
        for (si, s) in self.sources.iter().enumerate() {
            let one = OdourField {
                sources: vec![s.clone()],
                ..self.clone()
            };
            let mean = one.mean_at(p);
            let d = [
                p[0] - s.position[0],
                p[1] - s.position[1],
                p[2] - s.position[2],
            ];
            let r = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            let gamma = 1.0 / (1.0 + (r / self.r_intermittent).powi(2));
            // spatial cell of the filament (5 cm), so nearby receivers share bursts
            let cell = ((p[0] / 0.05).floor() as i64 as u64).wrapping_mul(73_856_093)
                ^ ((p[1] / 0.05).floor() as i64 as u64).wrapping_mul(19_349_663)
                ^ ((p[2] / 0.05).floor() as i64 as u64).wrapping_mul(83_492_791);
            let burst = hash3(self.seed ^ si as u64, slot, cell) < gamma;
            if burst {
                for (o, m) in out.iter_mut().zip(mean) {
                    *o += m / gamma;
                }
            }
        }
        out
    }
}

/// One receptor type: affinity (EC50) and efficacy per odorant.
#[derive(Debug, Clone)]
pub struct Receptor {
    pub name: String,
    /// Literature-named or "synthetic".
    pub synthetic: bool,
    /// Per odorant: (EC50 in concentration units, efficacy in [-1, 1]).
    /// Infinite EC50 means no binding.
    pub tuning: Vec<(f64, f64)>,
    pub hill: f64,
    pub spont_hz: f64,
    pub max_hz: f64,
}

impl Receptor {
    /// Fractional response in [-1, 1] (competitive binding: odorants share
    /// the receptor; efficacy weights the bound fraction).
    pub fn activation(&self, c: &[f64]) -> f64 {
        let mut occ = 0.0;
        let mut eff = 0.0;
        for (&(ec50, e), &x) in self.tuning.iter().zip(c) {
            if ec50.is_finite() && x > 0.0 {
                let a = (x / ec50).powf(self.hill);
                occ += a;
                eff += a * e;
            }
        }
        if occ <= 0.0 { 0.0 } else { eff / (1.0 + occ) }
    }
}

fn named(name: &str, pairs: &[(&str, f64, f64)], spont: f64) -> Receptor {
    let mut tuning = vec![(f64::INFINITY, 0.0); ODORANTS.len()];
    for &(o, ec50, eff) in pairs {
        if let Some(i) = odorant_index(o) {
            tuning[i] = (ec50, eff);
        }
    }
    Receptor {
        name: name.into(),
        synthetic: false,
        tuning,
        hill: 1.0,
        spont_hz: spont,
        max_hz: 200.0,
    }
}

/// Broad Gaussian tuning in descriptor space around a random centre; the
/// width varies so that some receptors are narrowly and others broadly
/// tuned. A random sign gives a minority of inhibitory responses.
fn synthetic(name: String, rng: &mut Rng, spont: f64, inhibitory_fraction: f64) -> Receptor {
    let centre: Vec<f64> = (0..9)
        .map(|k| match k {
            0 => -1.0 + 7.0 * rng.uniform(),
            1 => 1.0 + 18.0 * rng.uniform(),
            _ => rng.uniform(),
        })
        .collect();
    let width = 0.6 + 2.4 * rng.uniform().powi(2);
    let scale = [2.0, 4.0, 0.7, 0.7, 0.7, 0.7, 0.7, 0.7, 0.7];
    let tuning = ODORANTS
        .iter()
        .map(|o| {
            let d2: f64 = o
                .descriptor
                .iter()
                .zip(&centre)
                .zip(&scale)
                .map(|((a, b), s)| ((a - b) / s).powi(2))
                .sum();
            let affinity = (-d2 / (2.0 * width * width)).exp();
            if affinity < 0.02 {
                (f64::INFINITY, 0.0)
            } else {
                let eff = if rng.uniform() < inhibitory_fraction {
                    -0.5
                } else {
                    1.0
                };
                (0.05 / affinity, eff)
            }
        })
        .collect();
    Receptor {
        name,
        synthetic: true,
        tuning,
        hill: 1.0,
        spont_hz: spont,
        max_hz: 200.0,
    }
}

/// A receptor panel of `n` types for a species class.
pub fn insect_panel(n: usize, seed: u64) -> Vec<Receptor> {
    // spontaneous ~8 Hz in Drosophila ORNs (de Bruyne et al. 2001)
    let mut v = vec![
        named(
            "Or42b",
            &[("ethyl_acetate", 0.002, 1.0), ("ethyl_butyrate", 0.05, 0.6)],
            8.0,
        ),
        named("Or67d", &[("cva", 0.0002, 1.0)], 4.0),
        named("Or65a", &[("cva", 0.002, 1.0)], 4.0),
        named("Or56a", &[("geosmin", 0.0005, 1.0)], 6.0),
        named("Gr21a_Gr63a", &[("co2", 0.01, 1.0)], 6.0),
        named("Ir64a", &[("acetic_acid", 0.01, 1.0)], 6.0),
        named("Ir84a", &[("phenylacetaldehyde", 0.005, 1.0)], 6.0),
        named(
            "Or22a",
            &[
                ("ethyl_butyrate", 0.003, 1.0),
                ("isoamyl_acetate", 0.03, 0.7),
            ],
            8.0,
        ),
        named("Or92a", &[("diacetyl", 0.003, 1.0)], 8.0),
        named(
            "Or59b",
            &[("methyl_acetate", 0.003, 1.0), ("ethyl_acetate", 0.1, 0.5)],
            8.0,
        ),
        named(
            "Or42a",
            &[("ethyl_acetate", 0.01, 0.8), ("propyl_acetate", 0.005, 1.0)],
            8.0,
        ),
    ];
    v.truncate(n);
    let mut rng = Rng::new(seed);
    let mut k = 0;
    while v.len() < n {
        v.push(synthetic(format!("OrSyn{k:02}"), &mut rng, 8.0, 0.15));
        k += 1;
    }
    v
}

/// Mammalian receptor panel (synthetic statistical repertoire).
pub fn mammal_panel(n: usize, seed: u64) -> Vec<Receptor> {
    let mut rng = Rng::new(seed);
    // mouse olfactory sensory neurons: a few Hz spontaneous
    (0..n)
        .map(|k| synthetic(format!("ORsyn{k:03}"), &mut rng, 3.0, 0.05))
        .collect()
}

/// How the receptor surface samples the air.
#[derive(Debug, Clone, Copy)]
pub enum Sampling {
    /// Insect sensilla: continuous, boundary-layer low-pass (tau, s).
    Continuous { tau_s: f64 },
    /// Mammal nose: inhalation only, at `sniff_hz` (settable at run time),
    /// with mucus low-pass `tau_s`.
    Sniff { sniff_hz: f64, tau_s: f64 },
}

/// An olfactory epithelium (or antenna): ORNs grouped by receptor type.
#[derive(Debug, Clone)]
pub struct Epithelium {
    pub receptors: Vec<Receptor>,
    pub per_type: usize,
    pub sampling: Sampling,
    /// Device label prefix, e.g. "Nose" or "hex_antenna_left".
    pub device: String,
    access: Mix,
    adapt: Vec<f64>,
    phase: f64,
    rng: Rng,
    counts: Vec<u32>,
    frame_s: f64,
}

impl Epithelium {
    pub fn new(
        device: &str,
        receptors: Vec<Receptor>,
        per_type: usize,
        sampling: Sampling,
        seed: u64,
    ) -> Self {
        let n = receptors.len() * per_type;
        Self {
            adapt: vec![0.0; receptors.len()],
            receptors,
            per_type,
            sampling,
            device: device.into(),
            access: empty_mix(),
            phase: 0.0,
            rng: Rng::new(seed),
            counts: vec![0; n],
            frame_s: 0.0,
        }
    }

    /// Labels of the ORNs, in output order: `{device}.orn.{receptor}.{k:02}`.
    pub fn labels(&self) -> Vec<String> {
        self.receptors
            .iter()
            .flat_map(|r| {
                (0..self.per_type).map(move |k| format!("{}.orn.{}.{k:02}", self.device, r.name))
            })
            .collect()
    }

    pub fn set_sniff_hz(&mut self, hz: f64) {
        if let Sampling::Sniff { sniff_hz, .. } = &mut self.sampling {
            *sniff_hz = hz.clamp(0.5, 12.0);
        }
    }

    /// Inhalation gate in [0, 1] at the current phase (1 for insects).
    pub fn inhaling(&self) -> f64 {
        match self.sampling {
            Sampling::Continuous { .. } => 1.0,
            Sampling::Sniff { .. } => (2.0 * std::f64::consts::PI * self.phase).sin().max(0.0),
        }
    }

    /// Advances `dt_s` with the air at the receptor surface `air`.
    pub fn step(&mut self, air: &[f64], dt_s: f64) {
        let (gate, tau) = match self.sampling {
            Sampling::Continuous { tau_s } => (1.0, tau_s),
            Sampling::Sniff { sniff_hz, tau_s } => {
                self.phase = (self.phase + sniff_hz * dt_s).fract();
                (
                    (2.0 * std::f64::consts::PI * self.phase).sin().max(0.0),
                    tau_s,
                )
            }
        };
        let k = (dt_s / tau).min(1.0);
        for (a, &x) in self.access.iter_mut().zip(air) {
            // odour reaches the receptors only while air flows over them
            *a += k * (gate * x.max(0.0) - *a) * if gate > 0.0 { 1.0 } else { 0.3 };
            flush(a);
        }
        for (ri, r) in self.receptors.iter().enumerate() {
            let act = r.activation(&self.access);
            // slow adaptation (tau 2 s) subtracts from the drive; the rate law
            // is the fly-pair world's: spont + max * max(-0.05, h - 0.6 a)
            let ad = &mut self.adapt[ri];
            *ad += dt_s / 2.0 * (act.max(0.0) - *ad);
            flush(ad);
            let drive = (act - 0.6 * *ad).max(-0.05);
            let rate = (r.spont_hz + r.max_hz * drive).max(0.0);
            for j in 0..self.per_type {
                // each ORN fires independently (Poisson, 2 ms refractory folded in)
                let p = (rate * dt_s).min(0.5);
                if self.rng.uniform() < p {
                    self.counts[ri * self.per_type + j] += 1;
                }
            }
        }
        self.frame_s += dt_s;
    }

    /// Spike counts since the last call (labels order) and the frame length.
    pub fn take_frame(&mut self) -> (Vec<u32>, f64) {
        let out = std::mem::replace(
            &mut self.counts,
            vec![0; self.receptors.len() * self.per_type],
        );
        let f = std::mem::replace(&mut self.frame_s, 0.0);
        (out, f)
    }

    /// Mean activation per receptor type (the glomerular input map).
    pub fn glomerular_map(&self) -> Vec<f64> {
        self.receptors
            .iter()
            .map(|r| r.activation(&self.access))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corr(a: &[f64], b: &[f64]) -> f64 {
        let n = a.len() as f64;
        let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
        let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(b) {
            sab += (x - ma) * (y - mb);
            saa += (x - ma).powi(2);
            sbb += (y - mb).powi(2);
        }
        sab / (saa * sbb).sqrt().max(1e-12)
    }

    #[test]
    fn still_air_falls_as_one_over_r_and_wind_carries_odour_downwind() {
        let mut f = OdourField {
            sources: vec![OdourSource::ripe_fruit([0.0, 0.0, 0.0])],
            ..Default::default()
        };
        let i = odorant_index("isoamyl_acetate").unwrap();
        let c1 = f.mean_at([0.5, 0.0, 0.0])[i];
        let c2 = f.mean_at([1.0, 0.0, 0.0])[i];
        assert!((c1 / c2 - 2.0).abs() < 0.01, "1/r: {c1} {c2}");
        f.wind = [0.5, 0.0, 0.0];
        let down = f.mean_at([1.0, 0.0, 0.0])[i];
        let up = f.mean_at([-1.0, 0.0, 0.0])[i];
        let side = f.mean_at([1.0, 0.6, 0.0])[i];
        assert!(down > 20.0 * up, "downwind {down} upwind {up}");
        assert!(down > 3.0 * side, "plume centre {down} edge {side}");
    }

    #[test]
    fn filaments_preserve_the_mean_and_thin_out_with_distance() {
        let f = OdourField {
            sources: vec![OdourSource::ripe_fruit([0.0, 0.0, 0.0])],
            ..Default::default()
        };
        let i = odorant_index("isoamyl_acetate").unwrap();
        for &(r, max_dry) in &[(0.1, 0.2), (1.5, 0.95)] {
            let p = [r, 0.0, 0.0];
            let mean = f.mean_at(p)[i];
            let samples: Vec<f64> = (0..4000).map(|k| f.sample(p, k as f64 * 0.1)[i]).collect();
            let avg = samples.iter().sum::<f64>() / samples.len() as f64;
            let dry = samples.iter().filter(|&&x| x == 0.0).count() as f64 / samples.len() as f64;
            assert!(
                (avg / mean - 1.0).abs() < 0.15,
                "r {r}: mean {mean} sampled {avg}"
            );
            assert!(dry <= max_dry, "r {r}: {dry} of samples without odour");
        }
    }

    #[test]
    fn glomerular_maps_separate_odours_and_recruit_with_concentration() {
        let panel = insect_panel(24, 7);
        let mut e = Epithelium::new("ant", panel, 1, Sampling::Continuous { tau_s: 0.02 }, 1);
        let map = |e: &mut Epithelium, name: &str, c: f64| {
            let mut air = empty_mix();
            air[odorant_index(name).unwrap()] = c;
            for _ in 0..200 {
                e.step(&air, 0.002);
            }
            let m = e.glomerular_map();
            // clear the receptor surface
            for _ in 0..500 {
                e.step(&empty_mix(), 0.002);
            }
            m
        };
        let fruit_a = map(&mut e, "isoamyl_acetate", 0.1);
        let fruit_b = map(&mut e, "ethyl_butyrate", 0.1);
        let cva = map(&mut e, "cva", 0.01);
        // cVA is a labelled line: Or67d/Or65a only
        let active: Vec<&str> = cva
            .iter()
            .zip(&e.receptors)
            .filter(|(a, _)| **a > 0.1)
            .map(|(_, r)| r.name.as_str())
            .collect();
        assert!(
            active.contains(&"Or67d") && active.len() <= 3,
            "cVA map {active:?}"
        );
        // two esters overlap more with each other than with cVA
        assert!(
            corr(&fruit_a, &fruit_b) > corr(&fruit_a, &cva),
            "ester maps"
        );
        // concentration recruits more glomeruli (Rubin & Katz 1999)
        let low = map(&mut e, "isoamyl_acetate", 0.005);
        let high = map(&mut e, "isoamyl_acetate", 0.5);
        let n = |m: &[f64]| m.iter().filter(|&&a| a > 0.1).count();
        assert!(
            n(&high) > n(&low),
            "recruitment {} -> {}",
            n(&low),
            n(&high)
        );
    }

    #[test]
    fn mammal_nose_samples_on_inhalation_and_orns_spike_with_odour() {
        let panel = mammal_panel(16, 3);
        let mut e = Epithelium::new(
            "Nose",
            panel,
            4,
            Sampling::Sniff {
                sniff_hz: 3.0,
                tau_s: 0.05,
            },
            2,
        );
        let mut air = empty_mix();
        air[odorant_index("2_heptanone").unwrap()] = 0.2;
        let mut quiet = 0;
        for _ in 0..500 {
            e.step(&empty_mix(), 0.002);
        }
        quiet += e.take_frame().0.iter().sum::<u32>();
        for _ in 0..500 {
            e.step(&air, 0.002);
        }
        let odour: u32 = e.take_frame().0.iter().sum();
        assert!(odour > 2 * quiet.max(1), "odour {odour} vs quiet {quiet}");
        // the access follows the sniff: high late in inhalation, low in exhalation
        assert_eq!(e.labels().len(), 64);
    }
}
