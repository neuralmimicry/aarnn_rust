// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The lossless circuit store (`aarnn-sonata-store-v1`).
//!
//! Everything a SONATA circuit holds is kept here with its type: the
//! configurations as JSON, the type tables cell by cell, every HDF5 file as a
//! typed tree (all populations, groups, `@library` enumerations,
//! `dynamics_params`, indices and attributes, unknown extension columns
//! included), the component files (dynamics JSON, HOC/NeuroML templates,
//! NMODL mechanisms) and every referenced morphology (lossless source plus
//! typed section tree). The store travels inside AARNN network snapshots
//! (`connectome_labels.sonata_store`) and [`CircuitStore::export`] writes it
//! back as a SONATA circuit, so import -> AARNN -> export keeps every value.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::csv::CsvTable;
use crate::h5::{self, H5Group};
use crate::morph::{MorphSource, MorphologyRecord};
use crate::table::{Kind, TableView};

pub const STORE_SCHEMA: &str = "aarnn-sonata-store-v1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredJson {
    pub rel_path: String,
    pub value: Value,
    /// The file as written (exported byte for byte; JSON numbers would
    /// otherwise pass through a float parser).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl StoredJson {
    fn same(&self, other: &StoredJson) -> bool {
        self.rel_path == other.rel_path
            && match (&self.text, &other.text) {
                (Some(a), Some(b)) => a == b,
                _ => self.value == other.value,
            }
    }

    fn bytes(&self) -> Result<Vec<u8>> {
        Ok(match &self.text {
            Some(t) => t.clone().into_bytes(),
            None => serde_json::to_string_pretty(&self.value)?.into_bytes(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredText {
    pub rel_path: String,
    /// `hoc`, `nml`, `mod`, `txt`, ...
    pub kind: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredH5 {
    pub rel_path: String,
    /// `nodes` or `edges`.
    pub kind: String,
    /// The type table configured with this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub types_csv: Option<String>,
    /// Population name -> declared type (circuit config `populations`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub declared: BTreeMap<String, String>,
    pub root: H5Group,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileProvenance {
    pub rel_path: String,
    pub bytes: u64,
    /// SHA-256 of the source file (None above the hashing size limit).
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PopulationSelection {
    pub name: String,
    /// `nodes` or `edges`.
    pub kind: String,
    pub rel_path: String,
    pub total: u64,
    pub selected: u64,
    /// Source node ids (nodes) or edge ids (edges) of the stored rows, when
    /// a subset was taken (stored ids are renumbered 0..n as SONATA needs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ids: Option<Vec<u64>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SelectionRecord {
    pub whole_circuit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_set: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sphere_um: Option<([f64; 3], f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cells: Option<usize>,
    pub populations: Vec<PopulationSelection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CircuitStore {
    pub schema: String,
    /// Directory names above the circuit's base directory (innermost last),
    /// so an export can recreate `../shared_components`-style layouts.
    pub base_tail: Vec<String>,
    /// The configuration file, relative to the base directory.
    pub config_rel_path: String,
    pub circuit_config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_config_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulation_config: Option<StoredJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_sets: Option<StoredJson>,
    pub h5_files: Vec<StoredH5>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub csv_files: Vec<CsvTable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub json_files: Vec<StoredJson>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_files: Vec<StoredText>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub morphologies: Vec<MorphologyRecord>,
    pub selection: SelectionRecord,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provenance: Vec<FileProvenance>,
    /// Topology inferred from each morphology (derived from the stored
    /// data, so not part of the round-trip comparison).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topologies: Vec<crate::topology::TopologyRecord>,
    /// Ion-channel index of the stored channel sources (derived, not part
    /// of the round-trip comparison): what a conductance-based tier reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<crate::channels::ChannelIndex>,
}

/// A population held by the store.
pub struct PopRef<'a> {
    pub file: &'a StoredH5,
    pub name: &'a str,
    pub group: &'a H5Group,
}

impl CircuitStore {
    /// A store from its JSON. The typed morphologies are derived again from
    /// their lossless sources: they are a parsed view of them, and decimal
    /// JSON need not give back the same bits for values that were f32 in
    /// the file (serde_json parses floats fast, not exactly, by default).
    pub fn from_json(v: Value) -> Result<Self> {
        let mut s: CircuitStore = serde_json::from_value(v)?;
        s.rederive_morphologies()?;
        if s.channels.is_some() {
            s.channels = Some(crate::channels::index(&s));
        }
        Ok(s)
    }

    /// Re-derive every typed morphology from its source (in parallel).
    pub fn rederive_morphologies(&mut self) -> Result<()> {
        use rayon::prelude::*;
        self.morphologies.par_iter_mut().try_for_each(|m| {
            m.morphology = m
                .source
                .morphology()
                .with_context(|| format!("morphology {}", m.name))?;
            Ok(())
        })
    }

    /// Every source file the store holds data from, relative to the
    /// circuit's base directory (the configuration's directory).
    pub fn source_files(&self) -> Vec<&str> {
        let mut out: Vec<&str> = vec![self.config_rel_path.as_str()];
        out.extend(self.simulation_config.iter().map(|j| j.rel_path.as_str()));
        out.extend(self.node_sets.iter().map(|j| j.rel_path.as_str()));
        out.extend(self.h5_files.iter().map(|f| f.rel_path.as_str()));
        out.extend(self.csv_files.iter().map(|f| f.rel_path.as_str()));
        out.extend(self.json_files.iter().map(|f| f.rel_path.as_str()));
        out.extend(self.text_files.iter().map(|f| f.rel_path.as_str()));
        out.extend(self.morphologies.iter().map(|m| m.rel_path.as_str()));
        out.extend(self.provenance.iter().map(|p| p.rel_path.as_str()));
        out
    }

    pub fn populations(&self, kind: Kind) -> Vec<PopRef<'_>> {
        let root_name = match kind {
            Kind::Nodes => "nodes",
            Kind::Edges => "edges",
        };
        let mut out = Vec::new();
        for f in &self.h5_files {
            if let Some(r) = f.root.group(root_name) {
                for g in &r.groups {
                    out.push(PopRef {
                        file: f,
                        name: &g.name,
                        group: g,
                    });
                }
            }
        }
        out
    }

    pub fn csv(&self, rel: &str) -> Option<&CsvTable> {
        self.csv_files.iter().find(|c| c.rel_path == rel)
    }

    /// Dynamics/synaptic JSON files by file name (as CSV cells name them).
    pub fn dyn_files(&self) -> BTreeMap<String, Value> {
        let mut m = BTreeMap::new();
        for j in &self.json_files {
            let name = Path::new(&j.rel_path)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            m.insert(name, j.value.clone());
        }
        m
    }

    /// Table view of a population.
    pub fn view<'a>(
        &'a self,
        p: &PopRef<'a>,
        kind: Kind,
        dyn_files: &'a BTreeMap<String, Value>,
    ) -> TableView<'a> {
        let csv = p.file.types_csv.as_deref().and_then(|c| self.csv(c));
        TableView::new(kind, p.group, csv, dyn_files)
    }

    /// The node population an edge population's sources (or targets) live in.
    pub fn edge_endpoint(p: &PopRef<'_>, which: &str) -> Option<String> {
        p.group
            .dataset(which)
            .and_then(|d| d.attr("node_population"))
            .and_then(|a| a.values.str_at(0).map(str::to_string))
    }

    /// Declared or inferred population type.
    pub fn population_type(&self, p: &PopRef<'_>, kind: Kind) -> String {
        if let Some(t) = p.file.declared.get(p.name) {
            return t.clone();
        }
        match kind {
            Kind::Edges => "chemical".into(),
            Kind::Nodes => {
                let d = self.dyn_files();
                let v = self.view(p, kind, &d);
                (0..v.n)
                    .find_map(|i| v.text(i, "model_type"))
                    .unwrap_or_else(|| "biophysical".into())
            }
        }
    }

    /// Edges of a stored edge population: (row, source node id, target
    /// node id). Attributes of a row through [`Self::view`].
    pub fn edges<'a>(p: &PopRef<'a>) -> impl Iterator<Item = (usize, u64, u64)> + 'a {
        let src = p.group.dataset("source_node_id");
        let dst = p.group.dataset("target_node_id");
        let n = src.map(|d| d.rows()).unwrap_or(0);
        (0..n).filter_map(move |i| {
            let a = src?.values.i64_at(i)?;
            let b = dst?.values.i64_at(i)?;
            Some((i, a as u64, b as u64))
        })
    }

    /// Morphometrics of every stored morphology (first format per name).
    pub fn morphometrics(&self) -> BTreeMap<String, crate::morph::Morphometrics> {
        let mut m = BTreeMap::new();
        for r in &self.morphologies {
            m.entry(r.name.clone())
                .or_insert_with(|| r.morphology.morphometrics());
        }
        m
    }

    pub fn morphology(&self, name: &str) -> Vec<&MorphologyRecord> {
        self.morphologies
            .iter()
            .filter(|m| m.name == name)
            .collect()
    }

    // -------------------------------------------------------------- export

    /// Where the base directory lands under `out` (recreating the parent
    /// directories that `../` paths need).
    pub fn export_base(&self, out: &Path) -> PathBuf {
        let mut depth = 0usize;
        let mut rels: Vec<&str> = vec![&self.config_rel_path];
        rels.extend(self.h5_files.iter().map(|f| f.rel_path.as_str()));
        rels.extend(self.csv_files.iter().map(|f| f.rel_path.as_str()));
        rels.extend(self.json_files.iter().map(|f| f.rel_path.as_str()));
        rels.extend(self.text_files.iter().map(|f| f.rel_path.as_str()));
        rels.extend(self.morphologies.iter().map(|f| f.rel_path.as_str()));
        for r in rels {
            let ups = Path::new(r)
                .components()
                .take_while(|c| matches!(c, Component::ParentDir))
                .count();
            depth = depth.max(ups);
        }
        let mut base = out.to_path_buf();
        let tail = &self.base_tail;
        for i in 0..depth {
            let name = tail
                .len()
                .checked_sub(depth - i)
                .and_then(|k| tail.get(k))
                .cloned()
                .unwrap_or_else(|| format!("up{i}"));
            base.push(name);
        }
        base
    }

    fn place(out: &Path, base: &Path, rel: &str) -> Result<PathBuf> {
        let mut p = base.to_path_buf();
        for c in Path::new(rel).components() {
            match c {
                Component::ParentDir => {
                    p.pop();
                }
                Component::Normal(x) => p.push(x),
                Component::CurDir => {}
                _ => bail!("absolute path {rel:?} in the store"),
            }
        }
        if !p.starts_with(out) {
            bail!("{rel:?} would leave the export directory");
        }
        Ok(p)
    }

    /// Write the stored circuit as SONATA files under `out`; returns the
    /// path of the written circuit configuration.
    pub fn export(&self, out: &Path) -> crate::error::SonataResult<PathBuf> {
        self.export_impl(out)
            .map_err(crate::error::SonataError::from_anyhow)
    }

    fn export_impl(&self, out: &Path) -> Result<PathBuf> {
        std::fs::create_dir_all(out)?;
        let out = std::fs::canonicalize(out)?;
        let base = self.export_base(&out);
        std::fs::create_dir_all(&base)?;
        let write = |rel: &str, bytes: &[u8]| -> Result<PathBuf> {
            let p = Self::place(&out, &base, rel)?;
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&p, bytes).with_context(|| format!("write {}", p.display()))?;
            Ok(p)
        };
        let cfg = match &self.circuit_config_text {
            Some(text) => write(&self.config_rel_path, text.as_bytes())?,
            None => write(
                &self.config_rel_path,
                serde_json::to_string_pretty(&self.circuit_config)?.as_bytes(),
            )?,
        };
        for j in self
            .simulation_config
            .iter()
            .chain(self.node_sets.iter())
            .chain(self.json_files.iter())
        {
            write(&j.rel_path, &j.bytes()?)?;
        }
        for c in &self.csv_files {
            write(&c.rel_path, c.to_text().as_bytes())?;
        }
        for t in &self.text_files {
            write(&t.rel_path, t.text.as_bytes())?;
        }
        for f in &self.h5_files {
            write(&f.rel_path, &h5::encode(&f.root)?)?;
        }
        // Morphologies: single files directly; container members merged.
        let mut containers: BTreeMap<String, H5Group> = BTreeMap::new();
        for m in &self.morphologies {
            match (&m.container_group, &m.source) {
                (Some(g), MorphSource::H5 { root }) => {
                    let mut grp = root.clone();
                    grp.name = g.clone();
                    containers
                        .entry(m.rel_path.clone())
                        .or_insert_with(|| H5Group::new(""))
                        .groups
                        .push(grp);
                }
                _ => {
                    write(&m.rel_path, &m.source.file_bytes()?)?;
                }
            }
        }
        for (rel, mut root) in containers {
            h5::sort_group(&mut root);
            write(&rel, &h5::encode(&root)?)?;
        }
        Ok(cfg)
    }

    // -------------------------------------------------------------- compare

    /// Every difference between two stores, field by field (empty: equal).
    /// Selection and provenance records describe the import, not the
    /// circuit, and are not compared.
    pub fn diff(&self, other: &CircuitStore) -> Vec<String> {
        let mut d = Vec::new();
        let same_cfg = match (&self.circuit_config_text, &other.circuit_config_text) {
            (Some(a), Some(b)) => a == b,
            _ => self.circuit_config == other.circuit_config,
        };
        if !same_cfg {
            d.push("circuit_config differs".into());
        }
        let same_opt = |a: &Option<StoredJson>, b: &Option<StoredJson>| match (a, b) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        if !same_opt(&self.simulation_config, &other.simulation_config) {
            d.push("simulation_config differs".into());
        }
        if !same_opt(&self.node_sets, &other.node_sets) {
            d.push("node_sets differs".into());
        }
        diff_list(
            &self.csv_files,
            &other.csv_files,
            |c| &c.rel_path,
            "csv",
            &mut d,
        );
        for j in &self.json_files {
            match other.json_files.iter().find(|k| k.rel_path == j.rel_path) {
                None => d.push(format!("{}: json missing", j.rel_path)),
                Some(k) if !j.same(k) => d.push(format!("{}: json differs", j.rel_path)),
                _ => {}
            }
        }
        for k in &other.json_files {
            if !self.json_files.iter().any(|j| j.rel_path == k.rel_path) {
                d.push(format!("{}: extra json", k.rel_path));
            }
        }
        diff_list(
            &self.text_files,
            &other.text_files,
            |c| &c.rel_path,
            "text",
            &mut d,
        );
        for f in &self.h5_files {
            match other.h5_files.iter().find(|g| g.rel_path == f.rel_path) {
                None => d.push(format!("{}: h5 file missing", f.rel_path)),
                Some(g) => h5::diff_groups(&f.root, &g.root, &f.rel_path, &mut d),
            }
        }
        for g in &other.h5_files {
            if !self.h5_files.iter().any(|f| f.rel_path == g.rel_path) {
                d.push(format!("{}: extra h5 file", g.rel_path));
            }
        }
        let key =
            |m: &MorphologyRecord| format!("{}|{}|{:?}", m.rel_path, m.name, m.container_group);
        for m in &self.morphologies {
            match other.morphologies.iter().find(|n| key(n) == key(m)) {
                None => d.push(format!("{}: morphology missing", key(m))),
                Some(n) => {
                    match (&m.source, &n.source) {
                        (MorphSource::H5 { root: a }, MorphSource::H5 { root: b }) => {
                            h5::diff_groups(a, b, &key(m), &mut d)
                        }
                        (a, b) if a != b => {
                            d.push(format!("{}: morphology source differs", key(m)))
                        }
                        _ => {}
                    }
                    if m.morphology != n.morphology {
                        d.push(format!("{}: typed morphology differs", key(m)));
                    }
                }
            }
        }
        for n in &other.morphologies {
            if !self.morphologies.iter().any(|m| key(m) == key(n)) {
                d.push(format!("{}: extra morphology", key(n)));
            }
        }
        d
    }

    /// Counts for reports.
    pub fn summary(&self) -> Value {
        let mut nodes = serde_json::Map::new();
        for p in self.populations(Kind::Nodes) {
            let d = self.dyn_files();
            let v = self.view(&p, Kind::Nodes, &d);
            nodes.insert(
                p.name.to_string(),
                serde_json::json!({"rows": v.n, "type": self.population_type(&p, Kind::Nodes),
                                   "attributes": v.attribute_names()}),
            );
        }
        let mut edges = serde_json::Map::new();
        for p in self.populations(Kind::Edges) {
            let d = self.dyn_files();
            let v = self.view(&p, Kind::Edges, &d);
            edges.insert(
                p.name.to_string(),
                serde_json::json!({"rows": v.n, "type": self.population_type(&p, Kind::Edges),
                                   "source": Self::edge_endpoint(&p, "source_node_id"),
                                   "target": Self::edge_endpoint(&p, "target_node_id"),
                                   "attributes": v.attribute_names()}),
            );
        }
        serde_json::json!({
            "schema": self.schema,
            "nodes": nodes,
            "edges": edges,
            "h5_values": self.h5_files.iter().map(|f| f.root.value_count()).sum::<usize>(),
            "csv_tables": self.csv_files.len(),
            "json_files": self.json_files.len(),
            "text_files": self.text_files.len(),
            "morphologies": self.morphologies.iter().map(|m| serde_json::json!({
                "name": m.name, "format": m.format, "sections": m.morphology.sections.len(),
                "points": m.morphology.point_count(),
                "mitochondria": m.morphology.mitochondria.len(),
                "endoplasmic_reticulum": m.morphology.endoplasmic_reticulum.len(),
                "markers": m.morphology.markers.len(), "spines": m.morphology.spines.len()})).collect::<Vec<_>>(),
        })
    }
}

fn diff_list<T: PartialEq>(
    a: &[T],
    b: &[T],
    key: impl Fn(&T) -> &String,
    what: &str,
    d: &mut Vec<String>,
) {
    for x in a {
        match b.iter().find(|y| key(y) == key(x)) {
            None => d.push(format!("{}: {what} missing", key(x))),
            Some(y) if y != x => d.push(format!("{}: {what} differs", key(x))),
            _ => {}
        }
    }
    for y in b {
        if !a.iter().any(|x| key(x) == key(y)) {
            d.push(format!("{}: extra {what}", key(y)));
        }
    }
}
