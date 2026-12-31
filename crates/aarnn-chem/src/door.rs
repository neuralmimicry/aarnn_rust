// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Fly ORN tuning from the DoOR-derived tables in `data/chem/door/`.
//!
//! The tables are CC BY-SA 4.0 (derived from DoOR.data 2.0, Muench & Galizia
//! 2016, doi:10.1038/srep21841); this code is MIT and only reads them.
//!
//! A DoOR spike dataset gives one evoked rate per receptor and odour at a
//! nominal dilution in the odour cartridge (10^-2 v/v for most). This module
//! turns that single point into a single-site binding curve:
//! - air concentration at the dilution d: c = d p_sat / (R T) kappa (Raoult's
//!   law with the volume fraction for the mole fraction; kappa, the
//!   dilution on the way to the antenna, is SPECULATIVE = 1);
//! - fractional activation f = dr / r_sat with r_sat the dataset's largest
//!   response (DoOR's response range), capped below 1;
//! - K = c (1 - f) / f for n = 1, and r_max = r_sat.
//!
//! Inhibitory responses use the measured point with K at the reference
//! concentration. An EC50 dataset (log dilution) sets K directly. Datasets
//! with no stated concentration are not used.

use crate::csv;
use crate::provenance::{Provenance, Quantity, units};
use crate::receptor::{Adaptation, DoseResponse, Ligand, ReceptorClass, Stimulus};
use crate::species::{GAS_CONSTANT, SpeciesTable};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DOOR_SOURCE: &str = "doi:10.1038/srep21841";

#[derive(Clone, Debug, PartialEq)]
pub struct DoorReceptor {
    pub receptor: String,
    pub sensillum: String,
    pub osn: String,
    pub glomerulus: String,
    pub co_receptor: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DoorDataset {
    pub dataset: String,
    pub data_type: String,
    pub concentration: String,
    pub sfr_subtracted: String,
    pub doi: String,
    pub range_min: Option<f64>,
    pub range_max: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DoorValue {
    pub receptor: String,
    pub inchikey: String,
    pub cas: String,
    pub odor: String,
    pub dataset: String,
    pub value: f64,
    pub disagrees_with_consensus: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct DoorData {
    pub receptors: Vec<DoorReceptor>,
    pub datasets: BTreeMap<String, DoorDataset>,
    pub values: Vec<DoorValue>,
}

/// The repository's copy (for builds run from the source tree).
pub fn default_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/chem/door")
}

fn opt(s: &str) -> Option<f64> {
    if s.is_empty() || s == "NA" {
        None
    } else {
        s.parse().ok()
    }
}

fn table(dir: &Path, name: &str) -> Result<Vec<BTreeMap<String, String>>, String> {
    let p = dir.join(name);
    let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    csv::records(&csv::parse(&text, b',')?)
}

impl DoorData {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let mut d = DoorData::default();
        for r in table(dir, "door_receptors.csv")? {
            d.receptors.push(DoorReceptor {
                receptor: r["receptor"].clone(),
                sensillum: r["sensillum"].clone(),
                osn: r["osn"].clone(),
                glomerulus: r["glomerulus"].clone(),
                co_receptor: r["co_receptor"].clone(),
            });
        }
        for r in table(dir, "door_datasets.csv")? {
            d.datasets.insert(
                r["dataset"].clone(),
                DoorDataset {
                    dataset: r["dataset"].clone(),
                    data_type: r["data_type"].clone(),
                    concentration: r["concentration"].clone(),
                    sfr_subtracted: r["sfr_subtracted"].clone(),
                    doi: r["doi"].clone(),
                    range_min: opt(&r["range_min"]),
                    range_max: opt(&r["range_max"]),
                },
            );
        }
        for r in table(dir, "door_orn_values.csv")? {
            d.values.push(DoorValue {
                receptor: r["receptor"].clone(),
                inchikey: r["inchikey"].clone(),
                cas: r["cas"].clone(),
                odor: r["odor_name"].clone(),
                dataset: r["dataset"].clone(),
                value: r["value"]
                    .parse()
                    .map_err(|_| format!("bad value {:?}", r["value"]))?,
                disagrees_with_consensus: match r["disagrees_with_consensus"].as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                },
            });
        }
        Ok(d)
    }

    pub fn receptor(&self, name: &str) -> Option<&DoorReceptor> {
        self.receptors.iter().find(|r| r.receptor == name)
    }

    /// The spontaneous rate a dataset reports for a receptor (its SFR row).
    pub fn sfr(&self, receptor: &str, dataset: &str) -> Option<f64> {
        self.values
            .iter()
            .find(|v| v.receptor == receptor && v.dataset == dataset && v.inchikey == "SFR")
            .map(|v| v.value)
    }
}

/// A dataset's nominal odour dilution (v/v), if stated as 10^-k.
pub fn nominal_dilution(concentration: &str) -> Option<f64> {
    let s = concentration.trim();
    let rest = s.strip_prefix("10^")?;
    let exp: String = rest
        .chars()
        .take_while(|c| *c == '-' || c.is_ascii_digit())
        .collect();
    let e: i32 = exp.parse().ok()?;
    Some(10f64.powi(e))
}

/// The SPECULATIVE choices of the derivation, each with its basis.
#[derive(Clone, Debug)]
pub struct DeriveOptions {
    pub kappa: Quantity,
    pub f_cap: Quantity,
    pub hill_n: Quantity,
    pub adapt_tau: Quantity,
    pub adapt_strength: Quantity,
}

impl Default for DeriveOptions {
    fn default() -> Self {
        let s = |v: f64, unit: &str, basis: &str| {
            Quantity::new(
                v,
                unit,
                Provenance::Speculative {
                    basis: basis.to_string(),
                },
            )
        };
        DeriveOptions {
            kappa: s(
                1.0,
                "1",
                "the odour reaches the antenna at the cartridge headspace concentration; the delivery dilution of each rig is not stated in DoOR",
            ),
            f_cap: s(
                0.95,
                "1",
                "numerical cap on the fractional activation so that a response at the dataset's maximum still gives a finite K",
            ),
            hill_n: s(
                1.0,
                "1",
                "single-site binding (Hill coefficient 1); DoOR's single-concentration data cannot fit a slope",
            ),
            adapt_tau: s(
                0.79,
                "s",
                "1/beta with beta = 1.26 s-1 of the ab3A gain-control model of Gorur-Shandilya et al. 2017 (doi:10.7554/eLife.27670), applied to every DoOR class",
            ),
            adapt_strength: s(
                1.0,
                "1",
                "the gain halves when the adapted drive equals the receptor's half-activation; Gorur-Shandilya et al. 2017 measure Weber-law gain (exponent -1) but not this scale",
            ),
        }
    }
}

/// What the derivation used and what it left out.
#[derive(Clone, Debug, Default)]
pub struct DeriveReport {
    /// (receptor, species, datasets used)
    pub used: Vec<(String, String, Vec<String>)>,
    /// (receptor, species, reason)
    pub skipped: Vec<(String, String, String)>,
    /// Receptors with no usable pair: they stay at their baseline.
    pub no_source: Vec<String>,
}

struct Point {
    dataset: String,
    k: Option<f64>,
    r_max: Option<f64>,
    inhibitory: Option<f64>,
}

/// Builds one ORN class per DoOR receptor that has at least one usable
/// (odour, dataset) pair among the species with a sourced vapour pressure.
pub fn derive_orn_classes(
    door: &DoorData,
    species: &SpeciesTable,
    opts: &DeriveOptions,
) -> Result<(Vec<ReceptorClass>, DeriveReport), String> {
    let kappa = opts
        .kappa
        .si("kappa", units::ONE)
        .map_err(|e| e.to_string())?;
    let cap = opts
        .f_cap
        .si("f cap", units::ONE)
        .map_err(|e| e.to_string())?;
    let n = opts
        .hill_n
        .si("hill n", units::ONE)
        .map_err(|e| e.to_string())?;
    let tau = opts
        .adapt_tau
        .si("adapt tau", units::TIME)
        .map_err(|e| e.to_string())?;
    let strength = opts
        .adapt_strength
        .si("adapt strength", units::ONE)
        .map_err(|e| e.to_string())?;
    let mut report = DeriveReport::default();
    let mut classes = Vec::new();
    for rec in &door.receptors {
        let mut ligands = Vec::new();
        for sp in &species.file.species {
            let Some((p_sat, t_vp)) = species.vapour_pressure(sp).map_err(|e| e.to_string())?
            else {
                continue;
            };
            let rows: Vec<&DoorValue> = door
                .values
                .iter()
                .filter(|v| v.receptor == rec.receptor && v.cas == sp.cas)
                .collect();
            if rows.is_empty() {
                continue;
            }
            let headspace = p_sat / (GAS_CONSTANT * t_vp) * kappa;
            let mut pts = Vec::new();
            let mut ec50_k = Vec::new();
            for v in &rows {
                let Some(ds) = door.datasets.get(&v.dataset) else {
                    continue;
                };
                if ds.data_type == "EC50" {
                    // -log10 dilution at half-maximal response.
                    ec50_k.push((v.dataset.clone(), 10f64.powf(-v.value) * headspace));
                    continue;
                }
                if ds.data_type != "spikes" {
                    continue;
                }
                let Some(d) = nominal_dilution(&ds.concentration) else {
                    report.skipped.push((
                        rec.receptor.clone(),
                        sp.id.clone(),
                        format!("{}: no stated concentration", v.dataset),
                    ));
                    continue;
                };
                let dr = match ds.sfr_subtracted.as_str() {
                    "yes" => v.value,
                    "no" => match door.sfr(&rec.receptor, &v.dataset) {
                        Some(sfr) => v.value - sfr,
                        None => {
                            report.skipped.push((
                                rec.receptor.clone(),
                                sp.id.clone(),
                                format!("{}: absolute rate without a spontaneous rate", v.dataset),
                            ));
                            continue;
                        }
                    },
                    other => {
                        report.skipped.push((
                            rec.receptor.clone(),
                            sp.id.clone(),
                            format!("{}: spontaneous subtraction {other:?}", v.dataset),
                        ));
                        continue;
                    }
                };
                let Some(r_sat) = ds.range_max.filter(|m| *m > 0.0) else {
                    continue;
                };
                let c_ref = d * headspace;
                if dr > 0.0 {
                    let f = (dr / r_sat).min(cap);
                    pts.push(Point {
                        dataset: v.dataset.clone(),
                        k: Some(c_ref * (1.0 - f) / f),
                        r_max: Some(r_sat),
                        inhibitory: None,
                    });
                } else if dr < 0.0 {
                    pts.push(Point {
                        dataset: v.dataset.clone(),
                        k: Some(c_ref),
                        r_max: None,
                        inhibitory: Some(dr),
                    });
                }
            }
            let exc: Vec<&Point> = pts.iter().filter(|p| p.inhibitory.is_none()).collect();
            let inh: Vec<&Point> = pts.iter().filter(|p| p.inhibitory.is_some()).collect();
            if !exc.is_empty() && !inh.is_empty() {
                report.skipped.push((
                    rec.receptor.clone(),
                    sp.id.clone(),
                    "datasets disagree on the sign of the response".into(),
                ));
                continue;
            }
            let geo = |ks: &[f64]| (ks.iter().map(|k| k.ln()).sum::<f64>() / ks.len() as f64).exp();
            let (k, r_max, used): (f64, f64, Vec<String>) = if !exc.is_empty() {
                let ks: Vec<f64> = exc.iter().filter_map(|p| p.k).collect();
                let rs: Vec<f64> = exc.iter().filter_map(|p| p.r_max).collect();
                let mut used: Vec<String> = exc.iter().map(|p| p.dataset.clone()).collect();
                let mut k = geo(&ks);
                if !ec50_k.is_empty() {
                    let e: Vec<f64> = ec50_k.iter().map(|x| x.1).collect();
                    k = geo(&e);
                    used.extend(ec50_k.iter().map(|x| x.0.clone()));
                }
                (k, rs.iter().sum::<f64>() / rs.len() as f64, used)
            } else if !inh.is_empty() {
                let ks: Vec<f64> = inh.iter().filter_map(|p| p.k).collect();
                let drs: Vec<f64> = inh.iter().filter_map(|p| p.inhibitory).collect();
                let mean = drs.iter().sum::<f64>() / drs.len() as f64;
                (
                    geo(&ks),
                    2.0 * mean,
                    inh.iter().map(|p| p.dataset.clone()).collect(),
                )
            } else {
                if rows.iter().any(|v| {
                    door.datasets
                        .get(&v.dataset)
                        .map(|d| d.data_type == "spikes")
                        .unwrap_or(false)
                }) {
                    report.skipped.push((
                        rec.receptor.clone(),
                        sp.id.clone(),
                        "no usable spike response".into(),
                    ));
                }
                continue;
            };
            let dois: Vec<String> = used
                .iter()
                .map(|d| {
                    let doi = door
                        .datasets
                        .get(d)
                        .map(|x| x.doi.clone())
                        .unwrap_or_default();
                    if doi.is_empty() {
                        format!("{d} (via DoOR)")
                    } else {
                        format!("{d} doi:{doi} (via DoOR)")
                    }
                })
                .collect();
            let mut inputs = vec![format!(
                "DoOR.data 2.0 {DOOR_SOURCE}, CC BY-SA 4.0, data/chem/door/door_orn_values.csv"
            )];
            inputs.extend(dois);
            inputs.push(format!(
                "{} vapour pressure: {}",
                sp.id,
                sp.vapour_pressure
                    .as_ref()
                    .map(|v| v.pressure.provenance.label())
                    .unwrap_or_default()
            ));
            let prov = vec![
                Provenance::Derived {
                    method: "single-point binding curve from a DoOR spike response at the dataset's nominal dilution (aarnn-chem door.rs)".into(),
                    inputs,
                },
                opts.kappa.provenance.clone(),
                opts.f_cap.provenance.clone(),
                opts.hill_n.provenance.clone(),
                Provenance::Speculative {
                    basis: "every ORN class saturates at the largest response its dataset holds for any class and odour; DoOR has no saturating dose for most classes".into(),
                },
            ];
            report
                .used
                .push((rec.receptor.clone(), sp.id.clone(), used.clone()));
            ligands.push(Ligand {
                ligand: sp.id.clone(),
                response: DoseResponse::Hill {
                    k_mol_m3: k,
                    n,
                    r_max_hz: r_max,
                },
                provenance: prov,
            });
        }
        if ligands.is_empty() {
            report.no_source.push(rec.receptor.clone());
            continue;
        }
        let class = ReceptorClass {
            id: rec.receptor.clone(),
            stimulus: Stimulus::Air,
            ligands,
            adaptation: Adaptation::Divisive {
                tau_s: tau,
                strength,
            },
            adaptation_provenance: vec![
                opts.adapt_tau.provenance.clone(),
                opts.adapt_strength.provenance.clone(),
            ],
            unknown_if_other_solutes: false,
            notes: vec![format!(
                "DoOR receptor {} ({} {}, glomerulus {})",
                rec.receptor, rec.sensillum, rec.osn, rec.glomerulus
            )],
        };
        class.validate()?;
        classes.push(class);
    }
    Ok((classes, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dilution_parser() {
        assert_eq!(nominal_dilution("10^-2"), Some(0.01));
        assert_eq!(nominal_dilution("10^-2 -  (vol/vol)"), Some(0.01));
        assert_eq!(nominal_dilution(""), None);
    }

    #[test]
    fn derives_from_the_repository_tables() {
        let dir = default_dir();
        if !dir.join("door_orn_values.csv").exists() {
            return;
        }
        let door = DoorData::load(&dir).unwrap();
        let species = SpeciesTable::bundled();
        let (classes, report) =
            derive_orn_classes(&door, &species, &DeriveOptions::default()).unwrap();
        // Or42b (ab1A) responds strongly to ethyl acetate in several
        // datasets at 10^-2.
        let or42b = classes.iter().find(|c| c.id == "Or42b").expect("Or42b");
        let ea = or42b
            .ligands
            .iter()
            .find(|l| l.ligand == "ethyl_acetate")
            .expect("ethyl acetate");
        match ea.response {
            DoseResponse::Hill {
                k_mol_m3, r_max_hz, ..
            } => {
                assert!(k_mol_m3 > 0.0 && r_max_hz > 100.0);
            }
            _ => panic!(),
        }
        assert!(classes.len() >= 20, "{} classes", classes.len());
        for c in &classes {
            c.validate().unwrap();
            assert!(c.speculative());
        }
        assert!(!report.used.is_empty());
    }
}
