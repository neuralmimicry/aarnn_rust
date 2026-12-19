// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! One neuron model over two releases, for the whole-body fly import
//! ([`crate::bio`]):
//!
//! - BANC v888 (Bates et al. 2026): `banc_888_meta.feather` and
//!   `banc_888_edgelist_simple_v3.feather` (female, brain and nerve cord);
//! - the male CNS v1.0 (Berg et al. 2026): `body-annotations-...feather`,
//!   `body-neurotransmitters-...feather` and `connectome-weights-...feather`.
//!
//! Annotation vocabularies differ. Every neuron keeps its release's own
//! labels (`raw_*`) and gains a normalised `super_class` in BANC's spelling
//! (`motor`, `descending`, `ventral_nerve_cord_intrinsic`, ...), a normalised
//! side (`left`, `right`, `center`) and, for motor neurons, a body effector.
//! IDs are exact `u64` values. Positions are nm.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use arrow_array::Array;
use serde::Serialize;

use crate::feather;
use crate::inspect::cell_text;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Banc,
    MaleCns,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Neuron {
    pub id: u64,
    pub proofread: bool,
    /// Normalised super class (BANC spelling).
    pub super_class: String,
    pub raw_super_class: Option<String>,
    pub cell_class: Option<String>,
    pub cell_sub_class: Option<String>,
    pub cell_type: Option<String>,
    /// MANC cell type (BANC `manc_cell_type`; male CNS `mancType`).
    pub manc_type: Option<String>,
    /// Cross-reference into the other fly (BANC `malecns_cell_type`; male
    /// CNS `flywireType`).
    pub xref_type: Option<String>,
    /// `left`, `right`, `center` or None.
    pub side: Option<String>,
    pub region: Option<String>,
    pub neuromere: Option<String>,
    pub nerve: Option<String>,
    pub body_part_sensory: Option<String>,
    pub body_part_effector: Option<String>,
    pub peripheral_target: Option<String>,
    pub cell_function: Option<String>,
    pub cell_function_detailed: Option<String>,
    /// Lower-case transmitter or None.
    pub nt: Option<String>,
    pub nt_source: &'static str,
    pub nt_score: Option<f64>,
    /// The body's own transmitter prediction (BANC
    /// `neurotransmitter_predicted`, male CNS `predicted_nt`), kept when
    /// `nt` comes from elsewhere or the prediction is not taken.
    pub nt_predicted: Option<String>,
    pub position_nm: Option<[f64; 3]>,
    /// The skeleton root (BANC `root_position`: the soma, or for optic-lobe
    /// columnar cells mostly a point in their column), nm. Male CNS: None.
    pub root_nm: Option<[f64; 3]>,
    /// Optic-lobe column on the hexagonal medulla lattice (male CNS
    /// `assignedOlHex1/2`). BANC: None.
    pub ol_hex: Option<[f64; 2]>,
    /// Male CNS `status` (Traced, Orphan, Glia, Unimportant, ...). BANC:
    /// None.
    pub status: Option<String>,
}

impl Neuron {
    pub fn field(&self, name: &str) -> Option<&str> {
        match name {
            "super_class" => Some(self.super_class.as_str()),
            "raw_super_class" => self.raw_super_class.as_deref(),
            "cell_class" => self.cell_class.as_deref(),
            "cell_sub_class" => self.cell_sub_class.as_deref(),
            "cell_type" => self.cell_type.as_deref(),
            "manc_type" => self.manc_type.as_deref(),
            "xref_type" => self.xref_type.as_deref(),
            "side" => self.side.as_deref(),
            "region" => self.region.as_deref(),
            "neuromere" => self.neuromere.as_deref(),
            "nerve" => self.nerve.as_deref(),
            "body_part_sensory" => self.body_part_sensory.as_deref(),
            "body_part_effector" => self.body_part_effector.as_deref(),
            "peripheral_target" => self.peripheral_target.as_deref(),
            "cell_function" => self.cell_function.as_deref(),
            "cell_function_detailed" => self.cell_function_detailed.as_deref(),
            "nt" => self.nt.as_deref(),
            "status" => self.status.as_deref(),
            _ => None,
        }
    }

    pub fn side_letter(&self) -> &'static str {
        match self.side.as_deref() {
            Some("left") => "L",
            Some("right") => "R",
            Some("center") => "C",
            _ => "U",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceFile {
    pub role: String,
    pub file: String,
    pub sha256: String,
    pub rows: u64,
}

pub struct Dataset {
    pub kind: Kind,
    pub neurons: Vec<Neuron>,
    pub index: HashMap<u64, u32>,
    pub sources: Vec<SourceFile>,
}

impl Dataset {
    pub fn get(&self, id: u64) -> Option<&Neuron> {
        self.index.get(&id).map(|&i| &self.neurons[i as usize])
    }

    /// Take a body-level monoamine prediction only at `min_score` or above.
    /// Monoamine predictions are unreliable at low scores: on the BANC cells
    /// with a verified transmitter they are right 16-40 % of the time over
    /// all scores and 90-94 % at 0.8 or more. Below the threshold the cell's
    /// transmitter becomes unknown (`nt_source =
    /// "predicted-monoamine-below-score"`), so it is neither modulatory nor a
    /// volume-transmission source; its prediction and score stay in
    /// `nt_predicted` and `nt_score`. A verified transmitter and the male CNS
    /// cell-type consensus are taken as they are, and a fast-transmitter
    /// prediction is not affected. Every cell is kept. A prediction without
    /// a score is taken only at `min_score` 0, which takes every
    /// prediction.
    pub fn apply_monoamine_min_score(&mut self, min_score: f64) -> MonoamineCut {
        let mut cut = MonoamineCut {
            min_score,
            ..MonoamineCut::default()
        };
        for n in &mut self.neurons {
            let Some(nt) = n.nt.as_deref().filter(|t| MONOAMINES.contains(t)) else {
                continue;
            };
            let confident = min_score <= 0.0 || n.nt_score.is_some_and(|x| x >= min_score);
            if n.nt_source == "predicted" && !confident {
                *cut.dropped.entry(nt.to_string()).or_default() += 1;
                n.nt = None;
                n.nt_source = "predicted-monoamine-below-score";
            } else {
                *cut.kept
                    .entry(format!("{nt} ({})", n.nt_source))
                    .or_default() += 1;
            }
        }
        cut
    }
}

/// The monoamines: metabotropic, modulatory transmitters (the runner's
/// volume-transmission sources).
pub const MONOAMINES: [&str; 4] = ["dopamine", "serotonin", "octopamine", "tyramine"];

/// What [`Dataset::apply_monoamine_min_score`] did.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MonoamineCut {
    pub min_score: f64,
    /// Monoamine cells kept, by transmitter and source.
    pub kept: std::collections::BTreeMap<String, u64>,
    /// Predicted monoamines below the score, by transmitter: now unknown.
    pub dropped: std::collections::BTreeMap<String, u64>,
}

/// All edges between known neurons, as dataset indices.
pub struct EdgeStore {
    pub pre: Vec<u32>,
    pub post: Vec<u32>,
    pub count: Vec<u32>,
    pub rows: u64,
    /// Rows naming no synapse (count 0): not connections, reported.
    pub zero_count_rows: u64,
    pub unknown_endpoint_rows: u64,
    pub unknown_endpoint_synapses: u64,
    /// Distinct body IDs named by edge rows but absent from the neuron
    /// table (segmentation fragments in the male CNS full weights).
    pub unknown_bodies: u64,
    /// Rows from a neuron to a body outside the table: (neuron index,
    /// fragment body, synapses). Kept for the lossless fragment sidecar.
    pub frag_out: Vec<(u32, u64, u32)>,
    /// Rows from a body outside the table to a neuron.
    pub frag_in: Vec<(u32, u64, u32)>,
    /// Rows with both ends outside the table (no neuron involved).
    pub frag_frag_rows: u64,
    pub frag_frag_synapses: u64,
}

impl EdgeStore {
    pub fn len(&self) -> usize {
        self.pre.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pre.is_empty()
    }
}

fn norm(s: Option<String>) -> Option<String> {
    s.map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty() && x != "NA" && x != "nan" && x != "None")
}

fn norm_side(s: Option<String>) -> Option<String> {
    match norm(s)?.to_ascii_lowercase().as_str() {
        "l" | "left" => Some("left".into()),
        "r" | "right" => Some("right".into()),
        "c" | "m" | "center" | "centre" | "midline" => Some("center".into()),
        _ => None,
    }
}

fn norm_nt(s: Option<String>) -> Option<String> {
    let t = norm(s)?.to_ascii_lowercase();
    Some(
        match t.as_str() {
            "ach" | "acetylcholine" => "acetylcholine",
            "gaba" => "gaba",
            "glu" | "glut" | "glutamate" => "glutamate",
            "gly" | "glycine" => "glycine",
            "da" | "dopamine" => "dopamine",
            "ser" | "5ht" | "5-ht" | "serotonin" => "serotonin",
            "oct" | "oa" | "octopamine" => "octopamine",
            "tyr" | "ta" | "tyramine" => "tyramine",
            "his" | "histamine" => "histamine",
            "unclear" | "unknown" => return None,
            other => return Some(other.to_string()),
        }
        .to_string(),
    )
}

/// String column of a batch; any type is rendered as text; missing column -> all None.
fn col_text(b: &arrow_array::RecordBatch, name: &str) -> Vec<Option<String>> {
    match b.column_by_name(name) {
        Some(a) => (0..b.num_rows())
            .map(|i| norm(cell_text(a.as_ref(), i)))
            .collect(),
        None => vec![None; b.num_rows()],
    }
}

fn list_position(a: &dyn Array, i: usize, voxel_nm: f64) -> Option<[f64; 3]> {
    let t = cell_text(a, i)?;
    let inner = t.trim_start_matches('[').trim_end_matches(']');
    let v: Vec<f64> = inner
        .split(',')
        .filter_map(|x| x.trim().parse::<f64>().ok())
        .collect();
    if v.len() == 3 && v.iter().any(|x| *x != 0.0) {
        Some([v[0] * voxel_nm, v[1] * voxel_nm, v[2] * voxel_nm])
    } else {
        None
    }
}

fn finish(kind: Kind, neurons: Vec<Neuron>, sources: Vec<SourceFile>) -> Result<Dataset> {
    let mut index = HashMap::with_capacity(neurons.len());
    for (i, n) in neurons.iter().enumerate() {
        if index.insert(n.id, i as u32).is_some() {
            bail!("duplicate neuron id {}", n.id);
        }
    }
    Ok(Dataset {
        kind,
        neurons,
        index,
        sources,
    })
}

fn source(role: &str, path: &Path, rows: u64) -> Result<SourceFile> {
    Ok(SourceFile {
        role: role.into(),
        file: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string(),
        sha256: feather::sha256_file(path)?,
        rows,
    })
}

// ------------------------------------------------------------------ BANC

/// Load BANC v888 metadata.
pub fn load_banc(meta: &Path) -> Result<Dataset> {
    let mut neurons = Vec::new();
    let rows = feather::for_each_batch(meta, |b| {
        let id = col_text(b, "banc_888_id");
        let pr = col_text(b, "proofread");
        let sc = col_text(b, "super_class");
        let cc = col_text(b, "cell_class");
        let csc = col_text(b, "cell_sub_class");
        let ct = col_text(b, "cell_type");
        let manc = col_text(b, "manc_cell_type");
        let xref = col_text(b, "malecns_cell_type");
        let side = col_text(b, "side");
        let region = col_text(b, "region");
        let nm = col_text(b, "neuromere");
        let nerve = col_text(b, "nerve");
        let bps = col_text(b, "body_part_sensory");
        let bpe = col_text(b, "body_part_effector");
        let pt = col_text(b, "peripheral_target_type");
        let cf = col_text(b, "cell_function");
        let cfd = col_text(b, "cell_function_detailed");
        let ntp = col_text(b, "neurotransmitter_predicted");
        let ntv = col_text(b, "neurotransmitter_verified");
        let score = feather::floats(b, "neurotransmitter_score")?;
        let pos = col_text(b, "position");
        let root = col_text(b, "root_position");
        for i in 0..b.num_rows() {
            let Some(raw) = id[i].as_deref() else {
                bail!("BANC row without banc_888_id");
            };
            // Verified transmitter when it names exactly one transmitter.
            let verified = ntv[i]
                .clone()
                .filter(|v| !v.contains(',') && !v.contains(';'));
            let (nt, nt_source) = match norm_nt(verified) {
                Some(v) => (Some(v), "verified"),
                None => match norm_nt(ntp[i].clone()) {
                    Some(p) => (Some(p), "predicted"),
                    None => (None, "missing"),
                },
            };
            let position_nm = match pos[i].as_deref() {
                Some(p) => crate::banc::parse_position_nm(p).ok(),
                None => None,
            };
            neurons.push(Neuron {
                id: feather::parse_id(raw)?,
                proofread: pr[i].as_deref().map(|s| s.eq_ignore_ascii_case("TRUE")) == Some(true),
                super_class: sc[i].clone().unwrap_or_else(|| "unannotated".into()),
                raw_super_class: sc[i].clone(),
                cell_class: cc[i].clone(),
                cell_sub_class: csc[i].clone(),
                cell_type: ct[i].clone(),
                manc_type: manc[i].clone(),
                xref_type: xref[i].clone(),
                side: norm_side(side[i].clone()),
                region: region[i].clone(),
                neuromere: nm[i].clone(),
                nerve: nerve[i].clone(),
                body_part_sensory: bps[i].clone(),
                body_part_effector: bpe[i].clone(),
                peripheral_target: pt[i].clone(),
                cell_function: cf[i].clone(),
                cell_function_detailed: cfd[i].clone(),
                nt,
                nt_source,
                nt_score: score[i].filter(|x| x.is_finite()),
                nt_predicted: norm_nt(ntp[i].clone()),
                position_nm,
                root_nm: root[i]
                    .as_deref()
                    .and_then(|p| crate::banc::parse_position_nm(p).ok()),
                ol_hex: None,
                status: None,
            });
        }
        Ok(())
    })?;
    let src = vec![source("neurons", meta, rows)?];
    finish(Kind::Banc, neurons, src)
}

/// Stream a BANC edge list into an [`EdgeStore`].
pub fn load_banc_edges(ds: &mut Dataset, edges: &Path) -> Result<EdgeStore> {
    let mut st = EdgeStore {
        pre: Vec::new(),
        post: Vec::new(),
        count: Vec::new(),
        rows: 0,
        zero_count_rows: 0,
        unknown_endpoint_rows: 0,
        unknown_endpoint_synapses: 0,
        unknown_bodies: 0,
        frag_out: Vec::new(),
        frag_in: Vec::new(),
        frag_frag_rows: 0,
        frag_frag_synapses: 0,
    };
    let mut unknown: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let rows = crate::banc::scan_edges(edges, |e| {
        if e.count == 0 {
            st.zero_count_rows += 1;
            return;
        }
        match (ds.index.get(&e.pre), ds.index.get(&e.post)) {
            (Some(&a), Some(&b)) => {
                st.pre.push(a);
                st.post.push(b);
                st.count.push(e.count);
            }
            (a, b) => {
                st.unknown_endpoint_rows += 1;
                st.unknown_endpoint_synapses += e.count as u64;
                match (a, b) {
                    (Some(&i), None) => st.frag_out.push((i, e.post, e.count)),
                    (None, Some(&j)) => st.frag_in.push((j, e.pre, e.count)),
                    _ => {
                        st.frag_frag_rows += 1;
                        st.frag_frag_synapses += e.count as u64;
                    }
                }
                if a.is_none() {
                    unknown.insert(e.pre);
                }
                if b.is_none() {
                    unknown.insert(e.post);
                }
            }
        }
    })?;
    st.unknown_bodies = unknown.len() as u64;
    st.rows = rows;
    ds.sources.push(source("connections", edges, rows)?);
    Ok(st)
}

// -------------------------------------------------------------- male CNS

fn malecns_super_class(raw: Option<&str>) -> String {
    let r = raw.unwrap_or("");
    let base = r.trim_end_matches("_tbc");
    match base {
        "ol_intrinsic" => "optic_lobe_intrinsic",
        "cb_intrinsic" => "central_brain_intrinsic",
        "vnc_intrinsic" => "ventral_nerve_cord_intrinsic",
        "visual_projection" => "visual_projection",
        "visual_centrifugal" => "visual_centrifugal",
        "ol_sensory" | "cb_sensory" | "vnc_sensory" => "sensory",
        "sensory_ascending" => "sensory_ascending",
        "sensory_descending" => "sensory_descending",
        "ascending_neuron" => "ascending",
        "descending_neuron" => "descending",
        "vnc_motor" | "cb_motor" => "motor",
        "vnc_efferent" | "cb_efferent" | "efferent_ascending" | "efferent_descending" => "efferent",
        "cb_endocrine" | "vnc_endocrine" => "endocrine",
        "ENS" => "enteric",
        "" => "unannotated",
        other => other,
    }
    .to_string()
}

fn malecns_effector(raw_super: Option<&str>, subclass: Option<&str>) -> Option<String> {
    let s = subclass?;
    if raw_super != Some("vnc_motor") {
        return None;
    }
    Some(
        match s {
            "fl" => "front_leg",
            "ml" => "middle_leg",
            "hl" => "hind_leg",
            "wm" => "wing",
            "hm" => "haltere",
            "nm" => "neck",
            "ad" => "abdomen",
            "xm" => "multiple_segments",
            other => other,
        }
        .to_string(),
    )
}

/// Load the male CNS v1.0 annotations and transmitters.
pub fn load_malecns(annotations: &Path, nts: &Path) -> Result<Dataset> {
    let mut neurons = Vec::new();
    let rows = feather::for_each_batch(annotations, |b| {
        let ids = feather::integers(b, "bodyId")?;
        let status = col_text(b, "status");
        let sc = col_text(b, "superclass");
        let class = col_text(b, "class");
        let sub = col_text(b, "subclass");
        let ty = col_text(b, "type");
        let manc = col_text(b, "mancType");
        let fw = col_text(b, "flywireType");
        let side = col_text(b, "somaSide");
        let root_side = col_text(b, "rootSide");
        let nm = col_text(b, "somaNeuromere");
        let entry = col_text(b, "entryNerve");
        let exit = col_text(b, "exitNerve");
        let receptor = col_text(b, "receptorType");
        let soma = b.column_by_name("somaLocation").cloned();
        let hex1 =
            feather::floats(b, "assignedOlHex1").unwrap_or_else(|_| vec![None; b.num_rows()]);
        let hex2 =
            feather::floats(b, "assignedOlHex2").unwrap_or_else(|_| vec![None; b.num_rows()]);
        let tosoma = b.column_by_name("tosomaLocation").cloned();
        for i in 0..b.num_rows() {
            // Every row is a neuron of the release: a row without an id
            // cannot be imported, so it fails the import.
            let Some(id) = ids[i] else {
                bail!("male CNS annotation row {i} without a bodyId");
            };
            if id < 0 {
                bail!("negative bodyId {id}");
            }
            let raw_sc = sc[i].clone();
            // Glia have no superclass; their status says what they are.
            let super_class = if status[i].as_deref() == Some("Glia") {
                "glia".to_string()
            } else {
                malecns_super_class(raw_sc.as_deref())
            };
            let effector = malecns_effector(raw_sc.as_deref(), sub[i].as_deref());
            let sensory = super_class.starts_with("sensory");
            // Male CNS voxels are 8 nm isotropic.
            let pos = soma
                .as_ref()
                .and_then(|a| list_position(a.as_ref(), i, 8.0))
                .or_else(|| {
                    tosoma
                        .as_ref()
                        .and_then(|a| list_position(a.as_ref(), i, 8.0))
                });
            neurons.push(Neuron {
                id: id as u64,
                // "Traced" (and "Anchor") bodies are the proofread neurons.
                proofread: matches!(status[i].as_deref(), Some("Traced") | Some("Anchor")),
                super_class,
                raw_super_class: raw_sc,
                cell_class: class[i].clone(),
                cell_sub_class: sub[i].clone(),
                cell_type: ty[i].clone(),
                manc_type: manc[i].clone(),
                xref_type: fw[i].clone(),
                side: norm_side(side[i].clone()).or_else(|| norm_side(root_side[i].clone())),
                region: None,
                neuromere: nm[i].clone(),
                nerve: if sensory {
                    entry[i].clone()
                } else {
                    exit[i].clone().or_else(|| entry[i].clone())
                },
                body_part_sensory: None,
                body_part_effector: effector,
                peripheral_target: None,
                cell_function: receptor[i].clone(),
                cell_function_detailed: None,
                nt: None,
                nt_source: "missing",
                nt_score: None,
                nt_predicted: None,
                position_nm: pos,
                root_nm: None,
                ol_hex: match (hex1[i], hex2[i]) {
                    (Some(a), Some(c)) if a.is_finite() && c.is_finite() => Some([a, c]),
                    _ => None,
                },
                status: status[i].clone(),
            });
        }
        Ok(())
    })?;
    let mut src = vec![source("neurons", annotations, rows)?];
    let mut ds = finish(Kind::MaleCns, neurons, Vec::new())?;
    // Transmitters: ground truth, else the consensus (cell-type level), else
    // the body's own prediction.
    let nt_rows = feather::for_each_batch(nts, |b| {
        let body = feather::integers(b, "body")?;
        let gt = col_text(b, "ground_truth");
        let cons = col_text(b, "consensus_nt");
        let pred = col_text(b, "predicted_nt");
        let conf = feather::floats(b, "predicted_nt_confidence")?;
        for i in 0..b.num_rows() {
            let Some(id) = body[i] else { continue };
            let Some(&k) = ds.index.get(&(id as u64)) else {
                continue;
            };
            let n = &mut ds.neurons[k as usize];
            let (nt, src) = if let Some(v) = norm_nt(gt[i].clone()) {
                (Some(v), "verified")
            } else if let Some(v) = norm_nt(cons[i].clone()) {
                (Some(v), "consensus")
            } else if let Some(v) = norm_nt(pred[i].clone()) {
                (Some(v), "predicted")
            } else {
                (None, "missing")
            };
            n.nt = nt;
            n.nt_source = src;
            n.nt_score = conf[i].filter(|x| x.is_finite());
            n.nt_predicted = norm_nt(pred[i].clone());
        }
        Ok(())
    })?;
    src.push(source("neurotransmitters", nts, nt_rows)?);
    ds.sources = src;
    Ok(ds)
}

/// Stream a male CNS weights table into an [`EdgeStore`].
pub fn load_malecns_edges(ds: &mut Dataset, weights: &Path) -> Result<EdgeStore> {
    let mut st = EdgeStore {
        pre: Vec::new(),
        post: Vec::new(),
        count: Vec::new(),
        rows: 0,
        zero_count_rows: 0,
        unknown_endpoint_rows: 0,
        unknown_endpoint_synapses: 0,
        unknown_bodies: 0,
        frag_out: Vec::new(),
        frag_in: Vec::new(),
        frag_frag_rows: 0,
        frag_frag_synapses: 0,
    };
    let mut unknown: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let rows = feather::for_each_batch(weights, |b| {
        let pre = feather::integers(b, "body_pre")?;
        let post = feather::integers(b, "body_post")?;
        let w = feather::integers(b, "weight")?;
        for i in 0..b.num_rows() {
            let (Some(p), Some(q), Some(c)) = (pre[i], post[i], w[i]) else {
                bail!("male CNS weights row {i}: null body_pre, body_post or weight");
            };
            if c < 0 || c > u32::MAX as i64 {
                bail!("male CNS weights row {i}: weight {c} out of range");
            }
            if c == 0 {
                st.zero_count_rows += 1;
                continue;
            }
            match (ds.index.get(&(p as u64)), ds.index.get(&(q as u64))) {
                (Some(&a), Some(&bb)) => {
                    st.pre.push(a);
                    st.post.push(bb);
                    st.count.push(c as u32);
                }
                (a, b) => {
                    st.unknown_endpoint_rows += 1;
                    st.unknown_endpoint_synapses += c as u64;
                    match (a, b) {
                        (Some(&i), None) => st.frag_out.push((i, q as u64, c as u32)),
                        (None, Some(&j)) => st.frag_in.push((j, p as u64, c as u32)),
                        _ => {
                            st.frag_frag_rows += 1;
                            st.frag_frag_synapses += c as u64;
                        }
                    }
                    if a.is_none() {
                        unknown.insert(p as u64);
                    }
                    if b.is_none() {
                        unknown.insert(q as u64);
                    }
                }
            }
        }
        Ok(())
    })
    .with_context(|| format!("read {}", weights.display()))?;
    st.unknown_bodies = unknown.len() as u64;
    st.rows = rows;
    ds.sources.push(source("connections", weights, rows)?);
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn neuron(id: u64, nt: &str, nt_source: &'static str, score: Option<f64>) -> Neuron {
        Neuron {
            id,
            super_class: "central_brain_intrinsic".into(),
            nt: Some(nt.into()),
            nt_source,
            nt_score: score,
            nt_predicted: Some(nt.into()),
            ..Neuron::default()
        }
    }

    /// Only a confident body-level monoamine prediction is taken; verified
    /// and consensus transmitters and fast predictions are untouched, and
    /// every cell is kept.
    #[test]
    fn only_confident_monoamine_predictions_are_taken() {
        let mut ds = finish(
            Kind::MaleCns,
            vec![
                neuron(1, "dopamine", "predicted", Some(0.8)),
                neuron(2, "serotonin", "predicted", Some(0.79)),
                neuron(3, "octopamine", "predicted", None),
                neuron(4, "dopamine", "verified", Some(0.1)),
                neuron(5, "serotonin", "consensus", Some(0.2)),
                neuron(6, "gaba", "predicted", Some(0.3)),
            ],
            Vec::new(),
        )
        .unwrap();
        let cut = ds.apply_monoamine_min_score(0.8);
        let nt: Vec<Option<&str>> = ds.neurons.iter().map(|n| n.nt.as_deref()).collect();
        assert_eq!(
            nt,
            [
                Some("dopamine"),
                None,
                None,
                Some("dopamine"),
                Some("serotonin"),
                Some("gaba")
            ]
        );
        assert_eq!(ds.neurons[1].nt_source, "predicted-monoamine-below-score");
        assert_eq!(ds.neurons[1].nt_predicted.as_deref(), Some("serotonin"));
        assert_eq!(ds.neurons[1].nt_score, Some(0.79));
        assert_eq!(ds.neurons[2].nt_source, "predicted-monoamine-below-score");
        assert_eq!(ds.neurons.len(), 6);
        assert_eq!(cut.dropped.get("serotonin"), Some(&1));
        assert_eq!(cut.dropped.get("octopamine"), Some(&1));
        assert_eq!(cut.kept.get("dopamine (predicted)"), Some(&1));
        assert_eq!(cut.kept.get("dopamine (verified)"), Some(&1));
        assert_eq!(cut.kept.get("serotonin (consensus)"), Some(&1));
        // Threshold 0 takes every prediction (the rule before 19 Dec 2026).
        let mut ds = finish(
            Kind::Banc,
            vec![
                neuron(1, "tyramine", "predicted", Some(0.01)),
                neuron(2, "dopamine", "predicted", None),
            ],
            Vec::new(),
        )
        .unwrap();
        assert!(ds.apply_monoamine_min_score(0.0).dropped.is_empty());
        assert_eq!(ds.neurons[0].nt.as_deref(), Some("tyramine"));
        assert_eq!(ds.neurons[1].nt.as_deref(), Some("dopamine"));
    }
}
