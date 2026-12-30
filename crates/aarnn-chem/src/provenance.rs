// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Provenance for every parameter.
//!
//! A value enters the model only with a record of where it came from. The
//! loaders refuse a value without one, and refuse a unit they do not expect.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Where a value came from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Provenance {
    /// Measured and reported in a primary source. `source` is a DOI
    /// (`doi:...`) or a URL; `locator` names the table, figure, page or
    /// equation.
    Measured { source: String, locator: String },
    /// Derived from sourced inputs by a stated method.
    Derived { method: String, inputs: Vec<String> },
    /// Computed with a published method (`source`).
    Computed { method: String, source: String },
    /// A biologically or physically plausible choice that no source measures,
    /// with its basis. Reported as SPECULATIVE wherever it is used.
    Speculative { basis: String },
}

impl Provenance {
    /// Checks that the record is complete.
    pub fn validate(&self) -> Result<(), ProvenanceError> {
        let nonempty = |what: &'static str, s: &str| {
            if s.trim().is_empty() {
                Err(ProvenanceError::Empty(what))
            } else {
                Ok(())
            }
        };
        match self {
            Provenance::Measured { source, locator } => {
                check_source(source)?;
                nonempty("locator", locator)
            }
            Provenance::Derived { method, inputs } => {
                nonempty("method", method)?;
                if inputs.is_empty() {
                    return Err(ProvenanceError::Empty("inputs"));
                }
                for i in inputs {
                    nonempty("input", i)?;
                }
                Ok(())
            }
            Provenance::Computed { method, source } => {
                nonempty("method", method)?;
                check_source(source)
            }
            Provenance::Speculative { basis } => nonempty("basis", basis),
        }
    }

    pub fn is_speculative(&self) -> bool {
        matches!(self, Provenance::Speculative { .. })
    }

    /// A short label for reports: `measured doi:...`, `SPECULATIVE: ...`.
    pub fn label(&self) -> String {
        match self {
            Provenance::Measured { source, locator } => format!("measured {source} ({locator})"),
            Provenance::Derived { method, .. } => format!("derived: {method}"),
            Provenance::Computed { method, source } => format!("computed: {method} ({source})"),
            Provenance::Speculative { basis } => format!("SPECULATIVE: {basis}"),
        }
    }
}

fn check_source(source: &str) -> Result<(), ProvenanceError> {
    let s = source.trim();
    let ok = (s.starts_with("doi:10.") && s.len() > 8) || s.starts_with("https://");
    if ok {
        Ok(())
    } else {
        Err(ProvenanceError::BadSource(source.to_string()))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProvenanceError {
    Empty(&'static str),
    BadSource(String),
    Unit {
        what: String,
        expected: String,
        found: String,
    },
    NotFinite(String),
}

impl fmt::Display for ProvenanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProvenanceError::Empty(what) => write!(f, "provenance has an empty {what}"),
            ProvenanceError::BadSource(s) => {
                write!(f, "source {s:?} is neither doi:10.... nor an https:// URL")
            }
            ProvenanceError::Unit {
                what,
                expected,
                found,
            } => write!(f, "{what}: unit {found:?}, expected one of {expected}"),
            ProvenanceError::NotFinite(what) => write!(f, "{what}: value is not finite"),
        }
    }
}

impl std::error::Error for ProvenanceError {}

/// A number with its unit, its provenance and, when the source gives one, its
/// uncertainty (same unit; a standard error or deviation as the source states
/// in `uncertainty_kind`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quantity {
    pub value: f64,
    pub unit: String,
    pub provenance: Provenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Quantity {
    pub fn new(value: f64, unit: &str, provenance: Provenance) -> Self {
        Quantity {
            value,
            unit: unit.to_string(),
            provenance,
            uncertainty: None,
            uncertainty_kind: None,
            note: None,
        }
    }

    /// Validates the provenance and the value, and returns the value in SI
    /// after checking the unit is one of `units` (name, factor to SI).
    pub fn si(&self, what: &str, units: &[(&str, f64)]) -> Result<f64, ProvenanceError> {
        self.provenance.validate()?;
        if !self.value.is_finite() {
            return Err(ProvenanceError::NotFinite(what.to_string()));
        }
        for (u, factor) in units {
            if self.unit == *u {
                return Ok(self.value * factor);
            }
        }
        Err(ProvenanceError::Unit {
            what: what.to_string(),
            expected: units
                .iter()
                .map(|(u, _)| format!("{u:?}"))
                .collect::<Vec<_>>()
                .join(", "),
            found: self.unit.clone(),
        })
    }
}

/// Unit tables (name, factor to the SI unit named in the constant).
pub mod units {
    /// To m^2 s^-1.
    pub const DIFFUSIVITY: &[(&str, f64)] = &[("m2 s-1", 1.0), ("cm2 s-1", 1e-4)];
    /// Pressure-normalised diffusivity D*p, to Pa m^2 s^-1. Tang et al.
    /// report D*p in Torr cm^2 s^-1 (1 Torr = 101325/760 Pa).
    pub const DIFFUSIVITY_PRESSURE: &[(&str, f64)] = &[
        ("Pa m2 s-1", 1.0),
        ("Torr cm2 s-1", 101_325.0 / 760.0 * 1e-4),
        ("atm cm2 s-1", 101_325.0 * 1e-4),
    ];
    /// To Pa.
    pub const PRESSURE: &[(&str, f64)] = &[
        ("Pa", 1.0),
        ("kPa", 1e3),
        ("mmHg", 101_325.0 / 760.0),
        ("Torr", 101_325.0 / 760.0),
        ("atm", 101_325.0),
    ];
    /// To m.
    pub const LENGTH: &[(&str, f64)] = &[("m", 1.0), ("mm", 1e-3), ("um", 1e-6)];
    /// To K.
    pub const TEMPERATURE: &[(&str, f64)] = &[("K", 1.0)];
    /// Henry's law solubility Hcp, to mol m^-3 Pa^-1.
    pub const HENRY: &[(&str, f64)] = &[("mol m-3 Pa-1", 1.0)];
    /// d ln H / d(1/T), to K.
    pub const HENRY_TEMP: &[(&str, f64)] = &[("K", 1.0)];
    /// To mol m^-3 (1 mol/L = 1000 mol m^-3).
    pub const CONCENTRATION: &[(&str, f64)] = &[
        ("mol m-3", 1.0),
        ("mol L-1", 1e3),
        ("mmol L-1", 1.0),
        ("mM", 1.0),
        ("M", 1e3),
    ];
    /// To spikes s^-1.
    pub const RATE: &[(&str, f64)] = &[("Hz", 1.0), ("spikes s-1", 1.0)];
    /// To s.
    pub const TIME: &[(&str, f64)] = &[("s", 1.0), ("ms", 1e-3)];
    /// To s^-1.
    pub const INVERSE_TIME: &[(&str, f64)] = &[("s-1", 1.0)];
    /// Dimensionless.
    pub const ONE: &[(&str, f64)] = &[("1", 1.0)];
    /// Volume fraction in air (a gas mixed in air), to 1.
    pub const VOLUME_FRACTION: &[(&str, f64)] = &[("1", 1.0), ("%", 1e-2), ("ppm", 1e-6)];
    /// To mol s^-1.
    pub const MOLAR_RATE: &[(&str, f64)] = &[("mol s-1", 1.0)];
    /// To kg mol^-1.
    pub const MOLAR_MASS: &[(&str, f64)] = &[("kg mol-1", 1.0), ("g mol-1", 1e-3)];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_missing_or_bad_sources() {
        let bad = Provenance::Measured {
            source: "Smith 2001".into(),
            locator: "Table 1".into(),
        };
        assert!(bad.validate().is_err());
        let empty = Provenance::Speculative { basis: " ".into() };
        assert!(empty.validate().is_err());
        let ok = Provenance::Measured {
            source: "doi:10.5194/acp-15-5585-2015".into(),
            locator: "Table 2".into(),
        };
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn unit_checked_conversion() {
        let q = Quantity::new(
            67.0,
            "Torr cm2 s-1",
            Provenance::Measured {
                source: "doi:10.5194/acp-15-5585-2015".into(),
                locator: "Table 3".into(),
            },
        );
        let dp = q
            .si("ethyl acetate D*p", units::DIFFUSIVITY_PRESSURE)
            .unwrap();
        // 67 Torr cm^2/s at 1 atm is 0.0882 cm^2/s.
        let d = dp / 101_325.0;
        assert!((d - 67.0 / 760.0 * 1e-4).abs() < 1e-15);
        assert!(q.si("x", units::PRESSURE).is_err());
    }
}
