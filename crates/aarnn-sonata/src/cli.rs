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
}

impl Mapping {
    pub fn options(&self) -> MapOptions {
        MapOptions {
            output_node_set: self.outputs.clone(),
            synapse_weight: self.synapse_weight,
            max_hidden: self.max_hidden,
            embed_store: !self.no_embed,
            species: self.species.clone(),
            ..MapOptions::default()
        }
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
            let rep = write_snapshot(&store, &map.options(), &mut w)?;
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
                serde_json::from_value(v)?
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
            let r = check::roundtrip(&config, &sel.options()?, &map.options(), &work)?;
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
