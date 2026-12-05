// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use crate::aer::AerEvent;
use crate::hardware::gpio::GpioBackend;
use crate::hardware::software_kernel::{SoftwareKernel, SoftwareKernelEngine};
use crate::hardware::spi::SpiBackend;
use crate::routing::SynapseEndpoint;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{debug, info, warn};

#[derive(Debug, Clone)]
pub enum StimulateResult {
    HardwarePulse {
        line: String,
        pulse_width_ns: u32,
        value: u32,
    },
    SoftwareKernel {
        kernel: SoftwareKernel,
        output_value: f64,
        delay_ns: u32,
        reason: String,
    },
}

/// True for the Pi.Ka lines wired to an FPAA's IO5 pad (FPAAn_IO5P/N).
/// On the Pi.Ka those pads are FPAA outputs in Okika's designs (Quick Start
/// "IO5 P output of FPAA0"), so the host must only ever read them: driving
/// one against a configured output cell is bus contention.
pub fn is_fpaa_output_line(line: &str) -> bool {
    let l = line.to_ascii_uppercase();
    l.contains("FPAA") && l.contains("IO5")
}

pub struct PikaHat {
    pub fpaa_count: u8,
    pub gpio: Arc<dyn GpioBackend>,
    pub spi: Arc<dyn SpiBackend>,
    pub software_kernels: SoftwareKernelEngine,
    pub force_software_fallback: bool,
    /// FPAA IO5 lines declared as input cells (see `HardwareConfig`).
    pub fpaa_input_lines: Vec<String>,
    /// `pika` tool for status-pin detection and programming (optional).
    pub pika_cli: Option<String>,
    fpaa_available: AtomicBool,
}

impl PikaHat {
    pub fn new(
        fpaa_count: u8,
        gpio: Arc<dyn GpioBackend>,
        spi: Arc<dyn SpiBackend>,
        force_software_fallback: bool,
    ) -> Self {
        Self {
            fpaa_count,
            gpio,
            spi,
            software_kernels: SoftwareKernelEngine::default(),
            force_software_fallback,
            fpaa_input_lines: Vec::new(),
            pika_cli: None,
            fpaa_available: AtomicBool::new(false),
        }
    }

    /// Declare IO5 lines that the loaded configuration makes inputs.
    pub fn with_fpaa_input_lines(mut self, lines: Vec<String>) -> Self {
        self.fpaa_input_lines = lines;
        self
    }

    /// Use the `pika` tool at `cli` for detection and programming.
    pub fn with_pika_cli(mut self, cli: Option<String>) -> Self {
        self.pika_cli = cli;
        self
    }

    /// May the bridge drive `line`? Never for an FPAA output pad.
    pub fn may_drive(&self, line: &str) -> bool {
        !is_fpaa_output_line(line)
            || self
                .fpaa_input_lines
                .iter()
                .any(|l| l.eq_ignore_ascii_case(line))
    }
}

impl PikaHat {
    pub async fn detect_fpaa(&self) -> bool {
        if self.force_software_fallback {
            self.fpaa_available.store(false, Ordering::Relaxed);
            warn!("FPAA software fallback forced by node configuration");
            return false;
        }
        if let Some(cli) = self.pika_cli.as_deref() {
            // The Pi.Ka's status pins say whether the chips are out of reset,
            // clocked (ERR_B high) and configured (ACTIVATE high); an SPI
            // write only proves the spidev node exists.
            let ready = match crate::hardware::pika_cli::status(cli).await {
                Ok(status) => status.ready(),
                Err(err) => {
                    warn!(error = %err, "pika status failed");
                    false
                }
            };
            self.fpaa_available.store(ready, Ordering::Relaxed);
            if ready {
                info!(
                    fpaa_count = self.fpaa_count,
                    "Pi.Ka status pins: FPAAs configured and clocked"
                );
            } else {
                warn!(
                    "Pi.Ka status pins: FPAAs not configured; local actions will use software kernels"
                );
            }
            return ready;
        }

        match self.spi.probe_device().await {
            Ok(()) => {
                self.fpaa_available.store(true, Ordering::Relaxed);
                info!(
                    fpaa_count = self.fpaa_count,
                    "FPAA transport probe succeeded"
                );
                true
            }
            Err(err) => {
                self.fpaa_available.store(false, Ordering::Relaxed);
                warn!(
                    error = %err,
                    "FPAA transport probe failed; local actions will use software kernels"
                );
                false
            }
        }
    }

    pub fn fpaa_available(&self) -> bool {
        self.fpaa_available.load(Ordering::Relaxed)
    }

    pub fn mark_fpaa_unavailable(&self) {
        self.fpaa_available.store(false, Ordering::Relaxed);
    }

    /// Primary-configure every FPAA on the board from one .ahf that holds
    /// all chips' frames (a primary configuration resets the whole board).
    pub async fn configure_fpaas(&self, ahf_paths: &[PathBuf]) -> anyhow::Result<()> {
        let [path] = ahf_paths else {
            anyhow::bail!(
                "configure_fpaas needs exactly one .ahf with every chip's frame (programming resets all {} FPAAs), got {}",
                self.fpaa_count,
                ahf_paths.len()
            );
        };
        let Some(cli) = self.pika_cli.as_deref() else {
            anyhow::bail!(
                "configuring {} needs hardware.pika_cli (the pika tool from crates/aarnn-an231)",
                path.display()
            );
        };
        let report = crate::hardware::pika_cli::program(cli, path).await?;
        self.fpaa_available.store(true, Ordering::Relaxed);
        info!(fpaa_count = self.fpaa_count, report = %report, "FPAAs configured");
        Ok(())
    }

    pub async fn stimulate_endpoint(
        &self,
        endpoint: &SynapseEndpoint,
        event: &AerEvent,
    ) -> anyhow::Result<StimulateResult> {
        if self.fpaa_available() {
            if let Some(line) = endpoint.gpio_line.as_deref().filter(|l| !self.may_drive(l)) {
                warn!(
                    line = line,
                    "refusing to drive an FPAA output line (IO5 is an output pad on the Pi.Ka); using the software kernel"
                );
            } else if let Some(line) = endpoint.gpio_line.as_deref() {
                let width = endpoint
                    .pulse_width_ns
                    .unwrap_or_else(|| event.pulse_width_ns.max(1));
                match self.gpio.emit_pulse(line, width, event.value).await {
                    Ok(()) => {
                        return Ok(StimulateResult::HardwarePulse {
                            line: line.to_string(),
                            pulse_width_ns: width,
                            value: event.value,
                        });
                    }
                    Err(err) => {
                        warn!(
                            line = line,
                            error = %err,
                            "hardware stimulation failed; switching to software fallback"
                        );
                        self.mark_fpaa_unavailable();
                    }
                }
            } else {
                debug!(
                    endpoint_type = ?endpoint.endpoint_type,
                    "FPAA marked available but endpoint has no GPIO line; falling back to software kernel"
                );
            }
        }

        let result = self.software_kernels.execute_endpoint(endpoint, event);
        info!(
            kernel = ?result.kernel,
            synapse_id = %event.synapse_id,
            output_value = result.output_value,
            delay_ns = result.delay_ns,
            "software kernel fulfilled local stimulus"
        );
        Ok(StimulateResult::SoftwareKernel {
            kernel: result.kernel,
            output_value: result.output_value,
            delay_ns: result.delay_ns,
            reason: "fpaa_unavailable".to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{PikaHat, StimulateResult};
    use crate::aer::{AerEvent, AerFlags, SynapseId};
    use crate::hardware::gpio_mock::MockGpioBackend;
    use crate::hardware::software_kernel::SoftwareKernel;
    use crate::hardware::spi_mock::MockSpiBackend;
    use crate::routing::endpoint_table::{EndpointRoute, EndpointType};
    use crate::routing::synapse_table::SynapseEndpoint;
    use std::sync::Arc;

    fn endpoint(kernel: Option<SoftwareKernel>) -> SynapseEndpoint {
        SynapseEndpoint {
            endpoint_id: None,
            endpoint_type: EndpointType::DendriteBouton,
            location: None,
            node_slot: 0,
            fpaa_index: Some(0),
            neuron_id: Some(1),
            bouton_id: Some(2),
            io_name: None,
            route: EndpointRoute::LocalSameFpaa,
            weight: Some(1.0),
            delay_ns: None,
            pulse_width_ns: Some(5_000),
            gpio_line: Some("FPAA0_IN1P".to_string()),
            gpio_mask: None,
            software_kernel: kernel,
        }
    }

    fn event() -> AerEvent {
        AerEvent {
            synapse_id: SynapseId(0x5001_0002_0000_1234),
            flags: AerFlags::empty(),
            value: 1,
            event_time_ns: 1,
            pulse_width_ns: 5_000,
            ttl: 8,
            source_node_slot: 0,
            sequence: 1,
        }
    }

    #[tokio::test]
    async fn hardware_pulse_used_when_fpaa_probe_succeeds() {
        let gpio = Arc::new(MockGpioBackend::default());
        let spi = Arc::new(MockSpiBackend::default());
        let hat = PikaHat::new(4, gpio.clone(), spi, false);
        assert!(hat.detect_fpaa().await);
        let result = hat
            .stimulate_endpoint(&endpoint(None), &event())
            .await
            .unwrap();
        assert!(matches!(result, StimulateResult::HardwarePulse { .. }));
        assert_eq!(gpio.pulses().len(), 1);
    }

    #[tokio::test]
    async fn software_kernel_used_when_fpaa_probe_fails() {
        let gpio = Arc::new(MockGpioBackend::default());
        let spi = Arc::new(MockSpiBackend::with_probe_ok(false));
        let hat = PikaHat::new(4, gpio, spi, false);
        assert!(!hat.detect_fpaa().await);
        let result = hat
            .stimulate_endpoint(
                &endpoint(Some(SoftwareKernel::ShortTermPlasticity)),
                &event(),
            )
            .await
            .unwrap();
        assert!(matches!(
            result,
            StimulateResult::SoftwareKernel {
                kernel: SoftwareKernel::ShortTermPlasticity,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn fpaa_output_lines_are_never_driven_unless_declared_inputs() {
        let gpio = Arc::new(MockGpioBackend::default());
        let spi = Arc::new(MockSpiBackend::default());
        let hat = PikaHat::new(4, gpio, spi, false);
        assert!(hat.detect_fpaa().await);
        let mut ep = endpoint(Some(SoftwareKernel::SynapticFilter));
        ep.gpio_line = Some("FPAA0_IO5P".to_string());
        let result = hat.stimulate_endpoint(&ep, &event()).await.unwrap();
        assert!(
            matches!(result, StimulateResult::SoftwareKernel { .. }),
            "{result:?}"
        );
        assert!(
            hat.fpaa_available(),
            "refusing a line is not an FPAA failure"
        );
        // Declared input cell: allowed.
        let hat = hat.with_fpaa_input_lines(vec!["fpaa0_io5p".to_string()]);
        let result = hat.stimulate_endpoint(&ep, &event()).await.unwrap();
        assert!(
            matches!(result, StimulateResult::HardwarePulse { .. }),
            "{result:?}"
        );
        assert!(super::is_fpaa_output_line("FPAA3_IO5N"));
        assert!(!super::is_fpaa_output_line("FPAA0_IN1P"));
    }
}
