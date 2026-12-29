// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Circuit analytics over an AARNN network: node statistics, pathway
//! (group x group) connectivity, degree/weight/delay distributions, E/I
//! balance, and drill-down from a pathway cell to its connections.
//!
//! The weights are scanned row-chunk by row-chunk through a caller-supplied
//! accessor, so a live network is read-locked for one chunk at a time
//! (~2 M weights) and the simulation keeps stepping between chunks. A
//! connection is a non-zero weight; its sign is its transmitter sign (the
//! runner's Dale pass makes every presynaptic column one sign).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use ndarray::ArrayView2;
use serde::{Deserialize, Serialize};

use super::network::{MatrixKind, NodeInfo, NodeTable, Population};

/// How nodes are grouped into pathways.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grouping {
    #[default]
    Population,
    CellType,
    Etype,
    Region,
    Topology,
    /// Excitatory / inhibitory, from the sign of each cell's outputs.
    Sign,
}

impl Grouping {
    pub const ALL: [Grouping; 6] = [
        Grouping::Population,
        Grouping::CellType,
        Grouping::Etype,
        Grouping::Region,
        Grouping::Topology,
        Grouping::Sign,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Grouping::Population => "population",
            Grouping::CellType => "cell type (mtype)",
            Grouping::Etype => "e-type",
            Grouping::Region => "region",
            Grouping::Topology => "topology class",
            Grouping::Sign => "excitatory / inhibitory",
        }
    }
}

/// Options of an analytics run.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalyticsOptions {
    pub grouping: Grouping,
    /// Largest number of groups kept; smaller groups merge into "other".
    pub max_groups: usize,
    pub histogram_bins: usize,
    /// Weights per chunk (one read lock per chunk on a live network).
    pub chunk_weights: usize,
}

impl Default for AnalyticsOptions {
    fn default() -> Self {
        Self {
            grouping: Grouping::Population,
            max_groups: 24,
            histogram_bins: 40,
            chunk_weights: 2 << 20,
        }
    }
}

/// A fixed-range histogram.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Histogram {
    pub lo: f64,
    pub hi: f64,
    pub counts: Vec<u64>,
    pub total: u64,
    pub mean: f64,
}

impl Histogram {
    pub fn from_values(values: &[f64], bins: usize) -> Self {
        let bins = bins.max(1);
        let finite: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
        if finite.is_empty() {
            return Self {
                counts: vec![0; bins],
                ..Default::default()
            };
        }
        let lo = finite.iter().copied().fold(f64::INFINITY, f64::min);
        let mut hi = finite.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if hi <= lo {
            hi = lo + 1.0;
        }
        let mut counts = vec![0u64; bins];
        for v in &finite {
            let b = (((v - lo) / (hi - lo)) * bins as f64) as usize;
            counts[b.min(bins - 1)] += 1;
        }
        Self {
            lo,
            hi,
            counts,
            total: finite.len() as u64,
            mean: finite.iter().sum::<f64>() / finite.len() as f64,
        }
    }

    /// Integer-valued data (degrees): bins aligned to integers when the range
    /// is small.
    pub fn from_counts(values: &[u32], bins: usize) -> Self {
        let max = values.iter().copied().max().unwrap_or(0) as usize;
        let as_f: Vec<f64> = values.iter().map(|v| f64::from(*v)).collect();
        if max < bins {
            let mut counts = vec![0u64; max + 1];
            for v in values {
                counts[*v as usize] += 1;
            }
            return Self {
                lo: -0.5,
                hi: max as f64 + 0.5,
                counts,
                total: values.len() as u64,
                mean: if values.is_empty() {
                    0.0
                } else {
                    as_f.iter().sum::<f64>() / as_f.len() as f64
                },
            };
        }
        Self::from_values(&as_f, bins)
    }

    pub fn bin_width(&self) -> f64 {
        if self.counts.is_empty() {
            0.0
        } else {
            (self.hi - self.lo) / self.counts.len() as f64
        }
    }
}

/// Statistics of one group.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupStat {
    pub name: String,
    pub nodes: u64,
    pub excitatory: u64,
    pub inhibitory: u64,
    /// Cells with no outgoing chemical connection.
    pub silent: u64,
    pub mean_in_degree: f64,
    pub mean_out_degree: f64,
}

/// Group x group connectivity (row = presynaptic group).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PathwayMatrix {
    pub groups: Vec<String>,
    /// Flattened `pre * n + post`.
    pub connections: Vec<u64>,
    pub possible: Vec<u64>,
    pub weight_sum: Vec<f64>,
    pub excitatory: Vec<u64>,
    pub inhibitory: Vec<u64>,
}

impl PathwayMatrix {
    fn new(groups: Vec<String>) -> Self {
        let n = groups.len();
        Self {
            groups,
            connections: vec![0; n * n],
            possible: vec![0; n * n],
            weight_sum: vec![0.0; n * n],
            excitatory: vec![0; n * n],
            inhibitory: vec![0; n * n],
        }
    }

    pub fn n(&self) -> usize {
        self.groups.len()
    }

    pub fn probability(&self, pre: usize, post: usize) -> f64 {
        let i = pre * self.n() + post;
        if self.possible[i] == 0 {
            0.0
        } else {
            self.connections[i] as f64 / self.possible[i] as f64
        }
    }

    pub fn mean_weight(&self, pre: usize, post: usize) -> f64 {
        let i = pre * self.n() + post;
        if self.connections[i] == 0 {
            0.0
        } else {
            self.weight_sum[i] / self.connections[i] as f64
        }
    }
}

/// E/I balance of the inputs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EiBalance {
    pub excitatory_connections: u64,
    pub inhibitory_connections: u64,
    pub excitatory_weight: f64,
    /// Sum of |w| over inhibitory connections.
    pub inhibitory_weight: f64,
    /// Per receiving cell: inhibitory share of input weight, 0-1.
    pub inhibitory_share: Histogram,
    pub cells_with_input: u64,
}

/// Connections per weight matrix.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MatrixStat {
    pub matrix: MatrixKind,
    pub label: String,
    pub rows: usize,
    pub cols: usize,
    pub connections: u64,
    pub density: f64,
    pub mean_abs_weight: f64,
}

/// Result of an analytics run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CircuitAnalytics {
    pub grouping: Grouping,
    pub nodes: u64,
    pub connections: u64,
    pub electrical_connections: u64,
    pub step: u64,
    /// Facet -> value -> node count (population, cell type, e-type,
    /// region, topology class, topology basis, sign).
    pub node_counts: BTreeMap<String, BTreeMap<String, u64>>,
    pub groups: Vec<GroupStat>,
    pub pathways: PathwayMatrix,
    pub matrices: Vec<MatrixStat>,
    pub in_degree: Histogram,
    pub out_degree: Histogram,
    pub weights: Histogram,
    /// Distance-derived conduction delays (ms) when the network uses AARNN
    /// delays and has positions.
    pub delays_ms: Option<Histogram>,
    pub ei: EiBalance,
    /// The network stepped while a live scan ran (values mix steps).
    pub live_steps_during_scan: Option<u64>,
}

/// Group name of a node.
pub fn group_of(n: &NodeInfo, g: Grouping, sign: Option<bool>) -> String {
    let unknown = || "(unlabelled)".to_string();
    match g {
        Grouping::Population => n.population.map_or_else(unknown, |p| p.label()),
        Grouping::CellType => n.cell_type().map_or_else(unknown, str::to_string),
        Grouping::Etype => n.etype.clone().unwrap_or_else(unknown),
        Grouping::Region => n.region.clone().unwrap_or_else(unknown),
        Grouping::Topology => n.topology.clone().unwrap_or_else(unknown),
        Grouping::Sign => match sign {
            Some(true) => "inhibitory".into(),
            Some(false) => "excitatory".into(),
            None => "silent".into(),
        },
    }
}

/// Human label of a node.
pub fn node_label(n: &NodeInfo) -> String {
    let pop = n.population.map_or_else(|| "?".to_string(), |p| p.label());
    let t = n
        .label
        .as_deref()
        .or(n.cell_type())
        .map(|t| format!(" {t}"))
        .unwrap_or_default();
    format!("{pop} #{}{t}", n.index)
}

/// Runner rule for a typed cell's transmitter sign (mirrors
/// `Runner::is_inhibitory_type_name`): a `name:transmitter` qualifier wins,
/// otherwise interneuron/GABA/PV/SOM/VIP/basket names are inhibitory.
pub fn type_name_is_inhibitory(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if let Some((_, transmitter)) = n.split_once(':') {
        return transmitter.contains("gaba") || transmitter.contains("glycine");
    }
    ["interneuron", "gaba", "pv", "som", "vip", "basket"]
        .iter()
        .any(|k| n.contains(k))
}

/// Deterministic reservoir of samples.
#[derive(Clone, Debug)]
struct Reservoir {
    cap: usize,
    seen: u64,
    values: Vec<f64>,
    rng: u64,
}

impl Reservoir {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            seen: 0,
            values: Vec::with_capacity(cap.min(1 << 16)),
            rng: 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn push(&mut self, v: f64) {
        self.seen += 1;
        if self.values.len() < self.cap {
            self.values.push(v);
            return;
        }
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        let r = self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) % self.seen;
        if (r as usize) < self.cap {
            self.values[r as usize] = v;
        }
    }
    /// Merge another reservoir: each side keeps a share of the capacity
    /// proportional to the values it has seen (unbiased in expectation).
    fn merge(&mut self, other: Reservoir) {
        if other.seen == 0 {
            return;
        }
        let total = self.seen + other.seen;
        if self.values.len() + other.values.len() <= self.cap {
            self.values.extend(other.values);
            self.seen = total;
            return;
        }
        let keep_self = ((self.cap as f64) * self.seen as f64 / total as f64).round() as usize;
        let keep_other = self.cap.saturating_sub(keep_self);
        let thin = |v: Vec<f64>, k: usize| -> Vec<f64> {
            if v.len() <= k {
                return v;
            }
            let step = v.len() as f64 / k.max(1) as f64;
            (0..k).map(|i| v[(i as f64 * step) as usize]).collect()
        };
        let mut merged = thin(std::mem::take(&mut self.values), keep_self);
        merged.extend(thin(other.values, keep_other));
        self.values = merged;
        self.seen = total;
    }
}

/// Which pass a scan is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// Signs of each cell's outputs (needed before grouping by sign).
    Signs,
    Main,
}

/// Accumulator of one analytics run.
pub struct Scan<'t> {
    table: &'t NodeTable,
    opts: AnalyticsOptions,
    pass: Pass,
    io: (usize, usize),
    pos_out: Vec<u32>,
    neg_out: Vec<u32>,
    group: Vec<u32>,
    names: Vec<String>,
    matrix: PathwayMatrix,
    in_deg: Vec<u32>,
    out_deg: Vec<u32>,
    exc_in: Vec<f64>,
    inh_in: Vec<f64>,
    weights: Reservoir,
    delays: Reservoir,
    connections: u64,
    electrical: u64,
    by_matrix: Vec<MatrixStat>,
    possible_done: Vec<MatrixKind>,
}

/// Conduction delay (ms) from positions and the network velocity.
fn delay_ms(table: &NodeTable, pre: usize, post: usize) -> Option<f64> {
    let v = table.meta.velocity?;
    let a = table.nodes.get(pre)?.position?;
    let b = table.nodes.get(post)?.position?;
    let d = (libm::powf(a[0] - b[0], 2.0)
        + libm::powf(a[1] - b[1], 2.0)
        + libm::powf(a[2] - b[2], 2.0))
    .sqrt();
    Some(f64::from(d) / v)
}

/// Row blocks for a chunk: one per worker, none smaller than ~64 k weights.
fn block_count(rows: usize, cols: usize) -> usize {
    #[cfg(feature = "parallel")]
    let workers = rayon::current_num_threads().max(1);
    #[cfg(not(feature = "parallel"))]
    let workers = 1usize;
    let by_size = (rows * cols.max(1)) / (1 << 16);
    workers.min(by_size.max(1)).min(rows.max(1))
}

/// Read-only context of one chunk scan.
struct BlockCtx<'a, 'v> {
    view: &'a ArrayView2<'v, f64>,
    table: &'a NodeTable,
    group: &'a [u32],
    n: usize,
    cols: usize,
    pre0: usize,
    post0: usize,
    electrical: bool,
    sample_cap: usize,
}

/// Partial sums of one row block.
struct Block {
    count: u64,
    abs_sum: f64,
    out_deg: Vec<u32>,
    pos_out: Vec<u32>,
    neg_out: Vec<u32>,
    conn: Vec<u64>,
    wsum: Vec<f64>,
    exc: Vec<u64>,
    inh: Vec<u64>,
    weights: Reservoir,
    delays: Reservoir,
}

impl BlockCtx<'_, '_> {
    /// Scan rows `r0..r0 + in_deg.len()` (matrix rows); the slices are the
    /// post-indexed arrays of exactly those rows.
    fn scan(&self, r0: usize, in_deg: &mut [u32], exc_in: &mut [f64], inh_in: &mut [f64]) -> Block {
        let (n, cols) = (self.n, self.cols);
        let tracked = !self.electrical;
        let mut b = Block {
            count: 0,
            abs_sum: 0.0,
            out_deg: if tracked { vec![0; cols] } else { Vec::new() },
            pos_out: if tracked { vec![0; cols] } else { Vec::new() },
            neg_out: if tracked { vec![0; cols] } else { Vec::new() },
            conn: vec![0; n * n],
            wsum: vec![0.0; n * n],
            exc: vec![0; n * n],
            inh: vec![0; n * n],
            weights: Reservoir::new(self.sample_cap),
            delays: Reservoir::new(self.sample_cap),
        };
        b.weights.rng ^= r0 as u64;
        b.delays.rng ^= (r0 as u64).rotate_left(17);
        for k in 0..in_deg.len() {
            let r = r0 + k;
            let post = self.post0 + r;
            let gq = self.group[post] as usize;
            let row = self.view.row(r);
            for c in 0..cols {
                let w = row[c];
                if w == 0.0 || !w.is_finite() {
                    continue;
                }
                b.count += 1;
                b.abs_sum += w.abs();
                if !tracked {
                    continue;
                }
                let pre = self.pre0 + c;
                let gp = self.group[pre] as usize;
                let i = gp * n + gq;
                b.conn[i] += 1;
                b.wsum[i] += w;
                if w < 0.0 {
                    b.inh[i] += 1;
                    inh_in[k] += -w;
                    b.neg_out[c] += 1;
                } else {
                    b.exc[i] += 1;
                    exc_in[k] += w;
                    b.pos_out[c] += 1;
                }
                in_deg[k] += 1;
                b.out_deg[c] += 1;
                b.weights.push(w);
                if let Some(d) = delay_ms(self.table, pre, post) {
                    b.delays.push(d);
                }
            }
        }
        b
    }
}

fn sign_of(pos: u32, neg: u32) -> Option<bool> {
    if pos == 0 && neg == 0 {
        None
    } else {
        Some(neg > pos)
    }
}

impl<'t> Scan<'t> {
    pub fn new(table: &'t NodeTable, opts: AnalyticsOptions) -> Self {
        let n = table.len();
        let pass = if opts.grouping == Grouping::Sign {
            Pass::Signs
        } else {
            Pass::Main
        };
        let mut s = Self {
            table,
            pass,
            io: table.meta.io_layers,
            pos_out: vec![0; n],
            neg_out: vec![0; n],
            group: vec![0; n],
            names: Vec::new(),
            matrix: PathwayMatrix::default(),
            in_deg: vec![0; n],
            out_deg: vec![0; n],
            exc_in: vec![0.0; n],
            inh_in: vec![0.0; n],
            weights: Reservoir::new(200_000),
            delays: Reservoir::new(200_000),
            connections: 0,
            electrical: 0,
            by_matrix: Vec::new(),
            possible_done: Vec::new(),
            opts,
        };
        if s.pass == Pass::Main {
            s.assign_groups();
        }
        s
    }

    /// Whether a second pass over the matrices is needed.
    pub fn needs_second_pass(&self) -> bool {
        self.pass == Pass::Signs
    }

    /// Switch from the sign pass to the main pass.
    pub fn begin_main_pass(&mut self) {
        if self.pass == Pass::Signs {
            self.pass = Pass::Main;
            self.assign_groups();
        }
    }

    fn assign_groups(&mut self) {
        let g = self.opts.grouping;
        let mut counts: HashMap<String, u64> = HashMap::new();
        let names: Vec<String> = self
            .table
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let sign = sign_of(self.pos_out[i], self.neg_out[i]).or_else(|| {
                    n.cell_type()
                        .or(n.synapse_class.as_deref())
                        .map(type_name_is_inhibitory)
                });
                group_of(n, g, sign)
            })
            .collect();
        for nm in &names {
            *counts.entry(nm.clone()).or_default() += 1;
        }
        let mut order: Vec<(String, u64)> = counts.into_iter().collect();
        if g == Grouping::Population {
            // Keep network order: sensory, hidden L0.., output.
            let rank = |name: &str| {
                self.table
                    .populations
                    .iter()
                    .position(|p| p.0.label() == name)
                    .unwrap_or(usize::MAX)
            };
            order.sort_by_key(|(n, _)| rank(n));
        } else {
            order.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        }
        let max = self.opts.max_groups.max(2);
        let mut kept: Vec<String> = order.iter().take(max - 1).map(|o| o.0.clone()).collect();
        let overflow = order.len() > max - 1;
        if overflow {
            kept.push("other".into());
        } else if let Some(last) = order.get(max - 1) {
            kept.push(last.0.clone());
        }
        let index: HashMap<&str, u32> = kept
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i as u32))
            .collect();
        let other = kept.len().saturating_sub(1) as u32;
        self.group = names
            .iter()
            .map(|n| index.get(n.as_str()).copied().unwrap_or(other))
            .collect();
        self.matrix = PathwayMatrix::new(kept.clone());
        self.names = kept;
    }

    fn add_possible(&mut self, kind: MatrixKind) {
        if self.possible_done.contains(&kind) || kind.is_electrical() {
            return;
        }
        self.possible_done.push(kind);
        let (pre, post) = kind.endpoints(self.io);
        let (Some(rp), Some(rq)) = (self.table.range(pre), self.table.range(post)) else {
            return;
        };
        let n = self.names.len();
        let mut cp = vec![0u64; n];
        let mut cq = vec![0u64; n];
        for i in rp.clone() {
            cp[self.group[i] as usize] += 1;
        }
        for i in rq.clone() {
            cq[self.group[i] as usize] += 1;
        }
        let same = pre == post;
        for a in 0..n {
            for b in 0..n {
                let mut p = cp[a] * cq[b];
                if same && a == b {
                    p = p.saturating_sub(cp[a]);
                }
                self.matrix.possible[a * n + b] += p;
            }
        }
    }

    /// Scan rows `rows` of matrix `kind` (`view` is the whole matrix).
    pub fn scan_rows(&mut self, kind: MatrixKind, view: ArrayView2<'_, f64>, rows: Range<usize>) {
        let (pre_pop, post_pop) = kind.endpoints(self.io);
        let (Some(rp), Some(rq)) = (self.table.range(pre_pop), self.table.range(post_pop)) else {
            return;
        };
        let cols = view.ncols().min(rp.len());
        let rows = rows.start.min(view.nrows())..rows.end.min(view.nrows()).min(rq.len());
        if self.pass == Pass::Signs {
            if kind.is_electrical() {
                return;
            }
            for r in rows {
                let row = view.row(r);
                for c in 0..cols {
                    let w = row[c];
                    if w > 0.0 {
                        self.pos_out[rp.start + c] += 1;
                    } else if w < 0.0 {
                        self.neg_out[rp.start + c] += 1;
                    }
                }
            }
            return;
        }
        if rows.start == 0 {
            self.add_possible(kind);
            self.by_matrix.push(MatrixStat {
                matrix: kind,
                label: kind.label(),
                rows: view.nrows(),
                cols: view.ncols(),
                ..Default::default()
            });
        }
        let rows = rows.start..rows.end.max(rows.start);
        // Row blocks run in parallel (on the explorer's own pool when called
        // through `run_isolated`); each block writes its own rows of the
        // post-indexed arrays and returns partial sums for the rest.
        let n = self.names.len();
        let electrical = kind.is_electrical();
        let row_lo = rq.start + rows.start;
        let row_hi = rq.start + rows.end;
        let nrows = rows.len();
        let blocks = block_count(nrows, cols);
        let per = nrows.div_ceil(blocks.max(1)).max(1);
        let ctx = BlockCtx {
            view: &view,
            table: self.table,
            group: &self.group,
            n,
            cols,
            pre0: rp.start,
            post0: rq.start,
            electrical,
            sample_cap: (self.weights.cap / blocks.max(1)).max(1024),
        };
        let in_deg = &mut self.in_deg[row_lo..row_hi];
        let exc_in = &mut self.exc_in[row_lo..row_hi];
        let inh_in = &mut self.inh_in[row_lo..row_hi];
        let work: Vec<(usize, &mut [u32], &mut [f64], &mut [f64])> = in_deg
            .chunks_mut(per)
            .zip(exc_in.chunks_mut(per))
            .zip(inh_in.chunks_mut(per))
            .enumerate()
            .map(|(b, ((d, e), i))| (rows.start + b * per, d, e, i))
            .collect();
        #[cfg(feature = "parallel")]
        let parts: Vec<Block> = {
            use rayon::prelude::*;
            work.into_par_iter()
                .map(|(r0, d, e, i)| ctx.scan(r0, d, e, i))
                .collect()
        };
        #[cfg(not(feature = "parallel"))]
        let parts: Vec<Block> = work
            .into_iter()
            .map(|(r0, d, e, i)| ctx.scan(r0, d, e, i))
            .collect();
        let mut count = 0u64;
        let mut abs_sum = 0.0;
        for b in parts {
            count += b.count;
            abs_sum += b.abs_sum;
            if electrical {
                continue;
            }
            for c in 0..cols {
                let pre = rp.start + c;
                self.out_deg[pre] += b.out_deg[c];
                self.pos_out[pre] += b.pos_out[c];
                self.neg_out[pre] += b.neg_out[c];
            }
            for k in 0..n * n {
                self.matrix.connections[k] += b.conn[k];
                self.matrix.weight_sum[k] += b.wsum[k];
                self.matrix.excitatory[k] += b.exc[k];
                self.matrix.inhibitory[k] += b.inh[k];
            }
            self.weights.merge(b.weights);
            self.delays.merge(b.delays);
        }
        if kind.is_electrical() {
            self.electrical += count;
        } else {
            self.connections += count;
        }
        if let Some(m) = self.by_matrix.iter_mut().rev().find(|m| m.matrix == kind) {
            let prev = m.connections as f64 * m.mean_abs_weight;
            m.connections += count;
            m.mean_abs_weight = if m.connections == 0 {
                0.0
            } else {
                (prev + abs_sum) / m.connections as f64
            };
            let cells = (m.rows * m.cols) as f64;
            m.density = if cells > 0.0 {
                m.connections as f64 / cells
            } else {
                0.0
            };
        }
    }

    pub fn finish(self, live_steps_during_scan: Option<u64>) -> CircuitAnalytics {
        let bins = self.opts.histogram_bins;
        let n = self.names.len();
        let mut groups: Vec<GroupStat> = self
            .names
            .iter()
            .map(|name| GroupStat {
                name: name.clone(),
                ..Default::default()
            })
            .collect();
        let mut node_counts: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
        let mut bump = |facet: &str, v: String| {
            *node_counts
                .entry(facet.to_string())
                .or_default()
                .entry(v)
                .or_default() += 1;
        };
        let mut shares = Vec::new();
        let mut cells_with_input = 0;
        for (i, node) in self.table.nodes.iter().enumerate() {
            let g = &mut groups[self.group[i] as usize];
            g.nodes += 1;
            g.mean_in_degree += f64::from(self.in_deg[i]);
            g.mean_out_degree += f64::from(self.out_deg[i]);
            let sign = sign_of(self.pos_out[i], self.neg_out[i]);
            match sign {
                Some(true) => g.inhibitory += 1,
                Some(false) => g.excitatory += 1,
                None => g.silent += 1,
            }
            for gr in [
                Grouping::Population,
                Grouping::CellType,
                Grouping::Etype,
                Grouping::Region,
                Grouping::Topology,
                Grouping::Sign,
            ] {
                bump(gr.label(), group_of(node, gr, sign));
            }
            bump(
                "topology basis",
                node.topology_basis
                    .clone()
                    .unwrap_or_else(|| "(unlabelled)".into()),
            );
            let tot = self.exc_in[i] + self.inh_in[i];
            if tot > 0.0 {
                cells_with_input += 1;
                shares.push(self.inh_in[i] / tot);
            }
        }
        for g in &mut groups {
            if g.nodes > 0 {
                g.mean_in_degree /= g.nodes as f64;
                g.mean_out_degree /= g.nodes as f64;
            }
        }
        let mut matrix = self.matrix;
        if matrix.groups.len() != n {
            matrix = PathwayMatrix::new(self.names.clone());
        }
        let ei = EiBalance {
            excitatory_connections: matrix.excitatory.iter().sum(),
            inhibitory_connections: matrix.inhibitory.iter().sum(),
            excitatory_weight: self.exc_in.iter().sum(),
            inhibitory_weight: self.inh_in.iter().sum(),
            inhibitory_share: Histogram::from_values(&shares, 20),
            cells_with_input,
        };
        CircuitAnalytics {
            grouping: self.opts.grouping,
            nodes: self.table.len() as u64,
            connections: self.connections,
            electrical_connections: self.electrical,
            step: self.table.meta.step,
            node_counts,
            groups,
            pathways: matrix,
            matrices: self.by_matrix,
            in_degree: Histogram::from_counts(&self.in_deg, bins),
            out_degree: Histogram::from_counts(&self.out_deg, bins),
            weights: Histogram::from_values(&self.weights.values, bins),
            delays_ms: (!self.delays.values.is_empty())
                .then(|| Histogram::from_values(&self.delays.values, bins)),
            ei,
            live_steps_during_scan,
        }
    }
}

/// Row chunks of every matrix: `(kind, rows)`, each about
/// `chunk_weights` weights.
pub fn plan_chunks(
    kinds: &[(MatrixKind, usize, usize)],
    chunk_weights: usize,
) -> Vec<(MatrixKind, Range<usize>)> {
    let mut out = Vec::new();
    for (k, rows, cols) in kinds {
        let per = (chunk_weights / (*cols).max(1)).max(1);
        let mut r = 0;
        while r < *rows {
            let e = (r + per).min(*rows);
            out.push((*k, r..e));
            r = e;
        }
    }
    out
}

/// Run analytics over matrices reached through `with_matrix`, which must
/// call the closure with the whole matrix of `kind` (for a live network:
/// take the read lock, call, release). Returns `None` when cancelled.
pub fn analyse_chunked<F>(
    table: &NodeTable,
    kinds: &[(MatrixKind, usize, usize)],
    opts: AnalyticsOptions,
    cancel: &AtomicBool,
    mut with_matrix: F,
) -> Option<CircuitAnalytics>
where
    F: FnMut(MatrixKind, &mut dyn FnMut(ArrayView2<'_, f64>)),
{
    let chunks = plan_chunks(kinds, opts.chunk_weights);
    let mut scan = Scan::new(table, opts);
    let passes = if scan.needs_second_pass() { 2 } else { 1 };
    for pass in 0..passes {
        if pass == 1 {
            scan.begin_main_pass();
        }
        for (kind, rows) in &chunks {
            if cancel.load(AtomicOrdering::Relaxed) {
                return None;
            }
            with_matrix(*kind, &mut |v| scan.scan_rows(*kind, v, rows.clone()));
        }
    }
    Some(scan.finish(None))
}

/// Analytics of a decoded snapshot (all in memory, no locking).
pub fn analyse_snapshot(
    table: &NodeTable,
    snap: &crate::runner::Snapshot,
    opts: AnalyticsOptions,
) -> CircuitAnalytics {
    let mats = super::network::snapshot_matrices(snap);
    let kinds: Vec<_> = mats
        .iter()
        .map(|(k, v)| (*k, v.nrows(), v.ncols()))
        .collect();
    let never = AtomicBool::new(false);
    analyse_chunked(table, &kinds, opts, &never, |kind, f| {
        if let Some((_, v)) = mats.iter().find(|m| m.0 == kind) {
            f(v.view());
        }
    })
    .unwrap_or_default()
}

/// One connection of a drill-down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeRow {
    pub pre: usize,
    pub post: usize,
    pub pre_label: String,
    pub post_label: String,
    pub weight: f64,
    pub matrix: String,
    pub delay_ms: Option<f64>,
}

/// Connections of one pathway cell, strongest |w| first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DrillDown {
    pub pre_group: String,
    pub post_group: String,
    pub total: u64,
    pub rows: Vec<EdgeRow>,
}

#[derive(PartialEq)]
struct ByAbs(f64, usize, usize, MatrixKind);
impl Eq for ByAbs {}
impl PartialOrd for ByAbs {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for ByAbs {
    // Min-heap on |w| so the weakest kept row is evicted first.
    fn cmp(&self, o: &Self) -> Ordering {
        o.0.abs()
            .partial_cmp(&self.0.abs())
            .unwrap_or(Ordering::Equal)
            .then(o.1.cmp(&self.1))
            .then(o.2.cmp(&self.2))
    }
}

/// Collect the strongest `limit` connections from group `pre_group` to
/// `post_group` (names as in [`PathwayMatrix::groups`]).
pub fn drill_down_chunked<F>(
    table: &NodeTable,
    kinds: &[(MatrixKind, usize, usize)],
    opts: &AnalyticsOptions,
    groups: &[String],
    pre_group: &str,
    post_group: &str,
    limit: usize,
    cancel: &AtomicBool,
    mut with_matrix: F,
) -> Option<DrillDown>
where
    F: FnMut(MatrixKind, &mut dyn FnMut(ArrayView2<'_, f64>)),
{
    // Group membership by name, with "other" catching the rest.
    let idx: HashMap<&str, usize> = groups
        .iter()
        .enumerate()
        .map(|(i, g)| (g.as_str(), i))
        .collect();
    let other = groups.iter().position(|g| g == "other");
    // Signs (only needed for the sign grouping): from outgoing weights.
    let mut pos = vec![0u32; table.len()];
    let mut neg = vec![0u32; table.len()];
    let io = table.meta.io_layers;
    if opts.grouping == Grouping::Sign {
        for (kind, _, _) in kinds.iter().filter(|k| !k.0.is_electrical()) {
            if cancel.load(AtomicOrdering::Relaxed) {
                return None;
            }
            let (pp, _) = kind.endpoints(io);
            let Some(rp) = table.range(pp) else { continue };
            with_matrix(*kind, &mut |v| {
                for row in v.rows() {
                    for (c, w) in row.iter().enumerate().take(rp.len()) {
                        if *w > 0.0 {
                            pos[rp.start + c] += 1;
                        } else if *w < 0.0 {
                            neg[rp.start + c] += 1;
                        }
                    }
                }
            });
        }
    }
    let group_index: Vec<Option<usize>> = table
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let s = sign_of(pos[i], neg[i]).or_else(|| n.cell_type().map(type_name_is_inhibitory));
            let name = group_of(n, opts.grouping, s);
            idx.get(name.as_str()).copied().or(other)
        })
        .collect();
    let want_pre = idx.get(pre_group).copied();
    let want_post = idx.get(post_group).copied();
    let (Some(want_pre), Some(want_post)) = (want_pre, want_post) else {
        return Some(DrillDown {
            pre_group: pre_group.into(),
            post_group: post_group.into(),
            ..Default::default()
        });
    };
    let mut heap: BinaryHeap<ByAbs> = BinaryHeap::new();
    let mut total = 0u64;
    let limit = limit.clamp(1, 10_000);
    for (kind, _, _) in kinds.iter().filter(|k| !k.0.is_electrical()) {
        if cancel.load(AtomicOrdering::Relaxed) {
            return None;
        }
        let (pp, qp) = kind.endpoints(io);
        let (Some(rp), Some(rq)) = (table.range(pp), table.range(qp)) else {
            continue;
        };
        with_matrix(*kind, &mut |v| {
            for (r, row) in v.rows().into_iter().enumerate().take(rq.len()) {
                let post = rq.start + r;
                if group_index[post] != Some(want_post) {
                    continue;
                }
                for (c, w) in row.iter().enumerate().take(rp.len()) {
                    if *w == 0.0 {
                        continue;
                    }
                    let pre = rp.start + c;
                    if group_index[pre] != Some(want_pre) {
                        continue;
                    }
                    total += 1;
                    heap.push(ByAbs(*w, pre, post, *kind));
                    if heap.len() > limit {
                        heap.pop();
                    }
                }
            }
        });
    }
    let mut rows: Vec<ByAbs> = heap.into_vec();
    rows.sort_by(|a, b| b.0.abs().partial_cmp(&a.0.abs()).unwrap_or(Ordering::Equal));
    let delay = |pre: usize, post: usize| -> Option<f64> {
        let v = table.meta.velocity?;
        let a = table.nodes.get(pre)?.position?;
        let b = table.nodes.get(post)?.position?;
        let d = (libm::powf(a[0] - b[0], 2.0)
            + libm::powf(a[1] - b[1], 2.0)
            + libm::powf(a[2] - b[2], 2.0))
        .sqrt();
        Some(f64::from(d) / v)
    };
    Some(DrillDown {
        pre_group: pre_group.into(),
        post_group: post_group.into(),
        total,
        rows: rows
            .into_iter()
            .map(|ByAbs(w, pre, post, k)| EdgeRow {
                pre,
                post,
                pre_label: node_label(&table.nodes[pre]),
                post_label: node_label(&table.nodes[post]),
                weight: w,
                matrix: k.label(),
                delay_ms: delay(pre, post),
            })
            .collect(),
    })
}

/// Population of a global node index.
pub fn population_of(table: &NodeTable, g: usize) -> Option<(Population, usize)> {
    table
        .populations
        .iter()
        .find(|p| g >= p.1 && g < p.1 + p.2)
        .map(|p| (p.0, g - p.1))
}
