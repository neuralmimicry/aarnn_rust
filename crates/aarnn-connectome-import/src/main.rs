// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `aarnn-connectome-import`: BANC release files -> `aarnn-explorer-sparse-v1`
//! extract, report and open-loop contract.

use std::io::Write;
use std::path::{Path, PathBuf};

use aarnn_connectome_import::config::{ExtractConfig, SignRule};
use aarnn_connectome_import::{
    bio, body, closed_loop, csr, dataset, extract, eye_lattice, feather, inspect, photoreceptors,
    suite, vision,
};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "aarnn-connectome-import",
    about = "Convert published connectome releases into the explorer's sparse interchange"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// SONATA circuits (Open Brain Institute / Blue Brain / Allen): inspect,
    /// import as an AARNN network, export back, round-trip, stream stats and
    /// infer neuron topology (crate `aarnn-sonata`).
    Sonata {
        #[command(subcommand)]
        cmd: aarnn_sonata::cli::SonataCmd,
    },
    /// Import the complete BANC release (every neuron and synapse) with a
    /// regional view, and write the sparse file and report.
    Extract {
        #[arg(long)]
        config: PathBuf,
        /// banc_888_meta.feather
        #[arg(long)]
        meta: PathBuf,
        /// banc_888_edgelist_simple_v3.feather
        #[arg(long)]
        edges: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        report: PathBuf,
        /// Ensemble override of the glutamate sign rule.
        #[arg(long, value_parser = parse_rule)]
        glutamate: Option<SignRule>,
        /// Ensemble override of the count -> weight scale.
        #[arg(long)]
        scale: Option<f64>,
    },
    /// Resolve a contract spec against an extract and write the explorer task suite.
    Suite {
        #[arg(long)]
        sparse: PathBuf,
        #[arg(long)]
        contract: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Map an extract's motor-neuron readouts onto a body profile's leg actuators.
    BodyMap {
        #[arg(long)]
        sparse: PathBuf,
        /// Embodiment profile JSON (e.g. sim/content/embodiments/generated/drosophila_banc.json).
        #[arg(long)]
        profile: PathBuf,
        #[arg(long, default_value_t = 1.0)]
        gain: f64,
        #[arg(long)]
        out: PathBuf,
    },
    /// Build a closed-loop body profile (aarnn-closed-loop-profile-v1) for an extract.
    Profile {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        sparse: PathBuf,
        #[arg(long)]
        body_map: PathBuf,
        /// Base embodiment profile JSON (drosophila_banc.json).
        #[arg(long)]
        base: PathBuf,
        /// The base body's MJCF (drosophila_banc.xml).
        #[arg(long)]
        mjcf: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Whole-body fly import: connectome -> runner network snapshot with MN
    /// outputs, sensory inputs and the DN/VNC/brain circuit (biomimetic
    /// Drosophila plan, M4).
    Bio {
        #[arg(long)]
        config: PathBuf,
        /// banc or male-cns
        #[arg(long)]
        kind: String,
        /// BANC meta feather, or male CNS body annotations.
        #[arg(long)]
        meta: PathBuf,
        /// Male CNS body neurotransmitters.
        #[arg(long)]
        nts: Option<PathBuf>,
        /// BANC edge list, or male CNS connectome weights.
        #[arg(long)]
        edges: PathBuf,
        /// BANC meta for cross-references (male CNS proboscis MN classes).
        #[arg(long)]
        xref_banc: Option<PathBuf>,
        /// The sensory channel contract (sensory_channels.csv, M3).
        #[arg(long)]
        channels: PathBuf,
        /// Network snapshot to write.
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        report: PathBuf,
        /// Directory for the CSV tables and the channel-label file.
        #[arg(long)]
        tables: PathBuf,
        /// Weight matrices: dense, csr, or auto (dense up to 16 M entries
        /// per matrix, CSR above; a complete fly is CSR).
        #[arg(long, default_value = "auto")]
        matrix_format: String,
        /// Afferent-binding table (CSV, `cell_id` and `group` columns):
        /// sensory cells bound by data to the pool of a contract group.
        #[arg(long)]
        afferent_bindings: Option<PathBuf>,
        /// Field-assignment table (CSV, `cell_id` and `group` columns): the
        /// field of a pool afferent from evidence (bio.rs `assign_fields`).
        #[arg(long)]
        field_assignments: Option<PathBuf>,
    },
    /// One individual's eye lattice (aarnn-ommatidia-lattice-v2) from its
    /// complete import's medulla columns: one ommatidium per cartridge
    /// column, laid out retinotopically (eye_lattice.rs). The bio import then
    /// maps each column to its ommatidium by the anchor ids it names.
    EyeLattice {
        #[arg(long)]
        config: PathBuf,
        /// banc or male-cns
        #[arg(long)]
        kind: String,
        #[arg(long)]
        meta: PathBuf,
        #[arg(long)]
        nts: Option<PathBuf>,
        #[arg(long)]
        edges: PathBuf,
        /// The sensory channel contract (its eye groups select the
        /// photoreceptors).
        #[arg(long)]
        channels: PathBuf,
        /// The generic eye (aarnn-ommatidia-lattice-v1) that seeds the map.
        #[arg(long)]
        generic: PathBuf,
        /// Individual name written into the lattice (e.g. banc_v888).
        #[arg(long)]
        individual: String,
        /// Keep this eye generic with the import's one-to-one match:
        /// SIDE=REASON (left or right), repeatable.
        #[arg(long = "keep-generic")]
        keep_generic: Vec<String>,
        /// Seed this eye (left or right) with the mirror image of the fly's
        /// other eye, its columns matched on the whole optic-lobe sheet
        /// (`vision.sheet_types`): for an optic lobe only partly typed.
        #[arg(long)]
        mirror: Option<String>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Sign classes and transmitter sources of a whole dataset under a bio
    /// config's transmitter rules: every cell (and, with --edges, every
    /// edge), no selection.
    Transmitters {
        #[arg(long)]
        config: PathBuf,
        /// banc or male-cns
        #[arg(long)]
        kind: String,
        /// BANC meta feather, or male CNS body annotations.
        #[arg(long)]
        meta: PathBuf,
        /// Male CNS body neurotransmitters.
        #[arg(long)]
        nts: Option<PathBuf>,
        /// BANC edge list, or male CNS connectome weights (edge and synapse
        /// counts per class).
        #[arg(long)]
        edges: Option<PathBuf>,
        /// Replace transmitters.monoamine_min_score (0 takes every
        /// prediction).
        #[arg(long)]
        monoamine_min_score: Option<f64>,
        /// Summary JSON to write.
        #[arg(long)]
        out: PathBuf,
        /// Per-cell CSV: id, super_class, nt, nt_source, nt_score,
        /// nt_predicted, class.
        #[arg(long)]
        cells_csv: Option<PathBuf>,
    },
    /// Male CNS R1-R6 completion by lamina cartridge (reconstruction, not
    /// connectome; M4).
    MalecnsR1r6 {
        #[arg(long)]
        annotations: PathBuf,
        #[arg(long)]
        weights: PathBuf,
        /// Traced terminals with fewer lamina synapses are left out of the
        /// template.
        #[arg(long, default_value_t = 20)]
        min_out: u32,
        /// Output directory (report JSON and two CSV tables).
        #[arg(long)]
        out: PathBuf,
    },
    /// Print a feather table's schema and the most frequent values of some columns.
    Inspect {
        #[arg(long)]
        file: PathBuf,
        /// Columns to count (repeatable).
        #[arg(long = "column")]
        columns: Vec<String>,
        /// Only rows whose column equals a value: COLUMN=VALUE.
        #[arg(long)]
        filter: Option<String>,
        #[arg(long, default_value_t = 40)]
        top: usize,
        /// Count the columns jointly (one key per row) instead of one by one.
        #[arg(long)]
        joint: bool,
    },
    /// Score closed-loop traces (*.trace.json in a directory) against the intact network.
    Score {
        #[arg(long)]
        profile: PathBuf,
        #[arg(long)]
        traces: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
}

fn parse_rule(s: &str) -> Result<SignRule, String> {
    match s {
        "excitatory" => Ok(SignRule::Excitatory),
        "inhibitory" => Ok(SignRule::Inhibitory),
        "exclude" => Ok(SignRule::Exclude),
        _ => Err(format!("{s:?}: excitatory, inhibitory or exclude")),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Sonata { cmd } => aarnn_sonata::cli::run(cmd)?,
        Cmd::Extract {
            config,
            meta,
            edges,
            out,
            report,
            glutamate,
            scale,
        } => {
            let text = std::fs::read_to_string(&config)
                .with_context(|| format!("read {}", config.display()))?;
            let mut cfg = ExtractConfig::parse(&text)?;
            if let Some(g) = glutamate {
                cfg.signs.glutamate = g;
            }
            if let Some(s) = scale {
                cfg.dynamics.scale = s;
            }
            cfg.validate()?;
            let x = extract::run(
                &cfg,
                &extract::Sources {
                    meta: &meta,
                    edges: &edges,
                },
            )?;
            let tmp = out.with_extension("tmp");
            {
                let f = std::fs::File::create(&tmp)
                    .with_context(|| format!("create {}", tmp.display()))?;
                let mut w = std::io::BufWriter::with_capacity(1 << 22, f);
                x.write_doc(&mut w)?;
                w.flush()?;
                w.into_inner()
                    .map_err(|e| anyhow::anyhow!("flush {}: {e}", tmp.display()))?
                    .sync_all()?;
            }
            std::fs::rename(&tmp, &out)?;
            let mut rep = x.report;
            rep["sparse_sha256"] = feather::sha256_file(&out)?.into();
            rep["sparse_path"] = out.display().to_string().into();
            write_atomic(&report, &serde_json::to_vec_pretty(&rep)?)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "assumption_version": rep["assumption_version"],
                    "retention": rep["retention"],
                    "counts": rep["counts"]["view"],
                    "nodes": rep["counts"]["nodes"],
                    "edges": rep["edges"],
                    "sparse": out.display().to_string(),
                    "sparse_sha256": rep["sparse_sha256"],
                }))?
            );
        }
        Cmd::Suite {
            sparse,
            contract,
            out,
        } => {
            let raw = std::fs::read(&sparse)?;
            let doc: serde_json::Value = serde_json::from_slice(&raw)?;
            let spec = suite::ContractSpec::parse(&std::fs::read_to_string(&contract)?)?;
            let sha = feather::sha256_file(&sparse)?;
            let (text, resolved) = suite::generate(&spec, &doc, &sha)?;
            write_atomic(&out, text.as_bytes())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "suite": out.display().to_string(), "tasks": resolved,
                }))?
            );
        }
        Cmd::BodyMap {
            sparse,
            profile,
            gain,
            out,
        } => {
            let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&sparse)?)?;
            let prof: serde_json::Value = serde_json::from_slice(&std::fs::read(&profile)?)?;
            let mut map = body::build(&doc, &prof, gain)?;
            map["extract"]["sha256"] = feather::sha256_file(&sparse)?.into();
            write_atomic(&out, &serde_json::to_vec_pretty(&map)?)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "body_map": out.display().to_string(), "counts": map["counts"],
                }))?
            );
        }
        Cmd::Profile {
            config,
            sparse,
            body_map,
            base,
            mjcf,
            out,
        } => {
            let cfg = closed_loop::ProfileConfig::parse(&std::fs::read_to_string(&config)?)?;
            let read = |p: &PathBuf| -> Result<serde_json::Value> {
                Ok(serde_json::from_slice(&std::fs::read(p)?)?)
            };
            let mjcf_name = mjcf
                .file_name()
                .and_then(|n| n.to_str())
                .context("mjcf file name")?
                .to_string();
            let mut p = closed_loop::build_profile(
                &cfg,
                &read(&sparse)?,
                &read(&body_map)?,
                &read(&base)?,
                (&mjcf_name, &feather::sha256_file(&mjcf)?),
            )?;
            p["extract"]["sha256"] = feather::sha256_file(&sparse)?.into();
            write_atomic(&out, &serde_json::to_vec_pretty(&p)?)?;
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"profile": out.display().to_string(), "counts": p["counts"], "conditions": p["conditions"].as_array().map(|c| c.len())})
                )?
            );
        }
        Cmd::Bio {
            config,
            kind,
            meta,
            nts,
            edges,
            xref_banc,
            channels,
            out,
            report,
            tables,
            matrix_format,
            afferent_bindings,
            field_assignments,
        } => {
            let fmt = csr::MatrixFormat::parse(&matrix_format)?;
            let cfg = bio::BioConfig::parse(
                &std::fs::read_to_string(&config)
                    .with_context(|| format!("read {}", config.display()))?,
            )?;
            let kind = match kind.as_str() {
                "banc" => dataset::Kind::Banc,
                "male-cns" => dataset::Kind::MaleCns,
                k => anyhow::bail!("--kind {k:?}: banc or male-cns"),
            };
            let x = bio::run(
                &cfg,
                &bio::Sources {
                    kind,
                    channels: &channels,
                    meta: &meta,
                    nts: nts.as_deref(),
                    edges: &edges,
                    xref_banc: xref_banc.as_deref(),
                    afferent_bindings: afferent_bindings.as_deref(),
                    field_assignments: field_assignments.as_deref(),
                },
                &out,
                fmt,
            )?;
            let mut rep = x.report;
            rep["network_file"] = out
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .into();
            rep["network_sha256"] = feather::sha256_file(&out)?.into();
            rep["network_bytes"] = std::fs::metadata(&out)?.len().into();
            write_atomic(&report, &serde_json::to_vec_pretty(&rep)?)?;
            std::fs::create_dir_all(&tables)?;
            for (name, text) in &x.tables {
                write_atomic(&tables.join(name), text.as_bytes())?;
            }
            write_atomic(
                &tables.join("channel_labels.json"),
                &serde_json::to_vec_pretty(&serde_json::json!({
                    "connectome_labels": {
                        "schema": x.labels["schema"],
                        "dataset": x.labels["dataset"],
                        "motor_contract": x.labels["motor_contract"],
                        "sensory_nodes": x.labels["sensory_nodes"],
                        "output_nodes": x.labels["output_nodes"],
                    }
                }))?,
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "network": out.display().to_string(),
                    "network_sha256": rep["network_sha256"],
                    "network_bytes": rep["network_bytes"],
                    "counts": rep["counts"],
                    "retention": rep["retention"],
                    "matrices": rep["matrices"],
                    "checks": {
                        "devices_pass": rep["checks"]["devices_pass"],
                        "dn_total": rep["checks"]["dn_total"],
                        "dn_with_path_to_mn": rep["checks"]["dn_with_path_to_mn"],
                        "devices_failing": rep["checks"]["devices_failing"],
                    },
                }))?
            );
        }
        Cmd::MalecnsR1r6 {
            annotations,
            weights,
            min_out,
            out,
        } => {
            let x = photoreceptors::reconstruct(&annotations, &weights, min_out)?;
            std::fs::create_dir_all(&out)?;
            write_atomic(
                &out.join("malecns_r1r6_reconstruction.json"),
                &serde_json::to_vec_pretty(&x.report)?,
            )?;
            write_atomic(
                &out.join("malecns_r1r6_cartridges.csv"),
                x.cartridges_csv.as_bytes(),
            )?;
            write_atomic(
                &out.join("malecns_r1r6_template.csv"),
                x.template_csv.as_bytes(),
            )?;
            println!("{}", serde_json::to_string_pretty(&x.report)?);
        }
        Cmd::Transmitters {
            config,
            kind,
            meta,
            nts,
            edges,
            monoamine_min_score,
            out,
            cells_csv,
        } => {
            let mut cfg = bio::BioConfig::parse(
                &std::fs::read_to_string(&config)
                    .with_context(|| format!("read {}", config.display()))?,
            )?;
            if let Some(m) = monoamine_min_score {
                anyhow::ensure!(
                    (0.0..=1.0).contains(&m),
                    "--monoamine-min-score must be in [0, 1]"
                );
                cfg.transmitters.monoamine_min_score = m;
            }
            let mut ds = match kind.as_str() {
                "banc" => dataset::load_banc(&meta)?,
                "male-cns" => dataset::load_malecns(
                    &meta,
                    nts.as_deref().context("the male CNS needs --nts")?,
                )?,
                k => anyhow::bail!("--kind {k:?}: banc or male-cns"),
            };
            let cut = ds.apply_monoamine_min_score(cfg.transmitters.monoamine_min_score);
            let es = match edges.as_deref() {
                None => None,
                Some(e) if ds.kind == dataset::Kind::Banc => {
                    Some(dataset::load_banc_edges(&mut ds, e)?)
                }
                Some(e) => Some(dataset::load_malecns_edges(&mut ds, e)?),
            };
            let mut summary = bio::transmitter_summary(&cfg, &ds, es.as_ref(), &cut);
            summary["config"] = config.display().to_string().into();
            summary["sources"] = serde_json::to_value(&ds.sources)?;
            write_atomic(&out, &serde_json::to_vec_pretty(&summary)?)?;
            if let Some(path) = cells_csv {
                let mut t =
                    String::from("id,super_class,nt,nt_source,nt_score,nt_predicted,class\n");
                for n in &ds.neurons {
                    t.push_str(&format!(
                        "{},{},{},{},{},{},{}\n",
                        n.id,
                        n.super_class,
                        n.nt.as_deref().unwrap_or(""),
                        n.nt_source,
                        n.nt_score.map(|x| x.to_string()).unwrap_or_default(),
                        n.nt_predicted.as_deref().unwrap_or(""),
                        bio::sign_class(&cfg, n)
                    ));
                }
                write_atomic(&path, t.as_bytes())?;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "out": out.display().to_string(),
                    "classes": summary["classes"],
                    "monoamine_min_score": summary["monoamine_min_score"],
                    "monoamine_predictions_below_score": summary["monoamine_predictions_below_score"],
                }))?
            );
        }
        Cmd::EyeLattice {
            config,
            kind,
            meta,
            nts,
            edges,
            channels,
            generic,
            individual,
            keep_generic,
            mirror,
            out,
        } => {
            let cfg = bio::BioConfig::parse(
                &std::fs::read_to_string(&config)
                    .with_context(|| format!("read {}", config.display()))?,
            )?;
            let kind = match kind.as_str() {
                "banc" => dataset::Kind::Banc,
                "male-cns" => dataset::Kind::MaleCns,
                k => anyhow::bail!("--kind {k:?}: banc or male-cns"),
            };
            let side_of = |s: &str| match s {
                "left" => Ok(0usize),
                "right" => Ok(1usize),
                _ => Err(anyhow::anyhow!("{s:?}: left or right")),
            };
            let mut fallback: [Option<String>; 2] = [None, None];
            for k in &keep_generic {
                let (side, why) = k.split_once('=').unwrap_or((k.as_str(), ""));
                fallback[side_of(side)?] = Some(why.to_string());
            }
            let mirrored = mirror.as_deref().map(side_of).transpose()?;
            let (ds, es) = bio::load_release(&bio::Sources {
                kind,
                channels: &channels,
                meta: &meta,
                nts: nts.as_deref(),
                edges: &edges,
                xref_banc: None,
                afferent_bindings: None,
                field_assignments: None,
            })?;
            let generic_path = generic.to_str().context("--generic path")?;
            let generic_eye = vision::load_lattice(&generic)?;
            let plan = bio::vision_plan(&cfg, &ds, &es, &channels, generic_path)?;
            let cols = plan.lattice_columns(&ds);
            let mut eyes: [Option<eye_lattice::Eye>; 2] = [None, None];
            let mut seeds = ["generic", "generic"];
            for s in 0..2 {
                if Some(s) != mirrored {
                    eyes[s] = Some(eye_lattice::build_eye(
                        &generic_eye.eyes[s],
                        "generic",
                        &cols[s],
                        &individual,
                        s,
                        fallback[s].as_deref(),
                    )?);
                }
            }
            let mut seed_report = serde_json::Value::Null;
            if let Some(s) = mirrored {
                // This eye is seeded with the mirror image of the fly's other
                // eye: its columns are matched to it on the whole sheet.
                let other = eyes[1 - s].as_ref().context("the other eye")?;
                let mirror_eye = eye_lattice::mirror(&other.ommatidia);
                let mut both: [&[vision::Omm]; 2] = [&generic_eye.eyes[0], &generic_eye.eyes[1]];
                both[s] = &mirror_eye;
                let seed = eye_lattice::seed_lattice(&generic_eye, both);
                let seed_path = out.with_extension("seed.json");
                write_atomic(&seed_path, serde_json::to_string(&seed)?.as_bytes())?;
                let plan2 = bio::vision_plan(
                    &cfg,
                    &ds,
                    &es,
                    &channels,
                    seed_path.to_str().context("seed path")?,
                )?;
                std::fs::remove_file(&seed_path)?;
                seed_report = plan2.report["sides"][s].clone();
                seeds[s] = "mirror of the other eye";
                eyes[s] = Some(eye_lattice::build_eye(
                    &mirror_eye,
                    "mirrored",
                    &plan2.lattice_columns(&ds)[s],
                    &individual,
                    s,
                    None,
                )?);
            }
            let source = serde_json::json!({
                "generic": generic_path,
                "generic_source": generic_eye.json["source"],
                "config": config,
                "dataset": cfg.dataset,
                "source_files": ds.sources,
                "seeds": seeds,
                "fallback": fallback,
                "vision_sides": plan.report["sides"].as_array().map(|v| v.iter().map(|s| serde_json::json!({
                    "side": s["side"], "columns": s["columns"], "neighbours": s["neighbours"],
                    "column_position": s["column_position"], "sheet_frame": s["sheet_frame"],
                    "generic_match_retinotopy": s["retinotopy"]})).collect::<Vec<_>>()),
                "mirrored_seed_match": seed_report.get("retinotopy"),
                "method": "one ommatidium per cartridge column (R7/R8 or L1/L2/L3 present); columns the seed eye's one-to-one match paired keep that id, new ones count up in column order; axes from a cubic map of the column's hex (or sheet) coordinate fitted to the matched seed axes, spacing from the eye's outline, misplaced columns regrafted to their neighbours, smoothed over the neighbouring columns, then relaxed on the sphere to one spacing from them; neighbouring columns are hex neighbours (male CNS) or the synapse-weighted columns both list (BANC) (crates/aarnn-connectome-import/src/eye_lattice.rs, vision::neighbour_rule). A mirrored eye is seeded with the mirror image of the fly's other eye; its seed ommatidia without a column stay where the mirror puts them",
            });
            let [Some(l), Some(r)] = eyes else {
                anyhow::bail!("both eyes needed");
            };
            let lat = eye_lattice::assemble(&generic_eye, [l, r], &individual, source);
            write_atomic(&out, (serde_json::to_string(&lat)? + "\n").as_bytes())?;
            eprintln!("[lattice] wrote {}", out.display());
        }
        Cmd::Inspect {
            file,
            columns,
            filter,
            top,
            joint,
        } => {
            let f = filter
                .as_deref()
                .map(|f| f.split_once('=').unwrap_or((f, "")));
            print!("{}", inspect::inspect(&file, &columns, f, top, joint)?);
        }
        Cmd::Score {
            profile,
            traces,
            out,
        } => {
            let p: serde_json::Value = serde_json::from_slice(&std::fs::read(&profile)?)?;
            let tol: closed_loop::Tolerance = serde_json::from_value(p["tolerance"].clone())?;
            let mut all: Vec<serde_json::Value> = Vec::new();
            let mut names: Vec<PathBuf> = std::fs::read_dir(&traces)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.to_string_lossy().ends_with(".trace.json"))
                .collect();
            names.sort();
            for n in &names {
                all.push(serde_json::from_slice(&std::fs::read(n)?)?);
            }
            let mut scores = Vec::new();
            for intact in all.iter().filter(|t| t["network"] == "intact") {
                for other in all
                    .iter()
                    .filter(|t| t["condition"] == intact["condition"] && t["network"] != "intact")
                {
                    scores.push(closed_loop::score(intact, other, &tol)?);
                }
            }
            let doc = serde_json::json!({"schema": closed_loop::SCORE_SCHEMA, "tolerance": tol, "scores": scores});
            write_atomic(&out, &serde_json::to_vec_pretty(&doc)?)?;
            for s in &scores {
                println!(
                    "{} {} readouts {}/{} mae {:.4} posture {:.4} rad nrmse {:.3} std_ratio {:.2} disp_err {:.4} equivalent {}",
                    s["condition"].as_str().unwrap_or(""),
                    s["network"].as_str().unwrap_or(""),
                    s["readouts_within_tolerance"],
                    s["readouts"],
                    s["readout_mae"].as_f64().unwrap_or(0.0),
                    s["front_joint_mean_abs_diff_rad"].as_f64().unwrap_or(0.0),
                    s["front_joint_nrmse"].as_f64().unwrap_or(0.0),
                    s["front_joint_std_ratio"].as_f64().unwrap_or(0.0),
                    s["thorax_displacement_error_m"].as_f64().unwrap_or(0.0),
                    s["equivalent"]
                );
            }
        }
    }
    Ok(())
}
