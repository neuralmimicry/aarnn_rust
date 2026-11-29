// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! C. elegans whole-connectome GNAT study tools (docs/connectome-explorer/celegans-gnat.md).
//!
//! Every subcommand reads and writes plain files and calls only the explorer's
//! public library (`model`, `lesion`, `tasks`). Nothing here changes how the
//! explorer executes networks.
//!
//! - `cook-connectome`: chemical synapses of the Cook et al. (2019)
//!   hermaphrodite edge list, written in the `celegans.py` format that
//!   `scripts/build_celegans_network_json.py --connectome` reads;
//! - `prepare`: the study snapshot (cold start, no morphology, chosen depth);
//! - `suite`: the open-loop functional contract;
//! - `shuffle`: degree-preserving shuffled connectomes (control b);
//! - `random`: random removal sets of N cells (control a), as an explorer
//!   intervention plan;
//! - `lower`: physically remove a cell set (networks for the closed loop);
//! - `classes`: biological reading of a removal set;
//! - `evaluate`: score networks against a reference network's trials;
//! - `gait`: crawl, gait and tap-response metrics of a closed-loop trace.
//!
//! Dataset: Cook, S. J. et al. (2019) Whole-animal connectomes of both
//! Caenorhabditis elegans sexes. Nature 571, 63-71,
//! doi:10.1038/s41586-019-1352-7, via the OpenWorm c302 edge list. No licence
//! is stated for the data: research use only, never committed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use aarnn_explorer::lesion::{self, Protection};
use aarnn_explorer::model::{self, Role, SynClass, Topology};
use aarnn_explorer::store::sha256_hex;
use aarnn_explorer::tasks::{self, SuiteVerdict, TaskSuite};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

type Res<T> = std::result::Result<T, String>;

#[derive(Parser)]
#[command(about = "C. elegans whole-connectome GNAT study tools")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Cook 2019 chemical synapses in the celegans.py format.
    CookConnectome {
        #[arg(long)]
        edgelist: PathBuf,
        /// celegans.py: its neuron functions define the 300-neuron set (+ CANL/CANR).
        #[arg(long)]
        neurons_from: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        meta: PathBuf,
    },
    /// Study snapshot: cold start, morphology off, depth set, provenance added.
    Prepare {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config_out: PathBuf,
        #[arg(long, default_value = "0")]
        depth: u32,
        /// Label of the source build recorded in the snapshot.
        #[arg(long)]
        label: String,
        /// Keep the source's hidden order (diagnostics; the explorer's
        /// analysis needs spiking cells before graded cells, D-008).
        #[arg(long)]
        keep_order: bool,
    },
    /// Open-loop functional contract (TOML) for the study network.
    Suite {
        #[arg(long)]
        network: PathBuf,
        /// `gait` report whose sensor means set the habitat background.
        #[arg(long)]
        background: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Degree-preserving shuffle of the chemical and electrical neuron-neuron wiring.
    Shuffle {
        #[arg(long)]
        network: PathBuf,
        #[arg(long)]
        seed: u64,
        /// Accepted swaps per edge.
        #[arg(long, default_value = "10")]
        swaps_per_edge: usize,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config_out: PathBuf,
    },
    /// Full network with every synaptic weight multiplied by 1 + sigma U(-1, 1)
    /// (seeded): the closed loop's sensitivity envelope (it is deterministic).
    Perturb {
        #[arg(long)]
        network: PathBuf,
        #[arg(long)]
        sigma: f64,
        #[arg(long)]
        seed: u64,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config_out: PathBuf,
    },
    /// Random removal sets of N hidden cells as an explorer intervention plan.
    Random {
        #[arg(long)]
        network: PathBuf,
        #[arg(long)]
        n: usize,
        #[arg(long, value_delimiter = ',')]
        seeds: Vec<u64>,
        /// Explorer source name the plan refers to.
        #[arg(long)]
        source: String,
        #[arg(long, default_value = "locked-validation")]
        split: String,
        /// JSON array of IDs: draw only from this pool (default: every hidden cell).
        #[arg(long)]
        pool: Option<PathBuf>,
        #[arg(long)]
        plan_out: PathBuf,
    },
    /// Physically remove hidden cells (`lesion::lower`).
    Lower {
        #[arg(long)]
        network: PathBuf,
        /// JSON array of IDs, or a candidate/plan record (removed_neurons / selection.ids).
        #[arg(long)]
        remove: PathBuf,
        /// With a plan: the intervention id to take.
        #[arg(long)]
        intervention: Option<String>,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config_out: PathBuf,
    },
    /// Biological reading of a removal set.
    Classes {
        #[arg(long)]
        network: PathBuf,
        #[arg(long)]
        remove: PathBuf,
        #[arg(long)]
        intervention: Option<String>,
    },
    /// Score networks against a reference network on one split.
    Evaluate {
        #[arg(long)]
        reference: PathBuf,
        #[arg(long)]
        suite: PathBuf,
        #[arg(long, default_value = "locked-validation")]
        split: String,
        /// Cached reference verdict (written when absent).
        #[arg(long)]
        reference_cache: PathBuf,
        #[arg(long)]
        network: Vec<PathBuf>,
        /// Explorer plan: evaluate each intervention's neuron set physically
        /// lowered from the reference network.
        #[arg(long)]
        plan: Option<PathBuf>,
        #[arg(long, default_value = "1")]
        threads: usize,
        #[arg(long)]
        out: PathBuf,
    },
    /// GNAT-ranked greedy accumulation: add hypotheses in rank order, keep a
    /// cell when the cumulative lowered network still passes the contract.
    /// Batches of `threads` prefixes are evaluated in parallel; the first
    /// failing prefix rejects its last cell, so the decisions equal the
    /// sequential greedy's.
    Greedy {
        #[arg(long)]
        reference: PathBuf,
        #[arg(long)]
        suite: PathBuf,
        #[arg(long, default_value = "development")]
        split: String,
        #[arg(long)]
        reference_cache: PathBuf,
        /// Explorer optimisation record (its `hypothesis_order`), or a JSON array of IDs.
        #[arg(long)]
        hypotheses: PathBuf,
        #[arg(long, default_value = "1")]
        threads: usize,
        #[arg(long)]
        out: PathBuf,
    },
    /// The optimiser's hypothesis order from an explorer project's finished screen.
    Hypotheses {
        #[arg(long)]
        project: PathBuf,
        /// The analysis object (participation) the optimiser ranked by.
        #[arg(long)]
        analysis: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// First difference and growth of the muscle outputs of two networks.
    Diverge {
        #[arg(long)]
        a: PathBuf,
        #[arg(long)]
        b: PathBuf,
        #[arg(long)]
        suite: PathBuf,
        #[arg(long, default_value = "crawl")]
        task: String,
        #[arg(long, default_value = "101")]
        seed: u64,
    },
    /// Neural read-out of every open-loop condition against `crawl`.
    Probe {
        #[arg(long)]
        network: PathBuf,
        #[arg(long)]
        suite: PathBuf,
        #[arg(long, default_value = "1")]
        seed: u64,
        #[arg(long, default_value = "1")]
        threads: usize,
        #[arg(long)]
        out: PathBuf,
    },
    /// Crawl, gait and tap metrics of an aarnn-mujoco trace (aarnn-mujoco-trace-v2).
    Gait {
        #[arg(long)]
        trace: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// Plate taps: first time and period (s), as in the habitat scene.
        #[arg(long, default_value = "7.5")]
        tap_first_s: f64,
        #[arg(long, default_value = "15.0")]
        tap_period_s: f64,
    },
}

fn read_json(p: &Path) -> Res<Value> {
    let b = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", p.display()))
}

fn write_json(p: &Path, v: &Value) -> Res<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(p, serde_json::to_vec(v).map_err(|e| e.to_string())?)
        .map_err(|e| format!("{}: {e}", p.display()))
}

fn file_sha(p: &Path) -> Res<String> {
    Ok(sha256_hex(
        &std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?,
    ))
}

fn topology(snap: &Value) -> Res<Topology> {
    Ok(model::from_native(&snap.to_string())
        .map_err(|e| e.to_string())?
        .0)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// cook-connectome
// ---------------------------------------------------------------------------

/// `DA01` -> `DA1` (the edge list zero-pads cord neurons; celegans.py does not).
fn norm_name(s: &str) -> String {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() >= 3 && b[b.len() - 2] == b'0' && b[b.len() - 1].is_ascii_digit() {
        let head = &s[..s.len() - 2];
        if head.bytes().all(|c| c.is_ascii_uppercase()) {
            return format!("{head}{}", &s[s.len() - 1..]);
        }
    }
    s.to_string()
}

/// Body-wall and vulval muscles of the edge list -> the body's 96 muscle
/// channels (`MDL01`..`MVR24`, `MVULVA`).
fn muscle_channel(t: &str) -> Option<String> {
    for (pre, out) in [
        ("dBWML", "MDL"),
        ("dBWMR", "MDR"),
        ("vBWML", "MVL"),
        ("vBWMR", "MVR"),
    ] {
        if let Some(n) = t.strip_prefix(pre).and_then(|n| n.parse::<u32>().ok()) {
            return Some(format!("{out}{n:02}"));
        }
    }
    if t.starts_with("vm1") || t.starts_with("vm2") {
        return Some("MVULVA".into());
    }
    None
}

/// The 26 GABAergic neurons (McIntire et al. 1993): DD1-6, VD1-13, RME
/// (D/L/R/V), AVL, DVB, RIS. Their neuromuscular synapses are inhibitory; the
/// importer's `--polarity transmitter` signs their neuron-to-neuron synapses.
fn gabaergic(n: &str) -> bool {
    let cord = |p: &str, max: u32| {
        n.strip_prefix(p)
            .and_then(|x| x.parse::<u32>().ok())
            .is_some_and(|k| (1..=max).contains(&k))
    };
    cord("DD", 6)
        || cord("VD", 13)
        || matches!(n, "RMED" | "RMEL" | "RMER" | "RMEV" | "AVL" | "DVB" | "RIS")
}

fn neuron_set(celegans_py: &Path) -> Res<Vec<String>> {
    let text = std::fs::read_to_string(celegans_py).map_err(|e| e.to_string())?;
    let mut set = BTreeSet::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("def ") else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            set.insert(name);
        }
    }
    set.insert("CANL".into());
    set.insert("CANR".into());
    if set.len() != 302 {
        return Err(format!(
            "{} neuron functions (+CAN), expected 302",
            set.len()
        ));
    }
    Ok(set.into_iter().collect())
}

fn cook_connectome(edgelist: &Path, neurons_from: &Path, out: &Path, meta: &Path) -> Res<Value> {
    let neurons = neuron_set(neurons_from)?;
    let nset: BTreeSet<&str> = neurons.iter().map(|s| s.as_str()).collect();
    let text = std::fs::read_to_string(edgelist).map_err(|e| e.to_string())?;
    let mut lines = text.lines();
    let header: Vec<String> = lines
        .next()
        .ok_or("empty edge list")?
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();
    if header != ["Source", "Target", "Weight", "Type"] {
        return Err(format!("unexpected header {header:?}"));
    }
    let mut chem: BTreeMap<(String, String), i64> = BTreeMap::new();
    let mut excluded: BTreeMap<String, i64> = BTreeMap::new();
    let mut electrical_rows = 0u64;
    for (k, line) in lines.enumerate() {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() != 4 {
            return Err(format!("line {}: {} fields", k + 2, f.len()));
        }
        let w: i64 = f[2]
            .trim()
            .parse()
            .map_err(|e| format!("line {}: weight {e}", k + 2))?;
        match f[3].trim() {
            "electrical" => {
                electrical_rows += 1;
                continue;
            }
            "chemical" => {}
            t => return Err(format!("line {}: type {t}", k + 2)),
        }
        let (src, dst) = (norm_name(f[0]), norm_name(f[1]));
        if !nset.contains(src.as_str()) {
            *excluded
                .entry(format!("non-neuron source {src}"))
                .or_insert(0) += w;
            continue;
        }
        let target = if nset.contains(dst.as_str()) {
            dst.clone()
        } else if let Some(m) = muscle_channel(&dst) {
            m
        } else {
            *excluded
                .entry(format!("non-body target {dst}"))
                .or_insert(0) += w;
            continue;
        };
        *chem.entry((src, target)).or_insert(0) += w;
    }
    let mut nn = (0usize, 0i64);
    let mut nmj = (0usize, 0i64);
    let mut autapses = 0usize;
    let mut s = String::new();
    s += "# SPDX-FileCopyrightText: masterkiga\n# SPDX-License-Identifier: MIT\n#\n";
    s += "# GENERATED by crates/aarnn-explorer/examples/celegans_gnat.rs cook-connectome.\n";
    s += "# Chemical synapses of Cook et al. (2019), Nature 571, 63-71,\n";
    s += "# doi:10.1038/s41586-019-1352-7 (adult hermaphrodite), from the OpenWorm c302\n";
    s += "# edge list herm_full_edgelist.csv. No data licence is stated: research use only.\n";
    let _ = writeln!(s, "# Edge list sha256 {}.", file_sha(edgelist)?);
    s += "# Format of celegans.py (Busbice 2014) for scripts/build_celegans_network_json.py:\n";
    s += "# one function per neuron, one line per synapse count. Body-wall muscles map to\n";
    s += "# MDL/MDR/MVL/MVR01-24, vulval muscles vm1/vm2 to MVULVA; GABAergic\n";
    s += "# neuromuscular synapses are negative (McIntire et al. 1993).\n\n";
    for n in &neurons {
        let _ = writeln!(s, "def {n}():");
        let mut any = false;
        for ((a, b), w) in chem.range((n.clone(), String::new())..) {
            if a != n {
                break;
            }
            let muscle = !nset.contains(b.as_str());
            let w = if muscle && gabaergic(n) { -*w } else { *w };
            if muscle {
                nmj.0 += 1;
                nmj.1 += w.abs();
            } else {
                nn.0 += 1;
                nn.1 += w.abs();
                if a == b {
                    autapses += 1;
                }
            }
            let _ = writeln!(s, "    postsynaptic['{b}'] += {w}");
            any = true;
        }
        if !any {
            s += "    pass\n";
        }
        s += "\n";
    }
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(out, &s).map_err(|e| e.to_string())?;
    let muscles: BTreeSet<&String> = chem
        .keys()
        .filter(|(_, b)| !nset.contains(b.as_str()))
        .map(|(_, b)| b)
        .collect();
    let max_count = chem.values().map(|w| w.abs()).max().unwrap_or(0);
    let m = json!({
        "schema": "celegans-cook2019-chemical-v1",
        "dataset": {
            "name": "Cook et al. 2019 adult hermaphrodite connectome",
            "doi": "10.1038/s41586-019-1352-7",
            "file": edgelist.display().to_string(),
            "url": "https://raw.githubusercontent.com/openworm/c302/master/c302/data/herm_full_edgelist.csv",
            "sha256": file_sha(edgelist)?,
            "licence": "none stated: research use only",
        },
        "neurons": neurons.len(),
        "neuron_set_from": neurons_from.display().to_string(),
        "neuron_to_neuron": {"pairs": nn.0, "contacts": nn.1, "autapses": autapses},
        "neuromuscular": {"pairs": nmj.0, "contacts": nmj.1, "muscle_channels": muscles.len()},
        "max_pair_count": max_count,
        "electrical_rows_ignored_here": electrical_rows,
        "excluded_contacts": excluded,
        "sign_rule": "neuromuscular synapses of the 26 GABAergic neurons negative; neuron-to-neuron signs from the importer's --polarity transmitter",
        "output": out.display().to_string(),
        "output_sha256": sha256_hex(s.as_bytes()),
    });
    write_json(meta, &m)?;
    Ok(m)
}

// ---------------------------------------------------------------------------
// prepare
// ---------------------------------------------------------------------------

/// Permute every per-hidden-cell array `[[...]]` of length `h` in the net
/// settings (as `lesion::lower` filters them).
fn permute_cell_arrays(v: &mut Value, h: usize, order: &[usize], found: &mut usize) {
    match v {
        Value::Object(map) => {
            for (_, x) in map.iter_mut() {
                permute_cell_arrays(x, h, order, found);
            }
        }
        Value::Array(a) => {
            if a.len() == 1
                && a[0].as_array().is_some_and(|inner| {
                    inner.len() == h && inner.iter().all(|x| x.is_boolean() || x.is_number())
                })
            {
                let inner = a[0].as_array().cloned().unwrap_or_default();
                a[0] = Value::Array(order.iter().map(|&i| inner[i].clone()).collect());
                *found += 1;
            }
        }
        _ => {}
    }
}

/// Reorder the hidden layer: spiking cells first, then graded cells, each in
/// source order. The explorer's recorder pushes a step's spike events before
/// its graded spike-equivalent events, and GNAT construction requires events
/// sorted by (tick, micro, neuron); with interleaved spiking and graded
/// cells (the worm's motor neurons are graded, its interneurons spike) the
/// analysis is refused. The permutation changes no identity (cells are named),
/// no synapse and no parameter; only the summation order of floating-point
/// inputs changes.
fn graded_last(snap: &mut Value) -> Res<Value> {
    let t = topology(snap)?;
    let hidden: Vec<&model::Neuron> = t
        .neurons
        .iter()
        .filter(|n| n.role == Role::Hidden)
        .collect();
    let h = hidden.len();
    let mut order: Vec<usize> = (0..h).filter(|&i| !hidden[i].graded).collect();
    order.extend((0..h).filter(|&i| hidden[i].graded));
    if order.iter().enumerate().all(|(a, &b)| a == b) {
        return Ok(json!({"permuted": false}));
    }
    for key in ["w_hh_fwd", "w_hh_bwd"] {
        if snap[key].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(format!("{key}: only single-layer snapshots are reordered"));
        }
    }
    let perm = |d: &Dense, rows: bool, cols: bool| -> Dense {
        let mut out = vec![0.0; d.rows * d.cols];
        for r in 0..d.rows {
            for c in 0..d.cols {
                let (sr, sc) = (
                    if rows { order[r] } else { r },
                    if cols { order[c] } else { c },
                );
                out[r * d.cols + c] = d.data[sr * d.cols + sc];
            }
        }
        Dense {
            rows: d.rows,
            cols: d.cols,
            data: out,
        }
    };
    for (key, rows, cols, int) in [
        ("w_in", true, false, false),
        ("p_in", true, false, true),
        ("w_hh_rec", true, true, false),
        ("p_rec", true, true, true),
        ("w_out", false, true, false),
        ("p_out", false, true, true),
        ("w_gap", true, true, false),
    ] {
        if snap.get(key).is_none_or(|v| v.is_null()) {
            continue;
        }
        let d = dense(snap, key)?;
        if d.data.is_empty() {
            continue;
        }
        if (rows && d.rows != h) || (cols && d.cols != h) {
            return Err(format!(
                "{key}: {}x{} does not match {h} hidden cells",
                d.rows, d.cols
            ));
        }
        let p = perm(&d, rows, cols);
        put_dense(snap, key, &p, int);
    }
    if let Some(layer) = snap["topo"]["layers"]
        .get_mut(0)
        .and_then(|l| l.as_array_mut())
    {
        if layer.len() != h {
            return Err("topo.layers[0] length differs from the hidden layer".into());
        }
        let old = layer.clone();
        *layer = order.iter().map(|&i| old[i].clone()).collect();
    }
    let names = snap["connectome_labels"]["hidden_nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if names.len() == h {
        snap["connectome_labels"]["hidden_nodes"] =
            Value::Array(order.iter().map(|&i| names[i].clone()).collect());
    }
    let mut arrays = 0;
    permute_cell_arrays(&mut snap["net"], h, &order, &mut arrays);
    // Check: every synapse keeps its identity and weight.
    let t2 = topology(snap)?;
    // Gap junctions are listed once per pair in dense order, so their ID's
    // endpoint order follows the dense order; compare unordered pairs.
    let key = |t: &Topology| -> BTreeMap<String, f64> {
        t.synapses
            .iter()
            .map(|s| {
                let (a, b) = (
                    &t.neurons[s.pre as usize].id,
                    &t.neurons[s.post as usize].id,
                );
                let id = if s.class == SynClass::Electrical {
                    format!("{}={}:gap", a.min(b), a.max(b))
                } else {
                    s.id.clone()
                };
                (id, s.weight)
            })
            .collect()
    };
    if key(&t) != key(&t2) {
        return Err("reordering changed the synapse set (bug)".into());
    }
    Ok(
        json!({"permuted": true, "spiking": order.iter().filter(|&&i| !hidden[i].graded).count(), "graded": order.iter().filter(|&&i| hidden[i].graded).count(), "net_cell_arrays": arrays}),
    )
}

fn prepare(
    input: &Path,
    out: &Path,
    config_out: &Path,
    depth: u32,
    label: &str,
    keep_order: bool,
) -> Res<Value> {
    let mut snap = read_json(input)?;
    let src_sha = file_sha(input)?;
    let obj = snap.as_object_mut().ok_or("snapshot is not an object")?;
    let mut dropped = Vec::new();
    for k in ["runtime_state", "procedural_reconstruction"] {
        if obj.get(k).is_some_and(|v| !v.is_null()) {
            dropped.push(k);
        }
        obj.remove(k);
    }
    let net = obj
        .get_mut("net")
        .and_then(|n| n.as_object_mut())
        .ok_or("snapshot has no net")?;
    let set = [
        ("aarnn_layer_depth", json!(depth)),
        ("use_morphology", json!(false)),
        ("use_aarnn_delays", json!(false)),
        ("morpho_growth_enabled", json!(false)),
        ("growth_enabled", json!(false)),
        ("aarnn_plasticity_enabled", json!(false)),
        // Random "initial synaptic energy" kicks (10 mV/ms with probability
        // randomness x dt per cell and step) are drawn in dense-index order,
        // so lowering any cell would re-deal every later cell's kicks
        // (D-009). The designed circuits also run with 0.
        ("aarnn_synaptic_energy_randomness", json!(0.0)),
    ];
    for (k, v) in &set {
        net.insert(k.to_string(), v.clone());
    }
    let reorder = if keep_order {
        json!({"permuted": false, "reason": "--keep-order"})
    } else {
        graded_last(&mut snap)?
    };
    let obj = snap.as_object_mut().ok_or("snapshot is not an object")?;
    let net_copy = obj["net"].clone();
    let labels = obj
        .get_mut("connectome_labels")
        .and_then(|n| n.as_object_mut())
        .ok_or("snapshot has no connectome_labels")?;
    labels.insert(
        "celegans_gnat_study".into(),
        json!({
            "schema": "celegans-gnat-study-v1",
            "label": label,
            "source": input.display().to_string(),
            "source_sha256": src_sha,
            "dropped": dropped,
            "set": set.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<BTreeMap<_, _>>(),
            "hidden_order": reorder,
            "reason": "lowering (lesion::lower) drops runtime_state, so a morphology network would regrow its routes and release draws on every candidate; without morphology every candidate differs from the source only by the removed cells (D-001)",
        }),
    );
    write_json(out, &snap)?;
    write_json(config_out, &net_copy)?;
    let t = topology(&snap)?;
    Ok(
        json!({"out": out.display().to_string(), "sha256": file_sha(out)?, "config": config_out.display().to_string(), "topology": t.summary()}),
    )
}

// ---------------------------------------------------------------------------
// suite
// ---------------------------------------------------------------------------

/// Fictive forward crawl on the 24 bend channels: a head-to-tail travelling
/// wave b(x, t) = A sin(2 pi (f t - x / lambda)) sampled every `STEP_MS` at the
/// 12 bend regions; the dorsal channel reads max(b, 0), the ventral max(-b, 0).
const WAVE_HZ: f64 = 0.5;
const WAVE_LAMBDA_L: f64 = 0.65;
const WAVE_AMPLITUDE: f64 = 0.6;
const STEP_MS: u32 = 100;
const DURATION_MS: u32 = 1000;
const ONSET_MS: u32 = 300;

fn suite(network: &Path, background: &Path, out: &Path) -> Res<Value> {
    let snap = read_json(network)?;
    let labels = &snap["connectome_labels"];
    let sensory = strings(&labels["sensory_nodes"]);
    let outputs = strings(&labels["output_nodes"]);
    if sensory.len() != 48 || outputs.len() != 96 {
        return Err(format!(
            "expected 48 sensory channels and 96 muscles, got {} and {}",
            sensory.len(),
            outputs.len()
        ));
    }
    let bg = read_json(background)?;
    let means = bg["sensor_means"]
        .as_object()
        .ok_or("background has no sensor_means")?;
    let find = |tag: &str| -> Res<String> {
        sensory
            .iter()
            .find(|s| s.contains(tag))
            .cloned()
            .ok_or(format!("no sensory channel *{tag}*"))
    };
    // Tonic habitat background: exteroceptive channels at the full network's
    // closed-loop means (rounded to 0.05). Touch, taste, odour and light stay
    // 0 so that each stimulus condition adds one modality.
    let tonic_tags = [
        "vibration_accel.x",
        "vibration_accel.y",
        "vibration_accel.z",
        "vibration_gyro.x",
        "vibration_gyro.y",
        "vibration_gyro.z",
        "heat_left",
        "heat_right",
        "flow_front",
        "flow_rear",
        "far_front_left",
        "far_front_right",
        "far_rear",
    ];
    let mut background_levels = Vec::new();
    for tag in tonic_tags {
        let ch = find(tag)?;
        let m = means
            .iter()
            .find(|(k, _)| k.contains(tag))
            .and_then(|(_, v)| v.as_f64())
            .ok_or(format!("background has no {tag}"))?;
        let v = ((m / 0.05).round() * 0.05).clamp(0.0, 1.0);
        if v > 0.0 {
            background_levels.push((ch, v));
        }
    }
    let mut wave = Vec::new();
    for k in 1..=12u32 {
        let x = (k as f64 - 0.5) / 12.0;
        let dorsal = find(&format!("bend_dorsal{k:02}"))?;
        let ventral = find(&format!("bend_ventral{k:02}"))?;
        let mut t = 0;
        while t < DURATION_MS {
            let tm = (t as f64 + STEP_MS as f64 / 2.0) / 1000.0;
            let b = WAVE_AMPLITUDE
                * (2.0 * std::f64::consts::PI * (WAVE_HZ * tm - x / WAVE_LAMBDA_L)).sin();
            let (ch, v) = if b >= 0.0 {
                (&dorsal, b)
            } else {
                (&ventral, -b)
            };
            let v = (v * 100.0).round() / 100.0;
            if v > 0.0 {
                wave.push((ch.clone(), t, t + STEP_MS, v));
            }
            t += STEP_MS;
        }
    }
    let stim = |tags: &[&str], end: u32, v: f64| -> Res<Vec<(String, u32, u32, f64)>> {
        tags.iter()
            .map(|t| Ok((find(t)?, ONSET_MS, end, v)))
            .collect()
    };
    let conditions: Vec<(&str, &str, Vec<(String, u32, u32, f64)>)> = vec![
        (
            "crawl",
            "fictive forward crawl in the habitat background",
            vec![],
        ),
        (
            "touch_anterior",
            "anterior (nose/head) touch: ALM, AVM, ASH, FLP, OLQ, IL1",
            stim(&["touch_front"], ONSET_MS + 200, 0.8)?,
        ),
        (
            "touch_posterior",
            "posterior touch: PLM, PVD, PVM, PHC",
            stim(&["touch_rear"], ONSET_MS + 200, 0.8)?,
        ),
        (
            "tap",
            "plate tap: touch receptor neurons through the accelerometer",
            stim(
                &[
                    "vibration_accel.x",
                    "vibration_accel.y",
                    "vibration_accel.z",
                ],
                ONSET_MS + 20,
                1.0,
            )?,
        ),
        (
            "odour_left",
            "odour on the left: AWA, AWC (left)",
            stim(&["chem_left"], DURATION_MS, 0.6)?,
        ),
        (
            "odour_right",
            "odour on the right: AWA, AWC (right)",
            stim(&["chem_right"], DURATION_MS, 0.6)?,
        ),
        (
            "salt",
            "soluble attractant at the nose: ASE, ADF, ASG, ASI",
            stim(&["taste_front_center"], DURATION_MS, 0.5)?,
        ),
    ];
    let mut s = String::new();
    s += "# SPDX-FileCopyrightText: masterkiga\n# SPDX-License-Identifier: MIT\n#\n";
    s += "# Licensed under the MIT License. See LICENSE in the project root.\n#\n";
    s += "# GENERATED by crates/aarnn-explorer/examples/celegans_gnat.rs suite.\n";
    s += "# Open-loop functional contract of the C. elegans whole-connectome network\n";
    s += "# (Cook et al. 2019 wiring; docs/connectome-explorer/celegans-gnat.md). Every\n";
    s += "# condition runs a fictive forward crawl (a head-to-tail bend wave, 0.5 Hz,\n";
    s += "# 0.65 body lengths, amplitude 0.6, on the 24 proprioceptive channels) in a\n";
    s += "# tonic habitat background (the full network's closed-loop sensor means), then\n";
    s += "# adds one stimulus at 300 ms (windows 300-600 and 600-1000 ms). In each condition\n";
    s += "# the window mean of every one of the 96 muscle outputs must stay within 10 %\n";
    s += "# (+ 0.02) of the full network: the output-equivalence rule of the designed fly\n";
    s += "# (drosophila_open_loop.toml).\n";
    s += "# A simulated-body contract scored against the full network, not the animal.\n";
    let _ = writeln!(
        s,
        "# Background from {} (sha256 {}).",
        background.display(),
        &file_sha(background)?[..16]
    );
    let _ = writeln!(
        s,
        "# Network IO from {} (sha256 {}).",
        network.display(),
        &file_sha(network)?[..16]
    );
    s += "schema_version = 1\nname = \"celegans-open-loop-v1\"\n\n[splits]\ndevelopment = [1, 2]\nlocked_validation = [101, 102, 103]\n";
    let mut n_criteria = 0;
    for (id, what, extra) in &conditions {
        let _ = write!(
            s,
            "\n# {what}\n[[task]]\nid = \"{id}\"\nfamily = \"discrimination\"\nduration_ms = {DURATION_MS}\njitter_ms = 4\nbackground_p = 0.002\nstimulus = [\n"
        );
        for (ch, v) in &background_levels {
            let _ = writeln!(
                s,
                "  {{ channel = \"{ch}\", start_ms = 0, end_ms = {DURATION_MS}, value = {v:.2} }},"
            );
        }
        for (ch, a, b, v) in &wave {
            let _ = writeln!(
                s,
                "  {{ channel = \"{ch}\", start_ms = {a}, end_ms = {b}, value = {v:.2} }},"
            );
        }
        for (ch, a, b, v) in extra {
            let _ = writeln!(
                s,
                "  {{ channel = \"{ch}\", start_ms = {a}, end_ms = {b}, value = {v:.2}, jitter = true }},"
            );
        }
        s += "]\nmeasure = [\n";
        let windows: Vec<(&str, u32, u32)> = if extra.is_empty() {
            vec![("w", 200, DURATION_MS)]
        } else {
            vec![
                ("e", ONSET_MS, ONSET_MS + 300),
                ("l", ONSET_MS + 300, DURATION_MS),
            ]
        };
        for (w, a, b) in &windows {
            for o in &outputs {
                let _ = writeln!(
                    s,
                    "  {{ name = \"{w}_{o}\", output = \"{o}\", start_ms = {a}, end_ms = {b}, stat = \"mean\" }},"
                );
            }
        }
        s += "]\ncriterion = [\n";
        for (w, _, _) in &windows {
            for o in &outputs {
                let _ = writeln!(
                    s,
                    "  {{ measure = \"{w}_{o}\", op = \"within-reference\", amount = 0.1, value = 0.02 }},"
                );
                n_criteria += 1;
            }
        }
        s += "]\n";
    }
    TaskSuite::parse(&s).map_err(|e| e.to_string())?;
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(out, &s).map_err(|e| e.to_string())?;
    Ok(json!({
        "suite": out.display().to_string(), "tasks": conditions.len(), "criteria": n_criteria,
        "background": background_levels.iter().map(|(c, v)| (c.clone(), *v)).collect::<BTreeMap<_, _>>(),
        "wave_segments": wave.len(), "sha256": sha256_hex(s.as_bytes()),
    }))
}

// ---------------------------------------------------------------------------
// shuffle
// ---------------------------------------------------------------------------

struct Dense {
    rows: usize,
    cols: usize,
    data: Vec<f64>,
}

fn dense(v: &Value, key: &str) -> Res<Dense> {
    let (rows, cols, data) = model::mat(v, key).map_err(|e| e.to_string())?;
    Ok(Dense { rows, cols, data })
}

fn put_dense(v: &mut Value, key: &str, d: &Dense, integer: bool) {
    let data: Vec<Value> = d
        .data
        .iter()
        .map(|&x| {
            if integer {
                Value::from(x.round() as u32)
            } else {
                serde_json::Number::from_f64(x)
                    .map(Value::Number)
                    .unwrap_or(Value::from(0.0))
            }
        })
        .collect();
    let m = json!({"rows": d.rows, "cols": d.cols, "data": data});
    if v[key].is_array() {
        v[key] = Value::Array(vec![m]);
    } else {
        v[key] = m;
    }
}

fn degrees(edges: &[(usize, usize)], n: usize) -> (Vec<usize>, Vec<usize>) {
    let (mut o, mut i) = (vec![0; n], vec![0; n]);
    for &(a, b) in edges {
        o[a] += 1;
        i[b] += 1;
    }
    (o, i)
}

/// Directed double-edge swaps (a->b, c->d) -> (a->d, c->b): every neuron
/// keeps its in- and out-degree; each edge keeps its presynaptic weight
/// (so Dale's sign rule and each cell's output weights are preserved). No
/// duplicate edge is created, and autapses stay in place (none is created or
/// removed).
fn swap_directed(
    edges: &mut [(usize, usize, f64, f64)],
    target: usize,
    rng: &mut fastrand::Rng,
) -> (usize, usize) {
    let mut set: BTreeSet<(usize, usize)> = edges.iter().map(|e| (e.0, e.1)).collect();
    let (mut accepted, mut tried) = (0, 0);
    let limit = target * 50;
    while accepted < target && tried < limit {
        tried += 1;
        let (i, j) = (rng.usize(..edges.len()), rng.usize(..edges.len()));
        if i == j {
            continue;
        }
        let (a, b) = (edges[i].0, edges[i].1);
        let (c, d) = (edges[j].0, edges[j].1);
        if a == b
            || c == d
            || a == d
            || c == b
            || b == d
            || set.contains(&(a, d))
            || set.contains(&(c, b))
        {
            continue;
        }
        set.remove(&(a, b));
        set.remove(&(c, d));
        set.insert((a, d));
        set.insert((c, b));
        edges[i].1 = d;
        edges[j].1 = b;
        accepted += 1;
    }
    (accepted, tried)
}

/// Undirected double-edge swaps {a,b},{c,d} -> {a,d},{c,b} (random
/// orientation): every cell keeps its gap-junction degree; each junction keeps
/// its conductance.
fn swap_undirected(
    edges: &mut [(usize, usize, f64)],
    target: usize,
    rng: &mut fastrand::Rng,
) -> (usize, usize) {
    let key = |a: usize, b: usize| (a.min(b), a.max(b));
    let mut set: BTreeSet<(usize, usize)> = edges.iter().map(|e| key(e.0, e.1)).collect();
    let (mut accepted, mut tried) = (0, 0);
    let limit = target * 50;
    while accepted < target && tried < limit {
        tried += 1;
        let (i, j) = (rng.usize(..edges.len()), rng.usize(..edges.len()));
        if i == j {
            continue;
        }
        let (a, b) = (edges[i].0, edges[i].1);
        let (c, d) = if rng.bool() {
            (edges[j].0, edges[j].1)
        } else {
            (edges[j].1, edges[j].0)
        };
        if a == d || c == b || set.contains(&key(a, d)) || set.contains(&key(c, b)) {
            continue;
        }
        set.remove(&key(a, b));
        set.remove(&key(c, d));
        set.insert(key(a, d));
        set.insert(key(c, b));
        edges[i] = (a, d, edges[i].2);
        edges[j] = (c, b, edges[j].2);
        accepted += 1;
    }
    (accepted, tried)
}

fn shuffle(
    network: &Path,
    seed: u64,
    per_edge: usize,
    out: &Path,
    config_out: &Path,
) -> Res<Value> {
    let mut snap = read_json(network)?;
    let w = dense(&snap, "w_hh_rec")?;
    let p = dense(&snap, "p_rec")?;
    let g = dense(&snap, "w_gap")?;
    let h = w.rows;
    if w.cols != h || g.rows != h || g.cols != h {
        return Err("expected square hidden matrices".into());
    }
    let mut rng = fastrand::Rng::with_seed(seed);
    // Chemical: row = post, column = pre.
    let mut chem: Vec<(usize, usize, f64, f64)> = Vec::new();
    for post in 0..h {
        for pre in 0..h {
            let x = w.data[post * h + pre];
            if x != 0.0 {
                let pc = p.data.get(post * h + pre).copied().unwrap_or(0.0);
                chem.push((pre, post, x, pc));
            }
        }
    }
    let before = degrees(&chem.iter().map(|e| (e.0, e.1)).collect::<Vec<_>>(), h);
    let autapses_before = chem.iter().filter(|e| e.0 == e.1).count();
    let target_c = per_edge * chem.len();
    let (acc_c, tried_c) = swap_directed(&mut chem, target_c, &mut rng);
    let after = degrees(&chem.iter().map(|e| (e.0, e.1)).collect::<Vec<_>>(), h);
    if before != after {
        return Err("chemical degree sequence changed (bug)".into());
    }
    let mut gap: Vec<(usize, usize, f64)> = Vec::new();
    for a in 0..h {
        for b in (a + 1)..h {
            let x = g.data[a * h + b];
            if x != 0.0 {
                gap.push((a, b, x));
            }
        }
    }
    let gdeg = |e: &[(usize, usize, f64)]| {
        let mut d = vec![0usize; h];
        for &(a, b, _) in e {
            d[a] += 1;
            d[b] += 1;
        }
        d
    };
    let gbefore = gdeg(&gap);
    let target_g = per_edge * gap.len();
    let (acc_g, tried_g) = swap_undirected(&mut gap, target_g, &mut rng);
    if gdeg(&gap) != gbefore {
        return Err("electrical degree sequence changed (bug)".into());
    }
    let mut w2 = Dense {
        rows: h,
        cols: h,
        data: vec![0.0; h * h],
    };
    let mut p2 = Dense {
        rows: h,
        cols: h,
        data: vec![0.0; h * h],
    };
    for &(pre, post, x, pc) in &chem {
        w2.data[post * h + pre] = x;
        p2.data[post * h + pre] = pc;
    }
    let mut g2 = Dense {
        rows: h,
        cols: h,
        data: vec![0.0; h * h],
    };
    for &(a, b, x) in &gap {
        g2.data[a * h + b] = x;
        g2.data[b * h + a] = x;
    }
    let kept_c = {
        let orig: BTreeSet<(usize, usize)> = (0..h)
            .flat_map(|post| (0..h).map(move |pre| (pre, post)))
            .filter(|&(pre, post)| w.data[post * h + pre] != 0.0)
            .collect();
        chem.iter().filter(|e| orig.contains(&(e.0, e.1))).count()
    };
    let kept_g = gap.iter().filter(|e| g.data[e.0 * h + e.1] != 0.0).count();
    put_dense(&mut snap, "w_hh_rec", &w2, false);
    if p.rows == h {
        put_dense(&mut snap, "p_rec", &p2, true);
    }
    put_dense(&mut snap, "w_gap", &g2, false);
    let rec = json!({
        "schema": "celegans-gnat-shuffle-v1",
        "source": network.display().to_string(), "source_sha256": file_sha(network)?, "seed": seed,
        "rule": "directed double-edge swaps of hidden->hidden chemical synapses (in/out degree kept, weight kept with the presynaptic cell) and undirected swaps of gap junctions (degree kept, conductance kept); sensory and neuromuscular projections unchanged",
        "chemical": {"edges": chem.len(), "swaps": acc_c, "attempts": tried_c, "edges_in_original_place": kept_c, "autapses_before": autapses_before, "autapses_after": chem.iter().filter(|e| e.0 == e.1).count()},
        "electrical": {"pairs": gap.len(), "swaps": acc_g, "attempts": tried_g, "pairs_in_original_place": kept_g},
    });
    snap["connectome_labels"]["celegans_gnat_shuffle"] = rec.clone();
    write_json(out, &snap)?;
    write_json(config_out, &snap["net"])?;
    Ok(json!({"out": out.display().to_string(), "sha256": file_sha(out)?, "shuffle": rec}))
}

fn perturb(network: &Path, sigma: f64, seed: u64, out: &Path, config_out: &Path) -> Res<Value> {
    if !(0.0..0.5).contains(&sigma) {
        return Err("sigma must be in [0, 0.5)".into());
    }
    let mut snap = read_json(network)?;
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut changed = 0usize;
    for key in ["w_in", "w_hh_rec", "w_out", "w_gap"] {
        let mut d = dense(&snap, key)?;
        let sym = key == "w_gap";
        for r in 0..d.rows {
            for c in 0..d.cols {
                if sym && c < r {
                    continue;
                }
                let k = r * d.cols + c;
                if d.data[k] != 0.0 {
                    let f = 1.0 + sigma * (2.0 * rng.f64() - 1.0);
                    d.data[k] *= f;
                    if sym {
                        d.data[c * d.cols + r] = d.data[k];
                    }
                    changed += 1;
                }
            }
        }
        put_dense(&mut snap, key, &d, false);
    }
    snap["connectome_labels"]["celegans_gnat_perturb"] = json!({"source_sha256": file_sha(network)?, "sigma": sigma, "seed": seed, "synapses": changed});
    write_json(out, &snap)?;
    write_json(config_out, &snap["net"])?;
    Ok(json!({"out": out.display().to_string(), "sha256": file_sha(out)?, "synapses": changed}))
}

// ---------------------------------------------------------------------------
// random / lower / classes
// ---------------------------------------------------------------------------

fn hidden_ids(t: &Topology) -> Vec<String> {
    t.neurons
        .iter()
        .filter(|n| n.role == Role::Hidden)
        .map(|n| n.id.clone())
        .collect()
}

fn random(
    network: &Path,
    n: usize,
    seeds: &[u64],
    source: &str,
    split: &str,
    pool: Option<&Path>,
    plan_out: &Path,
) -> Res<Value> {
    let snap = read_json(network)?;
    let t = topology(&snap)?;
    let all = hidden_ids(&t);
    let pop: Vec<String> = match pool {
        Some(p) => {
            let ids = strings(&read_json(p)?);
            for id in &ids {
                if !all.contains(id) {
                    return Err(format!("pool: unknown hidden cell {id}"));
                }
            }
            ids
        }
        None => all,
    };
    if n == 0 || n > pop.len() {
        return Err(format!("n = {n} with a population of {}", pop.len()));
    }
    let mut ivs = Vec::new();
    for &seed in seeds {
        let mut rng = fastrand::Rng::with_seed(seed);
        let mut idx: Vec<usize> = (0..pop.len()).collect();
        rng.shuffle(&mut idx);
        let mut pick: Vec<String> = idx[..n].iter().map(|&i| pop[i].clone()).collect();
        pick.sort();
        ivs.push(json!({"id": format!("random-{n}-s{seed}"), "selection": {"kind": "neurons", "ids": pick}, "action": {"kind": "neuron-ablation"}}));
    }
    let plan = json!({
        "schema": "aarnn-explorer-plan-v1", "source": source, "split": split,
        "note": format!("control (a): {n} hidden cells drawn uniformly without replacement from a population of {} (fastrand seeded per intervention); generated by celegans_gnat random", pop.len()),
        "interventions": ivs,
    });
    write_json(plan_out, &plan)?;
    Ok(
        json!({"plan": plan_out.display().to_string(), "interventions": seeds.len(), "population": pop.len()}),
    )
}

/// IDs from a JSON array, a candidate record (`removed_neurons`) or a plan
/// (`interventions[id].selection.ids`).
fn removal_ids(path: &Path, intervention: Option<&str>) -> Res<Vec<String>> {
    let v = read_json(path)?;
    if v.is_array() {
        return Ok(strings(&v));
    }
    if let Some(ids) = v.get("removed_neurons") {
        return Ok(strings(ids));
    }
    if let Some(ivs) = v["interventions"].as_array() {
        let want = intervention.ok_or("a plan needs --intervention")?;
        let iv = ivs
            .iter()
            .find(|i| i["id"].as_str() == Some(want))
            .ok_or(format!("no intervention {want}"))?;
        return Ok(strings(&iv["selection"]["ids"]));
    }
    Err(format!(
        "{}: expected an ID array, a candidate or a plan",
        path.display()
    ))
}

fn lower_cmd(
    network: &Path,
    remove: &Path,
    intervention: Option<&str>,
    out: &Path,
    config_out: &Path,
) -> Res<Value> {
    let snap = read_json(network)?;
    let t = topology(&snap)?;
    let ids = removal_ids(remove, intervention)?;
    let prot = Protection {
        protect_io: true,
        ..Default::default()
    };
    let (low, map) = lesion::lower(&t, &snap, &ids, &[], &prot).map_err(|e| e.to_string())?;
    write_json(out, &low)?;
    write_json(config_out, &low["net"])?;
    let (c0, c1) = (lesion::cost(&snap), lesion::cost(&low));
    Ok(json!({
        "out": out.display().to_string(), "sha256": file_sha(out)?, "removed": ids.len(),
        "retired_synapses": map.retired_synapses.len(), "hidden": [c0.hidden, c1.hidden], "synapses": [c0.synapses, c1.synapses],
    }))
}

fn classes(network: &Path, remove: &Path, intervention: Option<&str>) -> Res<Value> {
    let snap = read_json(network)?;
    let t = topology(&snap)?;
    let ids: BTreeSet<String> = removal_ids(remove, intervention)?.into_iter().collect();
    let anat = snap["connectome_labels"]["neuron_anatomy"]
        .as_object()
        .ok_or("no neuron_anatomy labels")?;
    let field = |id: &str, k: &str| -> String {
        anat.get(id)
            .and_then(|a| a[k].as_str())
            .unwrap_or("")
            .to_string()
    };
    let hidden = hidden_ids(&t);
    // Partners: pre/post sets per cell, chemical and electrical.
    let mut partners: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for s in &t.synapses {
        let (a, b) = (&t.neurons[s.pre as usize], &t.neurons[s.post as usize]);
        let tag = if s.class == SynClass::Electrical {
            "g"
        } else {
            "c"
        };
        partners
            .entry(a.id.as_str())
            .or_default()
            .insert(format!("{tag}>{}", b.id));
        partners
            .entry(b.id.as_str())
            .or_default()
            .insert(format!("{tag}<{}", a.id));
    }
    let jaccard = |x: &str, y: &str| -> f64 {
        let e = BTreeSet::new();
        let (a, b) = (partners.get(x).unwrap_or(&e), partners.get(y).unwrap_or(&e));
        let u = a.union(b).count();
        if u == 0 {
            0.0
        } else {
            a.intersection(b).count() as f64 / u as f64
        }
    };
    let mut by_class: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in &hidden {
        by_class
            .entry(field(id, "class"))
            .or_default()
            .push(id.clone());
    }
    let mut rows = Vec::new();
    for id in &ids {
        let class = field(id, "class");
        let side = field(id, "side");
        let dv = field(id, "dorsoventral");
        let members = by_class.get(&class).cloned().unwrap_or_default();
        let partner = members.iter().find(|m| {
            *m != id
                && matches!(
                    (side.as_str(), field(m, "side").as_str()),
                    ("left", "right") | ("right", "left")
                )
                && field(m, "dorsoventral") == dv
        });
        let synapses = partners.get(id.as_str()).map(|p| p.len()).unwrap_or(0);
        rows.push(json!({
            "id": id, "class": class, "type": field(id, "type_name"), "ganglion": field(id, "ganglion"),
            "side": side, "dorsoventral": dv, "soma_ap": anat.get(id).and_then(|a| a["soma_ap"].as_f64()),
            "class_members": members.len(),
            "class_members_removed": members.iter().filter(|m| ids.contains(*m)).count(),
            "lr_partner": partner, "lr_partner_retained": partner.map(|p| !ids.contains(p)),
            "lr_partner_wiring_jaccard": partner.map(|p| jaccard(id, p)),
            "synapses": synapses,
        }));
    }
    let class_full_removed: Vec<&String> = by_class
        .iter()
        .filter(|(_, m)| !m.is_empty() && m.iter().all(|x| ids.contains(x)))
        .map(|(c, _)| c)
        .collect();
    let mut types: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>, usize)> = BTreeMap::new();
    for id in &hidden {
        let e = types.entry(field(id, "type_name")).or_default();
        e.0.insert(field(id, "class"));
        if ids.contains(id) {
            e.1.insert(field(id, "class"));
            e.2 += 1;
        }
    }
    let per_type: Vec<Value> = types
        .iter()
        .filter(|(_, v)| v.2 > 0)
        .map(|(k, v)| json!({"type": k, "classes": v.0.len(), "classes_touched": v.1, "cells_removed": v.2}))
        .collect();
    let with_partner = rows.iter().filter(|r| !r["lr_partner"].is_null()).count();
    let partner_kept = rows
        .iter()
        .filter(|r| r["lr_partner_retained"].as_bool() == Some(true))
        .count();
    let mut modality: BTreeMap<String, usize> = BTreeMap::new();
    for r in &rows {
        let m = r["type"]
            .as_str()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        *modality.entry(m).or_insert(0) += 1;
    }
    let mut population_modality: BTreeMap<String, usize> = BTreeMap::new();
    for id in &hidden {
        let m = field(id, "type_name")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        *population_modality.entry(m).or_insert(0) += 1;
    }
    Ok(json!({
        "removed": ids.len(), "cells": rows,
        "summary": {
            "with_left_right_partner": with_partner, "partner_retained": partner_kept,
            "classes_removed_entirely": class_full_removed, "per_type": per_type,
            "modality_removed": modality, "modality_population": population_modality,
        }
    }))
}

// ---------------------------------------------------------------------------
// evaluate
// ---------------------------------------------------------------------------

/// Distance of a candidate trial from the reference trial per criterion,
/// in units of the criterion's own tolerance: <= 1 passes.
fn contract_distance(suite: &TaskSuite, cand: &SuiteVerdict, refv: &SuiteVerdict) -> Value {
    let mut all = Vec::new();
    let mut per_task = BTreeMap::new();
    for task in &suite.tasks {
        let (Some(c), Some(r)) = (
            cand.tasks.iter().find(|t| t.task == task.id),
            refv.tasks.iter().find(|t| t.task == task.id),
        ) else {
            continue;
        };
        let mut d_task = Vec::new();
        for (seed, cm) in &c.trial_measures {
            let Some(rm) = r.trial_measures.get(seed) else {
                continue;
            };
            for cr in &task.criteria {
                if cr.op != "within-reference" {
                    continue;
                }
                let (x, y) = (cm[&cr.measure], rm[&cr.measure]);
                let tol = cr.amount * y.abs() + cr.value.unwrap_or(0.0);
                d_task.push(if tol > 0.0 { (x - y).abs() / tol } else { 0.0 });
            }
        }
        let n = d_task.len().max(1) as f64;
        per_task.insert(
            task.id.clone(),
            json!({"max": d_task.iter().cloned().fold(0.0, f64::max), "mean": d_task.iter().sum::<f64>() / n,
                   "fraction_over_1": d_task.iter().filter(|&&d| d > 1.0).count() as f64 / n,
                   "passed": c.passed, "successes": c.successes, "trials": c.trials}),
        );
        all.extend(d_task);
    }
    let n = all.len().max(1) as f64;
    all.sort_by(|a, b| a.total_cmp(b));
    json!({
        "max": all.last().copied().unwrap_or(0.0), "mean": all.iter().sum::<f64>() / n,
        "median": all.get(all.len() / 2).copied().unwrap_or(0.0),
        "fraction_over_1": all.iter().filter(|&&d| d > 1.0).count() as f64 / n,
        "criteria_trials": all.len(), "per_task": per_task,
    })
}

/// The reference network's verdict on a split, cached by (suite, network, split).
fn reference_verdict(
    reference: &Path,
    suite_path: &Path,
    split: &str,
    cache: &Path,
) -> Res<(TaskSuite, SuiteVerdict, String, String)> {
    let suite = TaskSuite::parse(&std::fs::read_to_string(suite_path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let suite_sha = file_sha(suite_path)?;
    let ref_sha = file_sha(reference)?;
    let refv: SuiteVerdict = match read_json(cache) {
        Ok(v)
            if v["suite_sha256"].as_str() == Some(suite_sha.as_str())
                && v["reference_sha256"].as_str() == Some(ref_sha.as_str())
                && v["split"].as_str() == Some(split) =>
        {
            serde_json::from_value(v["verdict"].clone()).map_err(|e| e.to_string())?
        }
        _ => {
            let snap = read_json(reference)?;
            let v = tasks::evaluate(&snap, &suite, split, "frozen", None, &[])
                .map_err(|e| e.to_string())?;
            write_json(
                cache,
                &json!({"suite_sha256": suite_sha, "reference_sha256": ref_sha, "split": split, "verdict": v}),
            )?;
            v
        }
    };
    Ok((suite, refv, suite_sha, ref_sha))
}

/// Run `f` over `items` on `threads` scoped threads; results keep item order.
fn par_map<T: Sync, R: Send>(items: &[T], threads: usize, f: &(dyn Fn(&T) -> R + Sync)) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out: Vec<std::sync::Mutex<Option<R>>> =
        items.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|sc| {
        for _ in 0..threads.max(1).min(items.len().max(1)) {
            sc.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if i >= items.len() {
                        break;
                    }
                    let r = f(&items[i]);
                    *out[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
                }
            });
        }
    });
    out.into_iter()
        .map(|m| {
            m.into_inner()
                .unwrap_or_else(|e| e.into_inner())
                .expect("every item evaluated")
        })
        .collect()
}

/// Evaluate one snapshot against the reference measures.
fn score(
    snap: &Value,
    suite: &TaskSuite,
    split: &str,
    refv: &SuiteVerdict,
    rm: &BTreeMap<String, BTreeMap<String, f64>>,
) -> Res<Value> {
    let started = std::time::Instant::now();
    let v =
        tasks::evaluate(snap, suite, split, "frozen", Some(rm), &[]).map_err(|e| e.to_string())?;
    let cost = lesion::cost(snap);
    Ok(json!({
        "passed": v.passed, "quiescent": v.quiescent,
        "failed_tasks": v.tasks.iter().filter(|t| !t.passed).map(|t| t.task.clone()).collect::<Vec<_>>(),
        "distance": contract_distance(suite, &v, refv), "hidden": cost.hidden, "synapses": cost.synapses,
        "wall_s": started.elapsed().as_secs_f64(),
    }))
}

fn lowered(t: &Topology, snap: &Value, ids: &[String]) -> Res<Value> {
    if ids.is_empty() {
        return Ok(snap.clone());
    }
    let prot = Protection {
        protect_io: true,
        ..Default::default()
    };
    Ok(lesion::lower(t, snap, ids, &[], &prot)
        .map_err(|e| e.to_string())?
        .0)
}

#[allow(clippy::too_many_arguments)]
fn evaluate(
    reference: &Path,
    suite_path: &Path,
    split: &str,
    cache: &Path,
    networks: &[PathBuf],
    plan: Option<&Path>,
    threads: usize,
    out: &Path,
) -> Res<Value> {
    let (suite, refv, suite_sha, ref_sha) = reference_verdict(reference, suite_path, split, cache)?;
    let rm = tasks::reference_measures(&refv);
    let mut jobs: Vec<(String, Option<PathBuf>, Vec<String>)> = networks
        .iter()
        .map(|n| (n.display().to_string(), Some(n.clone()), Vec::new()))
        .collect();
    if let Some(p) = plan {
        let pv = read_json(p)?;
        for iv in pv["interventions"]
            .as_array()
            .ok_or("plan has no interventions")?
        {
            jobs.push((
                iv["id"].as_str().unwrap_or("").to_string(),
                None,
                strings(&iv["selection"]["ids"]),
            ));
        }
    }
    let ref_snap = read_json(reference)?;
    let ref_topo = topology(&ref_snap)?;
    let rows = par_map(&jobs, threads, &|(label, path, ids)| -> Value {
        let r = (|| -> Res<Value> {
            let snap = match path {
                Some(p) => read_json(p)?,
                None => lowered(&ref_topo, &ref_snap, ids)?,
            };
            let mut row = score(&snap, &suite, split, &refv, &rm)?;
            row["label"] = json!(label);
            row["removed"] = json!(ids);
            if let Some(p) = path {
                row["sha256"] = json!(file_sha(p)?);
            }
            Ok(row)
        })();
        r.unwrap_or_else(|e| json!({"label": label, "error": e}))
    });
    let rec = json!({
        "schema": "celegans-gnat-evaluate-v1", "reference": reference.display().to_string(), "reference_sha256": ref_sha,
        "reference_passed": refv.passed, "suite": suite_path.display().to_string(), "suite_sha256": suite_sha, "split": split,
        "plan": plan.map(|p| p.display().to_string()), "rows": rows,
    });
    write_json(out, &rec)?;
    Ok(rec)
}

#[allow(clippy::too_many_arguments)]
fn greedy(
    reference: &Path,
    suite_path: &Path,
    split: &str,
    cache: &Path,
    hypotheses: &Path,
    threads: usize,
    out: &Path,
) -> Res<Value> {
    let (suite, refv, suite_sha, ref_sha) = reference_verdict(reference, suite_path, split, cache)?;
    if !refv.passed {
        return Err("the reference fails its own contract".into());
    }
    let rm = tasks::reference_measures(&refv);
    let hv = read_json(hypotheses)?;
    let order: Vec<String> = if hv.is_array() {
        strings(&hv)
    } else {
        strings(&hv["hypothesis_order"])
    };
    if order.is_empty() {
        return Err("no hypotheses".into());
    }
    let snap = read_json(reference)?;
    let t = topology(&snap)?;
    let mut kept: Vec<String> = Vec::new();
    let mut rejected: Vec<String> = Vec::new();
    let mut log = Vec::new();
    let mut i = 0usize;
    let mut evaluations = 0usize;
    let started = std::time::Instant::now();
    while i < order.len() {
        let batch: Vec<String> = order[i..(i + threads.max(1)).min(order.len())].to_vec();
        let prefixes: Vec<Vec<String>> = (1..=batch.len())
            .map(|k| {
                let mut v = kept.clone();
                v.extend(batch[..k].iter().cloned());
                v.sort();
                v
            })
            .collect();
        let results = par_map(&prefixes, threads, &|ids| -> Res<Value> {
            score(&lowered(&t, &snap, ids)?, &suite, split, &refv, &rm)
        });
        evaluations += results.len();
        let mut accepted = batch.len();
        for (k, r) in results.iter().enumerate() {
            let r = r.as_ref().map_err(|e| e.clone())?;
            let passed = r["passed"].as_bool() == Some(true);
            log.push(json!({"added": batch[k], "removed_total": kept.len() + k + 1, "passed": passed,
                            "failed_tasks": r["failed_tasks"], "distance_max": r["distance"]["max"]}));
            if !passed {
                accepted = k;
                break;
            }
        }
        kept.extend(batch[..accepted].iter().cloned());
        if accepted < batch.len() {
            rejected.push(batch[accepted].clone());
            i += accepted + 1;
        } else {
            i += batch.len();
        }
        eprintln!(
            "greedy: {} of {} hypotheses decided, {} kept, {} rejected, {:.0} s",
            i,
            order.len(),
            kept.len(),
            rejected.len(),
            started.elapsed().as_secs_f64()
        );
    }
    kept.sort();
    let final_snap = lowered(&t, &snap, &kept)?;
    let final_score = score(&final_snap, &suite, split, &refv, &rm)?;
    let (c0, c1) = (lesion::cost(&snap), lesion::cost(&final_snap));
    let rec = json!({
        "schema": "celegans-gnat-greedy-v1", "reference": reference.display().to_string(), "reference_sha256": ref_sha,
        "suite": suite_path.display().to_string(), "suite_sha256": suite_sha, "split": split,
        "hypotheses": hypotheses.display().to_string(), "hypotheses_count": order.len(),
        "rule": "hypotheses in the explorer's rank order (individually dispensable cells, fewest GNAT events first); a cell is kept removed when the cumulative physically lowered network passes every task on the split",
        "removed_neurons": kept, "rejected": rejected, "evaluations": evaluations,
        "final": final_score, "hidden": [c0.hidden, c1.hidden], "synapses": [c0.synapses, c1.synapses],
        "state_bytes": [c0.state_bytes, c1.state_bytes], "wall_s": started.elapsed().as_secs_f64(), "log": log,
    });
    write_json(out, &rec)?;
    Ok(
        json!({"out": out.display().to_string(), "removed": rec["removed_neurons"].as_array().map(|a| a.len()), "rejected": rejected.len(), "evaluations": evaluations, "final_passed": rec["final"]["passed"]}),
    )
}

// ---------------------------------------------------------------------------
// hypotheses (from an explorer project's single-ablation screen)
// ---------------------------------------------------------------------------

/// The explorer optimiser's hypothesis order, recomputed from its finished
/// screen jobs (`runs/*/job.json` with a `screen-<id>` intervention): a cell is
/// a hypothesis when its single ablation fails no task; hypotheses are ordered
/// by (1000 x failed required tasks + events in GNATs, id) as in
/// `optimise::optimise`, so the fewest GNAT events come first.
fn hypotheses(project: &Path, analysis: &Path, out: &Path) -> Res<Value> {
    let a = read_json(analysis)?;
    let participation: BTreeMap<String, u64> = a["participation"]
        .as_array()
        .ok_or("analysis has no participation")?
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap_or("").to_string(),
                p["events_in_gnats"].as_u64().unwrap_or(0),
            )
        })
        .collect();
    let mut screened: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let runs = project.join("runs");
    for e in std::fs::read_dir(&runs).map_err(|e| format!("{}: {e}", runs.display()))? {
        let dir = e.map_err(|e| e.to_string())?.path();
        let (Ok(job), Ok(res)) = (
            read_json(&dir.join("job.json")),
            read_json(&dir.join("result.json")),
        ) else {
            continue;
        };
        let ivs = job["interventions"].as_array().cloned().unwrap_or_default();
        if ivs.len() != 1 || !job["lower_neurons"].as_array().is_none_or(|l| l.is_empty()) {
            continue;
        }
        let Some(id) = ivs[0]["id"]
            .as_str()
            .and_then(|s| s.strip_prefix("screen-"))
        else {
            continue;
        };
        if res["status"].as_str() != Some("succeeded") && res["output"]["verdict"].is_null() {
            return Err(format!("{}: screen job without a verdict", dir.display()));
        }
        let failed: Vec<String> = res["output"]["verdict"]["tasks"]
            .as_array()
            .map(|ts| {
                ts.iter()
                    .filter(|t| {
                        t["required"].as_bool() != Some(false)
                            && t["passed"].as_bool() != Some(true)
                    })
                    .filter_map(|t| t["task"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        screened.insert(id.to_string(), failed);
    }
    let mut importance: Vec<(u64, String, Vec<String>)> = screened
        .iter()
        .map(|(id, f)| {
            (
                1000 * f.len() as u64 + participation.get(id).copied().unwrap_or(0),
                id.clone(),
                f.clone(),
            )
        })
        .collect();
    importance.sort();
    let order: Vec<String> = importance
        .iter()
        .filter(|x| x.2.is_empty())
        .map(|x| x.1.clone())
        .collect();
    let essential: BTreeMap<String, Vec<String>> = importance
        .iter()
        .filter(|x| !x.2.is_empty())
        .map(|x| (x.1.clone(), x.2.clone()))
        .collect();
    let rec = json!({
        "schema": "celegans-gnat-hypotheses-v1", "project": project.display().to_string(),
        "analysis": analysis.display().to_string(), "screened": screened.len(),
        "hypothesis_order": order, "individually_essential": essential,
        "participation": order.iter().map(|id| participation.get(id).copied().unwrap_or(0)).collect::<Vec<_>>(),
    });
    write_json(out, &rec)?;
    Ok(
        json!({"screened": screened.len(), "hypotheses": order.len(), "individually_essential": essential.len()}),
    )
}

// ---------------------------------------------------------------------------
// diverge
// ---------------------------------------------------------------------------

/// Frame-by-frame muscle output of two networks on one task and seed: the
/// first frame at which they differ and the largest difference per 50 ms
/// (separates systematic differences, present from the first frames, from
/// the growth of floating-point-level differences).
fn diverge(a: &Path, b: &Path, suite_path: &Path, task: &str, seed: u64) -> Res<Value> {
    let suite = TaskSuite::parse(&std::fs::read_to_string(suite_path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let t = suite
        .tasks
        .iter()
        .find(|x| x.id == task)
        .ok_or(format!("no task {task}"))?;
    let (sa, sb) = (read_json(a)?, read_json(b)?);
    let runs = par_map(&[sa, sb], 2, &|s| -> Res<Vec<Vec<f32>>> {
        Ok(tasks::run_trial(s, t, seed, "frozen", None, false, false)
            .map_err(|e| e.to_string())?
            .1
            .output_series)
    });
    let (oa, ob) = (runs[0].clone()?, runs[1].clone()?);
    let mut first = None;
    let mut bins = Vec::new();
    for (f, (ra, rb)) in oa.iter().zip(&ob).enumerate() {
        let d = ra
            .iter()
            .zip(rb)
            .map(|(x, y)| (x - y).abs() as f64)
            .fold(0.0, f64::max);
        if first.is_none() && d > 0.0 {
            first = Some((f * 2, d));
        }
        if f % 25 == 0 {
            bins.push(0.0f64);
        }
        let last = bins.len() - 1;
        bins[last] = bins[last].max(d);
    }
    Ok(json!({
        "task": task, "seed": seed, "first_difference": first.map(|(ms, d)| json!({"ms": ms, "max_abs": d})),
        "max_abs_per_50ms": bins,
    }))
}

// ---------------------------------------------------------------------------
// probe
// ---------------------------------------------------------------------------

/// Classes whose activity reads out the touch, tap and chemosensory responses
/// (command interneurons, head motor neurons, cord motor neurons, receptors).
const PROBE_CLASSES: &[&str] = &[
    "ALM", "AVM", "PLM", "PVD", "ASH", "AWA", "AWC", "ASE", "AVD", "AVA", "AVE", "AVB", "PVC",
    "RIM", "AIB", "AIY", "AIZ", "RIA", "RIB", "SMB", "SMD", "RMD", "DA", "VA", "DB", "VB", "AS",
    "DD", "VD",
];

/// Open-loop neural read-out of every condition against the `crawl`
/// condition with the same seed (identical background, wave and noise, no
/// stimulus): per-class event rates (spikes, or graded spike-equivalents) and
/// muscle deltas, before and after the stimulus onset.
fn probe(network: &Path, suite_path: &Path, seed: u64, threads: usize, out: &Path) -> Res<Value> {
    let suite = TaskSuite::parse(&std::fs::read_to_string(suite_path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let snap = read_json(network)?;
    let labels = &snap["connectome_labels"];
    let sensory = strings(&labels["sensory_nodes"]).len();
    let hidden = strings(&labels["hidden_nodes"]);
    let outputs = strings(&labels["output_nodes"]);
    let anat = labels["neuron_anatomy"].as_object().ok_or("no anatomy")?;
    let class_of: Vec<String> = hidden
        .iter()
        .map(|n| {
            anat.get(n)
                .and_then(|a| a["class"].as_str())
                .unwrap_or("")
                .to_string()
        })
        .collect();
    let runs = par_map(&suite.tasks, threads, &|task| -> Res<(
        String,
        tasks::TrialResult,
        aarnn_explorer::exec::RunOutput,
    )> {
        let (tr, out) = tasks::run_trial(&snap, task, seed, "frozen", None, true, true)
            .map_err(|e| e.to_string())?;
        Ok((task.id.clone(), tr, out))
    });
    let mut by_task = BTreeMap::new();
    for r in runs {
        let (id, _, o) = r?;
        by_task.insert(id, o);
    }
    let null = by_task.get("crawl").ok_or("suite has no crawl condition")?;
    let onset = ONSET_MS as u64;
    let windows = [
        ("pre", 100u64, onset),
        ("early", onset, onset + 300),
        ("late", onset + 300, DURATION_MS as u64),
    ];
    let rates = |o: &aarnn_explorer::exec::RunOutput| -> BTreeMap<String, BTreeMap<String, f64>> {
        let mut count: BTreeMap<(String, &str), f64> = BTreeMap::new();
        for e in &o.events {
            let j = e.neuron as usize;
            if j < sensory || j >= sensory + hidden.len() {
                continue;
            }
            let c = &class_of[j - sensory];
            if !PROBE_CLASSES.contains(&c.as_str()) {
                continue;
            }
            for (w, a, b) in windows {
                if e.tick >= a && e.tick < b {
                    *count.entry((c.clone(), w)).or_insert(0.0) += 1.0;
                }
            }
        }
        let mut members: BTreeMap<&str, f64> = BTreeMap::new();
        for c in &class_of {
            *members.entry(c.as_str()).or_insert(0.0) += 1.0;
        }
        let mut res: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
        for c in PROBE_CLASSES {
            let m = members.get(c).copied().unwrap_or(0.0).max(1.0);
            let e = res.entry(c.to_string()).or_default();
            for (w, a, b) in windows {
                let n = count.get(&(c.to_string(), w)).copied().unwrap_or(0.0);
                e.insert(w.to_string(), n / m / ((b - a) as f64 / 1000.0));
            }
        }
        res
    };
    let null_rates = rates(null);
    let mut rows = BTreeMap::new();
    for (id, o) in &by_task {
        let r = rates(o);
        let mut delta = BTreeMap::new();
        for (c, ws) in &r {
            let mut d = BTreeMap::new();
            for (w, v) in ws {
                d.insert(w.clone(), v - null_rates[c][w]);
            }
            delta.insert(c.clone(), d);
        }
        // Muscle deltas: largest |delta| of a 50 ms bin mean after onset, and
        // the head (rows 01-06) dorsal-minus-ventral balance per window.
        let frames = |a: u64, b: u64| (a as usize / 2)..(b as usize / 2).min(o.output_series.len());
        let mut max_bin = (0.0f64, String::new(), 0u64);
        let mut t0 = onset;
        while t0 + 50 <= DURATION_MS as u64 {
            for (k, name) in outputs.iter().enumerate() {
                let m = |s: &Vec<Vec<f32>>| {
                    let r = frames(t0, t0 + 50);
                    let n = r.len().max(1) as f64;
                    s[r].iter().map(|row| row[k] as f64).sum::<f64>() / n
                };
                let d = m(&o.output_series) - m(&null.output_series);
                if d.abs() > max_bin.0.abs() {
                    max_bin = (d, name.clone(), t0);
                }
            }
            t0 += 50;
        }
        let head_dv = |s: &Vec<Vec<f32>>, a: u64, b: u64| -> f64 {
            let r = frames(a, b);
            let n = r.len().max(1) as f64;
            let mut acc = 0.0;
            for row in &s[r] {
                for (k, name) in outputs.iter().enumerate() {
                    let rown: u32 = name[3..].parse().unwrap_or(99);
                    if rown <= 6 {
                        acc += if name.starts_with("MD") {
                            row[k] as f64
                        } else {
                            -(row[k] as f64)
                        };
                    }
                }
            }
            acc / n / 24.0
        };
        let mut dv = BTreeMap::new();
        for (w, a, b) in windows {
            dv.insert(w, json!({"condition": head_dv(&o.output_series, a, b), "crawl": head_dv(&null.output_series, a, b)}));
        }
        rows.insert(
            id.clone(),
            json!({"class_rate_hz": r, "class_rate_delta_hz": delta, "muscle_max_bin_delta": {"delta": max_bin.0, "muscle": max_bin.1, "bin_start_ms": max_bin.2}, "head_dorsal_minus_ventral": dv}),
        );
    }
    let rec = json!({"schema": "celegans-gnat-probe-v1", "network": network.display().to_string(), "network_sha256": file_sha(network)?,
                     "suite_sha256": file_sha(suite_path)?, "seed": seed, "onset_ms": onset, "conditions": rows});
    write_json(out, &rec)?;
    Ok(json!({"out": out.display().to_string()}))
}

// ---------------------------------------------------------------------------
// gait
// ---------------------------------------------------------------------------

const BODY_LENGTH_M: f64 = 0.34;

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        f64::NAN
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn corr(a: &[f64], b: &[f64]) -> Option<f64> {
    let (ma, mb) = (mean(a), mean(b));
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        sab += (x - ma) * (y - mb);
        saa += (x - ma) * (x - ma);
        sbb += (y - mb) * (y - mb);
    }
    (saa > 1e-12 && sbb > 1e-12).then(|| sab / (saa * sbb).sqrt())
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// Wave metrics as `scripts/qa/celegans_depth_study.py::phase_wave`: analytic
/// signal of each centred hinge angle (DFT Hilbert transform), phase gradient
/// along the body per sample.
fn phase_wave(q: &[Vec<f64>], dt: f64) -> Value {
    let n = q.len();
    let m = q.first().map(|r| r.len()).unwrap_or(0);
    if n < 32 || m < 2 {
        return json!({});
    }
    let col_mean: Vec<f64> = (0..m)
        .map(|j| q.iter().map(|r| r[j]).sum::<f64>() / n as f64)
        .collect();
    let tw = 2.0 * std::f64::consts::PI / n as f64;
    let (cos, sin): (Vec<f64>, Vec<f64>) = (0..n)
        .map(|k| ((tw * k as f64).cos(), (tw * k as f64).sin()))
        .unzip();
    let mut analytic = vec![vec![(0.0f64, 0.0f64); m]; n];
    let mut power = vec![0.0f64; n / 2 + 1];
    for j in 0..m {
        let x: Vec<f64> = q.iter().map(|r| r[j] - col_mean[j]).collect();
        // Forward DFT.
        let mut spec = vec![(0.0f64, 0.0f64); n];
        for (k, s) in spec.iter_mut().enumerate() {
            let (mut re, mut im) = (0.0, 0.0);
            for (t, &xt) in x.iter().enumerate() {
                let idx = (k * t) % n;
                re += xt * cos[idx];
                im -= xt * sin[idx];
            }
            *s = (re, im);
        }
        for (k, p) in power.iter_mut().enumerate() {
            *p += (spec[k].0 * spec[k].0 + spec[k].1 * spec[k].1).sqrt();
        }
        // Hilbert multiplier, then inverse DFT.
        for (k, s) in spec.iter_mut().enumerate() {
            let h = if k == 0 || (n % 2 == 0 && k == n / 2) {
                1.0
            } else if k < n.div_ceil(2) {
                2.0
            } else {
                0.0
            };
            s.0 *= h;
            s.1 *= h;
        }
        for (t, row) in analytic.iter_mut().enumerate() {
            let (mut re, mut im) = (0.0, 0.0);
            for (k, s) in spec.iter().enumerate() {
                let idx = (k * t) % n;
                re += s.0 * cos[idx] - s.1 * sin[idx];
                im += s.0 * sin[idx] + s.1 * cos[idx];
            }
            row[j] = (re / n as f64, im / n as f64);
        }
    }
    // Hinge j (tail -> head, spine_02..24) sits at (23.5 - (j + 1)) / 24 from the head.
    let ap: Vec<f64> = (0..m).map(|j| (23.5 - (j + 1) as f64) / 24.0).collect();
    let mut slopes = Vec::with_capacity(n);
    let mut amp = 0.0;
    for row in &analytic {
        let mut ph: Vec<f64> = row.iter().map(|(re, im)| im.atan2(*re)).collect();
        for j in 1..m {
            while ph[j] - ph[j - 1] > std::f64::consts::PI {
                ph[j] -= 2.0 * std::f64::consts::PI;
            }
            while ph[j] - ph[j - 1] < -std::f64::consts::PI {
                ph[j] += 2.0 * std::f64::consts::PI;
            }
        }
        let (ma, mp) = (mean(&ap), mean(&ph));
        let (mut sxy, mut sxx) = (0.0, 0.0);
        for (x, y) in ap.iter().zip(&ph) {
            sxy += (x - ma) * (y - mp);
            sxx += (x - ma) * (x - ma);
        }
        slopes.push(sxy / sxx);
        amp += row
            .iter()
            .map(|(re, im)| (re * re + im * im).sqrt())
            .sum::<f64>();
    }
    let freqs: Vec<f64> = (0..power.len())
        .map(|k| k as f64 / (n as f64 * dt))
        .collect();
    let f = freqs
        .iter()
        .zip(&power)
        .filter(|(f, _)| **f > 0.05 && **f < 5.0)
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(f, _)| *f);
    json!({
        "undulation_hz": f,
        "wavelength_body_lengths": median(slopes.iter().map(|s| 2.0 * std::f64::consts::PI / s.abs().max(1e-6)).collect()),
        "forward_wave_fraction": slopes.iter().filter(|s| **s < 0.0).count() as f64 / n as f64,
        "curvature_amplitude_kL": 24.0 * amp / (n * m) as f64,
    })
}

fn gait(trace: &Path, out: &Path, tap_first: f64, tap_period: f64) -> Res<Value> {
    let text = std::fs::read_to_string(trace).map_err(|e| format!("{}: {e}", trace.display()))?;
    let mut lines = text.lines();
    let header: Value =
        serde_json::from_str(lines.next().ok_or("empty trace")?).map_err(|e| e.to_string())?;
    let mut ids: Vec<(String, usize)> = header["segment_body_ids"]
        .as_array()
        .ok_or("no segment_body_ids")?
        .iter()
        .map(|p| {
            (
                p[0].as_str().unwrap_or("").to_string(),
                p[1].as_u64().unwrap_or(0) as usize,
            )
        })
        .collect();
    ids.sort();
    if ids.len() != 24 {
        return Err("C. elegans trace requires 24 named segments".into());
    }
    let names = strings(&header["sensor_names"]);
    let (mut t, mut cen, mut axis, mut q, mut act) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut sensor_sum = vec![0.0f64; names.len()];
    let mut sensor_n = 0usize;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let r: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let xyz = r["body_xyz"].as_array().ok_or("record without body_xyz")?;
        let pt = |i: usize| -> (f64, f64) {
            let p = &xyz[ids[i].1 - 1];
            (p[0].as_f64().unwrap_or(0.0), p[1].as_f64().unwrap_or(0.0))
        };
        let (mut cx, mut cy) = (0.0, 0.0);
        for i in 0..24 {
            let (x, y) = pt(i);
            cx += x / 24.0;
            cy += y / 24.0;
        }
        let (hx, hy) = pt(23);
        let (tx, ty) = pt(0);
        let norm = ((hx - tx).powi(2) + (hy - ty).powi(2)).sqrt().max(1e-9);
        t.push(r["time_s"].as_f64().unwrap_or(0.0));
        cen.push((cx, cy));
        axis.push(((hx - tx) / norm, (hy - ty) / norm));
        q.push(
            r["joint_q"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| x.as_f64().unwrap_or(0.0))
                        .collect::<Vec<f64>>()
                })
                .unwrap_or_default(),
        );
        if let Some(a) = r["muscle_activation"].as_array() {
            act.push(
                a.iter()
                    .map(|x| x.as_f64().unwrap_or(0.0))
                    .collect::<Vec<f64>>(),
            );
        }
        if let Some(s) = r["sensors"].as_array().filter(|s| s.len() == names.len()) {
            for (k, x) in s.iter().enumerate() {
                sensor_sum[k] += x.as_f64().unwrap_or(0.0);
            }
            sensor_n += 1;
        }
    }
    let n = t.len();
    if n < 50 {
        return Err(format!("{n} records: too short"));
    }
    let dt = median(t.windows(2).map(|w| w[1] - w[0]).collect());
    let duration = t[n - 1] - t[0];
    let net = ((cen[n - 1].0 - cen[0].0).powi(2) + (cen[n - 1].1 - cen[0].1).powi(2)).sqrt()
        / BODY_LENGTH_M;
    let mut path = 0.0;
    for w in cen.windows(2) {
        path += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
    }
    // Axial velocity (L/s, positive = head first), 0.5 s moving average as in
    // the depth study.
    let mut v = vec![0.0f64; n];
    for i in 0..n {
        let (a, b) = (i.saturating_sub(1), (i + 1).min(n - 1));
        let dtt = (t[b] - t[a]).max(1e-9);
        let (vx, vy) = ((cen[b].0 - cen[a].0) / dtt, (cen[b].1 - cen[a].1) / dtt);
        v[i] = (vx * axis[i].0 + vy * axis[i].1) / BODY_LENGTH_M;
    }
    let k = ((0.5 / dt) as usize).max(1);
    let proj: Vec<f64> = (0..n)
        .map(|i| {
            let lo = i.saturating_sub(k / 2);
            let hi = (lo + k).min(n);
            v[lo..hi].iter().sum::<f64>() / k as f64
        })
        .collect();
    let (mut state, mut rev) = (0i32, 0usize);
    for &x in &proj {
        let s = if x > 0.02 {
            1
        } else if x < -0.02 {
            -1
        } else {
            0
        };
        if s != 0 && s != state {
            if state != 0 {
                rev += 1;
            }
            state = s;
        }
    }
    let mut taps = Vec::new();
    let mut tt = tap_first;
    while tt + 3.0 <= t[n - 1] {
        let sel = |a: f64, b: f64| -> Vec<f64> {
            (0..n)
                .filter(|&i| t[i] >= a && t[i] < b)
                .map(|i| proj[i])
                .collect()
        };
        let pre = sel(tt - 2.0, tt);
        let post = sel(tt + 0.1, tt + 2.1);
        let resp = sel(tt, tt + 3.0);
        let min_post = resp.iter().cloned().fold(f64::INFINITY, f64::min);
        let latency = (0..n)
            .find(|&i| t[i] >= tt && t[i] < tt + 3.0 && proj[i] < -0.02)
            .map(|i| t[i] - tt);
        taps.push(json!({
            "t_s": tt, "pre_axial_L_s": mean(&pre), "post_axial_L_s": mean(&post), "delta_L_s": mean(&post) - mean(&pre),
            "min_axial_L_s": min_post, "reversal": latency.is_some(), "reversal_latency_s": latency,
            "direction_change": mean(&pre).abs() > 0.01 && mean(&post).abs() > 0.01 && mean(&pre).signum() != mean(&post).signum(),
        }));
        tt += tap_period;
    }
    let mut dv = Vec::new();
    let mut act_mean = 0.0;
    if !act.is_empty() && act[0].len() == 96 {
        for row in 0..24 {
            let d: Vec<f64> = act
                .iter()
                .map(|a| 0.5 * (a[row * 4] + a[row * 4 + 1]))
                .collect();
            let vv: Vec<f64> = act
                .iter()
                .map(|a| 0.5 * (a[row * 4 + 2] + a[row * 4 + 3]))
                .collect();
            if let Some(c) = corr(&d, &vv) {
                dv.push(c);
            }
        }
        act_mean = act.iter().flatten().sum::<f64>() / (act.len() * 96) as f64;
    }
    let wave = phase_wave(&q, dt);
    let sensor_means: BTreeMap<String, f64> = names
        .iter()
        .zip(&sensor_sum)
        .map(|(k, s)| (k.clone(), s / sensor_n.max(1) as f64))
        .collect();
    let reversed = taps
        .iter()
        .filter(|x| x["reversal"].as_bool() == Some(true))
        .count();
    // Baseline: the same backward-excursion test in 3 s windows away from
    // the taps (start every 0.5 s, not overlapping tap - 0.5 .. tap + 3.5 s).
    let near_tap = |a: f64| {
        let mut k = tap_first;
        while k <= t[n - 1] {
            if a + 3.0 > k - 0.5 && a < k + 3.5 {
                return true;
            }
            k += tap_period;
        }
        false
    };
    let (mut windows, mut excursions) = (0usize, 0usize);
    let mut a = t[0] + 2.0;
    while a + 3.0 <= t[n - 1] {
        if !near_tap(a) {
            windows += 1;
            if (0..n).any(|i| t[i] >= a && t[i] < a + 3.0 && proj[i] < -0.02) {
                excursions += 1;
            }
        }
        a += 0.5;
    }
    let rec = json!({
        "schema": "celegans-gnat-gait-v1", "trace": trace.display().to_string(), "trace_sha256": file_sha(trace)?,
        "records": n, "sample_dt_s": dt, "duration_s": duration,
        "net_move_L": net, "path_L": path / BODY_LENGTH_M, "speed_L_s": net / duration.max(1e-9),
        "mean_axial_L_s": mean(&v), "forward_time_fraction": proj.iter().filter(|&&x| x > 0.02).count() as f64 / n as f64,
        "backward_time_fraction": proj.iter().filter(|&&x| x < -0.02).count() as f64 / n as f64,
        "reversals_per_min": rev as f64 / (duration / 60.0).max(1e-9),
        "dv_muscle_correlation": if dv.is_empty() { Value::Null } else { json!(mean(&dv)) },
        "mean_muscle_activation": act_mean, "wave": wave,
        "taps": taps, "taps_reversed": reversed,
        "spontaneous_backward_excursion_3s": {"windows": windows, "with_excursion": excursions, "probability": excursions as f64 / windows.max(1) as f64},
        "sensor_means": sensor_means,
    });
    write_json(out, &rec)?;
    Ok(rec)
}

fn main() {
    let cli = Cli::parse();
    let r = match cli.cmd {
        Cmd::CookConnectome {
            edgelist,
            neurons_from,
            out,
            meta,
        } => cook_connectome(&edgelist, &neurons_from, &out, &meta),
        Cmd::Prepare {
            input,
            out,
            config_out,
            depth,
            label,
            keep_order,
        } => prepare(&input, &out, &config_out, depth, &label, keep_order),
        Cmd::Suite {
            network,
            background,
            out,
        } => suite(&network, &background, &out),
        Cmd::Shuffle {
            network,
            seed,
            swaps_per_edge,
            out,
            config_out,
        } => shuffle(&network, seed, swaps_per_edge, &out, &config_out),
        Cmd::Perturb {
            network,
            sigma,
            seed,
            out,
            config_out,
        } => perturb(&network, sigma, seed, &out, &config_out),
        Cmd::Random {
            network,
            n,
            seeds,
            source,
            split,
            pool,
            plan_out,
        } => random(
            &network,
            n,
            &seeds,
            &source,
            &split,
            pool.as_deref(),
            &plan_out,
        ),
        Cmd::Lower {
            network,
            remove,
            intervention,
            out,
            config_out,
        } => lower_cmd(
            &network,
            &remove,
            intervention.as_deref(),
            &out,
            &config_out,
        ),
        Cmd::Classes {
            network,
            remove,
            intervention,
        } => classes(&network, &remove, intervention.as_deref()),
        Cmd::Evaluate {
            reference,
            suite,
            split,
            reference_cache,
            network,
            plan,
            threads,
            out,
        } => evaluate(
            &reference,
            &suite,
            &split,
            &reference_cache,
            &network,
            plan.as_deref(),
            threads,
            &out,
        ),
        Cmd::Greedy {
            reference,
            suite,
            split,
            reference_cache,
            hypotheses,
            threads,
            out,
        } => greedy(
            &reference,
            &suite,
            &split,
            &reference_cache,
            &hypotheses,
            threads,
            &out,
        ),
        Cmd::Hypotheses {
            project,
            analysis,
            out,
        } => hypotheses(&project, &analysis, &out),
        Cmd::Diverge {
            a,
            b,
            suite,
            task,
            seed,
        } => diverge(&a, &b, &suite, &task, seed),
        Cmd::Probe {
            network,
            suite,
            seed,
            threads,
            out,
        } => probe(&network, &suite, seed, threads, &out),
        Cmd::Gait {
            trace,
            out,
            tap_first_s,
            tap_period_s,
        } => gait(&trace, &out, tap_first_s, tap_period_s),
    };
    match r {
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
        Err(e) => {
            eprintln!("celegans_gnat: {e}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_muscles_normalise() {
        assert_eq!(norm_name(" DA01 "), "DA1");
        assert_eq!(norm_name("VD13"), "VD13");
        assert_eq!(norm_name("AS10"), "AS10");
        assert_eq!(norm_name("I1L"), "I1L");
        assert_eq!(muscle_channel("dBWML1").as_deref(), Some("MDL01"));
        assert_eq!(muscle_channel("vBWMR24").as_deref(), Some("MVR24"));
        assert_eq!(muscle_channel("vm2aL").as_deref(), Some("MVULVA"));
        assert_eq!(muscle_channel("pm4d"), None);
        assert!(gabaergic("VD13") && gabaergic("RIS") && !gabaergic("VD14") && !gabaergic("DA1"));
    }

    #[test]
    fn swaps_keep_degrees_and_weights() {
        let mut rng = fastrand::Rng::with_seed(3);
        let mut e: Vec<(usize, usize, f64, f64)> = (0..40)
            .map(|i| (i % 10, (i * 7 + 3) % 10, i as f64, 1.0))
            .filter(|e| e.0 != e.1)
            .collect();
        e.sort_by_key(|x| (x.0, x.1));
        e.dedup_by_key(|x| (x.0, x.1));
        let before = degrees(&e.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(), 10);
        let out_w: Vec<f64> = {
            let mut w: Vec<(usize, f64)> = e.iter().map(|x| (x.0, x.2)).collect();
            w.sort_by(|a, b| a.partial_cmp(b).unwrap());
            w.into_iter().map(|x| x.1).collect()
        };
        let (acc, _) = swap_directed(&mut e, 100, &mut rng);
        assert!(acc > 0);
        assert_eq!(
            degrees(&e.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(), 10),
            before
        );
        let mut w: Vec<(usize, f64)> = e.iter().map(|x| (x.0, x.2)).collect();
        w.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(w.into_iter().map(|x| x.1).collect::<Vec<_>>(), out_w);
        let set: BTreeSet<(usize, usize)> = e.iter().map(|x| (x.0, x.1)).collect();
        assert_eq!(set.len(), e.len(), "no duplicate edge");
    }

    #[test]
    fn phase_wave_detects_a_head_to_tail_wave() {
        // q[t][j], hinge j tail -> head at ap (23.5 - (j + 1)) / 24; a forward
        // (head-to-tail) wave delays the tail: phase = w t - k ap.
        let (n, m, dt) = (200usize, 23usize, 0.04);
        let q: Vec<Vec<f64>> = (0..n)
            .map(|i| {
                (0..m)
                    .map(|j| {
                        let ap = (23.5 - (j + 1) as f64) / 24.0;
                        0.3 * (2.0 * std::f64::consts::PI * (0.5 * i as f64 * dt - ap / 0.65)).sin()
                    })
                    .collect()
            })
            .collect();
        let w = phase_wave(&q, dt);
        assert!(w["forward_wave_fraction"].as_f64().unwrap() > 0.9, "{w}");
        assert!(
            (w["wavelength_body_lengths"].as_f64().unwrap() - 0.65).abs() < 0.05,
            "{w}"
        );
        assert!(
            (w["undulation_hz"].as_f64().unwrap() - 0.5).abs() < 0.06,
            "{w}"
        );
    }
}
