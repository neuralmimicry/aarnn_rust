// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Hardware compiler (AMES module `hardware-compiler`).
//!
//! Translates the vendor-neutral IR into a device configuration. Backends
//! declare their [`SupportLevel`] so AMES never confuses "fully supported"
//! with "needs the vendor tool":
//!
//! - [`SimulatedBackend`] (`full`): placement for the AMES simulator and the
//!   simulated hardware-in-the-loop target.
//! - [`An231e04Backend`] (`needs-vendor-tool`): CAM selection, CAB/chip
//!   placement, clock dividers and I/O-cell assignment, emitted as an Okika
//!   Pi.Ka style manifest per chip. It stops before the bitstream and lists
//!   exactly which steps need AnadigmDesigner2 or manual work: the CAB
//!   configuration-bank bit layout is not public (the user manual documents
//!   framing, device ID, addressing, the bank map and CRC only), and Okika
//!   recommends against generating data files outside its tool.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::circuit_ir::{Circuit, ClockDomain, NonlinearFn, NonlinearImpl, Primitive};
use crate::error::{AmesError, Result};
use crate::resource_estimator::ResourceEstimate;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SupportLevel {
    Full,
    NeedsVendorTool,
    NotSupported,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CamPlacement {
    pub block: String,
    pub chip: u32,
    /// CAB index within the chip (1..=4), op-amp slot packing.
    pub cab: u32,
    pub cam: String,
    pub domain: String,
    pub parameters: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledArtefact {
    pub backend: String,
    pub support: SupportLevel,
    pub chips: u32,
    pub placement: Vec<CamPlacement>,
    pub clocks: Vec<ClockDomain>,
    /// File name -> JSON content (manifests); never vendor binaries.
    pub files: BTreeMap<String, serde_json::Value>,
    pub manual_steps: Vec<String>,
}

pub trait HardwareBackend {
    fn name(&self) -> &'static str;
    fn support(&self) -> SupportLevel;
    fn compile(&self, circuit: &Circuit, est: &ResourceEstimate) -> Result<CompiledArtefact>;
    /// Device configuration bytes, when the backend can produce them.
    fn bitstream(&self, artefact: &CompiledArtefact) -> Result<Vec<u8>>;
}

/// The vendor-neutral analogue module a block maps to (AN231E04 CAM names
/// from the Okika FlexAnalog training material).
pub fn cam_name(circuit: &Circuit, i: usize) -> &'static str {
    let b = &circuit.blocks[i];
    if !b.domain.is_analogue() {
        return "fpga";
    }
    match b.prim {
        Primitive::Integrator { leak_per_ms, .. } => {
            if leak_per_ms > 0.0 {
                "SumFilter/IntegratorHold (lossy sum-integrator)"
            } else {
                "Integrator"
            }
        }
        Primitive::Sum => "SumDiff",
        Primitive::Product => "Multiplier",
        Primitive::Nonlinear { f, implementation } => match (implementation, f) {
            (NonlinearImpl::Lut, _) => "TransferFunction",
            (NonlinearImpl::PiecewiseLinear, NonlinearFn::Rectify) => "RectifierHold",
            (NonlinearImpl::PiecewiseLinear, _) => "GainLimiter",
            (_, NonlinearFn::Square) => "Multiplier (squarer)",
            _ => "Multiplier",
        },
        Primitive::Comparator { .. } => "Comparator",
    }
}

fn place(circuit: &Circuit, est: &ResourceEstimate) -> Vec<CamPlacement> {
    let mut by_id: BTreeMap<&str, u32> = BTreeMap::new();
    for c in &est.per_chip {
        for b in &c.blocks {
            by_id.insert(b.as_str(), c.chip);
        }
    }
    let mut slots: BTreeMap<u32, u32> = BTreeMap::new();
    let mut out = Vec::new();
    for (i, b) in circuit.blocks.iter().enumerate() {
        let chip = by_id.get(b.id.as_str()).copied().unwrap_or(u32::MAX);
        let mut parameters = BTreeMap::new();
        let domain = match b.domain {
            crate::circuit_ir::Domain::Analogue { clock } => {
                parameters.insert("clock".into(), f64::from(clock));
                if let Some(c) = circuit.clocks.get(usize::from(clock)) {
                    parameters.insert("clock_hz".into(), c.f_hw_hz);
                }
                "analogue"
            }
            crate::circuit_ir::Domain::Digital { period_ms, bits } => {
                parameters.insert("period_ms_bio".into(), period_ms);
                parameters.insert("bits".into(), f64::from(bits));
                "digital"
            }
        };
        match b.prim {
            Primitive::Integrator {
                leak_per_ms, rest, ..
            } => {
                parameters.insert("leak_per_ms_bio".into(), leak_per_ms);
                parameters.insert("rest".into(), rest);
            }
            Primitive::Comparator {
                threshold,
                hysteresis,
                ..
            } => {
                parameters.insert("threshold".into(), threshold);
                parameters.insert("hysteresis".into(), hysteresis);
            }
            _ => {}
        }
        for (k, t) in b.inputs.iter().enumerate() {
            parameters.insert(format!("gain{k}"), t.gain);
        }
        parameters.insert("units_per_volt".into(), b.scale.units_per_volt);
        let opamps = match b.prim {
            Primitive::Comparator { .. } => 0,
            _ => 1,
        };
        let slot = slots.entry(chip).or_insert(0);
        let cab = *slot / 2 + 1;
        *slot += opamps;
        out.push(CamPlacement {
            block: b.id.clone(),
            chip,
            cab: if b.domain.is_analogue() { cab } else { 0 },
            cam: cam_name(circuit, i).into(),
            domain: domain.into(),
            parameters,
        });
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct SimulatedBackend;

impl HardwareBackend for SimulatedBackend {
    fn name(&self) -> &'static str {
        "simulated"
    }
    fn support(&self) -> SupportLevel {
        SupportLevel::Full
    }
    fn compile(&self, circuit: &Circuit, est: &ResourceEstimate) -> Result<CompiledArtefact> {
        circuit.validate()?;
        Ok(CompiledArtefact {
            backend: self.name().into(),
            support: self.support(),
            chips: est.chips,
            placement: place(circuit, est),
            clocks: circuit.clocks.clone(),
            files: BTreeMap::new(),
            manual_steps: Vec::new(),
        })
    }
    fn bitstream(&self, _: &CompiledArtefact) -> Result<Vec<u8>> {
        // The simulator consumes the IR directly; there is no bitstream.
        Ok(Vec::new())
    }
}

#[derive(Debug, Clone)]
pub struct An231e04Backend {
    /// Board clock (Pi.Ka local oscillator: 16 MHz).
    pub aclk_hz: f64,
}

impl Default for An231e04Backend {
    fn default() -> Self {
        Self { aclk_hz: 16.0e6 }
    }
}

impl An231e04Backend {
    pub fn manual_steps(chips: u32) -> Vec<String> {
        vec![
            format!(
                "Recreate each of the {chips} chip netlists in AnadigmDesigner2 (distributed by Okika) from ames_chip<N>.manifest.json: CAM types, parameters, clock dividers and I/O cells are listed; AMES cannot emit the .ahf because the CAB configuration-bank bit layout (banks 3-10) is not published (AnadigmApex user manual s5 documents framing, device ID, addressing, bank map and CRC only) and Okika recommends against generating data files outside its tool. The routing and I/O structure therefore comes from the tool; the parameters crates/aarnn-an231 has decoded on hardware (sine oscillator capacitors, Clock0 divider; docs/an231) can then be set without it."
            ),
            "Export one primary-configuration .ahf per chip with the file name given in the manifest (okika_design.expected_ahf) and place it next to the manifest.".into(),
            "Program the board with `pika program <file>.ahf` (crates/aarnn-an231, feature pika: SPI0, CE0 shared, chips chained ADDR1 = 1..4, 16 MHz local oscillator; reset and clock pins stay driven; the configuration is recorded because the Pi.Ka has no readback), or with fpaa/okika/common/pika_loader.py, which writes fpaa/runtime_state.json for the AARNN startup probe.".into(),
            "For reconfigurable-persistent operation, retune decoded parameters live with update frames from crates/aarnn-an231 (BoardState plans the minimal frame; about 25 us per update on the Pi.Ka, no reset). Parameters of CAMs not decoded yet still need AnadigmDesigner2's C reconfiguration code, or a mapping derived by diffing its exports.".into(),
            "Wire inter-chip analogue links and external converters by hand: on the Pi.Ka only channels 3 and 4 have backbone switches between chips, and the Pi sees each chip only through two digital lines (IO5P/IO5N), so membrane trajectories need an external ADC or oscilloscope.".into(),
            "Measure and record offsets, clock-dependent gain and comparator timing per chip (fpaa-calibration) before trusting any fidelity number; AMES hardware numbers are SIMULATED until then.".into(),
        ]
    }
}

impl HardwareBackend for An231e04Backend {
    fn name(&self) -> &'static str {
        "an231e04"
    }
    fn support(&self) -> SupportLevel {
        SupportLevel::NeedsVendorTool
    }
    fn compile(&self, circuit: &Circuit, est: &ResourceEstimate) -> Result<CompiledArtefact> {
        circuit.validate()?;
        if circuit.clocks.is_empty() {
            return Err(AmesError::invalid(
                "circuit has no clock plan; generate it with the AN231E04 device model",
            ));
        }
        let placement = place(circuit, est);
        let mut files = BTreeMap::new();
        for chip in 0..est.chips {
            let cams: Vec<&CamPlacement> = placement
                .iter()
                .filter(|p| p.chip == chip && p.domain == "analogue")
                .collect();
            let usage = est.per_chip.get(chip as usize).map(|c| c.usage);
            files.insert(
                format!("ames_chip{chip}.manifest.json"),
                serde_json::json!({
                    "id": format!("{}_chip{chip}", circuit.variant),
                    "title": format!("AMES {} chip {chip}", circuit.name),
                    "analog_class": "ames_generated",
                    "okika_design": {
                        "expected_ahf": format!("ames_{}_chip{chip}.ahf", circuit.variant),
                        "export_profile": {
                            "container": "single_file",
                            "configuration_type": "primary",
                            "data_block_terminator": "standard"
                        },
                        "pika": {"clock_source": "local_16mhz", "spi_hz": 32000000, "max_xfer_bytes": 4096, "addr1": chip + 1},
                        "stages": cams.iter().map(|c| format!("CAB{} {} ({})", c.cab, c.cam, c.block)).collect::<Vec<_>>(),
                        "limitations": [
                            "generated by AMES from a SIMULATED resource model; CAM capacitor counts are assumed",
                            "bitstream must be produced by the vendor tool"
                        ]
                    },
                    "ames": {
                        "reference_id": circuit.reference_id,
                        "time_scale": circuit.time_scale,
                        "clocks": circuit.clocks,
                        "usage": usage,
                        "cams": cams,
                    }
                }),
            );
        }
        Ok(CompiledArtefact {
            backend: self.name().into(),
            support: self.support(),
            chips: est.chips,
            placement,
            clocks: circuit.clocks.clone(),
            files,
            manual_steps: Self::manual_steps(est.chips),
        })
    }
    fn bitstream(&self, artefact: &CompiledArtefact) -> Result<Vec<u8>> {
        Err(AmesError::NeedsVendorTool {
            backend: "an231e04",
            steps: artefact.manual_steps.clone(),
        })
    }
}
