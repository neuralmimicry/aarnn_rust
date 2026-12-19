// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Bounded-memory streaming over a whole SONATA edge population, straight
//! from HDF5: for circuits too large to hold (the male CNS: 124 M synapses
//! in a 20 GB file) and for connectivity matrices and statistics.
//!
//! Each chunk holds `chunk_rows` edges: their row range, source and target
//! node ids, edge type ids and the requested group columns, resolved
//! through `edge_group_id` / `edge_group_index`. Memory is one chunk.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result};
use hdf5_reader::Hdf5File;
use rayon::prelude::*;

use crate::config::CircuitConfig;
use crate::h5::{self, Values, ranges_of};

pub struct EdgeChunk {
    pub rows: Range<u64>,
    pub source: Vec<u64>,
    pub target: Vec<u64>,
    pub edge_type_id: Vec<i64>,
    /// Requested columns, one value per edge of the chunk (NaN / empty
    /// where an edge's group lacks the column).
    pub columns: BTreeMap<String, Vec<f64>>,
}

pub struct EdgeChunks {
    file: Hdf5File,
    population: String,
    columns: Vec<String>,
    pub total: u64,
    pub source_population: Option<String>,
    pub target_population: Option<String>,
    next: u64,
    chunk: u64,
}

impl EdgeChunks {
    /// Open `population` of the circuit at `config` (or the first edge
    /// population when `None`).
    pub fn open(
        config: &Path,
        population: Option<&str>,
        columns: &[&str],
        chunk_rows: u64,
    ) -> Result<Self> {
        let cfg = CircuitConfig::load(config)?;
        for ef in &cfg.edges {
            let f = h5::open(&ef.h5)?;
            let root = f.group("/edges").map_err(crate::error::h5)?;
            let (names, _) = root.member_names().map_err(crate::error::h5)?;
            let pick = match population {
                Some(p) => names.iter().find(|n| *n == p).cloned(),
                None => names.first().cloned(),
            };
            if let Some(name) = pick {
                return Self::from_file(f, &name, columns, chunk_rows);
            }
        }
        Err(crate::error::err(
            crate::error::ErrorKind::PopulationNotFound,
            format!("edge population {population:?} not found"),
        ))
    }

    pub fn from_file(
        file: Hdf5File,
        population: &str,
        columns: &[&str],
        chunk_rows: u64,
    ) -> Result<Self> {
        let g = file
            .group(&format!("/edges/{population}"))
            .map_err(crate::error::h5)?;
        let src = g.dataset("source_node_id").map_err(crate::error::h5)?;
        let total = src.shape().first().copied().unwrap_or(0);
        let pop_attr = |d: &hdf5_reader::Dataset| {
            d.attributes()
                .iter()
                .find(|a| a.name == "node_population")
                .map(h5::capture_attr)
                .and_then(|a| a.values.str_at(0).map(str::to_string))
        };
        let source_population = pop_attr(&src);
        let target_population = g.dataset("target_node_id").ok().and_then(|d| pop_attr(&d));
        Ok(Self {
            file,
            population: population.into(),
            columns: columns.iter().map(|s| s.to_string()).collect(),
            total,
            source_population,
            target_population,
            next: 0,
            chunk: chunk_rows.max(1),
        })
    }

    fn group(&self) -> Result<hdf5_reader::group::Group> {
        self.file
            .group(&format!("/edges/{}", self.population))
            .map_err(crate::error::h5)
    }

    /// Read rows `rows`: the id columns and every requested column are
    /// decoded in parallel (decompression is the cost); memory is one chunk.
    fn read(&self, rows: Range<u64>) -> Result<EdgeChunk> {
        let ints =
            |v: &Values| -> Vec<i64> { (0..v.len()).map(|i| v.i64_at(i).unwrap_or(-1)).collect() };
        let n = (rows.end - rows.start) as usize;
        const BASE: [&str; 5] = [
            "source_node_id",
            "target_node_id",
            "edge_type_id",
            "edge_group_id",
            "edge_group_index",
        ];
        let mut base: Vec<Option<Vec<i64>>> = BASE
            .par_iter()
            .map(|name| -> Result<Option<Vec<i64>>> {
                let g = self.group()?;
                match g.dataset(name) {
                    Ok(d) => Ok(Some(ints(&h5::read_rows(&d, Some(&[rows.clone()]))?.1))),
                    Err(_) => Ok(None),
                }
            })
            .collect::<Result<_>>()?;
        let gix = base[4].take();
        let gid = base[3].take();
        let edge_type_id = base[2].take().unwrap_or_else(|| vec![-1; n]);
        let target: Vec<u64> = base[1]
            .take()
            .context("target_node_id")?
            .into_iter()
            .map(|x| x as u64)
            .collect();
        let source: Vec<u64> = base[0]
            .take()
            .context("source_node_id")?
            .into_iter()
            .map(|x| x as u64)
            .collect();
        let mut columns: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        if !self.columns.is_empty() {
            // Rows per group, with their local indices.
            let mut per: BTreeMap<i64, Vec<(usize, u64)>> = BTreeMap::new();
            for k in 0..n {
                let gi = gid.as_ref().map(|v| v[k]).unwrap_or(0);
                let li = gix
                    .as_ref()
                    .map(|v| v[k] as u64)
                    .unwrap_or(rows.start + k as u64);
                per.entry(gi).or_default().push((k, li));
            }
            for c in &self.columns {
                columns.insert(c.clone(), vec![f64::NAN; n]);
            }
            for (gi, members) in per {
                let mut local: Vec<u64> = members.iter().map(|m| m.1).collect();
                local.sort_unstable();
                local.dedup();
                let pos: std::collections::HashMap<u64, usize> =
                    local.iter().enumerate().map(|(i, x)| (*x, i)).collect();
                let ranges = ranges_of(&local);
                let read: Vec<Option<(usize, Values)>> = (0..self.columns.len())
                    .into_par_iter()
                    .map(|ci| -> Result<Option<(usize, Values)>> {
                        let g = self.group()?;
                        let Ok(grp) = g.group(&gi.to_string()) else {
                            return Ok(None);
                        };
                        let c = &self.columns[ci];
                        let d = grp
                            .dataset(c)
                            .or_else(|_| grp.group("dynamics_params").and_then(|dp| dp.dataset(c)));
                        let Ok(d) = d else { return Ok(None) };
                        Ok(Some((ci, h5::read_rows(&d, Some(&ranges))?.1)))
                    })
                    .collect::<Result<_>>()?;
                for (ci, v) in read.into_iter().flatten() {
                    let out = columns.get_mut(&self.columns[ci]).expect("column");
                    for (k, li) in &members {
                        out[*k] = v.f64_at(pos[li]).unwrap_or(f64::NAN);
                    }
                }
            }
        }
        Ok(EdgeChunk {
            rows,
            source,
            target,
            edge_type_id,
            columns,
        })
    }
}

impl Iterator for EdgeChunks {
    type Item = Result<EdgeChunk>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next >= self.total {
            return None;
        }
        let end = (self.next + self.chunk).min(self.total);
        let r = self.next..end;
        self.next = end;
        Some(self.read(r))
    }
}
