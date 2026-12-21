// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Two AARNN connectome brains (female BANC v888, male CNS v1.0) closed-loop with two
//! biomimetic fly bodies in one MuJoCo world (tools/fly-pair-mujoco/fly_pair_world), in
//! lock-step.
//!
//! Every 2 ms frame the world sends each fly's drosophila_senses_v1 afferent spikes
//! (1 = fired since the previous frame); each brain encodes them as the embodiment client
//! and the UI replay do (phase accumulator, the profile encoder's 1 % floor, 8 % when the
//! frame is silent, unless the network passes AER spikes through), takes two
//! `step_sync(1.0)` substeps with the frame on the first, and returns its MN spikes (OR of
//! both substeps) for the world's drosophila_mn_muscles_v1 decoder. Growth stays as the
//! network sets it (on), neuromodulation as the runner sets it (transmission on at depth
//! >= 1). Writes, per fly, the sensory trace that `NM_UI_REPLAY_INPUT` replays, the MN
//! spikes, and neuromodulator samples.
//!
//! ```text
//! cargo run --release --features ui_screenshot,growth3d,morpho --example fly_pair_brains -- \
//!   --female network_drosophila_banc_bio.json --male network_drosophila_malecns_bio.json \
//!   --world fly_pair_world --model fly_pair_arena.xml --female-labels f.json \
//!   --male-labels m.json --out DIR --seconds 60 [--trace-every 1] \
//!   [--world-arg --eye-trace ...] [--type-log 'L1,L2,Mi1,T4*,LC10a' --type-window-ms 50]
//!   [--cell-log 'L1,LC11']
//! ```
//!
//! Photoreceptors (`--photoreceptor-io graded`, the default) are non-spiking: the world sends
//! each one's graded depolarisation as a level 0..255 (0..60 mV above dark rest,
//! tools/fly-pair-mujoco/vendor/se/LOCAL_CHANGES.md) and the brain releases from it
//! tonically, `level / 255 x 100 Hz` (real fly time; 35.4 Hz model) spike-equivalent events
//! through the photoreceptor synapses on both substeps (`Runner::set_graded_sensory_rates`),
//! with no random floor; the histaminergic synapses onto the lamina monopolar cells are
//! inhibitory in the network. `spike` keeps the old rate-coded spike trains for comparison.
//! Eye levels are logged every `--eye-level-every` frames (default 10) to
//! `<fly>_eye_levels.jsonl`. In `<fly>_sensors.jsonl` those channels carry their level
//! (0..255) and the header lists them (`graded_channels`, `graded_release_hz_at_255`), so
//! the UI replay (`NM_UI_REPLAY_INPUT`) drives them graded too; spike channels read 0/1.
//!
//! `--world-arg` passes one argument through to the world (repeatable). `--type-log`
//! writes `<fly>_types.jsonl`: per window, the mean spike rate of every hidden cell group
//! (connectome cell types from the network's `connectome_labels.hidden_nodes`; a pattern
//! ending in `*` is a prefix) and, for graded (non-spiking) cells, their mean
//! spike-equivalent release rate. `--cell-log` writes `<fly>_cells.jsonl`: the same rate
//! per window for every single cell of the named types (header: their labels).
use std::io::{BufWriter, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};

struct Args {
    female: PathBuf,
    male: PathBuf,
    world: PathBuf,
    model: PathBuf,
    female_labels: PathBuf,
    male_labels: PathBuf,
    out: PathBuf,
    seconds: f64,
    seed: u64,
    placement: Vec<String>,
    trace_every: Option<u32>,
    world_args: Vec<String>,
    type_log: Vec<String>,
    type_window_ms: f64,
    cell_log: Vec<String>,
    graded_eyes: bool,
    eye_level_every: u64,
}

/// Spike-equivalent release (model Hz) of a photoreceptor at full depolarisation (+60 mV):
/// 100 Hz real, the old rate encoder's maximum, so the mean drive is unchanged.
const PHOTORECEPTOR_RELEASE_HZ: f64 = 100.0 / std::f64::consts::SQRT_2 / 2.0;

fn parse() -> Result<Args, String> {
    let mut a = Args {
        female: PathBuf::new(),
        male: PathBuf::new(),
        world: PathBuf::new(),
        model: PathBuf::new(),
        female_labels: PathBuf::new(),
        male_labels: PathBuf::new(),
        out: PathBuf::from("fly_pair_out"),
        seconds: 60.0,
        seed: 7,
        placement: Vec::new(),
        trace_every: None,
        world_args: Vec::new(),
        type_log: Vec::new(),
        type_window_ms: 50.0,
        cell_log: Vec::new(),
        graded_eyes: true,
        eye_level_every: 10,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--female" => a.female = v()?.into(),
            "--male" => a.male = v()?.into(),
            "--world" => a.world = v()?.into(),
            "--model" => a.model = v()?.into(),
            "--female-labels" => a.female_labels = v()?.into(),
            "--male-labels" => a.male_labels = v()?.into(),
            "--out" => a.out = v()?.into(),
            "--seconds" => a.seconds = v()?.parse().map_err(|_| "seconds")?,
            "--seed" => a.seed = v()?.parse().map_err(|_| "seed")?,
            "--trace-every" => a.trace_every = Some(v()?.parse().map_err(|_| "trace-every")?),
            "--world-arg" => a.world_args.push(v()?),
            "--type-log" => {
                a.type_log = v()?
                    .split(',')
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect()
            }
            "--cell-log" => {
                a.cell_log = v()?
                    .split(',')
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect()
            }
            "--type-window-ms" => a.type_window_ms = v()?.parse().map_err(|_| "type-window-ms")?,
            "--photoreceptor-io" => {
                a.graded_eyes = match v()?.as_str() {
                    "graded" => true,
                    "spike" => false,
                    o => return Err(format!("--photoreceptor-io: graded or spike, not {o}")),
                }
            }
            "--eye-level-every" => {
                a.eye_level_every = v()?.parse().map_err(|_| "eye-level-every")?;
            }
            "--placement" => {
                for _ in 0..6 {
                    a.placement.push(v()?);
                }
            }
            o => return Err(format!("unknown argument {o}")),
        }
    }
    Ok(a)
}

struct Brain {
    runner: Runner,
    n_s: usize,
    n_o: usize,
    phase: Vec<f64>,
    pass_through: bool,
    rng: fastrand::Rng,
    trace: BufWriter<std::fs::File>,
    spikes: BufWriter<std::fs::File>,
    neuromod: BufWriter<std::fs::File>,
    out_total: u64,
    in_total: u64,
    hidden_total: u64,
    types: Option<TypeLog>,
    cells: Option<CellLog>,
    /// Graded photoreceptor channels (sensory indices), empty in spike mode.
    graded: Vec<usize>,
    is_graded: Vec<bool>,
    graded_events: f64,
    eye_levels: Option<BufWriter<std::fs::File>>,
    eye_level_every: u64,
}

/// Index of the first pattern (`T4*` = prefix) matching a hidden label's cell type
/// (`region:type:side:id`).
fn type_pattern(patterns: &[String], label: &str) -> Option<usize> {
    let ty = label.split(':').nth(1).unwrap_or("");
    patterns.iter().position(|p| match p.strip_suffix('*') {
        Some(pre) => ty.starts_with(pre),
        None => ty == p,
    })
}

/// Per-window rate of every hidden cell of the named types (`--cell-log`): spikes/s,
/// or the spike-equivalent release rate of a graded cell.
struct CellLog {
    idx: Vec<usize>,
    spikes: Vec<u32>,
    graded: Vec<f64>,
    is_graded: Vec<bool>,
    frames: u64,
    window_frames: u64,
    out: BufWriter<std::fs::File>,
}

impl CellLog {
    fn new(
        patterns: &[String],
        labels: &[String],
        window_frames: u64,
        mut out: BufWriter<std::fs::File>,
    ) -> Self {
        let idx: Vec<usize> = (0..labels.len())
            .filter(|&j| type_pattern(patterns, &labels[j]).is_some())
            .collect();
        let names: Vec<&str> = idx.iter().map(|&j| labels[j].as_str()).collect();
        let window_frames = window_frames.max(1);
        let _ = writeln!(
            out,
            "{}",
            serde_json::json!({"schema": "fly-pair-cells-v1", "window_ms": window_frames * 2,
                               "hidden_index": idx, "cells": names})
        );
        let n = idx.len();
        Self {
            idx,
            spikes: vec![0; n],
            graded: vec![0.0; n],
            is_graded: vec![false; n],
            frames: 0,
            window_frames,
            out,
        }
    }

    fn frame(&mut self, t_s: f64, spk: &[Vec<u8>], graded: &[Option<f64>]) {
        let layer = spk.first().map(|l| l.as_slice()).unwrap_or(&[]);
        for (k, &j) in self.idx.iter().enumerate() {
            self.spikes[k] += u32::from(layer.get(j).copied().unwrap_or(0));
            if let Some(Some(r)) = graded.get(j) {
                self.graded[k] += r;
                self.is_graded[k] = true;
            }
        }
        self.frames += 1;
        if self.frames % self.window_frames == 0 {
            let w = self.window_frames as f64;
            let hz: Vec<f64> = (0..self.idx.len())
                .map(|k| {
                    let r = if self.is_graded[k] {
                        self.graded[k] / w
                    } else {
                        self.spikes[k] as f64 / (w * 0.002)
                    };
                    (r * 100.0).round() / 100.0
                })
                .collect();
            let _ = writeln!(self.out, "{}", serde_json::json!({"time_s": t_s, "hz": hz}));
            self.spikes.iter_mut().for_each(|x| *x = 0);
            self.graded.iter_mut().for_each(|x| *x = 0.0);
        }
    }
}

/// Per-window rates of hidden cell groups (`--type-log`).
struct TypeLog {
    groups: Vec<String>,
    /// Hidden cell -> group.
    member: Vec<Option<usize>>,
    cells: Vec<usize>,
    spikes: Vec<u64>,
    graded_sum: Vec<f64>,
    graded_cells: Vec<usize>,
    frames: u64,
    window_frames: u64,
    out: BufWriter<std::fs::File>,
}

impl TypeLog {
    /// `hidden_nodes` labels are `region:type:side:id`.
    fn new(
        patterns: &[String],
        labels: &[String],
        window_frames: u64,
        out: BufWriter<std::fs::File>,
    ) -> Self {
        let member: Vec<Option<usize>> = labels.iter().map(|l| type_pattern(patterns, l)).collect();
        let mut cells = vec![0usize; patterns.len()];
        for g in member.iter().flatten() {
            cells[*g] += 1;
        }
        Self {
            groups: patterns.to_vec(),
            member,
            cells,
            spikes: vec![0; patterns.len()],
            graded_sum: vec![0.0; patterns.len()],
            graded_cells: vec![0; patterns.len()],
            frames: 0,
            window_frames: window_frames.max(1),
            out,
        }
    }

    fn frame(&mut self, t_s: f64, spk: &[Vec<u8>], graded: &[Option<f64>]) {
        for layer in spk.iter().take(1) {
            for (j, x) in layer.iter().enumerate() {
                if *x != 0
                    && let Some(Some(g)) = self.member.get(j)
                {
                    self.spikes[*g] += 1;
                }
            }
        }
        let mut gc = vec![0usize; self.groups.len()];
        for (j, r) in graded.iter().enumerate() {
            if let (Some(r), Some(Some(g))) = (r, self.member.get(j)) {
                self.graded_sum[*g] += r;
                gc[*g] += 1;
            }
        }
        for (a, b) in self.graded_cells.iter_mut().zip(gc) {
            *a = (*a).max(b);
        }
        self.frames += 1;
        if self.frames % self.window_frames == 0 {
            let win_s = self.window_frames as f64 * 0.002;
            let mut spike = serde_json::Map::new();
            let mut grad = serde_json::Map::new();
            for (g, name) in self.groups.iter().enumerate() {
                let n = self.cells[g];
                let ng = self.graded_cells[g];
                if n > ng {
                    spike.insert(
                        name.clone(),
                        serde_json::json!(self.spikes[g] as f64 / ((n - ng) as f64 * win_s)),
                    );
                }
                if ng > 0 {
                    grad.insert(
                        name.clone(),
                        serde_json::json!(
                            self.graded_sum[g] / (ng as f64 * self.window_frames as f64)
                        ),
                    );
                }
            }
            let _ = writeln!(
                self.out,
                "{}",
                serde_json::json!({"time_s": t_s, "spike_hz": spike, "graded_hz": grad})
            );
            self.spikes.iter_mut().for_each(|x| *x = 0);
            self.graded_sum.iter_mut().for_each(|x| *x = 0.0);
        }
    }
}

impl Brain {
    fn load(
        name: &'static str,
        path: &PathBuf,
        out: &PathBuf,
        seed: u64,
        type_log: &[String],
        type_window_ms: f64,
        cell_log: &[String],
        graded_eyes: bool,
        eye_level_every: u64,
    ) -> Result<Self, String> {
        let t0 = Instant::now();
        let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        // hidden cell types and sensory labels from the trailing connectome_labels object
        let (hidden_labels, sensory_labels): (Vec<String>, Vec<String>) =
            if type_log.is_empty() && cell_log.is_empty() && !graded_eyes {
                (Vec::new(), Vec::new())
            } else {
                let key = "\"connectome_labels\":";
                let at = raw.rfind(key).ok_or("network has no connectome_labels")?;
                let tail = raw[at + key.len()..].trim_end();
                let tail = tail.strip_suffix('}').unwrap_or(tail);
                let v: serde_json::Value =
                    serde_json::from_str(tail).map_err(|e| format!("connectome_labels: {e}"))?;
                let names = |key: &str| -> Vec<String> {
                    v[key]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                (names("hidden_nodes"), names("sensory_nodes"))
            };
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        runner
            .import_network_json(&raw)
            .map_err(|e| e.to_string())?;
        drop(raw);
        runner.set_dt(1.0);
        runner.neuromod_trace_label = Some(format!("fly_pair_{name}"));
        let n_s = runner.net.num_sensory_neurons;
        let n_o = runner.last_spk_o.len().max(runner.net.num_output_neurons);
        let pass_through = matches!(
            runner.net.spike_io.input_strategy,
            aarnn_rust::spike_io::profiles::SpikeInputEncodingStrategy::Threshold
        );
        let hidden: usize = runner.v_h.iter().map(|v| v.len()).sum();
        let graded: Vec<usize> = if graded_eyes {
            if sensory_labels.len() != n_s {
                return Err(format!(
                    "{name}: {} sensory labels for {n_s} sensory cells",
                    sensory_labels.len()
                ));
            }
            (0..n_s)
                .filter(|&i| sensory_labels[i].starts_with("dros_s_eye_"))
                .collect()
        } else {
            Vec::new()
        };
        let mut is_graded = vec![false; n_s];
        for &i in &graded {
            is_graded[i] = true;
        }
        let info = serde_json::json!({
            "brain": name,
            "network": path,
            "load_s": t0.elapsed().as_secs_f64(),
            "sensory": n_s,
            "hidden": hidden,
            "outputs": n_o,
            "depth": runner.net.aarnn_layer_depth,
            "growth_enabled": runner.net.growth_enabled,
            "neuromod_transmission_enabled": runner.net.aarnn_neuromod_transmission_enabled,
            "neuromod_env_enabled": runner.net.aarnn_neuromod_env_enabled,
            "plasticity_enabled": runner.net.aarnn_plasticity_enabled,
            "input_strategy": format!("{:?}", runner.net.spike_io.input_strategy),
            "pass_through": pass_through,
            "photoreceptor_io": if graded_eyes { "graded" } else { "spike" },
            "graded_photoreceptors": graded.len(),
            "photoreceptor_release_hz_model": PHOTORECEPTOR_RELEASE_HZ,
            "neuromod_levels": runner.neuromod_levels(),
        });
        eprintln!("[brains] {info}");
        std::fs::write(
            out.join(format!("{name}_brain_info.json")),
            info.to_string(),
        )
        .map_err(|e| e.to_string())?;
        let open = |f: String| -> Result<BufWriter<std::fs::File>, String> {
            Ok(BufWriter::new(
                std::fs::File::create(out.join(f)).map_err(|e| e.to_string())?,
            ))
        };
        let mut trace = open(format!("{name}_sensors.jsonl"))?;
        writeln!(
            trace,
            "{}",
            serde_json::json!({
                "schema": "fly-pair-sensors-v1",
                "brain": name,
                "network": path,
                "frame_ms": 2.0,
                "encoding": "1 = the drosophila_senses_v1 afferent fired since the previous frame",
                "graded_channels": graded,
                "graded_release_hz_at_255": PHOTORECEPTOR_RELEASE_HZ,
                "graded_encoding": "graded channels: photoreceptor depolarisation level 0..255 (0..60 mV above dark rest), released tonically at level / 255 x graded_release_hz_at_255 (model Hz) on every 1 ms substep",
            })
        )
        .map_err(|e| e.to_string())?;
        let eye_levels = if graded.is_empty() || eye_level_every == 0 {
            None
        } else {
            let mut f = open(format!("{name}_eye_levels.jsonl"))?;
            let labels: Vec<&str> = graded.iter().map(|&i| sensory_labels[i].as_str()).collect();
            writeln!(
                f,
                "{}",
                serde_json::json!({
                    "schema": "fly-pair-eye-levels-v1",
                    "brain": name,
                    "every_frames": eye_level_every,
                    "frame_ms": 2.0,
                    "encoding": "graded photoreceptor depolarisation, 0..255 = 0..60 mV above dark rest",
                    "sensory_index": graded,
                    "labels": labels,
                })
            )
            .map_err(|e| e.to_string())?;
            Some(f)
        };
        Ok(Self {
            runner,
            n_s,
            n_o,
            phase: vec![0.0; n_s],
            pass_through,
            rng: fastrand::Rng::with_seed(seed),
            trace,
            spikes: open(format!("{name}_mn_spikes.jsonl"))?,
            neuromod: open(format!("{name}_neuromod.jsonl"))?,
            out_total: 0,
            in_total: 0,
            hidden_total: 0,
            types: if type_log.is_empty() {
                None
            } else {
                Some(TypeLog::new(
                    type_log,
                    &hidden_labels,
                    (type_window_ms / 2.0).round().max(1.0) as u64,
                    open(format!("{name}_types.jsonl"))?,
                ))
            },
            cells: if cell_log.is_empty() {
                None
            } else {
                Some(CellLog::new(
                    cell_log,
                    &hidden_labels,
                    (type_window_ms / 2.0).round().max(1.0) as u64,
                    open(format!("{name}_cells.jsonl"))?,
                ))
            },
            graded,
            is_graded,
            graded_events: 0.0,
            eye_levels,
            eye_level_every,
        })
    }

    /// One 2 ms frame: record and encode the senses, two 1 ms substeps, MN spikes out.
    fn frame(&mut self, k: u64, senses: &[u8]) -> Vec<u8> {
        let t_s = k as f64 * 0.002;
        let mut row = String::with_capacity(self.n_s * 2 + self.graded.len() * 2 + 40);
        row.push_str(&format!("{{\"time_s\":{t_s:.3},\"sensors\":["));
        for (i, v) in senses.iter().enumerate() {
            if i > 0 {
                row.push(',');
            }
            if self.is_graded[i] {
                row.push_str(&v.to_string());
            } else {
                row.push(if *v != 0 { '1' } else { '0' });
            }
        }
        row.push_str("]}\n");
        let _ = self.trace.write_all(row.as_bytes());
        // graded photoreceptors: tonic release from the depolarisation level, both substeps
        let mut graded_hz = Vec::with_capacity(self.graded.len());
        for &i in &self.graded {
            let level = senses.get(i).copied().unwrap_or(0);
            if level > 0 {
                graded_hz.push((i, f64::from(level) / 255.0 * PHOTORECEPTOR_RELEASE_HZ));
            }
        }
        if let Some(f) = self.eye_levels.as_mut()
            && k % self.eye_level_every == 0
        {
            let levels: Vec<u8> = self
                .graded
                .iter()
                .map(|&i| senses.get(i).copied().unwrap_or(0))
                .collect();
            let _ = writeln!(f, "{{\"time_s\":{t_s:.3},\"levels\":{levels:?}}}");
        }
        self.graded_events += graded_hz.iter().map(|&(_, hz)| hz * 0.002).sum::<f64>();
        let graded_active = !graded_hz.is_empty();
        if !self.graded.is_empty() {
            let sent = graded_hz.len();
            self.runner.set_graded_sensory_rates(graded_hz);
            // Every photoreceptor sent must reach the brain: a dropped channel
            // would leave the fly blind without any other sign of it.
            let accepted = self.runner.graded_sensory_rates().len();
            assert_eq!(
                accepted,
                sent,
                "the runner dropped {} of {sent} graded photoreceptor channels",
                sent - accepted
            );
        }
        // embodiment client encoder: deterministic phase accumulator
        let mut input = vec![0i8; self.n_s];
        for i in 0..self.n_s {
            if self.is_graded[i] {
                continue;
            }
            let v = if senses.get(i).copied().unwrap_or(0) != 0 {
                1.0
            } else {
                0.0
            };
            self.phase[i] += v;
            if self.phase[i] >= 1.0 {
                self.phase[i] -= 1.0;
                input[i] = 1;
            }
        }
        // profile encoder floor on binary inputs (as the UI replay); graded photoreceptors
        // carry no spikes and get none
        if !self.pass_through {
            let silent = !graded_active && input.iter().all(|x| *x == 0);
            let floor = if silent { 0.08 } else { 0.01 };
            for (i, x) in input.iter_mut().enumerate() {
                if *x == 0 && !self.is_graded[i] && self.rng.f64() < floor {
                    *x = 1;
                }
            }
        }
        self.in_total += input.iter().filter(|x| **x != 0).count() as u64;
        let zero = vec![0i8; self.n_s];
        let mut out = vec![0u8; self.n_o];
        let mut spk_frame: Vec<Vec<u8>> = Vec::new();
        for sub in 0..2 {
            let s = self
                .runner
                .step_sync(1.0, Some(if sub == 0 { &input } else { &zero }));
            for (o, x) in s.spk_o.iter().enumerate() {
                if *x != 0 && o < out.len() {
                    out[o] = 1;
                }
            }
            for layer in &s.spk_h {
                self.hidden_total += layer.iter().filter(|x| **x != 0).count() as u64;
            }
            if self.types.is_some() || self.cells.is_some() {
                if spk_frame.is_empty() {
                    spk_frame = s
                        .spk_h
                        .iter()
                        .map(|l| l.iter().map(|x| (*x != 0) as u8).collect())
                        .collect();
                } else {
                    for (acc, l) in spk_frame.iter_mut().zip(&s.spk_h) {
                        for (a, x) in acc.iter_mut().zip(l) {
                            *a += (*x != 0) as u8;
                        }
                    }
                }
            }
        }
        if self.types.is_some() || self.cells.is_some() {
            let graded = self.runner.graded_equivalent_rate_h(0);
            if let Some(tl) = self.types.as_mut() {
                tl.frame(t_s + 0.002, &spk_frame, &graded);
            }
            if let Some(cl) = self.cells.as_mut() {
                cl.frame(t_s + 0.002, &spk_frame, &graded);
            }
        }
        let fired: Vec<usize> = out
            .iter()
            .enumerate()
            .filter(|(_, x)| **x != 0)
            .map(|(i, _)| i)
            .collect();
        self.out_total += fired.len() as u64;
        if !fired.is_empty() {
            let _ = writeln!(self.spikes, "{{\"time_s\":{t_s:.3},\"mn\":{fired:?}}}");
        }
        if k % 25 == 0 {
            let s = &self.runner.neuromod_sample;
            let hidden: usize = self.runner.v_h.iter().map(|v| v.len()).sum();
            let _ = writeln!(
                self.neuromod,
                "{}",
                serde_json::json!({
                    "time_s": t_s,
                    "levels": self.runner.neuromod_levels(),
                    "sample": s,
                    "hidden_cells": hidden,
                })
            );
        }
        out
    }

    fn flush(&mut self) {
        let _ = self.trace.flush();
        let _ = self.spikes.flush();
        let _ = self.neuromod.flush();
        if let Some(tl) = self.types.as_mut() {
            let _ = tl.out.flush();
        }
        if let Some(cl) = self.cells.as_mut() {
            let _ = cl.out.flush();
        }
        if let Some(f) = self.eye_levels.as_mut() {
            let _ = f.flush();
        }
    }
}

fn main() -> Result<(), String> {
    let a = parse()?;
    std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
    let frames = (a.seconds * 500.0).round() as u64;
    let mut female = Brain::load(
        "female",
        &a.female,
        &a.out,
        a.seed,
        &a.type_log,
        a.type_window_ms,
        &a.cell_log,
        a.graded_eyes,
        a.eye_level_every,
    )?;
    let mut male = Brain::load(
        "male",
        &a.male,
        &a.out,
        a.seed.wrapping_add(1),
        &a.type_log,
        a.type_window_ms,
        &a.cell_log,
        a.graded_eyes,
        a.eye_level_every,
    )?;
    let world_log = std::fs::File::create(a.out.join("world.log")).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&a.world);
    cmd.arg(&a.model)
        .arg(&a.female_labels)
        .arg(&a.male_labels)
        .arg(&a.out)
        .arg(frames.to_string());
    if !a.placement.is_empty() {
        cmd.arg("--placement").args(&a.placement);
    }
    if let Some(n) = a.trace_every {
        cmd.arg("--trace-every").arg(n.to_string());
    }
    cmd.arg("--photoreceptor-io")
        .arg(if a.graded_eyes { "graded" } else { "spike" });
    cmd.args(&a.world_args);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(world_log))
        .spawn()
        .map_err(|e| format!("world: {e}"))?;
    let mut to_world = child.stdin.take().ok_or("world stdin")?;
    let mut from_world = child.stdout.take().ok_or("world stdout")?;
    let (nsf, nsm) = (female.n_s, male.n_s);
    let mut senses = vec![0u8; nsf + nsm];
    let t0 = Instant::now();
    let mut done = 0u64;
    for k in 0..frames {
        from_world
            .read_exact(&mut senses)
            .map_err(|e| format!("world closed at frame {k}: {e} (see world.log)"))?;
        let (sf, sm) = senses.split_at(nsf);
        let (of, om) = std::thread::scope(|s| {
            let h = s.spawn(|| female.frame(k, sf));
            let om = male.frame(k, sm);
            (h.join().expect("female brain"), om)
        });
        to_world
            .write_all(&of)
            .and_then(|_| to_world.write_all(&om))
            .and_then(|_| to_world.flush())
            .map_err(|e| format!("world write at frame {k}: {e}"))?;
        done = k + 1;
        if done % 250 == 0 {
            let el = t0.elapsed().as_secs_f64();
            let per = el / done as f64;
            eprintln!(
                "[brains] frame {done}/{frames} sim {:.2} s wall {:.0} s ({:.0} ms/frame, eta {:.0} min) | female in {} hid {} out {} | male in {} hid {} out {}",
                done as f64 * 0.002,
                el,
                per * 1e3,
                per * (frames - done) as f64 / 60.0,
                female.in_total,
                female.hidden_total,
                female.out_total,
                male.in_total,
                male.hidden_total,
                male.out_total
            );
            female.flush();
            male.flush();
        }
    }
    female.flush();
    male.flush();
    drop(to_world);
    let status = child.wait().map_err(|e| e.to_string())?;
    let summary = serde_json::json!({
        "frames": done,
        "sim_s": done as f64 * 0.002,
        "wall_s": t0.elapsed().as_secs_f64(),
        "world_exit": status.code(),
        "female": {"sensory_spikes_in": female.in_total, "graded_photoreceptor_events_in": female.graded_events, "hidden_spikes": female.hidden_total, "mn_spikes": female.out_total, "neuromod_levels": female.runner.neuromod_levels()},
        "male": {"sensory_spikes_in": male.in_total, "graded_photoreceptor_events_in": male.graded_events, "hidden_spikes": male.hidden_total, "mn_spikes": male.out_total, "neuromod_levels": male.runner.neuromod_levels()},
    });
    eprintln!("[brains] {summary}");
    std::fs::write(a.out.join("summary.json"), summary.to_string()).map_err(|e| e.to_string())?;
    Ok(())
}
