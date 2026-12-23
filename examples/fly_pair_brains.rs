// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Two AARNN connectome brains (female BANC v888, male CNS v1.0) closed-loop with two
//! biomimetic fly bodies in one MuJoCo world (tools/fly-pair-mujoco/fly_pair_world), in
//! lock-step.
//!
//! Every 2 ms frame the world sends each fly's drosophila_senses_v1 afferent spikes
//! (1 = fired since the previous frame); each brain takes them as they come (no random
//! floor: an input spikes only when its afferent fired, and a silent body is a silent input;
//! with the importer's `io.afferent_inputs` every afferent has its own input and its own
//! train, the world's `--afferent-trains renewal`), takes two `step_sync(1.0)` substeps
//! with the frame on the first, and returns its MN spikes (OR of both substeps) for the
//! world's drosophila_mn_muscles_v1 decoder. Growth stays as the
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
//! `<fly>_eye_levels.jsonl`. `<fly>_sensors.jsonl` (`fly-pair-sensors-v2`) has a row per
//! frame: `spikes`, the spiking inputs that fired, and `levels`, the graded channels' levels
//! (0..255) in the header's `graded_channels` order (with `graded_release_hz_at_255`), so
//! the UI replay (`NM_UI_REPLAY_INPUT`) drives the same inputs, as they come.
//!
//! `--world-arg` passes one argument through to the world (repeatable). `--type-log`
//! writes `<fly>_types.jsonl`: per window, the mean spike rate of every hidden cell group
//! (connectome cell types from the network's `connectome_labels.hidden_nodes`; a pattern
//! ending in `*` is a prefix) and, for graded (non-spiking) cells, their mean
//! spike-equivalent release rate. `--cell-log` writes `<fly>_cells.jsonl`: the same rate
//! per window for every single cell of the named types (header: their labels).
//!
//! # Interruption and resume
//!
//! `--checkpoint-every S` stores, every S simulated seconds, all that the run needs to go on:
//! `<out>/ckpt/frame_<frames done>/` holds each brain's snapshot (streamed compact JSON,
//! zstd), its continuation state (`Runner::continuation`: what a snapshot leaves out), its
//! encoder phases, random state and log accumulators, and the byte offsets of its traces.
//! It is written under a temporary name in the same directory, synced, then renamed, so a
//! directory with the final name is complete. The newest `--checkpoint-keep` (2) stay.
//!
//! `--resume` continues from the newest checkpoint: the brains load it, their traces are
//! truncated to its offsets, and the world is replayed. The world is a deterministic program
//! of its inputs, so instead of a serialised MuJoCo, muscle, sense and photon-noise state
//! (easy to get subtly wrong) it is given the recorded motor-neuron spikes of the frames
//! already done, and a digest of every sense it sent must match the one in the checkpoint.
//! That costs about 1/16 of the time the closed loop took. Without a checkpoint `--resume`
//! starts from zero; when `summary.json` says the run is complete it does nothing.
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::{CheckpointSize, Runner, publish_dir, write_synced};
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
    checkpoint_every_s: f64,
    checkpoint_keep: usize,
    resume: bool,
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
        checkpoint_every_s: 0.0,
        checkpoint_keep: 2,
        resume: false,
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
            "--checkpoint-every" => {
                a.checkpoint_every_s = v()?.parse().map_err(|_| "checkpoint-every")?;
            }
            "--checkpoint-keep" => {
                a.checkpoint_keep = v()?.parse().map_err(|_| "checkpoint-keep")?;
            }
            "--resume" => a.resume = true,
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

/// A checkpoint directory's host state (`host.json`).
const CHECKPOINT_SCHEMA: &str = "fly-pair-checkpoint-v1";

/// FNV-1a over everything the world sent; identifies a replay.
#[derive(Clone, Copy)]
struct Digest(u64);

impl Digest {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn add(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn of_file(path: &Path) -> Result<String, String> {
        let mut d = Self::new();
        d.add(&std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?);
        Ok(d.hex())
    }
    fn hex(self) -> String {
        format!("{:016x}", self.0)
    }
}

fn bits(v: &[f64]) -> Vec<u64> {
    v.iter().map(|x| x.to_bits()).collect()
}

fn from_bits(v: &serde_json::Value, what: &str) -> Result<Vec<f64>, String> {
    numbers(v, what).map(|v| v.into_iter().map(f64::from_bits).collect())
}

fn numbers(v: &serde_json::Value, what: &str) -> Result<Vec<u64>, String> {
    v.as_array()
        .and_then(|a| a.iter().map(serde_json::Value::as_u64).collect())
        .ok_or(format!("checkpoint: {what} is not a list of integers"))
}

fn number(v: &serde_json::Value, what: &str) -> Result<u64, String> {
    v.as_u64()
        .ok_or(format!("checkpoint: {what} is not an integer"))
}

/// Checkpoints of a run, oldest first: (frames done, directory).
fn checkpoints(out: &Path) -> Vec<(u64, PathBuf)> {
    let mut v: Vec<(u64, PathBuf)> = std::fs::read_dir(out.join("ckpt"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let k = e
                .file_name()
                .to_str()?
                .strip_prefix("frame_")?
                .parse()
                .ok()?;
            e.path().join("host.json").is_file().then(|| (k, e.path()))
        })
        .collect();
    v.sort();
    v
}

/// A frame's network input: each spiking input fires when its afferent fired since the
/// previous frame, and only then (no random floor; graded channels carry no spikes).
fn afferent_input(senses: &[u8], is_graded: &[bool], n_s: usize) -> Vec<i8> {
    (0..n_s)
        .map(|i| {
            let fired = senses.get(i).copied().unwrap_or(0) != 0;
            i8::from(fired && !is_graded.get(i).copied().unwrap_or(false))
        })
        .collect()
}

/// One `fly-pair-sensors-v2` row: the spiking inputs that fired, and the graded channels'
/// levels in `graded` order.
fn sensors_row(t_s: f64, input: &[i8], senses: &[u8], graded: &[usize]) -> String {
    let spikes: Vec<usize> = input
        .iter()
        .enumerate()
        .filter(|(_, x)| **x != 0)
        .map(|(i, _)| i)
        .collect();
    let mut row = format!("{{\"time_s\":{t_s:.3},\"spikes\":{spikes:?}");
    if !graded.is_empty() {
        let levels: Vec<u8> = graded
            .iter()
            .map(|&i| senses.get(i).copied().unwrap_or(0))
            .collect();
        row.push_str(&format!(",\"levels\":{levels:?}"));
    }
    row.push_str("}\n");
    row
}

/// The checkpoint a run resumes from.
struct Resume {
    dir: PathBuf,
    frames: u64,
    host: serde_json::Value,
}

struct Brain {
    name: &'static str,
    out: PathBuf,
    runner: Runner,
    n_s: usize,
    n_o: usize,
    /// Inputs with a per-afferent label (`<channel>@<cell id>`).
    per_afferent: usize,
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
        fresh: bool,
    ) -> Self {
        let idx: Vec<usize> = (0..labels.len())
            .filter(|&j| type_pattern(patterns, &labels[j]).is_some())
            .collect();
        let names: Vec<&str> = idx.iter().map(|&j| labels[j].as_str()).collect();
        let window_frames = window_frames.max(1);
        if fresh {
            let _ = writeln!(
                out,
                "{}",
                serde_json::json!({"schema": "fly-pair-cells-v1", "window_ms": window_frames * 2,
                                   "hidden_index": idx, "cells": names})
            );
        }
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

    fn state(&self) -> serde_json::Value {
        serde_json::json!({"frames": self.frames, "spikes": self.spikes,
                           "graded": bits(&self.graded), "is_graded": self.is_graded})
    }

    fn restore(&mut self, v: &serde_json::Value) -> Result<(), String> {
        let spikes = numbers(&v["spikes"], "cell spikes")?;
        let graded = from_bits(&v["graded"], "cell graded")?;
        let is_graded: Vec<bool> =
            serde_json::from_value(v["is_graded"].clone()).map_err(|e| e.to_string())?;
        let n = self.idx.len();
        if spikes.len() != n || graded.len() != n || is_graded.len() != n {
            return Err("checkpoint: --cell-log names other cells".into());
        }
        self.frames = number(&v["frames"], "cell frames")?;
        self.spikes = spikes.into_iter().map(|x| x as u32).collect();
        self.graded = graded;
        self.is_graded = is_graded;
        Ok(())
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

    fn state(&self) -> serde_json::Value {
        serde_json::json!({"groups": self.groups, "frames": self.frames, "spikes": self.spikes,
                           "graded_sum": bits(&self.graded_sum),
                           "graded_cells": self.graded_cells})
    }

    fn restore(&mut self, v: &serde_json::Value) -> Result<(), String> {
        if v["groups"] != serde_json::json!(self.groups) {
            return Err("checkpoint: --type-log names other types".into());
        }
        self.frames = number(&v["frames"], "type frames")?;
        self.spikes = numbers(&v["spikes"], "type spikes")?;
        self.graded_sum = from_bits(&v["graded_sum"], "type graded")?;
        self.graded_cells = numbers(&v["graded_cells"], "type graded cells")?
            .into_iter()
            .map(|x| x as usize)
            .collect();
        Ok(())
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
    fn load(name: &'static str, a: &Args, resume: Option<&Resume>) -> Result<Self, String> {
        let t0 = Instant::now();
        let path = match name {
            "female" => &a.female,
            _ => &a.male,
        };
        let graded_eyes = a.graded_eyes;
        let out = &a.out;
        let state = resume.map(|r| &r.host[name]);
        let fresh = state.is_none();
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        // a resumed brain is the checkpoint's: weights, anatomy and state
        if let Some(r) = resume {
            let dir = r.dir.join(name);
            runner
                .read_checkpoint(&dir, 1.0)
                .map_err(|e| format!("{}: {e}", dir.display()))?;
        } else {
            runner
                .import_network_file(path)
                .map_err(|e| e.to_string())?;
            runner.set_dt(1.0);
        }
        // hidden cell types (`region:type:side:id`) and sensory labels
        let names = |key: &str| -> Vec<String> {
            runner
                .connectome_labels
                .as_ref()
                .and_then(|v| v[key].as_array())
                .map(|l| {
                    l.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let (hidden_labels, sensory_labels) = (names("hidden_nodes"), names("sensory_nodes"));
        // NM_NEUROMOD_TRACE_DIR: a resumed run writes its own file beside the first one
        runner.neuromod_trace_label = Some(match resume {
            Some(r) => format!("fly_pair_{name}_from_{:08}", r.frames),
            None => format!("fly_pair_{name}"),
        });
        let n_s = runner.net.num_sensory_neurons;
        let n_o = runner.last_spk_o.len().max(runner.net.num_output_neurons);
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
        let per_afferent = sensory_labels.iter().filter(|l| l.contains('@')).count();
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
            "input": "afferent spikes as they come (no encoder floor)",
            "per_afferent_inputs": per_afferent,
            "photoreceptor_io": if graded_eyes { "graded" } else { "spike" },
            "graded_photoreceptors": graded.len(),
            "photoreceptor_release_hz_model": PHOTORECEPTOR_RELEASE_HZ,
            "neuromod_levels": runner.neuromod_levels(),
        });
        eprintln!("[brains] {info}");
        if fresh {
            std::fs::write(
                out.join(format!("{name}_brain_info.json")),
                info.to_string(),
            )
            .map_err(|e| e.to_string())?;
        }
        // a resumed trace goes on where the checkpoint left it
        let open = |f: &str| -> Result<BufWriter<std::fs::File>, String> {
            let file = format!("{name}_{f}.jsonl");
            let path = out.join(&file);
            let error = |e: std::io::Error| format!("{}: {e}", path.display());
            let Some(state) = state else {
                return Ok(BufWriter::new(std::fs::File::create(&path).map_err(error)?));
            };
            let at = number(&state["files"][f], &file)?;
            let mut h = std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .map_err(error)?;
            if h.metadata().map_err(error)?.len() < at {
                return Err(format!("{file} is shorter than the checkpoint says"));
            }
            h.set_len(at)
                .and_then(|_| h.seek(SeekFrom::End(0)))
                .map_err(error)?;
            Ok(BufWriter::new(h))
        };
        let mut trace = open("sensors")?;
        let header = |f: &mut BufWriter<std::fs::File>, v: serde_json::Value| {
            if fresh {
                writeln!(f, "{v}").map_err(|e| e.to_string())
            } else {
                Ok(())
            }
        };
        header(
            &mut trace,
            serde_json::json!({
                "schema": "fly-pair-sensors-v2",
                "brain": name,
                "network": path,
                "frame_ms": 2.0,
                "sensory": n_s,
                "input": "pass_through",
                "encoding": "spikes: the spiking inputs whose drosophila_senses_v1 afferent fired since the previous frame, taken as they come on the first 1 ms substep (no encoder floor); levels: the graded channels' levels, in graded_channels order",
                "graded_channels": graded,
                "graded_release_hz_at_255": PHOTORECEPTOR_RELEASE_HZ,
                "graded_encoding": "graded channels: photoreceptor depolarisation level 0..255 (0..60 mV above dark rest), released tonically at level / 255 x graded_release_hz_at_255 (model Hz) on every 1 ms substep",
            }),
        )?;
        let eye_levels = if graded.is_empty() || a.eye_level_every == 0 {
            None
        } else {
            let mut f = open("eye_levels")?;
            let labels: Vec<&str> = graded.iter().map(|&i| sensory_labels[i].as_str()).collect();
            header(
                &mut f,
                serde_json::json!({
                    "schema": "fly-pair-eye-levels-v1",
                    "brain": name,
                    "every_frames": a.eye_level_every,
                    "frame_ms": 2.0,
                    "encoding": "graded photoreceptor depolarisation, 0..255 = 0..60 mV above dark rest",
                    "sensory_index": graded,
                    "labels": labels,
                }),
            )?;
            Some(f)
        };
        let window = (a.type_window_ms / 2.0).round().max(1.0) as u64;
        let mut brain = Self {
            name,
            out: out.clone(),
            runner,
            n_s,
            n_o,
            per_afferent,
            trace,
            spikes: open("mn_spikes")?,
            neuromod: open("neuromod")?,
            out_total: 0,
            in_total: 0,
            hidden_total: 0,
            types: if a.type_log.is_empty() {
                None
            } else {
                Some(TypeLog::new(
                    &a.type_log,
                    &hidden_labels,
                    window,
                    open("types")?,
                ))
            },
            cells: if a.cell_log.is_empty() {
                None
            } else {
                Some(CellLog::new(
                    &a.cell_log,
                    &hidden_labels,
                    window,
                    open("cells")?,
                    fresh,
                ))
            },
            graded,
            is_graded,
            graded_events: 0.0,
            eye_levels,
            eye_level_every: a.eye_level_every,
        };
        if let Some(state) = state {
            brain.restore(state)?;
        }
        Ok(brain)
    }

    /// The host's own state of this brain, with its trace files synced to disk.
    fn state(&mut self) -> Result<serde_json::Value, String> {
        self.flush();
        let mut files = serde_json::Map::new();
        let mut add = |f: &str, w: &BufWriter<std::fs::File>| -> Result<(), String> {
            let at = w
                .get_ref()
                .sync_data()
                .and_then(|_| w.get_ref().metadata())
                .map_err(|e| format!("{f}: {e}"))?
                .len();
            files.insert(f.to_string(), at.into());
            Ok(())
        };
        add("sensors", &self.trace)?;
        add("mn_spikes", &self.spikes)?;
        add("neuromod", &self.neuromod)?;
        if let Some(t) = &self.types {
            add("types", &t.out)?;
        }
        if let Some(c) = &self.cells {
            add("cells", &c.out)?;
        }
        if let Some(e) = &self.eye_levels {
            add("eye_levels", e)?;
        }
        Ok(serde_json::json!({
            "in_total": self.in_total,
            "hidden_total": self.hidden_total,
            "out_total": self.out_total,
            "graded_events": self.graded_events.to_bits(),
            "types": self.types.as_ref().map(TypeLog::state),
            "cells": self.cells.as_ref().map(CellLog::state),
            "files": files,
        }))
    }

    fn restore(&mut self, v: &serde_json::Value) -> Result<(), String> {
        if v.get("phase").is_some() {
            return Err(format!(
                "checkpoint: {} was written by the encoder with a random floor; this one has none",
                self.name
            ));
        }
        self.in_total = number(&v["in_total"], "in_total")?;
        self.hidden_total = number(&v["hidden_total"], "hidden_total")?;
        self.out_total = number(&v["out_total"], "out_total")?;
        self.graded_events = f64::from_bits(number(&v["graded_events"], "graded_events")?);
        if let Some(t) = self.types.as_mut() {
            t.restore(&v["types"])?;
        }
        if let Some(c) = self.cells.as_mut() {
            c.restore(&v["cells"])?;
        }
        Ok(())
    }

    /// Writes this brain's part of a checkpoint into `<dir>/<name>/`; returns the host state
    /// and the sizes.
    fn checkpoint(&mut self, dir: &Path) -> Result<(serde_json::Value, CheckpointSize), String> {
        let state = self.state()?;
        let size = self
            .runner
            .write_checkpoint(&dir.join(self.name))
            .map_err(|e| format!("{} checkpoint: {e}", self.name))?;
        Ok((state, size))
    }

    /// The motor neurons that fired in each of the first `frames` frames, from the trace.
    fn recorded_spikes(&self, frames: u64) -> Result<Vec<Vec<usize>>, String> {
        let path = self.out.join(format!("{}_mn_spikes.jsonl", self.name));
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut v = vec![Vec::new(); frames as usize];
        for line in text.lines() {
            let row: serde_json::Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
            let k = (row["time_s"].as_f64().unwrap_or(-1.0) * 500.0).round();
            let Some(slot) = (k >= 0.0).then(|| v.get_mut(k as usize)).flatten() else {
                return Err(format!("{}: a row at frame {k}", path.display()));
            };
            *slot = numbers(&row["mn"], "mn")?
                .into_iter()
                .map(|x| x as usize)
                .collect();
        }
        Ok(v)
    }

    /// One 2 ms frame: record the senses, take them as input, two 1 ms substeps, MN spikes
    /// out.
    fn frame(&mut self, k: u64, senses: &[u8]) -> Vec<u8> {
        let t_s = k as f64 * 0.002;
        let input = afferent_input(senses, &self.is_graded, self.n_s);
        let _ = self
            .trace
            .write_all(sensors_row(t_s, &input, senses, &self.graded).as_bytes());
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

/// Counts the bytes that pass through.
struct CountingWriter<W: Write>(W, u64);

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1 += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// What a checkpoint is a state of: resuming with another world, body, network or option
/// would not continue the same run.
/// What a checkpoint is a state of: resuming with another world, body, network or option
/// would not continue the same run.
fn identity(a: &Args) -> Result<serde_json::Value, String> {
    let bytes = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| m.len())
            .map_err(|e| e.to_string())
    };
    let mut models = serde_json::Map::new();
    let dir = a.model.parent().unwrap_or(Path::new("."));
    for e in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "xml") {
            let name = e.file_name().to_string_lossy().into_owned();
            models.insert(name, Digest::of_file(&p)?.into());
        }
    }
    Ok(serde_json::json!({
        "female": [a.female, bytes(&a.female)?],
        "male": [a.male, bytes(&a.male)?],
        "world": Digest::of_file(&a.world)?,
        "models": models,
        "labels": [Digest::of_file(&a.female_labels)?, Digest::of_file(&a.male_labels)?],
        "seed": a.seed,
        "placement": a.placement,
        "world_args": a.world_args,
        "trace_every": a.trace_every,
        "graded_eyes": a.graded_eyes,
        "eye_level_every": a.eye_level_every,
        "type_window_ms": a.type_window_ms,
    }))
}

/// Stores the state after `done` frames; see the module documentation.
fn store_checkpoint(
    a: &Args,
    done: u64,
    digest: Digest,
    identity: &serde_json::Value,
    female: &mut Brain,
    male: &mut Brain,
) -> Result<(), String> {
    let t0 = Instant::now();
    let root = a.out.join("ckpt");
    let error = |e: std::io::Error| format!("checkpoint: {e}");
    std::fs::create_dir_all(&root).map_err(error)?;
    // leftovers of an interrupted write (only this run's own temporary directories)
    for e in std::fs::read_dir(&root).map_err(error)?.flatten() {
        if e.file_name().to_string_lossy().starts_with(".tmp_frame_") {
            std::fs::remove_dir_all(e.path()).map_err(error)?;
        }
    }
    let tmp = root.join(format!(".tmp_frame_{done:08}"));
    std::fs::create_dir_all(&tmp).map_err(error)?;
    let (f, m) = std::thread::scope(|s| {
        let h = s.spawn(|| female.checkpoint(&tmp));
        let m = male.checkpoint(&tmp);
        (h.join().expect("female checkpoint"), m)
    });
    let ((f, f_size), (m, m_size)) = (f?, m?);
    let host = serde_json::json!({
        "schema": CHECKPOINT_SCHEMA,
        "frames": done,
        "senses_digest": digest.hex(),
        "identity": identity,
        "bytes": {"female": [f_size.json, f_size.stored], "male": [m_size.json, m_size.stored]},
        "female": f,
        "male": m,
    });
    write_synced(&tmp.join("host.json"), host.to_string().as_bytes()).map_err(error)?;
    publish_dir(&tmp, &root.join(format!("frame_{done:08}"))).map_err(error)?;
    let all = checkpoints(&a.out);
    let old = all.len().saturating_sub(a.checkpoint_keep.max(1));
    for (_, dir) in &all[..old] {
        std::fs::remove_dir_all(dir).map_err(error)?;
    }
    eprintln!(
        "[brains] checkpoint at frame {done}: female {:.2} GB JSON, {:.2} GB on disk; male {:.2} GB JSON, {:.2} GB on disk; {:.0} s",
        f_size.json as f64 * 1e-9,
        f_size.stored as f64 * 1e-9,
        m_size.json as f64 * 1e-9,
        m_size.stored as f64 * 1e-9,
        t0.elapsed().as_secs_f64()
    );
    Ok(())
}

fn main() -> Result<(), String> {
    let a = parse()?;
    std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
    let frames = (a.seconds * 500.0).round() as u64;
    let identity = identity(&a)?;
    if a.resume
        && let Ok(text) = std::fs::read_to_string(a.out.join("summary.json"))
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        && v["frames"].as_u64() == Some(frames)
        && v["identity"] == identity
    {
        eprintln!("[brains] already complete: {frames} frames");
        return Ok(());
    }
    let resume = match checkpoints(&a.out).pop() {
        Some((k, dir)) if a.resume && k <= frames => {
            let text = std::fs::read_to_string(dir.join("host.json")).map_err(|e| e.to_string())?;
            let host: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            if host["schema"] != CHECKPOINT_SCHEMA || host["identity"] != identity {
                return Err(format!(
                    "{} is a checkpoint of another run (network, body, world or options differ); use a new --out",
                    dir.display()
                ));
            }
            eprintln!("[brains] resuming after frame {k} from {}", dir.display());
            Some(Resume {
                dir,
                frames: k,
                host,
            })
        }
        _ => None,
    };
    if resume.is_none() && !checkpoints(&a.out).is_empty() {
        return Err(format!(
            "{} holds the checkpoints of an earlier run: continue it with --resume, or use a new --out",
            a.out.display()
        ));
    }
    let start = resume.as_ref().map_or(0, |r| r.frames);
    let mut female = Brain::load("female", &a, resume.as_ref())?;
    let mut male = Brain::load("male", &a, resume.as_ref())?;
    let renewal = a
        .world_args
        .windows(2)
        .any(|w| w[0] == "--afferent-trains" && w[1] == "renewal");
    if female.per_afferent + male.per_afferent > 0 && !renewal {
        eprintln!(
            "[brains] warning: {} + {} per-afferent inputs, but the world runs without \
             `--world-arg --afferent-trains --world-arg renewal`: each afferent keeps a \
             deterministic phase-accumulator train",
            female.per_afferent, male.per_afferent
        );
    }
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
    // per-afferent trains take the run's seed (an older world has no such option)
    if a.world_args.iter().any(|x| x == "--afferent-trains")
        && !a.world_args.iter().any(|x| x == "--afferent-seed")
    {
        cmd.arg("--afferent-seed").arg(a.seed.to_string());
    }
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
    let mut digest = Digest::new();
    if let Some(r) = &resume {
        // the world again from its start, moved by the recorded motor-neuron spikes
        let t0 = Instant::now();
        let (sf, sm) = (female.recorded_spikes(start)?, male.recorded_spikes(start)?);
        let mut buf = vec![0u8; female.n_o + male.n_o];
        for (k, (f, m)) in sf.iter().zip(&sm).enumerate() {
            from_world
                .read_exact(&mut senses)
                .map_err(|e| format!("world closed in replay at frame {k}: {e}"))?;
            digest.add(&senses);
            buf.fill(0);
            f.iter().for_each(|&o| buf[o] = 1);
            m.iter().for_each(|&o| buf[female.n_o + o] = 1);
            to_world
                .write_all(&buf)
                .and_then(|_| to_world.flush())
                .map_err(|e| format!("world write in replay at frame {k}: {e}"))?;
        }
        if r.host["senses_digest"] != digest.hex() {
            return Err(format!(
                "the world did not replay: its senses over {start} frames differ from the checkpoint's"
            ));
        }
        eprintln!(
            "[brains] world replayed {start} frames in {:.0} s, senses identical",
            t0.elapsed().as_secs_f64()
        );
    }
    let checkpoint_every = (a.checkpoint_every_s * 500.0).round() as u64;
    let t0 = Instant::now();
    let mut done = start;
    for k in start..frames {
        from_world
            .read_exact(&mut senses)
            .map_err(|e| format!("world closed at frame {k}: {e} (see world.log)"))?;
        digest.add(&senses);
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
            let per = el / (done - start) as f64;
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
        if checkpoint_every > 0 && done % checkpoint_every == 0 && done < frames {
            store_checkpoint(&a, done, digest, &identity, &mut female, &mut male)?;
        }
    }
    female.flush();
    male.flush();
    drop(to_world);
    let status = child.wait().map_err(|e| e.to_string())?;
    let summary = serde_json::json!({
        "frames": done,
        "resumed_from_frame": start,
        "identity": identity,
        "senses_digest": digest.hex(),
        "sim_s": done as f64 * 0.002,
        "wall_s": t0.elapsed().as_secs_f64(),
        "world_exit": status.code(),
        "female": {"sensory_spikes_in": female.in_total, "graded_photoreceptor_events_in": female.graded_events, "hidden_spikes": female.hidden_total, "mn_spikes": female.out_total, "neuromod_levels": female.runner.neuromod_levels()},
        "male": {"sensory_spikes_in": male.in_total, "graded_photoreceptor_events_in": male.graded_events, "hidden_spikes": male.hidden_total, "mn_spikes": male.out_total, "neuromod_levels": male.runner.neuromod_levels()},
    });
    eprintln!("[brains] {summary}");
    // under its final name only when complete: --resume reads it as "nothing left to do"
    let tmp = a.out.join(".summary.json.tmp");
    write_synced(&tmp, summary.to_string().as_bytes())
        .and_then(|_| std::fs::rename(&tmp, a.out.join("summary.json")))
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_has_no_random_floor() {
        // a silent body: no input spike in any frame, however many frames
        let is_graded = [false, false, true, false];
        for _ in 0..10_000 {
            assert_eq!(afferent_input(&[0, 0, 0, 0], &is_graded, 4), [0, 0, 0, 0]);
        }
        // an afferent spike is one input spike; a graded level never is
        assert_eq!(afferent_input(&[1, 0, 200, 1], &is_graded, 4), [1, 0, 0, 1]);
        // a short frame leaves the rest silent
        assert_eq!(afferent_input(&[1], &is_graded, 4), [1, 0, 0, 0]);
    }

    #[test]
    fn sensors_rows_are_sparse_spikes_and_graded_levels() {
        let senses = [1u8, 0, 17, 1, 0, 255];
        let is_graded = [false, false, true, false, false, true];
        let input = afferent_input(&senses, &is_graded, senses.len());
        let row = sensors_row(0.004, &input, &senses, &[2, 5]);
        assert!(row.ends_with('\n'));
        let v: serde_json::Value = serde_json::from_str(row.trim_end()).unwrap();
        assert_eq!(v["time_s"].as_f64(), Some(0.004));
        assert_eq!(v["spikes"], serde_json::json!([0, 3]));
        assert_eq!(v["levels"], serde_json::json!([17, 255]));
        // no graded channels: no levels
        let row = sensors_row(0.0, &[0, 0], &[0, 0], &[]);
        assert_eq!(row, "{\"time_s\":0.000,\"spikes\":[]}\n");
    }
}
