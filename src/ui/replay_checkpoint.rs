// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Replay captures that survive a crash.
//!
//! A capture of a complete connectome takes hours. With
//! `NM_UI_REPLAY_CHECKPOINT_DIR` it stores, every `NM_UI_REPLAY_CHECKPOINT_S`
//! simulated seconds, the network ([`Runner::write_checkpoint`]) and what the
//! picture shows of its past (glow, rasters, oscilloscope traces, encoder
//! phases and random state) in `frame_<2 ms frames done>/`, and starts from
//! the newest one when it is run again: the frames after it come out as they
//! would have without the interruption. Every directory is written under a
//! temporary name and renamed when complete; the two newest stay.
//!
//! `NM_UI_REPLAY_LOAD=<network file>` loads the network as the closed loop
//! does (streamed import, 1 ms steps) instead of through `--network`, so with
//! the encoder seed of that brain (`NM_UI_REPLAY_SEED`) the replay is the
//! recorded run itself: `out_spikes.jsonl` beside the frames then equals the
//! run's motor-neuron trace.

use super::{App, Probe, ProbeKind, ProbeTarget, ReplayCapture, egui};
use crate::runner::{Runner, publish_dir, write_synced};
use anyhow::{Context, anyhow, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const SCHEMA: &str = "aarnn-ui-replay-checkpoint-v1";
const UI_FILE: &str = "ui.json";
const KEEP: usize = 2;

/// Where and how often a capture stores itself.
pub(super) struct Store {
    dir: PathBuf,
    /// 2 ms frames between checkpoints.
    every: u64,
    /// What the capture is of; a checkpoint of another one is refused.
    identity: Value,
    /// Frame of the newest checkpoint.
    last: u64,
}

impl Store {
    /// The store the environment asks for, for a replay of `input` with one
    /// picture per `every` frames.
    pub(super) fn from_env(input: &str, every: u64) -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("NM_UI_REPLAY_CHECKPOINT_DIR")?);
        let seconds: f64 = std::env::var("NM_UI_REPLAY_CHECKPOINT_S")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5.0);
        Some(Self {
            dir,
            // a checkpoint falls between two pictures
            every: (((seconds * 500.0) as u64) / every).max(1) * every,
            identity: json!({
                "input": input,
                "network": std::env::var("NM_UI_REPLAY_LOAD").ok(),
                "every": every,
                "seed": seed(),
                "probes": std::env::var("NM_UI_REPLAY_PROBES").ok(),
            }),
            last: 0,
        })
    }

    pub(super) fn due(&self, frame: u64) -> bool {
        frame > self.last && frame % self.every == 0
    }
}

/// Seed of the encoder's random floor.
pub(super) fn seed() -> u64 {
    std::env::var("NM_UI_REPLAY_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(7)
}

/// Complete checkpoints in `dir`, oldest first.
fn stored(dir: &Path) -> Vec<(u64, PathBuf)> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let frame = name.to_str()?.strip_prefix("frame_")?.parse().ok()?;
            e.path().join(UI_FILE).is_file().then(|| (frame, e.path()))
        })
        .collect();
    v.sort();
    v
}

/// Load the replayed network into the starting UI's runner: the newest
/// checkpoint, or else the file `NM_UI_REPLAY_LOAD` names. Without either
/// the runner stays as it is.
pub(super) fn load_network(runner: &mut Runner) -> anyhow::Result<()> {
    let newest = std::env::var_os("NM_UI_REPLAY_CHECKPOINT_DIR")
        .and_then(|dir| stored(Path::new(&dir)).pop());
    if let Some((frame, dir)) = newest {
        runner
            .read_checkpoint(&dir, 1.0)
            .with_context(|| format!("checkpoint {}", dir.display()))?;
        crate::nm_log!(
            "[ui.replay] network as after frame {frame}, {}",
            dir.display()
        );
    } else if let Some(path) = std::env::var_os("NM_UI_REPLAY_LOAD") {
        let path = Path::new(&path);
        runner
            .import_network_file(path)
            .with_context(|| format!("network {}", path.display()))?;
        runner.set_dt(1.0);
        crate::nm_log!("[ui.replay] network from {}", path.display());
    }
    Ok(())
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|x| x.to_bits()).collect()
}

fn layers(v: &[Vec<f32>]) -> Vec<Vec<u32>> {
    v.iter().map(|l| bits(l)).collect()
}

fn floats(v: &Value) -> anyhow::Result<Vec<f32>> {
    let v: Vec<u32> = serde_json::from_value(v.clone())?;
    Ok(v.into_iter().map(f32::from_bits).collect())
}

fn float_layers(v: &Value) -> anyhow::Result<Vec<Vec<f32>>> {
    v.as_array()
        .context("no layers")?
        .iter()
        .map(floats)
        .collect()
}

fn count(v: &Value) -> anyhow::Result<u64> {
    v.as_u64().ok_or_else(|| anyhow!("{v} is not a count"))
}

fn probe_state(p: &Probe) -> Option<Value> {
    let cell = match p.target {
        ProbeTarget::Hidden(l, j) => json!([l, j]),
        ProbeTarget::Output(k) => json!([k]),
        _ => return None,
    };
    Some(json!({
        "id": p.id,
        "name": p.name,
        "color": p.color.to_array(),
        "cell": cell,
        "data": bits(&p.data),
        "at": p.write_idx,
        "level": p.scope_level.to_bits(),
        "hold": p.scope_hold_samples,
    }))
}

fn probe_from(v: &Value) -> anyhow::Result<Probe> {
    let cell: Vec<usize> = serde_json::from_value(v["cell"].clone())?;
    let target = match cell[..] {
        [l, j] => ProbeTarget::Hidden(l, j),
        [k] => ProbeTarget::Output(k),
        _ => return Err(anyhow!("probe of cell {cell:?}")),
    };
    let [r, g, b, a]: [u8; 4] = serde_json::from_value(v["color"].clone())?;
    let data = floats(&v["data"])?;
    let mut p = Probe::new(
        count(&v["id"])? as u32,
        v["name"].as_str().unwrap_or_default().to_string(),
        egui::Color32::from_rgba_premultiplied(r, g, b, a),
        target,
        ProbeKind::Membrane,
        data.len(),
    );
    p.data = data;
    p.write_idx = count(&v["at"])? as usize;
    p.scope_level = f32::from_bits(count(&v["level"])? as u32);
    p.scope_hold_samples = count(&v["hold"])? as u8;
    Ok(p)
}

impl App {
    /// Store the capture as it is between two pictures.
    pub(super) fn store_replay(
        &self,
        runner: &Runner,
        rp: &mut ReplayCapture,
    ) -> anyhow::Result<()> {
        let Some(store) = rp.store.as_mut() else {
            return Ok(());
        };
        let begun = std::time::Instant::now();
        std::fs::create_dir_all(&store.dir)?;
        // what an interrupted write left
        for e in std::fs::read_dir(&store.dir)?.flatten() {
            if e.file_name().to_string_lossy().starts_with(".tmp_frame_") {
                std::fs::remove_dir_all(e.path())?;
            }
        }
        let tmp = store.dir.join(format!(".tmp_frame_{:08}", rp.frame));
        let size = runner.write_checkpoint(&tmp)?;
        let out_spikes = match rp.out_spikes.as_ref() {
            Some(f) => {
                f.sync_data()?;
                f.metadata()?.len()
            }
            None => 0,
        };
        let ui = json!({
            "schema": SCHEMA,
            "identity": store.identity,
            "frame": rp.frame,
            "index": rp.index,
            "phase": rp.phase.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
            "rng": rp.rng.get_seed(),
            "graded_events": rp.graded_events.to_bits(),
            "out_spikes": out_spikes,
            "act_s": bits(&rp.act_s),
            "act_h": layers(&rp.act_h),
            "act_o": bits(&rp.act_o),
            "cum_h": layers(&rp.cum_h),
            "cum_o": bits(&rp.cum_o),
            // the statistics only serve the choice of probes
            "v_stats": (!rp.probes_final).then(|| json!([rp.v_stats_h, rp.v_stats_o, rp.v_samples])),
            "probes_added": rp.probes_added,
            "probes_final": rp.probes_final,
            "probes": self.probes.iter().filter_map(probe_state).collect::<Vec<_>>(),
            "next_probe": self.next_probe_id,
            "raster_inputs": self.raster_inputs,
            "raster_input_step": self.last_input_activity_rendered_step,
            "raster_outputs": self.raster_outputs,
            "raster_output_step": self.last_activity_rendered_step,
        });
        write_synced(&tmp.join(UI_FILE), &serde_json::to_vec(&ui)?)?;
        publish_dir(&tmp, &store.dir.join(format!("frame_{:08}", rp.frame)))?;
        store.last = rp.frame;
        let all = stored(&store.dir);
        for (_, dir) in &all[..all.len().saturating_sub(KEEP)] {
            std::fs::remove_dir_all(dir)?;
        }
        crate::nm_log!(
            "[ui.replay] checkpoint at frame {} (picture {}): {:.2} GB JSON, {:.2} GB on disk, {:.0} s",
            rp.frame,
            rp.index,
            size.json as f64 * 1e-9,
            size.stored as f64 * 1e-9,
            begun.elapsed().as_secs_f64()
        );
        Ok(())
    }

    /// Go on from the newest checkpoint, if there is one; its network is
    /// already loaded ([`load_network`]).
    pub(super) fn resume_replay(&mut self, rp: &mut ReplayCapture) -> anyhow::Result<()> {
        let newest = rp.store.as_ref().and_then(|s| stored(&s.dir).pop());
        let (Some(store), Some((frame, dir))) = (rp.store.as_mut(), newest) else {
            // from the start; an interrupted capture may have left a log
            if let Some(f) = rp.out_spikes.as_ref() {
                f.set_len(0)?;
            }
            return Ok(());
        };
        let v: Value = serde_json::from_slice(&std::fs::read(dir.join(UI_FILE))?)?;
        ensure!(
            v["schema"] == SCHEMA && v["identity"] == store.identity,
            "{} is a checkpoint of another capture: {}",
            dir.display(),
            v["identity"]
        );
        store.last = frame;
        rp.frame = frame;
        rp.index = count(&v["index"])?;
        let phase: Vec<u64> = serde_json::from_value(v["phase"].clone())?;
        rp.phase = phase.into_iter().map(f64::from_bits).collect();
        rp.rng = fastrand::Rng::with_seed(count(&v["rng"])?);
        rp.graded_events = f64::from_bits(count(&v["graded_events"])?);
        if let Some(f) = rp.out_spikes.as_ref() {
            f.set_len(count(&v["out_spikes"])?)?;
        }
        rp.act_s = floats(&v["act_s"])?;
        rp.act_h = float_layers(&v["act_h"])?;
        rp.act_o = floats(&v["act_o"])?;
        rp.cum_h = float_layers(&v["cum_h"])?;
        rp.cum_o = floats(&v["cum_o"])?;
        if !v["v_stats"].is_null() {
            (rp.v_stats_h, rp.v_stats_o, rp.v_samples) =
                serde_json::from_value(v["v_stats"].clone())?;
        }
        rp.probes_added = v["probes_added"] == true;
        rp.probes_final = v["probes_final"] == true;
        self.probes = v["probes"]
            .as_array()
            .context("no probes")?
            .iter()
            .map(probe_from)
            .collect::<anyhow::Result<_>>()?;
        self.next_probe_id = count(&v["next_probe"])? as _;
        self.raster_inputs = serde_json::from_value(v["raster_inputs"].clone())?;
        self.last_input_activity_rendered_step =
            serde_json::from_value(v["raster_input_step"].clone())?;
        self.raster_outputs = serde_json::from_value(v["raster_outputs"].clone())?;
        self.last_activity_rendered_step = serde_json::from_value(v["raster_output_step"].clone())?;
        self.sensory_activity = rp.act_s.clone();
        self.hidden_activity = rp.act_h.clone();
        self.output_activity = rp.act_o.clone();
        crate::nm_log!(
            "[ui.replay] going on after frame {frame}, picture {}, from {}",
            rp.index,
            dir.display()
        );
        Ok(())
    }
}
