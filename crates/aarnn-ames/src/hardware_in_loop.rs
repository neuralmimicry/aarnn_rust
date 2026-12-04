// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Hardware-in-the-loop (AMES module `hardware-in-loop`).
//!
//! A [`HilTarget`] is programmed with a compiled circuit, stimulated with an
//! AMES stimulus and returns a measured [`Trace`]. The fidelity evaluator
//! treats measured and simulated traces the same way.
//!
//! - [`SimulatedHil`]: wraps the switched-capacitor simulator. Every trace
//!   it returns is SIMULATED and is labelled so in reports and registry
//!   records.
//! - [`PikaHil`]: the Okika Pi.Ka (4 x AN231E04) on a Raspberry Pi. Not yet
//!   supported. The estate has one candidate board (inventory host
//!   `crowpi2`); see docs/ames/gap-assessment.md for what was found and what
//!   programming and measurement still need.

use serde::{Deserialize, Serialize};

use crate::biological_reference::NeuronSpec;
use crate::circuit_ir::Circuit;
use crate::circuit_simulator::{CircuitSimConfig, simulate};
use crate::electrophysiology_model::Trace;
use crate::error::{AmesError, Result};
use crate::hardware_compiler::CompiledArtefact;
use crate::stimulus::Stimulus;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HilInfo {
    pub target: String,
    pub simulated: bool,
    pub device_serials: Vec<String>,
}

pub trait HilTarget {
    fn info(&self) -> HilInfo;
    fn program(&mut self, artefact: &CompiledArtefact, circuit: &Circuit) -> Result<()>;
    fn run(&mut self, spec: &NeuronSpec, stimulus: &Stimulus) -> Result<Trace>;
}

pub struct SimulatedHil {
    pub config: CircuitSimConfig,
    circuit: Option<Circuit>,
}

impl SimulatedHil {
    pub fn new(config: CircuitSimConfig) -> Self {
        Self {
            config,
            circuit: None,
        }
    }
}

impl HilTarget for SimulatedHil {
    fn info(&self) -> HilInfo {
        HilInfo {
            target: "simulated".into(),
            simulated: true,
            device_serials: vec![format!("sim-mismatch-{}", self.config.mismatch_seed)],
        }
    }

    fn program(&mut self, _artefact: &CompiledArtefact, circuit: &Circuit) -> Result<()> {
        circuit.validate()?;
        self.circuit = Some(circuit.clone());
        Ok(())
    }

    fn run(&mut self, spec: &NeuronSpec, stimulus: &Stimulus) -> Result<Trace> {
        let c = self
            .circuit
            .as_ref()
            .ok_or_else(|| AmesError::invalid("simulated HIL target is not programmed"))?;
        simulate(c, spec, stimulus, &self.config)
    }
}

/// Okika Pi.Ka over SSH/SPI. Scaffold only.
pub struct PikaHil {
    pub host: String,
}

impl HilTarget for PikaHil {
    fn info(&self) -> HilInfo {
        HilInfo {
            target: format!("pika@{}", self.host),
            simulated: false,
            device_serials: Vec::new(),
        }
    }

    fn program(&mut self, artefact: &CompiledArtefact, _: &Circuit) -> Result<()> {
        if artefact.files.is_empty() {
            return Err(AmesError::invalid("artefact has no chip manifests"));
        }
        Err(AmesError::NeedsVendorTool {
            backend: "pika",
            steps: artefact.manual_steps.clone(),
        })
    }

    fn run(&mut self, _: &NeuronSpec, _: &Stimulus) -> Result<Trace> {
        Err(AmesError::unsupported(
            "hardware-in-loop",
            format!(
                "stimulating and measuring a Pi.Ka on {} needs: vendor-tool .ahf images, an event \
                 driver that pulses the Type-2 input cells with sub-10 us timing, and an external \
                 ADC for membrane probes (the Pi only sees IO5P/IO5N digital lines)",
                self.host
            ),
        ))
    }
}
