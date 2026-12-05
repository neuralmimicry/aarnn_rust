// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use crate::aer::AerEvent;
use crate::hardware::gpio::GpioBackend;
use crate::hardware::software_kernel::{SoftwareKernel, SoftwareKernelEngine};
use crate::hardware::spi::SpiBackend;
use crate::routing::SynapseEndpoint;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::SocketAddr;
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
///
/// This only looks at the name; [`PikaHat::may_drive`] also checks the
/// offset the line resolves to ([`is_fpaa_output_offset`]).
pub fn is_fpaa_output_line(line: &str) -> bool {
    let l = line.to_ascii_uppercase();
    l.contains("FPAA") && l.contains("IO5")
}

/// BCM offsets of the Pi.Ka FPAA IO5 pads, per chip: (IO5P, IO5N).
pub const FPAA_IO5_BCM: [(u32, u32); 4] = [(16, 17), (18, 19), (20, 21), (12, 13)];

/// True for a GPIO offset wired to an FPAA IO5 pad. Checked on any GPIO
/// chip: the 40-pin header is not always gpiochip0 (Raspberry Pi 5 kernels
/// have put it on gpiochip4), so an offset is refused wherever it resolves.
pub fn is_fpaa_output_offset(offset: u32) -> bool {
    FPAA_IO5_BCM
        .iter()
        .any(|&(p, n)| offset == p || offset == n)
}

/// BCM offset of a Pi.Ka pad named `FPAAn_IO5P`/`FPAAn_IO5N` (any case,
/// optionally `GPIO_`-prefixed as in `fpaa_mapping.toml`).
pub fn pika_io5_offset(name: &str) -> Option<u32> {
    let upper = name.trim().to_ascii_uppercase();
    let upper = upper.strip_prefix("GPIO_").unwrap_or(&upper);
    let (chip, pad) = upper.strip_prefix("FPAA")?.split_once("_IO5")?;
    let &(p, n) = FPAA_IO5_BCM.get(chip.parse::<usize>().ok()?)?;
    match pad {
        "P" => Some(p),
        "N" => Some(n),
        _ => None,
    }
}

pub struct PikaHat {
    pub fpaa_count: u8,
    pub gpio: Arc<dyn GpioBackend>,
    pub spi: Arc<dyn SpiBackend>,
    pub software_kernels: SoftwareKernelEngine,
    pub force_software_fallback: bool,
    /// FPAA IO5 lines declared as input cells (see `HardwareConfig`).
    fpaa_input_lines: Vec<String>,
    /// `pika serve` JSON API for status and programming (preferred: it owns
    /// the board, so the CLI only gets "busy" while it runs).
    pub pika_serve: Option<SocketAddr>,
    /// `pika` tool for status-pin detection and programming, used only when
    /// nothing listens at `pika_serve` (optional).
    pub pika_cli: Option<String>,
    fpaa_available: AtomicBool,
    /// `may_drive` verdicts per line: resolving a name can mean scanning
    /// every GPIO chip, which a refused line would otherwise repeat on
    /// every event. Cleared when the declared input lines change.
    drive_verdicts: Mutex<HashMap<String, bool>>,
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
            pika_serve: None,
            pika_cli: None,
            fpaa_available: AtomicBool::new(false),
            drive_verdicts: Mutex::new(HashMap::new()),
        }
    }

    /// Declare IO5 lines that the loaded configuration makes inputs.
    pub fn with_fpaa_input_lines(mut self, lines: Vec<String>) -> Self {
        self.fpaa_input_lines = lines;
        self.drive_verdicts.get_mut().clear();
        self
    }

    /// Use the `pika` tool at `cli` for detection and programming when
    /// `pika serve` is not reachable.
    pub fn with_pika_cli(mut self, cli: Option<String>) -> Self {
        self.pika_cli = cli;
        self
    }

    /// Ask `pika serve` at `addr` first for detection and programming.
    pub fn with_pika_serve(mut self, addr: Option<SocketAddr>) -> Self {
        self.pika_serve = addr;
        self
    }

    /// The GPIO offset a pulse on `line` would drive: the backend's own
    /// resolution (aliases, chip lookups, `16`, `gpiochip0:16`, `BCM16`,
    /// `GPIO16`), else the Pi.Ka pad the name denotes.
    pub fn line_offset(&self, line: &str) -> Option<u32> {
        self.gpio
            .line_offset(line)
            .or_else(|| pika_io5_offset(line))
    }

    /// Is `line` an FPAA IO5 pad, by name or by the offset it resolves to?
    pub fn is_fpaa_output(&self, line: &str) -> bool {
        is_fpaa_output_line(line) || self.line_offset(line).is_some_and(is_fpaa_output_offset)
    }

    /// May the bridge drive `line`? Never for an FPAA output pad, unless
    /// `hardware.fpaa_input_lines` declares that pad an input cell, matched
    /// by name or by the offset both resolve to (so `16`, `BCM16` and
    /// `FPAA0_IO5P` are the same pad).
    pub fn may_drive(&self, line: &str) -> bool {
        if let Some(&verdict) = self.drive_verdicts.lock().get(line) {
            return verdict;
        }
        let verdict = self.decide_drive(line);
        // Cache a refusal always, a permission only once the line resolved:
        // a line that cannot be resolved yet (GPIO chip not ready) must be
        // checked again rather than stay allowed if it later turns out to
        // be an FPAA pad.
        if !verdict || self.line_offset(line).is_some() {
            self.drive_verdicts.lock().insert(line.to_string(), verdict);
        }
        verdict
    }

    fn decide_drive(&self, line: &str) -> bool {
        if !self.is_fpaa_output(line) {
            return true;
        }
        let offset = self.line_offset(line);
        self.fpaa_input_lines.iter().any(|declared| {
            declared.eq_ignore_ascii_case(line)
                || (offset.is_some() && self.line_offset(declared) == offset)
        })
    }

    /// Config-time audit: the lines in `lines` a pulse would be refused on
    /// (FPAA output pads not declared inputs), with their resolved offsets.
    pub fn refused_lines<'a>(
        &self,
        lines: impl IntoIterator<Item = &'a str>,
    ) -> Vec<(String, Option<u32>)> {
        let mut refused: Vec<(String, Option<u32>)> = lines
            .into_iter()
            .filter(|line| !self.may_drive(line))
            .map(|line| (line.to_string(), self.line_offset(line)))
            .collect();
        refused.sort();
        refused.dedup();
        refused
    }

    /// Declared input lines that are not FPAA IO5 pads (the entry does
    /// nothing, which usually means a typo).
    pub fn stray_input_declarations(&self) -> Vec<String> {
        self.fpaa_input_lines
            .iter()
            .filter(|line| !self.is_fpaa_output(line))
            .cloned()
            .collect()
    }
}

impl PikaHat {
    pub async fn detect_fpaa(&self) -> bool {
        if self.force_software_fallback {
            self.fpaa_available.store(false, Ordering::Relaxed);
            warn!("FPAA software fallback forced by node configuration");
            return false;
        }
        // The Pi.Ka's status pins say whether the chips are out of reset,
        // clocked (ERR_B high) and configured (ACTIVATE high); an SPI write
        // only proves the spidev node exists. `pika serve` (which owns the
        // board) is asked first, the `pika` CLI only if serve is not running.
        if self.pika_serve.is_some() || self.pika_cli.is_some() {
            let status =
                crate::hardware::pika_cli::board_status(self.pika_serve, self.pika_cli.as_deref())
                    .await;
            let ready = match status {
                Ok(Some(status)) => {
                    if status.ready {
                        info!(
                            fpaa_count = self.fpaa_count,
                            via = ?status.via,
                            primary = status.primary.as_deref().unwrap_or("unknown"),
                            "Pi.Ka status pins: FPAAs configured and clocked"
                        );
                    } else {
                        warn!(
                            via = ?status.via,
                            pins = ?status.pins,
                            "Pi.Ka status pins: FPAAs not configured; local actions will use software kernels"
                        );
                    }
                    Some(status.ready)
                }
                // Serve not running and no CLI: keep the spidev probe.
                Ok(None) => None,
                Err(err) => {
                    warn!(error = %format!("{err:#}"), "Pi.Ka status query failed; local actions will use software kernels");
                    Some(false)
                }
            };
            if let Some(ready) = ready {
                self.fpaa_available.store(ready, Ordering::Relaxed);
                return ready;
            }
            debug!("pika serve not reachable and no hardware.pika_cli; probing the SPI transport");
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
        let (report, via) = crate::hardware::pika_cli::board_program(
            self.pika_serve,
            self.pika_cli.as_deref(),
            path,
        )
        .await?;
        self.fpaa_available.store(true, Ordering::Relaxed);
        info!(fpaa_count = self.fpaa_count, via = ?via, report = %report, "FPAAs configured");
        Ok(())
    }

    pub async fn stimulate_endpoint(
        &self,
        endpoint: &SynapseEndpoint,
        event: &AerEvent,
    ) -> anyhow::Result<StimulateResult> {
        if self.fpaa_available() {
            // Checked here, just before the pulse, on the offset the backend
            // resolves the line to, not only its name.
            if let Some(line) = endpoint.gpio_line.as_deref().filter(|l| !self.may_drive(l)) {
                warn!(
                    line = line,
                    offset = ?self.line_offset(line),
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
    use crate::hardware::gpio_linux::LinuxGpioBackend;
    use crate::hardware::gpio_mock::MockGpioBackend;
    use crate::hardware::software_kernel::SoftwareKernel;
    use crate::hardware::spi_mock::MockSpiBackend;
    use crate::routing::endpoint_table::{EndpointRoute, EndpointType};
    use crate::routing::synapse_table::SynapseEndpoint;
    use std::collections::HashMap;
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

    /// Lines named by number, chip:offset or Broadcom name that resolve to
    /// an IO5 pad are refused just like the pad names.
    #[tokio::test]
    async fn fpaa_output_offsets_are_refused_whatever_the_line_is_called() {
        let gpio = Arc::new(MockGpioBackend::default());
        let spi = Arc::new(MockSpiBackend::default());
        let hat = PikaHat::new(4, gpio.clone(), spi, false);
        assert!(hat.detect_fpaa().await);
        for line in [
            "16",
            "gpiochip0:16",
            "/dev/gpiochip4:16",
            "BCM16",
            "GPIO16",
            "gpio_17",
            "18",
            "BCM19",
            "20",
            "gpiochip0:21",
            "GPIO12",
            "13",
        ] {
            let mut ep = endpoint(Some(SoftwareKernel::SynapticFilter));
            ep.gpio_line = Some(line.to_string());
            let result = hat.stimulate_endpoint(&ep, &event()).await.unwrap();
            assert!(
                matches!(result, StimulateResult::SoftwareKernel { .. }),
                "{line}: {result:?}"
            );
            assert!(!hat.may_drive(line), "{line}");
        }
        assert!(gpio.pulses().is_empty(), "{:?}", gpio.pulses());
        assert!(hat.fpaa_available());
        // Other header lines still pulse.
        for line in ["22", "BCM5", "gpiochip0:27", "FPAA0_IN1P"] {
            assert!(hat.may_drive(line), "{line}");
        }
        assert_eq!(
            hat.refused_lines(["16", "BCM16", "22", "FPAA2_IO5N"]),
            vec![
                ("16".to_string(), Some(16)),
                ("BCM16".to_string(), Some(16)),
                ("FPAA2_IO5N".to_string(), Some(21)),
            ]
        );
    }

    /// The input-cell opt-in matches the resolved pad, not just the string.
    #[tokio::test]
    async fn declared_input_pads_match_by_resolved_offset() {
        let gpio = Arc::new(MockGpioBackend::default());
        let spi = Arc::new(MockSpiBackend::default());
        let hat = PikaHat::new(4, gpio.clone(), spi, false)
            .with_fpaa_input_lines(vec!["FPAA0_IO5P".to_string(), "BCM13".to_string()]);
        assert!(hat.detect_fpaa().await);
        for line in ["16", "gpiochip0:16", "BCM16", "GPIO16", "fpaa0_io5p"] {
            assert!(hat.may_drive(line), "{line}");
        }
        for line in ["17", "FPAA0_IO5N", "GPIO18", "12"] {
            assert!(!hat.may_drive(line), "{line}");
        }
        assert!(hat.may_drive("FPAA3_IO5N"), "BCM13 is FPAA3_IO5N");
        let mut ep = endpoint(None);
        ep.gpio_line = Some("16".to_string());
        let result = hat.stimulate_endpoint(&ep, &event()).await.unwrap();
        assert!(
            matches!(result, StimulateResult::HardwarePulse { .. }),
            "{result:?}"
        );
        assert_eq!(gpio.pulses().len(), 1);
        let stray = PikaHat::new(4, gpio, Arc::new(MockSpiBackend::default()), false)
            .with_fpaa_input_lines(vec!["FPAA0_IO5P".to_string(), "22".to_string()]);
        assert_eq!(stray.stray_input_declarations(), vec!["22".to_string()]);
    }

    /// An alias that names neither FPAA nor IO5 but maps to an IO5 pad is
    /// refused through the GPIO backend's own resolution.
    #[test]
    fn aliases_resolving_to_fpaa_outputs_are_refused() {
        let aliases = HashMap::from([
            ("STIM_A".to_string(), "16".to_string()),
            ("STIM_B".to_string(), "gpiochip0:20".to_string()),
            ("STIM_C".to_string(), "gpiochip4:12".to_string()),
            ("STIM_OK".to_string(), "5".to_string()),
        ]);
        let gpio =
            Arc::new(LinuxGpioBackend::new("gpiochip0", "aer-test", aliases, Vec::new()).unwrap());
        let hat = PikaHat::new(4, gpio, Arc::new(MockSpiBackend::default()), false);
        for line in ["STIM_A", "STIM_B", "STIM_C"] {
            assert!(!hat.may_drive(line), "{line}");
        }
        assert_eq!(hat.line_offset("STIM_A"), Some(16));
        assert!(hat.may_drive("STIM_OK"));
        let hat = hat.with_fpaa_input_lines(vec!["FPAA0_IO5P".to_string()]);
        assert!(hat.may_drive("STIM_A"), "declared FPAA0_IO5P is BCM16");
        assert!(!hat.may_drive("STIM_B"));
    }

    #[test]
    fn pika_pad_names_map_to_bcm_offsets() {
        use super::{is_fpaa_output_offset, pika_io5_offset};
        assert_eq!(pika_io5_offset("FPAA0_IO5P"), Some(16));
        assert_eq!(pika_io5_offset("fpaa1_io5n"), Some(19));
        assert_eq!(pika_io5_offset("GPIO_FPAA3_IO5P"), Some(12));
        assert_eq!(pika_io5_offset("FPAA4_IO5P"), None);
        assert_eq!(pika_io5_offset("FPAA0_IN1P"), None);
        let protected: Vec<u32> = (0..28).filter(|&o| is_fpaa_output_offset(o)).collect();
        assert_eq!(protected, vec![12, 13, 16, 17, 18, 19, 20, 21]);
    }
}
