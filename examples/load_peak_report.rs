// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The load peak this build's orchestrator declares for each checkpoint, to
//! a worker of each load-path capability set, beside the payload floor.
//!
//! A worker reports the load path it takes (`HeartbeatRequest.load_memory_model`,
//! the bits `LOAD_MEMORY_MODEL_*`). The orchestrator declares the peak it
//! models for that path only to a worker with every bit (`CURRENT`); any
//! other, a release before these bits included, is declared the legacy
//! path's peak, which bounds every path. The worker charges what it is
//! declared, at least the payload floor.
//!
//! One streaming pass a checkpoint (`decode_snapshot_metadata_from_path`):
//! nothing but its metadata is held, whatever its size. The pass's wall
//! time is printed, with the checkpoint's present weights (as its writer
//! recorded them, or as the pass counted them in an older checkpoint), the
//! synapse records of the morphology it stores, which path the estimate
//! takes (a stored morphology is restored as it is and charged its records;
//! without one the import builds one on the present weights) and the
//! morphology the current path charges.
//!
//! ```text
//! cargo run --release --all-features --example load_peak_report -- [--json] <checkpoint.json>...
//! ```
//!
//! `scripts/qa/load_peak_old_vs_new.sh` puts it beside what release #194
//! declared for the same checkpoints.

use aarnn_rust::runner::{
    ImportMorphology, LOAD_MEMORY_MODEL_CURRENT, LOAD_MEMORY_MODEL_DENSITY_SPARSE,
    LOAD_MEMORY_MODEL_IMPORT_SHELL, LOAD_MEMORY_MODEL_LEGACY, decode_snapshot_metadata_from_path,
    estimate_runner_memory_breakdown_for, worker_load_peak_floor, worker_load_peak_for,
};

const SETS: [(u32, &str); 4] = [
    (
        LOAD_MEMORY_MODEL_LEGACY,
        "legacy (a release before these bits)",
    ),
    (LOAD_MEMORY_MODEL_IMPORT_SHELL, "import shell"),
    (LOAD_MEMORY_MODEL_DENSITY_SPARSE, "density sparse"),
    (LOAD_MEMORY_MODEL_CURRENT, "current (both)"),
];

/// The path a worker of `set` is declared the peak of: its own with every
/// bit, else the legacy one.
fn declared_model(set: u32) -> u32 {
    if set == LOAD_MEMORY_MODEL_CURRENT {
        LOAD_MEMORY_MODEL_CURRENT
    } else {
        LOAD_MEMORY_MODEL_LEGACY
    }
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

fn main() -> anyhow::Result<()> {
    let mut json = false;
    let mut paths = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--json" => json = true,
            "-h" | "--help" => {
                eprintln!("usage: load_peak_report [--json] <checkpoint.json>...");
                return Ok(());
            }
            _ => paths.push(std::path::PathBuf::from(arg)),
        }
    }
    if paths.is_empty() {
        anyhow::bail!("usage: load_peak_report [--json] <checkpoint.json>...");
    }
    let mut failed = false;
    for path in &paths {
        let payload = match std::fs::metadata(path) {
            Ok(metadata) => metadata.len(),
            Err(error) => {
                eprintln!("{}: {error}", path.display());
                failed = true;
                continue;
            }
        };
        let started = std::time::Instant::now();
        let meta = match decode_snapshot_metadata_from_path(path) {
            Ok(meta) => meta,
            Err(error) => {
                eprintln!("{}: not a checkpoint: {error}", path.display());
                failed = true;
                continue;
            }
        };
        let pass_seconds = started.elapsed().as_secs_f64();
        let floor = worker_load_peak_floor(payload);
        let layers = meta.hidden_weight_shapes.len() + 1;
        let counts = meta.matrix_synapses(layers);
        let synapses: u64 = counts.iter().flatten().sum();
        let uncounted = counts.iter().filter(|count| count.is_none()).count();
        let counted_by = match meta.present_synapses {
            Some(_) => "recorded by its writer",
            None => "counted by the metadata pass",
        };
        let current =
            estimate_runner_memory_breakdown_for(&meta, payload, LOAD_MEMORY_MODEL_CURRENT);
        let morphology = current
            .steady
            .iter()
            .find(|(item, _)| item.starts_with("morphology"))
            .map_or(0, |&(_, bytes)| bytes);
        let stored_records = meta
            .stores_morphology
            .then_some(meta.stored_morphology_synapses);
        let path_name = match current.morphology {
            ImportMorphology::Restored { .. } => "restored",
            ImportMorphology::Built { .. } => "built",
            ImportMorphology::None => "none",
        };
        let path_text = match current.morphology {
            ImportMorphology::Restored { synapses } => {
                format!("restored as stored, charged its {synapses} records")
            }
            ImportMorphology::Built { synapses } => {
                format!("built on the present weights, {synapses} synapses")
            }
            ImportMorphology::None => {
                "none (no morphology in this build, or the realtime policy skips the build)"
                    .to_owned()
            }
        };
        let sets = SETS.map(|(set, name)| {
            let own = estimate_runner_memory_breakdown_for(&meta, payload, set).estimate();
            let declared = worker_load_peak_for(&meta, payload, declared_model(set));
            (set, name, own, declared)
        });
        if json {
            let sets = sets
                .iter()
                .map(|(set, name, own, declared)| {
                    serde_json::json!({
                        "set": set,
                        "name": name,
                        "declared_bytes": declared,
                        "own_path_modelled_peak_bytes": own.load_peak_with_text(payload),
                        "own_path_steady_bytes": own.steady,
                    })
                })
                .collect::<Vec<_>>();
            println!(
                "{}",
                serde_json::json!({
                    "checkpoint": path.display().to_string(),
                    "payload_bytes": payload,
                    "floor_bytes": floor,
                    "loads_sparse": meta.loads_sparse(),
                    "stores_morphology": meta.stores_morphology,
                    "metadata_pass_seconds": pass_seconds,
                    "present_weight_synapses": synapses,
                    "present_weights_counted_by": counted_by,
                    "matrices_without_a_count": uncounted,
                    "stored_morphology_synapses": stored_records,
                    "decoded_morphology_bytes": meta.decoded_morph_bytes,
                    "morphology_path": path_name,
                    "morphology_path_synapses": current.morphology.synapses(),
                    "current_morphology_bytes": morphology,
                    "sets": sets,
                })
            );
            continue;
        }
        println!(
            "{}: payload {:.2} GiB, floor {:.2} GiB, loads {}, {}",
            path.display(),
            gib(payload),
            gib(floor),
            if meta.loads_sparse() {
                "sparse"
            } else {
                "dense"
            },
            if meta.stores_morphology {
                "stores a morphology"
            } else {
                "no stored morphology"
            }
        );
        println!(
            "  metadata pass {pass_seconds:.1} s; present weights {synapses} ({counted_by}{}); stored morphology {}",
            match uncounted {
                0 => String::new(),
                n => format!("; {n} matrices without a count"),
            },
            match stored_records {
                Some(records) => format!(
                    "{records} synapse records ({:.2} GiB decoded)",
                    gib(meta.decoded_morph_bytes)
                ),
                None => "none".to_owned(),
            }
        );
        println!(
            "  morphology path: {path_text}; charged {:.2} GiB on the current path",
            gib(morphology)
        );
        for (set, name, own, declared) in &sets {
            println!(
                "  set {set} {name:<38} declared {:>8.2} GiB (own path: peak {:>8.2} GiB, then holds {:>8.2} GiB)",
                gib(*declared),
                gib(own.load_peak_with_text(payload)),
                gib(own.steady)
            );
        }
    }
    if failed {
        anyhow::bail!("some checkpoints could not be read");
    }
    Ok(())
}
