// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A small stand-in for a running AARNN network, for `simulate`, `hil` and
//! tests: each layer is a noise-driven damped oscillator (its population
//! rhythm) whose rate drives Poisson spiking. A commanded rhythm forces
//! the oscillator, so a drive near a layer's resonance entrains it (raises
//! its spectral concentration), a drive far from it does little, and too
//! much drive saturates it. Not AARNN: it only exercises the loop.

use std::f64::consts::TAU;

use serde::{Deserialize, Serialize};

use crate::orchestrator::Command;
use crate::rng::Rng;
use crate::telemetry::{ActivityFrame, LayerFrame};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Archetype {
    /// Sharp resonance with a visible rhythm of its own.
    Resonant,
    /// Heavily damped, active, no clear rhythm.
    Diffuse,
    /// Silent unless driven; moderate resonance.
    Quiet,
    /// Resonant and growing (neurogenesis): its size bucket changes.
    Growing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SyntheticConfig {
    pub layers: usize,
    pub seed: u64,
    pub dt_ms: f64,
}

impl Default for SyntheticConfig {
    fn default() -> Self {
        Self {
            layers: 4,
            seed: 1,
            dt_ms: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Drive {
    amplitude: f64,
    freq_hz: f64,
    phase: f64,
    t0_ms: f64,
}

#[derive(Debug, Clone)]
struct SynLayer {
    id: u32,
    archetype: Archetype,
    f0_hz: f64,
    zeta: f64,
    sigma_x: f64,
    base_hz: f64,
    gain_hz: f64,
    cells: f64,
    growth_per_s: f64,
    x: f64,
    v: f64,
    drive: Option<Drive>,
}

/// Description of one synthetic layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerInfo {
    pub layer: u32,
    pub archetype: Archetype,
    pub f0_hz: f64,
    pub zeta: f64,
    pub cells: u32,
}

pub struct SyntheticNetwork {
    layers: Vec<SynLayer>,
    rng: Rng,
    tick: u64,
    t_ms: f64,
    dt_ms: f64,
    pending: Vec<Command>,
    /// Commands applied, with the tick they took effect at.
    pub applied: Vec<(u64, Command)>,
}

impl SyntheticNetwork {
    pub fn new(cfg: &SyntheticConfig) -> Self {
        let mut rng = Rng::derive(cfg.seed, 0x5E7);
        let layers = (0..cfg.layers)
            .map(|i| {
                let archetype = match i % 4 {
                    0 => Archetype::Resonant,
                    1 => Archetype::Diffuse,
                    2 => Archetype::Quiet,
                    _ => Archetype::Growing,
                };
                let (f0_hz, zeta, sigma_x, base_hz, gain_hz, cells, growth_per_s) = match archetype
                {
                    Archetype::Resonant => {
                        (rng.uniform(4.0, 30.0), 0.04, 0.6, 12.0, 15.0, 200.0, 0.0)
                    }
                    Archetype::Diffuse => {
                        (rng.uniform(10.0, 40.0), 0.7, 0.3, 12.0, 10.0, 300.0, 0.0)
                    }
                    Archetype::Quiet => {
                        (rng.uniform(5.0, 20.0), 0.15, 0.03, -1.0, 15.0, 150.0, 0.0)
                    }
                    Archetype::Growing => {
                        (rng.uniform(4.0, 30.0), 0.04, 0.6, 12.0, 15.0, 200.0, 1.2)
                    }
                };
                SynLayer {
                    id: i as u32,
                    archetype,
                    f0_hz,
                    zeta,
                    sigma_x,
                    base_hz,
                    gain_hz,
                    cells,
                    growth_per_s,
                    x: 0.0,
                    v: 0.0,
                    drive: None,
                }
            })
            .collect();
        Self {
            layers,
            rng,
            tick: 0,
            t_ms: 0.0,
            dt_ms: cfg.dt_ms,
            pending: Vec::new(),
            applied: Vec::new(),
        }
    }

    pub fn info(&self) -> Vec<LayerInfo> {
        self.layers
            .iter()
            .map(|l| LayerInfo {
                layer: l.id,
                archetype: l.archetype,
                f0_hz: l.f0_hz,
                zeta: l.zeta,
                cells: l.cells as u32,
            })
            .collect()
    }

    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Queue commands; each takes effect at the first step at or after its
    /// effective tick (as the Runner would apply it).
    pub fn apply(&mut self, commands: Vec<Command>) {
        self.pending.extend(commands);
    }

    fn take_due(&mut self) {
        let tick = self.tick;
        let mut due: Vec<Command> = Vec::new();
        self.pending.retain(|c| {
            if c.effective_tick() <= tick {
                due.push(c.clone());
                false
            } else {
                true
            }
        });
        due.sort_by_key(|c| (c.effective_tick(), c.layer()));
        for c in due {
            if let Some(l) = self.layers.iter_mut().find(|l| l.id == c.layer()) {
                l.drive = match &c {
                    Command::SetLayerRhythm {
                        amplitude,
                        freq_hz,
                        phase_rad,
                        ..
                    } => Some(Drive {
                        amplitude: *amplitude,
                        freq_hz: *freq_hz,
                        phase: *phase_rad,
                        t0_ms: self.t_ms,
                    }),
                    Command::ClearLayerRhythm { .. } => None,
                };
            }
            self.applied.push((tick, c));
        }
    }

    /// Advance one tick and report it.
    pub fn step(&mut self) -> ActivityFrame {
        self.take_due();
        let dt_s = self.dt_ms / 1000.0;
        let mut frames = Vec::with_capacity(self.layers.len());
        for l in &mut self.layers {
            let w0 = TAU * l.f0_hz;
            let u = l.drive.map_or(0.0, |d| {
                d.amplitude * (TAU * d.freq_hz * (self.t_ms - d.t0_ms) / 1000.0 + d.phase).sin()
            });
            let sigma_w = l.sigma_x * (4.0 * l.zeta / w0).sqrt();
            l.v += dt_s * (-2.0 * l.zeta * w0 * l.v - w0 * w0 * l.x + w0 * w0 * u)
                + w0 * w0 * sigma_w * dt_s.sqrt() * self.rng.normal();
            l.x += dt_s * l.v;
            l.cells += l.growth_per_s * dt_s;
            let rate = (l.base_hz + l.gain_hz * l.x).max(0.0);
            let spikes = self.rng.poisson(l.cells * rate * dt_s);
            frames.push(LayerFrame {
                layer: l.id,
                cells: l.cells as u32,
                spikes,
            });
        }
        let frame = ActivityFrame {
            tick: self.tick,
            t_ms: self.t_ms,
            dt_ms: self.dt_ms,
            step_ns: None,
            task_score: None,
            layers: frames,
        };
        self.tick += 1;
        self.t_ms += self.dt_ms;
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::RhythmSource;
    use crate::telemetry::{LayerTelemetry, TelemetryConfig};

    fn stats_after(
        net: &mut SyntheticNetwork,
        layer: u32,
        ms: usize,
    ) -> crate::telemetry::LayerStats {
        let cfg = TelemetryConfig::default();
        let mut t = LayerTelemetry::new(layer);
        for _ in 0..ms {
            let f = net.step();
            let lf = f.layers.iter().find(|l| l.layer == layer).unwrap();
            t.push(f.t_ms, f.dt_ms, lf, None, cfg.window_ms);
        }
        t.stats(&cfg).unwrap()
    }

    #[test]
    fn archetypes_behave_and_drive_entrains() {
        let mut net = SyntheticNetwork::new(&SyntheticConfig {
            layers: 4,
            seed: 2,
            dt_ms: 1.0,
        });
        let info = net.info();
        let s0 = stats_after(&mut net, 0, 4000);
        assert!(s0.health.ok());
        assert!(
            (s0.dominant_hz - info[0].f0_hz).abs() < 1.5,
            "{s0:?} {info:?}"
        );
        let quiet = stats_after(&mut net, 2, 2000);
        assert_eq!(quiet.health, crate::telemetry::Health::Silent);
        // Drive the resonant layer at its frequency: concentration rises.
        let tick = net.tick();
        net.apply(vec![Command::SetLayerRhythm {
            layer: 0,
            amplitude: 0.1,
            freq_hz: info[0].f0_hz,
            phase_rad: 0.0,
            source: RhythmSource::Software,
            effective_tick: tick,
            staleness_ticks: 0,
        }]);
        let driven = stats_after(&mut net, 0, 2500);
        assert!(
            driven.concentration > s0.concentration + 0.1,
            "{} -> {}",
            s0.concentration,
            driven.concentration
        );
        // Drive wakes the quiet layer.
        let tick = net.tick();
        net.apply(vec![Command::SetLayerRhythm {
            layer: 2,
            amplitude: 0.4,
            freq_hz: info[2].f0_hz,
            phase_rad: 0.0,
            source: RhythmSource::Software,
            effective_tick: tick,
            staleness_ticks: 0,
        }]);
        assert!(stats_after(&mut net, 2, 2500).health.ok());
        assert_eq!(net.applied.len(), 2);
    }
}
