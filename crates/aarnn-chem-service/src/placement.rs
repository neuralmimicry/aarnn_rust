// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Placement from measurements: which worker owns which tile, and how many
//! substeps run between halo exchanges. Nothing here uses a fixed
//! threshold; every choice minimises a cost built from measured times.

use aarnn_chem::geometry::{Box3, GridSpec};

/// What the coordinator has measured about one worker.
#[derive(Clone, Debug, Default)]
pub struct WorkerMeasure {
    /// Seconds per cell-substep (all species), from the worker's own
    /// compute timings; None before the first frame.
    pub cell_seconds: Option<f64>,
    /// Round-trip time of an Advance call minus the worker's compute, s.
    pub rtt_seconds: Option<f64>,
}

/// Cells a tile updates over a round of k substeps (its update box shrinks
/// from interior+k-1 to the interior).
pub fn round_cells(interior: Box3, k: usize, grid: &GridSpec) -> usize {
    let full = grid.full_box();
    (1..=k).map(|s| interior.grow(k - s, &full).cells()).sum()
}

/// The halo width minimising the slowest worker's time per substep:
/// (round compute + round trip) / k. `tiles[w]` lists worker w's tile
/// interiors. Workers without measurements are skipped; with none measured
/// the answer is 1 (exchange every substep, no redundant work).
pub fn choose_halo(
    tiles: &[Vec<Box3>],
    measures: &[WorkerMeasure],
    grid: &GridSpec,
    k_max: usize,
) -> usize {
    let k_max = k_max.max(1);
    let mut best = (f64::INFINITY, 1usize);
    for k in 1..=k_max {
        let mut worst = 0.0f64;
        let mut any = false;
        for (w, ts) in tiles.iter().enumerate() {
            let Some(m) = measures.get(w) else { continue };
            let (Some(cs), Some(rtt)) = (m.cell_seconds, m.rtt_seconds) else {
                continue;
            };
            any = true;
            let cells: usize = ts.iter().map(|t| round_cells(*t, k, grid)).sum();
            worst = worst.max((cells as f64 * cs + rtt) / k as f64);
        }
        if !any {
            return 1;
        }
        if worst < best.0 {
            best = (worst, k);
        }
    }
    best.1
}

/// Longest-processing-time assignment of tiles (by cell count) to workers
/// by measured speed (cells per second; unmeasured workers count as the mean
/// of the measured ones, or 1 when none is measured). Deterministic: ties go
/// to the lower worker index.
pub fn assign(tile_cells: &[usize], speed: &[Option<f64>]) -> Vec<usize> {
    let measured: Vec<f64> = speed
        .iter()
        .flatten()
        .copied()
        .filter(|s| *s > 0.0)
        .collect();
    let fallback = if measured.is_empty() {
        1.0
    } else {
        measured.iter().sum::<f64>() / measured.len() as f64
    };
    let sp: Vec<f64> = speed
        .iter()
        .map(|s| s.filter(|x| *x > 0.0).unwrap_or(fallback))
        .collect();
    let mut order: Vec<usize> = (0..tile_cells.len()).collect();
    order.sort_by(|a, b| tile_cells[*b].cmp(&tile_cells[*a]).then(a.cmp(b)));
    let mut finish = vec![0.0f64; sp.len()];
    let mut out = vec![0usize; tile_cells.len()];
    for t in order {
        let mut bw = 0;
        let mut bt = f64::INFINITY;
        for w in 0..sp.len() {
            let tt = finish[w] + tile_cells[t] as f64 / sp[w];
            if tt < bt {
                bt = tt;
                bw = w;
            }
        }
        finish[bw] = bt;
        out[t] = bw;
    }
    out
}

/// Host pressure as the worker sees it (Linux /proc; zeros elsewhere).
#[derive(Clone, Debug, Default)]
pub struct HostPressure {
    pub load_per_core: f64,
    pub mem_available_fraction: f64,
    pub cpu_psi_avg10: f64,
}

pub fn host_pressure() -> HostPressure {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as f64)
        .unwrap_or(1.0);
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| {
            s.split_whitespace()
                .next()
                .and_then(|x| x.parse::<f64>().ok())
        })
        .unwrap_or(0.0);
    let mut total = 0.0;
    let mut avail = 0.0;
    if let Ok(m) = std::fs::read_to_string("/proc/meminfo") {
        for l in m.lines() {
            let mut it = l.split_whitespace();
            match (it.next(), it.next().and_then(|v| v.parse::<f64>().ok())) {
                (Some("MemTotal:"), Some(v)) => total = v,
                (Some("MemAvailable:"), Some(v)) => avail = v,
                _ => {}
            }
        }
    }
    let psi = std::fs::read_to_string("/proc/pressure/cpu")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("some")).and_then(|l| {
                l.split_whitespace()
                    .find_map(|kv| kv.strip_prefix("avg10="))
                    .and_then(|v| v.parse::<f64>().ok())
            })
        })
        .unwrap_or(0.0);
    HostPressure {
        load_per_core: load / cores,
        mem_available_fraction: if total > 0.0 { avail / total } else { 0.0 },
        cpu_psi_avg10: psi,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> GridSpec {
        GridSpec {
            origin: [0.0; 3],
            h: 1.0,
            dims: [64, 64, 16],
        }
    }

    fn halves() -> Vec<Vec<Box3>> {
        vec![
            vec![Box3 {
                lo: [0, 0, 0],
                hi: [32, 64, 16],
            }],
            vec![Box3 {
                lo: [32, 0, 0],
                hi: [64, 64, 16],
            }],
        ]
    }

    #[test]
    fn halo_grows_with_round_trip_time() {
        let fast_net = vec![
            WorkerMeasure {
                cell_seconds: Some(5e-9),
                rtt_seconds: Some(1e-5),
            };
            2
        ];
        let slow_net = vec![
            WorkerMeasure {
                cell_seconds: Some(5e-9),
                rtt_seconds: Some(5e-3),
            };
            2
        ];
        let k_fast = choose_halo(&halves(), &fast_net, &grid(), 16);
        let k_slow = choose_halo(&halves(), &slow_net, &grid(), 16);
        assert!(k_slow > k_fast, "{k_fast} vs {k_slow}");
        assert_eq!(choose_halo(&halves(), &[], &grid(), 16), 1);
    }

    #[test]
    fn faster_workers_get_more_cells() {
        let cells = vec![100; 8];
        let a = assign(&cells, &[Some(3.0), Some(1.0)]);
        let on_fast = a.iter().filter(|w| **w == 0).count();
        assert_eq!(on_fast, 6);
        assert_eq!(assign(&cells, &[None, None]), assign(&cells, &[None, None]));
    }
}
