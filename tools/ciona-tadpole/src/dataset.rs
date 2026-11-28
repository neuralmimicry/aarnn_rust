// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The *Ciona intestinalis* larval connectome of Ryan, Lu and Meinertzhagen
//! (2016, eLife 5:e16962) read from its eLife source-data workbooks, with
//! cell metadata reconciled across the tables and transmitter signs from
//! Kourakis et al. (2019, eLife 8:e44753).
//!
//! Matrix values are cumulative contact depths (um): the number of sections
//! in which a synaptic profile was seen times the section thickness, summed
//! over every synapse of the pair. They are not synapse counts; the paper
//! uses the depth as its proxy of synaptic strength. Every ambiguity of name
//! reconciliation is recorded on the cell (`notes`), never silently resolved.

use std::collections::{BTreeMap, BTreeSet};

use crate::xlsx::{self, Sheet};

/// Matrix labels that are not cells.
const NOT_CELLS: [&str; 6] = ["Total", "Grand Total", "bm", "bm-noto", "Ep", ""];
/// Postsynaptic muscle columns of the chemical matrix (left/right pooled
/// muscle; Figure 16 legend: dorsal and medial bands are pooled per side).
pub const MUSCLES: [&str; 4] = ["mul", "mulm", "mur", "murm"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Sensory,
    Inter,
    Motor,
    Muscle,
}

/// Fast transmitter of a cell as far as Kourakis et al. (2019) states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transmitter {
    Glutamate,
    Acetylcholine,
    Gaba,
    Glycine,
    /// VGAT and VGLUT co-expressed.
    GabaGlutamate,
    Unknown,
}

impl Transmitter {
    pub fn label(self) -> &'static str {
        match self {
            Self::Glutamate => "glutamate",
            Self::Acetylcholine => "acetylcholine",
            Self::Gaba => "GABA",
            Self::Glycine => "glycine",
            Self::GabaGlutamate => "GABA+glutamate",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Cell {
    /// Canonical ID: the chemical-matrix label (gap-only cells: the gap label
    /// after aliasing).
    pub id: String,
    /// Dynamics class (the sparse `type`).
    pub class: String,
    /// Cell type as written in the source table.
    pub source_type: String,
    pub group: Group,
    pub region: String,
    pub side: Option<char>,
    /// Soma position (um): Figure 3 source data X, Y (section plane) and Z
    /// (series depth, anterior to posterior).
    pub position: Option<[f64; 3]>,
    /// Outer-segment / cilium note of Figure 3 (photoreceptor orientation).
    pub cilium: String,
    pub in_fig3: bool,
    pub transmitter: Transmitter,
    pub transmitter_source: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Connectome {
    pub cells: Vec<Cell>,
    /// Chemical (pre, post) -> depth um, including NMJ (post = muscle).
    pub chemical: BTreeMap<(String, String), f64>,
    /// Electrical {a, b} (a < b) -> summed depth um.
    pub electrical: BTreeMap<(String, String), f64>,
    /// Rows/columns/entries left out, with reasons.
    pub excluded: Vec<String>,
    pub autapses: Vec<(String, f64)>,
    pub gap_self: Vec<(String, f64)>,
    /// Gap pairs listed in both orders (summed).
    pub gap_both_orders: Vec<(String, String, f64, f64)>,
}

fn load(path: &std::path::Path) -> Result<Vec<Sheet>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    xlsx::read_workbook(bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Matrix sheet -> (row labels, column labels, nonzero entries).
type MatrixEntries = BTreeMap<(String, String), f64>;

fn matrix(sheet: &Sheet) -> Result<(Vec<String>, Vec<String>, MatrixEntries), String> {
    let cols: Vec<String> = (1..sheet.cols())
        .map(|c| sheet.get(0, c).trim().to_string())
        .collect();
    let mut rows = Vec::new();
    let mut out = BTreeMap::new();
    for r in 1..sheet.rows() {
        let name = sheet.get(r, 0).trim().to_string();
        if name.is_empty() {
            continue;
        }
        rows.push(name.clone());
        for (k, col) in cols.iter().enumerate() {
            let v = sheet.get(r, k + 1).trim();
            if v.is_empty() {
                continue;
            }
            let x: f64 = v.parse().map_err(|_| {
                format!(
                    "matrix {}: non-numeric cell {r},{}: {v:?}",
                    sheet.name,
                    k + 1
                )
            })?;
            if !x.is_finite() || x < 0.0 {
                return Err(format!(
                    "matrix {}: invalid depth {x} at {name}->{col}",
                    sheet.name
                ));
            }
            if x > 0.0 {
                let key = (name.clone(), col.clone());
                if out.insert(key, x).is_some() {
                    return Err(format!(
                        "matrix {}: duplicate entry {name}->{col}",
                        sheet.name
                    ));
                }
            }
        }
    }
    Ok((rows, cols, out))
}

/// Gap-matrix label -> canonical label.
fn gap_alias(label: &str, notes: &mut BTreeMap<String, Vec<String>>) -> String {
    if let Some(n) = label.strip_prefix("Cor") {
        if n.chars().all(|c| c.is_ascii_digit()) {
            return format!("coronet{n}");
        }
    }
    let to = match label {
        "165" => "NeckNL",
        "166" => "NeckNR",
        // Figure 1 key: BPIN cells 90 (pr-ant) and 92 (pr). The gap matrix
        // names them BPN1/BPN2 without the cell numbers; ascending order is
        // assumed.
        "BPN1" => "90",
        "BPN2" => "92",
        _ => return label.to_string(),
    };
    if label.starts_with("BPN") {
        let note =
            format!("gap-matrix label {label} mapped to cell {to} by ascending order (unverified)");
        let list = notes.entry(to.to_string()).or_default();
        if !list.contains(&note) {
            list.push(note);
        }
    }
    to.to_string()
}

/// Figure 3 cell ID -> canonical matrix label.
fn fig3_alias(id: &str) -> (String, Option<String>) {
    let clean = id.trim().trim_end_matches('*').trim();
    let note = |s: &str| Some(s.to_string());
    match clean {
        "Antenna 1" => return ("Ant1".into(), None),
        "Antenna 2" => return ("Ant2".into(), None),
        "99" => {
            return (
                "Em2".into(),
                note("Figure 3 cell 99 = Eminens2 (Figure 1 key: Em2(99))"),
            );
        }
        "109" => {
            return (
                "Em1".into(),
                note("Figure 3 cell 109 = Eminens1 (Figure 1 key: Em1(109))"),
            );
        }
        "165" => return ("NeckNL".into(), note("Figure 3 cell 165 (VL) = NeckNL")),
        "166" => return ("NeckNR".into(), note("Figure 3 cell 166 (VR) = NeckNR")),
        "107 (Ep)" => return ("107".into(), None),
        // Figure 1 key: aaIN cells 95, 102, 115; matrix labels aaIN1-3.
        "95" => {
            return (
                "aaIN1".into(),
                note("aaIN1 = Figure 3 cell 95 by ascending order (unverified)"),
            );
        }
        "102" => {
            return (
                "aaIN2".into(),
                note("aaIN2 = Figure 3 cell 102 by ascending order (unverified)"),
            );
        }
        "115" => {
            return (
                "aaIN3".into(),
                note("aaIN3 = Figure 3 cell 115 by ascending order (unverified)"),
            );
        }
        _ => {}
    }
    if let Some(n) = clean.strip_prefix("coronet ") {
        return (format!("coronet{}", n.trim()), None);
    }
    if let Some(x) = clean.strip_prefix("pr-") {
        return (format!("pr{x}"), None);
    }
    if let Some(n) = clean.strip_prefix("prIII-") {
        // Figure 1 key: PR-III cells "lens6-7, 84, 101, 110, 113, 114".
        return match n {
            "6" | "7" => (format!("lens{n}"), None),
            _ => (n.to_string(), None),
        };
    }
    if let Some(n) = clean.strip_prefix("mt") {
        return (format!("midtail{n}"), None);
    }
    (clean.to_string(), None)
}

fn class_of_fig3(t: &str) -> (&'static str, Group) {
    let t = t.trim();
    match t {
        "PR (I)" => ("PR-I", Group::Sensory),
        "PR (II)" => ("PR-II", Group::Sensory),
        "PR (III)" => ("PR-III", Group::Sensory),
        "Antenna" => ("Ant", Group::Sensory),
        "Coronet" => ("Cor", Group::Sensory),
        "cor-ass BVIN" | "BVIN" => ("BVIN", Group::Inter),
        "PNIN" | "PBV PNIN" => ("PNIN", Group::Inter),
        "pr-AMG RN" => ("prAMG-RN", Group::Inter),
        "prRN" => ("prRN", Group::Inter),
        "Bipolar prIN" => ("BPIN", Group::Inter),
        "nonsensory RN" | "non-sensory RN" => ("RN2", Group::Inter),
        "aaIN" => ("aaIN", Group::Inter),
        "Eminens1" | "Eminens2" => ("Em", Group::Inter),
        "pr-cor RN" => ("prCor-RN", Group::Inter),
        "AntRN" => ("AntRN", Group::Inter),
        "pr-BTN RN" => ("prBTN-RN", Group::Inter),
        "PNRN" => ("PNRN", Group::Inter),
        "Neck" => ("NeckN", Group::Inter),
        "Ambiguous" => ("ambiguous", Group::Inter),
        "ACIN" => ("ACIN", Group::Inter),
        "AMG" => ("AMG", Group::Inter),
        "ddN" => ("ddN", Group::Inter),
        "MGIN" => ("MGIN", Group::Inter),
        "MN" => ("MN", Group::Motor),
        "Midtail neuron" => ("MTN", Group::Inter),
        "PMGN" => ("PMGN", Group::Inter),
        "trIN" => ("trIN", Group::Inter),
        _ if t.starts_with("vacIN") => ("vacIN", Group::Inter),
        "lens cell" => ("lens", Group::Inter),
        _ => ("unclassified", Group::Inter),
    }
}

/// Classes of cells absent from Figure 3 (PNS and unlisted cells), from the
/// Figure 1 cell-type key.
fn class_of_label(id: &str) -> (&'static str, Group, String, Option<char>) {
    let rten_left = ["pns1", "pns2", "pns13", "pns3", "pns4", "pns12"];
    let rten_right = ["pns5", "pns6", "pns9", "pns7", "pns10", "pns11"];
    if id.starts_with("pns") {
        let side = if rten_left.contains(&id) {
            Some('L')
        } else if rten_right.contains(&id) {
            Some('R')
        } else {
            None
        };
        return (
            "RTEN",
            Group::Sensory,
            "rostral trunk epidermal neuron (Figure 1 key)".into(),
            side,
        );
    }
    if id.starts_with("ATEN") {
        return (
            "aATEN",
            Group::Sensory,
            "anterior apical trunk epidermal neuron".into(),
            None,
        );
    }
    match id {
        "pna" | "pnb" | "pnc" | "pnf" => {
            return (
                "pATEN",
                Group::Sensory,
                "posterior apical trunk epidermal neuron".into(),
                None,
            );
        }
        "pnh" | "pnu" | "pnx" | "pnz" => {
            return (
                "DCEN",
                Group::Sensory,
                "dorsal caudal epidermal neuron".into(),
                None,
            );
        }
        "pnw" => {
            return (
                "PNS",
                Group::Sensory,
                "peripheral neuron not in the Figure 1 key".into(),
                None,
            );
        }
        "138" => {
            return (
                "prIN",
                Group::Inter,
                "prIN/antIN (Figure 1 key; not in Figure 3)".into(),
                None,
            );
        }
        _ => {}
    }
    if id.starts_with("BTN") {
        return (
            "BTN",
            Group::Sensory,
            "bipolar tail neuron (sensory/interneuron)".into(),
            None,
        );
    }
    if id.starts_with("midtail") {
        return ("MTN", Group::Inter, "midtail neuron".into(), None);
    }
    if id.starts_with("aaIN") {
        return (
            "aaIN",
            Group::Inter,
            "anaxonal arborizing neuron".into(),
            None,
        );
    }
    (
        "unclassified",
        Group::Inter,
        "not in Figure 3 or the Figure 1 key".into(),
        None,
    )
}

fn coarse_region(class: &str, fig3_region: &str) -> String {
    let r = fig3_region.to_ascii_lowercase();
    match class {
        "RTEN" | "aATEN" | "pATEN" => "PNS-trunk".into(),
        "DCEN" | "PNS" | "BTN" => "PNS-tail".into(),
        "Muscle" => "tail-muscle".into(),
        _ if r.contains("mg") => "MG".into(),
        _ if r.contains("cnc") => "CNC".into(),
        _ if r.contains("neck") => "neck".into(),
        _ if r.contains("bv")
            || r.contains("lens")
            || r.contains("coronet")
            || r.contains("group") =>
        {
            "BV".into()
        }
        "MN" | "MGIN" | "AMG" | "ddN" | "ACIN" | "PMGN" => "MG".into(),
        "MTN" => "CNC".into(),
        _ if fig3_region.is_empty() => "unknown".into(),
        _ => "BV".into(),
    }
}

/// Transmitter assignment from Kourakis et al. (2019), with the evidence.
fn transmitter(id: &str, class: &str) -> (Transmitter, String) {
    use Transmitter::*;
    let k = "Kourakis2019";
    let cell = |t: Transmitter, why: &str| (t, format!("{k} cell: {why}"));
    let cls = |t: Transmitter, why: &str| (t, format!("{k} class: {why}"));
    match (id, class) {
        ("pr9", _) => cell(Gaba, "PR-9 VGAT only (photoreceptor registration)"),
        ("pr10", _) => cell(
            GabaGlutamate,
            "PR-10 VGAT and VGLUT (photoreceptor registration)",
        ),
        (_, "PR-I") => cls(
            Glutamate,
            "PR-Is exclusively glutamatergic except PR-9/PR-10",
        ),
        ("prb" | "pre", _) => cell(Gaba, "the two VGAT-only PR-IIs (PR-b, PR-e)"),
        (_, "PR-II") => cls(
            Gaba,
            "PR-IIs VGAT-positive, a subset co-expressing VGLUT (GABAergic in the dimming circuit model)",
        ),
        (_, "Ant") => cell(Glutamate, "VGLUT in the two otolith antenna cells"),
        (_, "RTEN" | "aATEN" | "pATEN" | "DCEN") => {
            cls(Glutamate, "VGLUT-expressing epidermal sensory neurons")
        }
        (_, "Em") => cls(Gaba, "eminens cells VGAT"),
        (_, "prRN") => cls(
            Acetylcholine,
            "VACHT/AMPAR-positive relay neurons identified as prRNs",
        ),
        (_, "prAMG-RN") => cls(
            Gaba,
            "pr-AMG RNs predicted primarily GABAergic (5 of 8 VGAT, 2 VACHT, 157 unresolved): class majority",
        ),
        (_, "AntRN") => cls(Gaba, "8 of 10 AntRNs predicted VGAT: class majority"),
        ("AMG5", _) => cell(Acetylcholine, "AMG5 VACHT"),
        ("AMG1" | "AMG2" | "AMG3" | "AMG4" | "AMG6" | "AMG7", _) => {
            cell(Gaba, "AMGs 1-4, 6, 7 VGAT")
        }
        (_, "MN") => cls(
            Acetylcholine,
            "motor neurons cholinergic (VACHT; Takamura et al.)",
        ),
        (_, "MGIN" | "ddN") => cls(
            Acetylcholine,
            "VACHT block of ventral MG (MNs, ddNs, MGINs)",
        ),
        (_, "ACIN") => cls(Glycine, "ACINs glycinergic (Nishino et al. 2010; VGAT)"),
        _ => (Unknown, "not assigned by Kourakis2019".into()),
    }
}

fn side_of(fig3_side: &str, id: &str) -> Option<char> {
    let s = fig3_side.trim().to_ascii_uppercase();
    if s.contains('L') {
        Some('L')
    } else if s.contains('R') {
        Some('R')
    } else if s.contains('M') {
        Some('M')
    } else if id.ends_with('L') && id.len() > 2 {
        Some('L')
    } else if id.ends_with('R') && id.len() > 2 {
        Some('R')
    } else {
        None
    }
}

fn num(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || t == "-" {
        return None;
    }
    t.parse::<f64>().ok().filter(|x| x.is_finite())
}

/// Read and reconcile the three workbooks.
pub fn read(raw: &std::path::Path) -> Result<Connectome, String> {
    let chem_sheets = load(&raw.join("elife-16962-fig16-data1-v1.xlsx"))?;
    let gap_sheets = load(&raw.join("elife-16962-fig16-data2-v1.xlsx"))?;
    let fig3 = load(&raw.join("elife-16962-fig3-data1-v1.xlsx"))?;
    let chem_sheet = chem_sheets
        .first()
        .ok_or("chemical workbook has no sheet")?;
    let gap_sheet = gap_sheets.first().ok_or("gap workbook has no sheet")?;
    let summary = fig3
        .iter()
        .find(|s| s.name == "Sheet1")
        .ok_or("Figure 3 workbook has no Sheet1")?;

    let mut notes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut excluded = Vec::new();
    let (crows, ccols, centries) = matrix(chem_sheet)?;
    let (grows, gcols, gentries) = matrix(gap_sheet)?;
    let not_cell = |s: &str| NOT_CELLS.contains(&s);

    // Chemical edges (keep muscle columns; drop totals and basal lamina).
    let mut chemical = BTreeMap::new();
    let mut autapses = Vec::new();
    let mut bm_depth = 0.0;
    let mut bm_edges = 0usize;
    for ((pre, post), d) in &centries {
        if pre == "Total" || post == "Total" {
            continue;
        }
        if post == "bm" || post == "bm-noto" {
            bm_depth += d;
            bm_edges += 1;
            continue;
        }
        if not_cell(pre) || not_cell(post) {
            excluded.push(format!("chemical {pre}->{post} ({d} um): not a cell"));
            continue;
        }
        if pre == post {
            autapses.push((pre.clone(), *d));
            continue;
        }
        chemical.insert((pre.clone(), post.clone()), *d);
    }
    excluded.push(format!(
        "chemical: {bm_edges} entries onto basal lamina (bm, bm-noto; {bm_depth:.2} um) are not cell-to-cell and are left out"
    ));

    // Electrical: alias labels, symmetrise (sum both listed orders).
    let mut electrical: BTreeMap<(String, String), f64> = BTreeMap::new();
    let mut gap_self = Vec::new();
    let mut seen_order: BTreeMap<(String, String), f64> = BTreeMap::new();
    let mut gap_both_orders = Vec::new();
    for ((a0, b0), d) in &gentries {
        if a0 == "Grand Total" || b0 == "Grand Total" {
            continue;
        }
        let (a, b) = (gap_alias(a0, &mut notes), gap_alias(b0, &mut notes));
        if not_cell(&a) || not_cell(&b) {
            excluded.push(format!(
                "electrical {a0}-{b0} ({d} um): not a neuron (ependymal/other)"
            ));
            continue;
        }
        if a == b {
            gap_self.push((a.clone(), *d));
            continue;
        }
        let key = if a < b {
            (a.clone(), b.clone())
        } else {
            (b.clone(), a.clone())
        };
        if let Some(prev) = seen_order.get(&key) {
            gap_both_orders.push((key.0.clone(), key.1.clone(), *prev, *d));
        }
        seen_order.insert(key.clone(), *d);
        *electrical.entry(key).or_insert(0.0) += d;
    }

    // Cell universe: every labelled cell of either matrix.
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for s in crows.iter().chain(ccols.iter()) {
        if !not_cell(s) {
            ids.insert(s.clone());
        }
    }
    for s in grows.iter().chain(gcols.iter()) {
        let a = gap_alias(s, &mut notes);
        if !not_cell(&a) {
            ids.insert(a);
        }
    }

    // Figure 3 metadata by canonical label.
    struct Meta {
        source_type: String,
        side: String,
        region: String,
        cilium: String,
        pos: Option<[f64; 3]>,
    }
    let mut meta: BTreeMap<String, Meta> = BTreeMap::new();
    for r in 2..summary.rows() {
        let raw_id = summary.get(r, 0);
        if raw_id.trim().is_empty() {
            continue;
        }
        let (id, note) = fig3_alias(raw_id);
        if let Some(n) = note {
            notes.entry(id.clone()).or_default().push(n);
        }
        let pos = match (
            num(summary.get(r, 6)),
            num(summary.get(r, 7)),
            num(summary.get(r, 5)),
        ) {
            (Some(x), Some(y), Some(z)) => Some([x, y, z]),
            _ => None,
        };
        meta.insert(
            id,
            Meta {
                source_type: summary.get(r, 1).trim().to_string(),
                side: summary.get(r, 3).to_string(),
                region: summary.get(r, 4).trim().to_string(),
                cilium: summary.get(r, 2).trim().to_string(),
                pos,
            },
        );
    }

    let mut cells = Vec::new();
    for id in &ids {
        if MUSCLES.contains(&id.as_str()) {
            cells.push(Cell {
                id: id.clone(),
                class: "Muscle".into(),
                source_type: "muscle (pooled column)".into(),
                group: Group::Muscle,
                region: "tail-muscle".into(),
                side: Some(if id.starts_with("mul") { 'L' } else { 'R' }),
                position: None,
                cilium: String::new(),
                in_fig3: false,
                transmitter: Transmitter::Unknown,
                transmitter_source: "postsynaptic only".into(),
                notes: vec!["pooled left/right tail muscle column of the chemical matrix".into()],
            });
            continue;
        }
        let (class, group, source_type, side, region, cilium, pos, in_fig3) = match meta.get(id) {
            Some(m) => {
                let (c, g) = class_of_fig3(&m.source_type);
                (
                    c.to_string(),
                    g,
                    m.source_type.clone(),
                    side_of(&m.side, id),
                    coarse_region(c, &m.region),
                    m.cilium.clone(),
                    m.pos,
                    true,
                )
            }
            None => {
                let (c, g, why, side) = class_of_label(id);
                let side = side.or_else(|| side_of("", id));
                (
                    c.to_string(),
                    g,
                    why,
                    side,
                    coarse_region(c, ""),
                    String::new(),
                    None,
                    false,
                )
            }
        };
        let (t, why) = transmitter(id, &class);
        let mut n = notes.remove(id).unwrap_or_default();
        if id == "13" {
            n.push("Figure 3 lists cell 13 (anterior BV) at Z = 72 um, out of line with its region; used as given".into());
        }
        cells.push(Cell {
            id: id.clone(),
            class,
            source_type,
            group,
            region,
            side,
            position: pos,
            cilium,
            in_fig3,
            transmitter: t,
            transmitter_source: why,
            notes: n,
        });
    }
    for (id, n) in notes {
        excluded.push(format!(
            "note for a label absent from the matrices: {id}: {}",
            n.join("; ")
        ));
    }
    for id in meta.keys() {
        if !ids.contains(id) {
            excluded.push(format!(
                "Figure 3 cell {id} has no synapse or gap junction in either matrix (not a network node)"
            ));
        }
    }
    Ok(Connectome {
        cells,
        chemical,
        electrical,
        excluded,
        autapses,
        gap_self,
        gap_both_orders,
    })
}

impl Connectome {
    pub fn cell(&self, id: &str) -> Option<&Cell> {
        self.cells.iter().find(|c| c.id == id)
    }
}
