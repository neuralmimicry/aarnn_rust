// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Local model library: a catalogue of what the user has brought in or
//! built, with facets for filtering.
//!
//! Sources: a library directory (`AARNN_LIBRARY_DIR`, default
//! `~/.local/share/aarnn/library`) holding network snapshots, SONATA
//! circuits (`circuit_config.json`), morphologies (SWC/ASC/H5), NMODL
//! mechanisms (`.mod`) and recordings (`.nwb`); plus networks the GUI has
//! open (live runner, web workspaces). Licence and attribution come from the
//! data itself (`connectome_labels`, SONATA config metadata) or a provenance
//! sidecar (`<file>.provenance.json`, `provenance.json` in the directory)
//! and are shown with every entry.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::network::{NodeTable, Population};

/// What an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Network,
    SonataCircuit,
    Morphology,
    IonChannelModel,
    Recording,
}

impl EntryKind {
    pub const ALL: [EntryKind; 5] = [
        EntryKind::Network,
        EntryKind::SonataCircuit,
        EntryKind::Morphology,
        EntryKind::IonChannelModel,
        EntryKind::Recording,
    ];

    pub fn label(self) -> &'static str {
        match self {
            EntryKind::Network => "AARNN network",
            EntryKind::SonataCircuit => "SONATA circuit",
            EntryKind::Morphology => "morphology",
            EntryKind::IonChannelModel => "ion-channel model (NMODL)",
            EntryKind::Recording => "recording (NWB)",
        }
    }
}

/// One catalogue entry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LibraryEntry {
    /// Stable id (hash of the source key).
    pub id: String,
    pub kind: Option<EntryKind>,
    pub name: String,
    /// `library`, `workspace:<id>`, `live`.
    pub source: String,
    /// Path relative to the library root (library entries only).
    pub path: Option<String>,
    pub bytes: u64,
    pub modified_unix: Option<u64>,
    pub species: Option<String>,
    pub neurons: Option<u64>,
    pub connections: Option<u64>,
    pub regions: BTreeMap<String, u64>,
    pub cell_types: BTreeMap<String, u64>,
    pub etypes: BTreeMap<String, u64>,
    pub topology: BTreeMap<String, u64>,
    pub licence: Option<String>,
    pub attribution: Option<String>,
    pub provenance: Option<Value>,
    /// Kind-specific details (circuit summary, morphometrics headline,
    /// NMODL header, network config facts).
    pub detail: Value,
    pub error: Option<String>,
    /// Network inputs and outputs (sensory, output cells), for Embody.
    #[serde(default)]
    pub io: Option<[u64; 2]>,
}

/// Library filter (all set fields must match).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryFilter {
    pub text: String,
    pub kind: Option<EntryKind>,
    pub species: Option<String>,
    pub region: Option<String>,
    pub cell_type: Option<String>,
    pub topology: Option<String>,
}

/// Facet counts for the filter controls.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Facets {
    pub kinds: BTreeMap<String, u64>,
    pub species: BTreeMap<String, u64>,
    pub regions: BTreeMap<String, u64>,
    pub cell_types: BTreeMap<String, u64>,
    pub topology: BTreeMap<String, u64>,
}

/// `$AARNN_LIBRARY_DIR`, else `$XDG_DATA_HOME/aarnn/library`, else
/// `~/.local/share/aarnn/library`.
pub fn default_library_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("AARNN_LIBRARY_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(p) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(p).join("aarnn").join("library");
    }
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".local/share/aarnn/library"))
        .unwrap_or_else(|| PathBuf::from("data/library"))
}

fn stable_id(key: &str) -> String {
    let h = Sha256::digest(key.as_bytes());
    hex::encode(&h[..8])
}

fn modified(p: &Path) -> Option<u64> {
    std::fs::metadata(p)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Licence/attribution from a provenance object (several spellings).
fn licence_from(v: &Value) -> (Option<String>, Option<String>) {
    let lic = ["licence", "license"]
        .iter()
        .find_map(|k| v.get(*k))
        .or_else(|| v.get("attribution").and_then(|a| a.get("license_label")))
        .and_then(|l| match l {
            Value::String(s) => Some(s.clone()),
            o => o
                .get("label")
                .or_else(|| o.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    let att = ["attribution", "notice", "notice_text", "credit", "citation"]
        .iter()
        .find_map(|k| v.get(*k))
        .and_then(|a| match a {
            Value::String(s) => Some(s.clone()),
            o => o
                .get("notice_text")
                .or_else(|| o.get("credit"))
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    (lic, att)
}

/// Provenance sidecar of `path`: `<file>.provenance.json`, else
/// `provenance.json` / `obi_provenance.json` in its directory.
pub fn sidecar(path: &Path) -> Option<Value> {
    let mut cands = vec![PathBuf::from(format!("{}.provenance.json", path.display()))];
    if let Some(d) = path.parent() {
        cands.push(d.join("provenance.json"));
        cands.push(d.join("obi_provenance.json"));
    }
    cands.into_iter().filter(|c| c != path).find_map(|c| {
        let m = std::fs::metadata(&c).ok()?;
        if m.len() > 4 << 20 {
            return None;
        }
        serde_json::from_slice(&std::fs::read(&c).ok()?).ok()
    })
}

fn apply_provenance(e: &mut LibraryEntry, v: &Value) {
    let (l, a) = licence_from(v);
    if e.licence.is_none() {
        e.licence = l;
    }
    if e.attribution.is_none() {
        e.attribution = a;
    }
    if e.species.is_none() {
        e.species = v
            .get("species")
            .and_then(|s| s.as_str().or_else(|| s.get("name").and_then(Value::as_str)))
            .map(str::to_string);
    }
    e.provenance = Some(v.clone());
}

/// Entry for an open or saved network from its node table.
pub fn entry_for_network(
    name: &str,
    source: &str,
    table: &NodeTable,
    connections: Option<u64>,
) -> LibraryEntry {
    let mut e = LibraryEntry {
        id: stable_id(&format!("{source}:{name}")),
        kind: Some(EntryKind::Network),
        name: name.into(),
        source: source.into(),
        species: table.meta.species.clone(),
        neurons: Some(table.len() as u64),
        connections,
        licence: table.meta.licence.clone(),
        attribution: table.meta.attribution.clone(),
        io: Some([
            table
                .range(Population::Sensory)
                .map_or(0, |r| r.len() as u64),
            table
                .range(Population::Output)
                .map_or(0, |r| r.len() as u64),
        ]),
        ..Default::default()
    };
    for n in &table.nodes {
        if let Some(r) = &n.region {
            *e.regions.entry(r.clone()).or_default() += 1;
        }
        if let Some(t) = n.cell_type() {
            *e.cell_types.entry(t.to_string()).or_default() += 1;
        }
        if let Some(t) = &n.etype {
            *e.etypes.entry(t.clone()).or_default() += 1;
        }
        if let Some(t) = &n.topology {
            *e.topology.entry(t.clone()).or_default() += 1;
        }
    }
    e.detail = json!({
        "profile": table.meta.profile,
        "dataset": table.meta.dataset,
        "hidden_layers": table.meta.hidden_layers,
        "populations": table.populations.iter().map(|p| json!({"population": p.0.label(), "count": p.2})).collect::<Vec<_>>(),
        "depth": table.meta.depth,
        "step": table.meta.step,
        "labels": table.meta.label_keys,
    });
    e
}

/// Largest snapshot fully decoded while scanning (larger ones are
/// summarised from metadata and labels only).
pub const FULL_DECODE_MAX_BYTES: u64 = 256 << 20;

fn network_entry(root: &Path, path: &Path) -> Option<LibraryEntry> {
    let bytes = std::fs::metadata(path).ok()?.len();
    let rel = path
        .strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string();
    let name = path.file_stem()?.to_string_lossy().into_owned();
    if bytes <= FULL_DECODE_MAX_BYTES {
        let raw = std::fs::read_to_string(path).ok()?;
        if !(raw.contains("\"w_in\"") && raw.contains("\"net\"")) {
            return None;
        }
        let (snap, labels) = super::network::decode_snapshot(&raw).ok()?;
        let table = super::network::node_table_from_snapshot(&snap, labels.as_ref());
        let conns = super::network::snapshot_matrices(&snap)
            .iter()
            .filter(|(k, _)| !k.is_electrical())
            .map(|(_, v)| v.iter().filter(|w| **w != 0.0).count() as u64)
            .sum();
        let mut e = entry_for_network(&name, "library", &table, Some(conns));
        e.id = stable_id(&format!("library:{rel}"));
        e.path = Some(rel);
        e.bytes = bytes;
        e.modified_unix = modified(path);
        return Some(e);
    }
    let meta = crate::runner::decode_snapshot_metadata_from_path(path).ok()?;
    let labels = {
        let f = std::fs::File::open(path).ok()?;
        #[derive(Deserialize)]
        struct LabelsOnly {
            #[serde(default)]
            connectome_labels: Option<Value>,
        }
        serde_json::from_reader::<_, LabelsOnly>(std::io::BufReader::with_capacity(1 << 20, f))
            .ok()
            .and_then(|l| l.connectome_labels)
    };
    let hidden: u64 = meta
        .hidden_weight_shapes
        .iter()
        .filter(|(r, c)| r == c)
        .map(|(r, _)| *r as u64)
        .sum();
    let mut e = LibraryEntry {
        id: stable_id(&format!("library:{rel}")),
        kind: Some(EntryKind::Network),
        name,
        source: "library".into(),
        path: Some(rel),
        bytes,
        modified_unix: modified(path),
        neurons: Some(meta.input_cols as u64 + hidden + meta.output_rows as u64),
        io: Some([meta.input_cols as u64, meta.output_rows as u64]),
        detail: json!({"note": "large snapshot: summarised from metadata; open it for analytics", "hidden_layers": meta.net.num_hidden_layers}),
        ..Default::default()
    };
    if let Some(l) = labels {
        let (lic, att) = licence_from(&l);
        e.licence = lic;
        e.attribution = att;
        e.species = l.get("species").and_then(Value::as_str).map(str::to_string);
    }
    Some(e)
}

fn sonata_entry(root: &Path, cfg: &Path) -> LibraryEntry {
    let dir = cfg.parent().unwrap_or(root);
    let rel = cfg.strip_prefix(root).unwrap_or(cfg).display().to_string();
    let mut e = LibraryEntry {
        id: stable_id(&format!("library:{rel}")),
        kind: Some(EntryKind::SonataCircuit),
        name: dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "circuit".into()),
        source: "library".into(),
        path: Some(rel),
        modified_unix: modified(cfg),
        ..Default::default()
    };
    match aarnn_sonata::inspect(cfg) {
        Ok(sum) => {
            let mut neurons = 0;
            let mut edges = 0;
            for p in &sum.populations {
                if p.kind == "nodes" {
                    neurons += p.rows;
                } else {
                    edges += p.rows;
                }
            }
            e.neurons = Some(neurons);
            e.connections = Some(edges);
            if let Some(m) = &sum.metadata {
                apply_provenance(&mut e, m);
                e.provenance = None;
            }
            e.detail = serde_json::to_value(&sum).unwrap_or(Value::Null);
        }
        Err(err) => e.error = Some(format!("{err:#}")),
    }
    e.bytes = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|d| d.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0);
    e
}

fn morphology_entry(root: &Path, path: &Path) -> LibraryEntry {
    let rel = path
        .strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string();
    let mut e = LibraryEntry {
        id: stable_id(&format!("library:{rel}")),
        kind: Some(EntryKind::Morphology),
        name: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        source: "library".into(),
        path: Some(rel),
        bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        modified_unix: modified(path),
        ..Default::default()
    };
    let hints = super::morph::TopologyHints::default();
    match super::morph::analyse_file(path, &hints, 1) {
        Ok((_, r)) => {
            e.topology.insert(r.inference.class.name().to_string(), 1);
            e.neurons = Some(1);
            e.detail = json!({
                "format": r.format,
                "topology": r.inference.class.name(),
                "confidence": r.inference.confidence,
                "soma_on_path": r.inference.soma_on_path,
                "total_length_um": r.metrics.total_length_um,
                "sections": r.metrics.sections,
                "stems": r.metrics.stems,
                "max_branch_order": r.metrics.max_branch_order,
            });
        }
        Err(err) => e.error = Some(format!("{err:#}")),
    }
    e
}

/// NMODL header: suffix, ions, RANGE/GLOBAL names and PARAMETER values
/// with units.
pub fn parse_nmodl_header(text: &str) -> Value {
    // Strip comments: `: ...` lines and COMMENT ... ENDCOMMENT blocks.
    let mut clean = String::new();
    let mut in_comment = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("COMMENT") {
            in_comment = true;
            continue;
        }
        if t.starts_with("ENDCOMMENT") {
            in_comment = false;
            continue;
        }
        if in_comment {
            continue;
        }
        let l = line.split(':').next().unwrap_or("");
        clean.push_str(l);
        clean.push('\n');
    }
    let block = |name: &str| -> Option<String> {
        let start = clean.find(name)?;
        let open = start + clean[start..].find('{')?;
        let mut depth = 0;
        for (i, ch) in clean[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(clean[open + 1..open + i].to_string());
                    }
                }
                _ => {}
            }
        }
        None
    };
    let mut suffix = None;
    let mut ions = Vec::new();
    let mut range = Vec::new();
    let mut global = Vec::new();
    let mut nonspecific = Vec::new();
    if let Some(nb) = block("NEURON") {
        for line in nb.lines() {
            let toks: Vec<&str> = line
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .collect();
            match toks.first().copied() {
                Some("SUFFIX") | Some("POINT_PROCESS") => {
                    suffix = toks.get(1).map(|s| s.to_string());
                }
                Some("USEION") => ions.push(toks[1..].join(" ")),
                Some("RANGE") => range.extend(toks[1..].iter().map(|s| s.to_string())),
                Some("GLOBAL") => global.extend(toks[1..].iter().map(|s| s.to_string())),
                Some("NONSPECIFIC_CURRENT") => {
                    nonspecific.extend(toks[1..].iter().map(|s| s.to_string()))
                }
                _ => {}
            }
        }
    }
    let mut params = Vec::new();
    if let Some(pb) = block("PARAMETER") {
        for line in pb.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            let (lhs, unit) = match (l.find('('), l.rfind(')')) {
                (Some(a), Some(b)) if b > a => (&l[..a], Some(l[a + 1..b].trim().to_string())),
                _ => (l, None),
            };
            let mut kv = lhs.splitn(2, '=');
            let name = kv.next().unwrap_or("").trim().to_string();
            let value = kv.next().map(|v| v.trim().to_string());
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                params.push(json!({"name": name, "value": value, "unit": unit}));
            }
        }
    }
    json!({
        "suffix": suffix,
        "useion": ions,
        "range": range,
        "global": global,
        "nonspecific_current": nonspecific,
        "parameters": params,
    })
}

fn simple_entry(root: &Path, path: &Path, kind: EntryKind) -> LibraryEntry {
    let rel = path
        .strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string();
    let mut e = LibraryEntry {
        id: stable_id(&format!("library:{rel}")),
        kind: Some(kind),
        name: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        source: "library".into(),
        path: Some(rel),
        bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        modified_unix: modified(path),
        ..Default::default()
    };
    if kind == EntryKind::IonChannelModel
        && e.bytes < 2 << 20
        && let Ok(t) = std::fs::read_to_string(path)
    {
        e.detail = parse_nmodl_header(&t);
    }
    if kind == EntryKind::Recording {
        e.detail = json!({"note": "NWB recording; trace comparison is phase g"});
    }
    e
}

/// Scan options.
#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub max_depth: usize,
    pub max_entries: usize,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            max_depth: 4,
            max_entries: 5000,
        }
    }
}

/// Scan a library directory. SONATA circuit directories are one entry
/// (their files are not listed separately).
pub fn scan_dir(root: &Path, opts: &ScanOptions) -> Vec<LibraryEntry> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = Vec::new();
        let mut subdirs = Vec::new();
        for d in rd.flatten() {
            let p = d.path();
            let name = d.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "target" {
                continue;
            }
            let Ok(ft) = d.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                subdirs.push(p);
            } else if ft.is_file() {
                files.push(p);
            }
        }
        files.sort();
        if let Some(cfg) = files
            .iter()
            .find(|f| f.file_name().is_some_and(|n| n == "circuit_config.json"))
        {
            let mut e = sonata_entry(root, cfg);
            if let Some(p) = sidecar(cfg) {
                apply_provenance(&mut e, &p);
            }
            out.push(e);
            continue;
        }
        for f in files {
            if out.len() >= opts.max_entries {
                return out;
            }
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if name.ends_with(".provenance.json")
                || name.ends_with(super::sonata_ops::REPORT_SUFFIX)
                || name == "provenance.json"
                || name == "obi_provenance.json"
                || name.ends_with(".part")
            {
                continue;
            }
            let ext = f
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let entry = match ext.as_str() {
                "json" => network_entry(root, &f),
                "swc" | "asc" => Some(morphology_entry(root, &f)),
                "h5" => {
                    let e = morphology_entry(root, &f);
                    e.error.is_none().then_some(e)
                }
                "mod" => Some(simple_entry(root, &f, EntryKind::IonChannelModel)),
                "nwb" => Some(simple_entry(root, &f, EntryKind::Recording)),
                _ => None,
            };
            if let Some(mut e) = entry {
                if let Some(p) = sidecar(&f) {
                    apply_provenance(&mut e, &p);
                }
                out.push(e);
            }
        }
        if depth < opts.max_depth {
            subdirs.sort();
            for s in subdirs.into_iter().rev() {
                stack.push((s, depth + 1));
            }
        }
    }
    out
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

/// Entries matching `f`.
pub fn filter<'a>(entries: &'a [LibraryEntry], f: &LibraryFilter) -> Vec<&'a LibraryEntry> {
    entries
        .iter()
        .filter(|e| {
            (f.text.trim().is_empty()
                || contains_ci(&e.name, f.text.trim())
                || e.path
                    .as_deref()
                    .is_some_and(|p| contains_ci(p, f.text.trim())))
                && f.kind.is_none_or(|k| e.kind == Some(k))
                && f.species
                    .as_deref()
                    .is_none_or(|s| e.species.as_deref().is_some_and(|x| contains_ci(x, s)))
                && f.region
                    .as_deref()
                    .is_none_or(|r| e.regions.contains_key(r))
                && f.cell_type
                    .as_deref()
                    .is_none_or(|t| e.cell_types.contains_key(t))
                && f.topology
                    .as_deref()
                    .is_none_or(|t| e.topology.contains_key(t))
        })
        .collect()
}

/// Facet counts (entries per value; cell counts for regions/types/topology).
pub fn facets(entries: &[LibraryEntry]) -> Facets {
    let mut f = Facets::default();
    for e in entries {
        if let Some(k) = e.kind {
            *f.kinds.entry(k.label().to_string()).or_default() += 1;
        }
        if let Some(s) = &e.species {
            *f.species.entry(s.clone()).or_default() += 1;
        }
        for (m, src) in [
            (&mut f.regions, &e.regions),
            (&mut f.cell_types, &e.cell_types),
            (&mut f.topology, &e.topology),
        ] {
            for (k, v) in src {
                *m.entry(k.clone()).or_default() += *v;
            }
        }
    }
    f
}

/// Resolve a library-relative path safely (no absolute paths, no `..`).
pub fn resolve(root: &Path, rel: &str) -> Option<PathBuf> {
    let p = Path::new(rel);
    if rel.is_empty() || rel.contains('\0') {
        return None;
    }
    let mut out = root.to_path_buf();
    for c in p.components() {
        match c {
            std::path::Component::Normal(s) => out.push(s),
            _ => return None,
        }
    }
    Some(out)
}

/// Find the reconstruction of a cell's `morphology` attribute under `root`:
/// `<name>` or `<name>.{swc,asc,h5}` directly under `root` or under its
/// `morphologies/`, `morphology/`, `swc/`, `ascii/` or `h5v1/` folders.
/// Names with path components that leave `root` are refused.
pub fn find_morphology(root: &Path, name: &str) -> Option<PathBuf> {
    let name = name.trim();
    if name.is_empty() || name.starts_with('/') || name.split(['/', '\\']).any(|c| c == "..") {
        return None;
    }
    let dirs = ["", "morphologies", "morphology", "swc", "ascii", "h5v1"];
    let has_ext = ["swc", "asc", "h5"].iter().any(|e| {
        Path::new(name)
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case(e))
    });
    for d in dirs {
        let base = if d.is_empty() {
            root.to_path_buf()
        } else {
            root.join(d)
        };
        if has_ext {
            let p = base.join(name);
            if p.is_file() {
                return Some(p);
            }
            continue;
        }
        for e in ["swc", "asc", "h5"] {
            let p = base.join(format!("{name}.{e}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}
