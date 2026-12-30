// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Chemical species and their physical properties.
//!
//! The values live in `data/chem/species.json`, each with its provenance.
//! Diffusivities in air are the measured preferred values of Tang et al.
//! (2015) where they exist and are otherwise computed with the Fuller method
//! as Tang et al. (2014) state it; both scale with T^1.75. Water vapour
//! saturation comes from Wagner & Pruss (1993).

use crate::provenance::{Provenance, ProvenanceError, Quantity, units};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Boltzmann constant times the Avogadro constant, both exact in the SI since
/// 2019 (BIPM SI Brochure, 9th edition, Table 1:
/// https://www.bipm.org/en/publications/si-brochure).
pub const GAS_CONSTANT: f64 = 1.380_649e-23 * 6.022_140_76e23;
/// One standard atmosphere in Pa (exact by definition, SI Brochure Table 8).
pub const STANDARD_ATMOSPHERE: f64 = 101_325.0;
/// Reference temperature of the Tang et al. (2015) preferred values (Eq. 10:
/// D(298) = D(T) 298^1.75 / T^1.75).
pub const TANG_REFERENCE_K: f64 = 298.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeciesFile {
    pub schema: String,
    pub comment: String,
    pub bath_gas: BathGas,
    pub fuller: Fuller,
    pub atomic_weights: BTreeMap<String, Quantity>,
    pub species: Vec<SpeciesRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BathGas {
    pub name: String,
    pub molar_mass: Quantity,
    pub fuller_volume: Quantity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fuller {
    pub coefficient: Quantity,
    pub temperature_exponent: Quantity,
    pub ring_correction: Quantity,
    pub atomic_volumes: BTreeMap<String, Quantity>,
    pub accuracy_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VapourPressure {
    pub pressure: Quantity,
    pub temperature: Quantity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeciesRecord {
    pub id: String,
    pub name: String,
    pub cas: String,
    pub formula: String,
    #[serde(default)]
    pub aromatic_rings: u32,
    /// Measured D*p at 298 K.
    #[serde(default)]
    pub diffusivity_pressure_298: Option<Quantity>,
    /// A molecular diffusion volume that replaces the atomic sum (H2O, O2).
    #[serde(default)]
    pub fuller_volume: Option<Quantity>,
    #[serde(default)]
    pub henry_hcp_298: Option<Quantity>,
    #[serde(default)]
    pub henry_temperature: Option<Quantity>,
    #[serde(default)]
    pub vapour_pressure: Option<VapourPressure>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SpeciesError {
    Parse(String),
    Provenance(String, ProvenanceError),
    Formula(String),
    Unknown(String),
    Missing(String),
}

impl fmt::Display for SpeciesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpeciesError::Parse(e) => write!(f, "species table: {e}"),
            SpeciesError::Provenance(what, e) => write!(f, "{what}: {e}"),
            SpeciesError::Formula(e) => write!(f, "formula: {e}"),
            SpeciesError::Unknown(id) => write!(f, "unknown species {id:?}"),
            SpeciesError::Missing(what) => write!(f, "missing value: {what}"),
        }
    }
}

impl std::error::Error for SpeciesError {}

/// Parses a Hill formula such as `C4H8O2` into element counts.
pub fn parse_formula(formula: &str) -> Result<BTreeMap<String, u32>, SpeciesError> {
    let mut out = BTreeMap::new();
    let b = formula.as_bytes();
    let mut i = 0;
    if b.is_empty() {
        return Err(SpeciesError::Formula("empty formula".into()));
    }
    while i < b.len() {
        if !b[i].is_ascii_uppercase() {
            return Err(SpeciesError::Formula(format!("{formula:?} at {i}")));
        }
        let mut j = i + 1;
        while j < b.len() && b[j].is_ascii_lowercase() {
            j += 1;
        }
        let el = &formula[i..j];
        let mut k = j;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        let n: u32 = if k == j {
            1
        } else {
            formula[j..k]
                .parse()
                .map_err(|_| SpeciesError::Formula(format!("{formula:?}: bad count")))?
        };
        *out.entry(el.to_string()).or_insert(0) += n;
        i = k;
    }
    Ok(out)
}

/// A species ready for a world: SI values and the provenance of each.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedSpecies {
    pub id: String,
    pub molar_mass_kg_mol: f64,
    /// Diffusivity in air at the world's temperature and pressure, m^2 s^-1.
    pub diffusivity_m2_s: f64,
    pub diffusivity_provenance: Provenance,
}

/// The loaded, validated species table.
#[derive(Debug, Clone)]
pub struct SpeciesTable {
    pub file: SpeciesFile,
}

fn q(what: &str, x: &Quantity, u: &[(&str, f64)]) -> Result<f64, SpeciesError> {
    x.si(what, u)
        .map_err(|e| SpeciesError::Provenance(what.to_string(), e))
}

impl SpeciesTable {
    pub fn from_json(text: &str) -> Result<Self, SpeciesError> {
        let file: SpeciesFile =
            serde_json::from_str(text).map_err(|e| SpeciesError::Parse(e.to_string()))?;
        let t = SpeciesTable { file };
        t.validate()?;
        Ok(t)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, SpeciesError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| SpeciesError::Parse(format!("{}: {e}", path.display())))?;
        Self::from_json(&text)
    }

    /// The table shipped in the repository (`data/chem/species.json`).
    pub fn bundled() -> Self {
        Self::from_json(include_str!("../../../data/chem/species.json"))
            .expect("bundled species table is valid")
    }

    fn validate(&self) -> Result<(), SpeciesError> {
        let f = &self.file;
        if f.schema != "aarnn-chem/species/1" {
            return Err(SpeciesError::Parse(format!("schema {:?}", f.schema)));
        }
        q("air molar mass", &f.bath_gas.molar_mass, units::MOLAR_MASS)?;
        q("air Fuller volume", &f.bath_gas.fuller_volume, units::ONE)?;
        q("Fuller coefficient", &f.fuller.coefficient, units::ONE)?;
        q(
            "Fuller T exponent",
            &f.fuller.temperature_exponent,
            units::ONE,
        )?;
        q(
            "Fuller ring correction",
            &f.fuller.ring_correction,
            units::ONE,
        )?;
        for (el, v) in &f.fuller.atomic_volumes {
            q(&format!("Fuller volume {el}"), v, units::ONE)?;
        }
        for (el, v) in &f.atomic_weights {
            q(&format!("atomic weight {el}"), v, units::MOLAR_MASS)?;
        }
        let mut seen = std::collections::BTreeSet::new();
        for s in &f.species {
            if !seen.insert(s.id.clone()) {
                return Err(SpeciesError::Parse(format!("duplicate id {}", s.id)));
            }
            let w = |x: &str| format!("{} {x}", s.id);
            if let Some(d) = &s.diffusivity_pressure_298 {
                q(&w("D*p"), d, units::DIFFUSIVITY_PRESSURE)?;
            }
            if let Some(v) = &s.fuller_volume {
                q(&w("Fuller volume"), v, units::ONE)?;
            }
            if let Some(h) = &s.henry_hcp_298 {
                q(&w("Henry Hcp"), h, units::HENRY)?;
            }
            if let Some(h) = &s.henry_temperature {
                q(&w("Henry T"), h, units::HENRY_TEMP)?;
            }
            if let Some(vp) = &s.vapour_pressure {
                q(&w("vapour pressure"), &vp.pressure, units::PRESSURE)?;
                q(&w("vapour pressure T"), &vp.temperature, units::TEMPERATURE)?;
            }
            // Every species must resolve a molar mass and a diffusion volume.
            self.molar_mass(s)?;
            self.diffusion_volume(s)?;
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<&SpeciesRecord, SpeciesError> {
        self.file
            .species
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| SpeciesError::Unknown(id.to_string()))
    }

    pub fn by_cas(&self, cas: &str) -> Option<&SpeciesRecord> {
        self.file.species.iter().find(|s| s.cas == cas)
    }

    /// Molar mass from the formula and the standard atomic weights, kg/mol.
    pub fn molar_mass(&self, s: &SpeciesRecord) -> Result<f64, SpeciesError> {
        let mut m = 0.0;
        for (el, n) in parse_formula(&s.formula)? {
            let w = self.file.atomic_weights.get(&el).ok_or_else(|| {
                SpeciesError::Missing(format!("atomic weight of {el} ({})", s.id))
            })?;
            m += n as f64 * q("atomic weight", w, units::MOLAR_MASS)?;
        }
        Ok(m)
    }

    /// Fuller diffusion volume: the molecular value when given, else the sum
    /// of atomic volumes plus the ring correction (Tang 2014 Eq. 9, Tang 2015
    /// p.5587).
    pub fn diffusion_volume(&self, s: &SpeciesRecord) -> Result<f64, SpeciesError> {
        if let Some(v) = &s.fuller_volume {
            return q("Fuller volume", v, units::ONE);
        }
        let f = &self.file.fuller;
        let mut v = 0.0;
        for (el, n) in parse_formula(&s.formula)? {
            let a = f.atomic_volumes.get(&el).ok_or_else(|| {
                SpeciesError::Missing(format!("Fuller volume of {el} ({})", s.id))
            })?;
            v += n as f64 * q("Fuller volume", a, units::ONE)?;
        }
        v += s.aromatic_rings as f64 * q("ring correction", &f.ring_correction, units::ONE)?;
        Ok(v)
    }

    /// Pressure-normalised diffusivity D*p in air (Pa m^2 s^-1) at `t_k`, with
    /// its provenance.
    pub fn diffusivity_pressure(
        &self,
        s: &SpeciesRecord,
        t_k: f64,
    ) -> Result<(f64, Provenance), SpeciesError> {
        let f = &self.file.fuller;
        let exp = q("Fuller T exponent", &f.temperature_exponent, units::ONE)?;
        if let Some(d) = &s.diffusivity_pressure_298 {
            let dp = q("D*p", d, units::DIFFUSIVITY_PRESSURE)?;
            let scaled = dp * (t_k / TANG_REFERENCE_K).powf(exp);
            let prov = Provenance::Derived {
                method: format!("measured D*p at 298 K scaled by (T/298)^{exp} (Tang 2015 Eq. 10)"),
                inputs: vec![d.provenance.label()],
            };
            return Ok((scaled, prov));
        }
        let coef = q("Fuller coefficient", &f.coefficient, units::ONE)?;
        let ma = self.molar_mass(s)? * 1e3; // g/mol, as in Tang Eq. 7
        let mb = q(
            "air molar mass",
            &self.file.bath_gas.molar_mass,
            units::MOLAR_MASS,
        )? * 1e3;
        let va = self.diffusion_volume(s)?;
        let vb = q(
            "air Fuller volume",
            &self.file.bath_gas.fuller_volume,
            units::ONE,
        )?;
        let mab = 2.0 / (1.0 / ma + 1.0 / mb);
        let torr_cm2 = coef * t_k.powf(exp) / (mab.sqrt() * (va.cbrt() + vb.cbrt()).powi(2));
        let dp = torr_cm2 * units::DIFFUSIVITY_PRESSURE[1].1;
        Ok((
            dp,
            Provenance::Computed {
                method: format!(
                    "Fuller method (Tang 2014 Eq. 7-9): V_A = {va:.2}, V_air = {vb}, m_A = {ma:.3} g/mol; \
                     Tang report Fuller within 10 % for most organics, 30 % for inorganics"
                ),
                source: "doi:10.5194/acp-14-9233-2014".into(),
            },
        ))
    }

    /// Resolves a species for a world at temperature `t_k` and pressure `p_pa`.
    pub fn resolve(&self, id: &str, t_k: f64, p_pa: f64) -> Result<ResolvedSpecies, SpeciesError> {
        let s = self.get(id)?;
        let (dp, prov) = self.diffusivity_pressure(s, t_k)?;
        Ok(ResolvedSpecies {
            id: id.to_string(),
            molar_mass_kg_mol: self.molar_mass(s)?,
            diffusivity_m2_s: dp / p_pa,
            diffusivity_provenance: prov,
        })
    }

    /// Saturation vapour pressure (Pa) at its stated temperature (K). Water
    /// uses Wagner & Pruss at any temperature instead.
    pub fn vapour_pressure(&self, s: &SpeciesRecord) -> Result<Option<(f64, f64)>, SpeciesError> {
        match &s.vapour_pressure {
            None => Ok(None),
            Some(vp) => Ok(Some((
                q("vapour pressure", &vp.pressure, units::PRESSURE)?,
                q("vapour pressure T", &vp.temperature, units::TEMPERATURE)?,
            ))),
        }
    }
}

/// Saturation vapour pressure of water over liquid water, Pa, for 273.16 K
/// to 647.096 K: the IAPWS saturation-pressure equation of Wagner & Pruss
/// 1993 (doi:10.1063/1.555926), ln(p/pc) = (Tc/T)(a1 tau + a2 tau^1.5 +
/// a3 tau^3 + a4 tau^3.5 + a5 tau^4 + a6 tau^7.5), tau = 1 - T/Tc.
pub fn water_saturation_pressure(t_k: f64) -> f64 {
    const TC: f64 = 647.096;
    const PC: f64 = 22.064e6;
    const A: [f64; 6] = [
        -7.859_517_83,
        1.844_082_59,
        -11.786_649_7,
        22.680_741_1,
        -15.961_871_9,
        1.801_225_02,
    ];
    let tau = 1.0 - t_k / TC;
    let s = A[0] * tau
        + A[1] * tau.powf(1.5)
        + A[2] * tau.powi(3)
        + A[3] * tau.powf(3.5)
        + A[4] * tau.powi(4)
        + A[5] * tau.powf(7.5);
    PC * (TC / t_k * s).exp()
}

/// SIMPOL.1 groups used here (Pankow & Asher 2008, doi:10.5194/acp-8-2773-2008,
/// Table 5, B1..B4 per group; Eq. 8: b_k(T) = B1/T + B2 + B3 T + B4 ln T).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimpolGroup {
    /// k = 1: number of carbon atoms.
    Carbon,
    /// k = 5: non-aromatic C=C.
    CarbonCarbonDouble,
    /// k = 11: ester.
    Ester,
}

const SIMPOL_B0: [f64; 4] = [-4.269_38e2, 2.892_23e-1, 4.420_57e-3, 2.928_46e-1];

fn simpol_b(g: SimpolGroup) -> [f64; 4] {
    match g {
        SimpolGroup::Carbon => [-4.112_48e2, 8.969_19e-1, -2.486_07e-3, 1.403_12e-1],
        SimpolGroup::CarbonCarbonDouble => [5.733_35e0, 1.697_64e-2, -6.289_57e-4, 7.554_34e-3],
        SimpolGroup::Ester => [-3.933_45e2, -9.517_78e-1, -2.190_71e-3, 3.058_43e-1],
    }
}

/// SIMPOL.1 liquid vapour pressure estimate in Pa (Eq. 6: log10 p_L[atm] =
/// sum_k nu_k b_k(T), nu_0 = 1). The paper's fit sigma is 0.34 log10 units.
/// Used as a cross-check only.
pub fn simpol1_pressure_pa(t_k: f64, groups: &[(SimpolGroup, u32)]) -> f64 {
    let b = |c: [f64; 4]| c[0] / t_k + c[1] + c[2] * t_k + c[3] * t_k.ln();
    let mut log10_atm = b(SIMPOL_B0);
    for (g, n) in groups {
        log10_atm += *n as f64 * b(simpol_b(*g));
    }
    10f64.powf(log10_atm) * STANDARD_ATMOSPHERE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_table_loads_and_every_value_has_provenance() {
        let t = SpeciesTable::bundled();
        assert!(t.file.species.len() >= 15);
        for s in &t.file.species {
            let (dp, prov) = t.diffusivity_pressure(s, 298.15).unwrap();
            assert!(dp > 0.0, "{}", s.id);
            prov.validate().unwrap();
        }
    }

    #[test]
    fn fuller_reproduces_tang_estimates() {
        // Tang 2015 Table 3 lists the Fuller estimate De next to each
        // measurement: ethyl acetate 67, methyl acetate 76, propyl acetate
        // 60, ethyl butyrate 56, ethanol 94 (Torr cm^2 s^-1 at 298 K).
        let t = SpeciesTable::bundled();
        for (id, de) in [
            ("ethyl_acetate", 67.0),
            ("methyl_acetate", 76.0),
            ("propyl_acetate", 60.0),
            ("ethyl_butyrate", 56.0),
            ("ethanol", 94.0),
            ("hexanol", 57.0),
            ("octanol", 49.0),
        ] {
            let mut s = t.get(id).unwrap().clone();
            s.diffusivity_pressure_298 = None;
            let (dp, _) = t.diffusivity_pressure(&s, 298.0).unwrap();
            let torr = dp / units::DIFFUSIVITY_PRESSURE[1].1;
            assert!(
                (torr - de).abs() <= 1.0,
                "{id}: Fuller {torr:.1} vs Tang De {de}"
            );
        }
    }

    #[test]
    fn measured_values_override_fuller() {
        let t = SpeciesTable::bundled();
        let r = t
            .resolve("ethyl_acetate", 298.0, STANDARD_ATMOSPHERE)
            .unwrap();
        // 67 Torr cm^2/s -> 67/760 cm^2/s at 1 atm.
        assert!((r.diffusivity_m2_s - 67.0 / 760.0 * 1e-4).abs() < 1e-12);
    }

    #[test]
    fn water_saturation_matches_iapws_values() {
        // The widely tabulated IAPWS saturation pressures: 3169.9 Pa at 25 C
        // and 2339.2 Pa at 20 C.
        let p25 = water_saturation_pressure(298.15);
        let p20 = water_saturation_pressure(293.15);
        assert!((p25 - 3169.9).abs() / 3169.9 < 1e-3, "{p25}");
        assert!((p20 - 2339.2).abs() / 2339.2 < 1e-3, "{p20}");
    }

    #[test]
    fn simpol_cross_check_for_cva() {
        // b0 at 293.15 K is 1.79 in Pankow & Asher Table 6.
        let b0 = SIMPOL_B0[0] / 293.15
            + SIMPOL_B0[1]
            + SIMPOL_B0[2] * 293.15
            + SIMPOL_B0[3] * 293.15f64.ln();
        assert!((b0 - 1.79).abs() < 0.01, "{b0}");
        let p = simpol1_pressure_pa(
            298.15,
            &[
                (SimpolGroup::Carbon, 20),
                (SimpolGroup::CarbonCarbonDouble, 1),
                (SimpolGroup::Ester, 1),
            ],
        );
        let t = SpeciesTable::bundled();
        let (proxy, _) = t.vapour_pressure(t.get("cva").unwrap()).unwrap().unwrap();
        let ratio = p / proxy;
        // The proxy and SIMPOL.1 agree within 2 sigma (0.68 log10 units).
        assert!(
            ratio.log10().abs() < 0.68,
            "SIMPOL {p:e} Pa vs proxy {proxy:e} Pa"
        );
    }

    #[test]
    fn formula_parser() {
        let f = parse_formula("C20H38O2").unwrap();
        assert_eq!(f["C"], 20);
        assert_eq!(f["H"], 38);
        assert_eq!(f["O"], 2);
        assert!(parse_formula("c2").is_err());
    }
}
