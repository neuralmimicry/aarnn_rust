// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Command line: `aarnn-sonata <command>` and
//! `aarnn-connectome-import sonata <command>`.

use std::io::{BufWriter, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::json;

use crate::check;
use crate::import::{Hooks, ImportOptions, import};
use crate::map::{MapOptions, write_snapshot};
use crate::topology;

#[derive(Args, Clone, Debug)]
pub struct Selection {
    /// Node set (from the circuit's node_sets.json).
    #[arg(long)]
    pub node_set: Option<String>,
    /// Only these node populations (repeatable).
    #[arg(long = "population")]
    pub populations: Vec<String>,
    /// Sphere "x,y,z,r" in um.
    #[arg(long)]
    pub sphere: Option<String>,
    /// At most this many cells (nearest the selection's centroid).
    #[arg(long)]
    pub max_cells: Option<usize>,
    /// Leave out the virtual (input) nodes that project onto the selection.
    #[arg(long)]
    pub no_virtual: bool,
    #[arg(long)]
    pub no_morphologies: bool,
    #[arg(long)]
    pub no_components: bool,
    /// Print progress to stderr.
    #[arg(long)]
    pub progress: bool,
}

impl Selection {
    pub fn options(&self) -> Result<ImportOptions> {
        let sphere = match &self.sphere {
            Some(s) => {
                let v: Vec<f64> = s
                    .split(',')
                    .map(|x| x.trim().parse::<f64>())
                    .collect::<Result<_, _>>()
                    .context("--sphere x,y,z,r")?;
                if v.len() != 4 {
                    bail!("--sphere takes x,y,z,r");
                }
                Some(([v[0], v[1], v[2]], v[3]))
            }
            None => None,
        };
        let mut hooks = Hooks::default();
        if self.progress {
            hooks.progress = Some(std::sync::Arc::new(|p: &crate::import::Progress| {
                eprintln!("[sonata] {} {}/{} {}", p.stage, p.done, p.total, p.message);
            }));
        }
        Ok(ImportOptions {
            node_set: self.node_set.clone(),
            populations: self.populations.clone(),
            sphere,
            max_cells: self.max_cells,
            virtual_inputs: !self.no_virtual,
            morphologies: !self.no_morphologies,
            components: !self.no_components,
            hooks,
            ..ImportOptions::default()
        })
    }
}

#[derive(Args, Clone, Debug)]
pub struct Mapping {
    /// Node set whose cells also drive a readout (output) neuron each.
    #[arg(long)]
    pub outputs: Option<String>,
    /// Node set whose cells each receive a stimulus (sensory) channel.
    #[arg(long)]
    pub inputs: Option<String>,
    /// Weight of a stimulus channel onto its cell.
    #[arg(long, default_value_t = 1.0)]
    pub stimulus_weight: f64,
    /// Robot body binding (a binding JSON, or an embodiment graph such as
    /// sim/content/embodiments/graphs/hexapod.json): the body's channels
    /// become the sensory and output layers, in its order.
    #[arg(long)]
    pub body: Option<PathBuf>,
    /// AARNN weight of one median synapse.
    #[arg(long, default_value_t = 0.05)]
    pub synapse_weight: f64,
    #[arg(long, default_value_t = 12_000)]
    pub max_hidden: usize,
    /// Do not embed the SONATA store (no round trip; preview only).
    #[arg(long)]
    pub no_embed: bool,
    #[arg(long)]
    pub species: Option<String>,
    /// Fixed fidelity: AARNN layer depth (0..=3). With `--morph`, the
    /// ladder is not consulted.
    #[arg(long)]
    pub depth: Option<u8>,
    /// Fixed fidelity: morphological level (0 point cells, 1 executable
    /// morphology; higher levels are stored, not simulated).
    #[arg(long)]
    pub morph: Option<u8>,
    /// Automatic fidelity: wall time allowed per step (ms).
    #[arg(long, default_value_t = 10.0)]
    pub target_step_ms: f64,
    /// Automatic fidelity: cores for this network.
    #[arg(long, default_value_t = 4)]
    pub cores: u32,
    /// Automatic fidelity: memory for this network (GiB).
    #[arg(long, default_value_t = 12.0)]
    pub memory_gib: f64,
}

impl Mapping {
    pub fn options(&self) -> Result<MapOptions> {
        let fidelity = if self.depth.is_some() || self.morph.is_some() {
            crate::fidelity::FidelityRequest::Fixed {
                depth: self.depth.unwrap_or(crate::fidelity::DEPTH_MAX),
                morph: self.morph.unwrap_or(0),
            }
        } else {
            crate::fidelity::FidelityRequest::Auto {
                budget: crate::fidelity::ResourceBudget {
                    target_step_ms: self.target_step_ms,
                    cores: self.cores,
                    memory_bytes: (self.memory_gib * (1u64 << 30) as f64) as u64,
                    ..crate::fidelity::ResourceBudget::default()
                },
            }
        };
        let body = match &self.body {
            Some(p) => Some(crate::body::BodyBinding::load(p)?),
            None => None,
        };
        Ok(MapOptions {
            output_node_set: self.outputs.clone(),
            input_node_set: self.inputs.clone(),
            stimulus_weight: self.stimulus_weight,
            synapse_weight: self.synapse_weight,
            max_hidden: self.max_hidden,
            embed_store: !self.no_embed,
            species: self.species.clone(),
            fidelity,
            body,
            ..MapOptions::default()
        })
    }
}

#[derive(Subcommand, Clone, Debug)]
pub enum SonataCmd {
    /// Structure of a circuit (populations, columns, node sets); reads no data.
    Inspect { config: PathBuf },
    /// Read a circuit (or a selection) into the lossless store (JSON).
    Import {
        config: PathBuf,
        #[command(flatten)]
        sel: Selection,
        #[arg(long)]
        out: PathBuf,
    },
    /// Read a circuit (or a selection) as an AARNN network snapshot.
    Extract {
        config: PathBuf,
        #[command(flatten)]
        sel: Selection,
        #[command(flatten)]
        map: Mapping,
        #[arg(long)]
        out: PathBuf,
        /// Mapping report (JSON).
        #[arg(long)]
        report: Option<PathBuf>,
    },
    /// Write the SONATA circuit held by a store or an AARNN snapshot.
    Export {
        /// Store JSON or AARNN snapshot JSON.
        input: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// SONATA -> AARNN -> SONATA, compared field by field.
    Roundtrip {
        config: PathBuf,
        #[command(flatten)]
        sel: Selection,
        #[command(flatten)]
        map: Mapping,
        #[arg(long)]
        work: PathBuf,
    },
    /// Stream an edge population once (bounded memory): totals, column
    /// moments, degrees and per-node detail for sampled nodes.
    Stats {
        config: PathBuf,
        /// Edge population (default: the first).
        #[arg(long)]
        population: Option<String>,
        /// Extra columns to summarise (repeatable).
        #[arg(long = "column")]
        columns: Vec<String>,
        /// Node ids for per-node detail (comma separated).
        #[arg(long)]
        sample: Option<String>,
        #[arg(long, default_value_t = 4_000_000)]
        chunk_rows: u64,
        #[arg(long)]
        progress: bool,
    },
    /// Topology of every morphology, one in memory at a time.
    TopologyScan {
        config: PathBuf,
        /// Scan every n-th morphology.
        #[arg(long, default_value_t = 1)]
        every: usize,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        progress: bool,
    },
    /// Ion-channel index (mechanisms, per-template channel models,
    /// temperature) of a circuit or a selection; reads no morphology.
    Channels {
        config: PathBuf,
        #[command(flatten)]
        sel: Selection,
    },
    /// Neuron topology inferred from the circuit's morphologies.
    Topology {
        config: PathBuf,
        #[command(flatten)]
        sel: Selection,
        /// Examples per class in the output.
        #[arg(long, default_value_t = 3)]
        examples: usize,
    },
}

fn progress_hooks(on: bool) -> Hooks {
    let mut hooks = Hooks::default();
    if on {
        hooks.progress = Some(std::sync::Arc::new(|p: &crate::import::Progress| {
            eprintln!("[sonata] {} {}/{} {}", p.stage, p.done, p.total, p.message);
        }));
    }
    hooks
}

pub fn run(cmd: SonataCmd) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    match cmd {
        SonataCmd::Inspect { config } => {
            let s = crate::inspect::inspect(&config)?;
            writeln!(out, "{}", serde_json::to_string_pretty(&s)?)?;
        }
        SonataCmd::Import {
            config,
            sel,
            out: path,
        } => {
            let t0 = std::time::Instant::now();
            let store = import(&config, &sel.options()?)?;
            let f = std::fs::File::create(&path)?;
            serde_json::to_writer(BufWriter::new(f), &store)?;
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(
                    &json!({"store": path, "seconds": t0.elapsed().as_secs_f64(),
                    "summary": store.summary(), "notes": store.selection.notes})
                )?
            )?;
        }
        SonataCmd::Extract {
            config,
            sel,
            map,
            out: path,
            report,
        } => {
            let t0 = std::time::Instant::now();
            let store = import(&config, &sel.options()?)?;
            let t_import = t0.elapsed().as_secs_f64();
            let f = std::fs::File::create(&path)?;
            let mut w = BufWriter::with_capacity(8 << 20, f);
            let rep = write_snapshot(&store, &map.options()?, &mut w)?;
            drop(w);
            if let Some(r) = report {
                std::fs::write(&r, serde_json::to_string_pretty(&rep)?)?;
            }
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&json!({"snapshot": path,
                    "bytes": std::fs::metadata(&path)?.len(),
                    "import_seconds": t_import, "total_seconds": t0.elapsed().as_secs_f64(),
                    "counts": rep["counts"], "notes": store.selection.notes,
                    "topology": topology::class_counts(&store.topologies)}))?
            )?;
        }
        SonataCmd::Export { input, out: dir } => {
            let v: serde_json::Value =
                serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(&input)?))?;
            let store: crate::store::CircuitStore = if v.get("connectome_labels").is_some() {
                check::store_from_snapshot(&v)?
            } else {
                crate::store::CircuitStore::from_json(v)?
            };
            let cfg = store.export(&dir)?;
            writeln!(out, "{}", cfg.display())?;
        }
        SonataCmd::Roundtrip {
            config,
            sel,
            map,
            work,
        } => {
            let r = check::roundtrip(&config, &sel.options()?, &map.options()?, &work)?;
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&json!({
                    "snapshot": r.snapshot, "snapshot_bytes": r.snapshot_bytes,
                    "exported_config": r.exported_config,
                    "snapshot_diff": r.snapshot_diff, "export_diff": r.export_diff,
                    "identical": r.snapshot_diff.is_empty() && r.export_diff.is_empty(),
                    "summary": r.store_summary, "counts": r.mapping["counts"]}))?
            )?;
            if !(r.snapshot_diff.is_empty() && r.export_diff.is_empty()) {
                bail!("round trip differs");
            }
        }
        SonataCmd::Stats {
            config,
            population,
            columns,
            sample,
            chunk_rows,
            progress,
        } => {
            let hooks = progress_hooks(progress);
            let sample: Vec<u64> = match sample {
                Some(s) => s
                    .split(',')
                    .filter(|x| !x.trim().is_empty())
                    .map(|x| x.trim().parse::<u64>())
                    .collect::<Result<_, _>>()
                    .context("--sample ids")?,
                None => vec![],
            };
            let cols: Vec<&str> = columns.iter().map(String::as_str).collect();
            let st = crate::scan::edge_stats(
                &config,
                population.as_deref(),
                &cols,
                &sample,
                chunk_rows,
                &hooks,
            )?;
            writeln!(out, "{}", serde_json::to_string_pretty(&st)?)?;
        }
        SonataCmd::TopologyScan {
            config,
            every,
            limit,
            progress,
        } => {
            let hooks = progress_hooks(progress);
            let st = crate::scan::topology_scan(&config, every, limit, &hooks)?;
            writeln!(out, "{}", serde_json::to_string_pretty(&st)?)?;
        }
        SonataCmd::Channels { config, sel } => {
            let mut o = sel.options()?;
            o.morphologies = false;
            o.components = true;
            let store = import(&config, &o)?;
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&json!({
                    "channels": store.channels,
                    "provenance": store.provenance,
                    "notes": store.selection.notes,
                }))?
            )?;
        }
        SonataCmd::Topology {
            config,
            sel,
            examples,
        } => {
            let mut o = sel.options()?;
            o.components = false;
            let store = import(&config, &o)?;
            let mut ex: std::collections::BTreeMap<String, Vec<serde_json::Value>> =
                Default::default();
            for r in &store.topologies {
                let e = ex.entry(r.inference.class.name().to_string()).or_default();
                if e.len() < examples {
                    e.push(json!({"morphology": r.morphology, "inference": r.inference}));
                }
            }
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&json!({"morphologies": store.topologies.len(),
                    "classes": topology::class_counts(&store.topologies), "examples": ex}))?
            )?;
        }
    }
    Ok(())
}
