// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Brain-region atlas (i): a region tree to browse the library by, and a
//! filter that keeps the entries of a region and everything under it.
//!
//! The hierarchy is a local file in the library (an Allen-style structure
//! graph: nested `{id, acronym, name, children}`, optionally wrapped in
//! `msg`), found as `atlas/*.json`, `brain_regions.json`, `hierarchy.json`
//! or `structure_graph*.json`. Without one, the tree is built from the
//! region names the library's entries carry, per species, splitting path
//! names (`a/b`, `a > b`, `a::b`). Hemisphere suffixes (`SSp-ll@left`)
//! count towards their region. Nothing is fetched.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::library::LibraryEntry;

/// Largest hierarchy file read.
const MAX_HIERARCHY_BYTES: u64 = 32 << 20;

/// One region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AtlasNode {
    pub id: String,
    pub acronym: Option<String>,
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub depth: usize,
    /// Library entries in this region or below.
    pub entries: u64,
    /// Cells in this region or below (entries that count cells).
    pub cells: u64,
}

/// The region tree with library counts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Atlas {
    pub nodes: Vec<AtlasNode>,
    pub roots: Vec<usize>,
    /// The hierarchy file used, or `library region names`.
    pub source: String,
    /// Region names of the library the hierarchy does not hold, with cell
    /// counts (listed under "Other regions").
    pub unplaced: BTreeMap<String, u64>,
}

fn key(s: &str) -> String {
    s.split('@').next().unwrap_or(s).trim().to_ascii_lowercase()
}

/// Candidate hierarchy files under `root`.
pub fn hierarchy_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for name in ["brain_regions.json", "hierarchy.json"] {
        let p = root.join(name);
        if p.is_file() {
            out.push(p);
        }
    }
    for dir in [root.to_path_buf(), root.join("atlas")] {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut found: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                n.ends_with(".json") && (dir.ends_with("atlas") || n.starts_with("structure_graph"))
            })
            .collect();
        found.sort();
        out.extend(found);
    }
    out.dedup();
    out
}

/// Read the first usable hierarchy under `root`: `(file, roots)`.
pub fn load_hierarchy(root: &Path) -> Option<(String, Vec<Value>)> {
    for p in hierarchy_files(root) {
        if std::fs::metadata(&p).map(|m| m.len()).unwrap_or(u64::MAX) > MAX_HIERARCHY_BYTES {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let roots = match &v {
            Value::Array(a) => a.clone(),
            Value::Object(o) => match o.get("msg") {
                Some(Value::Array(a)) => a.clone(),
                _ => vec![v.clone()],
            },
            _ => continue,
        };
        if roots
            .iter()
            .any(|r| r.get("name").is_some() || r.get("acronym").is_some())
        {
            let rel = p.strip_prefix(root).unwrap_or(&p).display().to_string();
            return Some((rel, roots));
        }
    }
    None
}

struct Builder {
    nodes: Vec<AtlasNode>,
    by_key: HashMap<String, usize>,
}

impl Builder {
    fn add(
        &mut self,
        id: String,
        acronym: Option<String>,
        name: String,
        parent: Option<usize>,
    ) -> usize {
        let depth = parent.map_or(0, |p| self.nodes[p].depth + 1);
        let i = self.nodes.len();
        self.nodes.push(AtlasNode {
            id,
            acronym: acronym.clone(),
            name: name.clone(),
            parent,
            children: Vec::new(),
            depth,
            entries: 0,
            cells: 0,
        });
        if let Some(p) = parent {
            self.nodes[p].children.push(i);
        }
        for k in [Some(name), acronym].into_iter().flatten() {
            self.by_key.entry(key(&k)).or_insert(i);
        }
        i
    }

    fn walk(&mut self, v: &Value, parent: Option<usize>, guard: usize) -> Option<usize> {
        if guard > 64 {
            return None;
        }
        let name = v
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| v.get("acronym").and_then(Value::as_str))?
            .to_string();
        let acronym = v.get("acronym").and_then(Value::as_str).map(str::to_string);
        let id = match v.get("id") {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) => s.clone(),
            _ => acronym.clone().unwrap_or_else(|| name.clone()),
        };
        let i = self.add(id, acronym, name, parent);
        if let Some(children) = v.get("children").and_then(Value::as_array) {
            for c in children {
                self.walk(c, Some(i), guard + 1);
            }
        }
        Some(i)
    }
}

fn split_path(name: &str) -> Vec<String> {
    let base = name.split('@').next().unwrap_or(name);
    let parts: Vec<String> = base
        .split(['/', '>'])
        .flat_map(|p| p.split("::"))
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        vec![name.trim().to_string()]
    } else {
        parts
    }
}

/// Build the atlas for `entries` from a hierarchy (or from their names).
pub fn build(entries: &[&LibraryEntry], hierarchy: Option<(String, Vec<Value>)>) -> Atlas {
    let mut b = Builder {
        nodes: Vec::new(),
        by_key: HashMap::new(),
    };
    let mut roots = Vec::new();
    let mut unplaced: BTreeMap<String, u64> = BTreeMap::new();
    let source;
    // Region -> (entry ids, cells).
    let mut hits: HashMap<usize, (BTreeSet<usize>, u64)> = HashMap::new();
    match hierarchy {
        Some((file, tops)) => {
            source = file;
            for t in &tops {
                if let Some(i) = b.walk(t, None, 0) {
                    roots.push(i);
                }
            }
            let mut other: Option<usize> = None;
            for (ei, e) in entries.iter().enumerate() {
                for (r, cells) in &e.regions {
                    let node = match b.by_key.get(&key(r)) {
                        Some(&i) => i,
                        None => {
                            *unplaced.entry(r.clone()).or_insert(0) += cells;
                            let o = *other.get_or_insert_with(|| {
                                let i = b.add("other".into(), None, "Other regions".into(), None);
                                roots.push(i);
                                i
                            });
                            let k = format!("other/{}", key(r));
                            match b.by_key.get(&k) {
                                Some(&i) => i,
                                None => {
                                    let i = b.add(k.clone(), None, r.clone(), Some(o));
                                    b.by_key.insert(k, i);
                                    i
                                }
                            }
                        }
                    };
                    let h = hits.entry(node).or_default();
                    h.0.insert(ei);
                    h.1 += cells;
                }
            }
        }
        None => {
            source = "library region names".into();
            for (ei, e) in entries.iter().enumerate() {
                let species = e
                    .species
                    .clone()
                    .unwrap_or_else(|| "unknown species".into());
                let sk = format!("species/{}", species.to_ascii_lowercase());
                let sroot = match b.by_key.get(&sk) {
                    Some(&i) => i,
                    None => {
                        let i = b.add(sk.clone(), None, species.clone(), None);
                        b.by_key.insert(sk.clone(), i);
                        roots.push(i);
                        i
                    }
                };
                for (r, cells) in &e.regions {
                    let mut parent = sroot;
                    let mut path = sk.clone();
                    for part in split_path(r) {
                        path = format!("{path}/{}", key(&part));
                        parent = match b.by_key.get(&path) {
                            Some(&i) => i,
                            None => {
                                let i = b.add(path.clone(), None, part.clone(), Some(parent));
                                b.by_key.insert(path.clone(), i);
                                i
                            }
                        };
                    }
                    let h = hits.entry(parent).or_default();
                    h.0.insert(ei);
                    h.1 += cells;
                }
            }
        }
    }
    // Totals: own hits plus descendants (entries counted once per node).
    let n = b.nodes.len();
    let mut sets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut cells = vec![0u64; n];
    for (node, (set, c)) in hits {
        sets[node].extend(set);
        cells[node] += c;
    }
    // Children have larger indices than their parents: fold upwards.
    for i in (0..n).rev() {
        if let Some(p) = b.nodes[i].parent {
            let s = std::mem::take(&mut sets[i]);
            b.nodes[i].entries = s.len() as u64;
            b.nodes[i].cells = cells[i];
            cells[p] += cells[i];
            sets[p].extend(s);
        }
    }
    for &r in &roots {
        b.nodes[r].entries = sets[r].len() as u64;
        b.nodes[r].cells = cells[r];
    }
    Atlas {
        nodes: b.nodes,
        roots,
        source,
        unplaced,
    }
}

/// Region names (names and acronyms, lower case) of `node` and every
/// region under it: what the library filter matches.
pub fn subtree_keys(a: &Atlas, node: usize) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![node];
    while let Some(i) = stack.pop() {
        let Some(n) = a.nodes.get(i) else { continue };
        out.insert(key(&n.name));
        if let Some(ac) = &n.acronym {
            out.insert(key(ac));
        }
        stack.extend(n.children.iter().copied());
    }
    out
}

/// Whether an entry has a region among `keys` (see [`subtree_keys`]).
pub fn entry_in(e: &LibraryEntry, keys: &BTreeSet<String>) -> bool {
    e.regions
        .keys()
        .any(|r| keys.contains(&key(r)) || split_path(r).iter().any(|p| keys.contains(&key(p))))
}

/// A node by id.
pub fn find(a: &Atlas, id: &str) -> Option<usize> {
    a.nodes.iter().position(|n| n.id == id)
}
