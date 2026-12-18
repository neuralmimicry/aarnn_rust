// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Builds the visual pathway of the NAO (primate) and the hexapod (insect)
//! at each depth tier, prints the per-stage cell counts and writes runner
//! import snapshots.
//!
//! cargo run -p aarnn-pathways --example pathway_snapshots -- \
//!   --template network.json --out target/pathways [--depth standard] [--counts-only]
use std::collections::BTreeMap;
use std::path::PathBuf;

use aarnn_pathways::framework::{self, BodySpec, PathwayDepth, PathwayKind};
use aarnn_pathways::snapshot::{self, SnapshotSpec};

fn main() -> Result<(), String> {
    let mut template: Option<PathBuf> = None;
    let mut out = PathBuf::from("target/pathways");
    let mut depths: Vec<PathwayDepth> = PathwayDepth::ALL.to_vec();
    let mut counts_only = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--template" => template = it.next().map(PathBuf::from),
            "--out" => out = it.next().map(PathBuf::from).ok_or("--out DIR")?,
            "--depth" => {
                let d = it.next().ok_or("--depth NAME")?;
                depths = vec![
                    *PathwayDepth::ALL
                        .iter()
                        .find(|x| x.name() == d)
                        .ok_or(format!("unknown depth {d}"))?,
                ];
            }
            "--counts-only" => counts_only = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let template: serde_json::Value = match &template {
        Some(p) => serde_json::from_str(&std::fs::read_to_string(p).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?,
        None => serde_json::json!({"net": {}}),
    };
    if !counts_only {
        std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    }
    for body in [BodySpec::nao_v6(), BodySpec::freenove_hexapod()] {
        for &depth in &depths {
            let mut sel = framework::select_pathways(&body, None, depth).ok_or("no pathway")?;
            sel.pathways.retain(|k| *k == PathwayKind::Vision);
            let t0 = std::time::Instant::now();
            let mut frag = framework::build(&body, &sel)?;
            let outputs = snapshot::body_outputs(&body, &mut frag);
            let build_ms = t0.elapsed().as_secs_f64() * 1e3;
            // Stage table: {modality}.{region}.{type} with eyes merged.
            let mut stages: BTreeMap<String, usize> = BTreeMap::new();
            for (k, v) in frag.stage_counts() {
                *stages.entry(k).or_default() += v;
            }
            let mut by_receptor: BTreeMap<String, usize> = BTreeMap::new();
            for s in &frag.sensors {
                let r = s
                    .spec
                    .get("receptor")
                    .and_then(|x| x.as_str())
                    .unwrap_or("?");
                *by_receptor.entry(r.to_string()).or_default() += 1;
            }
            println!(
                "## {} {:?} depth={}: sensors={} hidden={} outputs={} synapses={} build={build_ms:.0} ms",
                body.profile,
                sel.biomimicry,
                depth.name(),
                frag.sensors.len(),
                frag.cells.len(),
                outputs.len(),
                frag.synapse_count()
            );
            for (r, n) in &by_receptor {
                println!("  sensor {r:<34} {n:>6}");
            }
            for (k, n) in &stages {
                println!("  {k:<40} {n:>6}");
            }
            if counts_only {
                continue;
            }
            let mut spec = SnapshotSpec::new(&body.profile, template.clone(), outputs);
            spec.labels
                .insert("pathway_depth".into(), depth.name().into());
            let path = out.join(format!(
                "{}_vision_{}.network.json",
                body.profile,
                depth.name()
            ));
            let t1 = std::time::Instant::now();
            let (n, s, o, syn) = snapshot::write_snapshot(&frag, &spec, &path)?;
            let mb = std::fs::metadata(&path)
                .map(|m| m.len() as f64 / 1e6)
                .unwrap_or(0.0);
            println!(
                "  wrote {} ({n} hidden, {s} sensors, {o} outputs, {syn} synapses, {mb:.1} MB, {:.0} ms)",
                path.display(),
                t1.elapsed().as_secs_f64() * 1e3
            );
            // The body's optional sensor group for these receptors.
            let mount = if body.profile == "nao" {
                "HeadPitch_link"
            } else {
                "chassis"
            };
            let recs = snapshot::embodiment_sensors(&body, &frag, mount, "vision_pathway")?;
            let rp = out.join(format!(
                "{}_vision_{}.sensors.json",
                body.profile,
                depth.name()
            ));
            std::fs::write(
                &rp,
                serde_json::to_string_pretty(&recs).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            println!(
                "  wrote {} ({} legacy-photoreceptor records)",
                rp.display(),
                recs.len()
            );
        }
    }
    Ok(())
}
