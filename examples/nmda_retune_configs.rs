// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Print the Mg2+-block NMDA ratios the load-time conversion
//! (`aarnn::nmda_retune`) gives each network file, without changing any file.
//!
//! One JSON line per file: whether it already names its NMDA gate, the legacy
//! sensitivity it was tuned with, and the NMDA ratio of the network default
//! (`<default>`) and of every cell type after conversion. A file that names
//! its gate is reported with its stored values. Used to write the converted
//! values into the repository's network configurations explicitly.
//!
//!   cargo run --release --example nmda_retune_configs -- config.json webots_world/configs/*.json

use std::collections::{BTreeMap, HashSet};

use aarnn_rust::aarnn::nmda_retune::{NMDA_GATE_FIELD, network_config_from_json_str};
use aarnn_rust::config::NetworkConfig;

fn main() {
    let mut failed = false;
    for path in std::env::args().skip(1) {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("{path}: {e}");
                failed = true;
                continue;
            }
        };
        let value: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{path}: {e}");
                failed = true;
                continue;
            }
        };
        let is_snapshot = value.get("net").is_some_and(|n| n.is_object());
        let header = if is_snapshot { &value["net"] } else { &value };
        let present: HashSet<String> = header
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        let cfg: Result<NetworkConfig, String> = if is_snapshot {
            aarnn_rust::runner::decode_snapshot_metadata_with_profile_backfill(&text)
                .map(|m| m.net)
                .map_err(|e| e.to_string())
        } else {
            network_config_from_json_str(&text).map_err(|e| e.to_string())
        };
        let cfg = match cfg {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{path}: {e}");
                failed = true;
                continue;
            }
        };
        let mut ratios = BTreeMap::new();
        ratios.insert("<default>".to_string(), cfg.aarnn_bio.nmda_ratio);
        for t in &cfg.neuron_types {
            ratios.insert(t.name.clone(), t.bio_params.nmda_ratio);
        }
        let row = serde_json::json!({
            "file": path,
            "snapshot": is_snapshot,
            "gate_field_present": present.contains(NMDA_GATE_FIELD),
            "sensitivity": cfg.aarnn_nmda_voltage_sensitivity,
            "gate": cfg.aarnn_nmda_gate_model,
            "ratios": ratios,
            "type_ratios": cfg
                .neuron_types
                .iter()
                .map(|t| (t.name.clone(), t.bio_params.nmda_ratio))
                .collect::<Vec<_>>(),
        });
        println!("{row}");
    }
    if failed {
        std::process::exit(1);
    }
}
