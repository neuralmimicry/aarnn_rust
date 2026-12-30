// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Receptor transduction: concentration at the receptor to evoked firing
//! rate.
//!
//! A class returns the evoked change in rate (Hz) above its own spontaneous
//! rate; the world adds its spontaneous rate and keeps the sum >= 0. A class
//! reports `None` for a stimulus no source covers, and the world then keeps
//! the neuron at its spontaneous rate.

use crate::provenance::{Provenance, ProvenanceError, Quantity, units};
use serde::{Deserialize, Serialize};

/// How the class meets its stimulus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stimulus {
    /// Volatile in air at the receptor (mol m^-3).
    Air,
    /// Dissolved in the liquid the sensillum touches (mol m^-3).
    Contact,
}

/// A dose-response for one ligand.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "model", rename_all = "snake_case")]
pub enum DoseResponse {
    /// Single-site binding with ligands competing for the site: with
    /// x_i = (c_i/K_i)^n_i, the class's evoked rate is
    /// sum_i r_max_i x_i / (1 + sum_j x_j).
    Hill {
        k_mol_m3: f64,
        n: f64,
        r_max_hz: f64,
    },
    /// Measured points (concentration, evoked rate), interpolated linearly in
    /// log10 concentration; linear to 0 Hz at zero concentration below the
    /// first point; held at the last point above the measured range (no
    /// extrapolation).
    Points { c_mol_m3: Vec<f64>, r_hz: Vec<f64> },
}

impl DoseResponse {
    fn validate(&self) -> Result<(), String> {
        match self {
            DoseResponse::Hill {
                k_mol_m3,
                n,
                r_max_hz,
            } => {
                if !(k_mol_m3.is_finite() && *k_mol_m3 > 0.0 && n.is_finite() && *n > 0.0) {
                    return Err("Hill K and n must be positive".into());
                }
                if !r_max_hz.is_finite() {
                    return Err("Hill r_max not finite".into());
                }
                Ok(())
            }
            DoseResponse::Points { c_mol_m3, r_hz } => {
                if c_mol_m3.is_empty() || c_mol_m3.len() != r_hz.len() {
                    return Err("points: need equal, non-empty c and r".into());
                }
                if c_mol_m3.windows(2).any(|w| !(w[1] > w[0])) || c_mol_m3[0] <= 0.0 {
                    return Err("points: concentrations must rise from above 0".into());
                }
                Ok(())
            }
        }
    }
}

/// Interpolates measured points as [`DoseResponse::Points`] describes.
pub fn interpolate_log(cs: &[f64], ys: &[f64], c: f64) -> f64 {
    if c <= 0.0 {
        return 0.0;
    }
    if c <= cs[0] {
        return ys[0] * c / cs[0];
    }
    let last = cs.len() - 1;
    if c >= cs[last] {
        return ys[last];
    }
    let lc = c.log10();
    for w in 0..last {
        if c <= cs[w + 1] {
            let (a, b) = (cs[w].log10(), cs[w + 1].log10());
            let t = (lc - a) / (b - a);
            return ys[w] + t * (ys[w + 1] - ys[w]);
        }
    }
    ys[last]
}

/// One ligand of a class, with the provenance of its parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ligand {
    /// Species id (air) or substance name (contact).
    pub ligand: String,
    pub response: DoseResponse,
    pub provenance: Vec<Provenance>,
}

impl Ligand {
    pub fn speculative(&self) -> bool {
        self.provenance.iter().any(|p| p.is_speculative())
    }
}

/// Adaptation to a sustained stimulus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "model", rename_all = "snake_case")]
pub enum Adaptation {
    None,
    /// Divisive gain control on the Hill drive: x_i / (1 + strength m), where
    /// m low-passes sum_j x_j with time constant tau_s. For a large mean the
    /// gain falls as 1/m (Weber's law).
    Divisive {
        tau_s: f64,
        strength: f64,
    },
    /// Subtractive adaptation to the background: R(c) - (1 - rho(m)) R(m),
    /// where m low-passes the (first) ligand's concentration with tau_s and
    /// rho is the steady residual fraction at background m, interpolated in
    /// log10 concentration between measured points (held outside them).
    Subtractive {
        tau_s: f64,
        rho_c_mol_m3: Vec<f64>,
        rho: Vec<f64>,
    },
}

/// A receptor class (one neuron type).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReceptorClass {
    pub id: String,
    pub stimulus: Stimulus,
    pub ligands: Vec<Ligand>,
    pub adaptation: Adaptation,
    #[serde(default)]
    pub adaptation_provenance: Vec<Provenance>,
    /// Contact classes: solutes present that no ligand covers make the
    /// response unknown (None) instead of being ignored.
    #[serde(default)]
    pub unknown_if_other_solutes: bool,
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Per-neuron adaptation state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReceptorState {
    pub m: f64,
    pub started: bool,
}

impl ReceptorClass {
    pub fn validate(&self) -> Result<(), String> {
        if self.ligands.is_empty() {
            return Err(format!("{}: no ligands", self.id));
        }
        for l in &self.ligands {
            l.response
                .validate()
                .map_err(|e| format!("{} {}: {e}", self.id, l.ligand))?;
            if l.provenance.is_empty() {
                return Err(format!("{} {}: no provenance", self.id, l.ligand));
            }
            for p in &l.provenance {
                p.validate()
                    .map_err(|e: ProvenanceError| format!("{} {}: {e}", self.id, l.ligand))?;
            }
        }
        match &self.adaptation {
            Adaptation::None => {}
            Adaptation::Divisive { tau_s, strength } => {
                if !(*tau_s > 0.0 && *strength >= 0.0) {
                    return Err(format!("{}: bad divisive adaptation", self.id));
                }
            }
            Adaptation::Subtractive {
                tau_s,
                rho_c_mol_m3,
                rho,
            } => {
                if !(*tau_s > 0.0) || rho_c_mol_m3.len() != rho.len() || rho.is_empty() {
                    return Err(format!("{}: bad subtractive adaptation", self.id));
                }
            }
        }
        if !matches!(self.adaptation, Adaptation::None) && self.adaptation_provenance.is_empty() {
            return Err(format!("{}: adaptation without provenance", self.id));
        }
        for p in &self.adaptation_provenance {
            p.validate().map_err(|e| format!("{}: {e}", self.id))?;
        }
        Ok(())
    }

    pub fn speculative(&self) -> bool {
        self.ligands.iter().any(|l| l.speculative())
            || self
                .adaptation_provenance
                .iter()
                .any(|p| p.is_speculative())
    }

    /// Evoked rate (Hz) for concentrations `conc(ligand)` (mol m^-3) held
    /// over `dt` seconds. `solutes_present` lists, for contact classes, the
    /// solutes in the touched liquid.
    pub fn evoked(
        &self,
        conc: &dyn Fn(&str) -> f64,
        solutes_present: &[&str],
        st: &mut ReceptorState,
        dt: f64,
    ) -> Option<f64> {
        if self.unknown_if_other_solutes
            && solutes_present
                .iter()
                .any(|s| !self.ligands.iter().any(|l| l.ligand == *s))
        {
            return None;
        }
        match &self.adaptation {
            Adaptation::Subtractive {
                tau_s,
                rho_c_mol_m3,
                rho,
            } => {
                let l = &self.ligands[0];
                let c = conc(&l.ligand);
                let m = low_pass(st, c, dt, *tau_s);
                let r = |x: f64| {
                    self.static_response(&|name: &str| {
                        if name == l.ligand { x } else { conc(name) }
                    })
                };
                let resid = interpolate_hold(rho_c_mol_m3, rho, m);
                Some(r(c) - (1.0 - resid) * r(m))
            }
            Adaptation::Divisive { tau_s, strength } => {
                let drive = self.hill_drive(conc, 1.0);
                let m = low_pass(st, drive, dt, *tau_s);
                let gain = 1.0 / (1.0 + strength * m);
                Some(self.response_with_gain(conc, gain))
            }
            Adaptation::None => Some(self.static_response(conc)),
        }
    }

    fn hill_drive(&self, conc: &dyn Fn(&str) -> f64, gain: f64) -> f64 {
        self.ligands
            .iter()
            .filter_map(|l| match l.response {
                DoseResponse::Hill { k_mol_m3, n, .. } => {
                    Some(gain * (conc(&l.ligand).max(0.0) / k_mol_m3).powf(n))
                }
                _ => None,
            })
            .sum()
    }

    fn response_with_gain(&self, conc: &dyn Fn(&str) -> f64, gain: f64) -> f64 {
        let denom = 1.0 + self.hill_drive(conc, gain);
        let mut r = 0.0;
        for l in &self.ligands {
            let c = conc(&l.ligand).max(0.0);
            match &l.response {
                DoseResponse::Hill {
                    k_mol_m3,
                    n,
                    r_max_hz,
                } => {
                    r += r_max_hz * gain * (c / k_mol_m3).powf(*n) / denom;
                }
                DoseResponse::Points { c_mol_m3, r_hz } => r += interpolate_log(c_mol_m3, r_hz, c),
            }
        }
        r
    }

    /// The unadapted response.
    pub fn static_response(&self, conc: &dyn Fn(&str) -> f64) -> f64 {
        self.response_with_gain(conc, 1.0)
    }
}

fn low_pass(st: &mut ReceptorState, x: f64, dt: f64, tau: f64) -> f64 {
    if !st.started {
        // A neuron starts adapted to the world it wakes in.
        st.m = x;
        st.started = true;
    } else {
        st.m += (x - st.m) * (1.0 - (-dt / tau).exp());
    }
    st.m
}

fn interpolate_hold(cs: &[f64], ys: &[f64], c: f64) -> f64 {
    if c <= cs[0] {
        return ys[0];
    }
    let last = cs.len() - 1;
    if c >= cs[last] {
        return ys[last];
    }
    let lc = c.log10();
    for w in 0..last {
        if c <= cs[w + 1] {
            let (a, b) = (cs[w].log10(), cs[w + 1].log10());
            return ys[w] + (lc - a) / (b - a) * (ys[w + 1] - ys[w]);
        }
    }
    ys[last]
}

/// A table of hand-compiled classes (`data/chem/fly_receptors.json`): every
/// number is a [`Quantity`] with provenance; [`ReceptorFile::classes`]
/// converts them to SI and builds the classes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceptorFile {
    pub schema: String,
    pub comment: String,
    pub classes: Vec<ClassRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassRecord {
    pub id: String,
    pub stimulus: Stimulus,
    pub ligands: Vec<LigandRecord>,
    #[serde(default)]
    pub adaptation: Option<AdaptationRecord>,
    #[serde(default)]
    pub unknown_if_other_solutes: bool,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "model", rename_all = "snake_case", deny_unknown_fields)]
pub enum LigandRecord {
    /// Measured (concentration, evoked rate) points.
    Points {
        ligand: String,
        concentration: Vec<Quantity>,
        evoked: Vec<Quantity>,
    },
    /// One measured anchor: the evoked rate at one concentration. The class
    /// then uses a Hill curve through it with the stated n and with K at the
    /// anchor, so r_max = 2 r_anchor for n = 1; `shape` holds the provenance
    /// of that shape (normally SPECULATIVE).
    Anchor {
        ligand: String,
        concentration: Quantity,
        evoked: Quantity,
        hill_n: Quantity,
        shape: Provenance,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "model", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdaptationRecord {
    Divisive {
        tau: Quantity,
        strength: Quantity,
    },
    Subtractive {
        tau: Quantity,
        background: Vec<Quantity>,
        residual: Vec<Quantity>,
    },
}

/// Converts a concentration quantity to mol m^-3. Gas volume fractions use
/// the ideal gas at the world's temperature and pressure.
///
/// The unit `aw` (water activity, 1 for pure water) passes through unchanged:
/// the water cell's stimulus is the liquid itself.
pub fn concentration_si(q: &Quantity, what: &str, t_k: f64, p_pa: f64) -> Result<f64, String> {
    if q.unit == "aw" {
        return q.si(what, &[("aw", 1.0)]).map_err(|e| e.to_string());
    }
    if let Ok(v) = q.si(what, units::CONCENTRATION) {
        return Ok(v);
    }
    let x = q
        .si(what, units::VOLUME_FRACTION)
        .map_err(|e| e.to_string())?;
    Ok(x * p_pa / (crate::species::GAS_CONSTANT * t_k))
}

impl ReceptorFile {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let f: ReceptorFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if f.schema != "aarnn-chem/receptors/1" {
            return Err(format!("schema {:?}", f.schema));
        }
        Ok(f)
    }

    pub fn bundled_fly() -> Self {
        Self::from_json(include_str!("../../../data/chem/fly_receptors.json"))
            .expect("bundled fly receptor table is valid")
    }

    /// Builds the classes for a world at `t_k`, `p_pa`.
    pub fn classes(&self, t_k: f64, p_pa: f64) -> Result<Vec<ReceptorClass>, String> {
        let mut out = Vec::new();
        for c in &self.classes {
            let mut ligands = Vec::new();
            for l in &c.ligands {
                ligands.push(match l {
                    LigandRecord::Points {
                        ligand,
                        concentration,
                        evoked,
                    } => {
                        let mut cs = Vec::new();
                        let mut rs = Vec::new();
                        let mut prov = Vec::new();
                        for (q, r) in concentration.iter().zip(evoked) {
                            cs.push(concentration_si(q, &c.id, t_k, p_pa)?);
                            rs.push(r.si(&c.id, units::RATE).map_err(|e| e.to_string())?);
                            prov.push(q.provenance.clone());
                            prov.push(r.provenance.clone());
                        }
                        prov.dedup();
                        Ligand {
                            ligand: ligand.clone(),
                            response: DoseResponse::Points {
                                c_mol_m3: cs,
                                r_hz: rs,
                            },
                            provenance: prov,
                        }
                    }
                    LigandRecord::Anchor {
                        ligand,
                        concentration,
                        evoked,
                        hill_n,
                        shape,
                    } => {
                        let k = concentration_si(concentration, &c.id, t_k, p_pa)?;
                        let r = evoked.si(&c.id, units::RATE).map_err(|e| e.to_string())?;
                        let n = hill_n.si(&c.id, units::ONE).map_err(|e| e.to_string())?;
                        Ligand {
                            ligand: ligand.clone(),
                            // (c/K)^n / (1 + (c/K)^n) = 1/2 at c = K.
                            response: DoseResponse::Hill {
                                k_mol_m3: k,
                                n,
                                r_max_hz: 2.0 * r,
                            },
                            provenance: vec![
                                concentration.provenance.clone(),
                                evoked.provenance.clone(),
                                hill_n.provenance.clone(),
                                shape.clone(),
                            ],
                        }
                    }
                });
            }
            let (adaptation, adaptation_provenance) = match &c.adaptation {
                None => (Adaptation::None, vec![]),
                Some(AdaptationRecord::Divisive { tau, strength }) => (
                    Adaptation::Divisive {
                        tau_s: tau.si(&c.id, units::TIME).map_err(|e| e.to_string())?,
                        strength: strength.si(&c.id, units::ONE).map_err(|e| e.to_string())?,
                    },
                    vec![tau.provenance.clone(), strength.provenance.clone()],
                ),
                Some(AdaptationRecord::Subtractive {
                    tau,
                    background,
                    residual,
                }) => {
                    let mut bc = Vec::new();
                    let mut rr = Vec::new();
                    let mut prov = vec![tau.provenance.clone()];
                    for (b, r) in background.iter().zip(residual) {
                        bc.push(concentration_si(b, &c.id, t_k, p_pa)?);
                        rr.push(r.si(&c.id, units::ONE).map_err(|e| e.to_string())?);
                        prov.push(b.provenance.clone());
                        prov.push(r.provenance.clone());
                    }
                    prov.dedup();
                    (
                        Adaptation::Subtractive {
                            tau_s: tau.si(&c.id, units::TIME).map_err(|e| e.to_string())?,
                            rho_c_mol_m3: bc,
                            rho: rr,
                        },
                        prov,
                    )
                }
            };
            let class = ReceptorClass {
                id: c.id.clone(),
                stimulus: c.stimulus,
                ligands,
                adaptation,
                adaptation_provenance,
                unknown_if_other_solutes: c.unknown_if_other_solutes,
                notes: c.notes.clone(),
            };
            class.validate()?;
            out.push(class);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Provenance {
        Provenance::Speculative {
            basis: "test".into(),
        }
    }

    #[test]
    fn hill_half_at_k_and_competition() {
        let class = ReceptorClass {
            id: "x".into(),
            stimulus: Stimulus::Air,
            ligands: vec![
                Ligand {
                    ligand: "a".into(),
                    response: DoseResponse::Hill {
                        k_mol_m3: 1.0,
                        n: 1.0,
                        r_max_hz: 100.0,
                    },
                    provenance: vec![spec()],
                },
                Ligand {
                    ligand: "b".into(),
                    response: DoseResponse::Hill {
                        k_mol_m3: 1.0,
                        n: 1.0,
                        r_max_hz: 0.0,
                    },
                    provenance: vec![spec()],
                },
            ],
            adaptation: Adaptation::None,
            adaptation_provenance: vec![],
            unknown_if_other_solutes: false,
            notes: vec![],
        };
        let only_a = class.static_response(&|l| if l == "a" { 1.0 } else { 0.0 });
        assert!((only_a - 50.0).abs() < 1e-12);
        // An antagonist at its K halves the free sites.
        let both = class.static_response(&|_| 1.0);
        assert!((both - 100.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn subtractive_adaptation_returns_to_residual() {
        let class = ReceptorClass {
            id: "co2".into(),
            stimulus: Stimulus::Air,
            ligands: vec![Ligand {
                ligand: "co2".into(),
                response: DoseResponse::Points {
                    c_mol_m3: vec![1.0, 10.0],
                    r_hz: vec![10.0, 70.0],
                },
                provenance: vec![spec()],
            }],
            adaptation: Adaptation::Subtractive {
                tau_s: 1.0,
                rho_c_mol_m3: vec![1.0, 10.0],
                rho: vec![0.0, 0.35],
            },
            adaptation_provenance: vec![spec()],
            unknown_if_other_solutes: false,
            notes: vec![],
        };
        let mut st = ReceptorState::default();
        // Adapted to the background at start: no evoked rate.
        let r0 = class.evoked(&|_| 1.0, &[], &mut st, 0.01).unwrap();
        assert_eq!(r0, 0.0);
        // A step to 10 evokes the full onset difference, then adapts.
        let on = class.evoked(&|_| 10.0, &[], &mut st, 1e-6).unwrap();
        assert!((on - 60.0).abs() < 0.01, "{on}");
        let mut last = on;
        for _ in 0..2000 {
            last = class.evoked(&|_| 10.0, &[], &mut st, 0.01).unwrap();
        }
        assert!((last - 0.35 * 70.0).abs() < 0.1, "{last}");
    }

    #[test]
    fn points_hold_above_and_scale_below() {
        let cs = [1.0, 10.0];
        let ys = [10.0, 70.0];
        assert_eq!(interpolate_log(&cs, &ys, 100.0), 70.0);
        assert_eq!(interpolate_log(&cs, &ys, 0.5), 5.0);
        assert!((interpolate_log(&cs, &ys, 10f64.sqrt()) - 40.0).abs() < 1e-9);
    }
}
