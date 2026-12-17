// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `circuit_config.json`: the original SONATA form (Allen, version 1:
//! `networks.nodes[] = {nodes_file, node_types_file}`) and the Blue Brain /
//! Open Brain Institute extension (version 2.x: `populations` per file with
//! `type`, per-population component overrides, `alternate_morphologies`,
//! `node_sets_file`). Manifest variables are expanded and paths resolved
//! against the configuration's directory. A simulation configuration (or the
//! Allen `config.json`) that names its circuit with `network` is followed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

/// Component directories and files (circuit-wide defaults or per population).
#[derive(Clone, Debug, Default)]
pub struct Components {
    pub morphologies_dir: Option<PathBuf>,
    /// `h5v1`, `neurolucida-asc` (directories or a merged `.h5` container).
    pub alternate_morphologies: BTreeMap<String, PathBuf>,
    pub biophysical_neuron_models_dir: Option<PathBuf>,
    pub point_neuron_models_dir: Option<PathBuf>,
    pub synaptic_models_dir: Option<PathBuf>,
    pub mechanisms_dir: Option<PathBuf>,
    pub templates_dir: Option<PathBuf>,
    /// Every other component key (resolved when it is a path string).
    pub other: BTreeMap<String, Value>,
}

#[derive(Clone, Debug)]
pub struct PopulationEntry {
    pub name: String,
    /// Declared population type (`biophysical`, `virtual`, `point_neuron`,
    /// `chemical`, `electrical`, `neuromodulatory`, ...), if any.
    pub kind: Option<String>,
    pub components: Components,
}

#[derive(Clone, Debug)]
pub struct NetworkFile {
    pub h5: PathBuf,
    pub types_csv: Option<PathBuf>,
    /// Declared populations (version 2); empty: every population in the file.
    pub populations: Vec<PopulationEntry>,
}

#[derive(Clone, Debug)]
pub struct CircuitConfig {
    pub path: PathBuf,
    pub base_dir: PathBuf,
    /// The configuration as written.
    pub raw: Value,
    pub version: String,
    pub components: Components,
    pub nodes: Vec<NetworkFile>,
    pub edges: Vec<NetworkFile>,
    pub node_sets_file: Option<PathBuf>,
    /// The simulation configuration this circuit was reached through.
    pub simulation: Option<(PathBuf, Value)>,
}

fn expand(s: &str, manifest: &BTreeMap<String, String>, base: &Path) -> PathBuf {
    let mut out = s.to_string();
    // Longest names first so `$BASE_DIR_X` is not cut by `$BASE_DIR`.
    let mut keys: Vec<&String> = manifest.keys().collect();
    keys.sort_by_key(|k| std::cmp::Reverse(k.len()));
    for _ in 0..8 {
        let before = out.clone();
        for k in &keys {
            out = out.replace(k.as_str(), &manifest[*k]);
        }
        if out == before {
            break;
        }
    }
    let p = PathBuf::from(&out);
    if p.is_absolute() { p } else { base.join(p) }
}

fn manifest_of(raw: &Value, base: &Path) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    if let Some(obj) = raw.get("manifest").and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                m.insert(k.clone(), s.to_string());
            }
        }
    }
    // Resolve variables that reference others, then make them absolute.
    let mut resolved = BTreeMap::new();
    for (k, v) in &m {
        let p = expand(v, &m, base);
        resolved.insert(k.clone(), p.to_string_lossy().to_string());
    }
    resolved
}

fn path_opt(
    v: Option<&Value>,
    manifest: &BTreeMap<String, String>,
    base: &Path,
) -> Option<PathBuf> {
    let s = v?.as_str()?;
    if s.is_empty() {
        return None;
    }
    Some(expand(s, manifest, base))
}

fn components_of(
    obj: Option<&serde_json::Map<String, Value>>,
    manifest: &BTreeMap<String, String>,
    base: &Path,
    inherit: &Components,
) -> Components {
    let mut c = inherit.clone();
    let Some(obj) = obj else {
        return c;
    };
    for (k, v) in obj {
        match k.as_str() {
            "morphologies_dir" => c.morphologies_dir = path_opt(Some(v), manifest, base),
            "biophysical_neuron_models_dir" => {
                c.biophysical_neuron_models_dir = path_opt(Some(v), manifest, base)
            }
            "point_neuron_models_dir" => {
                c.point_neuron_models_dir = path_opt(Some(v), manifest, base)
            }
            "synaptic_models_dir" => c.synaptic_models_dir = path_opt(Some(v), manifest, base),
            "mechanisms_dir" => c.mechanisms_dir = path_opt(Some(v), manifest, base),
            "templates_dir" => c.templates_dir = path_opt(Some(v), manifest, base),
            "alternate_morphologies" => {
                if let Some(m) = v.as_object() {
                    for (fk, fv) in m {
                        if let Some(p) = path_opt(Some(fv), manifest, base) {
                            c.alternate_morphologies.insert(fk.clone(), p);
                        }
                    }
                }
            }
            "type" => {}
            _ => {
                let resolved = match v.as_str() {
                    Some(s) if s.contains('$') || s.contains('/') => {
                        Value::String(expand(s, manifest, base).to_string_lossy().to_string())
                    }
                    _ => v.clone(),
                };
                c.other.insert(k.clone(), resolved);
            }
        }
    }
    c
}

fn files_of(
    raw: &Value,
    key: &str,
    h5_key: &str,
    csv_key: &str,
    manifest: &BTreeMap<String, String>,
    base: &Path,
    comps: &Components,
) -> Result<Vec<NetworkFile>> {
    let mut out = Vec::new();
    let Some(list) = raw
        .get("networks")
        .and_then(|n| n.get(key))
        .and_then(Value::as_array)
    else {
        return Ok(out);
    };
    for e in list {
        let Some(h5) = path_opt(e.get(h5_key), manifest, base) else {
            return Err(crate::error::err(
                crate::error::ErrorKind::InvalidConfig,
                format!("networks.{key}[] entry without {h5_key}"),
            ));
        };
        let types_csv = path_opt(e.get(csv_key), manifest, base);
        let mut populations = Vec::new();
        if let Some(pops) = e.get("populations").and_then(Value::as_object) {
            for (name, p) in pops {
                populations.push(PopulationEntry {
                    name: name.clone(),
                    kind: p.get("type").and_then(Value::as_str).map(str::to_string),
                    components: components_of(p.as_object(), manifest, base, comps),
                });
            }
        }
        out.push(NetworkFile {
            h5,
            types_csv,
            populations,
        });
    }
    Ok(out)
}

impl CircuitConfig {
    /// Load a circuit configuration, or follow a simulation configuration
    /// (or Allen `config.json`) to its circuit.
    pub fn load(path: &Path) -> Result<Self> {
        use crate::error::{ErrorKind, SonataError};
        let text = std::fs::read_to_string(path).map_err(|e| {
            let kind = if e.kind() == std::io::ErrorKind::NotFound {
                ErrorKind::NotFound
            } else {
                ErrorKind::Io
            };
            SonataError::new(kind, format!("read configuration: {e}"))
                .with_path(path)
                .into_anyhow()
        })?;
        let raw: Value = serde_json::from_str(&text).map_err(|e| {
            SonataError::new(
                ErrorKind::InvalidConfig,
                format!("configuration is not JSON: {e}"),
            )
            .with_path(path)
            .into_anyhow()
        })?;
        let base = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        if raw.get("networks").is_none() {
            if let Some(net) = raw.get("network").and_then(Value::as_str) {
                let manifest = manifest_of(&raw, &base);
                let circuit = expand(net, &manifest, &base);
                let mut c = Self::load(&circuit)?;
                c.simulation = Some((path.to_path_buf(), raw));
                return Ok(c);
            }
            return Err(crate::error::SonataError::new(
                crate::error::ErrorKind::NotSonata,
                "neither a circuit configuration (`networks`) nor a simulation configuration (`network`)",
            )
            .with_path(path)
            .into_anyhow());
        }
        let manifest = manifest_of(&raw, &base);
        let version = match raw.get("version") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => "1".into(),
        };
        let components = components_of(
            raw.get("components").and_then(Value::as_object),
            &manifest,
            &base,
            &Components::default(),
        );
        let nodes = files_of(
            &raw,
            "nodes",
            "nodes_file",
            "node_types_file",
            &manifest,
            &base,
            &components,
        )?;
        let edges = files_of(
            &raw,
            "edges",
            "edges_file",
            "edge_types_file",
            &manifest,
            &base,
            &components,
        )?;
        let node_sets_file = path_opt(raw.get("node_sets_file"), &manifest, &base).or_else(|| {
            let p = base.join("node_sets.json");
            p.exists().then_some(p)
        });
        Ok(Self {
            path: path.to_path_buf(),
            base_dir: base,
            raw,
            version,
            components,
            nodes,
            edges,
            node_sets_file,
            simulation: None,
        })
    }

    /// Every file and directory the configuration points at (network
    /// files, type tables, node sets and component paths, at circuit and
    /// population level), for callers that confine an import to a root.
    pub fn referenced_paths(&self) -> Vec<PathBuf> {
        fn comps(c: &Components, out: &mut Vec<PathBuf>) {
            out.extend(c.morphologies_dir.iter().cloned());
            out.extend(c.alternate_morphologies.values().cloned());
            out.extend(c.biophysical_neuron_models_dir.iter().cloned());
            out.extend(c.point_neuron_models_dir.iter().cloned());
            out.extend(c.synaptic_models_dir.iter().cloned());
            out.extend(c.mechanisms_dir.iter().cloned());
            out.extend(c.templates_dir.iter().cloned());
        }
        let mut out = vec![self.path.clone()];
        if let Some((p, _)) = &self.simulation {
            out.push(p.clone());
        }
        out.extend(self.node_sets_file.iter().cloned());
        comps(&self.components, &mut out);
        for f in self.nodes.iter().chain(&self.edges) {
            out.push(f.h5.clone());
            out.extend(f.types_csv.iter().cloned());
            for p in &f.populations {
                comps(&p.components, &mut out);
            }
        }
        out
    }

    /// A path relative to the base directory where possible (for records).
    pub fn rel(&self, p: &Path) -> String {
        let canon = |x: &Path| std::fs::canonicalize(x).unwrap_or_else(|_| x.to_path_buf());
        let b = canon(&self.base_dir);
        let c = canon(p);
        match c.strip_prefix(&b) {
            Ok(r) => r.to_string_lossy().to_string(),
            Err(_) => relative_path(&b, &c),
        }
    }
}

/// `../`-style relative path from `from` (a directory) to `to`.
fn relative_path(from: &Path, to: &Path) -> String {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..f.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c.as_os_str());
    }
    out.to_string_lossy().to_string()
}
