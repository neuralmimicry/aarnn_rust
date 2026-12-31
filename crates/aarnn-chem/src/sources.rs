// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! What animals and the open air put into a chemistry world
//! (`data/chem/fly_sources.json`), each number with its provenance.

use crate::provenance::{Provenance, Quantity, units};
use crate::species::{GAS_CONSTANT, SpeciesTable};
use serde::{Deserialize, Serialize};

/// Molar volume of an ideal gas at STP (273.15 K, 101325 Pa), m^3/mol.
fn stp_molar_volume() -> f64 {
    GAS_CONSTANT * 273.15 / 101_325.0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmbientRecord {
    pub species: String,
    pub concentration: Quantity,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmissionRecord {
    pub id: String,
    pub species: String,
    pub rate: Quantity,
}

/// A patch held at the saturated vapour of its species, releasing as a sphere
/// of `radius` in still air: q = 4 pi D r (c_sat - c).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaturatedSurfaceRecord {
    pub id: String,
    pub species: String,
    pub radius: Quantity,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcesFile {
    pub schema: String,
    pub comment: String,
    pub ambient: Vec<AmbientRecord>,
    pub emissions: Vec<EmissionRecord>,
    pub saturated_surfaces: Vec<SaturatedSurfaceRecord>,
}

/// One source in SI units.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Resolved {
    pub id: String,
    pub species: String,
    pub value: f64,
    pub provenance: String,
    pub speculative: bool,
}

/// The sources of a world at one temperature and pressure, in SI units.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ResolvedSources {
    /// Concentration outside the animals, mol m^-3.
    pub ambient: Vec<Resolved>,
    /// Release rate of one animal, mol s^-1.
    pub emissions: Vec<Resolved>,
    /// Source radius, m.
    pub saturated_surfaces: Vec<Resolved>,
}

fn resolved(id: &str, species: &str, value: f64, p: &Provenance) -> Resolved {
    Resolved {
        id: id.to_string(),
        species: species.to_string(),
        value,
        provenance: p.label(),
        speculative: p.is_speculative(),
    }
}

impl SourcesFile {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let f: SourcesFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if f.schema != "aarnn-chem/sources/1" {
            return Err(format!("schema {:?}", f.schema));
        }
        Ok(f)
    }

    pub fn bundled_fly() -> Self {
        Self::from_json(include_str!("../../../data/chem/fly_sources.json"))
            .expect("bundled fly source table is valid")
    }

    /// Converts to SI for a world at `t_k`, `p_pa`; refuses a record without
    /// provenance, with an unexpected unit, or for a species the table lacks.
    pub fn resolve(
        &self,
        species: &SpeciesTable,
        t_k: f64,
        p_pa: f64,
    ) -> Result<ResolvedSources, String> {
        let mut out = ResolvedSources {
            ambient: vec![],
            emissions: vec![],
            saturated_surfaces: vec![],
        };
        for a in &self.ambient {
            species.get(&a.species).map_err(|e| e.to_string())?;
            let c = crate::receptor::concentration_si(&a.concentration, &a.species, t_k, p_pa)?;
            out.ambient.push(resolved(
                &a.species,
                &a.species,
                c,
                &a.concentration.provenance,
            ));
        }
        for e in &self.emissions {
            let sp = species.get(&e.species).map_err(|e| e.to_string())?;
            // mg/h needs the molar mass; uL/h the STP molar volume.
            let per_mass = 1e-6 / 3600.0 / species.molar_mass(sp).map_err(|e| e.to_string())?;
            let per_volume = 1e-9 / 3600.0 / stp_molar_volume();
            let rate = e
                .rate
                .si(
                    &e.id,
                    &[
                        ("mol s-1", 1.0),
                        ("mg h-1", per_mass),
                        ("uL h-1 (STP)", per_volume),
                    ],
                )
                .map_err(|e| e.to_string())?;
            out.emissions
                .push(resolved(&e.id, &e.species, rate, &e.rate.provenance));
        }
        for s in &self.saturated_surfaces {
            species.get(&s.species).map_err(|e| e.to_string())?;
            let r = s
                .radius
                .si(&s.id, units::LENGTH)
                .map_err(|e| e.to_string())?;
            out.saturated_surfaces
                .push(resolved(&s.id, &s.species, r, &s.radius.provenance));
        }
        Ok(out)
    }
}

/// The saturated vapour concentration of a species (mol m^-3) at the
/// temperature its vapour pressure was measured at, or `None` without one.
/// Water uses its saturation curve at `t_k`.
pub fn saturated_vapour(species: &SpeciesTable, id: &str, t_k: f64) -> Result<Option<f64>, String> {
    if id == "h2o" {
        let p = crate::species::water_saturation_pressure(t_k);
        return Ok(Some(p / (GAS_CONSTANT * t_k)));
    }
    let sp = species.get(id).map_err(|e| e.to_string())?;
    Ok(species
        .vapour_pressure(sp)
        .map_err(|e| e.to_string())?
        .map(|(p, t)| p / (GAS_CONSTANT * t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fly_sources_resolve_to_si() {
        let sp = SpeciesTable::bundled();
        let s = SourcesFile::bundled_fly()
            .resolve(&sp, 298.15, 101_325.0)
            .unwrap();
        // 425.63 ppm of 40.87 mol m^-3.
        assert!(
            (s.ambient[0].value - 0.017_397).abs() < 5e-6,
            "{}",
            s.ambient[0].value
        );
        // 3.23 uL/h at STP and 0.0617 mg/h.
        let of = |id: &str| s.emissions.iter().find(|e| e.id == id).unwrap().value;
        assert!(
            (of("fly_co2") / 4.003e-11 - 1.0).abs() < 1e-3,
            "{:e}",
            of("fly_co2")
        );
        assert!(
            (of("fly_water") / 9.514e-10 - 1.0).abs() < 1e-3,
            "{:e}",
            of("fly_water")
        );
        assert!(s.saturated_surfaces[0].speculative && !s.emissions[0].speculative);
        assert!((s.saturated_surfaces[0].value - 1e-4).abs() < 1e-18);
        // cVA's saturated vapour: 4.1e-4 Pa at 298.15 K.
        let c = saturated_vapour(&sp, "cva", 298.15).unwrap().unwrap();
        assert!((c / 1.654e-7 - 1.0).abs() < 1e-3, "{c:e}");
    }
}
