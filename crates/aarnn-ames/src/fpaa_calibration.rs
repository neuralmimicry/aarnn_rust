// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! FPAA calibration (AMES module `fpaa-calibration`).
//!
//! Calibration turns a device instance's measured non-idealities into
//! [`CalibrationParam`]s on the circuit (offset trims, gain corrections) and
//! records them in the phenotype registry.
//!
//! Phase 1: [`SimulatedCalibrator`] measures each analogue integrator's
//! resting output on a simulated device instance with no input and reports
//! the offset it would trim. Real hardware calibration
//! ([`HardwareCalibrator`]) needs an analogue measurement path the Pi.Ka
//! does not provide (only two digital lines per chip reach the Pi) and
//! returns `NotYetSupported`.

use serde::{Deserialize, Serialize};

use crate::biological_reference::NeuronSpec;
use crate::circuit_ir::{CalibrationParam, Circuit, Primitive};
use crate::circuit_simulator::{CircuitSimConfig, simulate};
use crate::error::{AmesError, Result};
use crate::stimulus::{Protocol, Split, Stimulus};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationResult {
    pub calibrator: String,
    pub simulated: bool,
    pub params: Vec<CalibrationParam>,
    /// Somatic resting-potential error before trimming (mV).
    pub soma_rest_error_mv: f64,
}

pub trait Calibrator {
    fn name(&self) -> &'static str;
    fn calibrate(&self, circuit: &Circuit, spec: &NeuronSpec) -> Result<CalibrationResult>;
}

pub struct SimulatedCalibrator {
    pub sim: CircuitSimConfig,
}

impl Calibrator for SimulatedCalibrator {
    fn name(&self) -> &'static str {
        "simulated-offset-trim"
    }

    fn calibrate(&self, circuit: &Circuit, spec: &NeuronSpec) -> Result<CalibrationResult> {
        let quiet = Stimulus {
            id: "calibration-quiet".into(),
            split: Split::Train,
            protocol: Protocol::CurrentStep { amplitude: 0.0 },
            duration_ms: 400.0,
            spikes: Vec::new(),
            currents: Vec::new(),
        };
        let tr = simulate(circuit, spec, &quiet, &self.sim)?;
        let last = |v: &[f32]| v.last().map(|x| f64::from(*x)).unwrap_or(f64::NAN);
        let soma_err = last(&tr.soma_v) - spec.rest_mv;
        let mut params = vec![CalibrationParam {
            block: circuit.probes.soma_v,
            name: "offset-trim".into(),
            value: -soma_err,
            unit: "mV".into(),
        }];
        for (k, p) in circuit.probes.compartments.iter().enumerate() {
            if let Some(b) = p
                && matches!(circuit.blocks[*b].prim, Primitive::Integrator { .. })
                && !params.iter().any(|x| x.block == *b)
            {
                let err = last(&tr.comp_v[k]) - spec.rest_mv;
                params.push(CalibrationParam {
                    block: *b,
                    name: "offset-trim".into(),
                    value: -err,
                    unit: "mV".into(),
                });
            }
        }
        Ok(CalibrationResult {
            calibrator: self.name().into(),
            simulated: true,
            params,
            soma_rest_error_mv: soma_err,
        })
    }
}

/// Calibration against a physical board. Scaffold only.
pub struct HardwareCalibrator {
    pub board: String,
}

impl Calibrator for HardwareCalibrator {
    fn name(&self) -> &'static str {
        "hardware"
    }

    fn calibrate(&self, _: &Circuit, _: &NeuronSpec) -> Result<CalibrationResult> {
        Err(AmesError::unsupported(
            "fpaa-calibration",
            format!(
                "hardware calibration of {} needs an analogue measurement path (external ADC on the \
                 Type-1 output cells) and a programmed device; the Pi.Ka exposes only two digital \
                 lines per chip to the Pi",
                self.board
            ),
        ))
    }
}
