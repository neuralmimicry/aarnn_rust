// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! BANC (Brain And Nerve Cord) release files: the neuron metadata table and
//! the aggregated edge list.
//!
//! - Metadata (`banc_888_meta.feather`): one row per segment, keyed by
//!   `banc_888_id`. All IDs and most labels are strings. `proofread` is the
//!   string `TRUE`/`FALSE`. `position` is the string `"x, y, z"` in BANC
//!   voxels of 4 x 4 x 45 nm.
//! - Edge list (`banc_888_edgelist_simple_v3.feather`): one row per directed
//!   pair (`pre`, `post`, both `banc_888_id` strings), with the synapse
//!   `count`. No threshold has been applied.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::feather;

/// BANC voxel size in nm (x, y, z).
pub const VOXEL_NM: [f64; 3] = [4.0, 4.0, 45.0];

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Cell {
    pub id: u64,
    pub proofread: bool,
    pub super_class: Option<String>,
    pub cell_class: Option<String>,
    pub cell_sub_class: Option<String>,
    pub cell_type: Option<String>,
    pub manc_cell_type: Option<String>,
    pub fafb_cell_type: Option<String>,
    pub side: Option<String>,
    pub region: Option<String>,
    pub hemilineage: Option<String>,
    pub nerve: Option<String>,
    pub neuromere: Option<String>,
    pub cns_network: Option<String>,
    pub body_part_sensory: Option<String>,
    pub body_part_effector: Option<String>,
    pub peripheral_target_type: Option<String>,
    pub cell_function: Option<String>,
    pub nt_predicted: Option<String>,
    pub nt_score: Option<f64>,
    pub nt_verified: Option<String>,
    /// `position` converted to nm.
    pub position_nm: Option<[f64; 3]>,
}

impl Cell {
    pub fn is(&self, field: &Option<String>, value: &str) -> bool {
        field.as_deref() == Some(value)
    }
}

/// Columns read from the metadata table. `banc_888_id` is the key.
pub const META_COLUMNS: &[&str] = &[
    "banc_888_id",
    "proofread",
    "super_class",
    "cell_class",
    "cell_sub_class",
    "cell_type",
    "manc_cell_type",
    "fafb_cell_type",
    "side",
    "region",
    "hemilineage",
    "nerve",
    "neuromere",
    "cns_network",
    "body_part_sensory",
    "body_part_effector",
    "peripheral_target_type",
    "cell_function",
    "neurotransmitter_predicted",
    "neurotransmitter_score",
    "neurotransmitter_verified",
    "position",
];

pub struct Meta {
    pub cells: Vec<Cell>,
    pub index: HashMap<u64, usize>,
    pub rows: u64,
}

impl Meta {
    pub fn get(&self, id: u64) -> Option<&Cell> {
        self.index.get(&id).map(|&i| &self.cells[i])
    }
}

/// Parse `"x, y, z"` (BANC voxels) into nm.
pub fn parse_position_nm(s: &str) -> Result<[f64; 3]> {
    let parts: Vec<&str> = s.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        bail!("position {s:?} is not \"x, y, z\"");
    }
    let mut out = [0.0; 3];
    for (k, p) in parts.iter().enumerate() {
        let v: f64 = p
            .parse()
            .with_context(|| format!("position {s:?}: {p:?} is not a number"))?;
        out[k] = v * VOXEL_NM[k];
    }
    Ok(out)
}

fn proofread(s: Option<&str>) -> Result<bool> {
    match s.map(|x| x.trim().to_ascii_uppercase()).as_deref() {
        Some("TRUE") => Ok(true),
        Some("FALSE") | None => Ok(false),
        Some(x) => bail!("proofread = {x:?}: TRUE or FALSE expected"),
    }
}

/// Load the metadata table. Duplicate or non-integer IDs are errors.
pub fn load_meta(path: &Path) -> Result<Meta> {
    let mut cells: Vec<Cell> = Vec::new();
    let rows = feather::for_each_batch(path, |b| {
        let col = |n: &str| feather::strings(b, n);
        let ids = col("banc_888_id")?;
        let pr = col("proofread")?;
        let mut s: HashMap<&str, Vec<Option<String>>> = HashMap::new();
        for &c in META_COLUMNS {
            if !matches!(
                c,
                "banc_888_id" | "proofread" | "neurotransmitter_score" | "position"
            ) {
                s.insert(c, col(c)?);
            }
        }
        let score = feather::floats(b, "neurotransmitter_score")?;
        let pos = col("position")?;
        for i in 0..b.num_rows() {
            let id = ids[i]
                .as_deref()
                .with_context(|| format!("metadata row {} has no banc_888_id", cells.len()))?;
            let take = |c: &str| s[c][i].clone();
            cells.push(Cell {
                id: feather::parse_id(id)?,
                proofread: proofread(pr[i].as_deref())?,
                super_class: take("super_class"),
                cell_class: take("cell_class"),
                cell_sub_class: take("cell_sub_class"),
                cell_type: take("cell_type"),
                manc_cell_type: take("manc_cell_type"),
                fafb_cell_type: take("fafb_cell_type"),
                side: take("side"),
                region: take("region"),
                hemilineage: take("hemilineage"),
                nerve: take("nerve"),
                neuromere: take("neuromere"),
                cns_network: take("cns_network"),
                body_part_sensory: take("body_part_sensory"),
                body_part_effector: take("body_part_effector"),
                peripheral_target_type: take("peripheral_target_type"),
                cell_function: take("cell_function"),
                nt_predicted: take("neurotransmitter_predicted"),
                nt_score: score[i].filter(|x| x.is_finite()),
                nt_verified: take("neurotransmitter_verified"),
                position_nm: match pos[i].as_deref() {
                    Some(p) => Some(parse_position_nm(p)?),
                    None => None,
                },
            });
        }
        Ok(())
    })?;
    let mut index = HashMap::with_capacity(cells.len());
    for (i, c) in cells.iter().enumerate() {
        if index.insert(c.id, i).is_some() {
            bail!("duplicate banc_888_id {} in {}", c.id, path.display());
        }
    }
    Ok(Meta { cells, index, rows })
}

/// One aggregated directed connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Edge {
    pub pre: u64,
    pub post: u64,
    pub count: u32,
}

/// Stream the edge list. `f` sees every row; IDs are parsed exactly.
pub fn scan_edges(path: &Path, mut f: impl FnMut(Edge)) -> Result<u64> {
    feather::for_each_batch(path, |b| {
        let counts = feather::integers(b, "count")?;
        let mut pre: Vec<u64> = Vec::with_capacity(b.num_rows());
        feather::visit_strings(b, "pre", |_, s| {
            pre.push(feather::parse_id(s.context("edge with null pre")?)?);
            Ok(())
        })?;
        feather::visit_strings(b, "post", |i, s| {
            let post = feather::parse_id(s.context("edge with null post")?)?;
            let c = counts[i].context("edge with null count")?;
            if c < 0 || c > u32::MAX as i64 {
                bail!("edge count {c} out of range");
            }
            f(Edge {
                pre: pre[i],
                post,
                count: c as u32,
            });
            Ok(())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_convert_voxels_to_nm() {
        let p = parse_position_nm("97660, 23283, 1916").unwrap();
        assert_eq!(p, [390640.0, 93132.0, 86220.0]);
        assert!(parse_position_nm("1, 2").is_err());
        assert!(parse_position_nm("1, x, 3").is_err());
    }

    #[test]
    fn proofread_flag_is_strict() {
        assert!(proofread(Some("TRUE")).unwrap());
        assert!(!proofread(Some("FALSE")).unwrap());
        assert!(!proofread(None).unwrap());
        assert!(proofread(Some("maybe")).is_err());
    }
}
