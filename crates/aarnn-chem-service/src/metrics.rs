// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Prometheus metrics of the chemistry service (text exposition format).

use std::fmt::Write;
use std::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct Metrics {
    pub frames: u64,
    pub sim_seconds: f64,
    pub wall_seconds: f64,
    /// Simulated seconds per wall second over the last frame.
    pub pace: f64,
    /// Frames whose chemistry took longer than the time they simulate.
    pub deadline_misses: u64,
    pub substeps: u64,
    pub tile_step_sum: f64,
    pub tile_step_count: u64,
    pub query_sum: f64,
    pub query_count: u64,
    pub halo_bytes: u64,
    pub moves: u64,
    pub recoveries: u64,
    pub checkpoint_at: Option<Instant>,
}

impl Metrics {
    pub fn frame(&mut self, dt: f64, wall: f64, substeps: u32) {
        self.frames += 1;
        self.sim_seconds += dt;
        self.wall_seconds += wall;
        self.substeps += substeps as u64;
        self.pace = if wall > 0.0 { dt / wall } else { 0.0 };
        if wall > dt {
            self.deadline_misses += 1;
        }
    }

    pub fn tile_step(&mut self, s: f64) {
        self.tile_step_sum += s;
        self.tile_step_count += 1;
    }

    pub fn query(&mut self, s: f64) {
        self.query_sum += s;
        self.query_count += 1;
    }

    /// `loads`: per worker (address, measured busy seconds per substep).
    pub fn render(&self, loads: &[(String, f64)], tiles: usize, halo: usize) -> String {
        let mut o = String::new();
        let mut g = |name: &str, help: &str, kind: &str, v: String| {
            let _ = writeln!(o, "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {v}");
        };
        g(
            "nm_chem_tile_step_seconds_sum",
            "Compute time of tile rounds",
            "counter",
            format!("{}", self.tile_step_sum),
        );
        g(
            "nm_chem_tile_step_seconds_count",
            "Tile rounds",
            "counter",
            format!("{}", self.tile_step_count),
        );
        g(
            "nm_chem_query_latency_seconds_sum",
            "Merged-view query time",
            "counter",
            format!("{}", self.query_sum),
        );
        g(
            "nm_chem_query_latency_seconds_count",
            "Merged-view queries",
            "counter",
            format!("{}", self.query_count),
        );
        g(
            "nm_chem_deadline_misses_total",
            "Frames slower than the time they simulate",
            "counter",
            format!("{}", self.deadline_misses),
        );
        g(
            "nm_chem_halo_bytes_total",
            "Halo and band bytes exchanged",
            "counter",
            format!("{}", self.halo_bytes),
        );
        g(
            "nm_chem_pace",
            "Simulated seconds per wall second, last frame",
            "gauge",
            format!("{}", self.pace),
        );
        g(
            "nm_chem_moves_total",
            "Tile moves between workers",
            "counter",
            format!("{}", self.moves),
        );
        g(
            "nm_chem_recoveries_total",
            "Recoveries from a checkpoint",
            "counter",
            format!("{}", self.recoveries),
        );
        g(
            "nm_chem_checkpoint_age_seconds",
            "Seconds since the last checkpoint",
            "gauge",
            format!(
                "{}",
                self.checkpoint_at
                    .map(|t| t.elapsed().as_secs_f64())
                    .unwrap_or(f64::NAN)
            ),
        );
        g("nm_chem_tiles", "Tiles", "gauge", format!("{tiles}"));
        g(
            "nm_chem_halo_width",
            "Substeps between halo exchanges",
            "gauge",
            format!("{halo}"),
        );
        g(
            "nm_chem_gpu_in_use",
            "Workers computing on a GPU",
            "gauge",
            "0".into(),
        );
        let _ = writeln!(
            o,
            "# HELP nm_chem_worker_load Measured compute seconds per substep of each worker\n# TYPE nm_chem_worker_load gauge"
        );
        for (addr, l) in loads {
            let _ = writeln!(o, "nm_chem_worker_load{{worker=\"{addr}\"}} {l}");
        }
        o
    }
}
