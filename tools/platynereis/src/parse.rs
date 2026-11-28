// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Readers for the published files of the Verasztó et al. (2025) compendium
//! (Zenodo 10.5281/zenodo.15830426). Every input is treated as untrusted:
//! sizes are bounded, IDs must be unsigned integers, and malformed records
//! are errors rather than skipped rows.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};

/// Upper bounds well above the published dataset (2,675 nodes, 14,066 edges,
/// 9,162 cells with soma); larger inputs are rejected before allocation.
pub const MAX_NODES: usize = 20_000;
pub const MAX_EDGES: usize = 200_000;
pub const MAX_ANNOTATION_ROWS: usize = 2_000_000;

fn skid(s: &str) -> Result<String> {
    if s.is_empty() || s.len() > 12 || !s.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid skeleton id {s:?}");
    }
    Ok(s.to_string())
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let i = tag.find(&key)? + key.len();
    let j = tag[i..].find('"')? + i;
    Some(&tag[i..j])
}

/// The published synaptic graph (`data/full_connectome_graph.gexf`): node IDs
/// are CATMAID skeleton IDs and edge weights are synapse counts.
pub struct Gexf {
    pub nodes: Vec<String>,
    /// (pre skid, post skid, synapse count)
    pub edges: Vec<(String, String, u32)>,
}

pub fn gexf(text: &str) -> Result<Gexf> {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut seen = BTreeSet::new();
    for (k, line) in text.lines().enumerate() {
        let t = line.trim_start();
        if t.starts_with("<node ") {
            let id = attr(t, "id").with_context(|| format!("gexf line {}: node id", k + 1))?;
            let label = attr(t, "label").unwrap_or(id);
            if label != id {
                bail!(
                    "gexf line {}: node label {label} differs from id {id}",
                    k + 1
                );
            }
            let id = skid(id)?;
            if !seen.insert(id.clone()) {
                bail!("gexf: duplicate node {id}");
            }
            nodes.push(id);
            if nodes.len() > MAX_NODES {
                bail!("gexf: more than {MAX_NODES} nodes");
            }
        } else if t.starts_with("<edge ") {
            let s = skid(attr(t, "source").context("edge source")?)?;
            let d = skid(attr(t, "target").context("edge target")?)?;
            let w: f64 = attr(t, "weight")
                .context("edge weight")?
                .parse()
                .with_context(|| format!("gexf line {}: weight", k + 1))?;
            if !(w >= 1.0 && w.fract() == 0.0 && w < 1.0e6) {
                bail!("gexf line {}: weight {w} is not a synapse count", k + 1);
            }
            edges.push((s, d, w as u32));
            if edges.len() > MAX_EDGES {
                bail!("gexf: more than {MAX_EDGES} edges");
            }
        }
    }
    for (s, d, _) in &edges {
        if !seen.contains(s) || !seen.contains(d) {
            bail!("gexf: edge {s}->{d} names an unknown node");
        }
    }
    let pairs: BTreeSet<(&String, &String)> = edges.iter().map(|(s, d, _)| (s, d)).collect();
    if pairs.len() != edges.len() {
        bail!("gexf: duplicate directed edges (the published graph is simple)");
    }
    Ok(Gexf { nodes, edges })
}

/// One `name = c(...)` vector of an R `dput()` data frame. Items are strings
/// (optionally named with a backtick key, whose value is taken), numbers, NA,
/// TRUE or FALSE; the result keeps the textual value.
pub fn dput_column(text: &str, name: &str, from: usize) -> Result<Vec<String>> {
    Ok(dput_keyed_column(text, name, from)?
        .into_iter()
        .map(|(_, v)| v)
        .collect())
}

/// As [`dput_column`], keeping each element's backtick name (if any).
pub fn dput_keyed_column(
    text: &str,
    name: &str,
    from: usize,
) -> Result<Vec<(Option<String>, String)>> {
    let starts = [format!(", {name} = c("), format!("({name} = c(")];
    let i = starts
        .iter()
        .filter_map(|k| text[from..].find(k.as_str()).map(|i| i + from + k.len()))
        .min()
        .with_context(|| format!("dput: column {name} not found"))?;
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut k = i;
    let mut cur = String::new();
    let mut key: Option<String> = None;
    let mut have = false;
    loop {
        if k >= b.len() {
            bail!("dput: unterminated column {name}");
        }
        match b[k] {
            b'"' => {
                // String literal with backslash escapes.
                let mut s = Vec::new();
                k += 1;
                while k < b.len() && b[k] != b'"' {
                    if b[k] == b'\\' && k + 1 < b.len() {
                        k += 1;
                    }
                    s.push(b[k]);
                    k += 1;
                }
                cur = String::from_utf8(s).context("dput: string is not UTF-8")?;
                have = true;
                k += 1;
            }
            b'`' => {
                // Backtick name of a named vector element; the value follows `=`.
                k += 1;
                let j = k;
                while k < b.len() && b[k] != b'`' {
                    k += 1;
                }
                key = Some(text[j..k.min(b.len())].to_string());
                k += 1;
            }
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => k += 1,
            b',' => {
                if !have {
                    bail!("dput: empty item in column {name}");
                }
                out.push((key.take(), std::mem::take(&mut cur)));
                have = false;
                k += 1;
            }
            b')' => {
                if have {
                    out.push((key.take(), std::mem::take(&mut cur)));
                }
                return Ok(out);
            }
            _ => {
                let j = k;
                while k < b.len() && !matches!(b[k], b',' | b')' | b' ' | b'\n') {
                    k += 1;
                }
                cur = text[j..k].to_string();
                have = true;
            }
        }
        if out.len() > MAX_NODES {
            bail!("dput: column {name} exceeds {MAX_NODES} items");
        }
    }
}

/// Node table of `supplements/connectome_graph.txt` (visNetwork data written
/// by `code/connectome_from_CATMAID.R`).
pub struct DputNodes {
    pub skids: Vec<String>,
    pub names: Vec<String>,
    pub class: Vec<String>,
    pub celltype: Vec<String>,
    pub segment: Vec<String>,
    pub side: Vec<String>,
    pub partition: Vec<String>,
}

pub fn dput_nodes(text: &str) -> Result<DputNodes> {
    let end = text
        .find("edges = structure")
        .context("dput: no edges block")?;
    let nodes = &text[..end];
    let col = |n: &str| dput_column(nodes, n, 0);
    let skids: Vec<String> = col("skids")?
        .iter()
        .map(|s| skid(s))
        .collect::<Result<_>>()?;
    // `names` is an R named vector whose positional order differs from the
    // node order (the R code attaches catmaid_get_neuronnames() output, keyed
    // by skeleton ID, with mutate()); the backtick keys are authoritative.
    let mut by_key = BTreeMap::new();
    let mut unkeyed = Vec::new();
    for (k, v) in dput_keyed_column(nodes, "names", 0)? {
        match k {
            Some(k) => {
                if by_key.insert(skid(&k)?, v).is_some() {
                    bail!("dput: duplicate names key {k}");
                }
            }
            None => unkeyed.push(v),
        }
    }
    // connectome_from_CATMAID.R renames the duplicate "INipsidesc_sg1l" of
    // skid 34371 with case_when(), which drops that element's key. A single
    // unkeyed element is assigned to the single skid without a key.
    let uncovered: Vec<&String> = skids.iter().filter(|s| !by_key.contains_key(*s)).collect();
    match (unkeyed.len(), uncovered.len()) {
        (0, 0) => {}
        (1, 1) => {
            by_key.insert(uncovered[0].clone(), unkeyed.remove(0));
        }
        (u, c) => bail!("dput: {u} unkeyed names for {c} uncovered skids"),
    }
    let names: Vec<String> = skids
        .iter()
        .map(|s| by_key.get(s).cloned().unwrap_or_default())
        .collect();
    let d = DputNodes {
        names,
        class: col("class")?,
        celltype: col("celltype_annotation")?,
        segment: col("segment")?,
        side: col("side")?,
        partition: col("partition")?,
        skids,
    };
    let n = d.skids.len();
    for (k, len) in [
        ("names", d.names.len()),
        ("class", d.class.len()),
        ("celltype_annotation", d.celltype.len()),
        ("segment", d.segment.len()),
        ("side", d.side.len()),
        ("partition", d.partition.len()),
    ] {
        if len != n {
            bail!("dput: column {k} has {len} rows, skids has {n}");
        }
    }
    Ok(d)
}

/// RFC 4180 CSV (quoted fields may contain commas, newlines and doubled quotes).
pub fn csv(text: &str) -> Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
        if rows.len() > MAX_NODES {
            bail!("csv: too many rows");
        }
    }
    if quoted {
        bail!("csv: unterminated quote");
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

/// A cell type of Supplementary Table 1.
#[derive(Debug, Clone)]
pub struct CellType {
    pub name: String,
    pub cells: u32,
    /// `celltypeN` or `celltype_non_neuronalN`.
    pub annotation: String,
    /// "Sensory neuron", "Interneuron", "Motoneuron", "muscle", ...
    pub class: String,
    pub soma: String,
    pub region: String,
    /// Normalised whitespace.
    pub transmitter: String,
}

pub fn cell_types(text: &str) -> Result<BTreeMap<String, CellType>> {
    let rows = csv(text)?;
    let head = rows.first().context("cell-type table is empty")?;
    let want = [
        "name of cell type",
        "number of cells",
        "CATMAID annotation",
        "Sensory/inter/motor neuron",
        "soma position",
        "region",
        "transmitter phenotype",
    ];
    for (i, w) in want.iter().enumerate() {
        if head.get(i).map(String::as_str) != Some(*w) {
            bail!(
                "cell-type table column {i}: expected {w:?}, found {:?}",
                head.get(i)
            );
        }
    }
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = BTreeMap::new();
    for r in &rows[1..] {
        if r.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        if r.len() < 7 {
            bail!("cell-type table row {r:?} is short");
        }
        let t = CellType {
            name: norm(&r[0]),
            cells: r[1]
                .trim()
                .parse()
                .with_context(|| format!("cells of {}", r[0]))?,
            annotation: r[2].trim().to_string(),
            class: norm(&r[3]),
            soma: norm(&r[4]),
            region: norm(&r[5]),
            transmitter: norm(&r[6]),
        };
        if out.insert(t.annotation.clone(), t).is_some() {
            bail!("cell-type table: duplicate annotation {}", r[2]);
        }
    }
    Ok(out)
}

/// `data/with_soma_all_annot.txt`: R `write.table` of (skid, annotation) for
/// every cell with a soma. Returns skid -> annotations.
pub fn annotations(text: &str) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (k, line) in text.lines().enumerate().skip(1) {
        if k > MAX_ANNOTATION_ROWS {
            bail!("annotation table too large");
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 3 {
            bail!("annotation line {}: {} fields", k + 1, f.len());
        }
        let id = skid(f[1].trim_matches('"'))?;
        let a = f[2];
        let a = a
            .strip_prefix('"')
            .and_then(|a| a.strip_suffix('"'))
            .with_context(|| format!("annotation line {}: unquoted annotation", k + 1))?;
        out.entry(id).or_default().insert(a.to_string());
    }
    Ok(out)
}

/// One line of the CATMAID root fetch (`{"skid", "status", "body"}`); the body
/// is `/11/skeletons/{skid}/root` (root node position in project nm).
pub fn roots(text: &str) -> Result<BTreeMap<String, [f64; 3]>> {
    let mut out = BTreeMap::new();
    for (k, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value =
            serde_json::from_str(line).with_context(|| format!("roots line {}", k + 1))?;
        let id = skid(v["skid"].as_str().context("roots: skid")?)?;
        if v["status"].as_u64() != Some(200) {
            bail!("roots line {}: HTTP status {}", k + 1, v["status"]);
        }
        let b = &v["body"];
        let p = [b["x"].as_f64(), b["y"].as_f64(), b["z"].as_f64()];
        let [Some(x), Some(y), Some(z)] = p else {
            bail!("roots line {}: no position", k + 1);
        };
        if out.insert(id.clone(), [x, y, z]).is_some() {
            bail!("roots: duplicate skid {id}");
        }
    }
    Ok(out)
}

/// One line of the soma fetch (`{"skid", "status", "soma": [x, y, z] | null}`),
/// the node tagged `soma` in CATMAID (project nm). Returns skid -> soma.
pub fn somas(text: &str) -> Result<BTreeMap<String, Option<[f64; 3]>>> {
    let mut out = BTreeMap::new();
    for (k, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value =
            serde_json::from_str(line).with_context(|| format!("soma line {}", k + 1))?;
        let id = skid(v["skid"].as_str().context("soma: skid")?)?;
        if v["status"].as_u64() != Some(200) {
            bail!("soma line {}: status {}", k + 1, v["status"]);
        }
        let p = v["soma"].as_array().and_then(|a| {
            Some([
                a.first()?.as_f64()?,
                a.get(1)?.as_f64()?,
                a.get(2)?.as_f64()?,
            ])
        });
        if out.insert(id.clone(), p).is_some() {
            bail!("soma: duplicate skid {id}");
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dput_named_and_plain_vectors() {
        let t = "list(nodes = structure(list(id = 1:2, skids = c(\"12\", \"7\"), names = c(`12` = \"PRC_l\", \n `7` = \"Neuron 8\"), x = c(1.5, NA)), edges = structure";
        assert_eq!(dput_column(t, "skids", 0).unwrap(), ["12", "7"]);
        assert_eq!(dput_column(t, "names", 0).unwrap(), ["PRC_l", "Neuron 8"]);
        let k = dput_keyed_column(t, "names", 0).unwrap();
        assert_eq!(k[1], (Some("7".into()), "Neuron 8".into()));
        assert_eq!(dput_column(t, "x", 0).unwrap(), ["1.5", "NA"]);
    }

    #[test]
    fn gexf_rejects_float_counts_and_unknown_nodes() {
        let ok = "<node id=\"1\" label=\"1\">\n<node id=\"2\" label=\"2\">\n<edge id=\"0\" source=\"1\" target=\"2\" weight=\"3\"/>";
        let g = gexf(ok).unwrap();
        assert_eq!(g.edges, [("1".into(), "2".into(), 3)]);
        assert!(gexf(&ok.replace("weight=\"3\"", "weight=\"2.5\"")).is_err());
        assert!(gexf(&ok.replace("target=\"2\"", "target=\"9\"")).is_err());
        assert!(gexf(&ok.replace("id=\"2\" label=\"2\"", "id=\"x\" label=\"x\"")).is_err());
    }

    #[test]
    fn csv_quotes_newlines_and_doubled_quotes() {
        let r = csv("a,b\n\"x, y\",\"line1\nline2 \"\"q\"\"\"\n").unwrap();
        assert_eq!(r[1], ["x, y", "line1\nline2 \"q\""]);
    }
}
